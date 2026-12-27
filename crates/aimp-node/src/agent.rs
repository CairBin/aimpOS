use aimp_model::{
    format_upstream_context, AgenticCodingWorker, ApprovalHandler, CliPtyWorker, CommandExecutor,
    LlmApiWorker, ModelRouter, ModelSlotConfig, ProviderKind, TierEndpoint, WorkerContext,
};
use aimp_proto::{
    ActionKind, Checkpoint, KernelToNode, NodeCapabilities, NodeMetrics, NodeToKernel, ProcessId,
    ProcessState, RuntimeKind, RuntimeSpec, SupervisionRequest, SupervisionVerdict, TaskUnit,
    VolumeMount, WorkerKind,
};
use aimp_runtime::{
    ContainerHandle, ContainerRuntime, DockerRuntime, ExecSpec, HostProcessRuntime, MockRuntime,
    WslRuntime,
};
use aimp_workspace::{GitWorktreeManager, MergeCheckResult};
use async_trait::async_trait;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderValue, AUTHORIZATION};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum NodeError {
    #[error("websocket error: {0}")]
    Ws(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub node_id: String,
    pub name: String,
    pub kernel_ws_url: String,
    pub auth_token: Option<String>,
    pub runtimes: Vec<RuntimeKind>,
    pub max_processes: u32,
    pub labels: BTreeMap<String, String>,
    pub heartbeat_interval: Duration,
    /// Optional artificial execution delay (used in failover tests/demos).
    pub simulated_step_delay: Duration,
}

impl NodeConfig {
    pub fn default_local(name: impl Into<String>, kernel_ws_url: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            node_id: format!("{name}-{}", &Uuid::new_v4().simple().to_string()[..8]),
            name,
            kernel_ws_url: kernel_ws_url.into(),
            auth_token: None,
            runtimes: vec![RuntimeKind::HostProcess, RuntimeKind::Mock],
            max_processes: 8,
            labels: BTreeMap::new(),
            heartbeat_interval: Duration::from_secs(5),
            simulated_step_delay: Duration::ZERO,
        }
    }
}

/// Bridges local worker approval requests to the remote Kernel Supervisor over WebSocket Relay.
#[derive(Clone)]
struct RemoteApprovalBridge {
    tx: mpsc::UnboundedSender<NodeToKernel>,
    pending: Arc<Mutex<HashMap<Uuid, oneshot::Sender<SupervisionVerdict>>>>,
}

