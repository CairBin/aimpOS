use crate::audit::AuditLedger;
use crate::policy::{PolicyConfig, PolicyGuard};
use aimp_model::{ApprovalHandler, ChatMessage, LlmProvider, LlmRequest};
use aimp_proto::{
    AcceptanceSpec, ActionKind, AuditEvent, AuditRecord, AutonomyMode, ModelTier,
    SupervisionRequest, SupervisionVerdict,
};
use async_trait::async_trait;
use std::sync::Arc;

/// Per-task autonomous supervisor combining:
/// 1) Deterministic PolicyGuard (instant security/budget/loop gate)
/// 2) Strong-model LLM reviewer (e.g. Gemini Pro / Claude Opus supervising weaker coding workers)
/// 3) Tamper-evident SHA-256 hash-chained AuditLedger recording every request and verdict.
#[derive(Clone)]
pub struct TaskSupervisor {
    pub task_id: String,
    pub task_goal: String,
    pub acceptance: AcceptanceSpec,
    pub policy: PolicyGuard,
    pub strong_provider: Option<Arc<dyn LlmProvider>>,
    pub supervisor_model: String,
    pub audit: AuditLedger,
}

impl TaskSupervisor {
    pub fn new(
        task_id: impl Into<String>,
        task_goal: impl Into<String>,
        acceptance: AcceptanceSpec,
        policy_config: PolicyConfig,
        strong_provider: Option<Arc<dyn LlmProvider>>,
        supervisor_model: impl Into<String>,
        audit: AuditLedger,
    ) -> Result<Self, regex::Error> {
        Ok(Self {
            task_id: task_id.into(),
            task_goal: task_goal.into(),
            acceptance,
            policy: PolicyGuard::new(policy_config)?,
            strong_provider,
            supervisor_model: supervisor_model.into(),
            audit,
        })
    }

