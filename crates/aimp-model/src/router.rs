use crate::provider::{
    ChatMessage, LlmProvider, LlmRequest, LlmResponse, ModelError, StreamCallback,
};
use aimp_proto::ModelTier;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::warn;

#[derive(Clone)]
pub struct TierEndpoint {
    pub tier: ModelTier,
    pub model_name: String,
    pub provider: Arc<dyn LlmProvider>,
    pub max_rpm: usize,
}

#[derive(Debug, Clone)]
pub struct AttemptRecord {
    pub tier: ModelTier,
    pub provider: String,
    pub model: String,
    pub succeeded: bool,
    pub failure_reason: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RoutingOutcome {
    pub response: LlmResponse,
    pub final_tier: ModelTier,
    pub escalated: bool,
    pub failed_over_same_tier: bool,
    pub attempts: Vec<AttemptRecord>,
    pub total_tokens: u64,
}

/// Estimates USD cost for a model call using standard reference rates per 1M tokens.
pub fn estimate_cost_usd(model: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    let lower = model.to_lowercase();
    let (in_per_1m, out_per_1m) = if lower.contains("deepseek-reasoner") || lower.contains("r1") {
        (0.55, 2.19)
    } else if lower.contains("deepseek") {
        (0.27, 1.10)
    } else if lower.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if lower.contains("gpt-4o") || lower.contains("gpt-5") {
        (2.50, 10.00)
    } else if lower.contains("claude") && lower.contains("opus") {
        (15.00, 75.00)
    } else if lower.contains("claude") {
        (3.00, 15.00)
    } else if lower.contains("gemini") && lower.contains("flash") {
        (0.15, 0.60)
    } else if lower.contains("gemini") {
        (1.25, 10.00)
    } else {
        (0.50, 1.50)
    };
    (prompt_tokens as f64 / 1_000_000.0) * in_per_1m
        + (completion_tokens as f64 / 1_000_000.0) * out_per_1m
}

/// A job-scoped gate shared by all tiers, fallbacks, and coding turns.
#[async_trait::async_trait]
pub trait ModelPermitGate: Send + Sync {
    async fn acquire(&self) -> Result<(), ModelError>;
}

type TierEndpointMap = HashMap<ModelTier, Vec<TierEndpoint>>;
type RpmWindowMap = HashMap<(ModelTier, usize), VecDeque<Instant>>;

/// Routes tasks across Weak / Medium / Strong model tiers with:
/// 1) Same-tier multi-provider automatic failover (primary -> backup providers on 429/5xx/error)
/// 2) Per-endpoint sliding-window RPM rate tracking
/// 3) Cross-tier automatic escalation (`Weak -> Medium -> Strong`) when lower-tier outputs fail.
#[derive(Clone, Default)]
pub struct ModelRouter {
    permit: Option<Arc<dyn ModelPermitGate>>,
    access: Option<Arc<aimp_proto::WorkerAccess>>,
    endpoints: Arc<Mutex<TierEndpointMap>>,
    rpm_windows: Arc<Mutex<RpmWindowMap>>,
}

impl ModelRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers (or replaces the primary) endpoint for `endpoint.tier`.
    pub fn register(&self, endpoint: TierEndpoint) {
        let mut map = self.endpoints.lock().unwrap();
        let list = map.entry(endpoint.tier).or_default();
        if list.is_empty() {
            list.push(endpoint);
        } else {
            list[0] = endpoint;
        }
    }

    /// Appends a backup fallback provider for `endpoint.tier` tried automatically if primary fails.
    pub fn register_fallback(&self, endpoint: TierEndpoint) {
        self.endpoints
            .lock()
            .unwrap()
            .entry(endpoint.tier)
            .or_default()
            .push(endpoint);
    }

    /// Apply a job-specific view without copying providers or resetting shared RPM windows.
    pub fn scoped(&self, access: &aimp_proto::WorkerAccess) -> Self {
        Self {
            access: Some(Arc::new(access.clone())),
            permit: self.permit.clone(),
            endpoints: self.endpoints.clone(),
            rpm_windows: self.rpm_windows.clone(),
        }
    }

    pub fn with_permit_gate(mut self, gate: Arc<dyn ModelPermitGate>) -> Self {
        self.permit = Some(gate);
        self
    }