impl RemoteApprovalBridge {
    fn new(tx: mpsc::UnboundedSender<NodeToKernel>) -> Self {
        Self {
            tx,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn resolve(&self, request_id: Uuid, verdict: SupervisionVerdict) {
        if let Some(waiter) = self.pending.lock().unwrap().remove(&request_id) {
            let _ = waiter.send(verdict);
        }
    }
}

#[async_trait]
impl ApprovalHandler for RemoteApprovalBridge {
    async fn evaluate(&self, request: SupervisionRequest) -> SupervisionVerdict {
        let req_id = request.request_id;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(req_id, reply_tx);
        if self
            .tx
            .send(NodeToKernel::SupervisionAsk { request })
            .is_err()
        {
            self.pending.lock().unwrap().remove(&req_id);
            return SupervisionVerdict::EscalateHuman {
                reason: "node relay channel disconnected".into(),
            };
        }
        match tokio::time::timeout(Duration::from_secs(300), reply_rx).await {
            Ok(Ok(verdict)) => verdict,
            _ => {
                self.pending.lock().unwrap().remove(&req_id);
                SupervisionVerdict::EscalateHuman {
                    reason: "supervisor approval timed out".into(),
                }
            }
        }
    }
}

/// Executes shell commands from `AgenticCodingWorker` as threads inside the task's container/process.
struct RuntimeCommandExecutor {
    runtime: Arc<dyn ContainerRuntime>,
    handle: ContainerHandle,
}

#[async_trait]
impl CommandExecutor for RuntimeCommandExecutor {
    async fn run_command(
        &self,
        command: &str,
        workdir: &Path,
    ) -> Result<(i32, String, String), String> {
        let out = self
            .runtime
            .exec_thread(
                &self.handle,
                &ExecSpec {
                    command: command.to_string(),
                    workdir: Some(workdir.display().to_string()),
                    env: BTreeMap::new(),
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok((out.exit_code, out.stdout, out.stderr))
    }
}

/// Cluster compute daemon: connects outbound to the Kernel Relay, advertises host/container
/// capabilities, executes dispatched container processes and hybrid workers, isolates repos
/// via Git Worktrees, and streams checkpoints.
pub struct NodeAgent {
    config: NodeConfig,
    router: ModelRouter,
    runtimes: HashMap<RuntimeKind, Arc<dyn ContainerRuntime>>,
}

impl NodeAgent {
    pub fn new(config: NodeConfig, router: ModelRouter) -> Self {
        let mut runtimes: HashMap<RuntimeKind, Arc<dyn ContainerRuntime>> = HashMap::new();
        runtimes.insert(RuntimeKind::Docker, Arc::new(DockerRuntime::default()));
        runtimes.insert(RuntimeKind::Wsl, Arc::new(WslRuntime::default()));
        runtimes.insert(RuntimeKind::HostProcess, Arc::new(HostProcessRuntime));
        runtimes.insert(RuntimeKind::Mock, Arc::new(MockRuntime::default()));
        Self {
            config,
            router,
            runtimes,
        }
    }

    pub fn capabilities(&self) -> NodeCapabilities {
        NodeCapabilities {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_cores: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(4),
            memory_mb: 16_384,
            gpu_count: 0,
            runtimes: self.config.runtimes.clone(),
            labels: self.config.labels.clone(),
        }
    }

    /// Runs a single WebSocket Relay session until disconnected or `shutdown` flips to `true`.
    pub async fn run_session(&self, mut shutdown: watch::Receiver<bool>) -> Result<(), NodeError> {
        let mut ws_req = self
            .config
            .kernel_ws_url
            .as_str()
            .into_client_request()
            .map_err(Box::new)?;
        if let Some(tok) = self.config.auth_token.as_deref().filter(|t| !t.is_empty()) {
            if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                ws_req.headers_mut().insert(AUTHORIZATION, val);
            }
        }
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
            .await
            .map_err(Box::new)?;
        let (mut ws_tx, mut ws_rx) = ws_stream.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToKernel>();

        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if let Ok(text) = serde_json::to_string(&msg) {
                    if ws_tx.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
            }
        });

        let _ = out_tx.send(NodeToKernel::Register {
            node_id: self.config.node_id.clone(),
            name: self.config.name.clone(),
            capabilities: self.capabilities(),
            metrics: NodeMetrics {
                max_processes: self.config.max_processes,
                ..NodeMetrics::default()
            },
        });

        let active_short_ids: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let hb_tx = out_tx.clone();
        let hb_node_id = self.config.node_id.clone();
        let hb_interval = self.config.heartbeat_interval;
        let hb_max = self.config.max_processes;
        let hb_active = active_short_ids.clone();
        let hb_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(hb_interval);
            loop {
                ticker.tick().await;
                let active_now = hb_active.lock().unwrap().len() as u32;
                if hb_tx
                    .send(NodeToKernel::Heartbeat {
                        node_id: hb_node_id.clone(),
                        metrics: NodeMetrics {
                            active_processes: active_now,
                            max_processes: hb_max,
                            ..NodeMetrics::default()
                        },
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        let bridge = RemoteApprovalBridge::new(out_tx.clone());
        let clone_root = std::env::temp_dir().join("aimp-clones");

        // Startup + periodic background orphan reaper (reclaims crashed clone dirs & stale containers).
        let reaper_active = active_short_ids.clone();
        let reaper_root = clone_root.clone();
        let reaper_task = tokio::spawn(async move {
            let snap = reaper_active.lock().unwrap().clone();
            let _ = crate::reaper::reap_orphan_resources(
                &reaper_root,
                &snap,
                Duration::from_secs(300),
            )
            .await;
            let mut ticker = tokio::time::interval(Duration::from_secs(120));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let snap = reaper_active.lock().unwrap().clone();
                let _ = crate::reaper::reap_orphan_resources(
                    &reaper_root,
                    &snap,
                    Duration::from_secs(1800),
                )
                .await;
            }
        });

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!(node = %self.config.node_id, "node shutting down cleanly");
                        break;
                    }
                }
                incoming = ws_rx.next() => {
                    let Some(Ok(frame)) = incoming else {
                        break;
                    };
                    let Message::Text(text) = frame else {
                        continue;
                    };
                    match serde_json::from_str::<KernelToNode>(&text) {
                        Ok(KernelToNode::Registered { session_id }) => {
                            info!(node = %self.config.node_id, %session_id, "registered with kernel");
                        }
                        Ok(KernelToNode::SupervisionReply { request_id, verdict }) => {
                            bridge.resolve(request_id, verdict);
                        }
                        Ok(KernelToNode::DispatchTask {
                            process_id,
                            graph_id,
                            task,
                            resume_checkpoint,
                            upstream_outputs,
                        }) => {
                            let rt = self.runtimes.get(&task.runtime.kind()).cloned();
                            let router = self.router.clone();
                            let tx = out_tx.clone();
                            let sup = Arc::new(bridge.clone());
                            let delay = self.config.simulated_step_delay;
                            let node_name = self.config.name.clone();
                            let active_tracker = active_short_ids.clone();
                            let short_id = process_id.simple().to_string()[..8].to_string();
                            active_tracker.lock().unwrap().insert(short_id.clone());
                            tokio::spawn(async move {
                                execute_dispatched_task(
                                    &node_name,
                                    process_id,
                                    graph_id,
                                    *task,
                                    resume_checkpoint,
                                    upstream_outputs,
                                    rt,
                                    router,
                                    tx,
                                    sup,
                                    delay,
                                ).await;
                                active_tracker.lock().unwrap().remove(&short_id);
                            });
                        }
                        Ok(KernelToNode::KillProcess { process_id, reason }) => {
                            warn!(%process_id, %reason, "received kill signal from kernel");
                        }
                        Ok(KernelToNode::UpdateModelTier {
                            tier,
                            provider,
                            model,
                            base_url,
                            api_key,
                            max_rpm,
                        }) => {
                            let kind = match provider.to_lowercase().as_str() {
                                "anthropic" => ProviderKind::Anthropic,
                                "gemini" => ProviderKind::Gemini,
                                "mock" => ProviderKind::Mock,
                                _ => ProviderKind::OpenaiCompat,
                            };
                            let slot = ModelSlotConfig {
                                provider: kind,
                                model: model.clone(),
                                base_url,
                                api_key_env: None,
                                api_key,
                                max_rpm: max_rpm.max(1),
                            };
                            if let Some(prov) = slot.build_provider() {
                                self.router.register(TierEndpoint {
                                    tier,
                                    model_name: model.clone(),
                                    provider: prov,
                                    max_rpm: max_rpm.max(1),
                                });
                                info!(
                                    node = %self.config.node_id,
                                    ?tier,
                                    %provider,
                                    %model,
                                    "hot-reloaded model tier endpoint from kernel"
                                );
                            } else {
                                warn!(
                                    node = %self.config.node_id,
                                    ?tier,
                                    %provider,
                                    %model,
                                    "skipped hot-reload: missing API key for provider"
                                );
                            }
                        }
                        Ok(KernelToNode::Ping) => {}
                        Err(e) => warn!("invalid kernel message: {e}"),
                    }
                }
            }
        }

        reaper_task.abort();
        hb_task.abort();
        writer.abort();
        Ok(())
    }

    /// Runs forever with exponential-backoff reconnection for NAT-tolerant resilience.
    pub async fn run_forever(&self, shutdown: watch::Receiver<bool>) {
        let mut backoff = Duration::from_millis(500);
        loop {
            if *shutdown.borrow() {
                break;
            }
            match self.run_session(shutdown.clone()).await {
                Ok(()) => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                Err(err) => {
                    warn!(node = %self.config.node_id, "relay disconnected: {err}; retrying in {backoff:?}");
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(10));
        }
    }
}

