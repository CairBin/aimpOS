use crate::ir::ModelTier;
use crate::process::{NodeId, ProcessId, ProcessState};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    ShellCommand,
    CliApprovalPrompt,
    FileWrite,
    GitMerge,
    ModelProposal,
    TaskCompletion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisionRequest {
    pub request_id: Uuid,
    pub graph_id: Uuid,
    pub task_id: String,
    pub process_id: ProcessId,
    pub worker_model: String,
    pub active_tier: ModelTier,
    pub action_kind: ActionKind,
    pub payload: String,
    #[serde(default)]
    pub target_paths: Vec<String>,
    #[serde(default)]
    pub diff_preview: Option<String>,
    pub tokens_used: u64,
    pub elapsed_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum SupervisionVerdict {
    Approve {
        reason: String,
        #[serde(default)]
        stdin_response: Option<String>,
    },
    Reject {
        reason: String,
        feedback: String,
    },
    Intervene {
        reason: String,
        inject_input: String,
    },
    EscalateModel {
        reason: String,
        target_tier: ModelTier,
    },
    EscalateHuman {
        reason: String,
    },
    Terminate {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditEvent {
    GraphSubmitted {
        title: String,
        unit_count: usize,
    },
    TaskScheduled {
        process_id: ProcessId,
        node_id: NodeId,
        model_tier: ModelTier,
        attempt: u32,
    },
    LeaseAcquired {
        lease_id: Uuid,
        resource: String,
        owner: String,
    },
    LeaseDenied {
        resource: String,
        owner: String,
        reason: String,
    },
    LeaseReleased {
        lease_id: Uuid,
        owner: String,
    },
    WorktreeCreated {
        branch: String,
        path: String,
    },
    WorktreeMerged {
        branch: String,
        target_branch: String,
    },
    WorktreeConflict {
        branch: String,
        files: Vec<String>,
    },
    ProcessSpawned {
        process_id: ProcessId,
        runtime: String,
        container_id: String,
    },
    ModelInvoked {
        provider: String,
        model: String,
        tier: ModelTier,
        prompt_tokens: u64,
        completion_tokens: u64,
        latency_ms: u64,
    },
    ModelEscalated {
        from_tier: ModelTier,
        to_tier: ModelTier,
        reason: String,
    },
    SupervisionRequested {
        request_id: Uuid,
        action_kind: ActionKind,
        payload_preview: String,
    },
    SupervisionDecided {
        request_id: Uuid,
        verdict: SupervisionVerdict,
    },
    CheckpointSaved {
        process_id: ProcessId,
        step_index: u32,
        summary: String,
    },
    NodeOffline {
        node_id: NodeId,
        orphaned_processes: usize,
    },
    TaskMigrated {
        process_id: ProcessId,
        from_node: NodeId,
        to_node: NodeId,
        attempt: u32,
    },
    ProcessFinished {
        process_id: ProcessId,
        final_state: ProcessState,
        summary: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub graph_id: Option<Uuid>,
    pub task_id: Option<String>,
    pub actor: String,
    pub event: AuditEvent,
    pub prev_hash: String,
    pub entry_hash: String,
}
