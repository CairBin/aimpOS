use crate::ir::{ModelTier, RuntimeKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub type ProcessId = Uuid;
pub type ThreadId = Uuid;
pub type NodeId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    Pending,
    Scheduled,
    Running,
    WaitingApproval,
    /// Temporarily hibernated due to upstream model/CLI quota or balance exhaustion;
    /// releases leases and auto-resumes when `resume_after` elapses or balance recovers.
    PausedQuota,
    Completed,
    Failed,
    Orphaned,
    Migrating,
    Killed,
}

impl ProcessState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            ProcessState::Completed | ProcessState::Failed | ProcessState::Killed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub task_id: String,
    pub attempt: u32,
    pub step_index: u32,
    pub summary: String,
    pub worktree_branch: Option<String>,
    pub completed_actions: Vec<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeCapabilities {
    /// Older workers do not request permits before calling a provider.
    #[serde(default)]
    pub supports_worker_limits: bool,
    #[serde(default)]
    pub supports_workspace_sync: bool,
    /// None identifies an older worker unable to enforce per-user execution scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_models: Option<crate::ModelCatalog>,
    pub os: String,
    pub arch: String,
    pub cpu_cores: u32,
    pub memory_mb: u64,
    pub gpu_count: u32,
    pub runtimes: Vec<RuntimeKind>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_usage_pct: Option<f32>,
    pub cpu_usage_pct: f32,
    pub free_memory_mb: u64,
    pub active_processes: u32,
    pub max_processes: u32,
}

impl Default for NodeMetrics {
    fn default() -> Self {
        Self {
            gpu_usage_pct: None,
            cpu_usage_pct: 5.0,
            free_memory_mb: 8192,
            active_processes: 0,
            max_processes: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_version: Option<String>,
    #[serde(default)]
    pub managed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maintenance: bool,
    pub node_id: NodeId,
    pub name: String,
    pub capabilities: NodeCapabilities,
    pub metrics: NodeMetrics,
    pub last_heartbeat: DateTime<Utc>,
    pub online: bool,
}

/// Metadata for a single real file produced by a task (source code, config, image, binary, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactFileEntry {
    /// Forward-slash relative path inside the deliverable bundle (e.g. `src/main.rs`).
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub content_type: String,
    pub is_binary: bool,
    /// Object storage URI where this individual file is archived (e.g. `oss://...` or `local://...`).
    #[serde(default)]
    pub uri: Option<String>,
}

/// Wire payload carrying a real created/modified file from a compute node back to the kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactFilePayload {
    pub path: String,
    pub content_base64: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub is_binary: bool,
}

/// Pure-Rust RFC 4648 standard Base64 encoder (zero external crate dependencies).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
}

/// Pure-Rust RFC 4648 standard Base64 decoder.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !cleaned.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for quad in cleaned.chunks_exact(4) {
        let a = val(quad[0]).ok_or_else(|| "invalid base64 char".to_string())?;
        let b = val(quad[1]).ok_or_else(|| "invalid base64 char".to_string())?;
        out.push((a << 2) | (b >> 4));
        if quad[2] != b'=' {
            let c = val(quad[2]).ok_or_else(|| "invalid base64 char".to_string())?;
            out.push((b << 4) | (c >> 2));
            if quad[3] != b'=' {
                let d = val(quad[3]).ok_or_else(|| "invalid base64 char".to_string())?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

/// Infers MIME `content_type` and `is_binary` flag from a relative path and sample bytes.
pub fn guess_content_type(rel_path: &str, bytes: &[u8]) -> (String, bool) {
    let ext = rel_path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "toml" | "py" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "go"
        | "java" | "cs" | "gd" | "lua" | "sql" | "sh" | "ps1" | "bat" | "cmd" | "ini" | "cfg"
        | "env" | "gitignore" | "dockerfile" | "txt" | "log" | "yaml" | "yml" => {
            ("text/plain; charset=utf-8".into(), false)
        }
        "js" | "mjs" | "cjs" => ("application/javascript; charset=utf-8".into(), false),
        "json" => ("application/json; charset=utf-8".into(), false),
        "md" | "markdown" => ("text/markdown; charset=utf-8".into(), false),
        "html" | "htm" => ("text/html; charset=utf-8".into(), false),
        "css" => ("text/css; charset=utf-8".into(), false),
        "csv" => ("text/csv; charset=utf-8".into(), false),
        "xml" => ("application/xml; charset=utf-8".into(), false),
        "svg" => ("image/svg+xml".into(), false),
        "png" => ("image/png".into(), true),
        "jpg" | "jpeg" => ("image/jpeg".into(), true),
        "gif" => ("image/gif".into(), true),
        "webp" => ("image/webp".into(), true),
        "ico" => ("image/x-icon".into(), true),
        "pdf" => ("application/pdf".into(), true),
        "wasm" => ("application/wasm".into(), true),
        "zip" => ("application/zip".into(), true),
        "gz" | "tgz" => ("application/gzip".into(), true),
        "wav" => ("audio/wav".into(), true),
        "mp3" => ("audio/mpeg".into(), true),
        "ogg" => ("audio/ogg".into(), true),
        "mp4" => ("video/mp4".into(), true),
        "exe" | "dll" | "so" | "dylib" | "rlib" | "bin" | "pak" | "glb" => {
            ("application/octet-stream".into(), true)
        }
        _ => {
            let sample = &bytes[..bytes.len().min(4096)];
            let has_nul = sample.contains(&0);
            let valid_utf8 = !has_nul && std::str::from_utf8(sample).is_ok();
            if valid_utf8 {
                ("text/plain; charset=utf-8".into(), false)
            } else {
                ("application/octet-stream".into(), true)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<crate::WorkspaceState>,
    pub process_id: ProcessId,
    pub graph_id: Uuid,
    pub task_id: String,
    pub node_id: Option<NodeId>,
    pub container_id: Option<String>,
    pub state: ProcessState,
    pub active_tier: ModelTier,
    pub attempt: u32,
    pub checkpoint: Option<Checkpoint>,
    pub output: Option<String>,
    /// Pointer to full offloaded deliverable in Object Storage (e.g. `oss://...` or `local://...`).
    #[serde(default)]
    pub artifact_uri: Option<String>,
    /// Optional pointer to extracted standalone HTML artifact in Object Storage.
    #[serde(default)]
    pub html_artifact_uri: Option<String>,
    /// Optional pointer to the complete ZIP bundle of real files produced by this process.
    #[serde(default)]
    pub artifact_bundle_uri: Option<String>,
    /// Encoded sizes of additional stored objects. Older records have no measurements.
    #[serde(default)]
    pub artifact_bundle_bytes: u64,
    #[serde(default)]
    pub html_artifact_bytes: u64,
    /// Manifest of real files (source code, configs, images, binaries, reports) archived for this process.
    #[serde(default)]
    pub artifact_files: Vec<ArtifactFileEntry>,
    /// Byte length of the full offloaded deliverable payload.
    #[serde(default)]
    pub output_bytes: Option<u64>,
    pub error: Option<String>,
    /// Earliest automatic resurrection timestamp when `state == ProcessState::PausedQuota`.
    #[serde(default)]
    pub resume_after: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_text_and_binary_payloads() {
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        for sample in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            "中文文件名与源码 fn main() {}".as_bytes(),
            all_bytes.as_slice(),
        ] {
            let enc = encode_base64(sample);
            let dec = decode_base64(&enc).unwrap();
            assert_eq!(dec, sample);
        }
    }
}