    pub fn catalog(&self) -> aimp_proto::ModelCatalog {
        [ModelTier::Weak, ModelTier::Medium, ModelTier::Strong]
            .into_iter()
            .map(|tier| {
                let names = self
                    .tier_endpoints(tier)
                    .into_iter()
                    .map(|e| e.model_name)
                    .collect();
                (tier, names)
            })
            .collect()
    }

    fn available(&self, tier: ModelTier) -> Vec<(usize, TierEndpoint)> {
        self.endpoints
            .lock()
            .unwrap()
            .get(&tier)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, ep)| {
                self.access
                    .as_ref()
                    .is_none_or(|a| a.allows_model(tier, &ep.model_name))
            })
            .map(|(idx, ep)| (idx, ep.clone()))
            .collect()
    }

    pub fn endpoint(&self, tier: ModelTier) -> Option<TierEndpoint> {
        self.available(tier).into_iter().next().map(|(_, ep)| ep)
    }

    pub fn tier_endpoints(&self, tier: ModelTier) -> Vec<TierEndpoint> {
        self.available(tier).into_iter().map(|(_, ep)| ep).collect()
    }

    fn check_rpm(
        &self,
        tier: ModelTier,
        idx: usize,
        max_rpm: usize,
        record: bool,
    ) -> Result<(), ModelError> {
        if max_rpm == 0 {
            return Ok(());
        }
        let now = Instant::now();
        let mut windows = self.rpm_windows.lock().unwrap();
        let q = windows.entry((tier, idx)).or_default();
        while let Some(&front) = q.front() {
            if now.duration_since(front) >= Duration::from_secs(60) {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= max_rpm {
            return Err(ModelError::RateLimited(tier));
        }
        if record {
            q.push_back(now);
        }
        Ok(())
    }

    /// Calls `tier`, failing over sequentially across all registered fallback endpoints
    /// on the same tier if primary returns an error or hits its RPM cap.
    pub async fn complete_tier(
        &self,
        tier: ModelTier,
        messages: Vec<ChatMessage>,
    ) -> Result<(LlmResponse, bool), ModelError> {
        self.complete_tier_stream(tier, messages, None).await
    }

    pub async fn complete_tier_stream(
        &self,
        tier: ModelTier,
        messages: Vec<ChatMessage>,
        on_delta: Option<StreamCallback>,
    ) -> Result<(LlmResponse, bool), ModelError> {
        let candidates = self.available(tier);
        if candidates.is_empty() {
            return Err(ModelError::TierUnavailable(tier));
        }

        let mut last_err = None;
        let mut permitted = false;
        for (idx, ep) in candidates {
            if let Some(gate) = &self.permit {
                if !permitted {
                    // Do not charge the user for an endpoint already known to be full.
                    if let Err(err) = self.check_rpm(tier, idx, ep.max_rpm, false) {
                        last_err = Some(err);
                        continue;
                    }
                    gate.acquire().await?;
                    permitted = true;
                }
            }
            // A remote permit may have taken a minute. Charge the endpoint at call time.
            if let Err(err) = self.check_rpm(tier, idx, ep.max_rpm, true) {
                warn!(?tier, idx, model = %ep.model_name, "endpoint rate-limited; trying fallback");
                last_err = Some(err);
                continue;
            }
            permitted = false;
            let lower_model = ep.model_name.to_ascii_lowercase();
            let is_reasoning = lower_model.contains("reasoner")
                || lower_model.contains("r1")
                || lower_model.starts_with("o1")
                || lower_model.starts_with("o3");
            let max_tokens = if is_reasoning {
                32_768
            } else {
                8_192
            };
            let req = LlmRequest {
                model: ep.model_name.clone(),
                tier,
                messages: messages.clone(),
                temperature: if is_reasoning { None } else { Some(0.2) },
                max_tokens: Some(max_tokens),
            };
            match ep.provider.complete_stream(&req, on_delta.clone()).await {
                Ok(resp) => return Ok((resp, idx > 0)),
                Err(err) => {
                    warn!(?tier, idx, model = %ep.model_name, "provider failed ({err}); failing over");
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or(ModelError::TierUnavailable(tier)))
    }

    /// Executes a task starting at `initial_tier`. On provider errors, fails over within the
    /// same tier first; if all providers on a tier fail or `validator` rejects the output,
    /// escalates (`Weak -> Medium -> Strong`) when allowed.
    pub async fn execute_with_escalation<F>(
        &self,
        initial_tier: ModelTier,
        allow_escalation: bool,
        messages: Vec<ChatMessage>,
        validator: F,
    ) -> Result<RoutingOutcome, ModelError>
    where
        F: Fn(&LlmResponse) -> Result<(), String>,
    {
        self.execute_with_escalation_stream(initial_tier, allow_escalation, messages, None, validator)
            .await
    }

    pub async fn execute_with_escalation_stream<F>(
        &self,
        initial_tier: ModelTier,
        allow_escalation: bool,
        mut messages: Vec<ChatMessage>,
        on_delta: Option<StreamCallback>,
        validator: F,
    ) -> Result<RoutingOutcome, ModelError>
    where
        F: Fn(&LlmResponse) -> Result<(), String>,
    {
        let mut current_tier = initial_tier;
        let mut attempts = Vec::new();
        let mut total_tokens = 0u64;
        let mut any_same_tier_failover = false;

        loop {
            let candidates = self.tier_endpoints(current_tier);
            if candidates.is_empty() {
                if allow_escalation {
                    if let Some(next) = current_tier.escalate() {
                        current_tier = next;
                        continue;
                    }
                }
                return Err(ModelError::TierUnavailable(current_tier));
            }

            match self
                .complete_tier_stream(current_tier, messages.clone(), on_delta.clone())
                .await
            {
                Ok((resp, used_fallback)) => {
                    any_same_tier_failover |= used_fallback;
                    total_tokens += resp.prompt_tokens + resp.completion_tokens;
                    match validator(&resp) {
                        Ok(()) => {
                            attempts.push(AttemptRecord {
                                tier: current_tier,
                                provider: resp.provider.clone(),
                                model: resp.model.clone(),
                                succeeded: true,
                                failure_reason: None,
                                prompt_tokens: resp.prompt_tokens,
                                completion_tokens: resp.completion_tokens,
                                latency_ms: resp.latency_ms,
                            });
                            return Ok(RoutingOutcome {
                                response: resp,
                                final_tier: current_tier,
                                escalated: current_tier > initial_tier,
                                failed_over_same_tier: any_same_tier_failover,
                                attempts,
                                total_tokens,
                            });
                        }
                        Err(reason) => {
                            attempts.push(AttemptRecord {
                                tier: current_tier,
                                provider: resp.provider.clone(),
                                model: resp.model.clone(),
                                succeeded: false,
                                failure_reason: Some(reason.clone()),
                                prompt_tokens: resp.prompt_tokens,
                                completion_tokens: resp.completion_tokens,
                                latency_ms: resp.latency_ms,
                            });
                            if allow_escalation {
                                if let Some(next_tier) = current_tier.escalate() {
                                    messages.push(ChatMessage::assistant(resp.content));
                                    messages.push(ChatMessage::user(format!(
                                        "Previous attempt at {:?} failed validation: {reason}. Escalating to {:?}; fix all issues cleanly.",
                                        current_tier, next_tier
                                    )));
                                    current_tier = next_tier;
                                    continue;
                                }
                            }
                            return Err(ModelError::ValidationFailed(reason));
                        }
                    }
                }
                Err(err @ ModelError::Terminated(_)) => return Err(err),
                Err(err) => {
                    attempts.push(AttemptRecord {
                        tier: current_tier,
                        provider: candidates[0].provider.name().to_string(),
                        model: candidates[0].model_name.clone(),
                        succeeded: false,
                        failure_reason: Some(err.to_string()),
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        latency_ms: 0,
                    });
                    if allow_escalation {
                        if let Some(next_tier) = current_tier.escalate() {
                            messages.push(ChatMessage::user(format!(
                                "Tier {:?} execution errored ({err}). Escalating to {:?}.",
                                current_tier, next_tier
                            )));
                            current_tier = next_tier;
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::MockLlmProvider;

    #[tokio::test]
    async fn escalates_from_weak_to_strong_on_validation_failure() {
        let mock = Arc::new(MockLlmProvider::new("mock-cluster", |req| match req.tier {
            ModelTier::Weak => Ok("BROKEN_DRAFT".into()),
            ModelTier::Medium => Err("medium timeout".into()),
            ModelTier::Strong => Ok("VERIFIED_PATCH: fn solve() -> i32 { 42 }".into()),
        }));

        let router = ModelRouter::new();
        for (tier, name) in [
            (ModelTier::Weak, "gpt-4o-mini"),
            (ModelTier::Medium, "claude-sonnet"),
            (ModelTier::Strong, "gemini-2.5-pro"),
        ] {
            router.register(TierEndpoint {
                tier,
                model_name: name.into(),
                provider: mock.clone(),
                max_rpm: 60,
            });
        }

        let outcome = router
            .execute_with_escalation(
                ModelTier::Weak,
                true,
                vec![ChatMessage::user("implement solve()")],
                |resp| {
                    if resp.content.contains("VERIFIED_PATCH") {
                        Ok(())
                    } else {
                        Err("missing VERIFIED_PATCH marker".into())
                    }
                },
            )
            .await
            .unwrap();

        assert!(outcome.escalated);
        assert_eq!(outcome.final_tier, ModelTier::Strong);
        assert_eq!(outcome.attempts.len(), 3);
        assert_eq!(mock.calls_for(ModelTier::Weak), 1);
        assert_eq!(mock.calls_for(ModelTier::Strong), 1);
    }

    #[tokio::test]
    async fn fails_over_to_same_tier_backup_provider_before_escalating() {
        let flaky_primary = Arc::new(MockLlmProvider::new("deepseek-primary", |_req| {
            Err("429 Too Many Requests".into())
        }));
        let healthy_backup = Arc::new(MockLlmProvider::new("ollama-backup", |_req| {
            Ok("BACKUP_OK".into())
        }));

        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-chat".into(),
            provider: flaky_primary,
            max_rpm: 60,
        });
        router.register_fallback(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "qwen2.5-coder".into(),
            provider: healthy_backup,
            max_rpm: 60,
        });

        let outcome = router
            .execute_with_escalation(
                ModelTier::Weak,
                true,
                vec![ChatMessage::user("hello")],
                |_| Ok(()),
            )
            .await
            .unwrap();

        assert!(!outcome.escalated);
        assert!(outcome.failed_over_same_tier);
        assert_eq!(outcome.final_tier, ModelTier::Weak);
        assert_eq!(outcome.response.model, "qwen2.5-coder");
        assert_eq!(outcome.response.content, "BACKUP_OK");
    }

    #[tokio::test]
    async fn account_router_filters_fallback_escalation_and_hot_replacement_while_sharing_rpm() {
        let blocked = Arc::new(MockLlmProvider::new("blocked", |_| Ok("no".into())));
        let allowed = Arc::new(MockLlmProvider::new("allowed", |_| Ok("ok".into())));
        let router = ModelRouter::new();
        for tier in [ModelTier::Weak, ModelTier::Strong] {
            router.register(TierEndpoint {
                tier,
                model_name: "other".into(),
                provider: blocked.clone(),
                max_rpm: 30,
            });
        }
        router.register_fallback(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "my-model".into(),
            provider: allowed.clone(),
            max_rpm: 1,
        });
        let scoped = router.scoped(&aimp_proto::WorkerAccess {
            tiers: Some(vec![ModelTier::Weak]),
            models: Some(vec!["my-model".into()]),
            ..Default::default()
        });
        let first = scoped.complete_tier(ModelTier::Weak, vec![]).await.unwrap();
        assert_eq!(first.0.content, "ok");
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "hot-change".into(),
            provider: blocked.clone(),
            max_rpm: 30,
        });
        assert!(scoped
            .execute_with_escalation(ModelTier::Weak, true, vec![], |_| Ok(()))
            .await
            .is_err());
        assert_eq!(blocked.calls_for(ModelTier::Weak), 0);
        assert_eq!(blocked.calls_for(ModelTier::Strong), 0);
        assert_eq!(allowed.calls_for(ModelTier::Weak), 1);
        assert_eq!(
            router
                .complete_tier(ModelTier::Weak, vec![])
                .await
                .unwrap()
                .0
                .content,
            "no"
        );
    }
}
