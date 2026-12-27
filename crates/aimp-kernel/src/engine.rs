use crate::artifacts::{
    archive_task_deliverable, extract_html_document, graph_deliverable_dir,
    list_graph_deliverables, read_graph_deliverable, strip_node_prefix, GraphDeliverables,
};
use crate::milestone::{
    plan_milestone_roadmap, MilestoneProject, MilestoneStartRequest, MilestoneStatus,
};
use crate::notifier::{
    send_webhook_notification, MaskedNotificationConfigView, NotificationDeliveryResult,
    NotificationEventKind, NotificationPayload,
};
use crate::object_store::{
    build_object_store, probe_object_store, LocalObjectStore, ObjectStore, StorageProbeReport,
};
use crate::planner::{
    plan_goal_into_graph, GoalPlanRequest, GoalPlanResponse, PlannedSquadSummary,
};
use crate::scheduler::{CreateScheduleRequest, ScheduleRegistry, ScheduledJob};
use crate::store::{SqliteStateStore, StoreError, UsageRecord};
use aimp_model::{
    estimate_cost_usd, extract_origin, fetch_provider_balances, mask_secret, AimpConfig,
    ApprovalHandler, BalanceStatus, LlmProvider, ModelSlotConfig, NotificationProviderKind,
    ProviderBalanceInfo, ProviderKind, StorageBackendKind,
};
use aimp_proto::{
    ActionKind, AuditEvent, AutonomyMode, Checkpoint, IrValidationError, KernelToNode, ModelTier,
    NodeCapabilities, NodeId, NodeInfo, NodeMetrics, ProcessId, ProcessRecord, ProcessState,
    SupervisionRequest, SupervisionVerdict, TaskGraph, TaskUnit, WorkerKind,
};
use aimp_supervisor::{AuditLedger, PolicyConfig, TaskSupervisor, GENESIS_HASH};
use aimp_workspace::{GitWorktreeManager, LeaseManager, MergeCheckResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

const MAX_BUFFERED_LOGS: usize = 500;

#[derive(Debug, Error)]
pub enum KernelError {
    #[error("invalid task graph: {0}")]
    InvalidGraph(#[from] IrValidationError),
    #[error("graph not found: {0}")]
    GraphNotFound(Uuid),
    #[error("process not found: {0}")]
    ProcessNotFound(ProcessId),
    #[error("pending approval request not found: {0}")]
    ApprovalNotFound(Uuid),
    #[error("supervisor initialization error: {0}")]
    SupervisorInit(String),
    #[error("persistence error: {0}")]
    Store(#[from] StoreError),
    #[error("goal planning error: {0}")]
    PlanningFailed(String),
    #[error("invalid runtime configuration: {0}")]
    InvalidConfig(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingHumanApproval {
    pub request_id: Uuid,
    pub graph_id: Uuid,
    pub task_id: String,
    pub process_id: ProcessId,
    pub node_id: NodeId,
    pub worker_model: String,
    pub action_kind: ActionKind,
    pub payload: String,
    pub diff_preview: Option<String>,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveLogEntry {
    pub timestamp: DateTime<Utc>,
    pub process_id: Option<ProcessId>,
    pub task_id: Option<String>,
    pub stream: String,
    pub line: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCostBreakdown {
    pub provider: String,
    pub model: String,
    pub calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub avg_latency_ms: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostSummary {
    pub total_calls: usize,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_tokens: u64,
    pub total_estimated_cost_usd: f64,
    pub by_model: Vec<ModelCostBreakdown>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterOverview {
    pub persistence: String,
    #[serde(default)]
    pub storage_backend: String,
    #[serde(default)]
    pub db_size_bytes: u64,
    pub supervisor_model: String,
    pub supervisor_llm_active: bool,
    pub nodes_online: usize,
    pub graphs_total: usize,
    pub processes_total: usize,
    pub processes_by_state: BTreeMap<String, usize>,
    pub active_leases: usize,
    pub pending_approvals: usize,
    pub total_tokens: u64,
    pub total_estimated_cost_usd: f64,
    pub audit_records: usize,
    pub audit_verified: bool,
    pub audit_head_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessOutputResponse {
    pub process_id: ProcessId,
    pub task_id: String,
    pub output: String,
    pub artifact_uri: Option<String>,
    pub html_artifact_uri: Option<String>,
    pub output_bytes: Option<u64>,
    pub storage_backend: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageMigrationReport {
    pub migrated_processes: usize,
    pub bytes_offloaded: u64,
    pub db_size_before_bytes: u64,
    pub db_size_after_bytes: u64,
    pub storage_backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskUnitSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub model_tier: ModelTier,
    pub worker_kind: String,
    pub runtime_kind: String,
    pub has_worktree: bool,
    #[serde(default)]
    pub lock_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcReport {
    pub reclaimed_supervisors: usize,
    pub offloaded_outputs: usize,
    pub archived_graphs: usize,
    pub active_supervisors: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSummary {
    pub graph_id: Uuid,
    pub title: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub autonomy: AutonomyMode,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub deliverable_dir: Option<String>,
    pub total_units: usize,
    pub completed_units: usize,
    #[serde(default)]
    pub units: Vec<TaskUnitSummary>,
    pub processes: Vec<ProcessRecord>,
}

fn default_true_follow_up() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowUpRequest {
    pub instruction: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub autonomy: Option<AutonomyMode>,
    #[serde(default)]
    pub max_squads: Option<usize>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    #[serde(default = "default_true_follow_up")]
    pub auto_dispatch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaskedModelSlotView {
    pub tier: String,
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub key_configured: bool,
    pub key_masked: Option<String>,
    pub max_rpm: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaskedStorageConfigView {
    pub backend: StorageBackendKind,
    pub active_label: String,
    pub local_dir: String,
    pub inline_preview_chars: usize,
    pub endpoint: Option<String>,
    pub bucket: Option<String>,
    pub region: Option<String>,
    pub prefix: String,
    pub auth_scheme: Option<String>,
    pub path_style: bool,
    pub public_base_url: Option<String>,
    pub credentials_configured: bool,
    pub access_key_masked: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfigView {
    pub config_source: String,
    pub supervisor_model: String,
    pub supervisor_llm_active: bool,
    pub models: Vec<MaskedModelSlotView>,
    pub storage: MaskedStorageConfigView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageHotUpdateRequest {
    pub backend: StorageBackendKind,
    #[serde(default)]
    pub local_dir: Option<String>,
    #[serde(default)]
    pub inline_preview_chars: Option<usize>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub auth_scheme: Option<String>,
    #[serde(default)]
    pub path_style: Option<bool>,
    #[serde(default)]
    pub public_base_url: Option<String>,
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub access_key_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageHotUpdateResponse {
    pub config: RuntimeConfigView,
    pub probe: StorageProbeReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorHotUpdateRequest {
    #[serde(default)]
    pub supervisor_model: Option<String>,
    #[serde(default)]
    pub inline_preview_chars: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub category: String,
    pub name: String,
    pub status: DoctorStatus,
    pub latency_ms: Option<u64>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub generated_at: DateTime<Utc>,
    pub checks: Vec<DoctorCheck>,
    pub balances: Vec<ProviderBalanceInfo>,
    pub storage_probe: StorageProbeReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeJoinCommandInfo {
    pub kernel_ws_url: String,
    pub lan_ip: String,
    pub auth_enabled: bool,
    pub command: String,
    pub wsl_command: String,
    pub docker_command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelTierHotUpdateRequest {
    /// One of: "supervisor" | "weak" | "medium" | "strong"
    pub tier: String,
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub max_rpm: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProbeResult {
    pub tier: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationHotUpdateRequest {
    pub enabled: bool,
    pub provider: NotificationProviderKind,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub notify_on_complete: Option<bool>,
    #[serde(default)]
    pub notify_on_failure: Option<bool>,
    #[serde(default)]
    pub notify_on_approval: Option<bool>,
    #[serde(default)]
    pub notify_on_low_balance: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetItem {
    pub process_id: ProcessId,
    pub graph_id: Uuid,
    pub graph_title: String,
    pub version_family: String,
    pub version_tag: String,
    pub task_id: String,
    pub task_name: String,
    pub state: ProcessState,
    pub artifact_uri: Option<String>,
    pub html_artifact_uri: Option<String>,
    pub output_bytes: Option<u64>,
    pub has_html: bool,
    pub preview: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetDiffRequest {
    pub left_process_id: ProcessId,
    pub right_process_id: ProcessId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Equal,
    Added,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub left_line: Option<usize>,
    pub right_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetDiffStats {
    pub added_lines: usize,
    pub removed_lines: usize,
    pub unchanged_lines: usize,
    pub left_bytes: usize,
    pub right_bytes: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetDiffResponse {
    pub left: AssetItem,
    pub right: AssetItem,
    pub stats: AssetDiffStats,
    pub diff_lines: Vec<DiffLine>,
    pub left_text: String,
    pub right_text: String,
    pub left_html: Option<String>,
    pub right_html: Option<String>,
}

struct ConnectedNode {
    info: NodeInfo,
    tx: mpsc::UnboundedSender<KernelToNode>,
}

struct KernelInner {
    nodes: RwLock<HashMap<NodeId, ConnectedNode>>,
    graphs: RwLock<HashMap<Uuid, TaskGraph>>,
    archived_graphs: RwLock<HashSet<Uuid>>,
    milestones: RwLock<HashMap<Uuid, MilestoneProject>>,
    processes: RwLock<HashMap<ProcessId, ProcessRecord>>,
    task_units: RwLock<HashMap<ProcessId, TaskUnit>>,
    supervisors: RwLock<HashMap<String, TaskSupervisor>>,
    pending_approvals: RwLock<HashMap<Uuid, PendingHumanApproval>>,
    logs: RwLock<VecDeque<LiveLogEntry>>,
    log_tx: broadcast::Sender<LiveLogEntry>,
    usage: RwLock<Vec<UsageRecord>>,
    leases: LeaseManager,
    audit: AuditLedger,
    store: Option<SqliteStateStore>,
    deliverables_root: PathBuf,
    object_store: RwLock<Arc<dyn ObjectStore>>,
    inline_preview_chars: RwLock<usize>,
    recent_full_outputs: RwLock<HashMap<ProcessId, String>>,
    strong_provider: RwLock<Option<Arc<dyn LlmProvider>>>,
    supervisor_model: RwLock<String>,
    runtime_config: RwLock<AimpConfig>,
    config_source: RwLock<String>,
    public_bind_addr: RwLock<String>,
    auth_enabled: RwLock<bool>,
    balance_cache: RwLock<Option<(DateTime<Utc>, Vec<ProviderBalanceInfo>)>>,
    schedules: ScheduleRegistry,
}

/// Distributed AI OS Control Plane:
/// - Schedules TaskGraph DAGs across heterogeneous nodes
/// - Persists state machine, checkpoints & token/cost usage ledger to SQLite (WAL mode)
/// - Enforces distributed resource leases & cross-machine Git patch merges
/// - Relays messages over reverse WebSockets (NAT traversal) with live log broadcast
/// - Supports Human-in-the-Loop approval queues when Supervisors escalate uncertain actions
/// - Binds an autonomous TaskSupervisor & SHA-256 AuditLedger to every task
#[derive(Clone)]
pub struct KernelEngine {
    inner: Arc<KernelInner>,
}

impl KernelEngine {
    pub fn new(
        audit: AuditLedger,
        strong_provider: Option<Arc<dyn LlmProvider>>,
        supervisor_model: impl Into<String>,
    ) -> Self {
        let (log_tx, _) = broadcast::channel(256);
        let deliverables_root = std::env::temp_dir()
            .join(format!("aimp-deliverables-{}", Uuid::new_v4().simple()));
        let default_obj_store: Arc<dyn ObjectStore> =
            Arc::new(LocalObjectStore::new(&deliverables_root));
        Self {
            inner: Arc::new(KernelInner {
                nodes: RwLock::new(HashMap::new()),
                graphs: RwLock::new(HashMap::new()),
                archived_graphs: RwLock::new(HashSet::new()),
                milestones: RwLock::new(HashMap::new()),
                processes: RwLock::new(HashMap::new()),
                task_units: RwLock::new(HashMap::new()),
                supervisors: RwLock::new(HashMap::new()),
                pending_approvals: RwLock::new(HashMap::new()),
                logs: RwLock::new(VecDeque::with_capacity(MAX_BUFFERED_LOGS)),
                log_tx,
                usage: RwLock::new(Vec::new()),
                leases: LeaseManager::new(),
                audit,
                store: None,
                deliverables_root,
                object_store: RwLock::new(default_obj_store),
                inline_preview_chars: RwLock::new(240),
                recent_full_outputs: RwLock::new(HashMap::new()),
                strong_provider: RwLock::new(strong_provider),
                supervisor_model: RwLock::new(supervisor_model.into()),
                runtime_config: RwLock::new(AimpConfig::default()),
                config_source: RwLock::new("<defaults>".to_string()),
                public_bind_addr: RwLock::new("127.0.0.1:7070".to_string()),
                auth_enabled: RwLock::new(false),
                balance_cache: RwLock::new(None),
                schedules: ScheduleRegistry::in_memory(),
            }),
        }
    }

    pub fn open_sqlite(
        db_path: impl AsRef<Path>,
        audit: AuditLedger,
        strong_provider: Option<Arc<dyn LlmProvider>>,
        supervisor_model: impl Into<String>,
    ) -> Result<Self, KernelError> {
        let store = SqliteStateStore::open(db_path)?;
        Self::from_store(store, audit, strong_provider, supervisor_model)
    }

    pub fn from_store(
        store: SqliteStateStore,
        audit: AuditLedger,
        strong_provider: Option<Arc<dyn LlmProvider>>,
        supervisor_model: impl Into<String>,
    ) -> Result<Self, KernelError> {
        let supervisor_model = supervisor_model.into();
        let snapshot = store.load_all()?;

        let mut processes = snapshot.processes;
        let mut supervisors = HashMap::new();
        let mut recovered_orphans = 0usize;

        for (pid, proc) in processes.iter_mut() {
            if matches!(
                proc.state,
                ProcessState::Scheduled
                    | ProcessState::Running
                    | ProcessState::WaitingApproval
                    | ProcessState::Migrating
            ) {
                proc.state = ProcessState::Orphaned;
                proc.updated_at = Utc::now();
                store.update_process_record(proc)?;
                recovered_orphans += 1;
            }

            if !proc.state.is_terminal() {
                if let Some(unit) = snapshot.task_units.get(pid) {
                    let sup = TaskSupervisor::new(
                        unit.id.clone(),
                        unit.description.clone(),
                        unit.acceptance.clone(),
                        PolicyConfig {
                            budget: unit.budget.clone(),
                            ..PolicyConfig::default()
                        },
                        strong_provider.clone(),
                        supervisor_model.clone(),
                        audit.clone(),
                    )
                    .map_err(|e| KernelError::SupervisorInit(e.to_string()))?;
                    supervisors.insert(format!("{}:{}", proc.graph_id, unit.id), sup);
                }
            }
        }

        if recovered_orphans > 0 {
            info!(
                recovered_orphans,
                db = store.path_label(),
                "recovered interrupted processes from SQLite as Orphaned"
            );
        }

        let (log_tx, _) = broadcast::channel(256);
        let deliverables_root = if store.path_label().contains("memory") {
            std::env::temp_dir().join(format!("aimp-deliverables-{}", Uuid::new_v4().simple()))
        } else {
            PathBuf::from("deliverables")
        };
        let default_obj_store: Arc<dyn ObjectStore> =
            Arc::new(LocalObjectStore::new(&deliverables_root));
        let schedules = if store.path_label().contains("memory") {
            ScheduleRegistry::in_memory()
        } else {
            ScheduleRegistry::open_file("aimp-schedules.json")
        };
        Ok(Self {
            inner: Arc::new(KernelInner {
                nodes: RwLock::new(HashMap::new()),
                graphs: RwLock::new(snapshot.graphs),
                archived_graphs: RwLock::new(HashSet::new()),
                milestones: RwLock::new(HashMap::new()),
                processes: RwLock::new(processes),
                task_units: RwLock::new(snapshot.task_units),
                supervisors: RwLock::new(supervisors),
                pending_approvals: RwLock::new(HashMap::new()),
                logs: RwLock::new(VecDeque::with_capacity(MAX_BUFFERED_LOGS)),
                log_tx,
                usage: RwLock::new(snapshot.usage_records),
                leases: LeaseManager::new(),
                audit,
                store: Some(store),
                deliverables_root,
                object_store: RwLock::new(default_obj_store),
                inline_preview_chars: RwLock::new(240),
                recent_full_outputs: RwLock::new(HashMap::new()),
                strong_provider: RwLock::new(strong_provider),
                supervisor_model: RwLock::new(supervisor_model),
                runtime_config: RwLock::new(AimpConfig::default()),
                config_source: RwLock::new("<defaults>".to_string()),
                public_bind_addr: RwLock::new("127.0.0.1:7070".to_string()),
                auth_enabled: RwLock::new(false),
                balance_cache: RwLock::new(None),
                schedules,
            }),
        })
    }

    pub fn set_runtime_endpoint_info(&self, bind_addr: impl Into<String>, auth_enabled: bool) {
        *self.inner.public_bind_addr.write().unwrap() = bind_addr.into();
        *self.inner.auth_enabled.write().unwrap() = auth_enabled;
    }

    pub fn current_strong_provider(&self) -> Option<Arc<dyn LlmProvider>> {
        self.inner.strong_provider.read().unwrap().clone()
    }

    /// Attaches the loaded `AimpConfig` to the kernel for masked runtime inspection,
    /// provider balance polling, and live storage/model hot-reconfiguration.
    pub fn attach_runtime_config(&self, cfg: AimpConfig, source: Option<String>) {
        *self.inner.runtime_config.write().unwrap() = cfg;
        *self.inner.config_source.write().unwrap() =
            source.unwrap_or_else(|| "<defaults>".to_string());
        *self.inner.balance_cache.write().unwrap() = None;
    }

    pub fn current_supervisor_model(&self) -> String {
        self.inner.supervisor_model.read().unwrap().clone()
    }

    /// Configures a custom Data-Plane ObjectStore (e.g. Aliyun OSS / S3 / MinIO or Local FS)
    /// and sets the maximum inline preview length retained inside SQLite.
    pub fn set_object_store(&self, store: Arc<dyn ObjectStore>, inline_preview_chars: usize) {
        *self.inner.object_store.write().unwrap() = store;
        *self.inner.inline_preview_chars.write().unwrap() = inline_preview_chars.max(64);
    }

    pub fn object_store(&self) -> Arc<dyn ObjectStore> {
        self.inner.object_store.read().unwrap().clone()
    }

    pub fn audit(&self) -> &AuditLedger {
        &self.inner.audit
    }

    pub fn leases(&self) -> &LeaseManager {
        &self.inner.leases
    }

    pub fn push_log(
        &self,
        process_id: Option<ProcessId>,
        task_id: Option<String>,
        stream: impl Into<String>,
        line: impl Into<String>,
    ) {
        let entry = LiveLogEntry {
            timestamp: Utc::now(),
            process_id,
            task_id,
            stream: stream.into(),
            line: line.into(),
        };
        {
            let mut logs = self.inner.logs.write().unwrap();
            if logs.len() >= MAX_BUFFERED_LOGS {
                logs.pop_front();
            }
            logs.push_back(entry.clone());
        }
        let _ = self.inner.log_tx.send(entry);
    }

    pub fn recent_logs(&self) -> Vec<LiveLogEntry> {
        self.inner.logs.read().unwrap().iter().cloned().collect()
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<LiveLogEntry> {
        self.inner.log_tx.subscribe()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_model_usage(
        &self,
        graph_id: Option<Uuid>,
        task_id: Option<String>,
        provider: String,
        model: String,
        tier: ModelTier,
        prompt_tokens: u64,
        completion_tokens: u64,
        latency_ms: u64,
    ) {
        let estimated_cost_usd = estimate_cost_usd(&model, prompt_tokens, completion_tokens);
        let rec = UsageRecord {
            timestamp: Utc::now(),
            graph_id,
            task_id: task_id.clone(),
            provider: provider.clone(),
            model: model.clone(),
            tier: format!("{tier:?}").to_lowercase(),
            prompt_tokens,
            completion_tokens,
            latency_ms,
            estimated_cost_usd,
        };
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.record_usage(&rec) {
                warn!("failed to persist usage record: {err}");
            }
        }
        self.inner.usage.write().unwrap().push(rec);
        let _ = self.inner.audit.append(
            graph_id,
            task_id,
            format!("model:{model}"),
            AuditEvent::ModelInvoked {
                provider,
                model,
                tier,
                prompt_tokens,
                completion_tokens,
                latency_ms,
            },
        );
    }

    pub fn cost_summary(&self) -> CostSummary {
        let records = self.inner.usage.read().unwrap();
        let mut total_prompt = 0u64;
        let mut total_completion = 0u64;
        let mut total_cost = 0.0f64;

        #[derive(Default)]
        struct Acc {
            calls: usize,
            pt: u64,
            ct: u64,
            lat: u64,
            cost: f64,
        }

        let mut grouped: BTreeMap<(String, String), Acc> = BTreeMap::new();
        for r in records.iter() {
            total_prompt += r.prompt_tokens;
            total_completion += r.completion_tokens;
            total_cost += r.estimated_cost_usd;
            let entry = grouped
                .entry((r.provider.clone(), r.model.clone()))
                .or_default();
            entry.calls += 1;
            entry.pt += r.prompt_tokens;
            entry.ct += r.completion_tokens;
            entry.lat += r.latency_ms;
            entry.cost += r.estimated_cost_usd;
        }

        let by_model = grouped
            .into_iter()
            .map(|((provider, model), acc)| ModelCostBreakdown {
                provider,
                model,
                calls: acc.calls,
                prompt_tokens: acc.pt,
                completion_tokens: acc.ct,
                avg_latency_ms: if acc.calls > 0 {
                    acc.lat / acc.calls as u64
                } else {
                    0
                },
                estimated_cost_usd: acc.cost,
            })
            .collect();

        CostSummary {
            total_calls: records.len(),
            total_prompt_tokens: total_prompt,
            total_completion_tokens: total_completion,
            total_tokens: total_prompt + total_completion,
            total_estimated_cost_usd: total_cost,
            by_model,
        }
    }

    fn persist_process_update(&self, record: &ProcessRecord) {
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.update_process_record(record) {
                warn!("failed to persist process update {}: {err}", record.process_id);
            }
        }
    }

    pub fn register_node(
        &self,
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
        tx: mpsc::UnboundedSender<KernelToNode>,
    ) -> Uuid {
        let session_id = Uuid::new_v4();
        let info = NodeInfo {
            node_id: node_id.clone(),
            name: name.clone(),
            capabilities,
            metrics,
            last_heartbeat: Utc::now(),
            online: true,
        };
        if let Some(store) = &self.inner.store {
            let _ = store.save_node_snapshot(&info);
        }
        self.inner
            .nodes
            .write()
            .unwrap()
            .insert(node_id.clone(), ConnectedNode { info, tx });
        info!(%node_id, %session_id, "node registered with kernel relay");
        self.push_log(
            None,
            None,
            "kernel",
            format!("node '{name}' ({node_id}) connected to relay"),
        );
        self.schedule_ready_tasks();
        session_id
    }

    pub fn heartbeat(&self, node_id: &str, metrics: NodeMetrics) {
        if let Some(node) = self.inner.nodes.write().unwrap().get_mut(node_id) {
            node.info.metrics = metrics;
            node.info.last_heartbeat = Utc::now();
            node.info.online = true;
            if let Some(store) = &self.inner.store {
                let _ = store.save_node_snapshot(&node.info);
            }
        }
    }

    pub fn mark_node_offline(&self, node_id: &str) -> usize {
        {
            let mut nodes = self.inner.nodes.write().unwrap();
            if let Some(node) = nodes.get_mut(node_id) {
                node.info.online = false;
                if let Some(store) = &self.inner.store {
                    let _ = store.save_node_snapshot(&node.info);
                }
            }
            nodes.remove(node_id);
        }

        // Remove any stale human approvals belonging to the disconnected node.
        self.inner
            .pending_approvals
            .write()
            .unwrap()
            .retain(|_, a| a.node_id != node_id);

        let mut orphaned = Vec::new();
        {
            let mut procs = self.inner.processes.write().unwrap();
            for proc in procs.values_mut() {
                if proc.node_id.as_deref() == Some(node_id) && !proc.state.is_terminal() {
                    proc.state = ProcessState::Orphaned;
                    proc.updated_at = Utc::now();
                    orphaned.push(proc.clone());
                }
            }
        }

        for proc in &orphaned {
            self.persist_process_update(proc);
            let owner = format!("proc:{}", proc.process_id);
            let released = self.inner.leases.release_owner(&owner);
            for lease in released {
                let _ = self.inner.audit.append(
                    Some(proc.graph_id),
                    Some(proc.task_id.clone()),
                    "kernel",
                    AuditEvent::LeaseReleased {
                        lease_id: lease.lease_id,
                        owner: lease.owner,
                    },
                );
            }
        }

        let _ = self.inner.audit.append(
            None,
            None,
            "kernel",
            AuditEvent::NodeOffline {
                node_id: node_id.to_string(),
                orphaned_processes: orphaned.len(),
            },
        );
        self.push_log(
            None,
            None,
            "kernel",
            format!("node '{node_id}' went offline (orphaned={})", orphaned.len()),
        );

        if !orphaned.is_empty() {
            warn!(
                %node_id,
                orphaned = orphaned.len(),
                "node went offline; scheduling failover migration"
            );
            self.schedule_ready_tasks();
        }
        orphaned.len()
    }

    pub fn submit_graph(&self, graph: TaskGraph) -> Result<Vec<ProcessRecord>, KernelError> {
        graph.validate()?;

        let graph_id = graph.graph_id;
        if let Some(store) = &self.inner.store {
            store.save_graph(&graph)?;
        }

        let _ = self.inner.audit.append(
            Some(graph_id),
            None,
            "compiler",
            AuditEvent::GraphSubmitted {
                title: graph.title.clone(),
                unit_count: graph.units.len(),
            },
        );
        self.push_log(
            None,
            None,
            "kernel",
            format!(
                "submitted graph '{}' ({} units)",
                graph.title,
                graph.units.len()
            ),
        );

        let now = Utc::now();
        for unit in &graph.units {
            let pid = Uuid::new_v4();
            let rec = ProcessRecord {
                process_id: pid,
                graph_id,
                task_id: unit.id.clone(),
                node_id: None,
                container_id: None,
                state: ProcessState::Pending,
                active_tier: unit.model_tier,
                attempt: 0,
                checkpoint: None,
                output: None,
                artifact_uri: None,
                html_artifact_uri: None,
                output_bytes: None,
                error: None,
                created_at: now,
                updated_at: now,
            };

            let policy_cfg = PolicyConfig {
                budget: unit.budget.clone(),
                ..PolicyConfig::default()
            };
            let sup = TaskSupervisor::new(
                unit.id.clone(),
                unit.description.clone(),
                unit.acceptance.clone(),
                policy_cfg,
                self.current_strong_provider(),
                self.current_supervisor_model(),
                self.inner.audit.clone(),
            )
            .map_err(|e| KernelError::SupervisorInit(e.to_string()))?;

            if let Some(store) = &self.inner.store {
                store.save_process(&rec, unit)?;
            }

            self.inner
                .supervisors
                .write()
                .unwrap()
                .insert(format!("{graph_id}:{}", unit.id), sup);
            self.inner
                .task_units
                .write()
                .unwrap()
                .insert(pid, unit.clone());
            self.inner.processes.write().unwrap().insert(pid, rec);
        }

        self.inner.graphs.write().unwrap().insert(graph_id, graph);
        self.schedule_ready_tasks();

        Ok(self.graph_processes(graph_id))
    }

    pub fn kill_process(
        &self,
        process_id: ProcessId,
        reason: impl Into<String>,
    ) -> Result<ProcessRecord, KernelError> {
        let reason = reason.into();
        let (updated, assigned_node) = {
            let mut procs = self.inner.processes.write().unwrap();
            let proc = procs
                .get_mut(&process_id)
                .ok_or(KernelError::ProcessNotFound(process_id))?;
            let node_id = proc.node_id.clone();
            proc.state = ProcessState::Killed;
            proc.error = Some(reason.clone());
            proc.updated_at = Utc::now();
            (proc.clone(), node_id)
        };

        self.inner
            .pending_approvals
            .write()
            .unwrap()
            .retain(|_, a| a.process_id != process_id);

        self.persist_process_update(&updated);

        if let Some(nid) = assigned_node {
            if let Some(node) = self.inner.nodes.write().unwrap().get_mut(&nid) {
                node.info.metrics.active_processes =
                    node.info.metrics.active_processes.saturating_sub(1);
                let _ = node.tx.send(KernelToNode::KillProcess {
                    process_id,
                    reason: reason.clone(),
                });
            }
        }

        let owner = format!("proc:{process_id}");
        for lease in self.inner.leases.release_owner(&owner) {
            let _ = self.inner.audit.append(
                Some(updated.graph_id),
                Some(updated.task_id.clone()),
                "kernel",
                AuditEvent::LeaseReleased {
                    lease_id: lease.lease_id,
                    owner: lease.owner,
                },
            );
        }

        let _ = self.inner.audit.append(
            Some(updated.graph_id),
            Some(updated.task_id.clone()),
            "operator",
            AuditEvent::ProcessFinished {
                process_id,
                final_state: ProcessState::Killed,
                summary: reason.clone(),
            },
        );
        self.push_log(
            Some(process_id),
            Some(updated.task_id.clone()),
            "kernel",
            format!("process killed: {reason}"),
        );

        self.schedule_ready_tasks();
        Ok(updated)
    }

    pub fn schedule_ready_tasks(&self) {
        let candidates: Vec<(ProcessId, Uuid, String, Option<NodeId>, bool)> = {
            let procs = self.inner.processes.read().unwrap();
            let mut completed_by_graph: HashMap<Uuid, HashSet<String>> = HashMap::new();
            for p in procs.values() {
                if p.state == ProcessState::Completed {
                    completed_by_graph
                        .entry(p.graph_id)
                        .or_default()
                        .insert(p.task_id.clone());
                }
            }

            let units = self.inner.task_units.read().unwrap();
            let mut ready = Vec::new();
            for p in procs.values() {
                let is_orphan = p.state == ProcessState::Orphaned;
                if p.state != ProcessState::Pending && !is_orphan {
                    continue;
                }
                if let Some(unit) = units.get(&p.process_id) {
                    let completed = completed_by_graph.get(&p.graph_id);
                    let deps_met = unit
                        .depends_on
                        .iter()
                        .all(|d| completed.map(|s| s.contains(d)).unwrap_or(false));
                    if deps_met {
                        ready.push((
                            p.process_id,
                            p.graph_id,
                            p.task_id.clone(),
                            p.node_id.clone(),
                            is_orphan,
                        ));
                    }
                }
            }
            ready
        };

        for (pid, graph_id, task_id, prev_node, is_orphan) in candidates {
            let Some(unit) = self.inner.task_units.read().unwrap().get(&pid).cloned() else {
                continue;
            };
            let required_runtime = unit.runtime.kind();

            let selected = {
                let mut nodes = self.inner.nodes.write().unwrap();
                let best_id = nodes
                    .values()
                    .filter(|n| {
                        n.info.online
                            && n.info.capabilities.runtimes.contains(&required_runtime)
                            && n.info.metrics.active_processes < n.info.metrics.max_processes
                            && unit
                                .required_labels
                                .iter()
                                .all(|(k, v)| n.info.capabilities.labels.get(k) == Some(v))
                    })
                    .max_by(|a, b| {
                        let score = |m: &NodeMetrics| -> f32 {
                            (100.0 - m.cpu_usage_pct)
                                + (m.free_memory_mb as f32 / 256.0)
                                - (m.active_processes as f32 * 15.0)
                        };
                        score(&a.info.metrics)
                            .partial_cmp(&score(&b.info.metrics))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|n| n.info.node_id.clone());

                if let Some(nid) = best_id {
                    let owner = format!("proc:{pid}");
                    match self.inner.leases.acquire_batch(&owner, &unit.resource_claims) {
                        Ok(leases) => {
                            for lease in leases {
                                let _ = self.inner.audit.append(
                                    Some(graph_id),
                                    Some(task_id.clone()),
                                    "kernel",
                                    AuditEvent::LeaseAcquired {
                                        lease_id: lease.lease_id,
                                        resource: lease.resource_id(),
                                        owner: lease.owner,
                                    },
                                );
                            }
                            let node = nodes.get_mut(&nid).unwrap();
                            node.info.metrics.active_processes += 1;
                            Some((nid, node.tx.clone()))
                        }
                        Err(err) => {
                            let _ = self.inner.audit.append(
                                Some(graph_id),
                                Some(task_id.clone()),
                                "kernel",
                                AuditEvent::LeaseDenied {
                                    resource: format!("{:?}", unit.resource_claims),
                                    owner,
                                    reason: err.to_string(),
                                },
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            };

            if let Some((target_node, tx)) = selected {
                let updated_proc = {
                    let mut procs = self.inner.processes.write().unwrap();
                    let p = procs.get_mut(&pid).unwrap();
                    p.node_id = Some(target_node.clone());
                    p.state = if is_orphan {
                        ProcessState::Migrating
                    } else {
                        ProcessState::Scheduled
                    };
                    p.attempt += 1;
                    p.updated_at = Utc::now();
                    p.clone()
                };

                self.persist_process_update(&updated_proc);

                if is_orphan {
                    let from = prev_node.unwrap_or_else(|| "recovered-state".to_string());
                    let _ = self.inner.audit.append(
                        Some(graph_id),
                        Some(task_id.clone()),
                        "kernel",
                        AuditEvent::TaskMigrated {
                            process_id: pid,
                            from_node: from.clone(),
                            to_node: target_node.clone(),
                            attempt: updated_proc.attempt,
                        },
                    );
                    self.push_log(
                        Some(pid),
                        Some(task_id.clone()),
                        "scheduler",
                        format!("migrated task from {from} -> {target_node}"),
                    );
                } else {
                    let _ = self.inner.audit.append(
                        Some(graph_id),
                        Some(task_id.clone()),
                        "kernel",
                        AuditEvent::TaskScheduled {
                            process_id: pid,
                            node_id: target_node.clone(),
                            model_tier: unit.model_tier,
                            attempt: updated_proc.attempt,
                        },
                    );
                    self.push_log(
                        Some(pid),
                        Some(task_id.clone()),
                        "scheduler",
                        format!("dispatched to {target_node} (tier={:?})", unit.model_tier),
                    );
                }

                let dep_count = unit.depends_on.len().max(1);
                let per_dep_budget = (12_000 / dep_count).max(3_000);
                let upstream_outputs: BTreeMap<String, String> = {
                    let procs = self.inner.processes.read().unwrap();
                    let recent = self.inner.recent_full_outputs.read().unwrap();
                    let mut map = BTreeMap::new();
                    for dep_id in &unit.depends_on {
                        if let Some(dep_proc) = procs
                            .values()
                            .find(|p| p.graph_id == graph_id && &p.task_id == dep_id)
                        {
                            let raw_opt = recent
                                .get(&dep_proc.process_id)
                                .or(dep_proc.output.as_ref());
                            if let Some(out) = raw_opt {
                                map.insert(
                                    dep_id.clone(),
                                    compact_upstream_output(out, per_dep_budget),
                                );
                            }
                        }
                    }
                    map
                };

                let _ = tx.send(KernelToNode::DispatchTask {
                    process_id: pid,
                    graph_id,
                    task: Box::new(unit),
                    resume_checkpoint: updated_proc.checkpoint,
                    upstream_outputs,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_process_update(
        &self,
        node_id: &str,
        process_id: ProcessId,
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
    ) {
        let mut updated_record = None;
        let mut became_terminal = false;

        {
            let mut procs = self.inner.processes.write().unwrap();
            if let Some(proc) = procs.get_mut(&process_id) {
                let was_terminal = proc.state.is_terminal();
                proc.state = state;
                if let Some(cid) = container_id.clone() {
                    proc.container_id = Some(cid);
                }
                if let Some(cp) = checkpoint.clone() {
                    let _ = self.inner.audit.append(
                        Some(proc.graph_id),
                        Some(proc.task_id.clone()),
                        node_id,
                        AuditEvent::CheckpointSaved {
                            process_id,
                            step_index: cp.step_index,
                            summary: cp.summary.clone(),
                        },
                    );
                    self.push_log(
                        Some(process_id),
                        Some(proc.task_id.clone()),
                        "checkpoint",
                        cp.summary.clone(),
                    );
                    proc.checkpoint = Some(cp);
                }
                if output.is_some() {
                    proc.output = output.clone();
                }
                if error.is_some() {
                    proc.error = error.clone();
                }
                proc.updated_at = Utc::now();
                updated_record = Some(proc.clone());
                if !was_terminal && state.is_terminal() {
                    became_terminal = true;
                }
            }
        }

        if let Some(rec) = updated_record {
            self.persist_process_update(&rec);
            let graph_id = rec.graph_id;
            let task_id = rec.task_id;

            if let Some(cid) = container_id {
                if state == ProcessState::Running {
                    let _ = self.inner.audit.append(
                        Some(graph_id),
                        Some(task_id.clone()),
                        node_id,
                        AuditEvent::ProcessSpawned {
                            process_id,
                            runtime: "cluster-node".into(),
                            container_id: cid,
                        },
                    );
                }
            }

            if became_terminal {
                // Reclaim per-task Supervisor memory immediately once process reaches terminal state.
                self.inner
                    .supervisors
                    .write()
                    .unwrap()
                    .remove(&format!("{graph_id}:{task_id}"));

                if state == ProcessState::Completed && rec.artifact_uri.is_none() {
                    if let Some(ref out_text) = output {
                        if !out_text.trim().is_empty() {
                            let meta = self.inner.graphs.read().unwrap().get(&graph_id).map(|g| {
                                let idx = g
                                    .units
                                    .iter()
                                    .position(|u| u.id == task_id)
                                    .unwrap_or(0);
                                (g.title.clone(), idx)
                            });
                            if let Some((g_title, unit_idx)) = meta {
                                if let Ok(written) = archive_task_deliverable(
                                    &self.inner.deliverables_root,
                                    graph_id,
                                    &g_title,
                                    unit_idx,
                                    &task_id,
                                    out_text,
                                ) {
                                    let names: Vec<_> =
                                        written.iter().map(|f| f.filename.as_str()).collect();
                                    self.push_log(
                                        Some(process_id),
                                        Some(task_id.clone()),
                                        "deliverable",
                                        format!("archived to disk: {}", names.join(", ")),
                                    );
                                }
                            }
                        }
                    }
                }

                if let Some(node) = self.inner.nodes.write().unwrap().get_mut(node_id) {
                    node.info.metrics.active_processes =
                        node.info.metrics.active_processes.saturating_sub(1);
                }
                let owner = format!("proc:{process_id}");
                for lease in self.inner.leases.release_owner(&owner) {
                    let _ = self.inner.audit.append(
                        Some(graph_id),
                        Some(task_id.clone()),
                        "kernel",
                        AuditEvent::LeaseReleased {
                            lease_id: lease.lease_id,
                            owner: lease.owner,
                        },
                    );
                }
                let summary: String = error
                    .or(output)
                    .unwrap_or_else(|| format!("{state:?}"))
                    .chars()
                    .take(200)
                    .collect();
                let _ = self.inner.audit.append(
                    Some(graph_id),
                    Some(task_id.clone()),
                    node_id,
                    AuditEvent::ProcessFinished {
                        process_id,
                        final_state: state,
                        summary: summary.clone(),
                    },
                );
                self.push_log(
                    Some(process_id),
                    Some(task_id),
                    "kernel",
                    format!("finished state={state:?}: {summary}"),
                );
                self.schedule_ready_tasks();
                self.maybe_advance_milestone(graph_id);
                self.maybe_notify_graph_terminal(graph_id);
            }
        }
    }

    /// Applies an optional cross-machine Git patch returned by a remote node onto the kernel's
    /// canonical repository before finalizing `ProcessUpdate`.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_process_update_with_patch(
        &self,
        node_id: &str,
        process_id: ProcessId,
        mut state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        mut output: Option<String>,
        mut error: Option<String>,
        patch: Option<String>,
    ) {
        if state == ProcessState::Completed {
            if let Some(patch_str) = patch.filter(|p| !p.trim().is_empty()) {
                let unit_opt = self
                    .inner
                    .task_units
                    .read()
                    .unwrap()
                    .get(&process_id)
                    .cloned();
                if let Some(unit) = unit_opt {
                    if let Some(wt) = unit.git_worktree.filter(|w| !w.repo_path.trim().is_empty()) {
                        let mgr = GitWorktreeManager;
                        let graph_id = self
                            .inner
                            .processes
                            .read()
                            .unwrap()
                            .get(&process_id)
                            .map(|p| p.graph_id);
                        match mgr
                            .apply_patch_and_commit(
                                &wt.repo_path,
                                &wt.base_branch,
                                &wt.branch_name,
                                &patch_str,
                                &format!("aimp({}): apply remote patch from {node_id}", unit.id),
                            )
                            .await
                        {
                            Ok(MergeCheckResult::Clean {
                                merged_branch,
                                target_branch,
                            }) => {
                                let _ = self.inner.audit.append(
                                    graph_id,
                                    Some(unit.id.clone()),
                                    "kernel",
                                    AuditEvent::WorktreeMerged {
                                        branch: merged_branch.clone(),
                                        target_branch: target_branch.clone(),
                                    },
                                );
                                let note = format!(
                                    "\n[kernel synced remote patch `{merged_branch}` -> `{target_branch}`]"
                                );
                                output = Some(format!("{}{note}", output.unwrap_or_default()));
                            }
                            Ok(MergeCheckResult::Conflict {
                                branch,
                                conflicting_files,
                                diff_summary,
                            }) => {
                                let _ = self.inner.audit.append(
                                    graph_id,
                                    Some(unit.id.clone()),
                                    "kernel",
                                    AuditEvent::WorktreeConflict {
                                        branch,
                                        files: conflicting_files,
                                    },
                                );
                                state = ProcessState::Failed;
                                error = Some(format!("remote patch conflict: {diff_summary}"));
                            }
                            Err(err) => {
                                state = ProcessState::Failed;
                                error = Some(format!("kernel patch apply failed: {err}"));
                            }
                        }
                    }
                }
            }
        }

        // Offload bulky completed deliverables to ObjectStore (OSS / S3 / Local) BEFORE
        // persisting to SQLite so the control-plane DB only retains a compact preview + URI.
        if state == ProcessState::Completed {
            if let Some(full_output) = output.as_ref() {
                let preview_cap = *self.inner.inline_preview_chars.read().unwrap();
                if full_output.chars().count() > preview_cap {
                    if let Some((art_uri, html_uri, byte_len)) =
                        self.offload_output_to_object_store(process_id, full_output).await
                    {
                        {
                            let mut cache = self.inner.recent_full_outputs.write().unwrap();
                            if cache.len() >= 32 {
                                if let Some(first_key) = cache.keys().next().copied() {
                                    cache.remove(&first_key);
                                }
                            }
                            cache.insert(process_id, full_output.clone());
                        }
                        {
                            let mut procs = self.inner.processes.write().unwrap();
                            if let Some(p) = procs.get_mut(&process_id) {
                                p.artifact_uri = Some(art_uri.clone());
                                p.html_artifact_uri = html_uri;
                                p.output_bytes = Some(byte_len);
                            }
                        }
                        output = Some(make_inline_preview(full_output, preview_cap));
                        self.push_log(
                            Some(process_id),
                            None,
                            "storage",
                            format!("offloaded {byte_len} bytes -> {art_uri}"),
                        );
                    }
                }
            }
        }

        self.handle_process_update(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
        );
    }

    async fn offload_output_to_object_store(
        &self,
        process_id: ProcessId,
        raw_output: &str,
    ) -> Option<(String, Option<String>, u64)> {
        let (graph_id, task_id, graph_title, unit_idx) = {
            let procs = self.inner.processes.read().unwrap();
            let p = procs.get(&process_id)?;
            let graphs = self.inner.graphs.read().unwrap();
            let (title, idx) = graphs
                .get(&p.graph_id)
                .map(|g| {
                    let i = g
                        .units
                        .iter()
                        .position(|u| u.id == p.task_id)
                        .unwrap_or(0);
                    (g.title.clone(), i)
                })
                .unwrap_or_else(|| ("graph".into(), 0));
            (p.graph_id, p.task_id.clone(), title, idx)
        };

        let store = self.object_store();
        let short = &graph_id.simple().to_string()[..8];
        let safe_task: String = task_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '_' })
            .collect();
        let safe_title: String = graph_title
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || ('\u{4E00}'..='\u{9FFF}').contains(c))
            .take(28)
            .collect();
        let folder = if safe_title.is_empty() {
            short.to_string()
        } else {
            format!("{short}_{safe_title}")
        };

        let clean_body = strip_node_prefix(raw_output);
        let byte_len = clean_body.len() as u64;
        let md_key = format!("{folder}/{:02}_{safe_task}.md", unit_idx + 1);
        let art_uri = match store
            .put_object(&md_key, clean_body.as_bytes(), "text/markdown; charset=utf-8")
            .await
        {
            Ok(uri) => uri,
            Err(err) => {
                warn!(%process_id, %err, "failed to offload deliverable to object store; keeping inline");
                return None;
            }
        };

        let mut html_uri = None;
        if let Some(html_doc) = extract_html_document(clean_body) {
            let html_key = format!("{folder}/{:02}_{safe_task}.html", unit_idx + 1);
            if let Ok(uri) = store
                .put_object(&html_key, html_doc.as_bytes(), "text/html; charset=utf-8")
                .await
            {
                html_uri = Some(uri);
            }
        }
        Some((art_uri, html_uri, byte_len))
    }

    /// Loads full deliverable output on demand from ObjectStore (OSS / S3 / Local) when offloaded,
    /// falling back to inline output for small processes.
    pub async fn fetch_process_output(
        &self,
        process_id: ProcessId,
    ) -> Result<ProcessOutputResponse, KernelError> {
        let proc = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(process_id))?;

        let store = self.object_store();
        let backend = store.backend_label();

        if let Some(ref uri) = proc.artifact_uri {
            if let Some(key) = store.key_from_uri(uri) {
                if let Ok(bytes) = store.get_object(&key).await {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    return Ok(ProcessOutputResponse {
                        process_id,
                        task_id: proc.task_id,
                        output: text,
                        artifact_uri: proc.artifact_uri,
                        html_artifact_uri: proc.html_artifact_uri,
                        output_bytes: proc.output_bytes,
                        storage_backend: backend,
                        source: "object_store".into(),
                    });
                }
            }
        }

        let fallback = self
            .inner
            .recent_full_outputs
            .read()
            .unwrap()
            .get(&process_id)
            .cloned()
            .or(proc.output)
            .unwrap_or_default();

        Ok(ProcessOutputResponse {
            process_id,
            task_id: proc.task_id,
            output: fallback,
            artifact_uri: proc.artifact_uri,
            html_artifact_uri: proc.html_artifact_uri,
            output_bytes: proc.output_bytes,
            storage_backend: backend,
            source: "inline".into(),
        })
    }

    /// Migrates all bulky legacy `processes.output` entries currently in SQLite out to ObjectStore
    /// (OSS / S3 / Local), replaces DB payloads with compact previews + URIs, and runs VACUUM.
    pub async fn migrate_db_outputs_to_object_store(
        &self,
    ) -> Result<StorageMigrationReport, KernelError> {
        let db_size_before = self
            .inner
            .store
            .as_ref()
            .map(SqliteStateStore::db_file_size_bytes)
            .unwrap_or(0);
        let preview_cap = *self.inner.inline_preview_chars.read().unwrap();

        let candidates: Vec<(ProcessId, String)> = {
            let procs = self.inner.processes.read().unwrap();
            procs
                .values()
                .filter_map(|p| {
                    let out = p.output.as_ref()?;
                    if out.chars().count() > preview_cap {
                        Some((p.process_id, out.clone()))
                    } else {
                        None
                    }
                })
                .collect()
        };

        let mut migrated = 0usize;
        let mut bytes_offloaded = 0u64;

        for (pid, full_out) in candidates {
            if let Some((art_uri, html_uri, byte_len)) =
                self.offload_output_to_object_store(pid, &full_out).await
            {
                let updated_rec = {
                    let mut procs = self.inner.processes.write().unwrap();
                    if let Some(p) = procs.get_mut(&pid) {
                        p.artifact_uri = Some(art_uri);
                        p.html_artifact_uri = html_uri;
                        p.output_bytes = Some(byte_len);
                        p.output = Some(make_inline_preview(&full_out, preview_cap));
                        p.updated_at = Utc::now();
                        Some(p.clone())
                    } else {
                        None
                    }
                };
                if let Some(rec) = updated_rec {
                    self.persist_process_update(&rec);
                    migrated += 1;
                    bytes_offloaded += byte_len;
                }
            }
        }

        if let Some(store) = &self.inner.store {
            let _ = store.vacuum();
        }
        let db_size_after = self
            .inner
            .store
            .as_ref()
            .map(SqliteStateStore::db_file_size_bytes)
            .unwrap_or(0);

        let backend = self.object_store().backend_label();
        let wants_oss_sync = backend.starts_with("oss://") || backend.starts_with("hybrid(");
        if wants_oss_sync {
            let local_reader = LocalObjectStore::new(&self.inner.deliverables_root);
            let local_uri_candidates: Vec<(ProcessId, String)> = {
                let procs = self.inner.processes.read().unwrap();
                procs
                    .values()
                    .filter_map(|p| {
                        let uri = p.artifact_uri.as_deref()?;
                        uri.strip_prefix("local://")
                            .map(|k| (p.process_id, k.to_string()))
                    })
                    .collect()
            };
            for (pid, key) in local_uri_candidates {
                if let Ok(bytes) = local_reader.get_object(&key).await {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if let Some((art_uri, html_uri, byte_len)) =
                        self.offload_output_to_object_store(pid, &text).await
                    {
                        let updated_rec = {
                            let mut procs = self.inner.processes.write().unwrap();
                            if let Some(p) = procs.get_mut(&pid) {
                                p.artifact_uri = Some(art_uri);
                                p.html_artifact_uri = html_uri;
                                p.output_bytes = Some(byte_len);
                                p.updated_at = Utc::now();
                                Some(p.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(rec) = updated_rec {
                            self.persist_process_update(&rec);
                            migrated += 1;
                            bytes_offloaded += byte_len;
                        }
                    }
                }
            }
        }

        self.push_log(
            None,
            None,
            "storage",
            format!(
                "DB slimming complete: migrated={migrated} outputs ({bytes_offloaded} bytes -> {backend}), DB {db_size_before} -> {db_size_after} bytes"
            ),
        );

        Ok(StorageMigrationReport {
            migrated_processes: migrated,
            bytes_offloaded,
            db_size_before_bytes: db_size_before,
            db_size_after_bytes: db_size_after,
            storage_backend: backend,
        })
    }

    pub async fn test_object_store(&self) -> StorageProbeReport {
        let store = self.object_store();
        probe_object_store(store.as_ref()).await
    }

    pub async fn handle_supervision_ask(&self, node_id: &str, request: SupervisionRequest) {
        let key = format!("{}:{}", request.graph_id, request.task_id);
        let supervisor = self.inner.supervisors.read().unwrap().get(&key).cloned();
        let before_count = self.inner.audit.records().len();

        let verdict = match supervisor {
            Some(sup) => sup.evaluate(request.clone()).await,
            None => {
                let fallback = TaskSupervisor::new(
                    request.task_id.clone(),
                    "Ad-hoc supervised task",
                    Default::default(),
                    PolicyConfig::default(),
                    self.current_strong_provider(),
                    self.current_supervisor_model(),
                    self.inner.audit.clone(),
                )
                .unwrap();
                fallback.evaluate(request.clone()).await
            }
        };

        // Sync any supervisor LLM ModelInvoked records into the SQLite cost ledger.
        let new_records = self.inner.audit.records();
        for rec in new_records.iter().skip(before_count) {
            if let AuditEvent::ModelInvoked {
                provider,
                model,
                tier,
                prompt_tokens,
                completion_tokens,
                latency_ms,
            } = &rec.event
            {
                let cost = estimate_cost_usd(model, *prompt_tokens, *completion_tokens);
                let urec = UsageRecord {
                    timestamp: rec.timestamp,
                    graph_id: rec.graph_id,
                    task_id: rec.task_id.clone(),
                    provider: provider.clone(),
                    model: model.clone(),
                    tier: format!("{tier:?}").to_lowercase(),
                    prompt_tokens: *prompt_tokens,
                    completion_tokens: *completion_tokens,
                    latency_ms: *latency_ms,
                    estimated_cost_usd: cost,
                };
                if let Some(store) = &self.inner.store {
                    let _ = store.record_usage(&urec);
                }
                self.inner.usage.write().unwrap().push(urec);
            }
        }

        // Human-in-the-Loop: suspend process in `WaitingApproval` instead of killing it immediately!
        if let SupervisionVerdict::EscalateHuman { reason } = verdict {
            let pending = PendingHumanApproval {
                request_id: request.request_id,
                graph_id: request.graph_id,
                task_id: request.task_id.clone(),
                process_id: request.process_id,
                node_id: node_id.to_string(),
                worker_model: request.worker_model.clone(),
                action_kind: request.action_kind,
                payload: request.payload.clone(),
                diff_preview: request.diff_preview.clone(),
                reason: reason.clone(),
                created_at: Utc::now(),
            };
            self.inner
                .pending_approvals
                .write()
                .unwrap()
                .insert(request.request_id, pending);

            let updated = {
                let mut procs = self.inner.processes.write().unwrap();
                procs.get_mut(&request.process_id).map(|p| {
                    p.state = ProcessState::WaitingApproval;
                    p.updated_at = Utc::now();
                    p.clone()
                })
            };
            if let Some(rec) = updated {
                self.persist_process_update(&rec);
            }

            self.push_log(
                Some(request.process_id),
                Some(request.task_id),
                "approval",
                format!(
                    "WAITING HUMAN APPROVAL ({:?}): {} — {}",
                    request.action_kind, request.payload, reason
                ),
            );
            return;
        }

        self.push_log(
            Some(request.process_id),
            Some(request.task_id),
            "supervisor",
            format!("{:?} -> {:?}", request.action_kind, verdict),
        );

        if let Some(node) = self.inner.nodes.read().unwrap().get(node_id) {
            let _ = node.tx.send(KernelToNode::SupervisionReply {
                request_id: request.request_id,
                verdict,
            });
        }
    }

    pub fn list_pending_approvals(&self) -> Vec<PendingHumanApproval> {
        let mut list: Vec<PendingHumanApproval> = self
            .inner
            .pending_approvals
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        list.sort_by_key(|a| a.created_at);
        list
    }

    /// Resolves a pending Human-in-the-Loop approval, records the human operator's decision
    /// in the tamper-evident audit ledger, and resumes the suspended worker on its node.
    pub fn decide_human_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
    ) -> Result<PendingHumanApproval, KernelError> {
        let pending = self
            .inner
            .pending_approvals
            .write()
            .unwrap()
            .remove(&request_id)
            .ok_or(KernelError::ApprovalNotFound(request_id))?;

        let _ = self.inner.audit.append(
            Some(pending.graph_id),
            Some(pending.task_id.clone()),
            "human-operator",
            AuditEvent::SupervisionDecided {
                request_id,
                verdict: verdict.clone(),
            },
        );

        let updated = {
            let mut procs = self.inner.processes.write().unwrap();
            procs.get_mut(&pending.process_id).map(|p| {
                if p.state == ProcessState::WaitingApproval {
                    p.state = ProcessState::Running;
                    p.updated_at = Utc::now();
                }
                p.clone()
            })
        };
        if let Some(rec) = updated {
            self.persist_process_update(&rec);
        }

        self.push_log(
            Some(pending.process_id),
            Some(pending.task_id.clone()),
            "human-operator",
            format!("decided approval {request_id}: {verdict:?}"),
        );

        if let Some(node) = self.inner.nodes.read().unwrap().get(&pending.node_id) {
            let _ = node.tx.send(KernelToNode::SupervisionReply {
                request_id,
                verdict,
            });
        }

        Ok(pending)
    }

    pub fn list_nodes(&self) -> Vec<NodeInfo> {
        let mut list: Vec<NodeInfo> = self
            .inner
            .nodes
            .read()
            .unwrap()
            .values()
            .map(|n| n.info.clone())
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn graph_processes(&self, graph_id: Uuid) -> Vec<ProcessRecord> {
        let mut list: Vec<ProcessRecord> = self
            .inner
            .processes
            .read()
            .unwrap()
            .values()
            .filter(|p| p.graph_id == graph_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        list
    }

    pub fn list_graphs(&self) -> Vec<GraphSummary> {
        self.list_graphs_filtered(true, None)
    }

    pub fn list_graphs_filtered(
        &self,
        include_archived: bool,
        limit: Option<usize>,
    ) -> Vec<GraphSummary> {
        let graphs = self.inner.graphs.read().unwrap();
        let archived = self.inner.archived_graphs.read().unwrap();
        let procs = self.inner.processes.read().unwrap();
        let mut summaries = Vec::with_capacity(graphs.len());

        for g in graphs.values() {
            let is_archived = archived.contains(&g.graph_id);
            if !include_archived && is_archived {
                continue;
            }
            let unit_order: HashMap<&str, usize> = g
                .units
                .iter()
                .enumerate()
                .map(|(idx, u)| (u.id.as_str(), idx))
                .collect();
            let mut g_procs: Vec<ProcessRecord> = procs
                .values()
                .filter(|p| p.graph_id == g.graph_id)
                .cloned()
                .collect();
            g_procs.sort_by(|a, b| {
                let ia = unit_order
                    .get(a.task_id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                let ib = unit_order
                    .get(b.task_id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                ia.cmp(&ib).then_with(|| a.task_id.cmp(&b.task_id))
            });
            let units: Vec<TaskUnitSummary> = g
                .units
                .iter()
                .map(|u| {
                    let worker_kind = match &u.worker {
                        WorkerKind::LlmApi { .. } => "llm_api",
                        WorkerKind::CodingAgent { .. } => "coding_agent",
                        WorkerKind::CliAgent { .. } => "cli_agent",
                        WorkerKind::ShellCommand { .. } => "shell_command",
                    }
                    .to_string();
                    let runtime_kind = format!("{:?}", u.runtime.kind()).to_lowercase();
                    TaskUnitSummary {
                        id: u.id.clone(),
                        name: u.name.clone(),
                        description: u.description.clone(),
                        depends_on: u.depends_on.clone(),
                        model_tier: u.model_tier,
                        worker_kind,
                        runtime_kind,
                        has_worktree: u.git_worktree.is_some(),
                        lock_paths: u.resource_claims.iter().map(|c| c.key.clone()).collect(),
                    }
                })
                .collect();
            let completed = g_procs
                .iter()
                .filter(|p| p.state == ProcessState::Completed)
                .count();
            let autonomy = if g
                .units
                .iter()
                .any(|u| u.acceptance.autonomy == AutonomyMode::FullAuto)
            {
                AutonomyMode::FullAuto
            } else {
                AutonomyMode::Supervised
            };
            let dir_path = graph_deliverable_dir(&self.inner.deliverables_root, g.graph_id, &g.title);
            let deliverable_dir = dir_path.exists().then(|| dir_path.display().to_string());
            summaries.push(GraphSummary {
                graph_id: g.graph_id,
                title: g.title.clone(),
                created_at: g.created_at,
                autonomy,
                archived: is_archived,
                deliverable_dir,
                total_units: g.units.len(),
                completed_units: completed,
                units,
                processes: g_procs,
            });
        }
        summaries.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        if let Some(lim) = limit {
            summaries.truncate(lim);
        }
        summaries
    }

    /// Marks a graph archived, persists any remaining completed outputs to disk, and offloads
    /// bulky output payloads from RAM to keep long-running kernels lean.
    pub fn archive_graph(&self, graph_id: Uuid) -> Result<GcReport, KernelError> {
        let title = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| g.title.clone())
            .ok_or(KernelError::GraphNotFound(graph_id))?;

        self.inner.archived_graphs.write().unwrap().insert(graph_id);

        let unit_indices: HashMap<String, usize> = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| {
                g.units
                    .iter()
                    .enumerate()
                    .map(|(i, u)| (u.id.clone(), i))
                    .collect()
            })
            .unwrap_or_default();

        let mut offloaded = 0usize;
        {
            let mut procs = self.inner.processes.write().unwrap();
            for p in procs.values_mut().filter(|p| p.graph_id == graph_id) {
                if let Some(out) = p.output.as_ref() {
                    if p.state == ProcessState::Completed && out.len() > 256 {
                        let idx = unit_indices.get(&p.task_id).copied().unwrap_or(0);
                        let _ = archive_task_deliverable(
                            &self.inner.deliverables_root,
                            graph_id,
                            &title,
                            idx,
                            &p.task_id,
                            out,
                        );
                        let preview: String = out.chars().take(180).collect();
                        p.output = Some(format!(
                            "{preview}...\n\n[Archived to disk: deliverables/{}_{}]",
                            &graph_id.simple().to_string()[..8],
                            title
                        ));
                        offloaded += 1;
                    }
                }
            }
        }

        let mut report = self.run_gc();
        report.offloaded_outputs += offloaded;
        self.push_log(
            None,
            None,
            "gc",
            format!(
                "archived graph '{}' ({}): offloaded={} outputs",
                title,
                &graph_id.simple().to_string()[..8],
                offloaded
            ),
        );
        Ok(report)
    }

    /// Reclaims terminal TaskSupervisors and offloads bulky outputs of archived graphs from RAM.
    pub fn run_gc(&self) -> GcReport {
        let terminal_keys: HashSet<String> = {
            let procs = self.inner.processes.read().unwrap();
            procs
                .values()
                .filter(|p| p.state.is_terminal())
                .map(|p| format!("{}:{}", p.graph_id, p.task_id))
                .collect()
        };

        let mut reclaimed_supervisors = 0usize;
        let active_supervisors = {
            let mut sups = self.inner.supervisors.write().unwrap();
            let before = sups.len();
            sups.retain(|k, _| !terminal_keys.contains(k));
            reclaimed_supervisors += before.saturating_sub(sups.len());
            sups.len()
        };

        let archived_graphs = self.inner.archived_graphs.read().unwrap().len();
        GcReport {
            reclaimed_supervisors,
            offloaded_outputs: 0,
            archived_graphs,
            active_supervisors,
        }
    }

    pub fn list_graph_deliverables(&self, graph_id: Uuid) -> Result<GraphDeliverables, KernelError> {
        let title = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| g.title.clone())
            .ok_or(KernelError::GraphNotFound(graph_id))?;
        Ok(list_graph_deliverables(
            &self.inner.deliverables_root,
            graph_id,
            &title,
        ))
    }

    pub fn read_graph_deliverable(
        &self,
        graph_id: Uuid,
        filename: &str,
    ) -> Result<(String, String), KernelError> {
        let title = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| g.title.clone())
            .ok_or(KernelError::GraphNotFound(graph_id))?;
        read_graph_deliverable(&self.inner.deliverables_root, graph_id, &title, filename)
            .map_err(|e| KernelError::PlanningFailed(e.to_string()))
    }

    /// Starts a large multi-milestone project (`M1 -> M2 -> ... -> Mn`), immediately launching
    /// Milestone 1 and automatically rolling forward to subsequent milestones as each finishes.
    pub async fn start_milestone_project(
        &self,
        req: MilestoneStartRequest,
    ) -> Result<MilestoneProject, KernelError> {
        let sup_model = self.current_supervisor_model();
        let (title, mut stages) = plan_milestone_roadmap(
            &req,
            self.current_strong_provider(),
            &sup_model,
        )
        .await
        .map_err(KernelError::PlanningFailed)?;

        let project_id = Uuid::new_v4();
        let now = Utc::now();
        let squads_per_milestone = req.squads_per_milestone.unwrap_or(4).clamp(2, 8);

        let total_stages = stages.len();
        let first_stage = &mut stages[0];
        let m1_goal = format!(
            "[Milestone 1/{} — {}]\nProject Goal: {}\nCurrent Milestone Objective: {}",
            total_stages,
            first_stage.title,
            req.goal.trim(),
            first_stage.objective
        );
        let m1_resp = self
            .plan_and_run_goal(GoalPlanRequest {
                goal: m1_goal,
                title: Some(format!("{title} · {}", first_stage.title)),
                autonomy: req.autonomy,
                max_squads: Some(squads_per_milestone),
                workspace_dir: req.workspace_dir.clone(),
                auto_dispatch: true,
            })
            .await?;

        first_stage.status = MilestoneStatus::Running;
        first_stage.graph_id = Some(m1_resp.graph_id);

        let project = MilestoneProject {
            project_id,
            title,
            goal: req.goal,
            autonomy: req.autonomy,
            squads_per_milestone,
            workspace_dir: req.workspace_dir,
            status: MilestoneStatus::Running,
            current_stage: 1,
            stages,
            created_at: now,
            updated_at: now,
            error: None,
        };

        self.inner
            .milestones
            .write()
            .unwrap()
            .insert(project_id, project.clone());
        self.push_log(
            None,
            Some("00_milestone".into()),
            "milestone",
            format!(
                "started multi-milestone project '{}' ({} stages); M1 graph={}",
                project.title,
                project.stages.len(),
                &m1_resp.graph_id.simple().to_string()[..8]
            ),
        );
        Ok(project)
    }

    pub fn list_milestone_projects(&self) -> Vec<MilestoneProject> {
        let mut list: Vec<MilestoneProject> = self
            .inner
            .milestones
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        list.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        list
    }

    fn maybe_advance_milestone(&self, finished_graph_id: Uuid) {
        let target_project_id = {
            let milestones = self.inner.milestones.read().unwrap();
            milestones.values().find_map(|p| {
                if p.status != MilestoneStatus::Running {
                    return None;
                }
                let active = p.stages.get(p.current_stage.saturating_sub(1))?;
                (active.graph_id == Some(finished_graph_id)
                    && active.status == MilestoneStatus::Running)
                    .then_some(p.project_id)
            })
        };
        let Some(project_id) = target_project_id else {
            return;
        };

        let procs = self.graph_processes(finished_graph_id);
        if procs.is_empty() || !procs.iter().all(|p| p.state.is_terminal()) {
            return;
        }

        let any_failed = procs.iter().any(|p| p.state != ProcessState::Completed);
        if any_failed {
            let failed_msg = procs
                .iter()
                .filter(|p| p.state != ProcessState::Completed)
                .map(|p| {
                    format!(
                        "{}: {}",
                        p.task_id,
                        p.error.as_deref().unwrap_or("failed")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            let mut milestones = self.inner.milestones.write().unwrap();
            if let Some(proj) = milestones.get_mut(&project_id) {
                if let Some(st) = proj.stages.get_mut(proj.current_stage.saturating_sub(1)) {
                    st.status = MilestoneStatus::Failed;
                    st.summary = Some(failed_msg.clone());
                }
                proj.status = MilestoneStatus::Failed;
                proj.error = Some(failed_msg.clone());
                proj.updated_at = Utc::now();
            }
            self.push_log(
                None,
                Some("00_milestone".into()),
                "milestone",
                format!("milestone halted due to stage failure: {failed_msg}"),
            );
            return;
        }

        // All units in current milestone completed! Build clean compacted handoff summary.
        let clean_handoff = procs
            .iter()
            .filter_map(|p| {
                p.output.as_deref().map(|o| {
                    format!(
                        "### {}\n{}",
                        p.task_id,
                        compact_upstream_output(o, 1_800)
                    )
                })
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let stage_summary = compact_upstream_output(&clean_handoff, 3_600);

        let next_dispatch_info = {
            let mut milestones = self.inner.milestones.write().unwrap();
            let Some(proj) = milestones.get_mut(&project_id) else {
                return;
            };
            let cur_idx = proj.current_stage.saturating_sub(1);
            if let Some(cur) = proj.stages.get_mut(cur_idx) {
                cur.status = MilestoneStatus::Completed;
                cur.summary = Some(stage_summary.clone());
            }
            if proj.current_stage >= proj.stages.len() {
                proj.status = MilestoneStatus::Completed;
                proj.updated_at = Utc::now();
                None
            } else {
                proj.current_stage += 1;
                proj.updated_at = Utc::now();
                let next_idx = proj.current_stage - 1;
                let prev_context = proj
                    .stages
                    .iter()
                    .take(next_idx)
                    .filter_map(|s| {
                        s.summary
                            .as_deref()
                            .map(|sum| format!("## {} Summary\n{}", s.title, sum))
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let next_stage = proj.stages[next_idx].clone();
                if let Some(st) = proj.stages.get_mut(next_idx) {
                    st.status = MilestoneStatus::Running;
                }
                Some((
                    proj.title.clone(),
                    proj.goal.clone(),
                    proj.autonomy,
                    proj.squads_per_milestone,
                    proj.workspace_dir.clone(),
                    proj.stages.len(),
                    next_stage,
                    prev_context,
                ))
            }
        };

        let Some((
            proj_title,
            proj_goal,
            autonomy,
            squads_per_milestone,
            workspace_dir,
            total_stages,
            next_stage,
            prev_context,
        )) = next_dispatch_info
        else {
            self.push_log(
                None,
                Some("00_milestone".into()),
                "milestone",
                format!("all milestones completed for project {project_id}"),
            );
            return;
        };

        let engine = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let next_goal = format!(
                    "[Milestone {}/{} — {}]\nOriginal Project Goal: {}\nCurrent Milestone Objective: {}\n\nClean Handoff From Completed Previous Milestones:\n{}",
                    next_stage.index,
                    total_stages,
                    next_stage.title,
                    proj_goal.trim(),
                    next_stage.objective,
                    compact_upstream_output(&prev_context, 6_000)
                );
                match engine
                    .plan_and_run_goal(GoalPlanRequest {
                        goal: next_goal,
                        title: Some(format!("{proj_title} · {}", next_stage.title)),
                        autonomy,
                        max_squads: Some(squads_per_milestone),
                        workspace_dir,
                        auto_dispatch: true,
                    })
                    .await
                {
                    Ok(resp) => {
                        let mut milestones = engine.inner.milestones.write().unwrap();
                        if let Some(proj) = milestones.get_mut(&project_id) {
                            if let Some(st) = proj.stages.get_mut(next_stage.index - 1) {
                                st.graph_id = Some(resp.graph_id);
                                st.status = MilestoneStatus::Running;
                            }
                            proj.updated_at = Utc::now();
                        }
                        engine.push_log(
                            None,
                            Some("00_milestone".into()),
                            "milestone",
                            format!(
                                "rolled forward to M{} '{}' (graph={})",
                                next_stage.index,
                                next_stage.title,
                                &resp.graph_id.simple().to_string()[..8]
                            ),
                        );
                    }
                    Err(err) => {
                        let mut milestones = engine.inner.milestones.write().unwrap();
                        if let Some(proj) = milestones.get_mut(&project_id) {
                            if let Some(st) = proj.stages.get_mut(next_stage.index - 1) {
                                st.status = MilestoneStatus::Failed;
                            }
                            proj.status = MilestoneStatus::Failed;
                            proj.error = Some(err.to_string());
                            proj.updated_at = Utc::now();
                        }
                    }
                }
            });
        }
    }

    /// Uses the kernel's built-in `00` Master Planner (strong model) to decompose a natural-language
    /// goal into a multi-squad TaskGraph DAG and optionally dispatch it immediately.
    pub async fn plan_and_run_goal(
        &self,
        req: GoalPlanRequest,
    ) -> Result<GoalPlanResponse, KernelError> {
        let sup_model = self.current_supervisor_model();
        let planned = plan_goal_into_graph(
            &req,
            self.current_strong_provider(),
            &sup_model,
        )
        .await
        .map_err(KernelError::PlanningFailed)?;

        let graph_id = planned.graph.graph_id;
        let title = planned.graph.title.clone();
        let compiled_units = planned.graph.units.len();
        let squads: Vec<PlannedSquadSummary> = planned
            .graph
            .units
            .iter()
            .map(|u| PlannedSquadSummary {
                id: u.id.clone(),
                name: u.name.clone(),
                description: u.description.clone(),
                depends_on: u.depends_on.clone(),
                model_tier: u.model_tier,
            })
            .collect();

        if let Some(usage) = planned.usage {
            self.record_model_usage(
                Some(graph_id),
                Some("00_master_planner".into()),
                usage.provider,
                usage.model,
                ModelTier::Strong,
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.latency_ms,
            );
        }

        self.push_log(
            None,
            Some("00_master_planner".into()),
            "planner",
            format!(
                "planned goal '{}' into {} squads ({}, autonomy={:?}): {}",
                title, compiled_units, planned.planner_mode, req.autonomy, planned.plan_summary
            ),
        );

        let processes = if req.auto_dispatch {
            self.submit_graph(planned.graph)?
        } else {
            Vec::new()
        };

        Ok(GoalPlanResponse {
            graph_id,
            title,
            autonomy: req.autonomy,
            planner_mode: planned.planner_mode,
            plan_summary: planned.plan_summary,
            compiled_units,
            squads,
            processes,
        })
    }

    pub fn overview(&self) -> ClusterOverview {
        let nodes_online = self
            .inner
            .nodes
            .read()
            .unwrap()
            .values()
            .filter(|n| n.info.online)
            .count();
        let graphs_total = self.inner.graphs.read().unwrap().len();
        let procs = self.inner.processes.read().unwrap();
        let mut processes_by_state = BTreeMap::new();
        for p in procs.values() {
            *processes_by_state
                .entry(format!("{:?}", p.state).to_lowercase())
                .or_insert(0) += 1;
        }
        let audit_records_vec = self.inner.audit.records();
        let audit_verified = AuditLedger::verify_records(&audit_records_vec).is_ok();
        let audit_head_hash = audit_records_vec
            .last()
            .map(|r| r.entry_hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_string());
        let costs = self.cost_summary();

        ClusterOverview {
            persistence: self
                .inner
                .store
                .as_ref()
                .map(|s| format!("sqlite:{}", s.path_label()))
                .unwrap_or_else(|| "in-memory".to_string()),
            storage_backend: self.object_store().backend_label(),
            db_size_bytes: self
                .inner
                .store
                .as_ref()
                .map(SqliteStateStore::db_file_size_bytes)
                .unwrap_or(0),
            supervisor_model: self.current_supervisor_model(),
            supervisor_llm_active: self.current_strong_provider().is_some(),
            nodes_online,
            graphs_total,
            processes_total: procs.len(),
            processes_by_state,
            active_leases: self.inner.leases.active_leases().len(),
            pending_approvals: self.inner.pending_approvals.read().unwrap().len(),
            total_tokens: costs.total_tokens,
            total_estimated_cost_usd: costs.total_estimated_cost_usd,
            audit_records: audit_records_vec.len(),
            audit_verified,
            audit_head_hash,
        }
    }

    /// Creates a v2/vN incremental follow-up TaskGraph by hydrating clean prior deliverables
    /// from the configured ObjectStore (Silo OSS / Hybrid / Local), compacting them into a
    /// concise v1 baseline SPEC, and dispatching a new goal plan with the user's refinement instruction.
    pub async fn follow_up_graph(
        &self,
        source_graph_id: Uuid,
        req: FollowUpRequest,
    ) -> Result<GoalPlanResponse, KernelError> {
        let instruction = req.instruction.trim().to_string();
        if instruction.is_empty() {
            return Err(KernelError::PlanningFailed(
                "follow-up instruction cannot be empty".to_string(),
            ));
        }

        let (source_title, source_autonomy, unit_order) = {
            let graphs = self.inner.graphs.read().unwrap();
            let graph = graphs
                .get(&source_graph_id)
                .ok_or(KernelError::GraphNotFound(source_graph_id))?;
            let order: Vec<(String, String)> = graph
                .units
                .iter()
                .map(|u| (u.id.clone(), u.name.clone()))
                .collect();
            let autonomy = graph
                .units
                .first()
                .map(|u| u.acceptance.autonomy)
                .unwrap_or(AutonomyMode::FullAuto);
            (graph.title.clone(), autonomy, order)
        };

        let procs = self.graph_processes(source_graph_id);
        let mut baseline_sections = Vec::new();
        for (unit_id, unit_name) in &unit_order {
            if let Some(proc) = procs.iter().find(|p| &p.task_id == unit_id) {
                let text = match self.fetch_process_output(proc.process_id).await {
                    Ok(out) if !out.output.trim().is_empty() => out.output,
                    _ => proc.output.clone().unwrap_or_default(),
                };
                let clean = strip_node_prefix(&text);
                if !clean.trim().is_empty() {
                    baseline_sections.push(format!(
                        "### Squad `{unit_id}` ({unit_name}, state={:?})\n{}",
                        proc.state,
                        compact_upstream_output(clean.trim(), 1_600)
                    ));
                }
            }
        }

        let baseline_blob = if baseline_sections.is_empty() {
            "(Previous graph had no recorded deliverables yet.)".to_string()
        } else {
            compact_upstream_output(&baseline_sections.join("\n\n"), 6_400)
        };

        let next_title = req
            .title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| bump_iteration_title(&source_title));

        let composed_goal = format!(
            "Incremental follow-up iteration based on previous completed project `{source_title}` (source_graph_id={source_graph_id}).\n\n\
             ## User Follow-Up Instruction\n\
             {instruction}\n\n\
             ## Clean Baseline Deliverables From Previous Version\n\
             {baseline_blob}\n\n\
             Preserve working architecture and interfaces from the baseline while implementing the requested improvements cleanly."
        );

        self.push_log(
            None,
            Some("00_master_planner".into()),
            "planner",
            format!(
                "starting follow-up iteration '{}' from source graph {} ({} baseline squads loaded)",
                next_title,
                source_graph_id,
                baseline_sections.len()
            ),
        );

        self.plan_and_run_goal(GoalPlanRequest {
            goal: composed_goal,
            title: Some(next_title),
            autonomy: req.autonomy.unwrap_or(source_autonomy),
            max_squads: req.max_squads,
            workspace_dir: req.workspace_dir,
            auto_dispatch: req.auto_dispatch,
        })
        .await
    }

    /// Queries real upstream provider balances (DeepSeek / OpenRouter / etc.) with a 60s cache.
    pub async fn provider_balances(&self, force_refresh: bool) -> Vec<ProviderBalanceInfo> {
        if !force_refresh {
            if let Some((checked_at, cached)) = self.inner.balance_cache.read().unwrap().as_ref() {
                if (Utc::now() - *checked_at).num_seconds() < 60 {
                    return cached.clone();
                }
            }
        }

        let cfg = self.inner.runtime_config.read().unwrap().clone();
        let fresh = fetch_provider_balances(&cfg).await;
        *self.inner.balance_cache.write().unwrap() = Some((Utc::now(), fresh.clone()));
        fresh
    }

    /// Returns a strictly secret-masked snapshot of the live runtime configuration.
    pub fn runtime_config_view(&self) -> RuntimeConfigView {
        let cfg = self.inner.runtime_config.read().unwrap().clone();
        let source = self.inner.config_source.read().unwrap().clone();
        let sup_model = self.current_supervisor_model();
        let sup_fallback = cfg.supervisor.as_ref().and_then(|s| {
            s.resolve_api_key()
                .map(|k| (s.provider, s.base_url.clone(), k))
        });

        let mut models = Vec::new();
        for (tier_label, slot_opt) in [
            ("supervisor", cfg.supervisor.as_ref()),
            ("weak", cfg.models.weak.as_ref()),
            ("medium", cfg.models.medium.as_ref()),
            ("strong", cfg.models.strong.as_ref()),
        ] {
            if let Some(slot) = slot_opt {
                let inherited = sup_fallback.as_ref().and_then(|(p, b, k)| {
                    if *p == slot.provider && *b == slot.base_url {
                        Some(k.clone())
                    } else {
                        None
                    }
                });
                let resolved = slot.resolve_api_key().or(inherited);
                models.push(MaskedModelSlotView {
                    tier: tier_label.to_string(),
                    provider: format!("{:?}", slot.provider).to_lowercase(),
                    model: if tier_label == "supervisor" {
                        sup_model.clone()
                    } else {
                        slot.model.clone()
                    },
                    base_url: slot.base_url.clone(),
                    key_configured: resolved.is_some()
                        || slot.provider == aimp_model::ProviderKind::Mock,
                    key_masked: resolved.as_deref().map(mask_secret),
                    max_rpm: slot.max_rpm,
                });
            }
        }

        let ak = cfg.storage.resolve_access_key_id();
        let sk = cfg.storage.resolve_access_key_secret();
        let preview_chars = *self.inner.inline_preview_chars.read().unwrap();
        let storage = MaskedStorageConfigView {
            backend: cfg.storage.backend,
            active_label: self.object_store().backend_label(),
            local_dir: cfg.storage.local_dir.clone(),
            inline_preview_chars: preview_chars,
            endpoint: cfg.storage.endpoint.clone(),
            bucket: cfg.storage.bucket.clone(),
            region: cfg.storage.region.clone(),
            prefix: cfg.storage.prefix.clone(),
            auth_scheme: cfg.storage.auth_scheme.clone(),
            path_style: cfg.storage.path_style,
            public_base_url: cfg.storage.public_base_url.clone(),
            credentials_configured: ak.is_some() && sk.is_some(),
            access_key_masked: ak.as_deref().map(mask_secret),
        };

        RuntimeConfigView {
            config_source: source,
            supervisor_model: sup_model,
            supervisor_llm_active: self.current_strong_provider().is_some(),
            models,
            storage,
        }
    }

    /// Hot-switches the live Data-Plane ObjectStore (`local` / `oss` / `hybrid`) without
    /// restarting `aimp.exe`, preserving already-loaded credentials unless explicitly overridden.
    pub async fn hot_update_storage(
        &self,
        req: StorageHotUpdateRequest,
    ) -> Result<StorageHotUpdateResponse, KernelError> {
        let mut next = self.inner.runtime_config.read().unwrap().storage.clone();
        next.backend = req.backend;
        if let Some(local_dir) = req.local_dir.filter(|s| !s.trim().is_empty()) {
            next.local_dir = local_dir.trim().to_string();
        }
        if let Some(preview) = req.inline_preview_chars {
            next.inline_preview_chars = preview.max(64);
        }
        if let Some(ep) = req.endpoint {
            let trimmed = ep.trim().to_string();
            next.endpoint = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(bucket) = req.bucket {
            let trimmed = bucket.trim().to_string();
            next.bucket = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(region) = req.region {
            let trimmed = region.trim().to_string();
            next.region = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(prefix) = req.prefix {
            next.prefix = prefix.trim().to_string();
        }
        if let Some(scheme) = req.auth_scheme {
            let trimmed = scheme.trim().to_string();
            next.auth_scheme = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        if let Some(ps) = req.path_style {
            next.path_style = ps;
        }
        if let Some(pub_url) = req.public_base_url {
            let trimmed = pub_url.trim().to_string();
            next.public_base_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        if let Some(ak) = req.access_key_id.filter(|s| !s.trim().is_empty()) {
            next.access_key_id = Some(ak.trim().to_string());
        }
        if let Some(sk) = req.access_key_secret.filter(|s| !s.trim().is_empty()) {
            next.access_key_secret = Some(sk.trim().to_string());
        }

        let new_store = build_object_store(&next)
            .map_err(|e| KernelError::InvalidConfig(e.to_string()))?;
        let new_label = new_store.backend_label();
        let probe = probe_object_store(new_store.as_ref()).await;

        self.set_object_store(new_store, next.inline_preview_chars);
        self.inner.runtime_config.write().unwrap().storage = next;

        self.push_log(
            None,
            None,
            "config",
            format!(
                "hot-switched ObjectStore -> {} (probe ok={}, {}ms)",
                new_label, probe.ok, probe.latency_ms
            ),
        );

        Ok(StorageHotUpdateResponse {
            config: self.runtime_config_view(),
            probe,
        })
    }

    /// Hot-switches the active Supervisor / Master Planner model name or inline preview cap.
    pub fn hot_update_supervisor(
        &self,
        req: SupervisorHotUpdateRequest,
    ) -> Result<RuntimeConfigView, KernelError> {
        if let Some(model) = req.supervisor_model {
            let trimmed = model.trim().to_string();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidConfig(
                    "supervisor_model cannot be empty".to_string(),
                ));
            }
            *self.inner.supervisor_model.write().unwrap() = trimmed.clone();
            if let Some(slot) = self.inner.runtime_config.write().unwrap().supervisor.as_mut() {
                slot.model = trimmed.clone();
            }
            self.push_log(
                None,
                None,
                "config",
                format!("hot-switched supervisor model -> {trimmed}"),
            );
        }
        if let Some(preview) = req.inline_preview_chars {
            let clamped = preview.max(64);
            *self.inner.inline_preview_chars.write().unwrap() = clamped;
            self.inner
                .runtime_config
                .write()
                .unwrap()
                .storage
                .inline_preview_chars = clamped;
        }
        Ok(self.runtime_config_view())
    }

    /// Runs a live diagnostic health check across kernel state, storage, audit chain & provider balances.
    pub async fn run_doctor(&self) -> DoctorReport {
        let ov = self.overview();
        let cfg_view = self.runtime_config_view();
        let storage_probe = self.test_object_store().await;
        let balances = self.provider_balances(true).await;

        let mut checks = Vec::new();

        checks.push(DoctorCheck {
            category: "supervisor".to_string(),
            name: "Supervisor & Master Planner LLM".to_string(),
            status: if ov.supervisor_llm_active {
                DoctorStatus::Pass
            } else {
                DoctorStatus::Warn
            },
            latency_ms: None,
            detail: format!(
                "model={} (live_llm={}, config={})",
                ov.supervisor_model, ov.supervisor_llm_active, cfg_view.config_source
            ),
        });

        for b in &balances {
            let status = match b.status {
                BalanceStatus::Available => DoctorStatus::Pass,
                BalanceStatus::LowBalance | BalanceStatus::Unsupported => DoctorStatus::Warn,
                BalanceStatus::Depleted | BalanceStatus::Error => DoctorStatus::Fail,
            };
            checks.push(DoctorCheck {
                category: "balance".to_string(),
                name: format!("Provider Balance ({})", b.provider_label),
                status,
                latency_ms: b.latency_ms,
                detail: b.message.clone(),
            });
        }

        checks.push(DoctorCheck {
            category: "storage".to_string(),
            name: format!("ObjectStore ({})", storage_probe.backend),
            status: if storage_probe.ok {
                DoctorStatus::Pass
            } else {
                DoctorStatus::Fail
            },
            latency_ms: Some(storage_probe.latency_ms),
            detail: storage_probe.detail.clone(),
        });

        checks.push(DoctorCheck {
            category: "cluster".to_string(),
            name: "Compute Nodes Online".to_string(),
            status: if ov.nodes_online > 0 {
                DoctorStatus::Pass
            } else {
                DoctorStatus::Warn
            },
            latency_ms: None,
            detail: format!("{} node(s) connected to relay", ov.nodes_online),
        });

        checks.push(DoctorCheck {
            category: "audit".to_string(),
            name: "SHA-256 Audit Chain & SQLite Store".to_string(),
            status: if ov.audit_verified {
                DoctorStatus::Pass
            } else {
                DoctorStatus::Fail
            },
            latency_ms: None,
            detail: format!(
                "{} | db={} bytes | {} audit records (verified={})",
                ov.persistence, ov.db_size_bytes, ov.audit_records, ov.audit_verified
            ),
        });

        let ok = checks.iter().all(|c| c.status != DoctorStatus::Fail);
        DoctorReport {
            ok,
            generated_at: Utc::now(),
            checks,
            balances,
            storage_probe,
        }
    }

    /// Generates copy-pasteable `aimp node join` commands for LAN / WSL2 / Docker machines.
    pub fn node_join_command(&self) -> NodeJoinCommandInfo {
        let bind = self.inner.public_bind_addr.read().unwrap().clone();
        let auth_enabled = *self.inner.auth_enabled.read().unwrap();
        let port = bind
            .rsplit_once(':')
            .map(|(_, p)| p)
            .unwrap_or("7070");
        let lan_ip = detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string());
        let host = if bind.starts_with("127.0.0.1") || bind.starts_with("localhost") {
            lan_ip.clone()
        } else {
            bind.rsplit_once(':')
                .map(|(h, _)| {
                    if h == "0.0.0.0" {
                        lan_ip.clone()
                    } else {
                        h.to_string()
                    }
                })
                .unwrap_or_else(|| lan_ip.clone())
        };
        let ws_url = format!("ws://{host}:{port}/ws/node");
        let auth_flag = if auth_enabled {
            " --auth-token <YOUR_TOKEN>"
        } else {
            ""
        };
        NodeJoinCommandInfo {
            kernel_ws_url: ws_url.clone(),
            lan_ip,
            auth_enabled,
            command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name worker-node-2 --runtime host,wsl,docker --label role=worker{auth_flag}"
            ),
            wsl_command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name wsl-node-1 --runtime wsl,host --label env=wsl{auth_flag}"
            ),
            docker_command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name docker-node-1 --runtime docker,host --label env=docker{auth_flag}"
            ),
        }
    }

    /// Hot-updates a model slot (`supervisor` / `weak` / `medium` / `strong`), rebuilds the
    /// kernel strong provider when `supervisor` changes, and broadcasts live updates to all nodes.
    pub fn hot_update_model_tier(
        &self,
        req: ModelTierHotUpdateRequest,
    ) -> Result<RuntimeConfigView, KernelError> {
        let tier_key = req.tier.trim().to_lowercase();
        let model_name = req.model.trim().to_string();
        if model_name.is_empty() {
            return Err(KernelError::InvalidConfig(
                "model name cannot be empty".to_string(),
            ));
        }

        let (resolved_key, final_slot, broadcast_tier) = {
            let mut cfg = self.inner.runtime_config.write().unwrap();
            let sup_key = cfg.supervisor.as_ref().and_then(|s| s.resolve_api_key());
            let target_slot: &mut Option<ModelSlotConfig> = match tier_key.as_str() {
                "supervisor" => &mut cfg.supervisor,
                "weak" => &mut cfg.models.weak,
                "medium" => &mut cfg.models.medium,
                "strong" => &mut cfg.models.strong,
                other => {
                    return Err(KernelError::InvalidConfig(format!(
                        "unknown model tier '{other}' (expected supervisor|weak|medium|strong)"
                    )));
                }
            };
            let existing_key = target_slot
                .as_ref()
                .and_then(|s| s.resolve_api_key())
                .or(sup_key);
            let existing_base = target_slot.as_ref().and_then(|s| s.base_url.clone());
            let existing_rpm = target_slot.as_ref().map(|s| s.max_rpm).unwrap_or(60);

            let effective_key = req
                .api_key
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or(existing_key);
            let effective_base = match req.base_url {
                Some(b) if !b.trim().is_empty() => Some(b.trim().to_string()),
                Some(_) => None,
                None => existing_base,
            };
            let next_slot = ModelSlotConfig {
                provider: req.provider,
                model: model_name.clone(),
                base_url: effective_base,
                api_key_env: target_slot.as_ref().and_then(|s| s.api_key_env.clone()),
                api_key: effective_key.clone(),
                max_rpm: req.max_rpm.unwrap_or(existing_rpm).max(1),
            };
            *target_slot = Some(next_slot.clone());

            let bt = match tier_key.as_str() {
                "weak" => Some(ModelTier::Weak),
                "medium" => Some(ModelTier::Medium),
                "strong" => Some(ModelTier::Strong),
                _ => None,
            };
            (effective_key, next_slot, bt)
        };

        if tier_key == "supervisor" {
            *self.inner.supervisor_model.write().unwrap() = model_name.clone();
            let rebuilt = final_slot.build_provider();
            *self.inner.strong_provider.write().unwrap() = rebuilt;
        }

        if let Some(tier_enum) = broadcast_tier {
            let provider_str = format!("{:?}", final_slot.provider).to_lowercase();
            let msg = KernelToNode::UpdateModelTier {
                tier: tier_enum,
                provider: provider_str,
                model: final_slot.model.clone(),
                base_url: final_slot.base_url.clone(),
                api_key: resolved_key,
                max_rpm: final_slot.max_rpm,
            };
            let nodes = self.inner.nodes.read().unwrap();
            for node in nodes.values() {
                if node.info.online {
                    let _ = node.tx.send(msg.clone());
                }
            }
        }

        *self.inner.balance_cache.write().unwrap() = None;
        self.push_log(
            None,
            None,
            "config",
            format!(
                "hot-updated model tier '{tier_key}' -> {:?} / {} (broadcasted to online nodes)",
                final_slot.provider, final_slot.model
            ),
        );
        Ok(self.runtime_config_view())
    }

    /// Probes live endpoint reachability & latency for every configured model slot.
    pub async fn probe_models(&self) -> Vec<ModelProbeResult> {
        let cfg = self.inner.runtime_config.read().unwrap().clone();
        let sup_key = cfg.supervisor.as_ref().and_then(|s| s.resolve_api_key());
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(6))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let mut results = Vec::new();
        for (tier_label, slot_opt) in [
            ("supervisor", cfg.supervisor.as_ref()),
            ("weak", cfg.models.weak.as_ref()),
            ("medium", cfg.models.medium.as_ref()),
            ("strong", cfg.models.strong.as_ref()),
        ] {
            let Some(slot) = slot_opt else {
                continue;
            };
            let prov_str = format!("{:?}", slot.provider).to_lowercase();
            if slot.provider == ProviderKind::Mock {
                results.push(ModelProbeResult {
                    tier: tier_label.to_string(),
                    provider: prov_str,
                    model: slot.model.clone(),
                    endpoint: "mock://local".to_string(),
                    ok: true,
                    status_code: Some(200),
                    latency_ms: 0,
                    detail: "Mock provider ready".to_string(),
                });
                continue;
            }
            let base = slot
                .base_url
                .clone()
                .unwrap_or_else(|| match slot.provider {
                    ProviderKind::OpenaiCompat => "https://api.openai.com/v1".to_string(),
                    ProviderKind::Anthropic => "https://api.anthropic.com".to_string(),
                    ProviderKind::Gemini => {
                        "https://generativelanguage.googleapis.com/v1beta".to_string()
                    }
                    ProviderKind::Mock => "mock://local".to_string(),
                });
            let origin = extract_origin(&base);
            let probe_url = match slot.provider {
                ProviderKind::OpenaiCompat => format!("{}/models", base.trim_end_matches('/')),
                ProviderKind::Anthropic => format!("{origin}/v1/models"),
                ProviderKind::Gemini => format!("{}/models", base.trim_end_matches('/')),
                ProviderKind::Mock => "mock://local".to_string(),
            };
            let key = slot.resolve_api_key().or_else(|| sup_key.clone());
            let started = std::time::Instant::now();
            let mut req_builder = client.get(&probe_url);
            if let Some(ref k) = key {
                req_builder = match slot.provider {
                    ProviderKind::Anthropic => req_builder.header("x-api-key", k),
                    ProviderKind::Gemini => req_builder.query(&[("key", k.as_str())]),
                    _ => req_builder.bearer_auth(k),
                };
            }
            match req_builder.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let ms = started.elapsed().as_millis() as u64;
                    let ok = status.is_success();
                    results.push(ModelProbeResult {
                        tier: tier_label.to_string(),
                        provider: prov_str,
                        model: slot.model.clone(),
                        endpoint: origin,
                        ok,
                        status_code: Some(status.as_u16()),
                        latency_ms: ms,
                        detail: if ok {
                            format!("HTTP {} reachable ({ms}ms)", status.as_u16())
                        } else {
                            format!("HTTP {} from endpoint ({ms}ms)", status.as_u16())
                        },
                    });
                }
                Err(err) => {
                    results.push(ModelProbeResult {
                        tier: tier_label.to_string(),
                        provider: prov_str,
                        model: slot.model.clone(),
                        endpoint: origin,
                        ok: false,
                        status_code: None,
                        latency_ms: started.elapsed().as_millis() as u64,
                        detail: format!("unreachable: {err}"),
                    });
                }
            }
        }
        results
    }

    // ---- Scheduled Jobs (7x24 Unattended Cron) ----

    pub fn list_schedules(&self) -> Vec<ScheduledJob> {
        self.inner.schedules.list()
    }

    pub fn create_schedule(
        &self,
        req: CreateScheduleRequest,
    ) -> Result<ScheduledJob, KernelError> {
        let job = self
            .inner
            .schedules
            .create(req)
            .map_err(KernelError::InvalidConfig)?;
        self.push_log(
            None,
            None,
            "scheduler",
            format!(
                "created scheduled job '{}' (every {}s, enabled={})",
                job.name, job.interval_secs, job.enabled
            ),
        );
        Ok(job)
    }

    pub fn toggle_schedule(&self, id: Uuid) -> Result<ScheduledJob, KernelError> {
        self.inner
            .schedules
            .toggle(id)
            .ok_or_else(|| KernelError::InvalidConfig(format!("schedule not found: {id}")))
    }

    pub fn delete_schedule(&self, id: Uuid) -> Result<(), KernelError> {
        if self.inner.schedules.delete(id) {
            Ok(())
        } else {
            Err(KernelError::InvalidConfig(format!(
                "schedule not found: {id}"
            )))
        }
    }

    pub async fn run_schedule_now(&self, id: Uuid) -> Result<GoalPlanResponse, KernelError> {
        let job = self
            .inner
            .schedules
            .get(id)
            .ok_or_else(|| KernelError::InvalidConfig(format!("schedule not found: {id}")))?;
        let now = Utc::now();
        let res = self
            .plan_and_run_goal(GoalPlanRequest {
                goal: job.goal.clone(),
                title: Some(format!("{} · #{}", job.name, job.run_count + 1)),
                autonomy: job.autonomy,
                max_squads: Some(job.max_squads),
                workspace_dir: job.workspace_dir.clone(),
                auto_dispatch: true,
            })
            .await;
        match &res {
            Ok(resp) => {
                self.inner
                    .schedules
                    .record_run(id, now, Some(resp.graph_id), None);
            }
            Err(err) => {
                self.inner
                    .schedules
                    .record_run(id, now, None, Some(err.to_string()));
            }
        }
        res
    }

    /// Spawns a lightweight 15-second background loop driving scheduled unattended jobs.
    pub fn spawn_background_scheduler(&self) -> tokio::task::JoinHandle<()> {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                ticker.tick().await;
                let due = engine.inner.schedules.due_jobs(Utc::now());
                for job in due {
                    engine.push_log(
                        None,
                        None,
                        "scheduler",
                        format!("triggering scheduled job '{}' (id={})", job.name, job.id),
                    );
                    let _ = engine.run_schedule_now(job.id).await;
                }
            }
        })
    }

    // ---- Outbound Webhook Notifications (Feishu / DingTalk / WeCom / Discord / Generic) ----

    pub fn notification_config_view(&self) -> MaskedNotificationConfigView {
        let cfg = self.inner.runtime_config.read().unwrap();
        MaskedNotificationConfigView::from_section(&cfg.notifications)
    }

    pub fn hot_update_notifications(
        &self,
        req: NotificationHotUpdateRequest,
    ) -> MaskedNotificationConfigView {
        let mut cfg = self.inner.runtime_config.write().unwrap();
        cfg.notifications.enabled = req.enabled;
        cfg.notifications.provider = req.provider;
        if let Some(url) = req.webhook_url.filter(|s| !s.trim().is_empty()) {
            cfg.notifications.webhook_url = Some(url.trim().to_string());
        }
        if let Some(v) = req.notify_on_complete {
            cfg.notifications.notify_on_complete = v;
        }
        if let Some(v) = req.notify_on_failure {
            cfg.notifications.notify_on_failure = v;
        }
        if let Some(v) = req.notify_on_approval {
            cfg.notifications.notify_on_approval = v;
        }
        if let Some(v) = req.notify_on_low_balance {
            cfg.notifications.notify_on_low_balance = v;
        }
        MaskedNotificationConfigView::from_section(&cfg.notifications)
    }

    pub async fn test_notification(&self) -> NotificationDeliveryResult {
        let notif_cfg = self
            .inner
            .runtime_config
            .read()
            .unwrap()
            .notifications
            .clone();
        let bind = self.inner.public_bind_addr.read().unwrap().clone();
        let payload = NotificationPayload {
            event: NotificationEventKind::Test,
            title: "AIMP OS Webhook 连通性测试".to_string(),
            body: format!(
                "集群在线节点={} | 存储={}",
                self.overview().nodes_online,
                self.object_store().backend_label()
            ),
            link: Some(format!("http://{bind}/")),
            timestamp: Utc::now(),
        };
        send_webhook_notification(&notif_cfg, &payload).await
    }

    fn maybe_notify_graph_terminal(&self, graph_id: Uuid) {
        let notif_cfg = self
            .inner
            .runtime_config
            .read()
            .unwrap()
            .notifications
            .clone();
        if !notif_cfg.enabled || notif_cfg.resolve_webhook_url().is_none() {
            return;
        }
        let procs = self.graph_processes(graph_id);
        if procs.is_empty() || !procs.iter().all(|p| p.state.is_terminal()) {
            return;
        }
        let any_failed = procs
            .iter()
            .any(|p| matches!(p.state, ProcessState::Failed | ProcessState::Killed));
        if any_failed && !notif_cfg.notify_on_failure {
            return;
        }
        if !any_failed && !notif_cfg.notify_on_complete {
            return;
        }
        let title = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| g.title.clone())
            .unwrap_or_else(|| graph_id.to_string());
        let ok_cnt = procs
            .iter()
            .filter(|p| p.state == ProcessState::Completed)
            .count();
        let bind = self.inner.public_bind_addr.read().unwrap().clone();
        let payload = NotificationPayload {
            event: if any_failed {
                NotificationEventKind::GraphFailed
            } else {
                NotificationEventKind::GraphCompleted
            },
            title: if any_failed {
                format!("任务图执行异常：{title}")
            } else {
                format!("任务图已交付：{title}")
            },
            body: format!(
                "完成 {ok_cnt}/{} 个小组 | graph_id={}",
                procs.len(),
                &graph_id.to_string()[..8]
            ),
            link: Some(format!("http://{bind}/")),
            timestamp: Utc::now(),
        };
        let engine = self.clone();
        tokio::spawn(async move {
            let res = send_webhook_notification(&notif_cfg, &payload).await;
            engine.push_log(
                None,
                None,
                "notify",
                format!(
                    "webhook {:?} ok={} ({})",
                    res.provider, res.ok, res.detail
                ),
            );
        });
    }

    // ---- Asset Library & v1 vs v2 Side-by-Side Diff ----

    /// Lists deliverables across all TaskGraphs (including archived graphs) with version-family
    /// grouping (`v1` / `v2` / `v3`), OSS URIs, HTML detection, and keyword search.
    pub fn list_assets(
        &self,
        query: Option<&str>,
        only_html: bool,
        limit: Option<usize>,
    ) -> Vec<AssetItem> {
        let graphs = self.inner.graphs.read().unwrap();
        let procs = self.inner.processes.read().unwrap();
        let units = self.inner.task_units.read().unwrap();
        let q = query.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());

        let mut items: Vec<AssetItem> = procs
            .values()
            .filter(|p| {
                p.artifact_uri.is_some()
                    || p.output.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
            })
            .filter_map(|p| {
                let g = graphs.get(&p.graph_id)?;
                let (family, vtag) = split_version_family(&g.title);
                let task_name = units
                    .get(&p.process_id)
                    .map(|u| u.name.clone())
                    .unwrap_or_else(|| p.task_id.clone());
                let preview = p
                    .output
                    .as_deref()
                    .map(|s| make_inline_preview(s, 180))
                    .unwrap_or_default();
                let has_html = p.html_artifact_uri.is_some()
                    || p.output
                        .as_deref()
                        .map(|s| extract_html_document(s).is_some())
                        .unwrap_or(false);
                if only_html && !has_html {
                    return None;
                }
                if let Some(ref needle) = q {
                    let hay = format!(
                        "{} {} {} {} {} {}",
                        g.title,
                        family,
                        p.task_id,
                        task_name,
                        p.artifact_uri.as_deref().unwrap_or(""),
                        preview
                    )
                    .to_lowercase();
                    if !hay.contains(needle) {
                        return None;
                    }
                }
                Some(AssetItem {
                    process_id: p.process_id,
                    graph_id: p.graph_id,
                    graph_title: g.title.clone(),
                    version_family: family,
                    version_tag: vtag,
                    task_id: p.task_id.clone(),
                    task_name,
                    state: p.state,
                    artifact_uri: p.artifact_uri.clone(),
                    html_artifact_uri: p.html_artifact_uri.clone(),
                    output_bytes: p.output_bytes,
                    has_html,
                    preview,
                    updated_at: p.updated_at,
                })
            })
            .collect();

        items.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        if let Some(lim) = limit {
            items.truncate(lim.max(1));
        }
        items
    }

    /// Hydrates two historical deliverables from ObjectStore (Silo OSS / Hybrid / Local)
    /// and computes a line-level LCS Diff plus optional side-by-side HTML preview payloads.
    pub async fn diff_assets(
        &self,
        left_process_id: ProcessId,
        right_process_id: ProcessId,
    ) -> Result<AssetDiffResponse, KernelError> {
        let all = self.list_assets(None, false, None);
        let left_meta = all
            .iter()
            .find(|a| a.process_id == left_process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(left_process_id))?;
        let right_meta = all
            .iter()
            .find(|a| a.process_id == right_process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(right_process_id))?;

        let left_out = self.fetch_process_output(left_process_id).await?;
        let right_out = self.fetch_process_output(right_process_id).await?;

        let left_clean = strip_node_prefix(&left_out.output).to_string();
        let right_clean = strip_node_prefix(&right_out.output).to_string();
        let left_html = extract_html_document(&left_clean);
        let right_html = extract_html_document(&right_clean);

        let (diff_lines, stats) = compute_line_diff(&left_clean, &right_clean, 1500);
        let mut left_final = left_meta;
        left_final.has_html = left_final.has_html || left_html.is_some();
        let mut right_final = right_meta;
        right_final.has_html = right_final.has_html || right_html.is_some();

        Ok(AssetDiffResponse {
            left: left_final,
            right: right_final,
            stats,
            diff_lines,
            left_text: left_clean,
            right_text: right_clean,
            left_html,
            right_html,
        })
    }
}

/// Normalizes `"Foo · v2"` into `("Foo", "v2")`, or `"Foo"` into `("Foo", "v1")`.
pub fn split_version_family(title: &str) -> (String, String) {
    let trimmed = title.trim();
    if let Some((base, suffix)) = trimmed.rsplit_once(" · v") {
        let num = suffix.trim();
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return (base.trim().to_string(), format!("v{num}"));
        }
    }
    (trimmed.to_string(), "v1".to_string())
}

/// Computes a clean line-by-line LCS diff with prefix/suffix trimming and bounded memory.
pub fn compute_line_diff(
    left: &str,
    right: &str,
    max_output_lines: usize,
) -> (Vec<DiffLine>, AssetDiffStats) {
    let l_lines: Vec<&str> = left.lines().collect();
    let r_lines: Vec<&str> = right.lines().collect();

    let mut prefix = 0usize;
    while prefix < l_lines.len() && prefix < r_lines.len() && l_lines[prefix] == r_lines[prefix] {
        prefix += 1;
    }

    let mut l_end = l_lines.len();
    let mut r_end = r_lines.len();
    while l_end > prefix && r_end > prefix && l_lines[l_end - 1] == r_lines[r_end - 1] {
        l_end -= 1;
        r_end -= 1;
    }

    let mut all_diff: Vec<DiffLine> = Vec::new();
    for (idx, line) in l_lines.iter().take(prefix).enumerate() {
        all_diff.push(DiffLine {
            kind: DiffLineKind::Equal,
            left_line: Some(idx + 1),
            right_line: Some(idx + 1),
            text: (*line).to_string(),
        });
    }

    let l_mid = &l_lines[prefix..l_end];
    let r_mid = &r_lines[prefix..r_end];
    let m = l_mid.len();
    let n = r_mid.len();

    if m * n <= 250_000 {
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if l_mid[i] == r_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if l_mid[i] == r_mid[j] {
                all_diff.push(DiffLine {
                    kind: DiffLineKind::Equal,
                    left_line: Some(prefix + i + 1),
                    right_line: Some(prefix + j + 1),
                    text: l_mid[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                all_diff.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    left_line: Some(prefix + i + 1),
                    right_line: None,
                    text: l_mid[i].to_string(),
                });
                i += 1;
            } else {
                all_diff.push(DiffLine {
                    kind: DiffLineKind::Added,
                    left_line: None,
                    right_line: Some(prefix + j + 1),
                    text: r_mid[j].to_string(),
                });
                j += 1;
            }
        }
        while i < m {
            all_diff.push(DiffLine {
                kind: DiffLineKind::Removed,
                left_line: Some(prefix + i + 1),
                right_line: None,
                text: l_mid[i].to_string(),
            });
            i += 1;
        }
        while j < n {
            all_diff.push(DiffLine {
                kind: DiffLineKind::Added,
                left_line: None,
                right_line: Some(prefix + j + 1),
                text: r_mid[j].to_string(),
            });
            j += 1;
        }
    } else {
        for (i, line) in l_mid.iter().enumerate() {
            all_diff.push(DiffLine {
                kind: DiffLineKind::Removed,
                left_line: Some(prefix + i + 1),
                right_line: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in r_mid.iter().enumerate() {
            all_diff.push(DiffLine {
                kind: DiffLineKind::Added,
                left_line: None,
                right_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    }

    let suffix_len = l_lines.len() - l_end;
    for k in 0..suffix_len {
        all_diff.push(DiffLine {
            kind: DiffLineKind::Equal,
            left_line: Some(l_end + k + 1),
            right_line: Some(r_end + k + 1),
            text: l_lines[l_end + k].to_string(),
        });
    }

    let added_lines = all_diff
        .iter()
        .filter(|d| d.kind == DiffLineKind::Added)
        .count();
    let removed_lines = all_diff
        .iter()
        .filter(|d| d.kind == DiffLineKind::Removed)
        .count();
    let unchanged_lines = all_diff
        .iter()
        .filter(|d| d.kind == DiffLineKind::Equal)
        .count();

    let truncated = all_diff.len() > max_output_lines;
    if truncated {
        all_diff.truncate(max_output_lines);
    }

    (
        all_diff,
        AssetDiffStats {
            added_lines,
            removed_lines,
            unchanged_lines,
            left_bytes: left.len(),
            right_bytes: right.len(),
            truncated,
        },
    )
}

fn detect_lan_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    Some(addr.ip().to_string())
}

/// Computes the next incremental iteration title (`Foo` -> `Foo · v2`, `Foo · v2` -> `Foo · v3`).
pub fn bump_iteration_title(title: &str) -> String {
    let trimmed = title.trim();
    if let Some((base, suffix)) = trimmed.rsplit_once(" · v") {
        if let Ok(n) = suffix.trim().parse::<u32>() {
            return format!("{} · v{}", base.trim(), n + 1);
        }
    }
    format!("{trimmed} · v2")
}

/// Builds a compact inline preview string stored inside SQLite after offloading full output.
pub fn make_inline_preview(raw: &str, max_chars: usize) -> String {
    let clean = strip_node_prefix(raw);
    let compact: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let cut: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// Compacts oversized upstream deliverables before forwarding to downstream squads so
/// multi-stage DAGs inherit hard SPEC headers and clean final summaries without token snowballing.
pub fn compact_upstream_output(raw: &str, max_chars: usize) -> String {
    let total = raw.chars().count();
    if total <= max_chars || max_chars < 200 {
        return raw.to_string();
    }
    let head_len = (max_chars * 65) / 100;
    let tail_len = max_chars.saturating_sub(head_len);
    let head: String = raw.chars().take(head_len).collect();
    let tail: String = raw.chars().skip(total.saturating_sub(tail_len)).collect();
    let omitted = total.saturating_sub(head_len + tail_len);
    format!(
        "{head}\n\n... [AIMP context compaction: omitted {omitted} chars of verbose middle body] ...\n\n{tail}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_proto::{AcceptanceSpec, BudgetLimit, ModelTier, RuntimeKind, RuntimeSpec, WorkerKind};
    use tempfile::TempDir;

    #[test]
    fn sqlite_persists_state_and_cost_ledger_and_recovers_orphans() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("kernel-state.db");

        let graph = TaskGraph::new(
            "persistent-build",
            vec![TaskUnit {
                id: "compile".into(),
                name: "Compile".into(),
                description: "Build workspace".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "cargo check".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;

        {
            let engine =
                KernelEngine::open_sqlite(&db_path, AuditLedger::in_memory(), None, "gemini-2.5-pro")
                    .unwrap();
            let (tx, _rx) = mpsc::unbounded_channel();
            engine.register_node(
                "node-1".into(),
                "node-1".into(),
                NodeCapabilities {
                    os: "windows".into(),
                    arch: "x86_64".into(),
                    cpu_cores: 8,
                    memory_mb: 16384,
                    gpu_count: 0,
                    runtimes: vec![RuntimeKind::Mock],
                    labels: BTreeMap::new(),
                },
                NodeMetrics::default(),
                tx,
            );
            let procs = engine.submit_graph(graph).unwrap();
            let pid = procs[0].process_id;
            engine.record_model_usage(
                Some(gid),
                Some("compile".into()),
                "openai_compat".into(),
                "deepseek-chat".into(),
                ModelTier::Weak,
                1000,
                500,
                420,
            );
            engine.handle_process_update(
                "node-1",
                pid,
                ProcessState::Running,
                Some("mock-c1".into()),
                Some(Checkpoint {
                    task_id: "compile".into(),
                    attempt: 1,
                    step_index: 2,
                    summary: "halfway compiled".into(),
                    worktree_branch: None,
                    completed_actions: vec!["fetch".into(), "parse".into()],
                    timestamp: Utc::now(),
                }),
                None,
                None,
            );
        }

        let recovered =
            KernelEngine::open_sqlite(&db_path, AuditLedger::in_memory(), None, "gemini-2.5-pro")
                .unwrap();
        let procs = recovered.graph_processes(gid);
        assert_eq!(procs.len(), 1);
        assert_eq!(procs[0].state, ProcessState::Orphaned);
        assert_eq!(
            procs[0].checkpoint.as_ref().unwrap().summary,
            "halfway compiled"
        );
        let costs = recovered.cost_summary();
        assert_eq!(costs.total_calls, 1);
        assert_eq!(costs.total_tokens, 1500);
        assert!(costs.total_estimated_cost_usd > 0.0);

        let (tx2, mut rx2) = mpsc::unbounded_channel();
        recovered.register_node(
            "node-2".into(),
            "node-2".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 16,
                memory_mb: 32768,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx2,
        );

        let dispatched = rx2.try_recv().expect("recovered task must dispatch to node-2");
        match dispatched {
            KernelToNode::DispatchTask {
                resume_checkpoint, ..
            } => {
                assert_eq!(
                    resume_checkpoint.as_ref().unwrap().summary,
                    "halfway compiled"
                );
            }
            other => panic!("expected DispatchTask, got {other:?}"),
        }
    }

    #[test]
    fn downstream_dag_task_receives_upstream_outputs_in_dispatch() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-1".into(),
            "node-1".into(),
            NodeCapabilities {
                os: "windows".into(),
                arch: "x86_64".into(),
                cpu_cores: 8,
                memory_mb: 16384,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );

        let graph = TaskGraph::new(
            "context-handoff",
            vec![
                TaskUnit {
                    id: "plan".into(),
                    name: "Plan".into(),
                    description: "Design".into(),
                    depends_on: vec![],
                    model_tier: ModelTier::Strong,
                    allow_escalation: false,
                    runtime: RuntimeSpec::Mock,
                    worker: WorkerKind::ShellCommand {
                        command: "echo spec".into(),
                    },
                    resource_claims: vec![],
                    budget: BudgetLimit::default(),
                    acceptance: AcceptanceSpec::default(),
                    git_worktree: None,
                    required_labels: BTreeMap::new(),
                },
                TaskUnit {
                    id: "impl".into(),
                    name: "Impl".into(),
                    description: "Code".into(),
                    depends_on: vec!["plan".into()],
                    model_tier: ModelTier::Weak,
                    allow_escalation: true,
                    runtime: RuntimeSpec::Mock,
                    worker: WorkerKind::ShellCommand {
                        command: "echo code".into(),
                    },
                    resource_claims: vec![],
                    budget: BudgetLimit::default(),
                    acceptance: AcceptanceSpec::default(),
                    git_worktree: None,
                    required_labels: BTreeMap::new(),
                },
            ],
        );

        let procs = engine.submit_graph(graph).unwrap();
        let plan_pid = procs.iter().find(|p| p.task_id == "plan").unwrap().process_id;
        let _ = rx.try_recv().unwrap();

        engine.handle_process_update(
            "node-1",
            plan_pid,
            ProcessState::Completed,
            None,
            None,
            Some("SPEC: pub trait Scheduler {}".into()),
            None,
        );

        match rx.try_recv().unwrap() {
            KernelToNode::DispatchTask {
                task,
                upstream_outputs,
                ..
            } => {
                assert_eq!(task.id, "impl");
                assert_eq!(
                    upstream_outputs.get("plan").map(String::as_str),
                    Some("SPEC: pub trait Scheduler {}")
                );
            }
            other => panic!("expected DispatchTask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn human_in_the_loop_suspends_and_resumes_worker_on_approval() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-1".into(),
            "node-1".into(),
            NodeCapabilities {
                os: "windows".into(),
                arch: "x86_64".into(),
                cpu_cores: 8,
                memory_mb: 16384,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );

        let graph = TaskGraph::new(
            "hitl-test",
            vec![TaskUnit {
                id: "deploy".into(),
                name: "Deploy".into(),
                description: "Deploy service".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "kubectl apply -f prod.yaml".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        let procs = engine.submit_graph(graph).unwrap();
        let pid = procs[0].process_id;
        let _ = rx.try_recv().unwrap();

        // No strong LLM configured + non-trivial command -> fallback supervisor returns EscalateHuman!
        let req_id = Uuid::new_v4();
        engine
            .handle_supervision_ask(
                "node-1",
                SupervisionRequest {
                    request_id: req_id,
                    graph_id: gid,
                    task_id: "deploy".into(),
                    process_id: pid,
                    worker_model: "shell-worker".into(),
                    active_tier: ModelTier::Weak,
                    action_kind: ActionKind::ShellCommand,
                    payload: "kubectl apply -f prod.yaml".into(),
                    target_paths: vec![],
                    diff_preview: None,
                    tokens_used: 0,
                    elapsed_secs: 1,
                },
            )
            .await;

        // Process is now WaitingApproval and queued for human decision (no reply sent yet!).
        assert!(rx.try_recv().is_err());
        assert_eq!(engine.graph_processes(gid)[0].state, ProcessState::WaitingApproval);
        let pending = engine.list_pending_approvals();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].request_id, req_id);

        // Human operator approves -> process returns to Running and node receives SupervisionReply!
        engine
            .decide_human_approval(
                req_id,
                SupervisionVerdict::Approve {
                    reason: "verified prod manifest".into(),
                    stdin_response: Some("y".into()),
                },
            )
            .unwrap();

        assert_eq!(engine.list_pending_approvals().len(), 0);
        assert_eq!(engine.graph_processes(gid)[0].state, ProcessState::Running);
        match rx.try_recv().unwrap() {
            KernelToNode::SupervisionReply {
                request_id,
                verdict: SupervisionVerdict::Approve { .. },
            } => assert_eq!(request_id, req_id),
            other => panic!("expected SupervisionReply::Approve, got {other:?}"),
        }
    }

    #[test]
    fn upstream_compaction_keeps_short_verbatim_and_caps_bloated_outputs() {
        let short = "[node-1] SPEC: concise contract";
        assert_eq!(compact_upstream_output(short, 3_000), short);

        let bloated = format!(
            "## SPEC CONTRACT\n{}\n## FINAL EXPORTS\nREADY",
            "x".repeat(8_000)
        );
        let compacted = compact_upstream_output(&bloated, 1_000);
        assert!(compacted.chars().count() <= 1_120);
        assert!(compacted.starts_with("## SPEC CONTRACT"));
        assert!(compacted.contains("AIMP context compaction"));
        assert!(compacted.ends_with("READY"));
    }

    #[tokio::test]
    async fn terminal_gc_reclaims_supervisors_and_archives_deliverables_and_rolls_milestones() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-m".into(),
            "node-m".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 8192,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::HostProcess, RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );

        let proj = engine
            .start_milestone_project(MilestoneStartRequest {
                goal: "Build a huge multi-stage AI RPG".into(),
                title: Some("Huge RPG".into()),
                milestones_count: Some(2),
                squads_per_milestone: Some(2),
                autonomy: AutonomyMode::FullAuto,
                workspace_dir: None,
            })
            .await
            .unwrap();
        assert_eq!(proj.stages.len(), 2);
        let m1_gid = proj.stages[0].graph_id.unwrap();

        // Complete all M1 units sequentially as they are dispatched.
        let mut completed_m1 = 0usize;
        while let Ok(msg) = rx.try_recv() {
            if let KernelToNode::DispatchTask {
                process_id,
                graph_id,
                task,
                ..
            } = msg
            {
                if graph_id == m1_gid {
                    engine.handle_process_update(
                        "node-m",
                        process_id,
                        ProcessState::Completed,
                        None,
                        None,
                        Some(format!(
                            "[node-m] # {} done\n<!DOCTYPE html><html><body>M1</body></html>",
                            task.id
                        )),
                        None,
                    );
                    completed_m1 += 1;
                }
            }
        }
        assert!(completed_m1 >= 2);

        // Disk deliverables were auto-archived with .md and .html!
        let delivs = engine.list_graph_deliverables(m1_gid).unwrap();
        assert!(delivs.files.iter().any(|f| f.filename.ends_with(".md")));
        assert!(delivs.files.iter().any(|f| f.filename.ends_with(".html")));

        // Archiving M1 offloads outputs and GC confirms 0 stale supervisors for M1.
        let gc = engine.archive_graph(m1_gid).unwrap();
        assert_eq!(gc.archived_graphs, 1);

        // Give async rollover task a moment to plan & dispatch M2!
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let updated = engine.list_milestone_projects();
        assert_eq!(updated[0].current_stage, 2);
        assert_eq!(updated[0].stages[0].status, MilestoneStatus::Completed);
        assert!(updated[0].stages[1].graph_id.is_some());
    }

    #[tokio::test]
    async fn offloads_bulky_outputs_to_object_store_and_loads_full_content_on_demand() {
        let store = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(store, AuditLedger::in_memory(), None, "deepseek-chat")
                .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-oss".into(),
            "node-oss".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 8192,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );

        let graph = TaskGraph::new(
            "oss-slimming-test",
            vec![TaskUnit {
                id: "render_game".into(),
                name: "Render Game".into(),
                description: "Emit full HTML".into(),
                depends_on: vec![],
                model_tier: ModelTier::Medium,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo ok".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        let procs = engine.submit_graph(graph).unwrap();
        let pid = procs[0].process_id;
        let _ = rx.try_recv().unwrap();

        let big_html = format!(
            "[node-oss] <!DOCTYPE html><html><body>{}</body></html>",
            "PIXEL_TILE_".repeat(80)
        );
        engine
            .handle_process_update_with_patch(
                "node-oss",
                pid,
                ProcessState::Completed,
                None,
                None,
                Some(big_html.clone()),
                None,
                None,
            )
            .await;

        let proc_rec = engine.graph_processes(gid).pop().unwrap();
        // Control-plane record only holds <=240 char preview + object store URIs!
        assert!(proc_rec.output.as_deref().unwrap().chars().count() <= 245);
        assert!(proc_rec.artifact_uri.as_deref().unwrap().starts_with("local://"));
        assert!(proc_rec
            .html_artifact_uri
            .as_deref()
            .unwrap()
            .ends_with(".html"));
        assert!(proc_rec.output_bytes.unwrap() > 800);

        // On-demand fetch retrieves the full content from ObjectStore transparently.
        let full = engine.fetch_process_output(pid).await.unwrap();
        assert_eq!(full.source, "object_store");
        assert!(full.output.contains("<!DOCTYPE html>"));
        assert!(full.output.contains("</html>"));
    }

    #[tokio::test]
    async fn phase11_follow_up_hot_config_secret_masking_and_doctor() {
        assert_eq!(bump_iteration_title("未白镇样段"), "未白镇样段 · v2");
        assert_eq!(bump_iteration_title("未白镇样段 · v2"), "未白镇样段 · v3");

        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(store, AuditLedger::in_memory(), None, "deepseek-reasoner")
                .unwrap();

        let raw_api_secret = "sk-TOPSECRET_NEVER_EXPOSE_987654321";
        let raw_oss_secret = "OSS_SECRET_NEVER_EXPOSE_123456";
        let mut cfg = AimpConfig {
            supervisor: Some(aimp_model::ModelSlotConfig {
                provider: aimp_model::ProviderKind::Mock,
                model: "deepseek-reasoner".into(),
                base_url: None,
                api_key_env: None,
                api_key: Some(raw_api_secret.into()),
                max_rpm: 30,
            }),
            ..Default::default()
        };
        cfg.storage.local_dir = dir.path().join("v1").display().to_string();
        cfg.storage.access_key_id = Some("AK_SECRET_KEY_ID_999".into());
        cfg.storage.access_key_secret = Some(raw_oss_secret.into());
        engine.attach_runtime_config(cfg, Some("test.toml".into()));

        // Masked runtime config view must NEVER contain raw secrets.
        let view = engine.runtime_config_view();
        let json_str = serde_json::to_string(&view).unwrap();
        assert!(!json_str.contains(raw_api_secret));
        assert!(!json_str.contains(raw_oss_secret));
        assert!(view.storage.credentials_configured);

        // Hot-switch storage local_dir and supervisor model without restart.
        let alt_dir = dir.path().join("v2").display().to_string();
        let upd = engine
            .hot_update_storage(StorageHotUpdateRequest {
                backend: StorageBackendKind::Local,
                local_dir: Some(alt_dir.clone()),
                inline_preview_chars: Some(180),
                endpoint: None,
                bucket: None,
                region: None,
                prefix: None,
                auth_scheme: None,
                path_style: None,
                public_base_url: None,
                access_key_id: None,
                access_key_secret: None,
            })
            .await
            .unwrap();
        assert!(upd.probe.ok);
        assert_eq!(upd.config.storage.inline_preview_chars, 180);

        let sup_view = engine
            .hot_update_supervisor(SupervisorHotUpdateRequest {
                supervisor_model: Some("deepseek-chat".into()),
                inline_preview_chars: None,
            })
            .unwrap();
        assert_eq!(sup_view.supervisor_model, "deepseek-chat");
        assert_eq!(engine.overview().supervisor_model, "deepseek-chat");

        // Submit a graph, complete it, and verify follow_up_graph produces a v2 graph.
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-fup".into(),
            "node-fup".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 8192,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );
        let graph = TaskGraph::new(
            "Pixel Demo",
            vec![TaskUnit {
                id: "build".into(),
                name: "Build".into(),
                description: "Build pixel demo".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo ok".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let src_gid = graph.graph_id;
        let procs = engine.submit_graph(graph).unwrap();
        let _ = rx.try_recv().unwrap();
        engine
            .handle_process_update_with_patch(
                "node-fup",
                procs[0].process_id,
                ProcessState::Completed,
                None,
                None,
                Some("Baseline v1 pixel world specification and working canvas loop.".into()),
                None,
                None,
            )
            .await;

        let fup = engine
            .follow_up_graph(
                src_gid,
                FollowUpRequest {
                    instruction: "Add day-night cycle and NPC dialogue box".into(),
                    title: None,
                    autonomy: Some(AutonomyMode::FullAuto),
                    max_squads: Some(3),
                    workspace_dir: None,
                    auto_dispatch: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(fup.title, "Pixel Demo · v2");
        assert!(fup.compiled_units >= 2);

        // Doctor returns passing storage + audit checks.
        let doc = engine.run_doctor().await;
        assert!(doc.ok);
        assert!(doc.storage_probe.ok);
    }

    #[tokio::test]
    async fn phase12_label_affinity_and_hot_model_broadcast() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx_cpu, mut rx_cpu) = mpsc::unbounded_channel();
        let (tx_gpu, mut rx_gpu) = mpsc::unbounded_channel();

        let mut gpu_labels = BTreeMap::new();
        gpu_labels.insert("gpu".to_string(), "rtx".to_string());
        engine.register_node(
            "node-cpu".into(),
            "cpu-worker".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 8,
                memory_mb: 16384,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx_cpu,
        );
        engine.register_node(
            "node-gpu".into(),
            "gpu-worker".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 16,
                memory_mb: 32768,
                gpu_count: 1,
                runtimes: vec![RuntimeKind::Mock],
                labels: gpu_labels.clone(),
            },
            NodeMetrics::default(),
            tx_gpu,
        );

        let graph = TaskGraph::new(
            "gpu-affinity-dag",
            vec![TaskUnit {
                id: "render_3d".into(),
                name: "Render 3D".into(),
                description: "Needs RTX GPU node".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo render".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: gpu_labels,
            }],
        );
        engine.submit_graph(graph).unwrap();

        // Task must be dispatched ONLY to node-gpu, NOT node-cpu!
        assert!(rx_cpu.try_recv().is_err());
        let dispatched = rx_gpu.try_recv().unwrap();
        assert!(matches!(dispatched, KernelToNode::DispatchTask { .. }));

        // Hot-updating a model tier broadcasts UpdateModelTier to ALL connected nodes!
        let view = engine
            .hot_update_model_tier(ModelTierHotUpdateRequest {
                tier: "weak".into(),
                provider: ProviderKind::Mock,
                model: "ollama/qwen2.5-coder:7b".into(),
                base_url: Some("http://127.0.0.1:11434/v1".into()),
                api_key: None,
                max_rpm: Some(120),
            })
            .unwrap();
        assert!(view
            .models
            .iter()
            .any(|m| m.tier == "weak" && m.model == "ollama/qwen2.5-coder:7b"));
        assert!(matches!(
            rx_cpu.try_recv().unwrap(),
            KernelToNode::UpdateModelTier {
                tier: ModelTier::Weak,
                ..
            }
        ));
        assert!(matches!(
            rx_gpu.try_recv().unwrap(),
            KernelToNode::UpdateModelTier {
                tier: ModelTier::Weak,
                ..
            }
        ));

        // Join command helper works cleanly.
        let join = engine.node_join_command();
        assert!(join.command.contains("aimp node join"));
    }

    #[tokio::test]
    async fn phase13_asset_library_version_grouping_and_lcs_diff() {
        assert_eq!(
            split_version_family("未白镇样段"),
            ("未白镇样段".into(), "v1".into())
        );
        assert_eq!(
            split_version_family("未白镇样段 · v2"),
            ("未白镇样段".into(), "v2".into())
        );

        let (diff, stats) = compute_line_diff(
            "line1\nold_line\nline3\n",
            "line1\nnew_line_a\nnew_line_b\nline3\n",
            500,
        );
        assert_eq!(stats.unchanged_lines, 2);
        assert_eq!(stats.removed_lines, 1);
        assert_eq!(stats.added_lines, 2);
        assert!(diff.iter().any(|d| d.kind == DiffLineKind::Added && d.text == "new_line_a"));

        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-asset".into(),
            "node-asset".into(),
            NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 8192,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics::default(),
            tx,
        );

        let g1 = TaskGraph::new(
            "Pixel Town",
            vec![TaskUnit {
                id: "render".into(),
                name: "Render".into(),
                description: "v1".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo v1".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let p1 = engine.submit_graph(g1).unwrap()[0].process_id;
        let _ = rx.try_recv().unwrap();
        engine
            .handle_process_update_with_patch(
                "node-asset",
                p1,
                ProcessState::Completed,
                None,
                None,
                Some("<!DOCTYPE html><html><body><h1>v1 Town</h1></body></html>".into()),
                None,
                None,
            )
            .await;

        let g2 = TaskGraph::new(
            "Pixel Town · v2",
            vec![TaskUnit {
                id: "render".into(),
                name: "Render".into(),
                description: "v2".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo v2".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let p2 = engine.submit_graph(g2).unwrap()[0].process_id;
        let _ = rx.try_recv().unwrap();
        engine
            .handle_process_update_with_patch(
                "node-asset",
                p2,
                ProcessState::Completed,
                None,
                None,
                Some("<!DOCTYPE html><html><body><h1>v2 Town + Day/Night</h1></body></html>".into()),
                None,
                None,
            )
            .await;

        let assets = engine.list_assets(Some("pixel"), true, Some(10));
        assert_eq!(assets.len(), 2);
        assert!(assets.iter().all(|a| a.version_family == "Pixel Town"));

        let res = engine.diff_assets(p1, p2).await.unwrap();
        assert!(res.left_html.is_some() && res.right_html.is_some());
        assert_eq!(res.stats.added_lines, 1);
        assert_eq!(res.stats.removed_lines, 1);
    }
}
