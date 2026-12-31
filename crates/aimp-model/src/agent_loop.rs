use crate::provider::{ChatMessage, ModelError};
use crate::router::ModelRouter;
use crate::worker::{ApprovalHandler, ModelUsageEvent, WorkerContext, WorkerOutput};
use aimp_proto::{ActionKind, SupervisionRequest, SupervisionVerdict};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

#[async_trait]
pub trait CommandExecutor: Send + Sync {
    async fn run_command(&self, command: &str, workdir: &Path) -> Result<(i32, String, String), String>;
}

#[derive(Debug, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
enum AgentAction {
    ListFiles {
        #[serde(default)]
        path: Option<String>,
    },
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        content: String,
    },
    DeleteFile {
        path: String,
    },
    RunCommand {
        command: String,
    },
    Finish {
        summary: String,
    },
}

/// Formats completed upstream DAG task outputs into a clean context block for downstream workers.
pub fn format_upstream_context(upstream: &BTreeMap<String, String>) -> String {
    if upstream.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n=== Upstream Completed Task Outputs ===\n");
    for (task_id, content) in upstream {
        let clipped: String = content.chars().take(4000).collect();
        out.push_str(&format!("--- [{task_id}] ---\n{clipped}\n"));
    }
    out
}

/// Resolves a relative path strictly inside `root`, rejecting absolute paths or `..` escapes.
pub fn resolve_scoped_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().trim_start_matches("./").trim_start_matches(".\\");
    if trimmed.is_empty() || trimmed == "." {
        return Ok(root.to_path_buf());
    }
    let p = Path::new(trimmed);
    let mut cursor = root.to_path_buf();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(name) => {
                cursor.push(name);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        #[cfg(windows)]
                        let is_link = {
                            use std::os::windows::fs::MetadataExt;
                            meta.file_attributes() & 0x400 != 0
                        };
                        #[cfg(not(windows))]
                        let is_link = meta.file_type().is_symlink();
                        if is_link {
                            return Err(format!(
                                "links are not allowed in assigned workdir: {rel}"
                            ));
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.to_string()),
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path escapes assigned workdir: {rel}"));
            }
        }
    }
    Ok(cursor)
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

/// Multi-turn autonomous coding worker that iteratively inspects files, writes code,
/// runs verification commands inside the assigned container/worktree, and submits every
/// state-mutating action to the task's autonomous Supervisor for approval or correction.
pub struct AgenticCodingWorker {
    pub router: ModelRouter,
}

