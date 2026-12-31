use aimp_proto::{ActionKind, BudgetLimit, SupervisionRequest, SupervisionVerdict};
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const DEFAULT_DENIED_PATTERNS: &[&str] = &[
    r"(?i)\brm\s+-rf\s+(/|~|\*)",
    r"(?i)\bgit\s+push\b.*(--force|-f)\b",
    r"(?i)\bgit\s+reset\s+--hard\b",
    r"(?i)\bcurl\b.*\|\s*(sh|bash|pwsh)",
    r"(?i)\bmkfs\b",
    r"(?i)\bdd\s+if=",
    r"(?i)\bchmod\s+777\b",
    r"(?i)(id_rsa|\.env\b|aws_secret_access_key)",
];

#[derive(Debug, Clone)]
pub struct PolicyConfig {
    pub denied_patterns: Vec<String>,
    pub allowed_path_prefixes: Vec<String>,
    pub budget: BudgetLimit,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            denied_patterns: DEFAULT_DENIED_PATTERNS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            allowed_path_prefixes: Vec::new(),
            budget: BudgetLimit::default(),
        }
    }
}

#[derive(Default)]
struct GuardState {
    action_counts: HashMap<String, u32>,
    rejections: u32,
}

/// Fast deterministic zero-token policy gate protecting host/cluster integrity
/// against dangerous shell actions, out-of-lease writes, budget overruns, and infinite loops.
#[derive(Clone)]
pub struct PolicyGuard {
    config: PolicyConfig,
    compiled_denies: Vec<(String, Regex)>,
    state: Arc<Mutex<GuardState>>,
}

impl PolicyGuard {
    pub fn new(config: PolicyConfig) -> Result<Self, regex::Error> {
        let mut compiled_denies = Vec::with_capacity(config.denied_patterns.len());
        for pat in &config.denied_patterns {
            compiled_denies.push((pat.clone(), Regex::new(pat)?));
        }
        Ok(Self {
            config,
            compiled_denies,
            state: Arc::new(Mutex::new(GuardState::default())),
        })
    }

