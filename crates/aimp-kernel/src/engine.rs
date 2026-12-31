mod backup;
mod deploy_wizard;
pub(crate) mod fleet;
mod governance;
mod monitor;
pub(crate) mod operations;
pub use operations::TaskExecutionPolicy;
mod vault;
pub use vault::generate_backup_key;
mod quota;
mod reconcile;
mod recovery;
mod reservations;
mod workspace_sync;
use workspace_sync::{StagedSnapshot, WorkspaceSchedule};
pub use backup::{
    restore_backup_archive, verify_backup_archive_bytes, BackupEntryHash, ControlPlaneBackupInfo,
    ControlPlaneBackupManifest, ControlPlaneBackupVerifyReport, ControlPlaneRestoreReport,
};
pub use deploy_wizard::{
    deploy_wizard_presets, DeployWizardBundle, DeployWizardPreset, DeployWizardRequest,
    GeneratedCommand, GeneratedConfigFile,
};
pub use governance::{
    AuditCategoryCounts, AuditCenterSummary, AuditFilter, UserResourceConsumption,
    UserStoragePurgeReport, UserStorageUsage,
};
pub use monitor::{ClusterMonitorSummary, MachineMonitorCard, MonitorAlert, MonitorReconcileStatus};
pub use reconcile::{
    MissingReferenceInfo, OrphanedObjectInfo, StorageReconcileReport, UserStorageDrift,
};
pub use quota::AccountQuota;
use quota::{occupies_slot, UsageBook};
use crate::auth::Supervisor;
use crate::artifacts::{
    archive_task_deliverable, build_zip_archive, extract_html_document, graph_deliverable_dir,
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
    plan_goal_into_graph_with_defaults, GoalPlanRequest, GoalPlanResponse, PlannedSquadSummary,
};
use crate::scheduler::{CreateScheduleRequest, ScheduleRegistry, ScheduledJob};
use crate::store::{SqliteStateStore, StoreError, UsageRecord};
use aimp_model::{
    builtin_model_presets, estimate_cost_usd, extract_origin, fetch_provider_balances, mask_secret,
    save_config_to_toml, AimpConfig, BalanceStatus, ChatMessage, LlmProvider, LlmRequest,
    ModelProviderPreset, ModelSlotConfig, NotificationProviderKind, ProviderBalanceInfo,
    ProviderKind, StorageBackendKind,
};
use aimp_proto::{
    decode_base64, ActionKind, ArtifactFileEntry, ArtifactFilePayload, AuditEvent, AutonomyMode,
    Checkpoint, IrValidationError, KernelToNode, ModelTier, NodeCapabilities, NodeId, NodeInfo,
    NodeMetrics, ProcessId, ProcessRecord, ProcessState, SupervisionRequest, SupervisionVerdict,
    TaskGraph, TaskUnit, WorkerKind,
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

/// Classifies worker failure messages into fatal (never auto-retry) vs retryable logical/transient errors.
pub(crate) fn is_fatal_non_retryable_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "blocked by security policy",
        "repeated dangerous action",
        "out-of-scope path",
        "killed via operator",
        "token budget exceeded",
        "duration budget exceeded",
        "stall detected",
        "stuck in infinite loop",
        "invalid_api_key",
        "invalid_request_error",
        "authentication failed",
        "unauthorized",
        "(401)",
        "(403)",
        "http 401",
        "http 403",
        "no endpoint registered",
        "not found for api version",
        "oversized",
        "output exceeds",
        "exceeds limit",
        "result exceeds max_task_output_bytes",
        "invalid result file",
        "workspace capture failed",
        "workspace exceeds ",
        "invalid workspace ",
        "storage quota exceeded",
        "workspace snapshot could not be committed",
        "workspace publication failed",
        "corrupted snapshot",
        "permission denied",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

#[derive(Debug, Error)]
pub enum KernelError {
    #[error("invalid task graph: {0}")]
    InvalidGraph(#[from] IrValidationError),
    #[error("graph id already submitted: {0}")]
    DuplicateGraph(Uuid),
    #[error("this supervisor is not allowed to execute code or use worker files")]
    ExecutionDenied,
    #[error("worker access denied: {0}")]
    WorkerDenied(&'static str),
    #[error("supervisor quota exceeded: {0}")]
    QuotaExceeded(&'static str),
    #[error("graph not found: {0}")]
    GraphNotFound(Uuid),
    #[error("process not found: {0}")]
    ProcessNotFound(ProcessId),
    #[error("pending approval request not found: {0}")]
    ApprovalNotFound(Uuid),
    #[error("approval session changed; review the latest request before retrying")]
    ApprovalSessionChanged,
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
    /// No live worker is waiting. Approve retries the task without replaying a past verdict.
    #[serde(default)]
    pub detached: bool,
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
    #[serde(default)]
    pub account_quotas: Vec<AccountQuota>,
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
    #[serde(default)]
    pub paused_quota_processes: usize,
    pub active_leases: usize,
    pub pending_approvals: usize,
    pub total_tokens: u64,
    pub total_estimated_cost_usd: f64,
    pub audit_records: usize,
    pub audit_verified: bool,
    pub audit_head_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_port: Option<u16>,
    #[serde(default)]
    pub ws_separated: bool,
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
    #[serde(default)]
    pub owner_id: Option<String>,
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
    #[serde(default)]
    pub api_key_env: Option<String>,
    pub key_configured: bool,
    pub key_masked: Option<String>,
    pub max_rpm: usize,
    #[serde(default)]
    pub fallbacks: Vec<MaskedModelSlotView>,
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
pub struct FallbackSlotInput {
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
    /// Optional ordered list of fallback models for this tier (weak/medium/strong).
    #[serde(default)]
    pub fallbacks: Option<Vec<FallbackSlotInput>>,
    /// When true and a real `.toml` config file is loaded, persists changes back to disk.
    #[serde(default)]
    pub persist_to_toml: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelTestChatRequest {
    pub tier: String,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelTestChatResponse {
    pub ok: bool,
    pub tier: String,
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub reply_preview: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub error: Option<String>,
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
    #[serde(default)]
    pub notify_on_node_offline: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageOverride {
    pub backend: StorageBackendKind,
    pub local_dir: String,
    pub inline_preview_chars: usize,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    pub prefix: String,
    #[serde(default)]
    pub auth_scheme: Option<String>,
    pub path_style: bool,
    #[serde(default)]
    pub public_base_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSlotOverride {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    pub max_rpm: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotificationOverride {
    pub enabled: bool,
    pub provider: NotificationProviderKind,
    #[serde(default)]
    pub webhook_url: Option<String>,
    pub notify_on_complete: bool,
    pub notify_on_failure: bool,
    pub notify_on_approval: bool,
    pub notify_on_low_balance: bool,
    #[serde(default)]
    pub notify_on_node_offline: Option<bool>,
}

/// Secret-safe persistent runtime hot-config overrides (`aimp.overrides.json`).
/// Never writes `aimp.toml` API keys or OSS credentials to disk and never mutates `aimp.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeOverrides {
    #[serde(default)]
    pub supervisor_model: Option<String>,
    #[serde(default)]
    pub storage: Option<StorageOverride>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelSlotOverride>,
    #[serde(default)]
    pub notifications: Option<NotificationOverride>,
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
    #[serde(default)]
    pub artifact_bundle_uri: Option<String>,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub file_extensions: Vec<String>,
    #[serde(default)]
    pub artifact_files: Vec<ArtifactFileEntry>,
    pub output_bytes: Option<u64>,
    pub has_html: bool,
    pub preview: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessFilesResponse {
    pub process_id: ProcessId,
    pub graph_id: Uuid,
    pub task_id: String,
    pub bundle_uri: Option<String>,
    pub storage_backend: String,
    pub files: Vec<ArtifactFileEntry>,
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

impl ConnectedNode {
    fn upgrading(&self) -> bool {
        self.upgrade_until
            .is_some_and(|until| until > std::time::Instant::now())
    }
}

struct ConnectedNode {
    upgrade_until: Option<std::time::Instant>,
    bound: bool,
    disconnect: Option<tokio::sync::oneshot::Sender<()>>,
    samples: VecDeque<fleet::Sample>,
    model_tiers: Vec<ModelTier>,
    info: NodeInfo,
    tx: mpsc::UnboundedSender<KernelToNode>,
}

struct ReadyTask {
    resources: aimp_proto::DockerResources,
    pid: ProcessId,
    graph_id: Uuid,
    task_id: String,
    prev_node: Option<NodeId>,
    is_orphan: bool,
    submitted: DateTime<Utc>,
}

struct StoredReport {
    uri: String,
    html_uri: Option<String>,
    bytes: u64,
    html_bytes: u64,
    _permit: Option<quota::StoragePermit>,
}

impl StoredReport {
    fn attach(&self, process: &mut ProcessRecord) {
        process.artifact_uri = Some(self.uri.clone());
        process.html_artifact_uri = self.html_uri.clone();
        process.html_artifact_bytes = self.html_bytes;
        process.output_bytes = Some(self.bytes);
    }
}

struct StoredFiles {
    files: Vec<ArtifactFileEntry>,
    bundle_uri: Option<String>,
    bundle_bytes: u64,
    _permit: Option<quota::StoragePermit>,
}

// Keep uploaded results and their quota reservations private until the scheduler
// accepts this exact assignment. A reconnect can occur during any store await.
struct WorkerUploads {
    attempt: u32,
    report: Option<(StoredReport, String)>,
    files: Option<StoredFiles>,
}

struct KernelInner {
    // Last successful owner across dispatch passes. None is the system queue.
    schedule_lock: std::sync::Mutex<Option<String>>,
    pending_storage: std::sync::Mutex<HashMap<String, u64>>,
    storage_maintenance: tokio::sync::Mutex<()>,
    purging_workspace: std::sync::Mutex<Option<String>>,
    accounts: RwLock<Option<BTreeMap<String, quota::AccountEntry>>>,
    registry: fleet::SharedRegistry,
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
    usage: RwLock<UsageBook>,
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
    public_ws_bind_addr: RwLock<Option<String>>,
    auth_enabled: RwLock<bool>,
    balance_cache: RwLock<Option<(DateTime<Utc>, Vec<ProviderBalanceInfo>)>>,
    schedules: ScheduleRegistry,
    overrides_path: RwLock<Option<PathBuf>>,
    overrides: RwLock<RuntimeOverrides>,
    last_reconcile: RwLock<Option<StorageReconcileReport>>,
    reconcile_failed: std::sync::atomic::AtomicBool,
    operations: operations::Operations,
    backup_dir: RwLock<Option<PathBuf>>,
    latest_backup: RwLock<Option<ControlPlaneBackupInfo>>,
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
    // A request clone shares the cluster, but never changes another caller's identity.
    supervisor: Option<Supervisor>,
    inner: Arc<KernelInner>,
}

impl KernelEngine {
    pub(crate) fn scoped(&self, supervisor: Option<Supervisor>) -> Self {
        Self {
            inner: self.inner.clone(),
            supervisor,
        }
    }

    fn actor(&self, fallback: &str) -> String {
        self.supervisor
            .as_ref()
            .map(|s| format!("user:{}", s.id))
            .unwrap_or_else(|| fallback.into())
    }

    fn restricted_execution(&self) -> bool {
        self.supervisor.as_ref().is_some_and(|s| !s.allow_execution)
    }

    fn execution_scope(&self) -> Option<aimp_proto::ExecutionScope> {
        self.supervisor.as_ref().map(|user| {
            let accounts = self.inner.accounts.read().unwrap();
            let account = accounts.as_ref().and_then(|map| map.get(&user.id))
                .filter(|entry| entry.enabled).map(|entry| &entry.config);
            // A request may still be in flight when the administrator suspends its owner.
            let access = match account {
                Some(a) => a.access.clone(),
                None if accounts.is_some() => aimp_proto::WorkerAccess {
                    nodes: Some(Vec::new()),
                    ..Default::default()
                },
                None => Default::default(),
            };
            aimp_proto::ExecutionScope {
                user_id: user.id.clone(),
                allow_execution: user.allow_execution
                    && (accounts.is_none() || account.is_some_and(|a| a.allow_execution)),
                access,
                worker_limits: account.map(|a| a.limits.worker.clone()).unwrap_or_default(),
            }
        })
    }

    fn validate_worker_access(&self, graph: &TaskGraph) -> Result<(), KernelError> {
        if let Some(scope) = self.execution_scope() {
            for unit in &graph.units {
                scope.check_task(unit).map_err(KernelError::WorkerDenied)?;
            }
        }
        Ok(())
    }

    fn visible(&self, graph: &TaskGraph) -> bool {
        self.supervisor
            .as_ref()
            .is_none_or(|s| graph.owner_id.as_ref() == Some(&s.id))
    }

    // Missing ownership is reserved for the system and legacy data. Never resolve it from a client.
    pub(crate) fn can_access_graph(&self, id: Uuid) -> bool {
        self.supervisor.is_none()
            || self
                .inner
                .graphs
                .read()
                .unwrap()
                .get(&id)
                .is_some_and(|g| self.visible(g))
    }

    fn check_process(&self, id: ProcessId) -> Result<(), KernelError> {
        if self.supervisor.is_none() {
            return Ok(());
        }
        let graph = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&id)
            .map(|p| p.graph_id);
        if graph.is_some_and(|gid| self.can_access_graph(gid)) {
            Ok(())
        } else {
            Err(KernelError::ProcessNotFound(id))
        }
    }

    pub(crate) fn visible_log(&self, log: &LiveLogEntry) -> bool {
        self.supervisor.is_none()
            || log
                .process_id
                .is_some_and(|pid| self.check_process(pid).is_ok())
    }

    pub(crate) fn visible_leases(&self) -> Vec<aimp_workspace::Lease> {
        let mut leases = self.inner.leases.active_leases();
        if self.supervisor.is_some() {
            leases.retain(|l| l.owner.strip_prefix("proc:").and_then(|s| Uuid::parse_str(s).ok())
                .is_some_and(|pid| self.check_process(pid).is_ok()));
        }
        leases
    }

    pub(crate) fn visible_audit(&self) -> Vec<aimp_proto::AuditRecord> {
        let mut records = self.inner.audit.records();
        if self.supervisor.is_some() {
            records.retain(|r| r.graph_id.is_some_and(|id| self.can_access_graph(id)));
        }
        records
    }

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
            supervisor: None,
            inner: Arc::new(KernelInner {
                schedule_lock: std::sync::Mutex::new(None),
                pending_storage: Default::default(),
                storage_maintenance: Default::default(),
                purging_workspace: Default::default(),
                accounts: RwLock::new(None),
                registry: Default::default(),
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
                usage: RwLock::new(UsageBook::default()),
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
                public_ws_bind_addr: RwLock::new(None),
                auth_enabled: RwLock::new(false),
                balance_cache: RwLock::new(None),
                schedules: ScheduleRegistry::in_memory(),
                overrides_path: RwLock::new(None),
                overrides: RwLock::new(RuntimeOverrides::default()),
                last_reconcile: RwLock::new(None),
                reconcile_failed: false.into(),
                operations: Default::default(),
                backup_dir: RwLock::new(None),
                latest_backup: RwLock::new(None),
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
        let operations = operations::Operations::load(&store)?;
        let snapshot = store.load_all()?;

        let mut processes = snapshot.processes;
        let mut supervisors = HashMap::new();
        let mut recovered_orphans = 0usize;
        let waiting: HashSet<_> = snapshot.pending_approvals.values().map(|a| a.process_id).collect();

        for (pid, proc) in processes.iter_mut() {
            // Note: ProcessState::PausedQuota is intentionally preserved across kernel restarts
            // so the background scheduler can auto-resurrect hibernated tasks when quota recovers.
            if proc.state == ProcessState::WaitingApproval {
                proc.node_id = None;
                proc.container_id = None;
                if !waiting.contains(pid) {
                    // Old schemas did not retain the request. Require an explicit retry.
                    proc.state = ProcessState::Failed;
                    proc.error = Some("interrupted approval has no saved request; review and retry manually".into());
                }
                store.update_process_record(proc)?;
            } else if matches!(
                proc.state,
                ProcessState::Scheduled | ProcessState::Running | ProcessState::Migrating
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
            supervisor: None,
            inner: Arc::new(KernelInner {
                schedule_lock: std::sync::Mutex::new(None),
                pending_storage: Default::default(),
                storage_maintenance: Default::default(),
                purging_workspace: Default::default(),
                accounts: RwLock::new(None),
                registry: fleet::Registry::restore(&store, snapshot.nodes_history)?,
                nodes: RwLock::new(HashMap::new()),
                graphs: RwLock::new(snapshot.graphs),
                archived_graphs: RwLock::new(snapshot.archived_graphs),
                milestones: RwLock::new(snapshot.milestones),
                processes: RwLock::new(processes),
                task_units: RwLock::new(snapshot.task_units),
                supervisors: RwLock::new(supervisors),
                pending_approvals: RwLock::new(snapshot.pending_approvals),
                logs: RwLock::new(VecDeque::with_capacity(MAX_BUFFERED_LOGS)),
                log_tx,
                usage: RwLock::new(UsageBook::restore(snapshot.usage_records, snapshot.worker_permits)),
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
                public_ws_bind_addr: RwLock::new(None),
                auth_enabled: RwLock::new(false),
                balance_cache: RwLock::new(None),
                schedules,
                overrides_path: RwLock::new(None),
                overrides: RwLock::new(RuntimeOverrides::default()),
                last_reconcile: RwLock::new(None),
                reconcile_failed: false.into(),
                operations,
                backup_dir: RwLock::new(None),
                latest_backup: RwLock::new(None),
            }),
        })
    }

    /// Enables persistent hot-config overrides at `path` (e.g. `aimp.overrides.json`) and
    /// immediately applies any previously saved overrides on top of the loaded `AimpConfig`.
    pub fn load_overrides_file(&self, path: impl AsRef<Path>) -> bool {
        let p = path.as_ref().to_path_buf();
        *self.inner.overrides_path.write().unwrap() = Some(p.clone());
        let Ok(raw) = std::fs::read_to_string(&p) else {
            return false;
        };
        let Ok(ov) = serde_json::from_str::<RuntimeOverrides>(&raw) else {
            warn!(path = %p.display(), "failed to parse overrides file; ignoring");
            return false;
        };

        let mut rebuilt_sup_provider = None;
        let mut rebuilt_storage: Option<(Arc<dyn ObjectStore>, usize)> = None;
        {
            let mut cfg = self.inner.runtime_config.write().unwrap();
            if let Some(ref sm) = ov.supervisor_model {
                *self.inner.supervisor_model.write().unwrap() = sm.clone();
                if let Some(slot) = cfg.supervisor.as_mut() {
                    slot.model = sm.clone();
                }
            }
            for (tier_key, m_ov) in &ov.models {
                let target_slot = match tier_key.as_str() {
                    "supervisor" => &mut cfg.supervisor,
                    "weak" => &mut cfg.models.weak,
                    "medium" => &mut cfg.models.medium,
                    "strong" => &mut cfg.models.strong,
                    _ => continue,
                };
                let matching = target_slot.as_ref().filter(|s|
                    s.provider == m_ov.provider && s.base_url == m_ov.base_url);
                let existing_key = matching.and_then(|s| s.api_key.clone());
                let existing_env = matching.and_then(|s| s.api_key_env.clone());
                let next_slot = ModelSlotConfig {
                    provider: m_ov.provider,
                    model: m_ov.model.clone(),
                    base_url: m_ov.base_url.clone(),
                    api_key_env: existing_env,
                    api_key: existing_key,
                    max_rpm: m_ov.max_rpm.max(1),
                };
                if tier_key == "supervisor" {
                    *self.inner.supervisor_model.write().unwrap() = next_slot.model.clone();
                    rebuilt_sup_provider = Some(next_slot.build_provider());
                }
                *target_slot = Some(next_slot);
            }
            if let Some(ref st_ov) = ov.storage {
                cfg.storage.backend = st_ov.backend;
                cfg.storage.local_dir = st_ov.local_dir.clone();
                cfg.storage.inline_preview_chars = st_ov.inline_preview_chars.max(64);
                cfg.storage.endpoint = st_ov.endpoint.clone();
                cfg.storage.bucket = st_ov.bucket.clone();
                cfg.storage.region = st_ov.region.clone();
                cfg.storage.prefix = st_ov.prefix.clone();
                cfg.storage.auth_scheme = st_ov.auth_scheme.clone();
                cfg.storage.path_style = st_ov.path_style;
                cfg.storage.public_base_url = st_ov.public_base_url.clone();
                if let Ok(store) = build_object_store(&cfg.storage) {
                    rebuilt_storage = Some((store, cfg.storage.inline_preview_chars));
                }
            }
            if let Some(ref n_ov) = ov.notifications {
                cfg.notifications.enabled = n_ov.enabled;
                cfg.notifications.provider = n_ov.provider;
                if n_ov.webhook_url.is_some() {
                    cfg.notifications.webhook_url = n_ov.webhook_url.clone();
                }
                cfg.notifications.notify_on_complete = n_ov.notify_on_complete;
                cfg.notifications.notify_on_failure = n_ov.notify_on_failure;
                cfg.notifications.notify_on_approval = n_ov.notify_on_approval;
                cfg.notifications.notify_on_low_balance = n_ov.notify_on_low_balance;
                if let Some(enabled) = n_ov.notify_on_node_offline {
                    cfg.notifications.notify_on_node_offline = enabled;
                }
            }
        }
        if let Some(sup_p) = rebuilt_sup_provider {
            *self.inner.strong_provider.write().unwrap() = sup_p;
        }
        if let Some((store, preview)) = rebuilt_storage {
            self.set_object_store(store, preview);
        }
        *self.inner.overrides.write().unwrap() = ov;
        true
    }

    fn persist_overrides(&self) {
        let Some(path) = self.inner.overrides_path.read().unwrap().clone() else {
            return;
        };
        let snap = self.inner.overrides.read().unwrap().clone();
        if let Ok(json) = serde_json::to_string_pretty(&snap) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::write(&path, &json);
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    /// Removes persisted runtime overrides so the next restart uses pure `aimp.toml` defaults.
    pub fn clear_overrides(&self) -> bool {
        *self.inner.overrides.write().unwrap() = RuntimeOverrides::default();
        if let Some(path) = self.inner.overrides_path.read().unwrap().clone() {
            if path.exists() {
                let _ = std::fs::remove_file(&path);
                return true;
            }
        }
        false
    }

    pub fn set_runtime_endpoint_info(&self, bind_addr: impl Into<String>, auth_enabled: bool) {
        *self.inner.public_bind_addr.write().unwrap() = bind_addr.into();
        *self.inner.auth_enabled.write().unwrap() = auth_enabled;
    }

    pub fn set_runtime_ws_endpoint(&self, ws_bind_addr: Option<String>) {
        *self.inner.public_ws_bind_addr.write().unwrap() = ws_bind_addr;
    }

    /// Returns `(ws_port, ws_separated)` where `ws_separated` is true when WS runs on a dedicated port.
    pub fn ws_endpoint_info(&self) -> (Option<u16>, bool) {
        let web = self.inner.public_bind_addr.read().unwrap().clone();
        let ws = self.inner.public_ws_bind_addr.read().unwrap().clone();
        let parse_port = |addr: &str| {
            addr.rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
        };
        match ws {
            Some(ws_addr) if ws_addr != web => (parse_port(&ws_addr), true),
            Some(ws_addr) => (parse_port(&ws_addr), false),
            None => (parse_port(&web), false),
        }
    }

    pub fn current_strong_provider(&self) -> Option<Arc<dyn LlmProvider>> {
        self.inner.strong_provider.read().unwrap().clone()
    }

    /// Attaches the loaded `AimpConfig` to the kernel for masked runtime inspection,
    /// provider balance polling, and live storage/model hot-reconfiguration.
    pub fn attach_runtime_config(&self, cfg: AimpConfig, source: Option<String>) {
        self.set_accounts(&cfg.kernel.supervisors);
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
        *self.inner.last_reconcile.write().unwrap() = None;
        self.inner
            .reconcile_failed
            .store(false, std::sync::atomic::Ordering::Relaxed);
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
        let mut logs: Vec<_> = self.inner.logs.read().unwrap().iter().cloned().collect();
        logs.retain(|log| self.visible_log(log));
        logs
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
            owner_id: self.owner_for_usage(graph_id),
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
        self.save_usage(rec);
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
        let mut total_calls = 0;
        for r in &records.records {
            if self
                .supervisor
                .as_ref()
                .is_some_and(|s| r.owner_id.as_ref() != Some(&s.id))
            {
                continue;
            }
            total_calls += 1;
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
            total_calls,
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

    pub(crate) fn heartbeat_timeout_secs(&self) -> u64 {
        self.inner.runtime_config.read().unwrap().kernel.heartbeat_timeout_secs
    }

    pub fn register_node(
        &self,
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
        tx: mpsc::UnboundedSender<KernelToNode>,
    ) -> Uuid {
        self.register_authenticated_node(node_id, name, capabilities, metrics, tx, Vec::new())
    }

    pub(crate) fn register_authenticated_node(
        &self,
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
        tx: mpsc::UnboundedSender<KernelToNode>,
        model_tiers: Vec<ModelTier>,
    ) -> Uuid {
        self.register_session(
            node_id,
            name,
            capabilities,
            metrics,
            tx,
            fleet::Admission {
                worker_version: None,
                tiers: model_tiers,
                generation: None,
                bound: true,
                disconnect: None,
            },
        )
        .unwrap_or_default()
    }

    pub(crate) fn register_session(
        &self,
        node_id: NodeId,
        name: String,
        capabilities: NodeCapabilities,
        metrics: NodeMetrics,
        tx: mpsc::UnboundedSender<KernelToNode>,
        permit: fleet::Admission,
    ) -> Option<Uuid> {
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let session_id = Uuid::new_v4();
        let mode = self.inner.registry.read().unwrap().admit(&name, &permit)?;
        let samples = VecDeque::from([fleet::Sample::new(&metrics)]);
        let model_tiers = permit.tiers;
        let info = NodeInfo {
            managed: permit.bound && node_id.starts_with(&format!("{name}:managed-")),
            worker_version: permit
                .worker_version
                .filter(|v| v.len() <= 48 && semver::Version::parse(v).is_ok()),
            maintenance: mode == fleet::Mode::Maintenance,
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
        {
            let cfg = self.inner.runtime_config.read().unwrap();
            for (tier, slot) in [
                (ModelTier::Weak, &cfg.models.weak),
                (ModelTier::Medium, &cfg.models.medium),
                (ModelTier::Strong, &cfg.models.strong),
            ] {
                if model_tiers.contains(&tier) {
                    if let Some(msg) = slot.as_ref().and_then(|s| Self::worker_update(tier, s)) {
                        let _ = tx.send(msg);
                    }
                }
            }
            self.inner.nodes.write().unwrap().insert(
                node_id.clone(),
                ConnectedNode {
                    upgrade_until: None,
                    info,
                    tx,
                    model_tiers,
                    samples,
                    bound: permit.bound,
                    disconnect: permit.disconnect,
                },
            );
        }
        info!(%node_id, %session_id, "node registered with kernel relay");
        self.push_log(
            None,
            None,
            "kernel",
            format!("node '{name}' ({node_id}) connected to relay"),
        );
        drop(schedule);
        self.schedule_ready_tasks();
        Some(session_id)
    }

    pub(crate) fn current_node_channel(
        &self,
        node_id: &str,
        channel: &mpsc::UnboundedSender<KernelToNode>,
    ) -> bool {
        self.inner
            .nodes
            .read()
            .unwrap()
            .get(node_id)
            .is_some_and(|node| node.tx.same_channel(channel))
    }

    pub(crate) fn accepts_node_event(
        &self,
        node_id: &str,
        pid: Option<ProcessId>,
        task: Option<(Uuid, &str)>,
    ) -> bool {
        let procs = self.inner.processes.read().unwrap();
        let assigned = |p: &ProcessRecord| {
            p.node_id.as_deref() == Some(node_id)
                && matches!(
                    p.state,
                    ProcessState::Running
                        | ProcessState::Scheduled
                        | ProcessState::WaitingApproval
                        | ProcessState::Migrating
                )
                && task.is_none_or(|(gid, tid)| p.graph_id == gid && p.task_id == tid)
        };
        match pid {
            Some(id) => procs.get(&id).is_some_and(assigned),
            None => task.is_some() && procs.values().any(assigned),
        }
    }

    pub fn heartbeat(&self, node_id: &str, mut metrics: NodeMetrics) {
        let schedule = self.inner.schedule_lock.lock().unwrap();
        // A heartbeat can arrive before a worker starts the jobs just assigned to it.
        let reserved = self
            .inner
            .processes
            .read()
            .unwrap()
            .values()
            .filter(|p| p.node_id.as_deref() == Some(node_id) && occupies_slot(p.state))
            .count() as u32;
        metrics.active_processes = metrics.active_processes.max(reserved);
        let available = |m: &NodeMetrics| m.max_processes.saturating_sub(m.active_processes);
        let mut gained_slots = false;
        if let Some(node) = self.inner.nodes.write().unwrap().get_mut(node_id) {
            gained_slots = available(&metrics) > available(&node.info.metrics);
            fleet::Sample::record(&mut node.samples, &metrics);
            node.info.metrics = metrics;
            node.info.last_heartbeat = Utc::now();
            node.info.online = true;
            if let Some(store) = &self.inner.store {
                let _ = store.save_node_snapshot(&node.info);
            }
        }
        drop(schedule);
        if gained_slots {
            self.schedule_ready_tasks();
        }
    }

    pub fn mark_node_offline(&self, node_id: &str) -> usize {
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let Some(mut node) = self.inner.nodes.write().unwrap().remove(node_id) else {
            return 0;
        };
        node.info.online = false;
        if let Some(store) = &self.inner.store {
            let _ = store.save_node_snapshot(&node.info);
        }
        self.inner.registry.write().unwrap().remember(node.info.clone());

        // Keep the operator gate, but release the lost session's slot and leases.
        let mut detached = Vec::new();
        {
            let mut pending = self.inner.pending_approvals.write().unwrap();
            let mut procs = self.inner.processes.write().unwrap();
            for request in pending.values_mut().filter(|a| !a.detached && a.node_id == node_id) {
                request.detached = true;
                if let Some(proc) = procs.get_mut(&request.process_id) {
                    proc.node_id = None;
                    proc.container_id = None;
                    proc.updated_at = Utc::now();
                    detached.push(proc.clone());
                }
            }
        }

        let mut orphaned = Vec::new();
        {
            let mut procs = self.inner.processes.write().unwrap();
            for proc in procs.values_mut() {
                if proc.node_id.as_deref() == Some(node_id) && occupies_slot(proc.state) {
                    proc.state = ProcessState::Orphaned;
                    proc.updated_at = Utc::now();
                    orphaned.push(proc.clone());
                }
            }
        }

        for proc in orphaned.iter().chain(&detached) {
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

        drop(schedule);
        if node.bound && !node.info.maintenance {
            self.notify_lost_node(node.info.name, node.info.node_id, orphaned.len(), detached.len());
        }
        if !orphaned.is_empty() || !detached.is_empty() {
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
        self.check_budget()?;
        self.submit_admitted_graph(graph, None)
    }

    fn submit_admitted_graph(
        &self,
        mut graph: TaskGraph,
        mut project: Option<MilestoneProject>,
    ) -> Result<Vec<ProcessRecord>, KernelError> {
        graph.validate()?;
        graph.owner_id = self.supervisor.as_ref().map(|s| s.id.clone());
        self.validate_worker_access(&graph)?;
        let graph_id = graph.graph_id;
        let mut records = Vec::with_capacity(graph.units.len());
        let mut supervisors = Vec::with_capacity(graph.units.len());
        let now = Utc::now();
        for unit in &graph.units {
            let pid = Uuid::new_v4();
            let rec = ProcessRecord {
                workspace: None,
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
                artifact_bundle_uri: None,
                artifact_bundle_bytes: 0,
                html_artifact_bytes: 0,
                artifact_files: Vec::new(),
                output_bytes: None,
                error: None,
                resume_after: None,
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

            records.push(rec);
            supervisors.push((format!("{graph_id}:{}", unit.id), sup));
        }

        // Publish processes last, so even a concurrent scheduler sees complete metadata.
        let _schedule = self.inner.schedule_lock.lock().unwrap();
        if self.inner.graphs.read().unwrap().contains_key(&graph_id) {
            return Err(KernelError::DuplicateGraph(graph_id));
        }
        if let Some(proj) = project.as_mut() {
            if proj.owner_id != graph.owner_id {
                return Err(KernelError::ExecutionDenied);
            }
            if self.inner.milestones.read().unwrap().get(&proj.project_id).is_some_and(|current| {
                current.status != MilestoneStatus::Running || current.current_stage != proj.current_stage
                    || current.stages[current.current_stage - 1].graph_id.is_some()
            }) {
                return Err(KernelError::InvalidConfig("stage already submitted".into()));
            }
            let stage = &mut proj.stages[proj.current_stage - 1];
            stage.graph_id = Some(graph_id);
            stage.status = MilestoneStatus::Running;
            proj.updated_at = Utc::now();
            proj.error = None;
        }
        if let Some(store) = &self.inner.store {
            store.save_stage_submission(&graph, &records, project.as_ref())?;
        }
        let _ = self.inner.audit.append(
            Some(graph_id),
            None,
            self.actor("compiler"),
            AuditEvent::GraphSubmitted {
                title: graph.title.clone(),
                unit_count: graph.units.len(),
            },
        );
        let submitted = format!(
            "submitted graph '{}' ({} units)",
            graph.title,
            graph.units.len()
        );
        let first_pid = records.first().map(|p| p.process_id);
        self.inner.supervisors.write().unwrap().extend(supervisors);
        self.inner.task_units.write().unwrap().extend(
            records
                .iter()
                .zip(&graph.units)
                .map(|(p, unit)| (p.process_id, unit.clone())),
        );
        self.inner.graphs.write().unwrap().insert(graph_id, graph);
        self.inner
            .processes
            .write()
            .unwrap()
            .extend(records.into_iter().map(|p| (p.process_id, p)));
        if let Some(proj) = project {
            self.inner.milestones.write().unwrap().insert(proj.project_id, proj);
        }
        self.push_log(first_pid, None, "kernel", submitted);
        drop(_schedule);
        self.schedule_ready_tasks();

        Ok(self.graph_processes(graph_id))
    }

    pub fn kill_process(
        &self,
        process_id: ProcessId,
        reason: impl Into<String>,
    ) -> Result<ProcessRecord, KernelError> {
        self.check_process(process_id)?;
        let reason = reason.into();
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let (updated, assigned_node) = {
            let mut procs = self.inner.processes.write().unwrap();
            let proc = procs
                .get_mut(&process_id)
                .ok_or(KernelError::ProcessNotFound(process_id))?;
            if proc.state.is_terminal() {
                return Ok(proc.clone());
            }
            let node_id = proc.node_id.clone().filter(|_| occupies_slot(proc.state));
            let mut next = proc.clone();
            next.state = ProcessState::Killed;
            next.error = Some(reason.clone());
            next.updated_at = Utc::now();
            if let Some(store) = &self.inner.store {
                store.update_process_record(&next)?;
            }
            *proc = next.clone();
            (next, node_id)
        };

        self.inner
            .pending_approvals
            .write()
            .unwrap()
            .retain(|_, a| a.process_id != process_id);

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
            self.actor("operator"),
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

        drop(schedule);
        self.schedule_ready_tasks();
        self.maybe_advance_milestone(updated.graph_id);
        Ok(updated)
    }

    /// Manually (or automatically) resumes a `PausedQuota`, `Failed`, `Orphaned`, or `Killed`
    /// process back to `Pending` so the scheduler immediately re-dispatches it.
    pub fn resume_process(&self, process_id: ProcessId) -> Result<ProcessRecord, KernelError> {
        self.check_process(process_id)?;
        if let Some(scope) = self.execution_scope() {
            let units = self.inner.task_units.read().unwrap();
            let task = units
                .get(&process_id)
                .ok_or(KernelError::ProcessNotFound(process_id))?;
            scope.check_task(task).map_err(KernelError::WorkerDenied)?;
        }
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let (updated, needs_supervisor) = {
            let mut procs = self.inner.processes.write().unwrap();
            let proc = procs
                .get_mut(&process_id)
                .ok_or(KernelError::ProcessNotFound(process_id))?;
            if matches!(
                proc.state,
                ProcessState::Running
                    | ProcessState::Scheduled
                    | ProcessState::Migrating
                    | ProcessState::WaitingApproval
                    | ProcessState::Completed
            ) {
                return Ok(proc.clone());
            }
            let was_terminal = proc.state.is_terminal();
            proc.state = ProcessState::Pending;
            proc.node_id = None;
            proc.container_id = None;
            proc.error = None;
            proc.resume_after = None;
            proc.updated_at = Utc::now();
            (proc.clone(), was_terminal)
        };

        let exec_policy = self.task_execution_policy();
        let refreshed_unit = if exec_policy.customized {
            let mut units = self.inner.task_units.write().unwrap();
            if let Some(unit) = units.get_mut(&process_id) {
                unit.budget = exec_policy.to_budget_limit();
                if let WorkerKind::CodingAgent { max_turns, .. } = &mut unit.worker {
                    *max_turns = exec_policy.max_turns;
                }
                Some(unit.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(unit) = refreshed_unit {
            let sup_key = format!("{}:{}", updated.graph_id, unit.id);
            let policy_cfg = PolicyConfig {
                budget: unit.budget.clone(),
                ..PolicyConfig::default()
            };
            if let Ok(sup) = TaskSupervisor::new(
                unit.id.clone(),
                unit.description.clone(),
                unit.acceptance.clone(),
                policy_cfg,
                self.current_strong_provider(),
                self.current_supervisor_model(),
                self.inner.audit.clone(),
            ) {
                self.inner.supervisors.write().unwrap().insert(sup_key, sup);
            }
        } else if needs_supervisor {
            if let Some(unit) = self.inner.task_units.read().unwrap().get(&process_id).cloned() {
                let sup_key = format!("{}:{}", updated.graph_id, unit.id);
                if !self.inner.supervisors.read().unwrap().contains_key(&sup_key) {
                    let policy_cfg = PolicyConfig {
                        budget: unit.budget.clone(),
                        ..PolicyConfig::default()
                    };
                    if let Ok(sup) = TaskSupervisor::new(
                        unit.id.clone(),
                        unit.description.clone(),
                        unit.acceptance.clone(),
                        policy_cfg,
                        self.current_strong_provider(),
                        self.current_supervisor_model(),
                        self.inner.audit.clone(),
                    ) {
                        self.inner.supervisors.write().unwrap().insert(sup_key, sup);
                    }
                }
            }
        }

        self.persist_process_update(&updated);
        self.push_log(
            Some(process_id),
            Some(updated.task_id.clone()),
            "quota",
            "resumed hibernated/failed process -> Pending",
        );
        drop(schedule);
        self.schedule_ready_tasks();
        Ok(updated)
    }

    /// Resumes every process currently hibernating in `ProcessState::PausedQuota`.
    pub fn resume_all_paused_quota(&self, reason: &str) -> Vec<ProcessId> {
        let pids: Vec<ProcessId> = {
            let procs = self.inner.processes.read().unwrap();
            procs
                .values()
                .filter(|p| p.state == ProcessState::PausedQuota && self.can_access_graph(p.graph_id))
                .map(|p| p.process_id)
                .collect()
        };
        if pids.is_empty() {
            return Vec::new();
        }
        let mut resumed = Vec::with_capacity(pids.len());
        for pid in pids {
            if self.resume_process(pid).is_ok() {
                resumed.push(pid);
            }
        }
        if !resumed.is_empty() {
            self.push_log(
                None,
                None,
                "quota",
                format!("resumed {} PausedQuota process(es): {reason}", resumed.len()),
            );
        }
        resumed
    }

    /// Checks all `PausedQuota` processes and automatically resurrects any whose cooldown timer
    /// has expired (`resume_after <= now`) OR when upstream provider balance recovers to `Available`.
    pub async fn try_auto_resume_paused_quota(&self, check_balances: bool) -> usize {
        let paused: Vec<(ProcessId, Option<DateTime<Utc>>)> = {
            let procs = self.inner.processes.read().unwrap();
            procs
                .values()
                .filter(|p| p.state == ProcessState::PausedQuota)
                .map(|p| (p.process_id, p.resume_after))
                .collect()
        };
        if paused.is_empty() {
            return 0;
        }

        let now = Utc::now();
        let mut resumed_count = 0usize;
        let mut still_waiting = 0usize;

        for (pid, resume_after) in paused {
            if resume_after.map(|t| t <= now).unwrap_or(false) {
                if self.resume_process(pid).is_ok() {
                    resumed_count += 1;
                }
            } else {
                still_waiting += 1;
            }
        }

        if still_waiting > 0 && check_balances {
            let balances = self.provider_balances(true).await;
            let any_available = balances
                .iter()
                .any(|b| b.status == BalanceStatus::Available);
            if any_available {
                let extra =
                    self.resume_all_paused_quota("upstream provider balance recovered to Available");
                resumed_count += extra.len();
            }
        }

        resumed_count
    }

    pub fn schedule_ready_tasks(&self) {
        // Concurrent submissions and worker completions must not dispatch the same PID twice.
        let mut cursor = self.inner.schedule_lock.lock().unwrap();
        let mut free_slots: u64 = self
            .inner
            .nodes
            .read()
            .unwrap()
            .values()
            .filter(|n| n.info.online && !n.info.maintenance && !n.upgrading() && !n.tx.is_closed())
            .map(|n| {
                u64::from(
                    n.info
                        .metrics
                        .max_processes
                        .saturating_sub(n.info.metrics.active_processes),
                )
            })
            .sum();
        if free_slots == 0 {
            return;
        }
        let mut quotas = self.quota_snapshot(Utc::now());
        let mut reservations = HashMap::<NodeId, aimp_proto::DockerResources>::new();
        let mut workspaces = WorkspaceSchedule::default();
        let mut queues: BTreeMap<Option<String>, VecDeque<ReadyTask>> = BTreeMap::new();
        {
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
            let graphs = self.inner.graphs.read().unwrap();
            for p in procs.values() {
                if let Some(owner) = graphs.get(&p.graph_id).and_then(|g| g.owner_id.as_deref()) {
                    workspaces.observe(owner, p);
                }
                if occupies_slot(p.state) {
                    if let (Some(node), Some(unit)) = (&p.node_id, units.get(&p.process_id)) {
                        let used = reservations.entry(node.clone()).or_default();
                        *used = used.plus(aimp_proto::DockerResources::requested(&unit.runtime));
                    }
                    continue;
                }
                if p.workspace.is_some() && !graphs.get(&p.graph_id)
                    .and_then(|g| g.owner_id.as_ref())
                    .and_then(|id| quotas.get(id)).is_some_and(|q| q.access.sync_workspaces) {
                    // Never fall back to executing a synchronized task against an unrelated local directory.
                    continue;
                }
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
                        let Some(graph) = graphs.get(&p.graph_id) else {
                            continue;
                        };
                        if let Some(id) = &graph.owner_id {
                            let Some(quota) = quotas.get(id) else {
                                continue;
                            };
                            if quota.blocked_by.is_some() {
                                continue;
                            }
                        }
                        queues
                            .entry(graph.owner_id.clone())
                            .or_default()
                            .push_back(ReadyTask {
                                resources: aimp_proto::DockerResources::requested(&unit.runtime),
                                pid: p.process_id,
                                graph_id: p.graph_id,
                                task_id: p.task_id.clone(),
                                prev_node: p.node_id.clone(),
                                is_orphan,
                                submitted: p.created_at,
                            });
                    }
                }
            }
        }

        // Admin/system tasks share the default priority and respect user reservations.
        type PriorityBucket = Vec<(Option<String>, VecDeque<ReadyTask>)>;
        let mut tiers: BTreeMap<std::cmp::Reverse<i32>, PriorityBucket> = BTreeMap::new();
        for (owner, mut queue) in queues {
            queue
                .make_contiguous()
                .sort_by_key(|task| (task.submitted, task.graph_id, task.pid));
            let prio = match &owner {
                None => 0,
                Some(id) => quotas.get(id).map_or(0, |q| q.priority),
            };
            tiers
                .entry(std::cmp::Reverse(prio))
                .or_default()
                .push((owner, queue));
        }

        for (_prio, mut bucket) in tiers {
            let offset = bucket.partition_point(|(owner, _)| owner <= &*cursor);
            bucket.rotate_left(offset);
            let mut turns: VecDeque<_> = bucket.into();
            while let Some((owner, mut queue)) = turns.pop_front() {
                let scope = owner.as_ref().map(|id| {
                    let quota = &quotas[id];
                    aimp_proto::ExecutionScope {
                        user_id: id.clone(),
                        allow_execution: quota.can_execute,
                        access: quota.access.clone(),
                        worker_limits: quota.limits.worker.clone(),
                    }
                });
                // Skip an incompatible runtime or held lease without costing the user their turn.
                while let Some(task) = queue.pop_front() {
                    let resources = task.resources;
                    if let Some(id) = owner.as_ref() {
                        let quota = &quotas[id];
                        if !resources.fits(quota.docker_reserved, &quota.limits.worker) {
                            continue;
                        }
                    }
                    if self.try_dispatch(
                        task,
                        scope.as_ref(),
                        &mut reservations,
                        &mut workspaces,
                        &quotas,
                    ) {
                        *cursor = owner.clone();
                        free_slots -= 1;
                        if free_slots == 0 {
                            return;
                        }
                        if let Some(quota) = owner.as_ref().and_then(|id| quotas.get_mut(id)) {
                            quota.docker_reserved = quota.docker_reserved.plus(resources);
                            quota.active += 1;
                            quota.refresh();
                            if quota.blocked_by.is_some() {
                                break;
                            }
                        }
                        if !queue.is_empty() {
                            turns.push_back((owner, queue));
                        }
                        break;
                    }
                }
            }
        }
    }

    fn try_dispatch(
        &self,
        task: ReadyTask,
        scope: Option<&aimp_proto::ExecutionScope>,
        reservations: &mut HashMap<NodeId, aimp_proto::DockerResources>,
        workspaces: &mut WorkspaceSchedule,
        quotas: &BTreeMap<String, AccountQuota>,
    ) -> bool {
        let ReadyTask {
            resources,
            pid,
            graph_id,
            task_id,
            prev_node,
            is_orphan,
            ..
        } = task;
        let Some(unit) = self.inner.task_units.read().unwrap().get(&pid).cloned() else {
            return false;
        };
        // Re-read the current owner's policy for queued, resumed and recovered work.
        if scope.is_some_and(|s| s.check_task(&unit).is_err()) {
            return false;
        }
        let project = scope.and_then(|s| {
            s.synced_project(&unit)
                .map(|name| (s.user_id.clone(), name))
        });
        if project.as_ref().is_some_and(|key| {
            workspaces.busy(key)
                || self.inner.purging_workspace.lock().unwrap().as_ref() == Some(&key.0)
        }) {
            return false;
        }
        let required_runtime = unit.runtime.kind();

        let selected = {
            let mut nodes = self.inner.nodes.write().unwrap();
            let best_id = nodes
                .values()
                .filter(|n| {
                    n.info.online
                        && !n.info.maintenance
                        && !n.upgrading()
                        && !n.tx.is_closed()
                        && n.info.capabilities.runtimes.contains(&required_runtime)
                        && (project.is_none() || n.info.capabilities.supports_workspace_sync)
                        && scope.is_none_or(|s| {
                            let caps = &n.info.capabilities;
                            if !s.worker_limits.is_default() && !caps.supports_worker_limits {
                                return false;
                            }
                            let used = reservations.get(&n.info.node_id).copied().unwrap_or_default();
                            resources.fits_node(used, caps, &s.worker_limits)
                                && caps.worker_models.as_ref().is_some_and(|models| {
                                    s.access.matches_worker(&n.info.name, &unit, models)
                                })
                        })
                        && n.info.metrics.active_processes < n.info.metrics.max_processes
                        && unit
                            .required_labels
                            .iter()
                            .all(|(k, v)| n.info.capabilities.labels.get(k) == Some(v))
                        && reservations::preserves_capacity(
                            &nodes,
                            quotas,
                            reservations,
                            &n.info.node_id,
                            scope.map(|s| s.user_id.as_str()),
                            required_runtime,
                            resources,
                        )
                })
                .max_by(|a, b| {
                    let score = |m: &NodeMetrics| -> f32 {
                        (100.0 - m.cpu_usage_pct) + (m.free_memory_mb as f32 / 256.0)
                            - (m.active_processes as f32 * 15.0)
                    };
                    score(&a.info.metrics)
                        .partial_cmp(&score(&b.info.metrics))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|n| n.info.node_id.clone());

            if let Some(nid) = best_id {
                let owner = format!("proc:{pid}");
                let mut claims = unit.resource_claims.clone();
                if let Some(scope) = scope.filter(|s| !s.access.external_workspaces) {
                    for claim in &mut claims {
                        if claim.kind == aimp_proto::ResourceKind::FilePath {
                            claim.key = format!("user/{}/{}", scope.user_id, claim.key);
                        }
                    }
                }
                match self.inner.leases.acquire_batch(&owner, &claims)
                {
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
            let used = reservations.entry(target_node.clone()).or_default();
            *used = used.plus(resources);
            let mut valid_base = true;
            let updated_proc = {
                let mut procs = self.inner.processes.write().unwrap();
                let p = procs.get_mut(&pid).unwrap();
                if let Some(key) = project {
                    valid_base = workspaces.assign(key, p);
                }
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

            let dispatch = KernelToNode::DispatchTask {
                workspace_image: None,
                scope: scope.cloned().map(Box::new),
                process_id: pid,
                graph_id,
                task: Box::new(unit),
                resume_checkpoint: updated_proc.checkpoint.clone(),
                upstream_outputs,
            };
            if updated_proc.workspace.is_some() {
                self.send_workspace_dispatch(updated_proc, valid_base, tx, dispatch);
            } else {
                let _ = tx.send(dispatch);
            }
            return true;
        }
        false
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
        self.handle_process_update_with_resume(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_process_update_with_resume(
        &self,
        node_id: &str,
        process_id: ProcessId,
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        resume_after: Option<DateTime<Utc>>,
    ) {
        self.commit_process_update(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
            resume_after,
            None,
            None,
            true,
        );
    }

    /// Commits a kernel-originated hard failure (e.g. pre-dispatch workspace restore or
    /// quota/validation rejection) without triggering worker auto-retry loops.
    pub(super) fn fail_process_from_kernel(
        &self,
        node_id: &str,
        process_id: ProcessId,
        error: String,
    ) {
        self.commit_process_update(
            node_id,
            process_id,
            ProcessState::Failed,
            None,
            None,
            None,
            Some(error),
            None,
            None,
            None,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_process_update(
        &self,
        node_id: &str,
        process_id: ProcessId,
        mut state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        resume_after: Option<DateTime<Utc>>,
        mut staged: Option<StagedSnapshot>,
        uploads: Option<WorkerUploads>,
        allow_auto_retry: bool,
    ) {
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let mut updated_record = None;
        let mut became_terminal = false;
        let mut became_paused_quota = false;
        let mut auto_retry_info: Option<(u32, u32, ModelTier, String, Option<TaskUnit>)> = None;

        {
            let mut procs = self.inner.processes.write().unwrap();
            if let Some(proc) = procs.get_mut(&process_id) {
                if proc.state.is_terminal()
                    || proc.state == ProcessState::Orphaned
                    || (proc.state == ProcessState::WaitingApproval && proc.node_id.is_none())
                    || (proc.state == ProcessState::WaitingApproval && state == ProcessState::Running)
                    || proc
                        .node_id
                        .as_deref()
                        .is_some_and(|assigned| assigned != node_id)
                {
                    return;
                }
                if staged.as_ref().is_some_and(|v| v.attempt != proc.attempt) {
                    return;
                }
                if let Some(uploads) = uploads {
                    if proc.node_id.as_deref() != Some(node_id) || proc.attempt != uploads.attempt {
                        return;
                    }
                    if let Some(files) = uploads.files {
                        proc.artifact_files = files.files;
                        proc.artifact_bundle_uri = files.bundle_uri;
                        proc.artifact_bundle_bytes = files.bundle_bytes;
                    }
                    if let Some((report, full_output)) = uploads.report {
                        report.attach(proc);
                        let mut cache = self.inner.recent_full_outputs.write().unwrap();
                        if cache.len() >= 32 {
                            if let Some(first_key) = cache.keys().next().copied() {
                                cache.remove(&first_key);
                            }
                        }
                        cache.insert(process_id, full_output);
                    }
                }
                let was_terminal = proc.state.is_terminal();
                let was_paused_quota = proc.state == ProcessState::PausedQuota;

                // Automatic logical-failure retry: non-fatal worker-reported errors re-queue cleanly
                // up to `unit.budget.max_retries` instead of stranding the DAG or failing the project.
                // Kernel-originated hard rejections (`allow_auto_retry == false`) never auto-retry.
                let retry_candidate =
                    if allow_auto_retry && state == ProcessState::Failed && !was_terminal {
                    let unit_opt = self
                        .inner
                        .task_units
                        .read()
                        .unwrap()
                        .get(&process_id)
                        .cloned();
                    let err_text = error.as_deref().unwrap_or("");
                    unit_opt.and_then(|unit| {
                        if unit.budget.max_retries > 0
                            && proc.attempt >= 1
                            && proc.attempt <= unit.budget.max_retries
                            && !is_fatal_non_retryable_error(err_text)
                        {
                            Some((unit, err_text.to_string()))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };

                if let Some((unit, err_text)) = retry_candidate {
                    let max_retries = unit.budget.max_retries;
                    let retry_num = proc.attempt;
                    if unit.allow_escalation {
                        if let Some(next_tier) = proc.active_tier.escalate() {
                            proc.active_tier = next_tier;
                        }
                    }
                    let short_err: String = err_text.chars().take(180).collect();
                    proc.state = ProcessState::Pending;
                    proc.node_id = None;
                    proc.container_id = None;
                    proc.output = None;
                    proc.resume_after = None;
                    proc.error = Some(format!(
                        "自动重试 ({retry_num}/{max_retries})：{short_err}"
                    ));
                    proc.updated_at = Utc::now();
                    auto_retry_info = Some((
                        retry_num,
                        max_retries,
                        proc.active_tier,
                        short_err,
                        Some(unit),
                    ));
                    updated_record = Some(proc.clone());
                } else {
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
                    proc.resume_after = if state == ProcessState::PausedQuota {
                        Some(
                            resume_after
                                .unwrap_or_else(|| Utc::now() + chrono::Duration::minutes(5)),
                        )
                    } else {
                        None
                    };
                    proc.updated_at = Utc::now();
                    if let Some(prior) = proc.workspace.clone().filter(|_| {
                        matches!(state, ProcessState::Completed | ProcessState::PausedQuota)
                    }) {
                        let saved = staged.take().is_some_and(|snapshot| {
                            let mut next = prior.clone();
                            snapshot.apply(&mut next, state);
                            proc.workspace = Some(next);
                            // Publish the version and state in one SQLite process record.
                            if let Some(store) = &self.inner.store {
                                if let Err(err) = store.update_process_record(proc) {
                                    warn!(%process_id, "workspace commit failed: {err}");
                                    return false;
                                }
                            }
                            snapshot.finish(&prior, state == ProcessState::Completed);
                            true
                        });
                        if !saved {
                            proc.workspace = Some(prior);
                            state = ProcessState::Failed;
                            proc.state = state;
                            proc.error = Some("workspace snapshot could not be committed".into());
                            proc.resume_after = None;
                            proc.output = None;
                        }
                    }
                    updated_record = Some(proc.clone());
                    if !was_terminal && state.is_terminal() {
                        became_terminal = true;
                    }
                    if !was_paused_quota && state == ProcessState::PausedQuota {
                        became_paused_quota = true;
                    }
                }
            }
        }

        if let Some(rec) = updated_record {
            if auto_retry_info.is_some()
                || rec.workspace.is_none()
                || !matches!(state, ProcessState::Completed | ProcessState::PausedQuota)
            {
                self.persist_process_update(&rec);
            }
            if became_terminal || became_paused_quota || auto_retry_info.is_some() {
                self.inner.pending_approvals.write().unwrap().retain(|_, a| a.process_id != process_id);
            }
            drop(schedule);
            let graph_id = rec.graph_id;
            let task_id = rec.task_id;
            let rec_resume_after = rec.resume_after;

            if let Some((retry_num, max_retries, next_tier, short_err, unit_opt)) = auto_retry_info
            {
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
                if let Some(unit) = unit_opt {
                    let sup_key = format!("{graph_id}:{task_id}");
                    let policy_cfg = PolicyConfig {
                        budget: unit.budget.clone(),
                        ..PolicyConfig::default()
                    };
                    if let Ok(sup) = TaskSupervisor::new(
                        unit.id.clone(),
                        unit.description.clone(),
                        unit.acceptance.clone(),
                        policy_cfg,
                        self.current_strong_provider(),
                        self.current_supervisor_model(),
                        self.inner.audit.clone(),
                    ) {
                        self.inner.supervisors.write().unwrap().insert(sup_key, sup);
                    }
                }
                self.push_log(
                    Some(process_id),
                    Some(task_id),
                    "retry",
                    format!(
                        "non-fatal failure on attempt {retry_num}; auto-retrying ({retry_num}/{max_retries}, next_tier={next_tier:?}): {short_err}"
                    ),
                );
                self.schedule_ready_tasks();
                return;
            }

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

            if became_paused_quota {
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
                let resume_str = rec_resume_after
                    .map(|t| t.format("%H:%M:%S UTC").to_string())
                    .unwrap_or_else(|| "cooldown".into());
                let reason_text = error
                    .clone()
                    .unwrap_or_else(|| "all model quotas exhausted".into());
                self.push_log(
                    Some(process_id),
                    Some(task_id.clone()),
                    "quota",
                    format!("hibernated (PausedQuota) until {resume_str}; leases released: {reason_text}"),
                );
                self.maybe_notify_quota_paused(&task_id, &reason_text, rec_resume_after);
                self.schedule_ready_tasks();
                return;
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
                            // Standalone kernels keep their legacy disk archive. Managed
                            // users must never fall back to an unmetered shared directory.
                            let standalone = self.inner.accounts.read().unwrap().is_none();
                            let meta = self.inner.graphs.read().unwrap().get(&graph_id).map(|g| {
                                let idx = g
                                    .units
                                    .iter()
                                    .position(|u| u.id == task_id)
                                    .unwrap_or(0);
                                (g.title.clone(), idx, standalone || g.owner_id.is_none())
                            });
                            if let Some((g_title, unit_idx, true)) = meta {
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
                let summary: String = rec.error.clone()
                    .or(error)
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
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        patch: Option<String>,
    ) {
        self.handle_process_update_with_patch_and_resume(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
            patch,
            None,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_process_update_with_patch_and_resume(
        &self,
        node_id: &str,
        process_id: ProcessId,
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        patch: Option<String>,
        resume_after: Option<DateTime<Utc>>,
    ) {
        self.handle_process_update_full(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
            patch,
            resume_after,
            Vec::new(),
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_process_update_full(
        &self,
        node_id: &str,
        process_id: ProcessId,
        state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        output: Option<String>,
        error: Option<String>,
        patch: Option<String>,
        resume_after: Option<DateTime<Utc>>,
        artifact_files: Vec<ArtifactFilePayload>,
    ) {
        self.receive_worker_result(
            node_id, process_id, state, container_id, checkpoint, output, error,
            patch, resume_after, artifact_files, None,
        ).await;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn receive_worker_result(
        &self,
        node_id: &str,
        process_id: ProcessId,
        mut state: ProcessState,
        container_id: Option<String>,
        checkpoint: Option<Checkpoint>,
        mut output: Option<String>,
        mut error: Option<String>,
        patch: Option<String>,
        resume_after: Option<DateTime<Utc>>,
        artifact_files: Vec<ArtifactFilePayload>,
        workspace_image: Option<aimp_proto::WorkspaceImage>,
    ) {
        let Some(attempt) = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&process_id)
            .filter(|p| {
                p.node_id.as_deref() == Some(node_id)
                    && !p.state.is_terminal()
                    && p.state != ProcessState::Orphaned
            })
            .map(|p| p.attempt)
        else {
            return;
        };
        let still_assigned = || {
            self.inner
                .processes
                .read()
                .unwrap()
                .get(&process_id)
                .is_some_and(|p| {
                    p.node_id.as_deref() == Some(node_id)
                        && p.attempt == attempt
                        && !p.state.is_terminal()
                        && p.state != ProcessState::Orphaned
                })
        };
        let worker_reported_failure = state == ProcessState::Failed;
        let mut uploads = WorkerUploads {
            attempt,
            report: None,
            files: None,
        };
        if state == ProcessState::Completed {
            if let Some(limits) = self.process_worker_limits(process_id) {
                if let Err(reason) = limits.check_output(output.as_deref(), &artifact_files) {
                    state = ProcessState::Failed;
                    output = None;
                    error = Some(reason.to_owned());
                }
            }
        }
        let mut staged = None;
        if matches!(state, ProcessState::Completed | ProcessState::PausedQuota) {
            let (expected, owner_id) = {
                let procs = self.inner.processes.read().unwrap();
                let graphs = self.inner.graphs.read().unwrap();
                procs
                    .get(&process_id)
                    .map(|p| {
                        let att = p.workspace.as_ref().map(|_| p.attempt);
                        let owner = graphs.get(&p.graph_id).and_then(|g| g.owner_id.clone());
                        (att, owner)
                    })
                    .unwrap_or((None, None))
            };
            let upload = match (expected, workspace_image) {
                (Some(attempt), Some(image)) if image.attempt == attempt => {
                    self.stage_workspace(owner_id.as_deref(), image)
                        .await
                        .map(Some)
                }
                (Some(_), Some(_)) => return,
                (None, None) => Ok(None),
                _ => Err("missing or unexpected workspace snapshot"),
            };
            match upload {
                Ok(result) => staged = result,
                Err(message) => {
                    state = ProcessState::Failed;
                    error = Some(message.into());
                    output = None;
                }
            }
        }

        if state == ProcessState::Completed {
            if !still_assigned() {
                return;
            }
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

        if !still_assigned() {
            return;
        }
        // Archive any captured real workspace files (source code, configs, images, binaries)
        // to ObjectStore + build a universal UTF-8 ZIP bundle BEFORE finalizing the process record.
        if state == ProcessState::Completed && !artifact_files.is_empty() {
            if let Some(files) = self
                .archive_real_artifact_files(
                    process_id,
                    attempt,
                    output.as_deref(),
                    &artifact_files,
                )
                .await
            {
                let count = files.files.len();
                if files.files.iter().any(|f| f.uri.is_none()) {
                    state = ProcessState::Failed;
                    error = Some("artifact upload failed; check object storage".into());
                }
                if !still_assigned() {
                    return;
                }
                self.push_log(
                    Some(process_id),
                    None,
                    "artifacts",
                    format!(
                        "archived {count} real file(s) -> {}",
                        files.bundle_uri.as_deref().unwrap_or("object_store")
                    ),
                );
                uploads.files = Some(files);
            } else {
                state = ProcessState::Failed;
                error = Some(
                    "could not archive artifacts: invalid payload or storage quota exceeded".into(),
                );
            }
        }

        // Offload bulky completed deliverables to ObjectStore (OSS / S3 / Local) BEFORE
        // persisting to SQLite so the control-plane DB only retains a compact preview + URI.
        if state == ProcessState::Completed {
            if let Some(full_output) = output.as_ref() {
                let preview_cap = *self.inner.inline_preview_chars.read().unwrap();
                if full_output.chars().count() > preview_cap {
                    if let Some(report) = self
                        .offload_output_to_object_store(process_id, attempt, full_output)
                        .await
                    {
                        if !still_assigned() {
                            return;
                        }
                        let preview = make_inline_preview(full_output, preview_cap);
                        self.push_log(
                            Some(process_id),
                            None,
                            "storage",
                            format!("offloaded {} bytes -> {}", report.bytes, report.uri),
                        );
                        uploads.report = Some((report, output.replace(preview).unwrap()));
                    }
                }
            }
        }

        self.commit_process_update(
            node_id,
            process_id,
            state,
            container_id,
            checkpoint,
            output,
            error,
            resume_after,
            staged,
            Some(uploads),
            worker_reported_failure,
        );
    }

    async fn offload_output_to_object_store(
        &self,
        process_id: ProcessId,
        attempt: u32,
        raw_output: &str,
    ) -> Option<StoredReport> {
        let (graph_id, task_id, graph_title, unit_idx, owner_id) = {
            let procs = self.inner.processes.read().unwrap();
            let p = procs.get(&process_id)?;
            let graphs = self.inner.graphs.read().unwrap();
            let (title, idx, owner) = graphs
                .get(&p.graph_id)
                .map(|g| {
                    let i = g
                        .units
                        .iter()
                        .position(|u| u.id == p.task_id)
                        .unwrap_or(0);
                    (g.title.clone(), i, g.owner_id.clone())
                })
                .unwrap_or_else(|| ("graph".into(), 0, None));
            (p.graph_id, p.task_id.clone(), title, idx, owner)
        };

        let store = self.object_store();
        let graph_key = graph_id.simple();
        let safe_task: String = task_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '_' })
            .collect();
        // A late upload from an older dispatch must never overwrite a retry.
        let safe_task = if attempt > 1 {
            format!("{safe_task}_attempt_{attempt}")
        } else {
            safe_task
        };
        let safe_title: String = graph_title
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || ('\u{4E00}'..='\u{9FFF}').contains(c))
            .take(28)
            .collect();
        let folder = if safe_title.is_empty() {
            graph_key.to_string()
        } else {
            format!("{graph_key}_{safe_title}")
        };
        let user_prefix = owner_id
            .as_deref()
            .map(|uid| format!("users/{uid}/deliverables/"))
            .unwrap_or_default();

        let clean_body = strip_node_prefix(raw_output);
        let byte_len = clean_body.len() as u64;
        let html = extract_html_document(clean_body);
        let incoming = byte_len.saturating_add(html.as_ref().map_or(0, |doc| doc.len() as u64));
        let permit = match self.reserve_storage(owner_id.as_deref(), incoming, "deliverable") {
            Ok(permit) => permit,
            Err((used, limit)) => {
                self.push_log(Some(process_id), None, "storage",
                    format!("user storage quota exceeded ({used} + {incoming} > {limit} bytes); output kept inline"));
                return None;
            }
        };
        let md_key = format!("{user_prefix}{folder}/{:02}_{safe_task}.md", unit_idx + 1);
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

        let mut report = StoredReport {
            uri: art_uri,
            bytes: byte_len,
            html_uri: None,
            html_bytes: 0,
            _permit: permit,
        };
        if let Some(doc) = html {
            let key = format!("{user_prefix}{folder}/{:02}_{safe_task}.html", unit_idx + 1);
            if let Ok(uri) = store
                .put_object(&key, doc.as_bytes(), "text/html; charset=utf-8")
                .await
            {
                report.html_uri = Some(uri);
                report.html_bytes = doc.len() as u64;
            }
        }
        Some(report)
    }

    async fn archive_real_artifact_files(
        &self,
        process_id: ProcessId,
        attempt: u32,
        raw_output: Option<&str>,
        payloads: &[ArtifactFilePayload],
    ) -> Option<StoredFiles> {
        let (graph_id, task_id, graph_title, unit_idx, owner_id) = {
            let procs = self.inner.processes.read().unwrap();
            let p = procs.get(&process_id)?;
            let graphs = self.inner.graphs.read().unwrap();
            let (title, idx, owner) = graphs
                .get(&p.graph_id)
                .map(|g| {
                    let i = g
                        .units
                        .iter()
                        .position(|u| u.id == p.task_id)
                        .unwrap_or(0);
                    (g.title.clone(), i, g.owner_id.clone())
                })
                .unwrap_or_else(|| ("graph".into(), 0, None));
            (p.graph_id, p.task_id.clone(), title, idx, owner)
        };

        let store = self.object_store();
        let graph_key = graph_id.simple();
        let safe_task: String = task_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        // A late upload from an older dispatch must never overwrite a retry.
        let safe_task = if attempt > 1 {
            format!("{safe_task}_attempt_{attempt}")
        } else {
            safe_task
        };
        let safe_title: String = graph_title
            .chars()
            .filter(|c| {
                c.is_ascii_alphanumeric()
                    || *c == '_'
                    || *c == '-'
                    || ('\u{4E00}'..='\u{9FFF}').contains(c)
            })
            .take(28)
            .collect();
        let folder = if safe_title.is_empty() {
            graph_key.to_string()
        } else {
            format!("{graph_key}_{safe_title}")
        };
        let user_prefix = owner_id
            .as_deref()
            .map(|uid| format!("users/{uid}/deliverables/"))
            .unwrap_or_default();
        let task_prefix = format!("{user_prefix}{folder}/{:02}_{safe_task}", unit_idx + 1);

        // Decode once and measure the actual bytes, not the worker's size hint.
        let mut zip_entries = Vec::with_capacity(payloads.len() + 1);
        let mut paths = HashSet::new();
        let mut incoming = 0u64;
        for item in payloads {
            let path = item.path.replace('\\', "/");
            if path
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
                || !paths.insert(path.clone())
            {
                return None;
            }
            let bytes = decode_base64(&item.content_base64).ok()?;
            incoming = incoming.checked_add(bytes.len() as u64)?;
            zip_entries.push((path, bytes));
        }
        if let Some(out) = raw_output {
            let clean = strip_node_prefix(out);
            if !clean.trim().is_empty() && !paths.contains("_REPORT.md") {
                zip_entries.push(("_REPORT.md".into(), clean.as_bytes().to_vec()));
            }
        }
        let zip = build_zip_archive(&zip_entries);
        incoming = incoming.checked_add(zip.len() as u64)?;
        let permit = self
            .reserve_storage(owner_id.as_deref(), incoming, "artifact_files")
            .ok()?;
        let mut files = Vec::with_capacity(payloads.len());
        for (item, (path, bytes)) in payloads.iter().zip(zip_entries) {
            let key = format!("{task_prefix}/files/{path}");
            let uri = store
                .put_object(&key, &bytes, &item.content_type)
                .await
                .ok();
            files.push(ArtifactFileEntry {
                path,
                size_bytes: bytes.len() as u64,
                sha256: item.sha256.clone(),
                content_type: item.content_type.clone(),
                is_binary: item.is_binary,
                uri,
            });
        }
        let key = format!("{task_prefix}_bundle.zip");
        let bundle_uri = store.put_object(&key, &zip, "application/zip").await.ok();
        let bundle_bytes = if bundle_uri.is_some() {
            zip.len() as u64
        } else {
            0
        };
        Some(StoredFiles {
            files,
            bundle_uri,
            bundle_bytes,
            _permit: permit,
        })
    }

    /// Lists all real archived files for a process (synthesizing virtual `output.md` / `preview.html`
    /// entries for text-only tasks so the universal Artifact Explorer handles every task uniformly).
    pub fn process_files(&self, process_id: ProcessId) -> Result<ProcessFilesResponse, KernelError> {
        self.check_process(process_id)?;
        let proc = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(process_id))?;

        let mut files = proc.artifact_files.clone();
        if files.is_empty() {
            if let Some(ref out) = proc.output {
                if !out.trim().is_empty() {
                    files.push(ArtifactFileEntry {
                        path: "output.md".into(),
                        size_bytes: proc.output_bytes.unwrap_or(out.len() as u64),
                        sha256: String::new(),
                        content_type: "text/markdown; charset=utf-8".into(),
                        is_binary: false,
                        uri: proc.artifact_uri.clone(),
                    });
                    if proc.html_artifact_uri.is_some() || extract_html_document(out).is_some() {
                        files.push(ArtifactFileEntry {
                            path: "preview.html".into(),
                            size_bytes: 0,
                            sha256: String::new(),
                            content_type: "text/html; charset=utf-8".into(),
                            is_binary: false,
                            uri: proc.html_artifact_uri.clone(),
                        });
                    }
                }
            }
        }

        Ok(ProcessFilesResponse {
            process_id,
            graph_id: proc.graph_id,
            task_id: proc.task_id,
            bundle_uri: proc.artifact_bundle_uri,
            storage_backend: self.object_store().backend_label(),
            files,
        })
    }

    /// Reads raw bytes of a single archived file for preview or download (with path traversal checks).
    pub async fn read_process_file(
        &self,
        process_id: ProcessId,
        rel_path: &str,
    ) -> Result<(Vec<u8>, String, String), KernelError> {
        self.check_process(process_id)?;
        let clean_rel = rel_path
            .replace('\\', "/")
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect::<Vec<_>>()
            .join("/");
        if clean_rel.is_empty() || clean_rel.split('/').any(|s| s == "..") {
            return Err(KernelError::SupervisorInit(
                "invalid artifact file path".into(),
            ));
        }

        let proc = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(process_id))?;

        let store = self.object_store();
        if let Some(entry) = proc.artifact_files.iter().find(|f| f.path == clean_rel) {
            if let Some(ref uri) = entry.uri {
                if let Some(key) = store.key_from_uri(uri) {
                    if let Ok(bytes) = store.get_object(&key).await {
                        let fname = clean_rel
                            .rsplit('/')
                            .next()
                            .unwrap_or("artifact.bin")
                            .to_string();
                        return Ok((bytes, entry.content_type.clone(), fname));
                    }
                }
            }
        }

        if clean_rel == "output.md" {
            let full = self.fetch_process_output(process_id).await?;
            let clean = strip_node_prefix(&full.output).as_bytes().to_vec();
            return Ok((
                clean,
                "text/markdown; charset=utf-8".into(),
                format!("{}.md", proc.task_id),
            ));
        }
        if clean_rel == "preview.html" {
            if let Some(ref uri) = proc.html_artifact_uri {
                if let Some(key) = store.key_from_uri(uri) {
                    if let Ok(bytes) = store.get_object(&key).await {
                        return Ok((
                            bytes,
                            "text/html; charset=utf-8".into(),
                            format!("{}.html", proc.task_id),
                        ));
                    }
                }
            }
            let full = self.fetch_process_output(process_id).await?;
            if let Some(html) = extract_html_document(&full.output) {
                return Ok((
                    html.into_bytes(),
                    "text/html; charset=utf-8".into(),
                    format!("{}.html", proc.task_id),
                ));
            }
        }

        Err(KernelError::SupervisorInit(format!(
            "artifact file not found: {clean_rel}"
        )))
    }

    /// Returns a complete `.zip` bundle for a single process (reading cached OSS zip or building on-the-fly).
    pub async fn build_process_zip(
        &self,
        process_id: ProcessId,
    ) -> Result<(Vec<u8>, String), KernelError> {
        self.check_process(process_id)?;
        let proc = self
            .inner
            .processes
            .read()
            .unwrap()
            .get(&process_id)
            .cloned()
            .ok_or(KernelError::ProcessNotFound(process_id))?;

        let safe_name: String = proc
            .task_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let filename = format!("{safe_name}_artifacts.zip");

        let store = self.object_store();
        if let Some(ref uri) = proc.artifact_bundle_uri {
            if let Some(key) = store.key_from_uri(uri) {
                if let Ok(bytes) = store.get_object(&key).await {
                    return Ok((bytes, filename));
                }
            }
        }

        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        for f in &proc.artifact_files {
            if let Some(ref uri) = f.uri {
                if let Some(key) = store.key_from_uri(uri) {
                    if let Ok(bytes) = store.get_object(&key).await {
                        entries.push((f.path.clone(), bytes));
                    }
                }
            }
        }
        if let Ok(full) = self.fetch_process_output(process_id).await {
            let clean = strip_node_prefix(&full.output);
            if !clean.trim().is_empty() {
                entries.push((format!("{safe_name}.md"), clean.as_bytes().to_vec()));
                if let Some(html) = extract_html_document(clean) {
                    entries.push((format!("{safe_name}.html"), html.into_bytes()));
                }
            }
        }

        Ok((build_zip_archive(&entries), filename))
    }

    /// Packs every squad's real files and deliverable reports for a TaskGraph into one `.zip`.
    pub async fn build_graph_zip(&self, graph_id: Uuid) -> Result<(Vec<u8>, String), KernelError> {
        if !self.can_access_graph(graph_id) {
            return Err(KernelError::GraphNotFound(graph_id));
        }
        let graph = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .cloned()
            .ok_or_else(|| KernelError::SupervisorInit(format!("graph {graph_id} not found")))?;

        let procs = self.graph_processes(graph_id);
        let store = self.object_store();
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        let mut readme = format!(
            "# {}\n\n- Graph ID: `{}`\n- Storage: `{}`\n\n## Squads & Files\n\n",
            graph.title,
            graph_id,
            store.backend_label()
        );

        for (idx, p) in procs.iter().enumerate() {
            let safe_task: String = p
                .task_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let prefix = format!("{:02}_{safe_task}", idx + 1);
            readme.push_str(&format!(
                "### {:02}. `{}` ({:?})\n",
                idx + 1,
                p.task_id,
                p.state
            ));

            for f in &p.artifact_files {
                if let Some(ref uri) = f.uri {
                    if let Some(key) = store.key_from_uri(uri) {
                        if let Ok(bytes) = store.get_object(&key).await {
                            let zp = format!("{prefix}/{}", f.path);
                            readme.push_str(&format!("- `{zp}` ({} bytes)\n", bytes.len()));
                            entries.push((zp, bytes));
                        }
                    }
                }
            }

            if let Ok(full) = self.fetch_process_output(p.process_id).await {
                let clean = strip_node_prefix(&full.output);
                if !clean.trim().is_empty() {
                    let md_path = format!("{prefix}/report.md");
                    readme.push_str(&format!("- `{md_path}`\n"));
                    entries.push((md_path, clean.as_bytes().to_vec()));
                    if let Some(html) = extract_html_document(clean) {
                        let html_path = format!("{prefix}/preview.html");
                        readme.push_str(&format!("- `{html_path}`\n"));
                        entries.push((html_path, html.into_bytes()));
                    }
                }
            }
            readme.push('\n');
        }

        entries.insert(0, ("README.md".into(), readme.into_bytes()));
        let short = &graph_id.simple().to_string()[..8];
        let filename = format!("aimp_{short}_deliverables.zip");
        Ok((build_zip_archive(&entries), filename))
    }

    /// Loads full deliverable output on demand from ObjectStore (OSS / S3 / Local) when offloaded,
    /// falling back to inline output for small processes.
    pub async fn fetch_process_output(
        &self,
        process_id: ProcessId,
    ) -> Result<ProcessOutputResponse, KernelError> {
        self.check_process(process_id)?;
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
        let _maintenance = self.inner.storage_maintenance.lock().await;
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
                    if p.state.is_terminal()
                        && p.artifact_uri.is_none()
                        && out.chars().count() > preview_cap
                    {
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
            if let Some(report) = self.offload_output_to_object_store(pid, 0, &full_out).await {
                let updated_rec = {
                    let mut procs = self.inner.processes.write().unwrap();
                    if let Some(p) = procs.get_mut(&pid) {
                        report.attach(p);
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
                    bytes_offloaded += report.bytes;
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
                    if let Some(report) = self.offload_output_to_object_store(pid, 0, &text).await {
                        let updated_rec = {
                            let mut procs = self.inner.processes.write().unwrap();
                            if let Some(p) = procs.get_mut(&pid) {
                                report.attach(p);
                                p.updated_at = Utc::now();
                                Some(p.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(rec) = updated_rec {
                            self.persist_process_update(&rec);
                            migrated += 1;
                            bytes_offloaded += report.bytes;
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
        let (verdict, usage) = match supervisor {
            Some(sup) => sup.evaluate_with_usage(request.clone()).await,
            None => {
                let fallback = TaskSupervisor::new(
                    request.task_id.clone(),
                    "Ad-hoc supervised task",
                    Default::default(),
                    PolicyConfig {
                        budget: self.task_execution_policy().to_budget_limit(),
                        ..PolicyConfig::default()
                    },
                    self.current_strong_provider(),
                    self.current_supervisor_model(),
                    self.inner.audit.clone(),
                )
                .unwrap();
                fallback.evaluate_with_usage(request.clone()).await
            }
        };

        if let Some(rec) = usage {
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
                    owner_id: self.owner_for_usage(rec.graph_id),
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
                self.save_usage(urec);
            }
        }

        // Human-in-the-Loop: suspend process in `WaitingApproval` instead of killing it immediately!
        if let SupervisionVerdict::EscalateHuman { reason } = verdict {
            // The operator may have killed the process while the reviewer was awaiting the model.
            let _schedule = self.inner.schedule_lock.lock().unwrap();
            if !self
                .inner
                .processes
                .read()
                .unwrap()
                .get(&request.process_id)
                .is_some_and(|p| {
                    !p.state.is_terminal()
                        && !matches!(p.state, ProcessState::Orphaned | ProcessState::PausedQuota | ProcessState::WaitingApproval)
                        && p.graph_id == request.graph_id
                        && p.task_id == request.task_id
                        && p.node_id.as_deref().is_none_or(|id| id == node_id)
                })
            {
                return;
            }
            let pending = PendingHumanApproval {
                detached: false,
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
            if let Err(err) = self.queue_approval(pending) {
                warn!("cannot queue human approval: {err}");
                if let Some(node) = self.inner.nodes.read().unwrap().get(node_id) {
                    let _ = node.tx.send(KernelToNode::SupervisionReply {
                        request_id: request.request_id,
                        verdict: SupervisionVerdict::Terminate { reason: "cannot save approval".into() },
                    });
                }
                return;
            }

            if let Some(node) = self.inner.nodes.read().unwrap().get(node_id) {
                let _ = node.tx.send(KernelToNode::ApprovalPending { request_id: request.request_id });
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
            .filter(|a| self.can_access_graph(a.graph_id))
            .cloned()
            .collect();
        list.sort_by_key(|a| a.created_at);
        list
    }

    pub(crate) fn update_node_catalog(&self, id: &str, models: aimp_proto::ModelCatalog) {
        if let Some(node) = self.inner.nodes.write().unwrap().get_mut(id) {
            node.info.capabilities.worker_models = Some(models);
        }
        self.schedule_ready_tasks();
    }

    pub fn list_nodes(&self) -> Vec<NodeInfo> {
        let scope = self.execution_scope();
        let mut list: Vec<NodeInfo> = self
            .inner
            .nodes
            .read()
            .unwrap()
            .values()
            .filter(|n| {
                scope.as_ref().is_none_or(|s| {
                    s.access.allows_node(&n.info.name)
                        && n.info.capabilities.worker_models.is_some()
                        && (s.worker_limits.is_default() || n.info.capabilities.supports_worker_limits)
                })
            })
            .map(|n| n.info.clone())
            .collect();
        if let Some(scope) = scope {
            for node in &mut list {
                if let Some(runtimes) = &scope.access.runtimes {
                    node.capabilities.runtimes.retain(|r| runtimes.contains(r));
                }
                if let Some(catalog) = node.capabilities.worker_models.as_mut() {
                    catalog.retain(|&tier, models| {
                        models.retain(|model| scope.access.allows_model(tier, model));
                        !models.is_empty()
                    });
                }
            }
        }
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn graph_processes(&self, graph_id: Uuid) -> Vec<ProcessRecord> {
        if !self.can_access_graph(graph_id) {
            return Vec::new();
        }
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
        // Filter and limit before cloning processes. A console refresh should not materialize
        // the entire cluster history or scan every PID for every graph.
        let mut selected: Vec<_> = graphs
            .values()
            .filter(|g| self.visible(g) && (include_archived || !archived.contains(&g.graph_id)))
            .collect();
        selected.sort_by_key(|g| std::cmp::Reverse(g.created_at));
        if let Some(limit) = limit {
            selected.truncate(limit);
        }
        let mut by_graph: HashMap<Uuid, Vec<ProcessRecord>> =
            selected.iter().map(|g| (g.graph_id, Vec::new())).collect();
        for process in procs.values() {
            if let Some(group) = by_graph.get_mut(&process.graph_id) {
                group.push(process.clone());
            }
        }
        drop(procs);
        let mut summaries = Vec::with_capacity(selected.len());

        for g in selected {
            let is_archived = archived.contains(&g.graph_id);
            let unit_order: HashMap<&str, usize> = g
                .units
                .iter()
                .enumerate()
                .map(|(idx, u)| (u.id.as_str(), idx))
                .collect();
            let mut g_procs = by_graph.remove(&g.graph_id).unwrap_or_default();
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
                owner_id: g.owner_id.clone(),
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
        summaries
    }

    /// Persists the archive flag and compacts duplicated output previews in memory.
    pub fn archive_graph(&self, graph_id: Uuid) -> Result<GcReport, KernelError> {
        if !self.can_access_graph(graph_id) {
            return Err(KernelError::GraphNotFound(graph_id));
        }
        let title = self
            .inner
            .graphs
            .read()
            .unwrap()
            .get(&graph_id)
            .map(|g| g.title.clone())
            .ok_or(KernelError::GraphNotFound(graph_id))?;

        if let Some(store) = &self.inner.store {
            store.mark_archived(graph_id)?;
        }
        self.inner.archived_graphs.write().unwrap().insert(graph_id);

        // Only evict copies already backed by an object. Truncating the last inline
        // copy would permanently change downloads and the next follow-up's context.
        let mut offloaded = 0;
        {
            let mut procs = self.inner.processes.write().unwrap();
            for p in procs.values_mut().filter(|p| p.graph_id == graph_id) {
                if p.state == ProcessState::Completed && p.artifact_uri.is_some() {
                    if let Some(out) = p.output.as_mut().filter(|out| out.chars().count() > 256) {
                        *out = make_inline_preview(out, 180);
                        offloaded += 1;
                    }
                }
            }
        }

        // A supervisor may archive its own graph without triggering cluster-wide GC.
        let mut report = if self.supervisor.is_some() {
            GcReport {
                offloaded_outputs: 0,
                archived_graphs: self
                    .inner
                    .archived_graphs
                    .read()
                    .unwrap()
                    .iter()
                    .filter(|id| self.can_access_graph(**id))
                    .count(),
                active_supervisors: self
                    .graph_processes(graph_id)
                    .iter()
                    .filter(|p| !p.state.is_terminal())
                    .count(),
                reclaimed_supervisors: 0,
            }
        } else {
            self.run_gc()
        };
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
        if !self.can_access_graph(graph_id) {
            return Err(KernelError::GraphNotFound(graph_id));
        }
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
        if !self.can_access_graph(graph_id) {
            return Err(KernelError::GraphNotFound(graph_id));
        }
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
        if let Some(scope) = self.execution_scope() {
            scope
                .check_workspace(
                    req.workspace_dir
                        .as_deref()
                        .filter(|v| !v.trim().is_empty()),
                )
                .map_err(KernelError::WorkerDenied)?;
        }
        self.check_budget()?;
        let sup_model = self.current_supervisor_model();
        let (title, stages, usage) =
            plan_milestone_roadmap(&req, self.current_strong_provider(), &sup_model)
                .await
                .map_err(KernelError::PlanningFailed)?;

        if let Some(usage) = usage {
            self.record_model_usage(
                None,
                Some("00_milestone_director".into()),
                usage.provider,
                usage.model,
                ModelTier::Strong,
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.latency_ms,
            );
        }
        let project_id = Uuid::new_v4();
        let now = Utc::now();
        let squads_per_milestone = req.squads_per_milestone.unwrap_or(4).clamp(2, 8);

        let project = MilestoneProject {
            owner_id: self.supervisor.as_ref().map(|s| s.id.clone()),
            allow_execution: !self.restricted_execution(),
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

        self.plan_stage(project).await?;
        Ok(self.inner.milestones.read().unwrap()[&project_id].clone())
    }

    pub fn list_milestone_projects(&self) -> Vec<MilestoneProject> {
        let mut list: Vec<MilestoneProject> = self
            .inner
            .milestones
            .read()
            .unwrap()
            .values()
            .filter(|p| self.supervisor.as_ref().is_none_or(|s| p.owner_id.as_ref() == Some(&s.id)))
            .cloned()
            .collect();
        list.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        list
    }

    /// Uses the kernel's built-in `00` Master Planner (strong model) to decompose a natural-language
    /// goal into a multi-squad TaskGraph DAG and optionally dispatch it immediately.
    pub async fn plan_and_run_goal(
        &self,
        req: GoalPlanRequest,
    ) -> Result<GoalPlanResponse, KernelError> {
        self.plan_goal_for_stage(req, None).await
    }

    async fn plan_goal_for_stage(
        &self, req: GoalPlanRequest, project: Option<MilestoneProject>,
    ) -> Result<GoalPlanResponse, KernelError> {
        if let Some(scope) = self.execution_scope() {
            scope
                .check_workspace(
                    req.workspace_dir
                        .as_deref()
                        .filter(|v| !v.trim().is_empty()),
                )
                .map_err(KernelError::WorkerDenied)?;
        }
        self.check_budget()?;
        let sup_model = self.current_supervisor_model();
        let exec_policy = self.task_execution_policy();
        let mut planned = plan_goal_into_graph_with_defaults(
            &req,
            self.current_strong_provider(),
            &sup_model,
            &exec_policy.to_budget_limit(),
            exec_policy.max_turns,
        )
        .await
        .map_err(KernelError::PlanningFailed)?;

        if self.restricted_execution() {
            // Generated plans cannot introduce shell verification or host resource locks.
            for unit in &mut planned.graph.units {
                unit.acceptance.verify_commands.clear();
                unit.resource_claims.clear();
            }
        }
        let graph_id = planned.graph.graph_id;
        let title = planned.graph.title.clone();
        let compiled_units = planned.graph.units.len();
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

        if let Some(scope) = self.execution_scope() {
            if let Some(tiers) = &scope.access.tiers {
                for task in &mut planned.graph.units {
                    if !tiers.contains(&task.model_tier) {
                        task.model_tier = tiers
                            .iter()
                            .copied()
                            .filter(|t| *t <= task.model_tier)
                            .max()
                            .or_else(|| tiers.iter().copied().min())
                            .ok_or(KernelError::WorkerDenied("no worker tiers enabled"))?;
                    }
                }
            }
        }
        self.validate_worker_access(&planned.graph)?;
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

        let processes = if req.auto_dispatch {
            // The planner itself may have crossed a monthly threshold. Keep
            // the accepted graph queued, and gate its workers at dispatch.
            self.submit_admitted_graph(planned.graph, project)?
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
        let nodes_online = self.list_nodes().iter().filter(|n| n.online).count();
        let graphs_total = self
            .inner
            .graphs
            .read()
            .unwrap()
            .values()
            .filter(|g| self.visible(g))
            .count();
        let mut processes_total = 0;
        let mut processes_by_state = BTreeMap::new();
        let mut paused_quota_processes = 0usize;
        for p in self
            .inner
            .processes
            .read()
            .unwrap()
            .values()
            .filter(|p| self.can_access_graph(p.graph_id))
        {
            processes_total += 1;
            if p.state == ProcessState::PausedQuota {
                paused_quota_processes += 1;
            }
            *processes_by_state
                .entry(format!("{:?}", p.state).to_lowercase())
                .or_insert(0) += 1;
        }
        let audit_records_vec = self.inner.audit.records();
        let audit_verified = AuditLedger::verify_records(&audit_records_vec).is_ok();
        // Verify the original chain; a filtered sequence alone cannot be verified.
        let mut audit_records_vec = audit_records_vec;
        if self.supervisor.is_some() {
            let graphs = self.inner.graphs.read().unwrap();
            audit_records_vec.retain(|r| r.graph_id.and_then(|id| graphs.get(&id)).is_some_and(|g| self.visible(g)));
        }
        let audit_head_hash = audit_records_vec
            .last()
            .map(|r| r.entry_hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_string());
        let costs = self.cost_summary();

        ClusterOverview {
            account_quotas: self.account_quotas(),
            persistence: if self.supervisor.is_some() {
                "managed".to_string()
            } else {
                self.inner
                    .store
                    .as_ref()
                    .map(|s| format!("sqlite:{}", s.path_label()))
                    .unwrap_or_else(|| "in-memory".to_string())
            },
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
            processes_total,
            processes_by_state,
            paused_quota_processes,
            active_leases: self.visible_leases().len(),
            pending_approvals: self.list_pending_approvals().len(),
            total_tokens: costs.total_tokens,
            total_estimated_cost_usd: costs.total_estimated_cost_usd,
            audit_records: audit_records_vec.len(),
            audit_verified,
            audit_head_hash,
            ws_port: self.ws_endpoint_info().0,
            ws_separated: self.ws_endpoint_info().1,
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
        if !self.can_access_graph(source_graph_id) {
            return Err(KernelError::GraphNotFound(source_graph_id));
        }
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
        let empty_fbs: Vec<ModelSlotConfig> = Vec::new();
        let build_masked = |tier_label: &str,
                            slot: &ModelSlotConfig,
                            override_model: Option<String>,
                            fbs: &[ModelSlotConfig]|
         -> MaskedModelSlotView {
            let resolved = slot.local_api_key(cfg.supervisor.as_ref());
            let fb_views = fbs
                .iter()
                .enumerate()
                .map(|(i, fb)| {
                    let fb_res = fb.local_api_key(cfg.supervisor.as_ref());
                    MaskedModelSlotView {
                        tier: format!("{tier_label}_fallback_{}", i + 1),
                        provider: fb.provider.as_str().to_string(),
                        model: fb.model.clone(),
                        base_url: fb.base_url.clone(),
                        api_key_env: fb.api_key_env.clone(),
                        key_configured: fb_res.is_some()
                            || fb.provider == aimp_model::ProviderKind::Mock,
                        key_masked: fb_res.as_deref().map(mask_secret),
                        max_rpm: fb.max_rpm,
                        fallbacks: Vec::new(),
                    }
                })
                .collect();
            MaskedModelSlotView {
                tier: tier_label.to_string(),
                provider: slot.provider.as_str().to_string(),
                model: override_model.unwrap_or_else(|| slot.model.clone()),
                base_url: slot.base_url.clone(),
                api_key_env: slot.api_key_env.clone(),
                key_configured: resolved.is_some()
                    || slot.provider == aimp_model::ProviderKind::Mock,
                key_masked: resolved.as_deref().map(mask_secret),
                max_rpm: slot.max_rpm,
                fallbacks: fb_views,
            }
        };

        let mut models = Vec::new();
        for (tier_label, slot_opt, fbs) in [
            ("supervisor", cfg.supervisor.as_ref(), &empty_fbs),
            ("weak", cfg.models.weak.as_ref(), &cfg.models.weak_fallbacks),
            (
                "medium",
                cfg.models.medium.as_ref(),
                &cfg.models.medium_fallbacks,
            ),
            (
                "strong",
                cfg.models.strong.as_ref(),
                &cfg.models.strong_fallbacks,
            ),
        ] {
            if let Some(slot) = slot_opt {
                let ov_model = if tier_label == "supervisor" {
                    Some(sup_model.clone())
                } else {
                    None
                };
                models.push(build_masked(tier_label, slot, ov_model, fbs));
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
        self.inner.runtime_config.write().unwrap().storage = next.clone();
        {
            let mut ov = self.inner.overrides.write().unwrap();
            ov.storage = Some(StorageOverride {
                backend: next.backend,
                local_dir: next.local_dir.clone(),
                inline_preview_chars: next.inline_preview_chars,
                endpoint: next.endpoint.clone(),
                bucket: next.bucket.clone(),
                region: next.region.clone(),
                prefix: next.prefix.clone(),
                auth_scheme: next.auth_scheme.clone(),
                path_style: next.path_style,
                public_base_url: next.public_base_url.clone(),
            });
        }
        self.persist_overrides();

        self.push_log(
            None,
            None,
            "config",
            format!(
                "hot-switched ObjectStore -> {} (probe ok={}, {}ms)",
                new_label, probe.ok, probe.latency_ms
            ),
        );
        let _ = self.inner.audit.append(
            None,
            None,
            "admin",
            AuditEvent::ConfigChanged {
                section: "storage".into(),
                summary: format!("backend -> {new_label} (probe_ok={})", probe.ok),
            },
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
            self.inner.overrides.write().unwrap().supervisor_model = Some(trimmed.clone());
            self.persist_overrides();
            self.push_log(
                None,
                None,
                "config",
                format!("hot-switched supervisor model -> {trimmed}"),
            );
            let _ = self.inner.audit.append(
                None,
                None,
                "admin",
                AuditEvent::ConfigChanged {
                    section: "supervisor".into(),
                    summary: format!("supervisor_model -> {trimmed}"),
                },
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
        let bind = self
            .inner
            .public_ws_bind_addr
            .read()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.inner.public_bind_addr.read().unwrap().clone());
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
        NodeJoinCommandInfo {
            kernel_ws_url: ws_url.clone(),
            lan_ip,
            auth_enabled,
            command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name worker-node-2 --runtime host,wsl,docker --label role=worker"
            ),
            wsl_command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name wsl-node-1 --runtime wsl,host --label env=wsl"
            ),
            docker_command: format!(
                "aimp node join --config aimp.toml --kernel {ws_url} --name docker-node-1 --runtime docker,host --label env=docker"
            ),
        }
    }

    /// Hot-updates a model slot (`supervisor` / `weak` / `medium` / `strong`), rebuilds the
    /// kernel strong provider when `supervisor` changes, and sends live updates only to authorized nodes.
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

        let (final_slot, broadcast_tier) = {
            let mut cfg = self.inner.runtime_config.write().unwrap();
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
            let existing_base = target_slot.as_ref().and_then(|s| s.base_url.clone());
            let existing_rpm = target_slot.as_ref().map(|s| s.max_rpm).unwrap_or(60);
            let effective_base = match req.base_url {
                Some(b) if !b.trim().is_empty() => Some(b.trim().to_string()),
                Some(_) => None,
                None => existing_base,
            };
            let matching = target_slot.as_ref().filter(|s|
                s.provider == req.provider && s.base_url == effective_base);
            let effective_key = req.api_key.clone().filter(|s| !s.trim().is_empty())
                .or_else(|| matching.and_then(|s| s.api_key.clone()));
            let next_slot = ModelSlotConfig {
                provider: req.provider,
                model: model_name.clone(),
                base_url: effective_base,
                api_key_env: matching.and_then(|s| s.api_key_env.clone()),
                api_key: effective_key.clone(),
                max_rpm: req.max_rpm.unwrap_or(existing_rpm).max(1),
            };
            *target_slot = Some(next_slot.clone());

            if let Some(fb_inputs) = req.fallbacks.as_ref() {
                let target_fbs_opt = match tier_key.as_str() {
                    "weak" => Some(&mut cfg.models.weak_fallbacks),
                    "medium" => Some(&mut cfg.models.medium_fallbacks),
                    "strong" => Some(&mut cfg.models.strong_fallbacks),
                    _ => None,
                };
                if let Some(target_fbs) = target_fbs_opt {
                    let existing_fbs = target_fbs.clone();
                    let mut next_fbs = Vec::with_capacity(fb_inputs.len());
                    for (idx, fb) in fb_inputs.iter().enumerate() {
                        let m = fb.model.trim();
                        if m.is_empty() {
                            continue;
                        }
                        let same = existing_fbs.get(idx).filter(|s|
                            s.provider == fb.provider && s.base_url == fb.base_url);
                        let fb_key = fb.api_key.clone().filter(|s| !s.trim().is_empty())
                            .or_else(|| same.and_then(|s| s.api_key.clone()));
                        next_fbs.push(ModelSlotConfig {
                            provider: fb.provider,
                            model: m.to_string(),
                            base_url: fb
                                .base_url
                                .clone()
                                .filter(|s| !s.trim().is_empty()),
                            api_key_env: same.and_then(|s| s.api_key_env.clone()),
                            api_key: fb_key,
                            max_rpm: fb.max_rpm.unwrap_or(60).max(1),
                        });
                    }
                    *target_fbs = next_fbs;
                }
            }

            let bt = match tier_key.as_str() {
                "weak" => Some(ModelTier::Weak),
                "medium" => Some(ModelTier::Medium),
                "strong" => Some(ModelTier::Strong),
                _ => None,
            };
            (next_slot, bt)
        };

        if req.persist_to_toml {
            let source = self.inner.config_source.read().unwrap().clone();
            if source != "<defaults>" && !source.trim().is_empty() {
                let cfg_snap = self.inner.runtime_config.read().unwrap().clone();
                if let Err(err) = save_config_to_toml(&source, &cfg_snap) {
                    return Err(KernelError::InvalidConfig(format!(
                        "failed to persist config to '{source}': {err}"
                    )));
                }
            }
        }

        if tier_key == "supervisor" {
            *self.inner.supervisor_model.write().unwrap() = model_name.clone();
            let rebuilt = final_slot.build_provider();
            *self.inner.strong_provider.write().unwrap() = rebuilt;
        }

        let mut recipients = 0;
        if let Some(tier) = broadcast_tier {
            if let Some(msg) = Self::worker_update(tier, &final_slot) {
                let nodes = self.inner.nodes.read().unwrap();
                for node in nodes.values() {
                    if node.info.online && node.model_tiers.contains(&tier) && node.tx.send(msg.clone()).is_ok() {
                        recipients += 1;
                    }
                }
            }
        }

        *self.inner.balance_cache.write().unwrap() = None;
        {
            let mut ov = self.inner.overrides.write().unwrap();
            ov.models.insert(
                tier_key.clone(),
                ModelSlotOverride {
                    provider: final_slot.provider,
                    model: final_slot.model.clone(),
                    base_url: final_slot.base_url.clone(),
                    max_rpm: final_slot.max_rpm,
                },
            );
            if tier_key == "supervisor" {
                ov.supervisor_model = Some(final_slot.model.clone());
            }
        }
        self.persist_overrides();
        self.push_log(
            None,
            None,
            "config",
            format!(
                "hot-updated model tier '{tier_key}' -> {:?} / {} (sent to {recipients} authorized nodes)",
                final_slot.provider, final_slot.model
            ),
        );
        let _ = self.inner.audit.append(
            None,
            None,
            "admin",
            AuditEvent::ConfigChanged {
                section: format!("models.{tier_key}"),
                summary: format!(
                    "provider={:?}, model={}, max_rpm={}, broadcast_nodes={recipients}",
                    final_slot.provider, final_slot.model, final_slot.max_rpm
                ),
            },
        );
        Ok(self.runtime_config_view())
    }

    /// Returns built-in provider presets for one-click setup in the Web Model Management Center.
    pub fn model_presets(&self) -> Vec<ModelProviderPreset> {
        builtin_model_presets()
    }

    /// Runs a live 1-turn smoke-test completion against a configured tier (`supervisor|weak|medium|strong`)
    /// so operators can verify credentials, latency, and response quality directly from the Web UI.
    pub async fn test_model_chat(&self, req: ModelTestChatRequest) -> ModelTestChatResponse {
        let tier_key = req.tier.trim().to_lowercase();
        let cfg = self.inner.runtime_config.read().unwrap().clone();
        let (slot_opt, tier_enum) = match tier_key.as_str() {
            "supervisor" => (cfg.supervisor.clone(), ModelTier::Strong),
            "weak" => (cfg.models.weak.clone(), ModelTier::Weak),
            "medium" => (cfg.models.medium.clone(), ModelTier::Medium),
            "strong" => (cfg.models.strong.clone(), ModelTier::Strong),
            _ => {
                return ModelTestChatResponse {
                    ok: false,
                    tier: tier_key,
                    provider: "-".into(),
                    model: "-".into(),
                    latency_ms: 0,
                    reply_preview: None,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    error: Some("unknown tier (expected supervisor|weak|medium|strong)".into()),
                };
            }
        };

        let Some(slot) = slot_opt else {
            return ModelTestChatResponse {
                ok: false,
                tier: tier_key,
                provider: "-".into(),
                model: "-".into(),
                latency_ms: 0,
                reply_preview: None,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: Some("该档位尚未配置任何模型".into()),
            };
        };

        let provider_label = slot.provider.as_str().to_string();
        let Some(provider) = slot.build_local_provider(cfg.supervisor.as_ref()) else {
            return ModelTestChatResponse {
                ok: false,
                tier: tier_key,
                provider: provider_label,
                model: slot.model,
                latency_ms: 0,
                reply_preview: None,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: Some("未配置 API Key（请填写密钥或检查环境变量）".into()),
            };
        };

        let prompt_text = req
            .prompt
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Reply with OK and your model name in one concise sentence.".into());

        let llm_req = LlmRequest {
            model: slot.model.clone(),
            tier: tier_enum,
            messages: vec![
                ChatMessage::system("You are a connectivity test assistant. Keep reply under 25 words."),
                ChatMessage::user(prompt_text),
            ],
            temperature: Some(0.1),
            max_tokens: Some(64),
        };

        let start = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(20);
        match tokio::time::timeout(timeout, provider.complete(&llm_req)).await {
            Ok(Ok(resp)) => ModelTestChatResponse {
                ok: true,
                tier: tier_key,
                provider: provider_label,
                model: slot.model,
                latency_ms: start.elapsed().as_millis() as u64,
                reply_preview: Some(resp.content.trim().chars().take(240).collect()),
                prompt_tokens: resp.prompt_tokens,
                completion_tokens: resp.completion_tokens,
                error: None,
            },
            Ok(Err(err)) => ModelTestChatResponse {
                ok: false,
                tier: tier_key,
                provider: provider_label,
                model: slot.model,
                latency_ms: start.elapsed().as_millis() as u64,
                reply_preview: None,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: Some(err.to_string()),
            },
            Err(_) => ModelTestChatResponse {
                ok: false,
                tier: tier_key,
                provider: provider_label,
                model: slot.model,
                latency_ms: start.elapsed().as_millis() as u64,
                reply_preview: None,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: Some("请求超时（20s）".into()),
            },
        }
    }

    /// Probes live endpoint reachability & latency for every configured model slot.
    pub async fn probe_models(&self) -> Vec<ModelProbeResult> {
        let cfg = self.inner.runtime_config.read().unwrap().clone();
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
            let prov_str = slot.provider.as_str().to_string();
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
            let key = slot.local_api_key(cfg.supervisor.as_ref());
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
                        detail: format!("unreachable: {}", err.without_url()),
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

    /// Spawns a lightweight 15-second background loop driving scheduled unattended jobs
    /// and automatic `PausedQuota` task resurrection (when cooldown expires or balance recovers).
    pub fn spawn_background_scheduler(&self) -> tokio::task::JoinHandle<()> {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            let mut tick_count: u64 = 0;
            let mut scan: Option<tokio::task::JoinHandle<()>> = None;
            let mut backup: Option<tokio::task::JoinHandle<()>> = None;
            let mut month = Utc::now().format("%Y-%m").to_string();
            loop {
                ticker.tick().await;
                tick_count = tick_count.wrapping_add(1);
                let now = Utc::now();
                let current_month = now.format("%Y-%m").to_string();
                if current_month != month {
                    month = current_month;
                    engine.schedule_ready_tasks();
                }
                engine.reconcile_milestones();
                let due = engine.inner.schedules.due_jobs(now);
                for job in due {
                    engine.push_log(
                        None,
                        None,
                        "scheduler",
                        format!("triggering scheduled job '{}' (id={})", job.name, job.id),
                    );
                    let _ = engine.run_schedule_now(job.id).await;
                }
                // Check cooldown expirations every 15s; probe remote balance APIs every 60s
                // (only when at least one process is currently in PausedQuota).
                let _ = engine
                    .try_auto_resume_paused_quota(tick_count.is_multiple_of(4))
                    .await;
                if backup.as_ref().is_none_or(|j| j.is_finished()) && engine.automatic_backup_due()
                {
                    let worker = engine.clone();
                    backup = Some(tokio::spawn(async move {
                        if let Err(e) = worker.run_automatic_backup("scheduler").await {
                            warn!(%e, "scheduled backup failed");
                        }
                    }));
                }
                // Periodic non-destructive NAS reconciliation every 15 minutes (60 ticks * 15s)
                if tick_count.is_multiple_of(60) && scan.as_ref().is_none_or(|j| j.is_finished()) {
                    let scanner = engine.clone();
                    scan = Some(tokio::spawn(async move {
                        if let Err(err) = scanner.reconcile_storage(None, None, "scheduler").await {
                            warn!(%err, "automatic storage reconciliation failed");
                        }
                    }));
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
        let updated_webhook = req
            .webhook_url
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string());
        let mut cfg = self.inner.runtime_config.write().unwrap();
        cfg.notifications.enabled = req.enabled;
        cfg.notifications.provider = req.provider;
        if let Some(ref url) = updated_webhook {
            cfg.notifications.webhook_url = Some(url.clone());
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
        if let Some(v) = req.notify_on_node_offline {
            cfg.notifications.notify_on_node_offline = v;
        }
        let view = MaskedNotificationConfigView::from_section(&cfg.notifications);
        let notif_snap = NotificationOverride {
            enabled: cfg.notifications.enabled,
            provider: cfg.notifications.provider,
            webhook_url: updated_webhook.or_else(|| {
                self.inner.overrides.read().unwrap().notifications.as_ref()?.webhook_url.clone()
            }),
            notify_on_node_offline: Some(cfg.notifications.notify_on_node_offline),
            notify_on_complete: cfg.notifications.notify_on_complete,
            notify_on_failure: cfg.notifications.notify_on_failure,
            notify_on_approval: cfg.notifications.notify_on_approval,
            notify_on_low_balance: cfg.notifications.notify_on_low_balance,
        };
        drop(cfg);
        self.inner.overrides.write().unwrap().notifications = Some(notif_snap);
        self.persist_overrides();
        let _ = self.inner.audit.append(
            None,
            None,
            "admin",
            AuditEvent::ConfigChanged {
                section: "notifications".into(),
                summary: format!("enabled={}, provider={:?}", view.enabled, view.provider),
            },
        );
        view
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

    fn maybe_notify_quota_paused(
        &self,
        task_id: &str,
        reason: &str,
        resume_after: Option<DateTime<Utc>>,
    ) {
        let notif_cfg = self
            .inner
            .runtime_config
            .read()
            .unwrap()
            .notifications
            .clone();
        if !notif_cfg.enabled || !notif_cfg.notify_on_low_balance {
            return;
        }
        let bind = self.inner.public_bind_addr.read().unwrap().clone();
        let resume_desc = resume_after
            .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
            .unwrap_or_else(|| "待余额恢复".into());
        let payload = NotificationPayload {
            event: NotificationEventKind::LowBalance,
            title: format!("任务因全线额度耗尽进入休眠：{task_id}"),
            body: format!(
                "原因：{reason} | 预计自动恢复：{resume_desc}（已自动释放分布式锁与临时容器）"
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
                format!("quota webhook {:?} ok={} ({})", res.provider, res.ok, res.detail),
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
                !p.artifact_files.is_empty()
                    || p.artifact_bundle_uri.is_some()
                    || p.artifact_uri.is_some()
                    || p.output
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false)
            })
            .filter_map(|p| {
                let g = graphs.get(&p.graph_id).filter(|g| self.visible(g))?;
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
                    || p.artifact_files
                        .iter()
                        .any(|f| f.path.to_ascii_lowercase().ends_with(".html"))
                    || p.output
                        .as_deref()
                        .map(|s| extract_html_document(s).is_some())
                        .unwrap_or(false);
                if only_html && !has_html {
                    return None;
                }
                let mut exts: Vec<String> = p
                    .artifact_files
                    .iter()
                    .filter_map(|f| {
                        f.path
                            .rsplit('.')
                            .next()
                            .filter(|e| *e != f.path && e.len() <= 8)
                            .map(|e| format!(".{}", e.to_ascii_lowercase()))
                    })
                    .collect();
                exts.sort();
                exts.dedup();
                let file_count = if !p.artifact_files.is_empty() {
                    p.artifact_files.len()
                } else {
                    usize::from(
                        p.artifact_uri.is_some()
                            || p.output.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false),
                    ) + usize::from(has_html)
                };
                if let Some(ref needle) = q {
                    let files_joined: String = p
                        .artifact_files
                        .iter()
                        .map(|f| f.path.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        g.title,
                        family,
                        p.task_id,
                        task_name,
                        p.artifact_uri.as_deref().unwrap_or(""),
                        files_joined,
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
                    artifact_bundle_uri: p.artifact_bundle_uri.clone(),
                    file_count,
                    file_extensions: exts,
                    artifact_files: p.artifact_files.clone(),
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
                    supports_workspace_sync: true,
                    supports_worker_limits: true,
                    worker_models: Some(Default::default()),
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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

        // The worker can wait for a human without timing out the model review.
        assert!(matches!(rx.try_recv().unwrap(), KernelToNode::ApprovalPending { request_id } if request_id == req_id));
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(
                    [ModelTier::Weak, ModelTier::Medium, ModelTier::Strong]
                        .into_iter()
                        .map(|tier| (tier, vec!["mock".into()]))
                        .collect(),
                ),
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

        let owner = engine.scoped(Some(Supervisor {
            id: "alice".into(),
            allow_execution: false,
        }));
        let proj = owner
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
        assert_eq!(owner.list_graphs().len(), 2);
        assert!(owner
            .list_graphs()
            .iter()
            .all(|g| g.owner_id.as_deref() == Some("alice")));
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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
    async fn phase12_label_affinity_and_no_implicit_model_broadcast() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx_cpu, mut rx_cpu) = mpsc::unbounded_channel();
        let (tx_gpu, mut rx_gpu) = mpsc::unbounded_channel();

        let mut gpu_labels = BTreeMap::new();
        gpu_labels.insert("gpu".to_string(), "rtx".to_string());
        engine.register_node(
            "node-cpu".into(),
            "cpu-worker".into(),
            NodeCapabilities {
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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

        // Ordinary connections do not opt into managed model configuration.
        let view = engine
            .hot_update_model_tier(ModelTierHotUpdateRequest {
                tier: "weak".into(),
                provider: ProviderKind::Mock,
                model: "ollama/qwen2.5-coder:7b".into(),
                base_url: Some("http://127.0.0.1:11434/v1".into()),
                api_key: None,
                max_rpm: Some(120),
                fallbacks: None,
                persist_to_toml: false,
            })
            .unwrap();
        assert!(view
            .models
            .iter()
            .any(|m| m.tier == "weak" && m.model == "ollama/qwen2.5-coder:7b"));
        assert!(rx_cpu.try_recv().is_err());
        assert!(rx_gpu.try_recv().is_err());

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
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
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

    #[tokio::test]
    async fn phase14_hot_config_overrides_persist_without_leaking_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let ov_path = dir.path().join("aimp.overrides.json");
        let raw_api_key = "sk-DO_NOT_WRITE_TO_OVERRIDES_999";

        let make_base_cfg = || AimpConfig {
            supervisor: Some(ModelSlotConfig {
                provider: ProviderKind::Mock,
                model: "deepseek-chat".into(),
                base_url: None,
                api_key_env: None,
                api_key: Some(raw_api_key.into()),
                max_rpm: 60,
            }),
            ..Default::default()
        };

        let e1 = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        e1.attach_runtime_config(make_base_cfg(), Some("base.toml".into()));
        assert!(!e1.load_overrides_file(&ov_path));

        e1.hot_update_model_tier(ModelTierHotUpdateRequest {
            tier: "supervisor".into(),
            provider: ProviderKind::Mock,
            model: "gemini-2.5-pro".into(),
            base_url: None,
            api_key: None,
            max_rpm: Some(45),
            fallbacks: None,
            persist_to_toml: false,
        })
        .unwrap();
        assert!(ov_path.exists());
        let on_disk = std::fs::read_to_string(&ov_path).unwrap();
        assert!(on_disk.contains("gemini-2.5-pro"));
        assert!(!on_disk.contains(raw_api_key));

        // Simulate kernel restart: fresh engine reloads overrides automatically.
        let e2 = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        e2.attach_runtime_config(make_base_cfg(), Some("base.toml".into()));
        assert!(e2.load_overrides_file(&ov_path));
        assert_eq!(e2.overview().supervisor_model, "gemini-2.5-pro");

        assert!(e2.clear_overrides());
        assert!(!ov_path.exists());
    }

    #[tokio::test]
    async fn phase15_paused_quota_releases_leases_and_auto_resumes() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let (tx, mut rx) = mpsc::unbounded_channel();
        engine.register_node(
            "node-q".into(),
            "Quota Node".into(),
            NodeCapabilities {
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 16384,
                gpu_count: 0,
                runtimes: vec![RuntimeKind::Mock],
                labels: BTreeMap::new(),
            },
            NodeMetrics {
                gpu_usage_pct: None,
                cpu_usage_pct: 5.0,
                free_memory_mb: 8192,
                active_processes: 0,
                max_processes: 4,
            },
            tx,
        );

        let graph = TaskGraph::new(
            "quota-hibernation-test",
            vec![TaskUnit {
                id: "q-task".into(),
                name: "Quota Task".into(),
                description: "Hibernates on quota exhaustion and auto-resumes".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "echo ok".into(),
                },
                resource_claims: vec![aimp_proto::ResourceClaim {
                    kind: aimp_proto::ResourceKind::FilePath,
                    key: "repo/src/main.rs".into(),
                    mode: aimp_proto::LockMode::Exclusive,
                    ttl_secs: 120,
                }],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        let pid = engine.submit_graph(graph).unwrap()[0].process_id;
        let _ = rx.try_recv().unwrap();
        assert_eq!(engine.leases().active_leases().len(), 1);

        // Node reports PausedQuota with an already-expired cooldown (1s in the past)
        engine
            .handle_process_update_with_patch_and_resume(
                "node-q",
                pid,
                ProcessState::PausedQuota,
                None,
                None,
                None,
                Some("HTTP 402 Insufficient Balance".into()),
                None,
                Some(Utc::now() - chrono::Duration::seconds(1)),
            )
            .await;

        let procs = engine.graph_processes(gid);
        assert_eq!(procs[0].state, ProcessState::PausedQuota);
        assert!(procs[0].resume_after.is_some());
        assert_eq!(engine.overview().paused_quota_processes, 1);
        // Leases MUST be released immediately upon entering PausedQuota!
        assert!(engine.leases().active_leases().is_empty());

        // Background auto-resurrection wakes expired PausedQuota and re-dispatches to node!
        let resumed = engine.try_auto_resume_paused_quota(false).await;
        assert_eq!(resumed, 1);
        let procs_after = engine.graph_processes(gid);
        assert_eq!(procs_after[0].state, ProcessState::Scheduled);
        assert!(procs_after[0].resume_after.is_none());
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn phase17_model_presets_fallbacks_and_test_chat_work() {
        let dir = tempfile::tempdir().unwrap();
        let toml_path = dir.path().join("aimp.test.toml");
        std::fs::write(&toml_path, aimp_model::EXAMPLE_CONFIG_TOML).unwrap();

        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let base_cfg = AimpConfig::load_file(&toml_path).unwrap();
        engine.attach_runtime_config(base_cfg, Some(toml_path.display().to_string()));

        assert!(engine.model_presets().len() >= 6);

        // Regression: OpenaiCompat must serialize as "openai_compat" (not "openaicompat") so Web saves never hit HTTP 422.
        let initial_weak = engine
            .runtime_config_view()
            .models
            .into_iter()
            .find(|m| m.tier == "weak")
            .unwrap();
        assert_eq!(initial_weak.provider, "openai_compat");
        let roundtrip: ModelTierHotUpdateRequest = serde_json::from_value(serde_json::json!({
            "tier": "weak",
            "provider": initial_weak.provider,
            "model": initial_weak.model,
        }))
        .unwrap();
        assert_eq!(roundtrip.provider, ProviderKind::OpenaiCompat);

        let updated = engine
            .hot_update_model_tier(ModelTierHotUpdateRequest {
                tier: "weak".into(),
                provider: ProviderKind::Mock,
                model: "mock-primary-weak".into(),
                base_url: None,
                api_key: None,
                max_rpm: Some(90),
                fallbacks: Some(vec![FallbackSlotInput {
                    provider: ProviderKind::Mock,
                    model: "mock-fallback-ollama".into(),
                    base_url: Some("http://127.0.0.1:11434/v1".into()),
                    api_key: None,
                    max_rpm: Some(120),
                }]),
                persist_to_toml: true,
            })
            .unwrap();
        let weak_view = updated.models.iter().find(|m| m.tier == "weak").unwrap();
        assert_eq!(weak_view.model, "mock-primary-weak");
        assert_eq!(weak_view.fallbacks.len(), 1);
        assert_eq!(weak_view.fallbacks[0].model, "mock-fallback-ollama");

        // Persisted TOML round-trips cleanly with fallback intact!
        let reloaded = AimpConfig::load_file(&toml_path).unwrap();
        assert_eq!(reloaded.models.weak.unwrap().model, "mock-primary-weak");
        assert_eq!(reloaded.models.weak_fallbacks.len(), 1);

        // Smoke-test chat against Mock tier succeeds cleanly!
        let chat = engine
            .test_model_chat(ModelTestChatRequest {
                tier: "weak".into(),
                prompt: Some("Say hello".into()),
            })
            .await;
        assert!(chat.ok);
        assert!(chat.reply_preview.unwrap().contains("mock-primary-weak"));
    }
}
