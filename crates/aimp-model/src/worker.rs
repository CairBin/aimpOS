use crate::provider::{ChatMessage, ModelError, StreamCallback};
use crate::router::ModelRouter;
use aimp_proto::{ActionKind, ModelTier, ProcessId, SupervisionRequest, SupervisionVerdict};
use async_trait::async_trait;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use regex::Regex;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;

pub const DEFAULT_APPROVAL_PATTERNS: &[&str] = &[
    r"(?i)\[y/n\]",
    r"(?i)\(y/n\)",
    r"(?i)approve\b.*\?",
    r"(?i)allow\b.*\?",
    r"(?i)proceed\b.*\?",
    r"(?i)confirm\b.*\?",
];

/// Strips ANSI CSI/OSC terminal escape codes so colored TUI prompts match cleanly.
pub fn strip_ansi_codes(input: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| {
        Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))")
            .expect("valid ANSI regex")
    });
    re.replace_all(input, "").into_owned()
}

#[async_trait]
pub trait ApprovalHandler: Send + Sync {
    async fn evaluate(&self, request: SupervisionRequest) -> SupervisionVerdict;
}

#[derive(Debug, Clone)]
pub struct WorkerContext {
    pub graph_id: Uuid,
    pub task_id: String,
    pub process_id: ProcessId,
    pub model_tier: ModelTier,
    pub allow_escalation: bool,
    pub workdir: Option<String>,
    /// Hard per-task token cap across continuations & auto-rework rounds (0 = unlimited).
    pub max_tokens_budget: u64,
}

#[derive(Debug, Clone)]
pub struct ModelUsageEvent {
    pub provider: String,
    pub model: String,
    pub tier: ModelTier,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
}

#[derive(Debug, Clone)]
pub struct WorkerOutput {
    pub content: String,
    pub tokens_used: u64,
    pub active_tier: ModelTier,
    pub escalated: bool,
    pub transcript: Vec<String>,
    pub usage_events: Vec<ModelUsageEvent>,
}

fn tail_utf8_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    s.chars().skip(total - max_chars).collect()
}

/// Direct LLM API worker backed by `ModelRouter` and `ApprovalHandler`.
pub struct LlmApiWorker {
    pub router: ModelRouter,
}

impl LlmApiWorker {
    pub fn new(router: ModelRouter) -> Self {
        Self { router }
    }

    pub async fn run(
        &self,
        ctx: &WorkerContext,
        system_prompt: &str,
        prompt: &str,
        supervisor: Option<Arc<dyn ApprovalHandler>>,
    ) -> Result<WorkerOutput, ModelError> {
        self.run_with_stream(ctx, system_prompt, prompt, supervisor, None)
            .await
    }

