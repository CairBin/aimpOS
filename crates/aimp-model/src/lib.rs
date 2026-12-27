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
    mask_secret, AimpConfig, ConfigError, KernelSection, LoadedTierStatus, ModelSlotConfig,
    ModelsSection, NodeSection, NotificationProviderKind, NotificationSection, ProviderKind,
    StorageBackendKind, StorageSection, EXAMPLE_CONFIG_TOML,
};
pub use provider::{
    AnthropicProvider, ChatMessage, GeminiProvider, LlmProvider, LlmRequest, LlmResponse,
    MockLlmProvider, ModelError, OpenAiCompatProvider,
};
pub use router::{estimate_cost_usd, AttemptRecord, ModelRouter, RoutingOutcome, TierEndpoint};
pub use worker::{
    strip_ansi_codes, ApprovalHandler, CliPtyWorker, LlmApiWorker, ModelUsageEvent, WorkerContext,
    WorkerOutput, DEFAULT_APPROVAL_PATTERNS,
};
