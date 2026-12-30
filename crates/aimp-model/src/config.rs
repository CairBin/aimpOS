use crate::provider::{
    AnthropicProvider, GeminiProvider, LlmProvider, MockLlmProvider, OpenAiCompatProvider,
};
use crate::router::{ModelRouter, TierEndpoint};
use aimp_proto::{ModelTier, RuntimeKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;

pub const EXAMPLE_CONFIG_TOML: &str = r#"# AIMP (All In My Power) Configuration
# Copy to `aimp.toml` (ignored by git) and fill in API keys or export env vars.

[kernel]
bind = "127.0.0.1:7070"
db = "aimp-state.db"
audit = "aimp-audit.jsonl"
# Optional Bearer Token protecting /api/v1/* and /ws/node for multi-machine deployments:
# auth_token_env = "AIMP_AUTH_TOKEN"
# auth_token = ""

# Optional dedicated node credential for /ws/node only.
# node_token_env = "AIMP_NODE_TOKEN"
# For named nodes use individual credentials instead of the shared option above.
# node_tokens = { win-main = "AIMP_NODE_WIN", mac = "AIMP_NODE_MAC", docker-worker = "AIMP_NODE_LINUX", win-wsl = "AIMP_NODE_WSL" }
# Opt in to receiving specific primary model credentials on named nodes only.
# node_model_tiers = { win-main = ["weak"], mac = ["medium", "strong"] }
# Disconnect silent workers after 10 to 3600 seconds, default 30.
heartbeat_timeout_secs = 30
# One external supervisor per account. Use distinct random secrets in the Kernel environment.
# [[kernel.supervisors]]
# id = "gemini-win"
# token_env = "AIMP_SUP_GEMINI"
# allow_execution = false  # true grants trusted code execution on workers
# Nested limits.worker applies across this account's workers. Supply cpus and memory_mb for Docker.
# limits = { max_concurrent = 2, monthly_tokens = 5000000, monthly_cost_usd = 15.0, max_output_bytes = 1073741824, worker = { docker_cpu_millis = 2000, docker_memory_mb = 4096, docker_gpus = 0, max_rpm = 30, max_task_output_bytes = 8388608 } }
# Optional. Skip nodes when using a shared node credential.
# access = { nodes = ["win-main", "mac"], runtimes = ["host_process"], tiers = ["weak"], models = ["deepseek-chat"] }
# [[kernel.supervisors]]
# id = "codex-mac"
# token_env = "AIMP_SUP_CODEX"

[supervisor]
# Provider options: "gemini" | "openai_compat" | "anthropic" | "mock"
provider = "gemini"
model = "gemini-2.5-pro"
api_key_env = "GEMINI_API_KEY"
# base_url = "https://generativelanguage.googleapis.com/v1beta"
# api_key = ""   # Optional inline override (prefer setting api_key_env!)

[models.weak]
# OpenAI-compatible works with OpenAI, DeepSeek, OpenRouter, Ollama, vLLM, SiliconFlow, etc.
provider = "openai_compat"
model = "gpt-4o-mini"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
max_rpm = 120

[models.medium]
provider = "anthropic"
model = "claude-3-7-sonnet-latest"
api_key_env = "ANTHROPIC_API_KEY"
max_rpm = 60

[models.strong]
provider = "gemini"
model = "gemini-2.5-pro"
api_key_env = "GEMINI_API_KEY"
max_rpm = 30

[node]
workspace_root = "aimp-workspaces"
name = "local-node-1"
kernel_ws_url = "ws://127.0.0.1:7070/ws/node"
runtimes = ["host_process", "docker", "wsl", "mock"]
max_processes = 8
# Number of GPUs available to this worker for Docker scheduling.
gpu_count = 0

[storage]
# Control-plane SQLite stores only lightweight metadata + <=240-char preview;
# full deliverables (.md / .html) offload to Object Storage: "local" | "oss" | "hybrid"
# - "local":  Local dir or mounted NAS SMB share (e.g. "Z:/aimp-deliverables")
# - "oss":    Aliyun OSS / NAS MinIO / Garage / S3 / Cloudflare R2 / Tencent COS
# - "hybrid": Dual-write mirror to BOTH OSS + local/NAS SMB, with automatic failover on read/write!
backend = "local"
local_dir = "deliverables"
inline_preview_chars = 240
# Uncomment below for Aliyun OSS or LAN NAS MinIO (use backend = "oss" or "hybrid"):
# backend = "hybrid"
# local_dir = "Z:/aimp-deliverables"
# endpoint = "http://192.168.1.100:9000"   # or "https://oss-cn-hangzhou.aliyuncs.com"
# bucket = "aimp-artifacts"
# region = "us-east-1"                     # or "cn-hangzhou" for Aliyun OSS
# prefix = "aimp/deliverables"
# access_key_id_env = "AIMP_OSS_ACCESS_KEY_ID"
# access_key_secret_env = "AIMP_OSS_ACCESS_KEY_SECRET"
# auth_scheme = "auto"   # "auto" | "oss_v4" | "s3_v4"
# path_style = true      # true for LAN MinIO / Garage; false for Aliyun OSS virtual-hosted
# public_base_url = ""   # optional CDN / custom domain base URL
"#;

/// Masks a sensitive secret for display/diagnostics without revealing raw credentials.
/// Never returns more than 4 leading chars + 2 trailing chars.
pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "***".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars[chars.len().saturating_sub(2)..].iter().collect();
    format!("{head}***{tail}")
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse TOML config: {0}")]
    Toml(#[from] toml::de::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[serde(alias = "openaicompat")]
    OpenaiCompat,
    Anthropic,
    Gemini,
    Mock,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiCompat => "openai_compat",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Mock => "mock",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSlotConfig {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_rpm")]
    pub max_rpm: usize,
}

fn default_rpm() -> usize {
    60
}

impl ModelSlotConfig {
    /// This is the only credential eligible for opt-in forwarding to remote workers.
    pub fn explicit_api_key(&self) -> Option<String> {
        if let Some(inline) = &self.api_key {
            let trimmed = inline.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(env_name) = &self.api_key_env {
            if let Ok(val) = std::env::var(env_name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    /// Implicit vendor credentials are only valid at that vendor's default endpoint.
    pub fn resolve_api_key(&self) -> Option<String> {
        let explicit = self.explicit_api_key();
        if explicit.is_some() || self.api_key_env.is_some() {
            return explicit;
        }
        let (env_name, default_url) = match self.provider {
            ProviderKind::OpenaiCompat => ("OPENAI_API_KEY", "https://api.openai.com/v1"),
            ProviderKind::Anthropic => ("ANTHROPIC_API_KEY", "https://api.anthropic.com"),
            ProviderKind::Gemini => ("GEMINI_API_KEY", "https://generativelanguage.googleapis.com/v1beta"),
            ProviderKind::Mock => return None,
        };
        if self.base_url.as_deref().is_some_and(|url| url.trim_end_matches('/') != default_url) {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    /// Preserve local same-endpoint inheritance without borrowing keys across providers.
    pub fn local_api_key(&self, supervisor: Option<&Self>) -> Option<String> {
        self.resolve_api_key().or_else(|| {
            supervisor
                .filter(|s| self.api_key_env.is_none() && s.provider == self.provider && s.base_url == self.base_url)
                .and_then(Self::resolve_api_key)
        })
    }

    pub fn build_provider(&self) -> Option<Arc<dyn LlmProvider>> {
        self.build_local_provider(None)
    }

    pub fn build_local_provider(&self, supervisor: Option<&Self>) -> Option<Arc<dyn LlmProvider>> {
        let resolve_key = || self.local_api_key(supervisor);
        match self.provider {
            ProviderKind::Mock => Some(Arc::new(MockLlmProvider::new("mock-config", |req| {
                Ok(format!(
                    "[mock:{:?}:{}] completed prompt ({} msgs)",
                    req.tier,
                    req.model,
                    req.messages.len()
                ))
            }))),
            ProviderKind::OpenaiCompat => {
                let key = resolve_key()?;
                let base = self
                    .base_url
                    .as_deref()
                    .unwrap_or("https://api.openai.com/v1");
                Some(Arc::new(OpenAiCompatProvider::new(
                    "openai_compat",
                    base,
                    key,
                )))
            }
            ProviderKind::Anthropic => {
                let key = resolve_key()?;
                let p = match &self.base_url {
                    Some(url) => AnthropicProvider::with_base_url(url, key),
                    None => AnthropicProvider::new(key),
                };
                Some(Arc::new(p))
            }
            ProviderKind::Gemini => {
                let key = resolve_key()?;
                let p = match &self.base_url {
                    Some(url) => GeminiProvider::with_base_url(url, key),
                    None => GeminiProvider::new(key),
                };
                Some(Arc::new(p))
            }
        }
    }
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// Admission limits per external identity. Omitted fields are unlimited.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SupervisorLimits {
    #[serde(skip_serializing_if = "aimp_proto::WorkerLimits::is_default")]
    pub worker: aimp_proto::WorkerLimits,
    pub max_concurrent: Option<usize>,
    pub monthly_tokens: Option<u64>,
    pub monthly_cost_usd: Option<f64>,
    pub max_output_bytes: Option<u64>,
    /// Scheduling priority in range -100..=100 (higher runs first; equal priority uses fair-share round-robin).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    /// Guaranteed minimum cluster process slots reserved for this user when enabled and within budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_slots: Option<usize>,
    /// Optional guaranteed Docker CPU millicores reserved for this user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_docker_cpu_millis: Option<u64>,
    /// Optional guaranteed Docker RAM (MB) reserved for this user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_docker_memory_mb: Option<u64>,
    /// Hard NAS / Object Storage capacity cap (deliverables + workspace sync snapshots) in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_storage_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorAccount {
    pub id: String,
    pub token_env: String,
    #[serde(default)]
    pub allow_execution: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "SupervisorLimits::is_unlimited")]
    pub limits: SupervisorLimits,
    #[serde(default, skip_serializing_if = "aimp_proto::WorkerAccess::is_default")]
    pub access: aimp_proto::WorkerAccess,
}

impl SupervisorLimits {
    fn is_unlimited(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelSection {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supervisors: Vec<SupervisorAccount>,
    #[serde(default)]
    pub node_token_env: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_tokens: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_model_tiers: BTreeMap<String, Vec<ModelTier>>,
    #[serde(default = "default_heartbeat_timeout")]
    pub heartbeat_timeout_secs: u64,
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Optional dedicated listen address for WebSockets (`/ws/node` and `/ws/logs`),
    /// separating Web Console/REST API port (`bind`) from WS port (e.g. `"0.0.0.0:7071"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_bind: Option<String>,
    #[serde(default = "default_db")]
    pub db: String,
    #[serde(default = "default_audit")]
    pub audit: String,
    #[serde(default)]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub auth_token_env: Option<String>,
    /// Friendly alias for `auth_token` used as the Web Console Admin Login Password.
    #[serde(default)]
    pub admin_password: Option<String>,
    #[serde(default)]
    pub admin_password_env: Option<String>,
    #[serde(default)]
    pub readonly_token: Option<String>,
    #[serde(default)]
    pub readonly_token_env: Option<String>,
}

fn resolve_optional_secret(
    inline: Option<&str>,
    env_name: Option<&str>,
    default_env: &str,
) -> Option<String> {
    if let Some(v) = inline {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(name) = env_name {
        if let Ok(v) = std::env::var(name) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if let Ok(v) = std::env::var(default_env) {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

impl KernelSection {
    /// Resolves optional dedicated WebSocket listener address (`AIMP_WS_BIND` env overrides `ws_bind`).
    pub fn resolve_ws_bind(&self) -> Option<String> {
        if let Ok(v) = std::env::var("AIMP_WS_BIND") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        self.ws_bind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    /// Resolves the Admin Password / Bearer Token (checks `admin_password`, `AIMP_ADMIN_PASSWORD`,
    /// `auth_token`, and `AIMP_AUTH_TOKEN` in priority order).
    pub fn resolve_auth_token(&self) -> Option<String> {
        resolve_optional_secret(
            self.admin_password.as_deref(),
            self.admin_password_env.as_deref(),
            "AIMP_ADMIN_PASSWORD",
        )
        .or_else(|| {
            resolve_optional_secret(
                self.auth_token.as_deref(),
                self.auth_token_env.as_deref(),
                "AIMP_AUTH_TOKEN",
            )
        })
    }

    pub fn resolve_readonly_token(&self) -> Option<String> {
        resolve_optional_secret(
            self.readonly_token.as_deref(),
            self.readonly_token_env.as_deref(),
            "AIMP_READONLY_TOKEN",
        )
    }
}

fn default_bind() -> String {
    "127.0.0.1:7070".to_string()
}
fn default_db() -> String {
    "aimp-state.db".to_string()
}
fn default_audit() -> String {
    "aimp-audit.jsonl".to_string()
}

fn default_heartbeat_timeout() -> u64 {
    30
}

impl Default for KernelSection {
    fn default() -> Self {
        Self {
            supervisors: vec![],
            node_token_env: None,
            node_tokens: BTreeMap::new(),
            node_model_tiers: BTreeMap::new(),
            heartbeat_timeout_secs: default_heartbeat_timeout(),
            bind: default_bind(),
            ws_bind: None,
            db: default_db(),
            audit: default_audit(),
            auth_token: None,
            auth_token_env: None,
            admin_password: None,
            admin_password_env: None,
            readonly_token: None,
            readonly_token_env: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelsSection {
    #[serde(default)]
    pub weak: Option<ModelSlotConfig>,
    #[serde(default)]
    pub weak_fallbacks: Vec<ModelSlotConfig>,
    #[serde(default)]
    pub medium: Option<ModelSlotConfig>,
    #[serde(default)]
    pub medium_fallbacks: Vec<ModelSlotConfig>,
    #[serde(default)]
    pub strong: Option<ModelSlotConfig>,
    #[serde(default)]
    pub strong_fallbacks: Vec<ModelSlotConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSection {
    #[serde(default)]
    pub gpu_count: u32,
    #[serde(default = "default_workspace_root")]
    pub workspace_root: std::path::PathBuf,
    #[serde(default = "default_node_name")]
    pub name: String,
    #[serde(default = "default_ws_url")]
    pub kernel_ws_url: String,
    #[serde(default = "default_runtimes")]
    pub runtimes: Vec<RuntimeKind>,
    #[serde(default = "default_max_procs")]
    pub max_processes: u32,
    #[serde(default)]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub auth_token_env: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl NodeSection {
    pub fn resolve_auth_token(&self) -> Option<String> {
        resolve_optional_secret(
            self.auth_token.as_deref(),
            self.auth_token_env.as_deref(),
            "AIMP_AUTH_TOKEN",
        )
    }
}

fn default_workspace_root() -> std::path::PathBuf {
    "aimp-workspaces".into()
}

fn default_node_name() -> String {
    "local-node-1".to_string()
}
fn default_ws_url() -> String {
    "ws://127.0.0.1:7070/ws/node".to_string()
}
fn default_runtimes() -> Vec<RuntimeKind> {
    vec![RuntimeKind::HostProcess, RuntimeKind::Mock]
}
fn default_max_procs() -> u32 {
    8
}

impl Default for NodeSection {
    fn default() -> Self {
        Self {
            name: default_node_name(),
            gpu_count: 0,
            workspace_root: default_workspace_root(),
            kernel_ws_url: default_ws_url(),
            runtimes: default_runtimes(),
            max_processes: default_max_procs(),
            auth_token: None,
            auth_token_env: None,
            labels: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationProviderKind {
    #[default]
    Generic,
    Feishu,
    Dingtalk,
    Wecom,
    Discord,
    Telegram,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationSection {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub provider: NotificationProviderKind,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub webhook_url_env: Option<String>,
    #[serde(default = "default_notif_true")]
    pub notify_on_complete: bool,
    #[serde(default = "default_notif_true")]
    pub notify_on_failure: bool,
    #[serde(default = "default_notif_true")]
    pub notify_on_approval: bool,
    #[serde(default = "default_notif_true")]
    pub notify_on_low_balance: bool,
    #[serde(default)]
    pub notify_on_node_offline: bool,
}

fn default_notif_true() -> bool {
    true
}

impl Default for NotificationSection {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: NotificationProviderKind::Generic,
            webhook_url: None,
            webhook_url_env: None,
            notify_on_complete: true,
            notify_on_failure: true,
            notify_on_approval: true,
            notify_on_low_balance: true,
            notify_on_node_offline: false,
        }
    }
}

impl NotificationSection {
    pub fn resolve_webhook_url(&self) -> Option<String> {
        resolve_optional_secret(
            self.webhook_url.as_deref(),
            self.webhook_url_env.as_deref(),
            "AIMP_WEBHOOK_URL",
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackendKind {
    #[default]
    Local,
    Oss,
    /// Dual-write mirror to BOTH primary OSS (MinIO/Aliyun/S3) and local/NAS SMB directory,
    /// with automatic read/write failover if either side is temporarily unreachable.
    Hybrid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageSection {
    #[serde(default)]
    pub backend: StorageBackendKind,
    #[serde(default = "default_local_dir")]
    pub local_dir: String,
    #[serde(default = "default_inline_preview_chars")]
    pub inline_preview_chars: usize,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default = "default_storage_prefix")]
    pub prefix: String,
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub access_key_id_env: Option<String>,
    #[serde(default)]
    pub access_key_secret: Option<String>,
    #[serde(default)]
    pub access_key_secret_env: Option<String>,
    #[serde(default)]
    pub auth_scheme: Option<String>,
    #[serde(default)]
    pub path_style: bool,
    #[serde(default)]
    pub public_base_url: Option<String>,
}

fn default_local_dir() -> String {
    "deliverables".to_string()
}

fn default_inline_preview_chars() -> usize {
    240
}

fn default_storage_prefix() -> String {
    "aimp/deliverables".to_string()
}

impl Default for StorageSection {
    fn default() -> Self {
        Self {
            backend: StorageBackendKind::Local,
            local_dir: default_local_dir(),
            inline_preview_chars: default_inline_preview_chars(),
            endpoint: None,
            bucket: None,
            region: None,
            prefix: default_storage_prefix(),
            access_key_id: None,
            access_key_id_env: None,
            access_key_secret: None,
            access_key_secret_env: None,
            auth_scheme: None,
            path_style: false,
            public_base_url: None,
        }
    }
}

impl StorageSection {
    pub fn resolve_access_key_id(&self) -> Option<String> {
        resolve_optional_secret(
            self.access_key_id.as_deref(),
            self.access_key_id_env.as_deref(),
            "AIMP_OSS_ACCESS_KEY_ID",
        )
        .or_else(|| std::env::var("OSS_ACCESS_KEY_ID").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("AWS_ACCESS_KEY_ID").ok().filter(|s| !s.trim().is_empty()))
    }

    pub fn resolve_access_key_secret(&self) -> Option<String> {
        resolve_optional_secret(
            self.access_key_secret.as_deref(),
            self.access_key_secret_env.as_deref(),
            "AIMP_OSS_ACCESS_KEY_SECRET",
        )
        .or_else(|| std::env::var("OSS_ACCESS_KEY_SECRET").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok().filter(|s| !s.trim().is_empty()))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AimpConfig {
    #[serde(default)]
    pub kernel: KernelSection,
    #[serde(default)]
    pub supervisor: Option<ModelSlotConfig>,
    #[serde(default)]
    pub models: ModelsSection,
    #[serde(default)]
    pub node: NodeSection,
    #[serde(default)]
    pub storage: StorageSection,
    #[serde(default)]
    pub notifications: NotificationSection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProviderPreset {
    pub id: String,
    pub label: String,
    pub provider: ProviderKind,
    pub default_base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub recommended_models: Vec<String>,
    pub notes: String,
}

/// Built-in provider presets powering one-click model setup in the Web Model Management Center.
pub fn builtin_model_presets() -> Vec<ModelProviderPreset> {
    vec![
        ModelProviderPreset {
            id: "deepseek".into(),
            label: "DeepSeek".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("https://api.deepseek.com/v1".into()),
            api_key_env: Some("DEEPSEEK_API_KEY".into()),
            recommended_models: vec!["deepseek-chat".into(), "deepseek-reasoner".into()],
            notes: "高性价比中文/代码主力模型，支持实时余额查询与 SSE 流式输出".into(),
        },
        ModelProviderPreset {
            id: "openai".into(),
            label: "OpenAI".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("https://api.openai.com/v1".into()),
            api_key_env: Some("OPENAI_API_KEY".into()),
            recommended_models: vec![
                "gpt-4.1".into(),
                "gpt-4.1-mini".into(),
                "o4-mini".into(),
                "gpt-4o-mini".into(),
            ],
            notes: "标准 OpenAI Chat Completions 协议".into(),
        },
        ModelProviderPreset {
            id: "anthropic".into(),
            label: "Anthropic Claude".into(),
            provider: ProviderKind::Anthropic,
            default_base_url: Some("https://api.anthropic.com".into()),
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            recommended_models: vec![
                "claude-sonnet-4-20250514".into(),
                "claude-3-7-sonnet-latest".into(),
                "claude-3-5-haiku-latest".into(),
            ],
            notes: "Anthropic Messages API，适合代码重构与长文推理".into(),
        },
        ModelProviderPreset {
            id: "gemini".into(),
            label: "Google Gemini".into(),
            provider: ProviderKind::Gemini,
            default_base_url: Some("https://generativelanguage.googleapis.com/v1beta".into()),
            api_key_env: Some("GEMINI_API_KEY".into()),
            recommended_models: vec![
                "gemini-2.5-pro".into(),
                "gemini-2.5-flash".into(),
            ],
            notes: "适合 00 总控规划、架构监工与超长上下文审查".into(),
        },
        ModelProviderPreset {
            id: "openrouter".into(),
            label: "OpenRouter 聚合".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("https://openrouter.ai/api/v1".into()),
            api_key_env: Some("OPENROUTER_API_KEY".into()),
            recommended_models: vec![
                "deepseek/deepseek-chat-v3-0324".into(),
                "anthropic/claude-3.7-sonnet".into(),
                "google/gemini-2.5-pro-preview".into(),
                "openai/gpt-4.1-mini".into(),
            ],
            notes: "单 Key 路由全球多模型，支持自动余额监控".into(),
        },
        ModelProviderPreset {
            id: "siliconflow".into(),
            label: "硅基流动 SiliconFlow".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("https://api.siliconflow.cn/v1".into()),
            api_key_env: Some("SILICONFLOW_API_KEY".into()),
            recommended_models: vec![
                "deepseek-ai/DeepSeek-V3".into(),
                "deepseek-ai/DeepSeek-R1".into(),
                "Qwen/Qwen2.5-Coder-32B-Instruct".into(),
            ],
            notes: "国内高速 OpenAI 兼容聚合端点".into(),
        },
        ModelProviderPreset {
            id: "ollama".into(),
            label: "本地 Ollama（零费用兜底）".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("http://127.0.0.1:11434/v1".into()),
            api_key_env: None,
            recommended_models: vec![
                "qwen2.5-coder:7b".into(),
                "qwen2.5-coder:14b".into(),
                "deepseek-r1:8b".into(),
            ],
            notes: "本机/局域网 GPU 免费算力，API Key 可填任意占位符如 ollama".into(),
        },
        ModelProviderPreset {
            id: "vllm".into(),
            label: "局域网 vLLM / SGLang".into(),
            provider: ProviderKind::OpenaiCompat,
            default_base_url: Some("http://127.0.0.1:8000/v1".into()),
            api_key_env: None,
            recommended_models: vec!["Qwen2.5-Coder-32B-Instruct".into()],
            notes: "自建高吞吐私有推理服务".into(),
        },
    ]
}

/// Safely serializes and persists `AimpConfig` back to a `.toml` file after verifying round-trip parse.
pub fn save_config_to_toml(path: impl AsRef<Path>, cfg: &AimpConfig) -> Result<(), ConfigError> {
    let serialized = toml::to_string_pretty(cfg)
        .map_err(|e| ConfigError::Io(std::io::Error::other(e.to_string())))?;
    // Verify round-trip parse before touching the file on disk.
    let _check: AimpConfig = toml::from_str(&serialized)?;
    std::fs::write(path, serialized)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedTierStatus {
    pub tier: ModelTier,
    pub provider: ProviderKind,
    pub model: String,
    pub key_configured: bool,
}

impl AimpConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        Ok(toml::from_str(raw)?)
    }

    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    /// Loads explicit config path, or auto-discovers `./aimp.toml`, falling back to defaults.
    pub fn load_optional(path: Option<&Path>) -> Result<(Self, Option<String>), ConfigError> {
        if let Some(p) = path {
            let cfg = Self::load_file(p)?;
            return Ok((cfg, Some(p.display().to_string())));
        }
        let default_path = Path::new("aimp.toml");
        if default_path.exists() {
            let cfg = Self::load_file(default_path)?;
            return Ok((cfg, Some(default_path.display().to_string())));
        }
        Ok((Self::default(), None))
    }

    /// Builds a `ModelRouter` populated with every tier that has a configured provider/API key.
    /// If a tier omits `api_key` and `api_key_env` but shares the same `(provider, base_url)` as `[supervisor]`,
    /// it automatically inherits the supervisor's resolved API key so users don't have to paste it 4 times.
    pub fn build_model_router(&self) -> (ModelRouter, Vec<LoadedTierStatus>) {
        let router = ModelRouter::new();
        let mut statuses = Vec::new();
        for (tier, slot_opt, fallbacks) in [
            (ModelTier::Weak, &self.models.weak, &self.models.weak_fallbacks),
            (
                ModelTier::Medium,
                &self.models.medium,
                &self.models.medium_fallbacks,
            ),
            (
                ModelTier::Strong,
                &self.models.strong,
                &self.models.strong_fallbacks,
            ),
        ] {
            if let Some(slot) = slot_opt {
                let provider = slot.build_local_provider(self.supervisor.as_ref());
                let key_configured = provider.is_some();
                if let Some(p) = provider {
                    router.register(TierEndpoint {
                        tier,
                        model_name: slot.model.clone(),
                        provider: p,
                        max_rpm: slot.max_rpm,
                    });
                }
                statuses.push(LoadedTierStatus {
                    tier,
                    provider: slot.provider,
                    model: slot.model.clone(),
                    key_configured,
                });
            }
            for fb in fallbacks {
                if let Some(p) = fb.build_local_provider(self.supervisor.as_ref()) {
                    router.register_fallback(TierEndpoint {
                        tier,
                        model_name: fb.model.clone(),
                        provider: p,
                        max_rpm: fb.max_rpm,
                    });
                }
            }
        }

        (router, statuses)
    }

    /// Builds the strong supervisor provider (falling back to `[models.strong]` if `[supervisor]` is unset).
    pub fn build_supervisor_provider(&self) -> (Option<Arc<dyn LlmProvider>>, String) {
        if let Some(sup) = self.supervisor.as_ref().or(self.models.strong.as_ref()) {
            return (sup.build_provider(), sup.model.clone());
        }
        (None, "gemini-2.5-pro".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_toml_and_wires_configured_providers() {
        let cfg = AimpConfig::from_toml_str(EXAMPLE_CONFIG_TOML).unwrap();
        assert_eq!(cfg.kernel.bind, "127.0.0.1:7070");
        assert_eq!(cfg.models.weak.as_ref().unwrap().model, "gpt-4o-mini");
        assert_eq!(cfg.models.strong.as_ref().unwrap().model, "gemini-2.5-pro");
        assert_eq!(cfg.node.max_processes, 8);
    }

    #[test]
    fn builds_router_and_supervisor_from_inline_keys_and_mock() {
        let toml_str = r#"
[supervisor]
provider = "gemini"
model = "gemini-2.5-pro"
api_key = "test-gemini-key"
base_url = "https://proxy.example.com/v1beta"

[models.weak]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key = "test-deepseek-key"
max_rpm = 90

[models.strong]
provider = "mock"
model = "mock-strong"
"#;
        let cfg = AimpConfig::from_toml_str(toml_str).unwrap();
        let (router, statuses) = cfg.build_model_router();
        assert_eq!(statuses.len(), 2);
        assert!(statuses.iter().all(|s| s.key_configured));
        assert!(router.endpoint(ModelTier::Weak).is_some());
        assert!(router.endpoint(ModelTier::Strong).is_some());

        let (sup_provider, sup_model) = cfg.build_supervisor_provider();
        assert!(sup_provider.is_some());
        assert_eq!(sup_model, "gemini-2.5-pro");
    }

    #[test]
    fn model_tiers_inherit_api_key_from_matching_supervisor() {
        let toml_str = r#"
[supervisor]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key = "sk-single-entry"

[models.weak]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"

[models.strong]
provider = "openai_compat"
model = "deepseek-reasoner"
base_url = "https://api.deepseek.com/v1"
"#;
        let cfg = AimpConfig::from_toml_str(toml_str).unwrap();
        let (router, statuses) = cfg.build_model_router();
        assert_eq!(statuses.len(), 2);
        assert!(statuses.iter().all(|s| s.key_configured));
        assert!(router.endpoint(ModelTier::Weak).is_some());
        assert!(router.endpoint(ModelTier::Strong).is_some());
    }

    #[test]
    fn local_credentials_require_matching_provider_and_url() {
        let supervisor = ModelSlotConfig {
            provider: ProviderKind::OpenaiCompat,
            model: "review".into(),
            base_url: Some("https://first.invalid/v1".into()),
            api_key: Some("review-only".into()),
            api_key_env: None,
            max_rpm: 5,
        };
        let mut slot = ModelSlotConfig { api_key: None, ..supervisor.clone() };
        assert!(slot.explicit_api_key().is_none());
        assert_eq!(slot.local_api_key(Some(&supervisor)), supervisor.api_key);
        slot.provider = ProviderKind::Anthropic;
        assert!(slot.local_api_key(Some(&supervisor)).is_none());
        slot.provider = supervisor.provider;
        slot.base_url = Some("https://second.invalid/v1".into());
        assert!(slot.build_local_provider(Some(&supervisor)).is_none());
        slot.base_url = supervisor.base_url.clone();
        slot.api_key_env = Some("AIMP_TEST_UNSET_MODEL_KEY_037914".into());
        assert!(slot.local_api_key(Some(&supervisor)).is_none());
    }
}