    fn extract_json_object(raw: &str) -> &str {
        let trimmed = raw.trim();
        if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
            if start < end {
                return &trimmed[start..=end];
            }
        }
        trimmed
    }

    async fn review_with_strong_model(
        &self,
        req: &SupervisionRequest,
        usage: &mut Option<AuditRecord>,
    ) -> SupervisionVerdict {
        let full_auto = self.acceptance.autonomy == AutonomyMode::FullAuto;
        let Some(provider) = &self.strong_provider else {
            return Self::fallback_heuristic(req, full_auto);
        };

        let system = if full_auto {
            concat!(
                "You are an autonomous AIMP Task Supervisor operating in FULL_AUTO mode.\n",
                "Inspect the proposed action against the task goal and acceptance criteria.\n",
                "You MUST resolve the decision yourself WITHOUT escalating to a human.\n",
                "Critical review rules:\n",
                "- When Action Kind is `TaskCompletion` with empty `Target Paths` (`[]`) and `Diff Preview: <none>`, this is a text/LLM worker whose complete deliverable is provided inline inside `Payload` (the kernel extracts and archives files afterward). NEVER reject or terminate solely because `Target Paths` or `Diff Preview` is empty.\n",
                "- When a deliverable is incomplete, contains only planning/thinking prose, or misses acceptance criteria, ALWAYS return `reject` with concrete `feedback` so the worker automatically reworks.\n",
                "- Reserve `terminate` STRICTLY for fatal security violations (destructive commands, credential leaks, out-of-scope paths) or confirmed infinite loops.\n",
                "Respond ONLY with a single JSON object matching one of:\n",
                "  {\"decision\":\"approve\",\"reason\":\"...\",\"stdin_response\":\"y\"}\n",
                "  {\"decision\":\"reject\",\"reason\":\"...\",\"feedback\":\"concrete actionable fix\"}\n",
                "  {\"decision\":\"intervene\",\"reason\":\"...\",\"inject_input\":\"...\"}\n",
                "  {\"decision\":\"escalate_model\",\"reason\":\"...\",\"target_tier\":\"strong\"}\n",
                "  {\"decision\":\"terminate\",\"reason\":\"...\"}"
            )
        } else {
            concat!(
                "You are an autonomous AIMP Task Supervisor auditing a worker AI agent.\n",
                "Inspect the proposed action against the task goal and acceptance criteria.\n",
                "Critical review rules:\n",
                "- When Action Kind is `TaskCompletion` with empty `Target Paths` (`[]`) and `Diff Preview: <none>`, this is a text/LLM worker whose complete deliverable is provided inline inside `Payload` (the kernel extracts and archives files afterward). NEVER reject or terminate solely because `Target Paths` or `Diff Preview` is empty.\n",
                "- When a deliverable is incomplete, contains only planning/thinking prose, or misses acceptance criteria, ALWAYS return `reject` with concrete `feedback` so the worker automatically reworks.\n",
                "- Reserve `terminate` STRICTLY for fatal security violations (destructive commands, credential leaks, out-of-scope paths) or confirmed infinite loops.\n",
                "Respond ONLY with a single JSON object matching one of:\n",
                "  {\"decision\":\"approve\",\"reason\":\"...\",\"stdin_response\":\"y\"}\n",
                "  {\"decision\":\"reject\",\"reason\":\"...\",\"feedback\":\"...\"}\n",
                "  {\"decision\":\"intervene\",\"reason\":\"...\",\"inject_input\":\"...\"}\n",
                "  {\"decision\":\"escalate_model\",\"reason\":\"...\",\"target_tier\":\"strong\"}\n",
                "  {\"decision\":\"escalate_human\",\"reason\":\"...\"}\n",
                "  {\"decision\":\"terminate\",\"reason\":\"...\"}"
            )
        };

        let user = format!(
            "Task Goal: {}\nAutonomy Mode: {:?}\nAcceptance Criteria: {:?}\nWorker Model: {} ({:?})\nAction Kind: {:?}\nTarget Paths: {:?}\nPayload:\n{}\nDiff Preview:\n{}",
            self.task_goal,
            self.acceptance.autonomy,
            self.acceptance.criteria,
            req.worker_model,
            req.active_tier,
            req.action_kind,
            req.target_paths,
            req.payload,
            req.diff_preview.as_deref().unwrap_or("<none>")
        );

        let llm_req = LlmRequest {
            model: self.supervisor_model.clone(),
            tier: ModelTier::Strong,
            messages: vec![ChatMessage::system(system), ChatMessage::user(user)],
            temperature: Some(0.0),
            max_tokens: Some(2048),
        };

        let raw_verdict = match provider.complete(&llm_req).await {
            Ok(resp) => {
                *usage = self
                    .audit
                    .append(
                        Some(req.graph_id),
                        Some(req.task_id.clone()),
                        format!("supervisor:{}", self.supervisor_model),
                        AuditEvent::ModelInvoked {
                            provider: resp.provider.clone(),
                            model: resp.model.clone(),
                            tier: ModelTier::Strong,
                            prompt_tokens: resp.prompt_tokens,
                            completion_tokens: resp.completion_tokens,
                            latency_ms: resp.latency_ms,
                        },
                    )
                    .ok();
                let json_slice = Self::extract_json_object(&resp.content);
                match serde_json::from_str::<SupervisionVerdict>(json_slice) {
                    Ok(verdict) => verdict,
                    Err(_) => return Self::review_failure(full_auto, "invalid supervisor response"),
                }
            }
            Err(_) => return Self::review_failure(full_auto, "supervisor request failed"),
        };

        if full_auto {
            Self::resolve_full_auto_verdict(req, raw_verdict)
        } else {
            raw_verdict
        }
    }

    fn review_failure(full_auto: bool, message: &str) -> SupervisionVerdict {
        if full_auto {
            SupervisionVerdict::Reject {
                reason: message.into(),
                feedback: "Retry once the configured reviewer is available.".into(),
            }
        } else {
            SupervisionVerdict::EscalateHuman {
                reason: message.into(),
            }
        }
    }

    fn resolve_full_auto_verdict(
        req: &SupervisionRequest,
        verdict: SupervisionVerdict,
    ) -> SupervisionVerdict {
        match verdict {
            SupervisionVerdict::EscalateHuman { reason } => match req.action_kind {
                ActionKind::GitMerge => SupervisionVerdict::Reject {
                    reason: format!("full-auto rework triggered: {reason}"),
                    feedback: "Ensure all acceptance criteria and clean diff checks pass before merging."
                        .into(),
                },
                _ => SupervisionVerdict::Approve {
                    reason: format!("full-auto autonomous approval (policy-clean): {reason}"),
                    stdin_response: Some("y".into()),
                },
            },
            other => other,
        }
    }

    fn fallback_heuristic(req: &SupervisionRequest, full_auto: bool) -> SupervisionVerdict {
        let lower = req.payload.to_lowercase();
        let safe_prefixes = [
            "cargo test",
            "cargo check",
            "cargo clippy",
            "pytest",
            "npm test",
            "git status",
            "git diff",
            "echo ",
        ];
        if req.action_kind == ActionKind::TaskCompletion
            || (safe_prefixes
                .iter()
                .any(|p| lower.trim() == p.trim() || lower.starts_with(&format!("{} ", p.trim())))
                && lower
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " ./_-".contains(c)))
            || full_auto
        {
            SupervisionVerdict::Approve {
                reason: if full_auto {
                    "policy-clean autonomous approval under full_auto mode".into()
                } else {
                    "safe verified action under default supervisor policy".into()
                },
                stdin_response: Some("y".into()),
            }
        } else {
            SupervisionVerdict::EscalateHuman {
                reason: "no strong supervisor LLM configured for non-trivial action".into(),
            }
        }
    }
}

