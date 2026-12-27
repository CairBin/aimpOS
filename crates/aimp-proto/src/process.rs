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
    pub cpu_usage_pct: f32,
    pub free_memory_mb: u64,
    pub active_processes: u32,
    pub max_processes: u32,
}

impl Default for NodeMetrics {
    fn default() -> Self {
        Self {
            cpu_usage_pct: 5.0,
            free_memory_mb: 8192,
            active_processes: 0,
            max_processes: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub node_id: NodeId,
    pub name: String,
    pub capabilities: NodeCapabilities,
    pub metrics: NodeMetrics,
    pub last_heartbeat: DateTime<Utc>,
    pub online: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessRecord {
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
    /// Byte length of the full offloaded deliverable payload.
    #[serde(default)]
    pub output_bytes: Option<u64>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
