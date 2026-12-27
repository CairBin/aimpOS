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
name = "local-node-1"
kernel_ws_url = "ws://127.0.0.1:7070/ws/node"
runtimes = ["host_process", "docker", "wsl", "mock"]
max_processes = 8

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
    OpenaiCompat,
    Anthropic,
    Gemini,
    Mock,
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
    /// Resolves API key from inline config, explicit `api_key_env`, or provider default env var.
    pub fn resolve_api_key(&self) -> Option<String> {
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
        let fallback_env = match self.provider {
            ProviderKind::OpenaiCompat => Some("OPENAI_API_KEY"),
            ProviderKind::Anthropic => Some("ANTHROPIC_API_KEY"),
            ProviderKind::Gemini => Some("GEMINI_API_KEY"),
            ProviderKind::Mock => None,
        };
        if let Some(env_name) = fallback_env {
            if let Ok(val) = std::env::var(env_name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    pub fn build_provider(&self) -> Option<Arc<dyn LlmProvider>> {
        self.build_provider_with_fallback(None)
    }

    pub fn build_provider_with_fallback(
        &self,
        fallback_key: Option<&str>,
    ) -> Option<Arc<dyn LlmProvider>> {
        let resolve_key = || {
            self.resolve_api_key()
                .or_else(|| fallback_key.map(ToString::to_string))
        };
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelSection {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_db")]
    pub db: String,
    #[serde(default = "default_audit")]
    pub audit: String,
    #[serde(default)]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub auth_token_env: Option<String>,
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
    pub fn resolve_auth_token(&self) -> Option<String> {
        resolve_optional_secret(
            self.auth_token.as_deref(),
            self.auth_token_env.as_deref(),
            "AIMP_AUTH_TOKEN",
        )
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

impl Default for KernelSection {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            db: default_db(),
            audit: default_audit(),
            auth_token: None,
            auth_token_env: None,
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
    /// If a tier omits `api_key` but shares the same `(provider, base_url)` as `[supervisor]`,
    /// it automatically inherits the supervisor's resolved API key so users don't have to paste it 4 times.
    pub fn build_model_router(&self) -> (ModelRouter, Vec<LoadedTierStatus>) {
        let router = ModelRouter::new();
        let mut statuses = Vec::new();
        let sup_fallback = self.supervisor.as_ref().and_then(|s| {
            s.resolve_api_key()
                .map(|k| (s.provider, s.base_url.clone(), k))
        });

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
                let inherited_key = sup_fallback.as_ref().and_then(|(p, base, k)| {
                    if *p == slot.provider && *base == slot.base_url {
                        Some(k.as_str())
                    } else {
                        None
                    }
                });
                let provider = slot.build_provider_with_fallback(inherited_key);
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
                let inherited_key = sup_fallback.as_ref().and_then(|(p, base, k)| {
                    if *p == fb.provider && *base == fb.base_url {
                        Some(k.as_str())
                    } else {
                        None
                    }
                });
                if let Some(p) = fb.build_provider_with_fallback(inherited_key) {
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
}