    pub async fn run_with_stream(
        &self,
        ctx: &WorkerContext,
        system_prompt: &str,
        prompt: &str,
        supervisor: Option<Arc<dyn ApprovalHandler>>,
        on_stream_line: Option<StreamCallback>,
    ) -> Result<WorkerOutput, ModelError> {
        let start = Instant::now();
        let mut messages = vec![ChatMessage::system(system_prompt), ChatMessage::user(prompt)];
        let mut current_tier = ctx.model_tier;
        let mut total_tokens = 0u64;
        let mut escalated = false;
        let mut transcript = Vec::new();
        let mut usage_events = Vec::new();
        const MAX_REWORK_ROUNDS: usize = 2;
        const MAX_CONTINUATIONS: usize = 3;

        // Batch raw SSE token deltas into readable log chunks (~72 chars or newline).
        let delta_cb: Option<StreamCallback> = on_stream_line.map(|line_cb| {
            let buf = Arc::new(std::sync::Mutex::new(String::new()));
            let cb: StreamCallback = Arc::new(move |delta: &str| {
                let mut guard = buf.lock().unwrap();
                guard.push_str(delta);
                while let Some(nl) = guard.find('\n') {
                    let line = guard[..nl].trim().to_string();
                    guard.drain(..=nl);
                    if !line.is_empty() {
                        line_cb(&line);
                    }
                }
                if guard.chars().count() >= 72 {
                    let flushed = std::mem::take(&mut *guard);
                    let trimmed = flushed.trim();
                    if !trimmed.is_empty() {
                        line_cb(trimmed);
                    }
                }
            });
            cb
        });

        for round in 0..=MAX_REWORK_ROUNDS {
            let outcome = self
                .router
                .execute_with_escalation_stream(
                    current_tier,
                    ctx.allow_escalation,
                    messages.clone(),
                    delta_cb.clone(),
                    |resp| {
                        let has_content = !resp.content.trim().is_empty();
                        let has_reasoning = resp
                            .reasoning_content
                            .as_deref()
                            .is_some_and(|r| !r.trim().is_empty());
                        if !has_content && !has_reasoning {
                            Err("empty model output".into())
                        } else {
                            Ok(())
                        }
                    },
                )
                .await?;

            total_tokens += outcome.total_tokens;
            escalated |= outcome.escalated || outcome.final_tier > ctx.model_tier;
            current_tier = outcome.final_tier;
            for a in &outcome.attempts {
                transcript.push(format!(
                    "round={} {:?} ({}) -> ok={}",
                    round + 1,
                    a.tier,
                    a.model,
                    a.succeeded
                ));
                if a.prompt_tokens > 0 || a.completion_tokens > 0 {
                    usage_events.push(ModelUsageEvent {
                        provider: a.provider.clone(),
                        model: a.model.clone(),
                        tier: a.tier,
                        prompt_tokens: a.prompt_tokens,
                        completion_tokens: a.completion_tokens,
                        latency_ms: a.latency_ms,
                    });
                }
            }

            // Auto-continuation when provider signals length truncation (`finish_reason == "length"`
            // or `"max_tokens"`): stitch only the remaining tail instead of burning a full rewrite.
            let mut truncated = outcome.response.is_truncated();
            let mut assembled = outcome.response.content;
            let mut worker_model = outcome.response.model;
            let mut cont_hops = 0usize;

            // Reasoning-only recovery: if a reasoning model spent its entire output budget in
            // `reasoning_content` without emitting final `content`, NEVER submit planning monologue
            // as the deliverable. Trigger a focused finalize call that outputs ONLY the deliverable.
            if assembled.trim().is_empty() {
                if let Some(reasoning) = outcome.response.reasoning_content.as_deref() {
                    let plan_hint = tail_utf8_chars(reasoning, 1200);
                    transcript.push(format!(
                        "round={} reasoning-only output detected; requesting direct final deliverable",
                        round + 1
                    ));
                    let finalize_messages = vec![
                        ChatMessage::system(system_prompt),
                        ChatMessage::user(prompt),
                        ChatMessage::user(format!(
                            "Your previous attempt spent its token budget on internal reasoning without emitting the final deliverable.\nBrief notes from your plan:\n{plan_hint}\n\nSTOP planning or narrating intent. Immediately output ONLY the complete, ready-to-use final deliverable now (e.g. full <!DOCTYPE html>...</html> code or final Markdown/code)."
                        )),
                    ];
                    if let Ok((fin_resp, _)) = self
                        .router
                        .complete_tier_stream(current_tier, finalize_messages, delta_cb.clone())
                        .await
                    {
                        total_tokens += fin_resp.prompt_tokens + fin_resp.completion_tokens;
                        worker_model = fin_resp.model.clone();
                        if fin_resp.prompt_tokens > 0 || fin_resp.completion_tokens > 0 {
                            usage_events.push(ModelUsageEvent {
                                provider: fin_resp.provider.clone(),
                                model: fin_resp.model.clone(),
                                tier: current_tier,
                                prompt_tokens: fin_resp.prompt_tokens,
                                completion_tokens: fin_resp.completion_tokens,
                                latency_ms: fin_resp.latency_ms,
                            });
                        }
                        if !fin_resp.content.trim().is_empty() {
                            truncated = fin_resp.is_truncated();
                            assembled = fin_resp.content;
                        }
                    }
                }
            }

            if assembled.trim().is_empty() {
                if round < MAX_REWORK_ROUNDS {
                    transcript.push(format!(
                        "round={} produced no final deliverable content; retrying with concise output directive",
                        round + 1
                    ));
                    messages.push(ChatMessage::user(
                        "Your previous turn produced no final deliverable content (only internal reasoning or empty text). Keep thinking minimal and output the complete, concrete final deliverable directly.",
                    ));
                    if ctx.allow_escalation {
                        if let Some(next_tier) = current_tier.escalate() {
                            current_tier = next_tier;
                            escalated = true;
                        }
                    }
                    continue;
                }
                return Err(ModelError::ValidationFailed(
                    "model produced only reasoning without final deliverable content".into(),
                ));
            }

            while truncated && cont_hops < MAX_CONTINUATIONS {
                if ctx.max_tokens_budget > 0 && total_tokens >= ctx.max_tokens_budget {
                    transcript.push(format!(
                        "continuation halted by hard token budget ({} >= {})",
                        total_tokens, ctx.max_tokens_budget
                    ));
                    break;
                }
                cont_hops += 1;
                let tail = tail_utf8_chars(&assembled, 2400);
                let cont_messages = vec![
                    ChatMessage::system(system_prompt),
                    ChatMessage::user(prompt),
                    ChatMessage::assistant(tail),
                    ChatMessage::user(
                        "Your previous output was truncated due to max_tokens. Continue seamlessly from the EXACT next character after the snippet above to complete the deliverable (including closing code fences/tags like </html>). Do NOT repeat text already written.",
                    ),
                ];
                match self
                    .router
                    .complete_tier_stream(current_tier, cont_messages, delta_cb.clone())
                    .await
                {
                    Ok((cont_resp, _)) => {
                        let cont_tokens = cont_resp.prompt_tokens + cont_resp.completion_tokens;
                        total_tokens += cont_tokens;
                        worker_model = cont_resp.model.clone();
                        transcript.push(format!(
                            "round={} continue#{} {:?} ({}) -> finish={:?}",
                            round + 1,
                            cont_hops,
                            current_tier,
                            cont_resp.model,
                            cont_resp.finish_reason
                        ));
                        if cont_resp.prompt_tokens > 0 || cont_resp.completion_tokens > 0 {
                            usage_events.push(ModelUsageEvent {
                                provider: cont_resp.provider.clone(),
                                model: cont_resp.model.clone(),
                                tier: current_tier,
                                prompt_tokens: cont_resp.prompt_tokens,
                                completion_tokens: cont_resp.completion_tokens,
                                latency_ms: cont_resp.latency_ms,
                            });
                        }
                        if cont_resp.content.is_empty() {
                            break;
                        }
                        let trimmed_chunk = cont_resp.content.trim();
                        let recent_window = tail_utf8_chars(&assembled, 4000);
                        if trimmed_chunk.len() >= 64 && recent_window.contains(trimmed_chunk) {
                            transcript.push(format!(
                                "continuation halted: repeated tail detected at hop {cont_hops}"
                            ));
                            break;
                        }
                        assembled.push_str(&cont_resp.content);
                        truncated = cont_resp.is_truncated();
                    }
                    Err(err) => {
                        warn!(
                            task = %ctx.task_id,
                            hop = cont_hops,
                            %err,
                            "continuation call failed; proceeding with assembled output"
                        );
                        break;
                    }
                }
            }

            let Some(sup) = supervisor.as_ref() else {
                return Ok(WorkerOutput {
                    content: assembled,
                    tokens_used: total_tokens,
                    active_tier: current_tier,
                    escalated,
                    transcript,
                    usage_events,
                });
            };

            let req = SupervisionRequest {
                request_id: Uuid::new_v4(),
                graph_id: ctx.graph_id,
                task_id: ctx.task_id.clone(),
                process_id: ctx.process_id,
                worker_model,
                active_tier: current_tier,
                action_kind: ActionKind::TaskCompletion,
                payload: assembled.clone(),
                target_paths: vec![],
                diff_preview: None,
                tokens_used: total_tokens,
                elapsed_secs: start.elapsed().as_secs(),
            };

            match sup.evaluate(req).await {
                SupervisionVerdict::Approve { .. } => {
                    return Ok(WorkerOutput {
                        content: assembled,
                        tokens_used: total_tokens,
                        active_tier: current_tier,
                        escalated,
                        transcript,
                        usage_events,
                    });
                }
                SupervisionVerdict::Reject { reason, feedback } if round < MAX_REWORK_ROUNDS => {
                    if ctx.max_tokens_budget > 0 && total_tokens >= ctx.max_tokens_budget {
                        return Err(ModelError::Terminated(format!(
                            "hard token budget exhausted ({} >= {}) before rework: {}",
                            total_tokens, ctx.max_tokens_budget, reason
                        )));
                    }
                    transcript.push(format!("supervisor rejected round {}: {}", round + 1, reason));
                    messages.push(ChatMessage::assistant(assembled));
                    messages.push(ChatMessage::user(format!(
                        "Supervisor review rejected your previous deliverable.\nReason: {reason}\nRequired fixes: {feedback}\n\nPlease output a complete, concise, revised final deliverable addressing every issue cleanly without truncation."
                    )));
                    if ctx.allow_escalation {
                        if let Some(next_tier) = current_tier.escalate() {
                            current_tier = next_tier;
                            escalated = true;
                        }
                    }
                }
                SupervisionVerdict::EscalateModel {
                    reason,
                    target_tier,
                } if round < MAX_REWORK_ROUNDS => {
                    if ctx.max_tokens_budget > 0 && total_tokens >= ctx.max_tokens_budget {
                        return Err(ModelError::Terminated(format!(
                            "hard token budget exhausted ({} >= {}) before model escalation: {}",
                            total_tokens, ctx.max_tokens_budget, reason
                        )));
                    }
                    transcript.push(format!(
                        "supervisor escalated round {} to {:?}: {}",
                        round + 1,
                        target_tier,
                        reason
                    ));
                    current_tier = target_tier;
                    escalated = true;
                    messages.push(ChatMessage::assistant(assembled));
                    messages.push(ChatMessage::user(format!(
                        "Supervisor escalated this task ({reason}). Produce a complete, verified final deliverable."
                    )));
                }
                SupervisionVerdict::Intervene {
                    reason,
                    inject_input,
                } if round < MAX_REWORK_ROUNDS => {
                    if ctx.max_tokens_budget > 0 && total_tokens >= ctx.max_tokens_budget {
                        return Err(ModelError::Terminated(format!(
                            "hard token budget exhausted ({} >= {}) before intervention: {}",
                            total_tokens, ctx.max_tokens_budget, reason
                        )));
                    }
                    transcript.push(format!("supervisor intervened round {}: {}", round + 1, reason));
                    messages.push(ChatMessage::assistant(assembled));
                    messages.push(ChatMessage::user(inject_input));
                }
                SupervisionVerdict::Terminate { reason }
                    if round < MAX_REWORK_ROUNDS && !is_hard_supervisor_termination(&reason) =>
                {
                    if ctx.max_tokens_budget > 0 && total_tokens >= ctx.max_tokens_budget {
                        return Err(ModelError::Terminated(format!(
                            "hard token budget exhausted ({} >= {}) before rework: {}",
                            total_tokens, ctx.max_tokens_budget, reason
                        )));
                    }
                    transcript.push(format!(
                        "supervisor returned quality termination on round {}; converting to rework: {}",
                        round + 1,
                        reason
                    ));
                    messages.push(ChatMessage::assistant(assembled));
                    messages.push(ChatMessage::user(format!(
                        "Supervisor review rejected your previous deliverable.\nReason: {reason}\n\nDo NOT output planning prose or intent statements. Output the complete, concrete final deliverable directly now."
                    )));
                    if ctx.allow_escalation {
                        if let Some(next_tier) = current_tier.escalate() {
                            current_tier = next_tier;
                            escalated = true;
                        }
                    }
                }
                SupervisionVerdict::Terminate { reason }
                | SupervisionVerdict::Reject { reason, .. }
                | SupervisionVerdict::EscalateHuman { reason }
                | SupervisionVerdict::EscalateModel { reason, .. }
                | SupervisionVerdict::Intervene { reason, .. } => {
                    return Err(ModelError::Terminated(reason));
                }
            }
        }

        Err(ModelError::Terminated(
            "exhausted supervisor auto-rework rounds".into(),
        ))
    }
}