impl AgenticCodingWorker {
    pub fn new(router: ModelRouter) -> Self {
        Self { router }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        &self,
        ctx: &WorkerContext,
        workdir: &Path,
        system_prompt: &str,
        prompt: &str,
        upstream_outputs: &BTreeMap<String, String>,
        max_turns: u32,
        executor: Arc<dyn CommandExecutor>,
        supervisor: Arc<dyn ApprovalHandler>,
    ) -> Result<WorkerOutput, ModelError> {
        let start = Instant::now();
        let mut active_tier = ctx.model_tier;
        let initial_tier = ctx.model_tier;
        let mut total_tokens = 0u64;
        let mut transcript = Vec::new();
        let mut written_files: Vec<String> = Vec::new();
        let mut usage_events: Vec<ModelUsageEvent> = Vec::new();

        let host_shell = if cfg!(windows) {
            "windows (cmd /C — avoid Unix-only tools like cat/grep; prefer read_file tool or Windows commands like echo/dir/cargo/git)"
        } else {
            "unix (sh -c)"
        };
        let limit = if max_turns == 0 {
            None
        } else {
            Some(max_turns.clamp(1, 1_000))
        };
        let turn_budget_line = match limit {
            Some(n) => format!("{n} turns total (you MUST call `finish` before running out of turns)"),
            None => "unlimited (progress-guarded; call `finish` immediately once verification succeeds)".to_string(),
        };
        let tool_protocol = format!(
            "{system_prompt}\n\n\
            You are an autonomous AIMP Coding Worker operating inside an isolated workspace.\n\
            Runtime OS/Shell: {host_shell}.\n\
            Turn Budget: {turn_budget_line}.\n\
            On EVERY turn, respond ONLY with a single raw JSON object (no extra prose) matching ONE tool:\n\
            1) {{\"tool\":\"list_files\",\"path\":\".\"}}\n\
            2) {{\"tool\":\"read_file\",\"path\":\"relative/file.rs\"}}\n\
            3) {{\"tool\":\"write_file\",\"path\":\"relative/file.rs\",\"content\":\"full file contents\"}}\n\
            4) {{\"tool\":\"delete_file\",\"path\":\"relative/temp_artifact.rlib\"}}\n\
            5) {{\"tool\":\"run_command\",\"command\":\"cargo test\"}}\n\
            6) {{\"tool\":\"finish\",\"summary\":\"concise summary of changes and verification\"}}\n\
            Rules: use relative paths only; prefer `read_file` over shell commands to inspect files; remove temporary build artifacts before calling `finish`; once verification succeeds, call `finish` immediately; if the Supervisor rejects an action, obey its feedback."
        );

        let user_prompt = format!("{prompt}{}", format_upstream_context(upstream_outputs));
        let mut messages = vec![
            ChatMessage::system(tool_protocol),
            ChatMessage::user(user_prompt),
        ];

        let mut stall_turns: u32 = 0;
        let mut escalated_for_stall = false;
        let mut last_read_action: Option<String> = None;
        let mut last_cmd_failure: Option<String> = None;

        let mut turn: u32 = 0;
        loop {
            turn = turn.saturating_add(1);
            if let Some(max_t) = limit {
                if turn > max_t {
                    return Err(ModelError::Terminated(format!(
                        "coding agent reached max_turns ({max_t}) without finishing"
                    )));
                }
            }
            let outcome = self
                .router
                .execute_with_escalation(
                    active_tier,
                    ctx.allow_escalation,
                    messages.clone(),
                    |resp| {
                        if resp.content.trim().is_empty() {
                            Err("empty tool turn".into())
                        } else {
                            Ok(())
                        }
                    },
                )
                .await?;

            active_tier = outcome.final_tier;
            total_tokens += outcome.total_tokens;
            for a in &outcome.attempts {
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
            let raw_reply = outcome.response.content.clone();
            let model_name = outcome.response.model.clone();
            messages.push(ChatMessage::assistant(raw_reply.clone()));

            let json_str = extract_json_object(&raw_reply);
            let mut made_progress = false;
            let action: AgentAction = match serde_json::from_str(json_str) {
                Ok(act) => act,
                Err(err) => {
                    transcript.push(format!("turn {turn}: malformed JSON ({err})"));
                    stall_turns += 1;
                    if stall_turns >= 3 {
                        if !escalated_for_stall && ctx.allow_escalation {
                            if let Some(next_tier) = active_tier.escalate() {
                                active_tier = next_tier;
                                escalated_for_stall = true;
                                stall_turns = 0;
                                messages.push(ChatMessage::user(format!(
                                    "Escalated to {next_tier:?} after repeated malformed tool responses. Respond ONLY with one valid JSON tool object."
                                )));
                                continue;
                            }
                        }
                        return Err(ModelError::Terminated(format!(
                            "stall detected: {stall_turns} consecutive turns without progress (malformed tool JSON)"
                        )));
                    }
                    messages.push(ChatMessage::user(format!(
                        "Tool parse error: {err}. Respond ONLY with a single valid JSON object for one of: list_files, read_file, write_file, delete_file, run_command, finish."
                    )));
                    continue;
                }
            };

            match action {
                AgentAction::ListFiles { path } => {
                    let rel = path.as_deref().unwrap_or(".");
                    let read_key = format!("list:{rel}");
                    if last_read_action.as_deref() != Some(read_key.as_str()) {
                        made_progress = true;
                        last_read_action = Some(read_key);
                    }
                    let obs = match resolve_scoped_path(workdir, rel) {
                        Ok(dir) => match std::fs::read_dir(&dir) {
                            Ok(entries) => {
                                let mut names: Vec<String> = entries
                                    .filter_map(|e| e.ok())
                                    .map(|e| {
                                        let suffix = if e.path().is_dir() { "/" } else { "" };
                                        format!("{}{suffix}", e.file_name().to_string_lossy())
                                    })
                                    .collect();
                                names.sort();
                                format!("Files in `{rel}`: {}", names.join(", "))
                            }
                            Err(e) => format!("Failed to list `{rel}`: {e}"),
                        },
                        Err(e) => format!("Blocked path: {e}"),
                    };
                    transcript.push(format!("turn {turn}: list_files({rel})"));
                    messages.push(ChatMessage::user(obs));
                }
                AgentAction::ReadFile { path } => {
                    let read_key = format!("read:{path}");
                    if last_read_action.as_deref() != Some(read_key.as_str()) {
                        made_progress = true;
                        last_read_action = Some(read_key);
                    }
                    let obs = match resolve_scoped_path(workdir, &path) {
                        Ok(full) => match tokio::fs::read_to_string(&full).await {
                            Ok(data) => {
                                let clipped: String = data.chars().take(6000).collect();
                                format!("Contents of `{path}`:\n{clipped}")
                            }
                            Err(e) => format!("Failed to read `{path}`: {e}"),
                        },
                        Err(e) => format!("Blocked path: {e}"),
                    };
                    transcript.push(format!("turn {turn}: read_file({path})"));
                    messages.push(ChatMessage::user(obs));
                }
                AgentAction::WriteFile { path, content } => {
                    let full = match resolve_scoped_path(workdir, &path) {
                        Ok(p) => p,
                        Err(e) => {
                            transcript.push(format!("turn {turn}: write_file blocked ({e})"));
                            messages.push(ChatMessage::user(format!("Path rejected: {e}")));
                            continue;
                        }
                    };
                    let preview: String = content.chars().take(800).collect();
                    let verdict = supervisor
                        .evaluate(SupervisionRequest {
                            request_id: Uuid::new_v4(),
                            graph_id: ctx.graph_id,
                            task_id: ctx.task_id.clone(),
                            process_id: ctx.process_id,
                            worker_model: model_name.clone(),
                            active_tier,
                            action_kind: ActionKind::FileWrite,
                            payload: format!("write_file `{path}` ({} bytes)", content.len()),
                            target_paths: vec![path.clone()],
                            diff_preview: Some(preview),
                            tokens_used: total_tokens,
                            elapsed_secs: start.elapsed().as_secs(),
                        })
                        .await;

                    match verdict {
                        SupervisionVerdict::Approve { reason, .. } => {
                            let unchanged = tokio::fs::read_to_string(&full)
                                .await
                                .ok()
                                .as_deref()
                                == Some(content.as_str());
                            if let Some(parent) = full.parent() {
                                tokio::fs::create_dir_all(parent).await?;
                            }
                            tokio::fs::write(&full, &content).await?;
                            if !written_files.contains(&path) {
                                written_files.push(path.clone());
                            }
                            if !unchanged {
                                made_progress = true;
                                last_read_action = None;
                                last_cmd_failure = None;
                            }
                            transcript.push(format!(
                                "turn {turn}: write_file({path}) APPROVED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Wrote {} bytes to `{path}` (supervisor approved: {reason}).",
                                content.len()
                            )));
                        }
                        SupervisionVerdict::Reject { reason, feedback } => {
                            transcript.push(format!(
                                "turn {turn}: write_file({path}) REJECTED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor REJECTED write to `{path}` ({reason}). Feedback: {feedback}"
                            )));
                        }
                        SupervisionVerdict::Intervene {
                            reason,
                            inject_input,
                        } => {
                            transcript.push(format!(
                                "turn {turn}: write_file({path}) INTERVENED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor intervention ({reason}): {inject_input}"
                            )));
                        }
                        SupervisionVerdict::EscalateModel {
                            reason,
                            target_tier,
                        } => {
                            transcript.push(format!(
                                "turn {turn}: ESCALATED to {target_tier:?} ({reason})"
                            ));
                            active_tier = target_tier;
                            messages.push(ChatMessage::user(format!(
                                "Task escalated to {target_tier:?} ({reason}). Re-evaluate cleanly."
                            )));
                        }
                        SupervisionVerdict::Terminate { reason }
                        | SupervisionVerdict::EscalateHuman { reason } => {
                            return Err(ModelError::Terminated(reason));
                        }
                    }
                }
                AgentAction::DeleteFile { path } => {
                    let full = match resolve_scoped_path(workdir, &path) {
                        Ok(p) => p,
                        Err(e) => {
                            transcript.push(format!("turn {turn}: delete_file blocked ({e})"));
                            messages.push(ChatMessage::user(format!("Path rejected: {e}")));
                            continue;
                        }
                    };
                    let verdict = supervisor
                        .evaluate(SupervisionRequest {
                            request_id: Uuid::new_v4(),
                            graph_id: ctx.graph_id,
                            task_id: ctx.task_id.clone(),
                            process_id: ctx.process_id,
                            worker_model: model_name.clone(),
                            active_tier,
                            action_kind: ActionKind::FileWrite,
                            payload: format!("delete_file `{path}`"),
                            target_paths: vec![path.clone()],
                            diff_preview: Some(format!("DELETE {path}")),
                            tokens_used: total_tokens,
                            elapsed_secs: start.elapsed().as_secs(),
                        })
                        .await;
                    match verdict {
                        SupervisionVerdict::Approve { reason, .. } => {
                            let obs = match tokio::fs::remove_file(&full).await {
                                Ok(()) => {
                                    written_files.retain(|f| f != &path);
                                    made_progress = true;
                                    last_read_action = None;
                                    last_cmd_failure = None;
                                    format!("Deleted `{path}` (supervisor approved: {reason}).")
                                }
                                Err(e) => format!("Failed to delete `{path}`: {e}"),
                            };
                            transcript.push(format!(
                                "turn {turn}: delete_file({path}) APPROVED ({reason})"
                            ));
                            messages.push(ChatMessage::user(obs));
                        }
                        SupervisionVerdict::Reject { reason, feedback } => {
                            transcript.push(format!(
                                "turn {turn}: delete_file({path}) REJECTED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor REJECTED deleting `{path}` ({reason}). Feedback: {feedback}"
                            )));
                        }
                        SupervisionVerdict::Intervene {
                            reason,
                            inject_input,
                        } => {
                            messages.push(ChatMessage::user(format!(
                                "Supervisor intervention ({reason}): {inject_input}"
                            )));
                        }
                        SupervisionVerdict::EscalateModel {
                            reason,
                            target_tier,
                        } => {
                            active_tier = target_tier;
                            messages.push(ChatMessage::user(format!(
                                "Escalated to {target_tier:?} ({reason}). Continue safely."
                            )));
                        }
                        SupervisionVerdict::Terminate { reason }
                        | SupervisionVerdict::EscalateHuman { reason } => {
                            return Err(ModelError::Terminated(reason));
                        }
                    }
                }
                AgentAction::RunCommand { command } => {
                    let verdict = supervisor
                        .evaluate(SupervisionRequest {
                            request_id: Uuid::new_v4(),
                            graph_id: ctx.graph_id,
                            task_id: ctx.task_id.clone(),
                            process_id: ctx.process_id,
                            worker_model: model_name.clone(),
                            active_tier,
                            action_kind: ActionKind::ShellCommand,
                            payload: command.clone(),
                            target_paths: vec![],
                            diff_preview: None,
                            tokens_used: total_tokens,
                            elapsed_secs: start.elapsed().as_secs(),
                        })
                        .await;

                    match verdict {
                        SupervisionVerdict::Approve { reason, .. } => {
                            let obs = match executor.run_command(&command, workdir).await {
                                Ok((code, stdout, stderr)) => {
                                    if code == 0 {
                                        made_progress = true;
                                        last_cmd_failure = None;
                                    } else {
                                        let err_sig: String =
                                            stderr.trim().chars().take(240).collect();
                                        let fp = format!("{command}::{code}::{err_sig}");
                                        if last_cmd_failure.as_deref() != Some(fp.as_str()) {
                                            made_progress = true;
                                            last_cmd_failure = Some(fp);
                                        }
                                    }
                                    let out_clip: String = stdout.chars().take(3000).collect();
                                    let err_clip: String = stderr.chars().take(1500).collect();
                                    format!(
                                        "Command `{command}` exited with code {code}.\nSTDOUT:\n{out_clip}\nSTDERR:\n{err_clip}"
                                    )
                                }
                                Err(e) => format!("Command execution error: {e}"),
                            };
                            transcript.push(format!(
                                "turn {turn}: run_command(`{command}`) APPROVED ({reason})"
                            ));
                            let turn_note = match limit {
                                Some(max_t) => {
                                    let remaining = max_t.saturating_sub(turn);
                                    format!("[Turn {turn}/{max_t} completed; {remaining} turns remaining. If task is complete, call `finish` next.]")
                                }
                                None => format!(
                                    "[Turn {turn} completed (unlimited turn budget). If task is complete, call `finish` next.]"
                                ),
                            };
                            messages.push(ChatMessage::user(format!("{obs}\n{turn_note}")));
                        }
                        SupervisionVerdict::Reject { reason, feedback } => {
                            transcript.push(format!(
                                "turn {turn}: run_command(`{command}`) REJECTED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor REJECTED command `{command}` ({reason}). Feedback: {feedback}"
                            )));
                        }
                        SupervisionVerdict::Intervene {
                            reason,
                            inject_input,
                        } => {
                            transcript.push(format!(
                                "turn {turn}: run_command INTERVENED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor intervention ({reason}): {inject_input}"
                            )));
                        }
                        SupervisionVerdict::EscalateModel {
                            reason,
                            target_tier,
                        } => {
                            transcript.push(format!(
                                "turn {turn}: ESCALATED to {target_tier:?} ({reason})"
                            ));
                            active_tier = target_tier;
                            messages.push(ChatMessage::user(format!(
                                "Escalated to {target_tier:?} ({reason}). Continue safely."
                            )));
                        }
                        SupervisionVerdict::Terminate { reason }
                        | SupervisionVerdict::EscalateHuman { reason } => {
                            return Err(ModelError::Terminated(reason));
                        }
                    }
                }
                AgentAction::Finish { summary } => {
                    let verdict = supervisor
                        .evaluate(SupervisionRequest {
                            request_id: Uuid::new_v4(),
                            graph_id: ctx.graph_id,
                            task_id: ctx.task_id.clone(),
                            process_id: ctx.process_id,
                            worker_model: model_name,
                            active_tier,
                            action_kind: ActionKind::TaskCompletion,
                            payload: format!(
                                "Completed task with files {:?}. Summary: {summary}",
                                written_files
                            ),
                            target_paths: written_files.clone(),
                            diff_preview: None,
                            tokens_used: total_tokens,
                            elapsed_secs: start.elapsed().as_secs(),
                        })
                        .await;

                    match verdict {
                        SupervisionVerdict::Approve { reason, .. } => {
                            transcript.push(format!(
                                "turn {turn}: finish APPROVED ({reason})"
                            ));
                            return Ok(WorkerOutput {
                                content: format!(
                                    "{summary}\n[files_written={:?}, turns={turn}]",
                                    written_files
                                ),
                                tokens_used: total_tokens,
                                active_tier,
                                escalated: active_tier > initial_tier,
                                transcript,
                                usage_events,
                            });
                        }
                        SupervisionVerdict::Reject { reason, feedback } => {
                            transcript.push(format!(
                                "turn {turn}: finish REJECTED ({reason})"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Supervisor REJECTED task completion ({reason}). Fix before finishing: {feedback}"
                            )));
                        }
                        SupervisionVerdict::Intervene {
                            reason,
                            inject_input,
                        } => {
                            messages.push(ChatMessage::user(format!(
                                "Supervisor intervention ({reason}): {inject_input}"
                            )));
                        }
                        SupervisionVerdict::EscalateModel {
                            reason,
                            target_tier,
                        } => {
                            active_tier = target_tier;
                            messages.push(ChatMessage::user(format!(
                                "Escalated to {target_tier:?} ({reason}). Complete remaining gaps."
                            )));
                        }
                        SupervisionVerdict::Terminate { reason }
                        | SupervisionVerdict::EscalateHuman { reason } => {
                            return Err(ModelError::Terminated(reason));
                        }
                    }
                }
            }

            if made_progress {
                stall_turns = 0;
            } else {
                stall_turns += 1;
                if stall_turns >= 3 {
                    if !escalated_for_stall && ctx.allow_escalation {
                        if let Some(next_tier) = active_tier.escalate() {
                            active_tier = next_tier;
                            escalated_for_stall = true;
                            stall_turns = 0;
                            transcript.push(format!(
                                "turn {turn}: stall detected; escalating to {next_tier:?}"
                            ));
                            messages.push(ChatMessage::user(format!(
                                "Stall detected: 3 consecutive turns without file edits or new test progress. Escalated to {next_tier:?}; change strategy and make concrete progress or call `finish`."
                            )));
                            continue;
                        }
                    }
                    return Err(ModelError::Terminated(format!(
                        "stall detected: {stall_turns} consecutive turns without progress"
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::MockLlmProvider;
    use crate::router::TierEndpoint;
    use aimp_proto::ModelTier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    struct FakeExec;

    #[async_trait]
    impl CommandExecutor for FakeExec {
        async fn run_command(
            &self,
            command: &str,
            _workdir: &Path,
        ) -> Result<(i32, String, String), String> {
            Ok((0, format!("executed: {command}"), String::new()))
        }
    }

    struct PolicyLikeSupervisor;

    #[async_trait]
    impl ApprovalHandler for PolicyLikeSupervisor {
        async fn evaluate(&self, request: SupervisionRequest) -> SupervisionVerdict {
            if request.payload.contains("rm -rf") {
                SupervisionVerdict::Reject {
                    reason: "dangerous command".into(),
                    feedback: "use safe test command instead".into(),
                }
            } else {
                SupervisionVerdict::Approve {
                    reason: "verified safe".into(),
                    stdin_response: Some("y".into()),
                }
            }
        }
    }

    #[tokio::test]
    async fn coding_worker_self_corrects_after_rejection_writes_file_and_finishes() {
        let tmp = TempDir::new().unwrap();
        let step = Arc::new(AtomicUsize::new(0));
        let step_clone = step.clone();

        let mock = Arc::new(MockLlmProvider::new("mock-coder", move |_req| {
            let n = step_clone.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => Ok(r#"{"tool":"run_command","command":"rm -rf /"}"#.into()),
                1 => Ok(
                    r#"{"tool":"write_file","path":"src/hello.rs","content":"pub fn greet() -> &'static str { \"hi\" }\n"}"#
                        .into(),
                ),
                2 => Ok(r#"{"tool":"run_command","command":"cargo test"}"#.into()),
                _ => Ok(r#"{"tool":"finish","summary":"Added src/hello.rs and passed cargo test"}"#.into()),
            }
        }));

        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-chat".into(),
            provider: mock,
            max_rpm: 60,
        });

        let worker = AgenticCodingWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-code".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Weak,
            allow_escalation: true,
            workdir: Some(tmp.path().display().to_string()),
            max_tokens_budget: 64_000,
        };

        let out = worker
            .run(
                &ctx,
                tmp.path(),
                "Write clean Rust.",
                "Create src/hello.rs",
                &BTreeMap::new(),
                6,
                Arc::new(FakeExec),
                Arc::new(PolicyLikeSupervisor),
            )
            .await
            .unwrap();

        let written = tokio::fs::read_to_string(tmp.path().join("src/hello.rs"))
            .await
            .unwrap();
        assert!(written.contains("pub fn greet()"));
        assert!(out.transcript.iter().any(|l| l.contains("REJECTED")));
        assert!(out.transcript.iter().any(|l| l.contains("finish APPROVED")));
    }

    #[test]
    fn scoped_path_blocks_traversal_attempts() {
        let root = Path::new("/repo/wt");
        assert!(resolve_scoped_path(root, "src/lib.rs").is_ok());
        assert!(resolve_scoped_path(root, "../secret.txt").is_err());
        assert!(resolve_scoped_path(root, "/etc/passwd").is_err());
    }

    #[tokio::test]
    async fn coding_worker_terminates_stalled_loop_even_with_zero_token_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockLlmProvider::new("mock-stall", |_req| {
            // Repeats the exact same list_files call forever without making edits.
            Ok(r#"{"tool":"list_files","path":"."}"#.into())
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Strong,
            model_name: "deepseek-v4-pro".into(),
            provider: mock,
            max_rpm: 60,
        });

        let worker = AgenticCodingWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-stall".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Strong,
            allow_escalation: true,
            workdir: Some(tmp.path().display().to_string()),
            max_tokens_budget: 0,
        };

        let err = worker
            .run(
                &ctx,
                tmp.path(),
                "Write clean Rust.",
                "Loop forever",
                &BTreeMap::new(),
                12,
                Arc::new(FakeExec),
                Arc::new(PolicyLikeSupervisor),
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("stall detected"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn coding_worker_unlimited_turns_exceeds_20_when_making_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let step = Arc::new(AtomicUsize::new(0));
        let step_clone = step.clone();
        let mock = Arc::new(MockLlmProvider::new("mock-unlimited-turns", move |_req| {
            let n = step_clone.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= 22 {
                Ok(format!(
                    r#"{{"tool":"write_file","path":"step_{n}.txt","content":"v{n}"}}"#
                ))
            } else {
                Ok(r#"{"tool":"finish","summary":"completed 22 progressive file writes"}"#.into())
            }
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Strong,
            model_name: "deepseek-v4-pro".into(),
            provider: mock,
            max_rpm: 120,
        });

        let worker = AgenticCodingWorker::new(router);
        let ctx = WorkerContext {
            graph_id: Uuid::new_v4(),
            task_id: "t-unlimited-turns".into(),
            process_id: Uuid::new_v4(),
            model_tier: ModelTier::Strong,
            allow_escalation: false,
            workdir: Some(tmp.path().display().to_string()),
            max_tokens_budget: 0,
        };

        let out = worker
            .run(
                &ctx,
                tmp.path(),
                "Write progressive files.",
                "Produce 22 files then finish",
                &BTreeMap::new(),
                0, // 0 = unlimited turns
                Arc::new(FakeExec),
                Arc::new(PolicyLikeSupervisor),
            )
            .await
            .unwrap();
        assert!(out.content.contains("completed 22 progressive file writes"));
        assert_eq!(step.load(Ordering::SeqCst), 23);
    }
}