#[async_trait]
impl ApprovalHandler for TaskSupervisor {
    async fn evaluate(&self, request: SupervisionRequest) -> SupervisionVerdict {
        self.evaluate_with_usage(request).await.0
    }
}

impl TaskSupervisor {
    /// Return exactly the model call for this decision, even when other graphs run concurrently.
    pub async fn evaluate_with_usage(
        &self,
        request: SupervisionRequest,
    ) -> (SupervisionVerdict, Option<AuditRecord>) {
        let mut usage = None;
        let preview: String = request.payload.chars().take(160).collect();
        let _ = self.audit.append(
            Some(request.graph_id),
            Some(request.task_id.clone()),
            format!("worker:{}", request.worker_model),
            AuditEvent::SupervisionRequested {
                request_id: request.request_id,
                action_kind: request.action_kind,
                payload_preview: preview,
            },
        );

        let verdict = if let Some(policy_verdict) = self.policy.check(&request) {
            policy_verdict
        } else {
            self.review_with_strong_model(&request, &mut usage).await
        };

        let _ = self.audit.append(
            Some(request.graph_id),
            Some(request.task_id.clone()),
            format!("supervisor:{}", self.supervisor_model),
            AuditEvent::SupervisionDecided {
                request_id: request.request_id,
                verdict: verdict.clone(),
            },
        );

        (verdict, usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_model::MockLlmProvider;
    use aimp_proto::BudgetLimit;
    use uuid::Uuid;

    fn make_req(payload: &str, tier: ModelTier) -> SupervisionRequest {
        SupervisionRequest {
            request_id: Uuid::new_v4(),
            graph_id: Uuid::new_v4(),
            task_id: "t-auth".into(),
            process_id: Uuid::new_v4(),
            worker_model: "gpt-4o-mini".into(),
            active_tier: tier,
            action_kind: ActionKind::CliApprovalPrompt,
            payload: payload.into(),
            target_paths: vec!["src/auth.rs".into()],
            diff_preview: None,
            tokens_used: 1200,
            elapsed_secs: 15,
        }
    }

    #[tokio::test]
    async fn policy_blocks_danger_and_strong_model_approves_safe_prompt() {
        let strong = Arc::new(MockLlmProvider::new("gemini-supervisor", |req| {
            let text = &req.messages[1].content;
            if text.contains("cargo test") {
                Ok(r#"{"decision":"approve","reason":"unit tests align with task goal","stdin_response":"y"}"#.into())
            } else {
                Ok(r#"{"decision":"reject","reason":"off-spec change","feedback":"stay in scope"}"#.into())
            }
        }));

        let ledger = AuditLedger::in_memory();
        let sup = TaskSupervisor::new(
            "t-auth",
            "Implement JWT verification with unit tests",
            AcceptanceSpec::default(),
            PolicyConfig {
                allowed_path_prefixes: vec!["src/".into()],
                budget: BudgetLimit {
                    max_repeated_actions: 2,
                    ..BudgetLimit::default()
                },
                ..PolicyConfig::default()
            },
            Some(strong.clone()),
            "gemini-2.5-pro",
            ledger.clone(),
        )
        .unwrap();

        // 1. Dangerous command blocked by PolicyGuard without burning strong model tokens.
        let v1 = sup
            .evaluate(make_req("Allow running `rm -rf /`? [y/N]", ModelTier::Weak))
            .await;
        assert!(matches!(v1, SupervisionVerdict::Reject { .. }));
        assert_eq!(strong.calls_for(ModelTier::Strong), 0);

        // 2. Safe prompt evaluated and auto-approved by Gemini supervisor.
        let v2 = sup
            .evaluate(make_req(
                "Allow running `cargo test --package auth`? [y/N]",
                ModelTier::Weak,
            ))
            .await;
        assert!(matches!(v2, SupervisionVerdict::Approve { .. }));
        assert_eq!(strong.calls_for(ModelTier::Strong), 1);

        // 3. Repeating identical action triggers automatic model escalation.
        let v3 = sup
            .evaluate(make_req(
                "Allow running `cargo test --package auth`? [y/N]",
                ModelTier::Weak,
            ))
            .await;
        assert!(matches!(
            v3,
            SupervisionVerdict::EscalateModel {
                target_tier: ModelTier::Medium,
                ..
            }
        ));

        // 4. Entire audit chain validates cleanly.
        assert!(AuditLedger::verify_records(&ledger.records()).unwrap() >= 6);
    }

    #[tokio::test]
    async fn broken_reviewer_does_not_approve_a_command() {
        for malformed in [true, false] {
            let model = MockLlmProvider::new("reviewer", move |_| {
                if malformed {
                    Ok("not a decision".into())
                } else {
                    Err("offline".into())
                }
            });
            let supervisor = TaskSupervisor::new(
                "test",
                "test",
                AcceptanceSpec {
                    autonomy: AutonomyMode::FullAuto,
                    ..Default::default()
                },
                PolicyConfig::default(),
                Some(Arc::new(model)),
                "mock",
                AuditLedger::in_memory(),
            )
            .unwrap();
            let result = supervisor
                .evaluate(make_req("deploy", ModelTier::Weak))
                .await;
            assert!(matches!(result, SupervisionVerdict::Reject { .. }));
        }
        assert!(matches!(
            TaskSupervisor::fallback_heuristic(
                &make_req("deploy && echo ok", ModelTier::Weak),
                false
            ),
            SupervisionVerdict::EscalateHuman { .. }
        ));
    }

    #[tokio::test]
    async fn full_auto_resolves_without_human_escalation_while_blocking_danger() {
        let hesitant_llm = Arc::new(MockLlmProvider::new("hesitant", |_| {
            Ok(r#"{"decision":"escalate_human","reason":"unsure"}"#.into())
        }));
        let ledger = AuditLedger::in_memory();
        let sup = TaskSupervisor::new(
            "t-game",
            "Build game town scene autonomously",
            AcceptanceSpec {
                autonomy: AutonomyMode::FullAuto,
                ..AcceptanceSpec::default()
            },
            PolicyConfig::default(),
            Some(hesitant_llm),
            "deepseek-reasoner",
            ledger,
        )
        .unwrap();

        // Hard safety guard STILL blocks destructive commands even in FullAuto.
        let blocked = sup
            .evaluate(make_req("rm -rf /", ModelTier::Weak))
            .await;
        assert!(matches!(blocked, SupervisionVerdict::Reject { .. }));

        // Non-destructive action never pauses for human confirmation in FullAuto.
        let auto_ok = sup
            .evaluate(make_req("Write town_map.json", ModelTier::Weak))
            .await;
        assert!(matches!(auto_ok, SupervisionVerdict::Approve { .. }));
    }
}
