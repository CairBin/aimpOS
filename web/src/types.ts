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

export interface ProcessRecord {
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
  node_id: string;
  name: string;
  capabilities: {
    os: string;
    arch: string;
    cpu_cores: number;
    memory_mb: number;
    gpu_count: number;
    runtimes: string[];
    labels?: Record<string, string>;
  };
  metrics: {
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
  limits: {
    max_concurrent: number | null;
    monthly_tokens: number | null;
    monthly_cost_usd: number | null;
    max_output_bytes: number | null;
  };
  active: number;
  queued: number;
  month_utc: string;
  tokens: number;
  estimated_cost_usd: number;
  output_bytes: number;
  blocked_by: string | null;
  enabled: boolean;
  can_execute: boolean;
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
}

export interface PendingHumanApproval {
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
