export interface ArtifactFileEntry {
  path: string;
  size_bytes: number;
  sha256: string;
  content_type: string;
  is_binary: boolean;
  uri?: string | null;
}

export interface Checkpoint {
  task_id: string;
  attempt: number;
  step_index: number;
  summary: string;
  worktree_branch?: string | null;
  completed_actions?: string[];
  timestamp?: string;
  saved_at?: string;
}

interface WorkspaceSnapshot {
  files: number;
  bytes: number;
}

export interface ProcessRecord {
  workspace?: {
    project: string;
    generation: number;
    head: WorkspaceSnapshot | null;
    checkpoint: WorkspaceSnapshot | null;
  } | null;
  process_id: string;
  graph_id: string;
  task_id: string;
  node_id?: string | null;
  container_id?: string | null;
  state: string;
  active_tier: string;
  attempt: number;
  checkpoint?: Checkpoint | null;
  output?: string | null;
  artifact_uri?: string | null;
  html_artifact_uri?: string | null;
  artifact_bundle_uri?: string | null;
  artifact_files?: ArtifactFileEntry[];
  output_bytes?: number | null;
  error?: string | null;
  resume_after?: string | null;
  created_at: string;
  updated_at: string;
}

export interface TaskUnitSummary {
  id: string;
  name: string;
  description: string;
  depends_on: string[];
  model_tier: string;
  worker_kind: string;
  runtime_kind: string;
  has_worktree: boolean;
  lock_paths: string[];
}

export interface GraphSummary {
  owner_id?: string | null;
  graph_id: string;
  title: string;
  created_at: string;
  autonomy: string;
  archived: boolean;
  deliverable_dir?: string | null;
  total_units: number;
  completed_units: number;
  units: TaskUnitSummary[];
  processes: ProcessRecord[];
}

export interface NodeInfo {
  worker_version?: string;
  managed?: boolean;
  maintenance?: boolean;
  node_id: string;
  name: string;
  capabilities: {
    os: string;
    arch: string;
    cpu_cores: number;
    memory_mb: number;
    gpu_count: number;
    runtimes: string[];
    supports_worker_limits?: boolean;
    supports_workspace_sync?: boolean;
    worker_models?: Record<string, string[]> | null;
    labels?: Record<string, string>;
  };
  metrics: {
    gpu_usage_pct?: number | null;
    cpu_usage_pct: number;
    free_memory_mb: number;
    active_processes: number;
    max_processes: number;
  };
  last_heartbeat: string;
  online: boolean;
}

export interface AccountQuota {
  user_id: string;
  group_id?: string | null;
  access?: {
    nodes: string[] | null;
    runtimes: string[] | null;
    tiers: string[] | null;
    models: string[] | null;
    docker_images: string[] | null;
    wsl_distros: string[] | null;
    external_workspaces: boolean;
    sync_workspaces?: boolean;
  };
  limits: {
    max_concurrent: number | null;
    monthly_tokens: number | null;
    monthly_cost_usd: number | null;
    max_output_bytes: number | null;
    priority?: number;
    reserved_slots?: number | null;
    reserved_docker_cpu_millis?: number | null;
    reserved_docker_memory_mb?: number | null;
    max_storage_bytes?: number | null;
    worker?: {
      docker_cpu_millis: number | null;
      docker_memory_mb: number | null;
      docker_gpus: number | null;
      max_rpm: number | null;
      max_task_output_bytes: number | null;
    };
  };
  docker_reserved?: { cpu_millis: number; memory_mb: number; gpus: number };
  worker_calls_last_minute?: number;
  active: number;
  queued: number;
  month_utc: string;
  tokens: number;
  estimated_cost_usd: number;
  output_bytes: number;
  priority?: number;
  reserved_slots?: number;
  reserved_docker_cpu_millis?: number;
  reserved_docker_memory_mb?: number;
  storage_namespace?: string;
  deliverable_bytes?: number;
  workspace_snapshot_bytes?: number;
  storage_used_bytes?: number;
  storage_limit_bytes?: number | null;
  blocked_by: string | null;
  enabled: boolean;
  can_execute: boolean;
}