fn is_hard_supervisor_termination(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    [
        "security policy",
        "dangerous action",
        "out-of-scope path",
        "token budget exceeded",
        "duration budget exceeded",
        "infinite loop",
        "stall detected",
        "unauthorized",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Hosts external interactive Coding Agent CLIs (e.g. Codex, Claude Code, Gemini CLI)
/// inside a real cross-platform pseudo-terminal (`portable-pty`: ConPTY on Windows, POSIX PTY
/// on Linux/macOS), strips ANSI escape codes to intercept confirmation prompts reliably,
/// queries the Supervisor, and writes the approved/intervened response back into the PTY.
pub struct CliPtyWorker {
    patterns: Vec<Regex>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaExhaustedInfo {
    pub retry_after_secs: u64,
    pub reason: String,
}

/// Detects upstream API or CLI subscription quota/rate-limit exhaustion (e.g. Codex 5h/1w
/// usage limit, Gemini/OpenAI 429, DeepSeek 402 insufficient balance) and extracts a
/// recommended cooldown duration in seconds (default 1800s when no duration is stated).
pub fn detect_quota_exhaustion(text: &str) -> Option<QuotaExhaustedInfo> {
    let clean = strip_ansi_codes(text);
    let lower = clean.to_ascii_lowercase();
    let markers = [
        "usage limit",
        "rate limit",
        "rate_limit",
        "quota exceeded",
        "insufficient_quota",
        "insufficient balance",
        "balance is insufficient",
        "credit balance is too low",
        "too many requests",
        "status: 429",
        "error (429)",
        "http 429",
        "status: 402",
        "error (402)",
        "http 402",
        "you've hit your",
        "hit your limit",
        "try again in",
        "tierunavailable",
        "no endpoint registered",
    ];
    let matched = markers.iter().find(|&&m| lower.contains(m))?;
    let retry_after_secs = parse_retry_after_secs(&lower).unwrap_or(1800);
    let snippet: String = clean
        .lines()
        .find(|l| {
            let ll = l.to_ascii_lowercase();
            markers.iter().any(|m| ll.contains(m))
        })
        .unwrap_or(&clean)
        .trim()
        .chars()
        .take(180)
        .collect();
    Some(QuotaExhaustedInfo {
        retry_after_secs,
        reason: if snippet.is_empty() {
            format!("quota/rate limit detected ({matched})")
        } else {
            snippet
        },
    })
}

fn parse_retry_after_secs(lower: &str) -> Option<u64> {
    // Match patterns like "in 3 hours", "in 45 minutes", "in 120 seconds", "3h", "5h", "30m".
    let re = Regex::new(
        r"(?i)(?:in|after|wait)\s+(\d+)\s*(hours?|hrs?|h\b|minutes?|mins?|m\b|seconds?|secs?|s\b)",
    )
    .ok()?;
    if let Some(caps) = re.captures(lower) {
        let num = caps.get(1)?.as_str().parse::<u64>().ok()?;
        let unit = caps.get(2)?.as_str();
        let secs = if unit.starts_with('h') {
            num.saturating_mul(3600)
        } else if unit.starts_with('m') {
            num.saturating_mul(60)
        } else {
            num
        };
        return Some(secs.clamp(30, 7 * 86_400));
    }
    let re_compact = Regex::new(r"(?i)\b(\d+)\s*(hours?|hrs?|minutes?|mins?)\b").ok()?;
    if let Some(caps) = re_compact.captures(lower) {
        let num = caps.get(1)?.as_str().parse::<u64>().ok()?;
        let unit = caps.get(2)?.as_str();
        let secs = if unit.starts_with('h') {
            num.saturating_mul(3600)
        } else {
            num.saturating_mul(60)
        };
        return Some(secs.clamp(30, 7 * 86_400));
    }
    None
}

/// Resolves a CLI executable for PTY / piped launch.
/// On Windows, npm-installed CLIs (e.g. `codex`, `claude`, `gemini`) ship as `.cmd`/`.bat` shims;
/// this helper detects `.cmd`/`.bat` files in `PATH` and wraps them via `cmd.exe /C` automatically.
pub fn resolve_cli_program_for_pty(program: &str, args: &[String]) -> (String, Vec<String>) {
    let trimmed = program.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        let mut wrapped = vec!["/C".to_string(), trimmed.to_string()];
        wrapped.extend(args.iter().cloned());
        return ("cmd.exe".to_string(), wrapped);
    }

    #[cfg(target_os = "windows")]
    {
        if !trimmed.contains('\\') && !trimmed.contains('/') && !lower.ends_with(".exe") {
            if let Ok(path_var) = std::env::var("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    if dir.join(format!("{trimmed}.exe")).is_file() {
                        return (trimmed.to_string(), args.to_vec());
                    }
                    for ext in [".cmd", ".bat"] {
                        let candidate = dir.join(format!("{trimmed}{ext}"));
                        if candidate.is_file() {
                            let mut wrapped = vec![
                                "/C".to_string(),
                                candidate.to_string_lossy().into_owned(),
                            ];
                            wrapped.extend(args.iter().cloned());
                            return ("cmd.exe".to_string(), wrapped);
                        }
                    }
                }
            }
        }
    }

    (trimmed.to_string(), args.to_vec())
}

