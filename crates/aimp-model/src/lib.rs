pub mod agent_loop;
pub mod balance;
pub mod config;
pub mod provider;
pub mod router;
pub mod worker;

pub use agent_loop::{
    format_upstream_context, resolve_scoped_path, AgenticCodingWorker, CommandExecutor,
};
pub use balance::{
    extract_origin, fetch_provider_balances, parse_deepseek_balance_json,
    parse_openrouter_key_json, BalanceStatus, ProviderBalanceInfo,
};
pub use config::{
    builtin_model_presets, mask_secret, save_config_to_toml, AimpConfig, ConfigError,
    KernelSection, LoadedTierStatus, ModelProviderPreset, ModelSlotConfig, ModelsSection,
    NodeSection, NotificationProviderKind, NotificationSection, ProviderKind, StorageBackendKind,
    StorageSection, SupervisorAccount, SupervisorLimits, EXAMPLE_CONFIG_TOML,
};
pub use provider::{
    parse_openai_sse_line, AnthropicProvider, ChatMessage, GeminiProvider, LlmProvider, LlmRequest,
    LlmResponse, MockLlmProvider, ModelError, OpenAiCompatProvider, OpenAiSseEvent, StreamCallback,
};
pub use router::{estimate_cost_usd, AttemptRecord, ModelRouter, RoutingOutcome, TierEndpoint};
pub use worker::{
    detect_quota_exhaustion, resolve_cli_program_for_pty, strip_ansi_codes, ApprovalHandler,
    CliPtyWorker, LlmApiWorker, ModelUsageEvent, QuotaExhaustedInfo, WorkerContext, WorkerOutput,
    DEFAULT_APPROVAL_PATTERNS,
};
