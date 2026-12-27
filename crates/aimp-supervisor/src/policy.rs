use aimp_proto::{BudgetLimit, SupervisionRequest, SupervisionVerdict};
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
        // 1. Hard budget limits.
        if req.tokens_used > self.config.budget.max_tokens {
            return Some(SupervisionVerdict::Terminate {
                reason: format!(
                    "token budget exceeded ({} > {})",
                    req.tokens_used, self.config.budget.max_tokens
                ),
            });
        }
        if req.elapsed_secs > self.config.budget.max_duration_secs {
            return Some(SupervisionVerdict::Terminate {
                reason: format!(
                    "duration budget exceeded ({}s > {}s)",
                    req.elapsed_secs, self.config.budget.max_duration_secs
                ),
            });
        }

        // 2. Dangerous command / credential patterns.
        for (raw, re) in &self.compiled_denies {
            if re.is_match(&req.payload) {
                let mut st = self.state.lock().unwrap();
                st.rejections += 1;
                if st.rejections >= self.config.budget.max_rejections {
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

        // 4. Infinite-loop / thrashing detector.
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
                reason: format!("worker stuck in infinite loop ({repeat_count} identical actions)"),
            });
        }

        None
    }
}