impl CliPtyWorker {
    pub fn new(custom_patterns: &[String]) -> Result<Self, regex::Error> {
        let raw: Vec<&str> = if custom_patterns.is_empty() {
            DEFAULT_APPROVAL_PATTERNS.to_vec()
        } else {
            custom_patterns.iter().map(String::as_str).collect()
        };
        let mut patterns = Vec::with_capacity(raw.len());
        for p in raw {
            patterns.push(Regex::new(p)?);
        }
        Ok(Self { patterns })
    }

    pub fn is_approval_prompt(&self, line: &str) -> bool {
        let clean = strip_ansi_codes(line);
        self.patterns.iter().any(|re| re.is_match(&clean))
    }

    /// Drives an arbitrary reader/writer stream pair (used by both PTY/piped processes and tests).
    pub async fn drive_io<R, W>(
        &self,
        ctx: &WorkerContext,
        worker_label: &str,
        reader: R,
        mut writer: W,
        initial_prompt: Option<&str>,
        supervisor: Arc<dyn ApprovalHandler>,
    ) -> Result<WorkerOutput, ModelError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let start = Instant::now();
        if let Some(prompt) = initial_prompt {
            writer.write_all(prompt.as_bytes()).await?;
            if !prompt.ends_with('\n') {
                writer.write_all(b"\n").await?;
            }
            writer.flush().await?;
        }