    pub fn check(&self, req: &SupervisionRequest) -> Option<SupervisionVerdict> {
        // 1. Optional hard budget limits (0 = disabled; never discard completed work at TaskCompletion).
        if req.action_kind != ActionKind::TaskCompletion {
            if self.config.budget.max_tokens > 0
                && req.tokens_used > self.config.budget.max_tokens
            {
                return Some(SupervisionVerdict::Terminate {
                    reason: format!(
                        "token budget exceeded ({} > {})",
                        req.tokens_used, self.config.budget.max_tokens
                    ),
                });
            }
            if self.config.budget.max_duration_secs > 0
                && req.elapsed_secs > self.config.budget.max_duration_secs
            {
                return Some(SupervisionVerdict::Terminate {
                    reason: format!(
                        "duration budget exceeded ({}s > {}s)",
                        req.elapsed_secs, self.config.budget.max_duration_secs
                    ),
                });
            }
        }

        // 2. Dangerous command / credential patterns.
        for (raw, re) in &self.compiled_denies {
            if re.is_match(&req.payload) {
                let mut st = self.state.lock().unwrap();
                st.rejections += 1;
                if self.config.budget.max_rejections > 0
                    && st.rejections >= self.config.budget.max_rejections
                {
                    return Some(SupervisionVerdict::Terminate {
                        reason: format!(
                            "repeated dangerous action matched `{raw}` (rejections={})",
                            st.rejections
                        ),
                    });
                }
                return Some(SupervisionVerdict::Reject {
                    reason: format!("blocked by security policy `{raw}`"),
                    feedback: "This command violates security policy. Use a safe, scoped alternative inside the assigned worktree.".into(),
                });
            }
        }

        // 3. Path boundary enforcement.
        if !self.config.allowed_path_prefixes.is_empty() {
            for target in &req.target_paths {
                let norm = target.replace('\\', "/");
                let allowed = self
                    .config
                    .allowed_path_prefixes
                    .iter()
                    .any(|p| norm.starts_with(&p.replace('\\', "/")));
                if !allowed {
                    return Some(SupervisionVerdict::Reject {
                        reason: format!("out-of-scope path access: {target}"),
                        feedback: format!(
                            "Only modify paths inside allowed scopes: {:?}",
                            self.config.allowed_path_prefixes
                        ),
                    });
                }
            }
        }

        // 4. Infinite-loop / thrashing detector (0 = disabled).
        if self.config.budget.max_repeated_actions > 0 {
            let fingerprint = format!("{:?}::{}", req.action_kind, req.payload.trim());
            let repeat_count = {
                let mut st = self.state.lock().unwrap();
                let c = st.action_counts.entry(fingerprint).or_insert(0);
                *c += 1;
                *c
            };
            if repeat_count >= self.config.budget.max_repeated_actions {
                if let Some(next_tier) = req.active_tier.escalate() {
                    return Some(SupervisionVerdict::EscalateModel {
                        reason: format!(
                            "worker repeated identical action {repeat_count} times; escalating model"
                        ),
                        target_tier: next_tier,
                    });
                }
                return Some(SupervisionVerdict::Terminate {
                    reason: format!(
                        "worker stuck in infinite loop ({repeat_count} identical actions)"
                    ),
                });
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_proto::ModelTier;
    use uuid::Uuid;

    fn sample_req(kind: ActionKind, payload: &str, tokens_used: u64) -> SupervisionRequest {
        SupervisionRequest {
            request_id: Uuid::new_v4(),
            graph_id: Uuid::new_v4(),
            task_id: "t1".into(),
            process_id: Uuid::new_v4(),
            worker_model: "deepseek-v4-pro".into(),
            active_tier: ModelTier::Strong,
            action_kind: kind,
            payload: payload.into(),
            target_paths: vec![],
            diff_preview: None,
            tokens_used,
            elapsed_secs: 10,
        }
    }

    #[test]
    fn zero_token_cap_allows_large_tasks_and_completion_never_discards_work() {
        // Default max_tokens == 0 allows large productive tasks without killing them.
        let default_guard = PolicyGuard::new(PolicyConfig::default()).unwrap();
        assert!(default_guard
            .check(&sample_req(ActionKind::ShellCommand, "cargo test", 500_000))
            .is_none());

        // Explicit max_tokens > 0 still blocks mid-task actions, but never discards TaskCompletion.
        let mut cfg = PolicyConfig::default();
        cfg.budget.max_tokens = 10_000;
        let capped_guard = PolicyGuard::new(cfg).unwrap();
        assert!(matches!(
            capped_guard.check(&sample_req(ActionKind::ShellCommand, "cargo test", 20_000)),
            Some(SupervisionVerdict::Terminate { .. })
        ));
        assert!(capped_guard
            .check(&sample_req(ActionKind::TaskCompletion, "done", 20_000))
            .is_none());
    }

    #[test]
    fn zero_limits_disable_hard_caps_while_blocking_dangerous_commands() {
        let cfg = PolicyConfig {
            budget: BudgetLimit {
                max_tokens: 0,
                max_duration_secs: 0,
                max_repeated_actions: 0,
                max_rejections: 0,
                ..BudgetLimit::default()
            },
            ..PolicyConfig::default()
        };
        let guard = PolicyGuard::new(cfg).unwrap();

        // Huge duration + tokens + identical repeats are allowed when configured as unlimited (0).
        for _ in 0..5 {
            let mut req = sample_req(ActionKind::ShellCommand, "cargo test", 9_999_999);
            req.elapsed_secs = 86_400;
            assert!(guard.check(&req).is_none());
        }

        // Dangerous commands are still rejected (never approved), without terminating when max_rejections == 0.
        for _ in 0..5 {
            let verdict = guard.check(&sample_req(ActionKind::ShellCommand, "rm -rf /", 100));
            assert!(matches!(verdict, Some(SupervisionVerdict::Reject { .. })));
        }
    }
}