export interface GroupTemplate {
  allow_execution: boolean;
  access: NonNullable<AccountQuota['access']>;
  limits: AccountQuota['limits'];
}

export interface PermissionGroup {
  id: string;
  name: string;
  description: string;
  template: GroupTemplate;
  members: string[];
  member_count: number;
}

export interface GroupsDirectory {
  revision: string;
  groups: PermissionGroup[];
  members_by_group: Record<string, string[]>;
  builtin_presets: Array<{
    id: string;
    name: string;
    description: string;
    template: GroupTemplate;
  }>;
}

export interface UserStorageUsage {
  user_id: string;
  storage_namespace: string;
  deliverable_bytes: number;
  workspace_snapshot_bytes: number;
  total_bytes: number;
  limit_bytes: number | null;
  usage_pct: number | null;
  artifact_objects: number;
  workspace_snapshots: number;
  blocked: boolean;
}

export interface UserStoragePurgeReport {
  user_id: string;
  scope: string;
  deleted_objects: number;
  failed_objects: number;
  reclaimed_bytes: number;
  remaining_bytes: number;
}

export interface AuditCategoryCounts {
  permissions: number;
  nodes: number;
  resources: number;
  storage: number;
  tasks: number;
}

export interface UserResourceConsumption {
  monthly_tokens?: number | null;
  monthly_cost_usd?: number | null;
  max_concurrent?: number | null;
  docker_allocated: { cpu_millis: number; memory_mb: number; gpus: number };
  nodes_in_use: number;
  completed_tasks: number;
  failed_tasks: number;
  killed_tasks: number;
  waiting_approval: number;
  paused_quota: number;
  deliverable_bytes: number;
  workspace_snapshot_bytes: number;
  user_id: string;
  group_id: string | null;
  enabled: boolean;
  priority: number;
  reserved_slots: number;
  active_processes: number;
  queued_processes: number;
  month_utc: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  estimated_cost_usd: number;
  model_calls: number;
  storage_used_bytes: number;
  storage_limit_bytes: number | null;
  blocked_by: string | null;
}

export interface AuditCenterSummary {
  audit_verified: boolean;
  audit_pending: boolean;
  total_events: number;
  counts: AuditCategoryCounts;
  recent_permission_changes: AuditRecord[];
  recent_node_operations: AuditRecord[];
  recent_storage_events: AuditRecord[];
  resource_consumption: UserResourceConsumption[];
}

export interface DeployWizardPreset {
  id: string;
  title: string;
  subtitle: string;
  os_hint: string;
  default_node_name: string;
  default_runtimes: string[];
  default_labels: Record<string, string>;
  default_scale: number;
  default_max_processes: number;
  default_gpu_count: number;
}

export interface DeployWizardBundle {
  profile: string;
  summary: string;
  kernel_web_url: string;
  kernel_ws_url: string;
  files: Array<{
    filename: string;
    language: string;
    description: string;
    content: string;
  }>;
  commands: Array<{
    title: string;
    os: string;
    shell: string;
    command: string;
  }>;
  checklist: string[];
}

export interface OrphanedObjectInfo {
  prunable: boolean;
  key: string;
  uri: string;
  size_bytes: number;
  owner_id: string;
  category: string;
}

export interface MissingReferenceInfo {
  process_id: string;
  graph_id: string;
  task_id: string;
  owner_id: string;
  kind: string;
  key: string;
  uri: string;
}

export interface UserStorageDrift {
  user_id: string;
  storage_namespace: string;
  tracked_bytes: number;
  physical_bytes: number;
  drift_bytes: number;
  orphaned_count: number;
  orphaned_bytes: number;
  missing_count: number;
}

export interface StorageReconcileReport {
  scan_id: string;
  failed_deletions: number;
  scanned_at: string;
  backend: string;
  scanned_objects: number;
  scanned_bytes: number;
  tracked_objects: number;
  tracked_bytes: number;
  orphaned_objects: OrphanedObjectInfo[];
  missing_references: MissingReferenceInfo[];
  user_drifts: UserStorageDrift[];
  pruned_objects: number;
  reclaimed_bytes: number;
  healthy: boolean;
}