        let mut lines = reader.lines();
        let mut transcript = Vec::new();
        let mut output_lines = Vec::new();

        while let Some(raw_line) = lines.next_line().await? {
            let line = strip_ansi_codes(&raw_line)
                .trim_end_matches('\r')
                .to_string();
            if line.trim().is_empty() {
                continue;
            }
            transcript.push(format!("worker> {line}"));
            output_lines.push(line.clone());

            if self.is_approval_prompt(&line) {
                let req = SupervisionRequest {
                    request_id: Uuid::new_v4(),
                    graph_id: ctx.graph_id,
                    task_id: ctx.task_id.clone(),
                    process_id: ctx.process_id,
                    worker_model: worker_label.to_string(),
                    active_tier: ctx.model_tier,
                    action_kind: ActionKind::CliApprovalPrompt,
                    payload: line.clone(),
                    target_paths: vec![],
                    diff_preview: None,
                    tokens_used: 0,
                    elapsed_secs: start.elapsed().as_secs(),
                };
                let verdict = supervisor.evaluate(req).await;
                match verdict {
                    SupervisionVerdict::Approve {
                        reason,
                        stdin_response,
                    } => {
                        let reply = stdin_response.unwrap_or_else(|| "y".into());
                        transcript.push(format!("supervisor[APPROVE]> {reply} ({reason})"));
                        writer.write_all(reply.as_bytes()).await?;
                        if !reply.ends_with('\n') {
                            writer.write_all(b"\n").await?;
                        }
                        writer.flush().await?;
                    }
                    SupervisionVerdict::Reject { reason, feedback } => {
                        transcript.push(format!("supervisor[REJECT]> n ({reason}: {feedback})"));
                        writer.write_all(b"n\n").await?;
                        writer.flush().await?;
                    }
                    SupervisionVerdict::Intervene {
                        reason,
                        inject_input,
                    } => {
                        transcript.push(format!(
                            "supervisor[INTERVENE]> {inject_input} ({reason})"
                        ));
                        writer.write_all(inject_input.as_bytes()).await?;
                        if !inject_input.ends_with('\n') {
                            writer.write_all(b"\n").await?;
                        }
                        writer.flush().await?;
                    }
                    SupervisionVerdict::Terminate { reason }
                    | SupervisionVerdict::EscalateHuman { reason } => {
                        transcript.push(format!("supervisor[TERMINATE]> {reason}"));
                        return Err(ModelError::Terminated(reason));
                    }
                    SupervisionVerdict::EscalateModel { reason, .. } => {
                        transcript.push(format!("supervisor[ESCALATE]> {reason}"));
                        return Err(ModelError::Terminated(format!("escalated: {reason}")));
                    }
                }
            }
        }

