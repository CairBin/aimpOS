use crate::{decode_base64, valid_workspace_name, ExecutionScope, TaskUnit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_WORKSPACE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_WORKSPACE_FILES: usize = 256;
pub const MAX_WORKSPACE_DEPTH: usize = 16;

/// Stored with the process in SQLite. File contents stay in the Kernel object store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBlob {
    pub id: Uuid,
    pub sha256: String,
    pub bytes: u64,
    pub files: usize,
    /// Object store key (e.g. `users/<owner>/workspaces/v1/<id>.json`). None falls back to legacy `_aimp_workspaces/v1/<id>.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub project: String,
    pub generation: u64,
    pub head: Option<WorkspaceBlob>,
    /// Private to this process, and usable only against the same project generation.
    pub checkpoint: Option<WorkspaceBlob>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFile {
    pub path: String,
    pub content_base64: String,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceImage {
    pub attempt: u32,
    pub files: Vec<WorkspaceFile>,
}

impl ExecutionScope {
    pub fn synced_project(&self, task: &TaskUnit) -> Option<String> {
        if self.access.sync_workspaces && !self.access.external_workspaces && !task.text_only() {
            task.requested_workdir().map(|name| name.replace('\\', "/"))
        } else {
            None
        }
    }
}

pub fn excluded_workspace_component(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".git"
            | ".hg"
            | ".svn"
            | ".ssh"
            | ".aws"
            | ".azure"
            | ".gnupg"
            | ".kube"
            | ".docker"
            | ".config"
            | ".codex"
            | ".gemini"
            | ".claude"
            | ".cache"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".git-credentials"
            | ".gitconfig"
            | "credentials.json"
            | "id_rsa"
            | "id_ed25519"
            | "aimp.toml"
            | "aimp-worker.toml"
            | "aimp-audit.jsonl"
            | "aimp.overrides.json"
            | "aimp-schedules.json"
            | ".ds_store"
            | "thumbs.db"
            | "target"
            | "node_modules"
            | ".aimp-worktrees"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".idea"
            | ".vscode"
    ) || lower.starts_with(".env")
        || lower.starts_with("aimp-state.db")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

impl WorkspaceImage {
    /// Validate the entire tree before materializing any file. A set of Unix file names
    /// may alias the same file or directory on Windows or macOS.
    pub fn decode(&self) -> Result<Vec<Vec<u8>>, &'static str> {
        if self.files.len() > MAX_WORKSPACE_FILES {
            return Err("workspace exceeds 256 files");
        }
        let mut paths = BTreeMap::<String, (String, bool)>::new();
        let mut remaining = MAX_WORKSPACE_BYTES;
        let mut decoded = Vec::with_capacity(self.files.len());
        for file in &self.files {
            if file.path.contains('\\')
                || !valid_workspace_name(&file.path)
                || file.path.split('/').count() > MAX_WORKSPACE_DEPTH
            {
                return Err("invalid workspace path");
            }
            let mut prefix = String::new();
            for part in file.path.split('/') {
                if excluded_workspace_component(part) {
                    return Err("excluded workspace path");
                }
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                let leaf = prefix == file.path;
                if let Some((previous, was_leaf)) =
                    paths.insert(prefix.to_lowercase(), (prefix.clone(), leaf))
                {
                    if leaf || was_leaf || prefix != previous {
                        return Err("conflicting workspace paths");
                    }
                }
            }
            if file.content_base64.len() > remaining.div_ceil(3) * 4 {
                return Err("workspace exceeds 4 MiB");
            }
            let bytes =
                decode_base64(&file.content_base64).map_err(|_| "invalid workspace data")?;
            remaining = remaining
                .checked_sub(bytes.len())
                .ok_or("workspace exceeds 4 MiB")?;
            decoded.push(bytes);
        }
        Ok(decoded)
    }
}
