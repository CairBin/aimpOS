use crate::ir::{ModelTier, TaskUnit};
use crate::process::{
    ArtifactFilePayload, Checkpoint, NodeCapabilities, NodeId, NodeMetrics, ProcessId, ProcessState,
};
use crate::supervision::{SupervisionRequest, SupervisionVerdict};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToKernel {
    Register {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
    },
    ModelPermitRequest {
        process_id: ProcessId,
        request_id: Uuid,
    },
    ModelCatalogUpdated {
        models: crate::ModelCatalog,
    },
    Heartbeat {
        node_id: NodeId,
        metrics: NodeMetrics,
    },
    ProcessUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_image: Option<crate::WorkspaceImage>,
        process_id: ProcessId,
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        /// Optional unified git patch produced by a remote node for kernel-side merge.
        #[serde(default)]
        patch: Option<String>,
        /// Optional earliest auto-resume timestamp when reporting `ProcessState::PausedQuota`.
        #[serde(default)]
        resume_after: Option<DateTime<Utc>>,
        /// Optional real files created/modified in the task workspace, captured before cleanup.
        #[serde(default)]
        artifact_files: Vec<ArtifactFilePayload>,
    },
    ProcessLog {
        process_id: ProcessId,
        stream: String,
        line: String,
    },
    ModelUsage {
        graph_id: Uuid,
        task_id: String,
        provider: String,
        model: String,
        tier: ModelTier,
        prompt_tokens: u64,
        completion_tokens: u64,
        latency_ms: u64,
    },
    SupervisionAsk {
        request: SupervisionRequest,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KernelToNode {
    Registered {
        session_id: Uuid,
        #[serde(default)]
        heartbeat_timeout_secs: Option<u64>,
    },
    DispatchTask {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_image: Option<crate::WorkspaceImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Box<crate::ExecutionScope>>,
        process_id: ProcessId,
        graph_id: Uuid,
        task: Box<TaskUnit>,
        resume_checkpoint: Option<Checkpoint>,
        #[serde(default)]
        upstream_outputs: BTreeMap<String, String>,
    },
    KillProcess {
        process_id: ProcessId,
        reason: String,
    },
    ModelPermitReply {
        request_id: Uuid,
        permit: ModelPermit,
    },
    ApprovalPending {
        request_id: Uuid,
    },
    SupervisionReply {
        request_id: Uuid,
        verdict: SupervisionVerdict,
    },
    /// Hot-updates a tier's primary LLM endpoint on live connected nodes without restarting.
    UpdateModelTier {
        tier: ModelTier,
        provider: String,
        model: String,
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        api_key: Option<String>,
        #[serde(default = "default_hot_rpm")]
        max_rpm: usize,
    },
    Ping,
}

fn default_hot_rpm() -> usize {
    60
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPermit {
    Granted,
    RetryAfterMs(u64),
    Denied,
}