        Ok(WorkerOutput {
            content: output_lines.join("\n"),
            tokens_used: 0,
            active_tier: ctx.model_tier,
            escalated: false,
            transcript,
            usage_events: Vec::new(),
        })
    }

    /// Launches the external CLI inside a real `portable-pty` pseudo-terminal (ConPTY on Windows,
    /// POSIX PTY on Unix), falling back gracefully to piped stdio if PTY allocation fails.
    pub async fn run_process(
        &self,
        ctx: &WorkerContext,
        program: &str,
        args: &[String],
        initial_prompt: Option<&str>,
        supervisor: Arc<dyn ApprovalHandler>,
    ) -> Result<WorkerOutput, ModelError> {
        match self
            .run_in_pty(ctx, program, args, initial_prompt, supervisor.clone())
            .await
        {
            Ok(out) => Ok(out),
            Err(ModelError::Terminated(reason)) => Err(ModelError::Terminated(reason)),
            Err(pty_err) => {
                warn!("PTY launch fallback to piped stdio for `{program}`: {pty_err}");
                self.run_piped(ctx, program, args, initial_prompt, supervisor)
                    .await
            }
        }
    }

    async fn run_in_pty(
        &self,
        ctx: &WorkerContext,
        program: &str,
        args: &[String],
        initial_prompt: Option<&str>,
        supervisor: Arc<dyn ApprovalHandler>,
    ) -> Result<WorkerOutput, ModelError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 32,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| ModelError::Io(std::io::Error::other(e.to_string())))?;

        let (resolved_bin, resolved_args) = resolve_cli_program_for_pty(program, args);
        let mut cmd = CommandBuilder::new(&resolved_bin);
        for a in &resolved_args {
            cmd.arg(a);
        }
        if let Some(wd) = &ctx.workdir {
            cmd.cwd(wd);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| ModelError::Io(std::io::Error::other(e.to_string())))?;
        struct KillOnDrop(Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                if let Some(killer) = self.0.as_mut() {
                    let _ = killer.kill();
                }
            }
        }
        let mut killer = KillOnDrop(Some(child.clone_killer()));
        // Drop slave in parent so reader receives EOF when child exits.
        drop(pair.slave);

        let mut pty_reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| ModelError::Io(std::io::Error::other(e.to_string())))?;
        let mut pty_writer = pair
            .master
            .take_writer()
            .map_err(|e| ModelError::Io(std::io::Error::other(e.to_string())))?;

        // On Windows ConPTY, `pty_reader` only sees EOF once `pair.master` is dropped
        // (calling ClosePseudoConsole) after the child exits. Wait in a blocking task
        // and drop `pair.master` immediately upon child exit.
        let master = pair.master;
        let child_waiter = tokio::task::spawn_blocking(move || {
            let _ = child.wait();
            drop(master);
        });

        let (out_r, mut out_w) = tokio::io::duplex(8192);
        let (mut in_r, in_w) = tokio::io::duplex(4096);

        // Blocking reader thread pumping PTY master bytes into async duplex stream.
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            loop {
                match pty_reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = buf[..n].to_vec();
                        if rt_handle.block_on(out_w.write_all(&chunk)).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Blocking writer thread forwarding Supervisor replies into PTY master writer.
        let rt_handle2 = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            loop {
                match rt_handle2.block_on(in_r.read(&mut buf)) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if pty_writer.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = pty_writer.flush();
                    }
                }
            }
        });

        let result = self
            .drive_io(
                ctx,
                program,
                BufReader::new(out_r),
                in_w,
                initial_prompt,
                supervisor,
            )
            .await;

        if result.is_err() {
            drop(killer);
            let _ = child_waiter.await;
        } else {
            let _ = child_waiter.await;
            killer.0 = None;
        }

        result
    }

    async fn run_piped(
        &self,
        ctx: &WorkerContext,
        program: &str,
        args: &[String],
        initial_prompt: Option<&str>,
        supervisor: Arc<dyn ApprovalHandler>,
    ) -> Result<WorkerOutput, ModelError> {
        let (resolved_bin, resolved_args) = resolve_cli_program_for_pty(program, args);
        let mut cmd = Command::new(&resolved_bin);
        cmd.args(&resolved_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(wd) = &ctx.workdir {
            cmd.current_dir(wd);
        }

        let mut child = cmd.kill_on_drop(true).spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");

        let result = self
            .drive_io(
                ctx,
                program,
                BufReader::new(stdout),
                stdin,
                initial_prompt,
                supervisor,
            )
            .await;

        if result.is_err() {
            let _ = child.kill().await;
        } else {
            let _ = child.wait().await;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    struct AutoApproveSafe;

    #[async_trait]
    impl ApprovalHandler for AutoApproveSafe {
        async fn evaluate(&self, request: SupervisionRequest) -> SupervisionVerdict {
            if request.payload.contains("rm -rf") {
                SupervisionVerdict::Reject {
                    reason: "dangerous command".into(),
                    feedback: "do not delete root".into(),
                }
            } else {
                SupervisionVerdict::Approve {
                    reason: "safe test command".into(),
                    stdin_response: Some("y".into()),
                }
            }
        }
    }

    #[test]
    fn strips_ansi_escape_codes_before_matching_approval_prompts() {
        let worker = CliPtyWorker::new(&[]).unwrap();
        let colored = "\x1b[1;33mAllow running `cargo test`? [y/N]\x1b[0m";
        assert_eq!(
            strip_ansi_codes(colored),
            "Allow running `cargo test`? [y/N]"
        );
        assert!(worker.is_approval_prompt(colored));
    }

    #[tokio::test]
    async fn cli_worker_intercepts_approval_prompts_and_replies_via_stdin() {
        let (worker_out_r, mut fake_cli_out_w) = tokio::io::duplex(1024);
        let (mut fake_cli_in_r, worker_in_w) = tokio::io::duplex(1024);

        let cli_sim = tokio::spawn(async move {
            let mut in_lines = BufReader::new(&mut fake_cli_in_r).lines();

            fake_cli_out_w
                .write_all(b"\x1b[33mAllow running `cargo test`? [y/N]\x1b[0m\n")
                .await
                .unwrap();
            let ans1 = in_lines.next_line().await.unwrap().unwrap();
            assert_eq!(ans1, "y");

            fake_cli_out_w
                .write_all(b"Allow running `rm -rf /`? [y/N]\n")
                .await
                .unwrap();
            let ans2 = in_lines.next_line().await.unwrap().unwrap();
            assert_eq!(ans2, "n");

            fake_cli_out_w
                .write_all(b"DONE: tests passed safely\n")
                .await
                .unwrap();
            drop(fake_cli_out_w);
        });

        let worker = CliPtyWorker::new(&[]).unwrap();
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-cli".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Weak,
            allow_escalation: true,
            workdir: None,
            max_tokens_budget: 64_000,
        };

        let out = worker
            .drive_io(
                &ctx,
                "codex-cli",
                BufReader::new(worker_out_r),
                worker_in_w,
                None,
                Arc::new(AutoApproveSafe),
            )
            .await
            .unwrap();

        cli_sim.await.unwrap();
        assert!(out.content.contains("DONE: tests passed safely"));
        assert!(out.transcript.iter().any(|l| l.contains("APPROVE")));
        assert!(out.transcript.iter().any(|l| l.contains("REJECT")));
    }

    #[tokio::test]
    async fn real_pty_executes_host_command_and_captures_output() {
        let worker = CliPtyWorker::new(&[]).unwrap();
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-pty".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Weak,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 64_000,
        };
        let (prog, args) = if cfg!(windows) {
            ("cmd", vec!["/C".into(), "echo PTY_BRIDGE_OK".into()])
        } else {
            ("sh", vec!["-c".into(), "echo PTY_BRIDGE_OK".into()])
        };
        let out = worker
            .run_process(&ctx, prog, &args, None, Arc::new(AutoApproveSafe))
            .await
            .unwrap();
        assert!(
            out.content.contains("PTY_BRIDGE_OK"),
            "unexpected PTY output: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn llm_worker_auto_continues_truncated_output_seamlessly() {
        use crate::provider::MockLlmProvider;
        use crate::router::TierEndpoint;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mock = Arc::new(MockLlmProvider::new("mock-cont", move |_| {
            let n = c.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok("<!DOCTYPE html><html><body><h1>Pixel<<AIMP_TRUNCATED>>".into())
            } else {
                Ok(" Town</h1></body></html>".into())
            }
        }));

        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Medium,
            provider: mock,
            model_name: "mock-chat".into(),
            max_rpm: 60,
        });

        let worker = LlmApiWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-html".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Medium,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 64_000,
        };

        let out = worker
            .run(&ctx, "Write HTML", "Make game", Some(Arc::new(AutoApproveSafe)))
            .await
            .unwrap();
        assert_eq!(out.content, "<!DOCTYPE html><html><body><h1>Pixel Town</h1></body></html>");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(out.transcript.iter().any(|t| t.contains("continue#1")));
    }

    #[tokio::test]
    async fn llm_worker_enforces_hard_token_budget_on_rework() {
        use crate::provider::MockLlmProvider;
        use crate::router::TierEndpoint;

        struct AlwaysReject;
        #[async_trait]
        impl ApprovalHandler for AlwaysReject {
            async fn evaluate(&self, _req: SupervisionRequest) -> SupervisionVerdict {
                SupervisionVerdict::Reject {
                    reason: "needs polish".into(),
                    feedback: "revise".into(),
                }
            }
        }

        let mock = Arc::new(MockLlmProvider::new("mock-budget", |_| {
            Ok("some lengthy draft text exceeding tiny token budget".into())
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            provider: mock,
            model_name: "mock-weak".into(),
            max_rpm: 60,
        });

        let worker = LlmApiWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-budget".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Weak,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 5,
        };

        let err = worker
            .run(&ctx, "sys", "prompt", Some(Arc::new(AlwaysReject)))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("hard token budget exhausted"));
    }

    #[test]
    fn phase14_resolves_cmd_shims_and_parses_openai_sse_lines() {
        let (bin, args) = resolve_cli_program_for_pty("codex.cmd", &["exec".into(), "--full-auto".into()]);
        assert_eq!(bin, "cmd.exe");
        assert_eq!(args, vec!["/C", "codex.cmd", "exec", "--full-auto"]);

        let sse_delta = r#"data: {"choices":[{"delta":{"content":"hello "},"finish_reason":null}]}"#;
        let ev1 = crate::provider::parse_openai_sse_line(sse_delta).unwrap();
        assert_eq!(ev1.delta.as_deref(), Some("hello "));
        assert!(ev1.finish_reason.is_none());
        assert!(ev1.prompt_tokens.is_none() && ev1.completion_tokens.is_none());

        let sse_usage = r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":120,"completion_tokens":45}}"#;
        let ev2 = crate::provider::parse_openai_sse_line(sse_usage).unwrap();
        assert!(ev2.delta.is_none());
        assert_eq!(ev2.finish_reason.as_deref(), Some("stop"));
        assert_eq!(ev2.prompt_tokens, Some(120));
        assert_eq!(ev2.completion_tokens, Some(45));

        assert!(crate::provider::parse_openai_sse_line("data: [DONE]").is_none());

        let q1 = detect_quota_exhaustion("You've hit your usage limit. Try again in 3 hours.")
            .expect("should detect Codex 3h usage limit");
        assert_eq!(q1.retry_after_secs, 3 * 3600);

        let q2 = detect_quota_exhaustion("provider returned error (402): Insufficient Balance")
            .expect("should detect DeepSeek 402");
        assert_eq!(q2.retry_after_secs, 1800);

        let q3 = detect_quota_exhaustion("Rate limit reached, please wait 45 minutes.")
            .expect("should detect 45m cooldown");
        assert_eq!(q3.retry_after_secs, 45 * 60);

        assert!(detect_quota_exhaustion("cargo test: 61 passed; 0 failed").is_none());
    }

    #[tokio::test]
    async fn llm_worker_halts_repetitive_continuation_loop_and_keeps_valid_output() {
        let call_n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let repeated_chunk =
            "Section 1: valid architecture details that should not be repeated verbatim over and over.";
        let c = call_n.clone();
        let mock = Arc::new(crate::MockLlmProvider::new("mock-repeat", move |_req| {
            let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                Ok(format!("{repeated_chunk}<<AIMP_TRUNCATED>>"))
            } else {
                // Model stuck repeating the exact same segment forever.
                Ok(format!("{repeated_chunk}<<AIMP_TRUNCATED>>"))
            }
        }));

        let router = ModelRouter::new();
        router.register(crate::TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-flash".into(),
            provider: mock,
            max_rpm: 60,
        });
        let worker = LlmApiWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-repeat".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Weak,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 0,
        };
        let out = worker.run(&ctx, "sys", "prompt", None).await.unwrap();
        assert_eq!(out.content, repeated_chunk);
        assert!(out
            .transcript
            .iter()
            .any(|l| l.contains("repeated tail detected")));
        assert_eq!(call_n.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn llm_worker_recovers_from_reasoning_only_output_via_finalize_turn() {
        let call_n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_max = Arc::new(std::sync::Mutex::new(Vec::<Option<u32>>::new()));
        let c = call_n.clone();
        let m = seen_max.clone();
        let mock = Arc::new(crate::MockLlmProvider::new("mock-reasoning", move |req| {
            m.lock().unwrap().push(req.max_tokens);
            let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                Ok("<<AIMP_REASONING_ONLY>>I need to write out the entire pelican-bike.html file carefully...".into())
            } else {
                Ok("<!DOCTYPE html><html><body><svg><text>Pelican</text></svg></body></html>".into())
            }
        }));

        let router = ModelRouter::new();
        router.register(crate::TierEndpoint {
            tier: ModelTier::Strong,
            model_name: "deepseek-v4-pro".into(),
            provider: mock,
            max_rpm: 60,
        });
        let worker = LlmApiWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-pelican".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Strong,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 0,
        };
        let out = worker.run(&ctx, "sys", "draw pelican", None).await.unwrap();
        assert!(out.content.contains("<!DOCTYPE html>"));
        assert!(!out.content.contains("I need to write out"));
        assert_eq!(seen_max.lock().unwrap()[0], Some(32_768));
        assert!(out
            .transcript
            .iter()
            .any(|l| l.contains("reasoning-only output detected")));
    }

    #[tokio::test]
    async fn llm_worker_reworks_quality_termination_on_task_completion_and_succeeds() {
        struct QualityTerminator(std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl ApprovalHandler for QualityTerminator {
            async fn evaluate(&self, req: SupervisionRequest) -> SupervisionVerdict {
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    SupervisionVerdict::Terminate {
                        reason: "The submission contains only planning text with no complete HTML.".into(),
                    }
                } else if req.payload.contains("<!DOCTYPE html>") {
                    SupervisionVerdict::Approve {
                        reason: "complete html delivered".into(),
                        stdin_response: None,
                    }
                } else {
                    SupervisionVerdict::Reject {
                        reason: "still missing html".into(),
                        feedback: "include full html".into(),
                    }
                }
            }
        }

        let call_n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = call_n.clone();
        let mock = Arc::new(crate::MockLlmProvider::new("mock-rework", move |_req| {
            let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                Ok("I plan to build the HTML next.".into())
            } else {
                Ok("<!DOCTYPE html><html><body>Done</body></html>".into())
            }
        }));
        let router = ModelRouter::new();
        router.register(crate::TierEndpoint {
            tier: ModelTier::Strong,
            model_name: "deepseek-v4-pro".into(),
            provider: mock,
            max_rpm: 60,
        });
        let worker = LlmApiWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-rework-term".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Strong,
            allow_escalation: false,
            workdir: None,
            max_tokens_budget: 0,
        };
        let out = worker
            .run(
                &ctx,
                "sys",
                "build page",
                Some(Arc::new(QualityTerminator(std::sync::atomic::AtomicUsize::new(0)))),
            )
            .await
            .unwrap();
        assert!(out.content.contains("<!DOCTYPE html>"));
        assert_eq!(call_n.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
