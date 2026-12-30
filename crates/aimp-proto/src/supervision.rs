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
    NodePolicyChanged {
        name: String,
        action: String,
        mode: String,
        revision: Uuid,
    },
    SupervisorAccountChanged {
        user_id: String,
        action: String,
        enabled: bool,
        revision: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<serde_json::Value>,
    },
    PermissionGroupChanged {
        group_id: String,
        action: String,
        affected_users: Vec<String>,
        revision: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<serde_json::Value>,
    },
    StorageQuotaExceeded {
        user_id: String,
        used_bytes: u64,
        incoming_bytes: u64,
        limit_bytes: u64,
        resource: String,
    },
    UserStoragePurged {
        user_id: String,
        deleted_objects: usize,
        reclaimed_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_objects: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<Uuid>,
    },
    StorageReconciled {
        scanned_objects: usize,
        orphaned_objects: usize,
        missing_references: usize,
        pruned_objects: usize,
        reclaimed_bytes: u64,
        operation_id: Uuid,
    },
    ControlPlaneBackupCreated {
        backup_id: Uuid,
        filename: String,
        size_bytes: u64,
        sha256: String,
        uploaded_to_oss: bool,
    },
    ConfigChanged {
        section: String,
        summary: String,
    },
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

impl AuditEvent {
    /// Classifies each audit event into a governance category for the System Admin Audit Center.
    pub fn category(&self) -> &'static str {
        match self {
            Self::SupervisorAccountChanged { .. }
            | Self::PermissionGroupChanged { .. }
            | Self::ConfigChanged { .. } => "permissions",
            Self::NodePolicyChanged { .. } | Self::NodeOffline { .. } => "nodes",
            Self::ModelInvoked { .. } | Self::ModelEscalated { .. } => "resources",
            Self::StorageQuotaExceeded { .. }
            | Self::UserStoragePurged { .. }
            | Self::StorageReconciled { .. }
            | Self::ControlPlaneBackupCreated { .. } => "storage",
            Self::GraphSubmitted { .. }
            | Self::TaskScheduled { .. }
            | Self::LeaseAcquired { .. }
            | Self::LeaseDenied { .. }
            | Self::LeaseReleased { .. }
            | Self::WorktreeCreated { .. }
            | Self::WorktreeMerged { .. }
            | Self::WorktreeConflict { .. }
            | Self::ProcessSpawned { .. }
            | Self::SupervisionRequested { .. }
            | Self::SupervisionDecided { .. }
            | Self::CheckpointSaved { .. }
            | Self::TaskMigrated { .. }
            | Self::ProcessFinished { .. } => "tasks",
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::NodePolicyChanged { .. } => "node_policy_changed",
            Self::SupervisorAccountChanged { .. } => "supervisor_account_changed",
            Self::PermissionGroupChanged { .. } => "permission_group_changed",
            Self::StorageQuotaExceeded { .. } => "storage_quota_exceeded",
            Self::UserStoragePurged { .. } => "user_storage_purged",
            Self::StorageReconciled { .. } => "storage_reconciled",
            Self::ControlPlaneBackupCreated { .. } => "control_plane_backup_created",
            Self::ConfigChanged { .. } => "config_changed",
            Self::GraphSubmitted { .. } => "graph_submitted",
            Self::TaskScheduled { .. } => "task_scheduled",
            Self::LeaseAcquired { .. } => "lease_acquired",
            Self::LeaseDenied { .. } => "lease_denied",
            Self::LeaseReleased { .. } => "lease_released",
            Self::WorktreeCreated { .. } => "worktree_created",
            Self::WorktreeMerged { .. } => "worktree_merged",
            Self::WorktreeConflict { .. } => "worktree_conflict",
            Self::ProcessSpawned { .. } => "process_spawned",
            Self::ModelInvoked { .. } => "model_invoked",
            Self::ModelEscalated { .. } => "model_escalated",
            Self::SupervisionRequested { .. } => "supervision_requested",
            Self::SupervisionDecided { .. } => "supervision_decided",
            Self::CheckpointSaved { .. } => "checkpoint_saved",
            Self::NodeOffline { .. } => "node_offline",
            Self::TaskMigrated { .. } => "task_migrated",
            Self::ProcessFinished { .. } => "process_finished",
        }
    }

    pub fn subject_user_id(&self) -> Option<&str> {
        match self {
            Self::SupervisorAccountChanged { user_id, .. }
            | Self::StorageQuotaExceeded { user_id, .. }
            | Self::UserStoragePurged { user_id, .. } => Some(user_id.as_str()),
            _ => None,
        }
    }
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