export interface ControlPlaneBackupInfo {
  encrypted: boolean;
  automatic: boolean;
  readable: boolean;
  backup_id: string;
  filename: string;
  created_at: string;
  label?: string | null;
  size_bytes: number;
  sha256: string;
  audit_records: number;
  graphs_total: number;
  processes_total: number;
  oss_uri?: string | null;
  local_path: string;
}

export interface ControlPlaneBackupVerifyReport {
  ok: boolean;
  filename: string;
  sha256: string;
  sqlite_integrity: string;
  audit_verified: boolean;
  audit_records: number;
  verified_entries: number;
  errors: string[];
}

export interface MonitorAlert {
  id: string;
  severity: 'critical' | 'warning' | 'info' | string;
  category: string;
  title: string;
  detail: string;
  target_route: string;
  subject?: string | null;
}

export interface MachineMonitorCard {
  name: string;
  source: string;
  mode: string;
  status: 'online' | 'maintenance' | 'offline' | 'disabled' | string;
  online_sessions: number;
  os: string;
  arch: string;
  cpu_cores: number;
  cpu_usage_pct: number | null;
  total_memory_mb: number;
  free_memory_mb: number;
  memory_used_pct: number | null;
  gpu_count: number;
  gpu_usage_pct: number | null;
  active_processes: number;
  max_processes: number;
  last_heartbeat?: string | null;
  runtimes: string[];
  labels: Record<string, string>;
}

export interface ClusterMonitorSummary {
  generated_at: string;
  health: 'healthy' | 'degraded' | 'critical' | string;
  ws_port?: number | null;
  ws_separated: boolean;
  storage_backend: string;
  db_size_bytes: number;
  total_nodes: number;
  online_nodes: number;
  maintenance_nodes: number;
  offline_nodes: number;
  disabled_nodes: number;
  total_slots: number;
  used_slots: number;
  total_cpu_cores: number;
  total_memory_mb: number;
  total_gpus: number;
  paused_quota_processes: number;
  pending_approvals: number;
  detached_approvals: number;
  audit_verified: boolean;
  audit_pending: boolean;
  machines: MachineMonitorCard[];
  user_resources: UserResourceConsumption[];
  alerts: MonitorAlert[];
  last_reconcile?: {
    healthy: boolean;
    scanned_at: string;
    scanned_objects: number;
    orphaned_count: number;
    missing_count: number;
  } | null;
  latest_backup?: ControlPlaneBackupInfo | null;
}

export interface ClusterOverview {
  account_quotas?: AccountQuota[];
  persistence: string;
  storage_backend: string;
  db_size_bytes: number;
  supervisor_model: string;
  supervisor_llm_active: boolean;
  nodes_online: number;
  graphs_total: number;
  processes_total: number;
  processes_by_state: Record<string, number>;
  paused_quota_processes?: number;
  active_leases: number;
  pending_approvals: number;
  total_tokens: number;
  total_estimated_cost_usd: number;
  audit_records: number;
  audit_verified: boolean;
  audit_head_hash: string;
  ws_port?: number | null;
  ws_separated?: boolean;
}

export interface PendingHumanApproval {
  detached?: boolean;
  request_id: string;
  graph_id: string;
  task_id: string;
  process_id: string;
  node_id: string;
  worker_model: string;
  action_kind: string;
  payload: string;
  diff_preview?: string | null;
  reason: string;
  created_at: string;
}

export interface CostSummary {
  total_calls: number;
  total_prompt_tokens: number;
  total_completion_tokens: number;
  total_tokens: number;
  total_estimated_cost_usd: number;
  by_model: Array<{
    provider: string;
    model: string;
    calls: number;
    prompt_tokens: number;
    completion_tokens: number;
    avg_latency_ms: number;
    estimated_cost_usd: number;
  }>;
}

export interface AuditRecord {
  seq: number;
  timestamp: string;
  graph_id?: string | null;
  task_id?: string | null;
  actor: string;
  event: Record<string, unknown>;
  prev_hash: string;
  entry_hash: string;
}