fn apply_worktree_to_runtime(spec: &mut RuntimeSpec, wt_path: &Path) {
    let wt_str = wt_path.display().to_string();
    match spec {
        RuntimeSpec::HostProcess { workdir, .. } => {
            *workdir = Some(wt_str);
        }
        RuntimeSpec::Wsl { workdir, .. } => {
            *workdir = Some(wt_str);
        }
        RuntimeSpec::Docker {
            workdir, mounts, ..
        } => {
            *workdir = Some("/workspace".to_string());
            mounts.push(VolumeMount {
                host_path: wt_str,
                container_path: "/workspace".to_string(),
                read_only: false,
            });
        }
        RuntimeSpec::Mock => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_dispatched_task(
    node_name: &str,
    process_id: ProcessId,
    graph_id: Uuid,
    mut task: TaskUnit,
    resume_checkpoint: Option<Checkpoint>,
    upstream_outputs: BTreeMap<String, String>,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    router: ModelRouter,
    tx: mpsc::UnboundedSender<NodeToKernel>,
    supervisor: Arc<dyn ApprovalHandler>,
    simulated_step_delay: Duration,
) {
    let Some(rt) = runtime else {
        let _ = tx.send(NodeToKernel::ProcessUpdate {
            process_id,
            state: ProcessState::Failed,
            container_id: None,
            checkpoint: None,
            output: None,
            error: Some(format!("unsupported runtime {:?}", task.runtime.kind())),
            patch: None,
        });
        return;
    };

    // Optional automatic Git isolation: local `git worktree` OR cross-machine `git clone`.
    let wt_mgr = GitWorktreeManager;
    let mut active_worktree = None;
    let mut is_remote_clone = false;
    if let Some(wt_spec) = &task.git_worktree {
        let short_id = &process_id.simple().to_string()[..8];
        let unique_branch = format!("{}-{short_id}", wt_spec.branch_name);

        if let Some(repo_url) = wt_spec.repo_url.as_deref().filter(|u| !u.trim().is_empty()) {
            let clone_dir = std::env::temp_dir()
                .join("aimp-clones")
                .join(format!("{}-{short_id}", task.id));
            let cache_dir = std::env::temp_dir().join("aimp-git-cache");
            match wt_mgr
                .clone_for_task_cached(
                    repo_url,
                    &wt_spec.base_branch,
                    &unique_branch,
                    &clone_dir,
                    &cache_dir,
                )
                .await
            {
                Ok(wt_handle) => {
                    apply_worktree_to_runtime(&mut task.runtime, &wt_handle.worktree_path);
                    active_worktree = Some(wt_handle);
                    is_remote_clone = true;
                    let _ = tx.send(NodeToKernel::ProcessLog {
                        process_id,
                        stream: "git".into(),
                        line: format!("cloned remote repo `{repo_url}` on branch `{unique_branch}`"),
                    });
                }
                Err(err) => {
                    let _ = tx.send(NodeToKernel::ProcessUpdate {
                        process_id,
                        state: ProcessState::Failed,
                        container_id: None,
                        checkpoint: None,
                        output: None,
                        error: Some(format!("remote clone failed: {err}")),
                        patch: None,
                    });
                    return;
                }
            }
        } else {
            let wt_parent = PathBuf::from(&wt_spec.repo_path).join(".aimp-worktrees");
            if let Err(err) = tokio::fs::create_dir_all(&wt_parent).await {
                let _ = tx.send(NodeToKernel::ProcessUpdate {
                    process_id,
                    state: ProcessState::Failed,
                    container_id: None,
                    checkpoint: None,
                    output: None,
                    error: Some(format!("failed to create worktree dir: {err}")),
                    patch: None,
                });
                return;
            }
            let wt_dir = wt_parent.join(format!("{}-{short_id}", task.id));
            match wt_mgr
                .create_worktree(
                    &wt_spec.repo_path,
                    &wt_spec.base_branch,
                    &unique_branch,
                    &wt_dir,
                )
                .await
            {
                Ok(wt_handle) => {
                    apply_worktree_to_runtime(&mut task.runtime, &wt_handle.worktree_path);
                    active_worktree = Some(wt_handle);
                }
                Err(err) => {
                    let _ = tx.send(NodeToKernel::ProcessUpdate {
                        process_id,
                        state: ProcessState::Failed,
                        container_id: None,
                        checkpoint: None,
                        output: None,
                        error: Some(format!("worktree creation failed: {err}")),
                        patch: None,
                    });
                    return;
                }
            }
        }
    }

    let proc_name = format!("aimp-{}", task.id);
    let handle = match rt.spawn_process(&proc_name, &task.runtime).await {
        Ok(h) => h,
        Err(err) => {
            if let Some(wt) = &active_worktree {
                if is_remote_clone {
                    let _ = wt_mgr.remove_clone(wt).await;
                } else {
                    let _ = wt_mgr.remove_worktree(wt).await;
                }
            }
            let _ = tx.send(NodeToKernel::ProcessUpdate {
                process_id,
                state: ProcessState::Failed,
                container_id: None,
                checkpoint: None,
                output: None,
                error: Some(err.to_string()),
                patch: None,
            });
            return;
        }
    };

    let next_step = resume_checkpoint.as_ref().map(|c| c.step_index + 1).unwrap_or(1);
    let cp = Checkpoint {
        task_id: task.id.clone(),
        attempt: resume_checkpoint.as_ref().map(|c| c.attempt + 1).unwrap_or(1),
        step_index: next_step,
        summary: format!("container {} active on {node_name}", handle.id),
        worktree_branch: active_worktree.as_ref().map(|w| w.branch.clone()),
        completed_actions: vec!["spawn_process".into()],
        timestamp: Utc::now(),
    };

    let _ = tx.send(NodeToKernel::ProcessUpdate {
        process_id,
        state: ProcessState::Running,
        container_id: Some(handle.id.clone()),
        checkpoint: Some(cp),
        output: None,
        error: None,
        patch: None,
    });
    let _ = tx.send(NodeToKernel::ProcessLog {
        process_id,
        stream: "node".into(),
        line: format!("started task '{}' inside {}", task.id, handle.id),
    });

    if !simulated_step_delay.is_zero() {
        tokio::time::sleep(simulated_step_delay).await;
    }

    let effective_workdir: PathBuf = active_worktree
        .as_ref()
        .map(|w| w.worktree_path.clone())
        .or_else(|| handle.workdir.as_ref().map(PathBuf::from))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let ctx = WorkerContext {
        graph_id,
        task_id: task.id.clone(),
        process_id,
        model_tier: task.model_tier,
        allow_escalation: task.allow_escalation,
        workdir: Some(effective_workdir.display().to_string()),
        max_tokens_budget: task.budget.max_tokens,
    };

    const MAX_MERGE_REWORKS: u32 = 2;
    let mut merge_rework_feedback: Option<String> = None;
    let mut rework_round: u32 = 0;
    let mut returned_patch: Option<String> = None;

    let final_result: Result<String, String> = loop {
        let exec_result: Result<String, String> = match &task.worker {
            WorkerKind::ShellCommand { command } => {
                let verdict = supervisor
                    .evaluate(SupervisionRequest {
                        request_id: Uuid::new_v4(),
                        graph_id,
                        task_id: task.id.clone(),
                        process_id,
                        worker_model: "shell-worker".into(),
                        active_tier: task.model_tier,
                        action_kind: ActionKind::ShellCommand,
                        payload: command.clone(),
                        target_paths: vec![],
                        diff_preview: None,
                        tokens_used: 0,
                        elapsed_secs: 0,
                    })
                    .await;
                match verdict {
                    SupervisionVerdict::Approve { .. } => {
                        match rt
                            .exec_thread(
                                &handle,
                                &ExecSpec {
                                    command: command.clone(),
                                    workdir: Some(effective_workdir.display().to_string()),
                                    env: BTreeMap::new(),
                                },
                            )
                            .await
                        {
                            Ok(out) if out.exit_code == 0 => Ok(out.stdout.trim().to_string()),
                            Ok(out) => Err(format!("exit {}: {}", out.exit_code, out.stderr.trim())),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    other => Err(format!("blocked by supervisor: {other:?}")),
                }
            }
            WorkerKind::LlmApi {
                system_prompt,
                prompt,
            } => {
                let full_prompt = format!("{prompt}{}", format_upstream_context(&upstream_outputs));
                let worker = LlmApiWorker::new(router.clone());
                match worker
                    .run(&ctx, system_prompt, &full_prompt, Some(supervisor.clone()))
                    .await
                {
                    Ok(o) => {
                        for u in o.usage_events {
                            let _ = tx.send(NodeToKernel::ModelUsage {
                                graph_id,
                                task_id: task.id.clone(),
                                provider: u.provider,
                                model: u.model,
                                tier: u.tier,
                                prompt_tokens: u.prompt_tokens,
                                completion_tokens: u.completion_tokens,
                                latency_ms: u.latency_ms,
                            });
                        }
                        Ok(o.content)
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            WorkerKind::CodingAgent {
                system_prompt,
                prompt,
                max_turns,
            } => {
                let effective_prompt = match &merge_rework_feedback {
                    Some(fb) => format!(
                        "{prompt}\n\n=== URGENT MERGE-GATE REWORK (Round {rework_round}) ===\n\
                        Your previous branch was REJECTED at the Git Merge Gate by the Supervisor:\n\
                        {fb}\n\
                        Inspect the worktree files (`list_files`), fix ALL reported issues (for example use `delete_file` to remove stray build artifacts like `.rlib`/`.exe`), verify cleanly, and call `finish`."
                    ),
                    None => prompt.clone(),
                };
                let worker = AgenticCodingWorker::new(router.clone());
                let cmd_exec = Arc::new(RuntimeCommandExecutor {
                    runtime: rt.clone(),
                    handle: handle.clone(),
                });
                match worker
                    .run(
                        &ctx,
                        &effective_workdir,
                        system_prompt,
                        &effective_prompt,
                        &upstream_outputs,
                        *max_turns,
                        cmd_exec,
                        supervisor.clone(),
                    )
                    .await
                {
                    Ok(o) => {
                        for u in o.usage_events {
                            let _ = tx.send(NodeToKernel::ModelUsage {
                                graph_id,
                                task_id: task.id.clone(),
                                provider: u.provider,
                                model: u.model,
                                tier: u.tier,
                                prompt_tokens: u.prompt_tokens,
                                completion_tokens: u.completion_tokens,
                                latency_ms: u.latency_ms,
                            });
                        }
                        for step_line in &o.transcript {
                            let _ = tx.send(NodeToKernel::ProcessLog {
                                process_id,
                                stream: "coder".into(),
                                line: step_line.clone(),
                            });
                        }
                        Ok(o.content)
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            WorkerKind::CliAgent {
                program,
                args,
                approval_patterns,
                initial_prompt,
            } => match CliPtyWorker::new(approval_patterns) {
                Ok(worker) => worker
                    .run_process(
                        &ctx,
                        program,
                        args,
                        initial_prompt.as_deref(),
                        supervisor.clone(),
                    )
                    .await
                    .map(|o| o.content)
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            },
        };

        // Automated Verification Gate (`task.acceptance.verify_commands`) BEFORE Git Merge!
        let exec_result = match exec_result {
            Ok(mut worker_out) if !task.acceptance.verify_commands.is_empty() => {
                let mut verify_failure: Option<String> = None;
                let mut passed_cmds: Vec<String> = Vec::new();
                for cmd in &task.acceptance.verify_commands {
                    let _ = tx.send(NodeToKernel::ProcessLog {
                        process_id,
                        stream: "verify".into(),
                        line: format!("[verify] running: {cmd}"),
                    });
                    let exec_spec = ExecSpec {
                        command: cmd.clone(),
                        workdir: active_worktree
                            .as_ref()
                            .map(|w| w.worktree_path.display().to_string()),
                        env: BTreeMap::new(),
                    };
                    let timeout = Duration::from_secs(task.budget.max_duration_secs.clamp(15, 300));
                    match tokio::time::timeout(timeout, rt.exec_thread(&handle, &exec_spec)).await {
                        Ok(Ok(out)) if out.exit_code == 0 => {
                            passed_cmds.push(cmd.clone());
                            let _ = tx.send(NodeToKernel::ProcessLog {
                                process_id,
                                stream: "verify".into(),
                                line: format!("[verify] PASS: {cmd}"),
                            });
                        }
                        Ok(Ok(out)) => {
                            let stdout_clip: String = out.stdout.chars().take(1200).collect();
                            let stderr_clip: String = out.stderr.chars().take(1200).collect();
                            let msg = format!(
                                "Verification command `{cmd}` FAILED (exit={}):\nSTDOUT:\n{stdout_clip}\nSTDERR:\n{stderr_clip}",
                                out.exit_code
                            );
                            let _ = tx.send(NodeToKernel::ProcessLog {
                                process_id,
                                stream: "verify".into(),
                                line: format!("[verify] FAIL (exit={}): {cmd}", out.exit_code),
                            });
                            verify_failure = Some(msg);
                            break;
                        }
                        Ok(Err(e)) => {
                            verify_failure = Some(format!(
                                "Verification command `{cmd}` could not execute: {e}"
                            ));
                            break;
                        }
                        Err(_) => {
                            verify_failure = Some(format!(
                                "Verification command `{cmd}` timed out after {}s",
                                timeout.as_secs()
                            ));
                            break;
                        }
                    }
                }

                if let Some(fail_msg) = verify_failure {
                    if matches!(task.worker, WorkerKind::CodingAgent { .. })
                        && rework_round < MAX_MERGE_REWORKS
                    {
                        rework_round += 1;
                        let _ = tx.send(NodeToKernel::ProcessLog {
                            process_id,
                            stream: "verify".into(),
                            line: format!(
                                "Verification gate failed; triggering CodingAgent auto-rework round {rework_round}/{MAX_MERGE_REWORKS}"
                            ),
                        });
                        merge_rework_feedback = Some(format!(
                            "{fail_msg}\n\nFix the code or tests inside the worktree, verify cleanly, and call `finish`."
                        ));
                        continue;
                    }
                    Err(fail_msg)
                } else {
                    worker_out.push_str(&format!(
                        "\n[verify_gate PASS: {}]",
                        passed_cmds.join(" && ")
                    ));
                    Ok(worker_out)
                }
            }
            other => other,
        };

        // Supervisor-gated Merge (or remote Patch transmission) with automatic rework!
        match (exec_result, &active_worktree) {
            (Ok(worker_out), Some(wt)) => {
                match wt_mgr
                    .commit_all(wt, &format!("aimp({}): automated task changes", task.id))
                    .await
                {
                    Ok(true) => {
                        let diff = wt_mgr.diff_against_base(wt).await.unwrap_or_default();
                        let diff_clip: String = diff.chars().take(4000).collect();
                        let verdict = supervisor
                            .evaluate(SupervisionRequest {
                                request_id: Uuid::new_v4(),
                                graph_id,
                                task_id: task.id.clone(),
                                process_id,
                                worker_model: "worktree-merge-gate".into(),
                                active_tier: task.model_tier,
                                action_kind: ActionKind::GitMerge,
                                payload: format!(
                                    "Merge branch `{}` into `{}`",
                                    wt.branch, wt.base_branch
                                ),
                                target_paths: vec![],
                                diff_preview: Some(diff_clip),
                                tokens_used: 0,
                                elapsed_secs: 0,
                            })
                            .await;
                        match verdict {
                            SupervisionVerdict::Approve { .. } => {
                                if is_remote_clone {
                                    returned_patch = Some(diff);
                                    break Ok(format!(
                                        "{worker_out}\n[remote patch prepared for `{}` -> `{}` (reworks={rework_round})]",
                                        wt.branch, wt.base_branch
                                    ));
                                } else {
                                    break match wt_mgr.merge_into_base(wt).await {
                                        Ok(MergeCheckResult::Clean {
                                            merged_branch,
                                            target_branch,
                                        }) => Ok(format!(
                                            "{worker_out}\n[worktree merged `{merged_branch}` -> `{target_branch}` (reworks={rework_round})]"
                                        )),
                                        Ok(MergeCheckResult::Conflict {
                                            conflicting_files, ..
                                        }) => Err(format!(
                                            "git merge conflict on files: {conflicting_files:?}"
                                        )),
                                        Err(e) => Err(format!("git merge failed: {e}")),
                                    };
                                }
                            }
                            SupervisionVerdict::Reject { reason, feedback }
                                if matches!(task.worker, WorkerKind::CodingAgent { .. })
                                    && rework_round < MAX_MERGE_REWORKS =>
                            {
                                rework_round += 1;
                                let _ = wt_mgr.uncommit_last(wt).await;
                                merge_rework_feedback = Some(format!(
                                    "Reason: {reason}\nRequired fix: {feedback}"
                                ));
                                let rework_cp = Checkpoint {
                                    task_id: task.id.clone(),
                                    attempt: rework_round + 1,
                                    step_index: next_step + rework_round,
                                    summary: format!(
                                        "merge rejected; auto-reworking round {rework_round}: {reason}"
                                    ),
                                    worktree_branch: Some(wt.branch.clone()),
                                    completed_actions: vec!["merge_rework_started".into()],
                                    timestamp: Utc::now(),
                                };
                                let _ = tx.send(NodeToKernel::ProcessUpdate {
                                    process_id,
                                    state: ProcessState::Running,
                                    container_id: Some(handle.id.clone()),
                                    checkpoint: Some(rework_cp),
                                    output: None,
                                    error: None,
                                    patch: None,
                                });
                                continue;
                            }
                            SupervisionVerdict::Intervene {
                                reason,
                                inject_input,
                            } if matches!(task.worker, WorkerKind::CodingAgent { .. })
                                && rework_round < MAX_MERGE_REWORKS =>
                            {
                                rework_round += 1;
                                let _ = wt_mgr.uncommit_last(wt).await;
                                merge_rework_feedback = Some(format!(
                                    "Intervention: {reason}\nInstruction: {inject_input}"
                                ));
                                continue;
                            }
                            other => {
                                break Err(format!("merge blocked by supervisor: {other:?}"));
                            }
                        }
                    }
                    Ok(false) => {
                        break Ok(format!("{worker_out}\n[worktree clean: no file changes]"));
                    }
                    Err(e) => break Err(format!("worktree commit failed: {e}")),
                }
            }
            (res, _) => break res,
        }
    };

    if let Some(wt) = &active_worktree {
        if is_remote_clone {
            let _ = wt_mgr.remove_clone(wt).await;
        } else {
            let _ = wt_mgr.remove_worktree(wt).await;
        }
    }

    let _ = rt.stop_process(&handle).await;
    let _ = rt.remove_process(&handle).await;

    match final_result {
        Ok(output) => {
            let _ = tx.send(NodeToKernel::ProcessUpdate {
                process_id,
                state: ProcessState::Completed,
                container_id: Some(handle.id),
                checkpoint: None,
                output: Some(format!("[{node_name}] {output}")),
                error: None,
                patch: returned_patch,
            });
        }
        Err(err) => {
            let _ = tx.send(NodeToKernel::ProcessUpdate {
                process_id,
                state: ProcessState::Failed,
                container_id: Some(handle.id),
                checkpoint: None,
                output: None,
                error: Some(err),
                patch: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_kernel::{build_router, KernelEngine};
    use aimp_model::{MockLlmProvider, TierEndpoint};
    use aimp_proto::{
        AcceptanceSpec, BudgetLimit, ModelTier, RuntimeSpec, TaskGraph, WorktreeSpec,
    };
    use aimp_supervisor::AuditLedger;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tokio::process::Command;

    #[tokio::test]
    async fn cluster_relay_migrates_task_when_primary_node_disconnects() {
        let ledger = AuditLedger::in_memory();
        let engine = KernelEngine::new(ledger.clone(), None, "gemini-2.5-pro");
        let app = build_router(engine.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let ws_url = format!("ws://{addr}/ws/node");

        let mut cfg1 = NodeConfig::default_local("node-1", &ws_url);
        cfg1.simulated_step_delay = Duration::from_secs(2);
        let node1 = NodeAgent::new(cfg1, ModelRouter::new());
        let (shut1_tx, shut1_rx) = watch::channel(false);
        let h1 = tokio::spawn(async move {
            let _ = node1.run_session(shut1_rx).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(engine.list_nodes().len(), 1);

        let graph = TaskGraph::new(
            "failover-dag",
            vec![
                TaskUnit {
                    id: "step-1".into(),
                    name: "Compile module".into(),
                    description: "Run initial command".into(),
                    depends_on: vec![],
                    model_tier: ModelTier::Weak,
                    allow_escalation: true,
                    runtime: RuntimeSpec::Mock,
                    worker: WorkerKind::ShellCommand {
                        command: "echo step1_ok".into(),
                    },
                    resource_claims: vec![],
                    budget: BudgetLimit::default(),
                    acceptance: AcceptanceSpec::default(),
                    git_worktree: None,
                    required_labels: BTreeMap::new(),
                },
                TaskUnit {
                    id: "step-2".into(),
                    name: "Verify output".into(),
                    description: "Depends on step-1".into(),
                    depends_on: vec!["step-1".into()],
                    model_tier: ModelTier::Weak,
                    allow_escalation: true,
                    runtime: RuntimeSpec::Mock,
                    worker: WorkerKind::ShellCommand {
                        command: "echo step2_ok".into(),
                    },
                    resource_claims: vec![],
                    budget: BudgetLimit::default(),
                    acceptance: AcceptanceSpec::default(),
                    git_worktree: None,
                    required_labels: BTreeMap::new(),
                },
            ],
        );
        let gid = graph.graph_id;
        engine.submit_graph(graph).unwrap();

        for _ in 0..40 {
            let procs = engine.graph_processes(gid);
            if procs
                .iter()
                .any(|p| p.task_id == "step-1" && p.state == ProcessState::Running)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let cfg2 = NodeConfig::default_local("node-2", &ws_url);
        let node2 = NodeAgent::new(cfg2, ModelRouter::new());
        let (shut2_tx, shut2_rx) = watch::channel(false);
        let h2 = tokio::spawn(async move {
            let _ = node2.run_session(shut2_rx).await;
        });

        for _ in 0..30 {
            if engine.list_nodes().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let _ = shut1_tx.send(true);
        let _ = h1.await;

        let mut all_done = false;
        for _ in 0..60 {
            let procs = engine.graph_processes(gid);
            if procs.len() == 2 && procs.iter().all(|p| p.state == ProcessState::Completed) {
                all_done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(all_done, "DAG should complete via failover to node-2");

        let procs = engine.graph_processes(gid);
        let step1 = procs.iter().find(|p| p.task_id == "step-1").unwrap();
        assert!(step1.attempt >= 2, "step-1 must have migrated (attempt >= 2)");
        assert!(step1.output.as_deref().unwrap_or("").contains("node-2"));

        let records = ledger.records();
        assert!(AuditLedger::verify_records(&records).unwrap() > 0);
        assert!(records
            .iter()
            .any(|r| matches!(r.event, aimp_proto::AuditEvent::TaskMigrated { .. })));

        let _ = shut2_tx.send(true);
        let _ = h2.await;
    }

    #[tokio::test]
    async fn coding_agent_executes_in_isolated_worktree_and_merges_after_supervisor_approval() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("sandbox-repo");
        tokio::fs::create_dir_all(&repo).await.unwrap();
        for args in [
            ["init", "-b", "main"],
            ["config", "user.email", "aimp@example.com"],
            ["config", "user.name", "AIMP Test"],
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .await
                .unwrap()
                .success());
        }
        tokio::fs::write(repo.join("README.md"), "# Test\n")
            .await
            .unwrap();
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["add", "-A"])
            .status()
            .await
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["commit", "-m", "init"])
            .status()
            .await
            .unwrap()
            .success());

        // Strong supervisor approves writes, echo checks, completion, and git merges.
        let sup_llm = Arc::new(MockLlmProvider::new("sup-mock", |_req| {
            Ok(r#"{"decision":"approve","reason":"clean verified diff","stdin_response":"y"}"#
                .into())
        }));

        let ledger = AuditLedger::in_memory();
        let engine = KernelEngine::new(ledger.clone(), Some(sup_llm), "deepseek-chat");
        let app = build_router(engine.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let turn = Arc::new(AtomicUsize::new(0));
        let turn_c = turn.clone();
        let coder_llm = Arc::new(MockLlmProvider::new("coder-mock", move |_req| {
            match turn_c.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(r#"{"tool":"list_files","path":"."}"#.into()),
                1 => Ok(
                    r#"{"tool":"write_file","path":"math.rs","content":"pub fn add(a: i32, b: i32) -> i32 { a + b }\n"}"#
                        .into(),
                ),
                2 => Ok(r#"{"tool":"run_command","command":"echo check_ok"}"#.into()),
                _ => Ok(r#"{"tool":"finish","summary":"Created math.rs cleanly"}"#.into()),
            }
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-chat".into(),
            provider: coder_llm,
            max_rpm: 60,
        });

        let ws_url = format!("ws://{addr}/ws/node");
        let node = NodeAgent::new(NodeConfig::default_local("coder-node", &ws_url), router);
        let (shut_tx, shut_rx) = watch::channel(false);
        let nh = tokio::spawn(async move {
            let _ = node.run_session(shut_rx).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let graph = TaskGraph::new(
            "auto-coding-worktree",
            vec![TaskUnit {
                id: "add-math".into(),
                name: "Add math.rs".into(),
                description: "Create math.rs in isolated worktree".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                runtime: RuntimeSpec::HostProcess {
                    workdir: None,
                    env: BTreeMap::new(),
                },
                worker: WorkerKind::CodingAgent {
                    system_prompt: "Write concise Rust.".into(),
                    prompt: "Create math.rs with add(a, b).".into(),
                    max_turns: 6,
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: Some(WorktreeSpec {
                    repo_path: repo.display().to_string(),
                    base_branch: "main".into(),
                    branch_name: "aimp/add-math".into(),
                    repo_url: None,
                }),
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        engine.submit_graph(graph).unwrap();

        let mut completed = false;
        for _ in 0..80 {
            let procs = engine.graph_processes(gid);
            if procs.len() == 1 && procs[0].state.is_terminal() {
                assert_eq!(
                    procs[0].state,
                    ProcessState::Completed,
                    "task failed: {:?}",
                    procs[0].error
                );
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(completed, "coding agent task timed out");

        // Verify math.rs was automatically merged into the main repo branch!
        let merged_file = tokio::fs::read_to_string(repo.join("math.rs"))
            .await
            .unwrap();
        assert!(merged_file.contains("pub fn add(a: i32, b: i32)"));
        assert!(AuditLedger::verify_records(&ledger.records()).unwrap() >= 6);

        let _ = shut_tx.send(true);
        let _ = nh.await;
    }

    #[tokio::test]
    async fn merge_gate_rejection_triggers_auto_rework_and_merges_cleanly() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("rework-repo");
        tokio::fs::create_dir_all(&repo).await.unwrap();
        for args in [
            ["init", "-b", "main"],
            ["config", "user.email", "aimp@example.com"],
            ["config", "user.name", "AIMP Test"],
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .await
                .unwrap()
                .success());
        }
        tokio::fs::write(repo.join("README.md"), "# Rework\n")
            .await
            .unwrap();
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["add", "-A"])
            .status()
            .await
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["commit", "-m", "init"])
            .status()
            .await
            .unwrap()
            .success());

        // Supervisor rejects GitMerge whenever diff contains `stray.rlib`, approves clean diff!
        let sup_llm = Arc::new(MockLlmProvider::new("strict-sup", |req| {
            let text = &req.messages[1].content;
            if text.contains("GitMerge") && text.contains("stray.rlib") {
                Ok(r#"{"decision":"reject","reason":"binary artifact stray.rlib in diff","feedback":"delete stray.rlib before merge"}"#.into())
            } else {
                Ok(r#"{"decision":"approve","reason":"clean","stdin_response":"y"}"#.into())
            }
        }));

        let engine = KernelEngine::new(AuditLedger::in_memory(), Some(sup_llm), "deepseek-chat");
        let app = build_router(engine.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let turn = Arc::new(AtomicUsize::new(0));
        let turn_c = turn.clone();
        let coder_llm = Arc::new(MockLlmProvider::new("rework-coder", move |_req| {
            match turn_c.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(
                    r#"{"tool":"write_file","path":"app.rs","content":"pub fn ok() -> bool { true }\n"}"#
                        .into(),
                ),
                1 => Ok(
                    r#"{"tool":"write_file","path":"stray.rlib","content":"FAKE_BINARY"}"#.into(),
                ),
                2 => Ok(r#"{"tool":"finish","summary":"Initial build complete"}"#.into()),
                // Auto-rework round after GitMerge rejection:
                3 => Ok(r#"{"tool":"delete_file","path":"stray.rlib"}"#.into()),
                _ => Ok(r#"{"tool":"finish","summary":"Removed stray.rlib cleanly"}"#.into()),
            }
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-chat".into(),
            provider: coder_llm,
            max_rpm: 60,
        });

        let ws_url = format!("ws://{addr}/ws/node");
        let node = NodeAgent::new(NodeConfig::default_local("rework-node", &ws_url), router);
        let (shut_tx, shut_rx) = watch::channel(false);
        let nh = tokio::spawn(async move {
            let _ = node.run_session(shut_rx).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let graph = TaskGraph::new(
            "auto-rework-test",
            vec![TaskUnit {
                id: "clean-merge".into(),
                name: "Clean Merge".into(),
                description: "Create app.rs without stray binaries".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                runtime: RuntimeSpec::HostProcess {
                    workdir: None,
                    env: BTreeMap::new(),
                },
                worker: WorkerKind::CodingAgent {
                    system_prompt: "Write Rust.".into(),
                    prompt: "Create app.rs.".into(),
                    max_turns: 6,
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: Some(WorktreeSpec {
                    repo_path: repo.display().to_string(),
                    base_branch: "main".into(),
                    branch_name: "aimp/clean-merge".into(),
                    repo_url: None,
                }),
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        engine.submit_graph(graph).unwrap();

        let mut completed = false;
        for _ in 0..100 {
            let procs = engine.graph_processes(gid);
            if procs.len() == 1 && procs[0].state.is_terminal() {
                assert_eq!(
                    procs[0].state,
                    ProcessState::Completed,
                    "rework failed: {:?}",
                    procs[0].error
                );
                assert!(procs[0]
                    .output
                    .as_deref()
                    .unwrap_or("")
                    .contains("reworks=1"));
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(completed);
        assert!(repo.join("app.rs").exists());
        assert!(!repo.join("stray.rlib").exists());

        let _ = shut_tx.send(true);
        let _ = nh.await;
    }

    #[tokio::test]
    async fn node_relay_enforces_bearer_token_authentication() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let app = aimp_kernel::build_router_with_auth(engine.clone(), Some("top-secret-42".into()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let ws_url = format!("ws://{addr}/ws/node");

        // 1. Node without token must fail WebSocket handshake (401).
        let unauth_node =
            NodeAgent::new(NodeConfig::default_local("unauth-node", &ws_url), ModelRouter::new());
        let (_tx1, rx1) = watch::channel(false);
        assert!(unauth_node.run_session(rx1).await.is_err());
        assert!(engine.list_nodes().is_empty());

        // 2. Node with valid Bearer token connects and registers cleanly.
        let mut cfg = NodeConfig::default_local("authed-node", &ws_url);
        cfg.auth_token = Some("top-secret-42".into());
        let authed_node = NodeAgent::new(cfg, ModelRouter::new());
        let (tx2, rx2) = watch::channel(false);
        let handle = tokio::spawn(async move {
            let _ = authed_node.run_session(rx2).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(engine.list_nodes().len(), 1);
        assert_eq!(engine.list_nodes()[0].name, "authed-node");

        let _ = tx2.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn remote_node_clones_from_url_and_syncs_patch_back_to_kernel_main() {
        let tmp = TempDir::new().unwrap();
        let canonical_repo = tmp.path().join("canonical-repo");
        tokio::fs::create_dir_all(&canonical_repo).await.unwrap();
        for args in [
            ["init", "-b", "main"],
            ["config", "user.email", "aimp@example.com"],
            ["config", "user.name", "AIMP Kernel"],
        ] {
            assert!(Command::new("git")
                .current_dir(&canonical_repo)
                .args(args)
                .status()
                .await
                .unwrap()
                .success());
        }
        tokio::fs::write(canonical_repo.join("README.md"), "# Canonical\n")
            .await
            .unwrap();
        assert!(Command::new("git")
            .current_dir(&canonical_repo)
            .args(["add", "-A"])
            .status()
            .await
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&canonical_repo)
            .args(["commit", "-m", "init"])
            .status()
            .await
            .unwrap()
            .success());

        let sup_llm = Arc::new(MockLlmProvider::new("sup", |_req| {
            Ok(r#"{"decision":"approve","reason":"ok","stdin_response":"y"}"#.into())
        }));
        let engine = KernelEngine::new(AuditLedger::in_memory(), Some(sup_llm), "deepseek-chat");
        let app = build_router(engine.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let turn = Arc::new(AtomicUsize::new(0));
        let turn_c = turn.clone();
        let coder = Arc::new(MockLlmProvider::new("remote-coder", move |_req| {
            match turn_c.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(
                    r#"{"tool":"write_file","path":"remote_mod.rs","content":"pub fn cluster() -> &'static str { \"synced\" }\n"}"#
                        .into(),
                ),
                _ => Ok(r#"{"tool":"finish","summary":"Added remote_mod.rs"}"#.into()),
            }
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "deepseek-chat".into(),
            provider: coder,
            max_rpm: 60,
        });

        let ws_url = format!("ws://{addr}/ws/node");
        let node = NodeAgent::new(NodeConfig::default_local("remote-node", &ws_url), router);
        let (shut_tx, shut_rx) = watch::channel(false);
        let nh = tokio::spawn(async move {
            let _ = node.run_session(shut_rx).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let repo_url = format!(
            "file:///{}",
            canonical_repo.display().to_string().replace('\\', "/")
        );
        let graph = TaskGraph::new(
            "cross-machine-sync",
            vec![TaskUnit {
                id: "remote-task".into(),
                name: "Remote Task".into(),
                description: "Clone from URL and sync patch back to kernel".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::HostProcess {
                    workdir: None,
                    env: BTreeMap::new(),
                },
                worker: WorkerKind::CodingAgent {
                    system_prompt: "Write Rust.".into(),
                    prompt: "Create remote_mod.rs.".into(),
                    max_turns: 4,
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: Some(WorktreeSpec {
                    repo_path: canonical_repo.display().to_string(),
                    base_branch: "main".into(),
                    branch_name: "aimp/remote-task".into(),
                    repo_url: Some(repo_url),
                }),
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        engine.submit_graph(graph).unwrap();

        let mut completed = false;
        for _ in 0..100 {
            let procs = engine.graph_processes(gid);
            if procs.len() == 1 && procs[0].state.is_terminal() {
                assert_eq!(
                    procs[0].state,
                    ProcessState::Completed,
                    "remote sync failed: {:?}",
                    procs[0].error
                );
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(completed);
        let synced = tokio::fs::read_to_string(canonical_repo.join("remote_mod.rs"))
            .await
            .unwrap();
        assert!(synced.contains("\"synced\""));
        assert!(engine.cost_summary().total_calls >= 2);

        let _ = shut_tx.send(true);
        let _ = nh.await;
    }

    #[tokio::test]
    async fn coding_agent_verify_command_failure_triggers_auto_rework_and_passes_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("verify-repo");
        tokio::fs::create_dir_all(&repo).await.unwrap();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "aimp@test.local"],
            vec!["config", "user.name", "AIMP Test"],
        ] {
            let st = tokio::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .await
                .unwrap();
            assert!(st.success());
        }
        tokio::fs::write(repo.join("README.md"), "# verify repo\n")
            .await
            .unwrap();
        let _ = tokio::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo)
            .status()
            .await
            .unwrap();
        let _ = tokio::process::Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(&repo)
            .status()
            .await
            .unwrap();

        let sup_llm = Arc::new(MockLlmProvider::new("sup-verify", |_req| {
            Ok(r#"{"decision":"approve","reason":"verify_commands passed and diff is clean"}"#
                .into())
        }));
        let engine = KernelEngine::new(AuditLedger::in_memory(), Some(sup_llm), "mock-sup");
        let app = build_router(engine.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let turn = Arc::new(AtomicUsize::new(0));
        let turn_c = turn.clone();
        // Round 1 writes `status.txt` with "FAIL" -> verify command fails -> triggers auto-rework.
        // Round 2 sees failure feedback and rewrites `status.txt` with "OK" -> verify command passes!
        let coding_llm = Arc::new(MockLlmProvider::new("mock-verify-coder", move |req| {
            let n = turn_c.fetch_add(1, Ordering::SeqCst);
            let saw_failure = req
                .messages
                .iter()
                .any(|m| m.content.contains("Verification command") && m.content.contains("FAILED"));
            match (saw_failure, n) {
                (false, 0) => Ok(r#"{"tool":"write_file","path":"status.txt","content":"BROKEN"}"#.into()),
                (false, _) => Ok(r#"{"tool":"finish","summary":"wrote initial status.txt"}"#.into()),
                (true, 2) => Ok(r#"{"tool":"write_file","path":"status.txt","content":"VERIFIED_OK"}"#.into()),
                (true, _) => Ok(r#"{"tool":"finish","summary":"fixed status.txt after verify gate"}"#.into()),
            }
        }));
        let router = ModelRouter::new();
        router.register(TierEndpoint {
            tier: ModelTier::Weak,
            model_name: "mock-verify-coder".into(),
            provider: coding_llm,
            max_rpm: 60,
        });

        let mut cfg = NodeConfig::default_local("verify-node", format!("ws://{addr}/ws/node"));
        cfg.runtimes = vec![RuntimeKind::HostProcess];
        let node = NodeAgent::new(cfg, router);
        let (shut_tx, shut_rx) = watch::channel(false);
        let nh = tokio::spawn(async move {
            let _ = node.run_session(shut_rx).await;
        });

        for _ in 0..30 {
            if !engine.list_nodes().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        #[cfg(target_os = "windows")]
        let verify_cmd = "findstr /C:VERIFIED_OK status.txt".to_string();
        #[cfg(not(target_os = "windows"))]
        let verify_cmd = "grep -q VERIFIED_OK status.txt".to_string();

        let graph = TaskGraph::new(
            "verify-gate-test",
            vec![TaskUnit {
                id: "verify-task".into(),
                name: "Verify Task".into(),
                description: "Write status.txt passing verify command".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: false,
                runtime: RuntimeSpec::HostProcess {
                    workdir: None,
                    env: BTreeMap::new(),
                },
                worker: WorkerKind::CodingAgent {
                    system_prompt: "Write clean files.".into(),
                    prompt: "Write status.txt.".into(),
                    max_turns: 4,
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec {
                    criteria: vec!["status.txt contains VERIFIED_OK".into()],
                    verify_commands: vec![verify_cmd],
                    require_supervisor_approval: true,
                    autonomy: aimp_proto::AutonomyMode::FullAuto,
                },
                git_worktree: Some(WorktreeSpec {
                    repo_path: repo.display().to_string(),
                    base_branch: "main".into(),
                    branch_name: "aimp/verify-task".into(),
                    repo_url: None,
                }),
                required_labels: BTreeMap::new(),
            }],
        );
        let gid = graph.graph_id;
        engine.submit_graph(graph).unwrap();

        let mut completed = false;
        for _ in 0..100 {
            let procs = engine.graph_processes(gid);
            if procs.len() == 1 && procs[0].state.is_terminal() {
                assert_eq!(
                    procs[0].state,
                    ProcessState::Completed,
                    "verify gate rework failed: {:?}",
                    procs[0].error
                );
                assert!(procs[0]
                    .output
                    .as_deref()
                    .unwrap_or("")
                    .contains("[verify_gate PASS:"));
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(completed);
        let merged = tokio::fs::read_to_string(repo.join("status.txt"))
            .await
            .unwrap();
        assert_eq!(merged.trim(), "VERIFIED_OK");

        let _ = shut_tx.send(true);
        let _ = nh.await;
    }
}
