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
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
    },
    Heartbeat {
        node_id: NodeId,
        metrics: NodeMetrics,
    },
    ProcessUpdate {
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
    },
    DispatchTask {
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