export interface LiveLogEntry {
  timestamp: string;
  process_id?: string | null;
  task_id?: string | null;
  stream: string;
  line: string;
}

export interface ProviderBalanceInfo {
  provider_label: string;
  endpoint: string;
  status: string;
  currency?: string | null;
  total_balance?: number | null;
  granted_balance?: number | null;
  topped_up_balance?: number | null;
  models: string[];
  detail: string;
  latency_ms?: number | null;
}

export interface MaskedModelSlotView {
  tier: string;
  provider: string;
  model: string;
  base_url?: string | null;
  api_key_env?: string | null;
  key_configured: boolean;
  key_masked?: string | null;
  max_rpm: number;
  fallbacks?: MaskedModelSlotView[];
}

export interface ModelProviderPreset {
  id: string;
  label: string;
  provider: string;
  default_base_url?: string | null;
  api_key_env?: string | null;
  recommended_models: string[];
  notes: string;
}

export interface MaskedStorageConfigView {
  backend: 'local' | 'oss' | 'hybrid';
  active_label: string;
  local_dir: string;
  inline_preview_chars: number;
  endpoint?: string | null;
  bucket?: string | null;
  region?: string | null;
  prefix: string;
  auth_scheme?: string | null;
  path_style: boolean;
  public_base_url?: string | null;
  credentials_configured: boolean;
  access_key_masked?: string | null;
}

export interface RuntimeConfigView {
  config_source: string;
  supervisor_model: string;
  supervisor_llm_active: boolean;
  models: MaskedModelSlotView[];
  storage: MaskedStorageConfigView;
}

export interface AssetItem {
  process_id: string;
  graph_id: string;
  graph_title: string;
  version_family: string;
  version_tag: string;
  task_id: string;
  task_name: string;
  state: string;
  artifact_uri?: string | null;
  html_artifact_uri?: string | null;
  artifact_bundle_uri?: string | null;
  file_count?: number;
  file_extensions?: string[];
  artifact_files?: ArtifactFileEntry[];
  output_bytes?: number | null;
  has_html: boolean;
  preview: string;
  updated_at: string;
}

export interface AuthStatus {
  protected: boolean;
  authenticated: boolean;
  role?: 'admin' | 'read_only' | 'supervisor' | null;
  user_id?: string | null;
  can_execute: boolean;
  can_write: boolean;
  readonly_token_enabled: boolean;
  ws_port?: number | null;
  ws_separated?: boolean;
}

export interface ModelProbeResult {
  tier: string;
  provider: string;
  model: string;
  endpoint: string;
  ok: boolean;
  status_code?: number | null;
  latency_ms: number;
  detail: string;
}

export interface ModelTestChatResponse {
  ok: boolean;
  tier: string;
  provider: string;
  model: string;
  latency_ms: number;
  reply_preview?: string | null;
  prompt_tokens: number;
  completion_tokens: number;
  error?: string | null;
}

export interface ScheduledJob {
  id: string;
  name: string;
  goal: string;
  interval_minutes: number;
  max_squads: number;
  autonomy: string;
  enabled: boolean;
  last_run_at?: string | null;
  next_run_at: string;
  last_graph_id?: string | null;
  run_count: number;
}

export interface NotificationConfigView {
  enabled: boolean;
  provider: string;
  webhook_configured: boolean;
  webhook_masked?: string | null;
  notify_on_complete: boolean;
  notify_on_failure: boolean;
  notify_on_approval: boolean;
  notify_on_low_balance: boolean;
  notify_on_node_offline: boolean;
}

export interface DoctorReport {
  ok: boolean;
  generated_at: string;
  checks: Array<{
    category: string;
    name: string;
    status: 'pass' | 'warn' | 'fail';
    latency_ms?: number | null;
    detail: string;
  }>;
}

export interface RuntimeBenchReport {
  runtime: string;
  concurrency: number;
  iterations: number;
  passed: number;
  failed: number;
  total_elapsed_ms: number;
  p50_ms: number;
  p95_ms: number;
  throughput_per_sec: number;
  isolation_verified: boolean;
  samples: Array<{
    index: number;
    ok: boolean;
    elapsed_ms: number;
    detail: string;
  }>;
}
