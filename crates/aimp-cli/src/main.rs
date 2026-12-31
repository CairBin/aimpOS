mod managed;
use aimp_kernel::{
    build_object_store, build_router, probe_object_store, restore_backup_archive,
    run_runtime_benchmark, try_build_router_with_rbac, try_build_split_routers_with_rbac,
    verify_backup_archive_bytes, AuthPolicy, DoctorCheck, DoctorStatus, KernelEngine,
    RuntimeBenchRequest,
};
use aimp_mcp::{
    default_connection_file_path, load_saved_connection, HttpKernelClient, McpServer,
    DEFAULT_KERNEL_URL,
};
use aimp_model::{
    fetch_provider_balances, mask_secret, AimpConfig, BalanceStatus, ChatMessage, CliPtyWorker,
    MockLlmProvider, ModelRouter, TierEndpoint, WorkerContext, EXAMPLE_CONFIG_TOML,
};
use aimp_node::{NodeAgent, NodeConfig};
use aimp_proto::{
    AcceptanceSpec, AuditEvent, BudgetLimit, LockMode, ModelTier, ProcessState, ResourceClaim,
    ResourceKind, RuntimeKind, RuntimeSpec, TaskGraph, TaskUnit, WorkerKind,
};
use aimp_supervisor::{AuditLedger, PolicyConfig, TaskSupervisor};
use aimp_workspace::{GitWorktreeManager, LeaseManager, MergeCheckResult};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "aimp",
    version,
    about = "AIMP (All In My Power) — Distributed Multi-Model AI Operating System"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the OS Control Plane (Scheduler + Relay Hub + SQLite + Web Console)
    Kernel {
        #[command(subcommand)]
        action: KernelAction,
    },
    /// Run a Model Context Protocol (MCP) JSON-RPC 2.0 stdio server for external Agents
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Join a machine to the AIMP cluster as a compute node
    Node {
        #[command(subcommand)]
        action: NodeAction,
    },
    /// Generate or inspect TOML configuration for real LLM API keys
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Submit a compiled Task IR JSON graph to a running kernel
    Submit {
        #[arg(long, default_value = "http://127.0.0.1:7070")]
        kernel: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        auth_token: Option<String>,
    },
    /// Verify or replay tamper-evident SHA-256 audit ledgers
    Audit {
        #[command(subcommand)]
        action: AuditAction,
    },
    /// Run one-click environment, model balance, OSS storage & audit diagnostics
    Doctor {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Optional running kernel URL to probe (defaults to http://<bind>)
        #[arg(long)]
        kernel: Option<String>,
        /// Print machine-readable JSON diagnostics
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Run a real WSL2 / Docker / Host container isolation & resource-limit stress benchmark
    Bench {
        /// Runtime target: wsl | docker | host | mock
        #[arg(long, default_value = "wsl")]
        runtime: String,
        /// Concurrent isolated worker slots (1..16)
        #[arg(long, default_value_t = 4)]
        concurrency: usize,
        /// Total isolated spawn+exec+destroy iterations (1..24)
        #[arg(long, default_value_t = 8)]
        iterations: usize,
        /// Optional memory cap in MB (POSIX ulimit -v for WSL2, --memory for Docker)
        #[arg(long)]
        memory_mb: Option<u64>,
        /// Per-iteration timeout in seconds
        #[arg(long, default_value_t = 20)]
        timeout_secs: u64,
        /// Optional WSL2 distro name (e.g. Ubuntu)
        #[arg(long)]
        distro: Option<String>,
        /// Optional Docker image (default alpine:3.20)
        #[arg(long)]
        image: Option<String>,
        /// Print machine-readable JSON benchmark report
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Create, verify, or restore a consistent Control-Plane backup archive (SQLite + audit + schedules)
    Backup {
        #[command(subcommand)]
        action: BackupAction,
    },
    /// Run a full local end-to-end showcase of all OS subsystems
    Demo,
}

#[derive(Subcommand)]
enum BackupAction {
    /// Generate a private backup key file. Keep a separate copy and set AIMP_BACKUP_KEY_FILE.
    Keygen {
        #[arg(long)]
        output: PathBuf,
    },
    /// Create a backup from a stopped Kernel (use the authenticated Web console for live backups)
    Create {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value_t = false)]
        upload_to_oss: bool,
        #[arg(long)]
        encrypt: bool,
    },
    /// Verify ZIP CRC-32, manifest SHA-256, SQLite PRAGMA integrity_check, and audit hash chain
    Verify {
        #[arg(long)]
        archive: PathBuf,
    },
    /// Restore SQLite DB, audit ledger, schedules, and overrides from a verified backup archive
    Restore {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum KernelAction {
    Serve {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        bind: Option<String>,
        /// Optional dedicated WebSocket listen address for `/ws/node` & `/ws/logs` (e.g. `0.0.0.0:7071`)
        #[arg(long)]
        ws_bind: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        audit: Option<PathBuf>,
        #[arg(long)]
        supervisor_model: Option<String>,
        /// Web Console admin password / Admin Bearer Token (same privilege; alias for --auth-token)
        #[arg(long)]
        admin_password: Option<String>,
        #[arg(long)]
        auth_token: Option<String>,
        /// Optional read-only observer Bearer Token (GET + diff + log stream only; blocks writes & /ws/node)
        #[arg(long)]
        readonly_token: Option<String>,
        /// Also start an embedded local compute node connected to this kernel
        #[arg(long, default_value_t = false)]
        with_local_node: bool,
    },
}

#[derive(Subcommand)]
enum McpAction {
    Serve {
        /// Select one [[kernel.supervisors]] entry from --config (only its token_env is used).
        #[arg(long, requires = "config", conflicts_with = "auth_token")]
        supervisor: Option<String>,
        /// Optional Kernel URL override (otherwise uses AIMP_KERNEL_URL, ~/.aimp/mcp-connection.json, or http://127.0.0.1:7070).
        #[arg(long)]
        kernel: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        auth_token: Option<String>,
    },
}

#[derive(Subcommand)]
enum NodeAction {
    /// Generate the offline release signing key and the public key pinned on workers.
    Keygen {
        #[arg(long)]
        private: PathBuf,
        #[arg(long)]
        public: PathBuf,
    },
    /// Publish this platform's executable and detached signature to the release share.
    Publish(managed::Publish),
    /// Install or run a signed worker, following the version chosen in the control plane.
    Managed(managed::Options),
    Join {
        #[arg(long, hide = true)]
        managed_id: Option<Uuid>,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        kernel: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        runtime: Vec<String>,
        /// Optional node affinity labels in `key=value` format (repeatable, e.g. `--label role=gpu --label env=wsl`)
        #[arg(long = "label")]
        labels: Vec<String>,
        #[arg(long)]
        auth_token: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Write an example `aimp.toml` template with OpenAI / Anthropic / Gemini settings
    Init {
        #[arg(long, default_value = "aimp.toml")]
        output: PathBuf,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum AuditAction {
    Verify {
        #[arg(long)]
        file: PathBuf,
    },
    Replay {
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        task: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Route logs to stderr so `aimp mcp serve` keeps stdout strictly valid JSON-RPC 2.0.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Kernel {
            action:
                KernelAction::Serve {
                    config,
                    bind,
                    ws_bind,
                    db,
                    audit,
                    supervisor_model,
                    admin_password,
                    auth_token,
                    readonly_token,
                    with_local_node,
                },
        } => {
            let (cfg, loaded_from) = AimpConfig::load_optional(config.as_deref())?;
            let bind_addr = bind.unwrap_or_else(|| cfg.kernel.bind.clone());
            let ws_bind_addr = ws_bind
                .or_else(|| cfg.kernel.resolve_ws_bind())
                .filter(|v| !v.trim().is_empty() && v.trim() != bind_addr.trim());
            let db_path = db.unwrap_or_else(|| PathBuf::from(&cfg.kernel.db));
            let audit_path = audit.unwrap_or_else(|| PathBuf::from(&cfg.kernel.audit));
            let resolved_token = admin_password
                .or(auth_token)
                .or_else(|| cfg.kernel.resolve_auth_token());
            let resolved_ro_token = readonly_token.or_else(|| cfg.kernel.resolve_readonly_token());
            let auth_policy = AuthPolicy::new(resolved_token.clone(), resolved_ro_token)
                .with_accounts(&cfg.kernel)
                .map_err(anyhow::Error::msg)?;
            let node_token = cfg
                .kernel
                .node_tokens
                .get(&cfg.node.name)
                .or(cfg.kernel.node_token_env.as_ref())
                .and_then(|key| std::env::var(key).ok())
                .map(|value| value.trim().to_owned())
                .or(resolved_token);
            if with_local_node && !cfg.kernel.node_tokens.is_empty() {
                anyhow::ensure!(
                    cfg.kernel.node_tokens.contains_key(&cfg.node.name),
                    "embedded node has no matching credential in kernel.node_tokens"
                );
            }
            if !auth_policy.is_protected() {
                let is_loopback = |addr: &str| {
                    addr.parse::<std::net::SocketAddr>()
                        .is_ok_and(|a| a.ip().is_loopback())
                        || addr.starts_with("localhost:")
                };
                anyhow::ensure!(
                    is_loopback(&bind_addr),
                    "refusing an unauthenticated LAN listener; configure AIMP_ADMIN_PASSWORD or bind to loopback"
                );
                if let Some(ref ws_a) = ws_bind_addr {
                    anyhow::ensure!(
                        is_loopback(ws_a),
                        "refusing an unauthenticated LAN WebSocket listener; configure AIMP_ADMIN_PASSWORD or bind ws_bind to loopback"
                    );
                }
            }

            let (sup_provider, cfg_sup_model) = cfg.build_supervisor_provider();
            let sup_model = supervisor_model.unwrap_or(cfg_sup_model);

            let ledger = AuditLedger::open_file(&audit_path)?;
            let engine = KernelEngine::open_sqlite(&db_path, ledger, sup_provider, &sup_model)?;
            engine.attach_runtime_config(cfg.clone(), loaded_from.clone());
            let obj_store = build_object_store(&cfg.storage)?;
            engine.set_object_store(obj_store, cfg.storage.inline_preview_chars);
            let overrides_loaded = engine.load_overrides_file("aimp.overrides.json");
            let storage_label = engine.object_store().backend_label();
            let active_sup_model = engine.current_supervisor_model();
            let active_sup_live = engine.current_strong_provider().is_some();
            let auth_protected = auth_policy.is_protected();

            let (web_app, ws_server) = if let Some(ref ws_addr) = ws_bind_addr {
                let (web, ws) = try_build_split_routers_with_rbac(engine.clone(), auth_policy)
                    .map_err(anyhow::Error::msg)?;
                let ws_listener = TcpListener::bind(ws_addr).await?;
                (web, Some((ws_listener, ws)))
            } else {
                let combined = try_build_router_with_rbac(engine.clone(), auth_policy)
                    .map_err(anyhow::Error::msg)?;
                (combined, None)
            };

            let listener = TcpListener::bind(&bind_addr).await?;
            let actual_addr = listener.local_addr()?;
            let actual_ws_addr = match &ws_server {
                Some((ws_l, _)) => Some(ws_l.local_addr()?),
                None => None,
            };
            engine.set_runtime_endpoint_info(actual_addr.to_string(), auth_protected);
            engine.set_runtime_ws_endpoint(actual_ws_addr.map(|a| a.to_string()));
            let _scheduler_handle = engine.spawn_background_scheduler();

            let ws_display_addr = actual_ws_addr.unwrap_or(actual_addr);
            println!("AIMP Kernel Console: http://{actual_addr}/");
            println!(
                "AIMP Node Relay WS : ws://{ws_display_addr}/ws/node{}",
                if actual_ws_addr.is_some() {
                    " (dedicated WS port)"
                } else {
                    ""
                }
            );
            if let Some(ws_a) = actual_ws_addr {
                println!("AIMP Live Logs WS  : ws://{ws_a}/ws/logs (dedicated WS port)");
            }
            println!("SQLite State Store : {}", db_path.display());
            println!("Object Storage     : {storage_label}");
            println!("Audit Ledger       : {}", audit_path.display());
            println!(
                "Auth Mode          : {} ({} supervisor accounts)",
                if auth_protected {
                    "RBAC"
                } else {
                    "open, loopback only"
                },
                engine.account_quotas().iter().filter(|a| a.enabled).count()
            );
            println!(
                "Config File        : {}{}",
                loaded_from.as_deref().unwrap_or("<defaults>"),
                if overrides_loaded {
                    " + aimp.overrides.json"
                } else {
                    ""
                }
            );
            println!(
                "Supervisor Model   : {} ({})",
                active_sup_model,
                if active_sup_live {
                    "LIVE LLM API"
                } else {
                    "policy fallback — set API key in aimp.toml or env"
                }
            );

            if with_local_node {
                let (router, tiers) = cfg.build_model_router();
                for t in &tiers {
                    println!(
                        "Model Tier {:?}: {:?} / {} (key_configured={})",
                        t.tier, t.provider, t.model, t.key_configured
                    );
                }
                let mut node_cfg = NodeConfig::default_local(
                    cfg.node.name.clone(),
                    format!("ws://{ws_display_addr}/ws/node"),
                );
                node_cfg.auth_token = node_token;
                if !cfg.node.runtimes.is_empty() {
                    node_cfg.runtimes = cfg.node.runtimes.clone();
                }
                node_cfg.labels = cfg.node.labels.clone();
                node_cfg.workspace_root = cfg.node.workspace_root.clone();
                node_cfg.gpu_count = cfg.node.gpu_count;
                node_cfg.max_processes = cfg.node.max_processes;
                let node = NodeAgent::new(node_cfg, router);
                let (_tx, rx) = watch::channel(false);
                println!(
                    "Embedded Local Node: '{}' connecting to Relay...",
                    cfg.node.name
                );
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    node.run_forever(rx).await;
                });
            }

            if let Some((ws_listener, ws_app)) = ws_server {
                tokio::try_join!(
                    axum::serve(listener, web_app),
                    axum::serve(ws_listener, ws_app),
                )?;
            } else {
                axum::serve(listener, web_app).await?;
            }
        }
        Commands::Mcp {
            action:
                McpAction::Serve {
                    kernel,
                    config,
                    auth_token,
                    supervisor,
                },
        } => {
            let conn_path = default_connection_file_path();
            let saved = conn_path
                .as_deref()
                .and_then(load_saved_connection)
                .unwrap_or_default();

            let effective_kernel = kernel
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    std::env::var("AIMP_KERNEL_URL")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                })
                .or(saved.kernel_url)
                .unwrap_or_else(|| DEFAULT_KERNEL_URL.to_string());

            // A plugin must never silently acquire administrator rights from a parent directory.
            let tok = if let Some(token) = auth_token {
                Some(token)
            } else if let Some(path) = config {
                let accounts = AimpConfig::load_file(path)?.kernel.supervisors;
                let account = match supervisor {
                    Some(id) => accounts.iter().find(|a| a.id == id).context("unknown supervisor id")?,
                    None if accounts.len() == 1 => &accounts[0],
                    None => anyhow::bail!("select a supervisor using --supervisor <id> or set AIMP_SUPERVISOR_TOKEN without --config"),
                };
                Some(
                    std::env::var(&account.token_env)
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                        .context("missing supervisor environment credential")?,
                )
            } else {
                std::env::var("AIMP_SUPERVISOR_TOKEN")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .or(saved.auth_token)
            };
            let tok = tok.map(|v| v.trim().to_owned());
            let client = Arc::new(HttpKernelClient::with_persistence(
                effective_kernel,
                tok,
                conn_path,
            ));
            let server = McpServer::new(client);
            server.serve_stdio().await?;
        }
        Commands::Node {
            action: NodeAction::Keygen { private, public },
        } => managed::keygen(&private, &public)?,
        Commands::Node {
            action: NodeAction::Publish(opts),
        } => managed::publish(opts)?,
        Commands::Node {
            action: NodeAction::Managed(opts),
        } => managed::run(opts).await?,
        Commands::Node {
            action:
                NodeAction::Join {
                    managed_id,
                    config,
                    kernel,
                    name,
                    runtime,
                    labels,
                    auth_token,
                },
        } => {
            let (cfg, loaded_from) = AimpConfig::load_optional(config.as_deref())?;
            let ws_url = kernel.unwrap_or_else(|| cfg.node.kernel_ws_url.clone());
            let node_name = name.unwrap_or_else(|| cfg.node.name.clone());
            let resolved_token = auth_token
                .or_else(|| {
                    std::env::var("AIMP_NODE_TOKEN")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                })
                .or_else(|| cfg.node.resolve_auth_token())
                .or_else(|| cfg.kernel.resolve_auth_token());
            let mut merged_labels = cfg.node.labels.clone();
            for raw in labels {
                if let Some((k, v)) = raw.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    if !k.is_empty() && !v.is_empty() {
                        merged_labels.insert(k.to_string(), v.to_string());
                    }
                }
            }
            let runtimes = if !runtime.is_empty() {
                let mut rts = vec![RuntimeKind::Mock];
                for item in runtime.iter().flat_map(|v| v.split(',')) {
                    match item.trim().to_lowercase().as_str() {
                        "docker" => rts.push(RuntimeKind::Docker),
                        "wsl" | "wslc" => rts.push(RuntimeKind::Wsl),
                        "host" | "host_process" => rts.push(RuntimeKind::HostProcess),
                        _ => {}
                    }
                }
                rts
            } else {
                cfg.node.runtimes.clone()
            };

            let (router, tiers) = cfg.build_model_router();
            println!(
                "Node '{}' joining kernel relay at {} (config={}, auth={})...",
                node_name,
                ws_url,
                loaded_from.as_deref().unwrap_or("<defaults>"),
                resolved_token.is_some()
            );
            for t in &tiers {
                println!(
                    "  Model Tier {:?}: {:?} / {} (key_configured={})",
                    t.tier, t.provider, t.model, t.key_configured
                );
            }

            let mut node_cfg = NodeConfig::default_local(&node_name, &ws_url);
            if let Some(id) = managed_id {
                node_cfg.node_id = format!("managed-{id}");
            }
            node_cfg.auth_token = resolved_token;
            node_cfg.runtimes = runtimes;
            node_cfg.labels = merged_labels;
            node_cfg.workspace_root = cfg.node.workspace_root.clone();
            node_cfg.gpu_count = cfg.node.gpu_count;
            node_cfg.max_processes = cfg.node.max_processes;
            let node = NodeAgent::new(node_cfg, router);
            let (_tx, rx) = watch::channel(false);
            node.run_forever(rx).await;
        }
        Commands::Config {
            action: ConfigAction::Init { output, force },
        } => {
            if output.exists() && !force {
                anyhow::bail!(
                    "{} already exists (pass --force to overwrite)",
                    output.display()
                );
            }
            tokio::fs::write(&output, EXAMPLE_CONFIG_TOML).await?;
            println!("Wrote example configuration to {}", output.display());
            println!("Edit API keys or export OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY, then run:");
            println!(
                "  aimp kernel serve --config {} --with-local-node",
                output.display()
            );
        }
        Commands::Submit {
            kernel,
            file,
            auth_token,
        } => {
            let raw = tokio::fs::read_to_string(&file)
                .await
                .with_context(|| format!("failed to read {}", file.display()))?;
            let graph: TaskGraph = serde_json::from_str(&raw)?;
            let client = reqwest::Client::new();
            let mut req = client
                .post(format!("{}/api/v1/graphs", kernel.trim_end_matches('/')))
                .json(&graph);
            if let Some(tok) = auth_token
                .or_else(|| std::env::var("AIMP_SUPERVISOR_TOKEN").ok())
                .or_else(|| std::env::var("AIMP_AUTH_TOKEN").ok())
            {
                req = req.bearer_auth(tok);
            }
            let resp = req.send().await?;
            println!("Status: {}", resp.status());
            println!("{}", resp.text().await?);
        }
        Commands::Audit { action } => match action {
            AuditAction::Verify { file } => {
                let records = AuditLedger::verify_file(&file)?;
                println!(
                    "AUDIT OK: verified {} hash-chained records in {}",
                    records.len(),
                    file.display()
                );
            }
            AuditAction::Replay { file, task } => {
                let records = AuditLedger::verify_file(&file)?;
                for rec in records {
                    if let Some(ref tid) = task {
                        if rec.task_id.as_deref() != Some(tid.as_str()) {
                            continue;
                        }
                    }
                    println!(
                        "#{:03} [{}] actor={} task={} event={:?}",
                        rec.seq,
                        rec.timestamp.format("%H:%M:%S"),
                        rec.actor,
                        rec.task_id.as_deref().unwrap_or("-"),
                        rec.event
                    );
                }
            }
        },
        Commands::Doctor {
            config,
            kernel,
            json,
        } => run_doctor_cli(config.as_deref(), kernel.as_deref(), json).await?,
        Commands::Bench {
            runtime,
            concurrency,
            iterations,
            memory_mb,
            timeout_secs,
            distro,
            image,
            json,
        } => {
            let report = run_runtime_benchmark(RuntimeBenchRequest {
                runtime,
                concurrency,
                iterations,
                memory_limit_mb: memory_mb,
                timeout_secs,
                distro,
                image,
            })
            .await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("===================================================================");
                println!(
                    "  AIMP Isolation Container Stress Benchmark ({})  ",
                    report.runtime
                );
                println!("===================================================================");
                println!("Summary     : {}", report.summary);
                println!(
                    "Isolation   : {}/{} verified | Concurrency: {} | Memory Cap: {}",
                    report.isolated_verified,
                    report.iterations,
                    report.concurrency,
                    report
                        .memory_limit_mb
                        .map(|m| format!("{m} MB"))
                        .unwrap_or_else(|| "none".into())
                );
                println!(
                    "Latency     : min={}ms | avg={}ms | p95={}ms | max={}ms | {:.1} ops/s",
                    report.min_latency_ms,
                    report.avg_latency_ms,
                    report.p95_latency_ms,
                    report.max_latency_ms,
                    report.throughput_ops_sec
                );
                for s in report.samples.iter().take(8) {
                    let tag = if s.ok { "[PASS]" } else { "[FAIL]" };
                    println!(
                        "  {tag} worker#{:02} ({}ms, exit={}) {}",
                        s.worker_index, s.latency_ms, s.exit_code, s.output_snippet
                    );
                }
            }
            if !report.ok {
                anyhow::bail!(
                    "benchmark completed with {} failed iteration(s)",
                    report.failed
                );
            }
        }
        Commands::Backup { action } => match action {
            BackupAction::Keygen { output } => {
                aimp_kernel::engine::generate_backup_key(&output).map_err(anyhow::Error::msg)?
            }
            BackupAction::Create {
                config,
                output,
                label,
                upload_to_oss,
                encrypt,
            } => {
                let (cfg, loaded_from) = AimpConfig::load_optional(config.as_deref())?;
                let db_path = PathBuf::from(&cfg.kernel.db);
                let audit_path = PathBuf::from(&cfg.kernel.audit);
                anyhow::ensure!(
                    encrypt
                        || output
                            .as_ref()
                            .is_none_or(|p| p.extension().is_none_or(|x| x != "aimpbak")),
                    "use --encrypt for .aimpbak output"
                );
                let engine = KernelEngine::open_backup_source(&db_path, &audit_path)?;
                engine.attach_runtime_config(cfg.clone(), loaded_from);
                if upload_to_oss {
                    let obj_store = build_object_store(&cfg.storage)?;
                    engine.set_object_store(obj_store, cfg.storage.inline_preview_chars);
                }
                let _ = engine.load_overrides_file("aimp.overrides.json");
                let info = engine
                    .create_backup(upload_to_oss, label, "cli", encrypt, false)
                    .await?;
                if let Some(custom_out) = output {
                    if let Some(parent) = custom_out.parent() {
                        if !parent.as_os_str().is_empty() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    let mut src = std::fs::File::open(&info.local_path)?;
                    let mut dst = std::fs::File::create_new(&custom_out)?;
                    std::io::copy(&mut src, &mut dst)?;
                    dst.sync_all()?;
                    println!("Backup Archive : {}", custom_out.display());
                } else {
                    println!("Backup Archive : {}", info.local_path);
                }
                println!("Backup ID      : {}", info.backup_id);
                println!(
                    "Size / SHA-256 : {} bytes | {}",
                    info.size_bytes, info.sha256
                );
                println!(
                    "Contents       : {} graphs, {} processes, {} audit records",
                    info.graphs_total, info.processes_total, info.audit_records
                );
                if let Some(uri) = info.oss_uri {
                    if !uri.starts_with("oss://") {
                        anyhow::bail!(
                            "backup saved locally, requested OSS upload did not reach OSS"
                        );
                    }
                    println!("NAS/OSS Mirror : {uri}");
                } else if upload_to_oss {
                    anyhow::bail!("backup saved locally, OSS mirror upload failed");
                }
            }
            BackupAction::Verify { archive } => {
                let bytes = std::fs::read(&archive)
                    .with_context(|| format!("failed to read {}", archive.display()))?;
                let fname = archive
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("backup.zip");
                let rep = verify_backup_archive_bytes(fname, &bytes);
                println!("{}", serde_json::to_string_pretty(&rep)?);
                if !rep.ok {
                    anyhow::bail!("backup verification failed: {}", rep.errors.join("; "));
                }
            }
            BackupAction::Restore {
                archive,
                config,
                force,
            } => {
                let (cfg, _) = AimpConfig::load_optional(config.as_deref())?;
                let db_path = PathBuf::from(&cfg.kernel.db);
                let audit_path = PathBuf::from(&cfg.kernel.audit);
                let schedules_path = PathBuf::from("aimp-schedules.json");
                let overrides_path = PathBuf::from("aimp.overrides.json");
                let rep = restore_backup_archive(
                    &archive,
                    &db_path,
                    &audit_path,
                    &schedules_path,
                    &overrides_path,
                    force,
                )
                .map_err(anyhow::Error::msg)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        },
        Commands::Demo => run_demo().await?,
    }
    Ok(())
}

fn decode_cli_bytes(bytes: &[u8]) -> String {
    // Windows tools like `wsl.exe --version` emit UTF-16LE (often with NUL high bytes).
    let looks_utf16le = bytes.len() >= 4
        && (bytes.starts_with(&[0xFF, 0xFE])
            || bytes
                .iter()
                .skip(1)
                .step_by(2)
                .take(16)
                .filter(|&&b| b == 0)
                .count()
                >= 4);
    if looks_utf16le {
        let slice = if bytes.starts_with(&[0xFF, 0xFE]) {
            &bytes[2..]
        } else {
            bytes
        };
        let u16s: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

async fn probe_cli_tool(bin: &str, args: &[&str]) -> (DoctorStatus, String) {
    match Command::new(bin).args(args).output().await {
        Ok(out) if out.status.success() => {
            let stdout = decode_cli_bytes(&out.stdout);
            let stderr = decode_cli_bytes(&out.stderr);
            let line = stdout
                .lines()
                .chain(stderr.lines())
                .map(|l| l.trim().trim_start_matches('\u{FEFF}'))
                .find(|l| !l.is_empty())
                .unwrap_or("available")
                .chars()
                .take(96)
                .collect::<String>();
            (DoctorStatus::Pass, line)
        }
        Ok(out) => (
            DoctorStatus::Warn,
            format!("exited with status {}", out.status),
        ),
        Err(_) => (DoctorStatus::Warn, "not found in PATH".to_string()),
    }
}

async fn run_doctor_cli(
    config_path: Option<&std::path::Path>,
    kernel_override: Option<&str>,
    as_json: bool,
) -> Result<()> {
    let mut checks: Vec<DoctorCheck> = Vec::new();

    // 1. Config & Masked Secrets Check
    let (cfg, loaded_from) = match AimpConfig::load_optional(config_path) {
        Ok(pair) => {
            let src = pair.1.clone().unwrap_or_else(|| "<defaults>".to_string());
            checks.push(DoctorCheck {
                category: "config".into(),
                name: "TOML Configuration".into(),
                status: if pair.1.is_some() {
                    DoctorStatus::Pass
                } else {
                    DoctorStatus::Warn
                },
                latency_ms: None,
                detail: format!("loaded from {src} (storage={:?})", pair.0.storage.backend),
            });
            pair
        }
        Err(err) => {
            checks.push(DoctorCheck {
                category: "config".into(),
                name: "TOML Configuration".into(),
                status: DoctorStatus::Fail,
                latency_ms: None,
                detail: format!("parse failed: {err}"),
            });
            (AimpConfig::default(), None)
        }
    };

    let (_router, tiers) = cfg.build_model_router();
    let sup_key = cfg.supervisor.as_ref().and_then(|s| s.resolve_api_key());
    let sup_detail = match &cfg.supervisor {
        Some(s) => format!(
            "{:?} / {} (key={})",
            s.provider,
            s.model,
            sup_key
                .as_deref()
                .map(mask_secret)
                .unwrap_or_else(|| "missing".into())
        ),
        None => "not configured (policy-only fallback)".into(),
    };
    checks.push(DoctorCheck {
        category: "models".into(),
        name: "Supervisor Slot".into(),
        status: if cfg.supervisor.is_some()
            && (sup_key.is_some()
                || cfg.supervisor.as_ref().map(|s| s.provider)
                    == Some(aimp_model::ProviderKind::Mock))
        {
            DoctorStatus::Pass
        } else {
            DoctorStatus::Warn
        },
        latency_ms: None,
        detail: sup_detail,
    });

    for t in &tiers {
        checks.push(DoctorCheck {
            category: "models".into(),
            name: format!("Model Tier {:?}", t.tier),
            status: if t.key_configured {
                DoctorStatus::Pass
            } else {
                DoctorStatus::Warn
            },
            latency_ms: None,
            detail: format!(
                "{:?} / {} (key_configured={})",
                t.provider, t.model, t.key_configured
            ),
        });
    }

    // 2. Upstream Provider Balances & Reachability
    let balances = fetch_provider_balances(&cfg).await;
    for b in &balances {
        let status = match b.status {
            BalanceStatus::Available => DoctorStatus::Pass,
            BalanceStatus::LowBalance | BalanceStatus::Unsupported => DoctorStatus::Warn,
            BalanceStatus::Depleted | BalanceStatus::Error => DoctorStatus::Fail,
        };
        checks.push(DoctorCheck {
            category: "balance".into(),
            name: format!("Upstream Balance ({})", b.provider_label),
            status,
            latency_ms: b.latency_ms,
            detail: b.message.clone(),
        });
    }

    // 3. Object Storage Live Round-Trip Probe (PUT -> GET -> DELETE)
    match build_object_store(&cfg.storage) {
        Ok(store) => {
            let probe = probe_object_store(store.as_ref()).await;
            checks.push(DoctorCheck {
                category: "storage".into(),
                name: format!("ObjectStore ({})", probe.backend),
                status: if probe.ok {
                    DoctorStatus::Pass
                } else {
                    DoctorStatus::Fail
                },
                latency_ms: Some(probe.latency_ms),
                detail: probe.detail,
            });
        }
        Err(err) => {
            checks.push(DoctorCheck {
                category: "storage".into(),
                name: format!("ObjectStore ({:?})", cfg.storage.backend),
                status: DoctorStatus::Fail,
                latency_ms: None,
                detail: format!("init failed: {err}"),
            });
        }
    }

    // 4. Local Runtime Toolchain (git / docker / wsl)
    let (git_status, git_detail) = probe_cli_tool("git", &["--version"]).await;
    checks.push(DoctorCheck {
        category: "runtime".into(),
        name: "Git CLI (Worktree & Patch Sync)".into(),
        status: git_status,
        latency_ms: None,
        detail: git_detail,
    });
    let (docker_status, docker_detail) = probe_cli_tool("docker", &["--version"]).await;
    checks.push(DoctorCheck {
        category: "runtime".into(),
        name: "Docker Runtime".into(),
        status: docker_status,
        latency_ms: None,
        detail: docker_detail,
    });
    #[cfg(target_os = "windows")]
    {
        let (wsl_status, wsl_detail) = probe_cli_tool("wsl", &["--version"]).await;
        checks.push(DoctorCheck {
            category: "runtime".into(),
            name: "WSL2 Runtime".into(),
            status: wsl_status,
            latency_ms: None,
            detail: wsl_detail,
        });
    }

    // 5. SQLite State Store & SHA-256 Audit Ledger Integrity
    let db_path = PathBuf::from(&cfg.kernel.db);
    if db_path.exists() {
        let size = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        checks.push(DoctorCheck {
            category: "state".into(),
            name: "SQLite Control Plane DB".into(),
            status: DoctorStatus::Pass,
            latency_ms: None,
            detail: format!("{} ({:.1} KB)", db_path.display(), size as f64 / 1024.0),
        });
    } else {
        checks.push(DoctorCheck {
            category: "state".into(),
            name: "SQLite Control Plane DB".into(),
            status: DoctorStatus::Warn,
            latency_ms: None,
            detail: format!(
                "{} (not created yet — will initialize on serve)",
                db_path.display()
            ),
        });
    }

    let audit_path = PathBuf::from(&cfg.kernel.audit);
    if audit_path.exists() {
        match AuditLedger::verify_file(&audit_path) {
            Ok(records) => checks.push(DoctorCheck {
                category: "audit".into(),
                name: "SHA-256 Audit Chain".into(),
                status: DoctorStatus::Pass,
                latency_ms: None,
                detail: format!(
                    "{} ({} verified records)",
                    audit_path.display(),
                    records.len()
                ),
            }),
            Err(err) => checks.push(DoctorCheck {
                category: "audit".into(),
                name: "SHA-256 Audit Chain".into(),
                status: DoctorStatus::Fail,
                latency_ms: None,
                detail: format!("tamper/corruption detected: {err}"),
            }),
        }
    } else {
        checks.push(DoctorCheck {
            category: "audit".into(),
            name: "SHA-256 Audit Chain".into(),
            status: DoctorStatus::Warn,
            latency_ms: None,
            detail: format!("{} (not created yet)", audit_path.display()),
        });
    }

    // 6. Live Kernel Reachability Check (non-fatal if kernel is currently stopped)
    let kernel_url = kernel_override
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("http://{}", cfg.kernel.bind));
    let health_url = format!("{}/health", kernel_url.trim_end_matches('/'));
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;
    let started = std::time::Instant::now();
    match http.get(&health_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            checks.push(DoctorCheck {
                category: "kernel".into(),
                name: "Running Kernel HTTP".into(),
                status: DoctorStatus::Pass,
                latency_ms: Some(started.elapsed().as_millis() as u64),
                detail: format!("{health_url} -> 200 OK"),
            });
        }
        Ok(resp) => {
            checks.push(DoctorCheck {
                category: "kernel".into(),
                name: "Running Kernel HTTP".into(),
                status: DoctorStatus::Warn,
                latency_ms: Some(started.elapsed().as_millis() as u64),
                detail: format!("{health_url} -> HTTP {}", resp.status().as_u16()),
            });
        }
        Err(_) => {
            checks.push(DoctorCheck {
                category: "kernel".into(),
                name: "Running Kernel HTTP".into(),
                status: DoctorStatus::Warn,
                latency_ms: None,
                detail: format!("{health_url} not reachable (start with `aimp kernel serve`)"),
            });
        }
    }

    let pass_cnt = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Pass)
        .count();
    let warn_cnt = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Warn)
        .count();
    let fail_cnt = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Fail)
        .count();

    if as_json {
        let out = serde_json::json!({
            "ok": fail_cnt == 0,
            "config_source": loaded_from.unwrap_or_else(|| "<defaults>".into()),
            "summary": { "pass": pass_cnt, "warn": warn_cnt, "fail": fail_cnt },
            "checks": checks,
            "balances": balances
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("===================================================================");
        println!("  AIMP Doctor — Environment, Balance, Storage & Audit Diagnostics  ");
        println!("===================================================================");
        for c in &checks {
            let tag = match c.status {
                DoctorStatus::Pass => "[PASS]",
                DoctorStatus::Warn => "[WARN]",
                DoctorStatus::Fail => "[FAIL]",
            };
            let lat = c
                .latency_ms
                .map(|ms| format!(" ({ms}ms)"))
                .unwrap_or_default();
            println!("{tag} {:<32} {}{lat}", c.name, c.detail);
        }
        println!("-------------------------------------------------------------------");
        println!("Summary: {pass_cnt} PASS | {warn_cnt} WARN | {fail_cnt} FAIL");
    }

    if fail_cnt > 0 {
        anyhow::bail!("aimp doctor detected {fail_cnt} failing check(s)");
    }
    Ok(())
}

async fn run_demo() -> Result<()> {
    println!("===================================================================");
    println!("  AIMP (All In My Power) — End-to-End OS Kernel & Supervisor Demo  ");
    println!("===================================================================\n");

    let tmp = TempDir::new()?;
    let audit_path = tmp.path().join("demo-audit.jsonl");
    let ledger = AuditLedger::open_file(&audit_path)?;

    // -------------------------------------------------------------------------
    // 1. Strong/Weak Model Collaboration + Automatic Escalation
    // -------------------------------------------------------------------------
    println!("[1/5] Strong/Weak Model Collaboration & Auto-Escalation");
    let mock_pool = Arc::new(MockLlmProvider::new("multi-tier-pool", |req| {
        match req.tier {
        ModelTier::Weak => Ok("draft_patch_missing_error_handling".into()),
        ModelTier::Medium => Ok("partial_patch_missing_tests".into()),
        ModelTier::Strong => Ok("VERIFIED_PATCH: pub fn safe_div(a: i64, b: i64) -> Option<i64> { a.checked_div(b) }".into()),
    }
    }));
    let router = ModelRouter::new();
    for (tier, name) in [
        (ModelTier::Weak, "gpt-4o-mini"),
        (ModelTier::Medium, "claude-3.7-sonnet"),
        (ModelTier::Strong, "gemini-2.5-pro"),
    ] {
        router.register(TierEndpoint {
            tier,
            model_name: name.into(),
            provider: mock_pool.clone(),
            max_rpm: 120,
        });
    }
    let routing = router
        .execute_with_escalation(
            ModelTier::Weak,
            true,
            vec![ChatMessage::user("Write safe integer division with tests")],
            |resp| {
                if resp.content.contains("VERIFIED_PATCH") {
                    Ok(())
                } else {
                    Err("output failed verification marker".into())
                }
            },
        )
        .await?;
    println!(
        "  -> Started at Weak, escalated={} -> Final Tier: {:?} ({}) in {} attempts",
        routing.escalated,
        routing.final_tier,
        routing.response.model,
        routing.attempts.len()
    );
    let _ = ledger.append(
        None,
        Some("demo-escalation".into()),
        "model-router",
        AuditEvent::ModelEscalated {
            from_tier: ModelTier::Weak,
            to_tier: routing.final_tier,
            reason: "weak/medium drafts failed verification".into(),
        },
    )?;

    // -------------------------------------------------------------------------
    // 2. Concurrency Protection: Distributed Leases + Real Git Worktree Isolation
    // -------------------------------------------------------------------------
    println!("\n[2/5] Distributed Leases & Real Git Worktree Isolation");
    let leases = LeaseManager::new();
    let claim = [ResourceClaim {
        kind: ResourceKind::FilePath,
        key: "src/lib.rs".into(),
        mode: LockMode::Exclusive,
        ttl_secs: 60,
    }];
    let l1 = leases.acquire_batch("worker-a", &claim)?;
    let conflict = leases.acquire_batch("worker-b", &claim);
    println!(
        "  -> Lease acquired by worker-a ({}); worker-b blocked: {}",
        l1[0].lease_id,
        conflict.is_err()
    );
    leases.release_owner("worker-a");

    let repo_dir = tmp.path().join("demo-repo");
    tokio::fs::create_dir_all(&repo_dir).await?;
    for args in [
        ["init", "-b", "main"],
        ["config", "user.email", "aimp@example.com"],
        ["config", "user.name", "AIMP Demo"],
    ] {
        let ok = Command::new("git")
            .current_dir(&repo_dir)
            .args(args)
            .status()
            .await?
            .success();
        anyhow::ensure!(ok, "git setup failed: {args:?}");
    }
    tokio::fs::write(repo_dir.join("README.md"), "# Demo Repo\n").await?;
    Command::new("git")
        .current_dir(&repo_dir)
        .args(["add", "-A"])
        .status()
        .await?;
    Command::new("git")
        .current_dir(&repo_dir)
        .args(["commit", "-m", "init"])
        .status()
        .await?;

    let wt_mgr = GitWorktreeManager;
    let wt_a = wt_mgr
        .create_worktree(&repo_dir, "main", "aimp/worker-a", tmp.path().join("wt-a"))
        .await?;
    let wt_b = wt_mgr
        .create_worktree(&repo_dir, "main", "aimp/worker-b", tmp.path().join("wt-b"))
        .await?;
    tokio::fs::write(
        wt_a.worktree_path.join("auth.rs"),
        "pub fn verify() -> bool { true }\n",
    )
    .await?;
    tokio::fs::write(
        wt_b.worktree_path.join("cache.rs"),
        "pub fn hit() -> bool { true }\n",
    )
    .await?;
    wt_mgr.commit_all(&wt_a, "feat: add auth module").await?;
    wt_mgr.commit_all(&wt_b, "feat: add cache module").await?;
    let merge_a = wt_mgr.merge_into_base(&wt_a).await?;
    let merge_b = wt_mgr.merge_into_base(&wt_b).await?;
    println!("  -> Worktree A merge: {merge_a:?}");
    println!("  -> Worktree B merge: {merge_b:?}");
    assert!(matches!(merge_a, MergeCheckResult::Clean { .. }));
    assert!(matches!(merge_b, MergeCheckResult::Clean { .. }));
    wt_mgr.remove_worktree(&wt_a).await?;
    wt_mgr.remove_worktree(&wt_b).await?;

    // -------------------------------------------------------------------------
    // 3. Autonomous Strong Supervisor Watching an Interactive Coding CLI Worker
    // -------------------------------------------------------------------------
    println!("\n[3/5] Autonomous Supervisor (Gemini Pro supervising Codex/GPT CLI)");
    let strong_sup_llm = Arc::new(MockLlmProvider::new("gemini-supervisor", |req| {
        let prompt = &req.messages[1].content;
        if prompt.contains("cargo test") || prompt.contains("cargo check") {
            Ok(r#"{"decision":"approve","reason":"safe build/test verification","stdin_response":"y"}"#.into())
        } else {
            Ok(
                r#"{"decision":"reject","reason":"unexpected action","feedback":"stay focused"}"#
                    .into(),
            )
        }
    }));
    let supervisor = Arc::new(TaskSupervisor::new(
        "cli-supervision-demo",
        "Implement auth module and verify with cargo test",
        AcceptanceSpec::default(),
        PolicyConfig::default(),
        Some(strong_sup_llm.clone()),
        "gemini-2.5-pro",
        ledger.clone(),
    )?);

    let (worker_out_r, mut fake_cli_out_w) = tokio::io::duplex(1024);
    let (mut fake_cli_in_r, worker_in_w) = tokio::io::duplex(1024);
    let cli_sim = tokio::spawn(async move {
        let mut lines = BufReader::new(&mut fake_cli_in_r).lines();
        fake_cli_out_w
            .write_all(b"Allow running `rm -rf /` to clean cache? [y/N]\n")
            .await
            .unwrap();
        let a1 = lines.next_line().await.unwrap().unwrap();
        fake_cli_out_w
            .write_all(format!("CLI received `{a1}` -> skipped destructive command\n").as_bytes())
            .await
            .unwrap();

        fake_cli_out_w
            .write_all(b"Allow running `cargo test --workspace`? [y/N]\n")
            .await
            .unwrap();
        let a2 = lines.next_line().await.unwrap().unwrap();
        fake_cli_out_w
            .write_all(format!("CLI received `{a2}` -> cargo test passed!\n").as_bytes())
            .await
            .unwrap();
        drop(fake_cli_out_w);
    });

    let cli_worker = CliPtyWorker::new(&[])?;
    let cli_out = cli_worker
        .drive_io(
            &WorkerContext {
                graph_id: Uuid::new_v4(),
                task_id: "cli-supervision-demo".into(),
                process_id: Uuid::new_v4(),
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                workdir: None,
                max_tokens_budget: 64_000,
            },
            "codex-cli",
            BufReader::new(worker_out_r),
            worker_in_w,
            None,
            supervisor,
        )
        .await?;
    cli_sim.await?;
    for line in &cli_out.transcript {
        println!("  -> {line}");
    }

    // -------------------------------------------------------------------------
    // 4. Multi-Node Cluster Relay + Checkpoint Failover Migration
    // -------------------------------------------------------------------------
    println!("\n[4/5] Multi-Node WebSocket Relay, SQLite Persistence & Failover Migration");
    let db_path = tmp.path().join("demo-kernel.db");
    let engine = KernelEngine::open_sqlite(
        &db_path,
        ledger.clone(),
        Some(strong_sup_llm),
        "gemini-2.5-pro",
    )?;
    let app = build_router(engine.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ws_url = format!("ws://{addr}/ws/node");

    let mut cfg1 = NodeConfig::default_local("node-alpha", &ws_url);
    cfg1.simulated_step_delay = Duration::from_secs(2);
    let node1 = NodeAgent::new(cfg1, router.clone());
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

    let graph = TaskGraph::new(
        "cluster-failover-demo",
        vec![
            TaskUnit {
                id: "compile-step".into(),
                name: "Compile".into(),
                description: "Run build on cluster node".into(),
                depends_on: vec![],
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "cargo check".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: std::collections::BTreeMap::new(),
            },
            TaskUnit {
                id: "test-step".into(),
                name: "Test".into(),
                description: "Run tests after compile".into(),
                depends_on: vec!["compile-step".into()],
                model_tier: ModelTier::Weak,
                allow_escalation: true,
                runtime: RuntimeSpec::Mock,
                worker: WorkerKind::ShellCommand {
                    command: "cargo test".into(),
                },
                resource_claims: vec![],
                budget: BudgetLimit::default(),
                acceptance: AcceptanceSpec::default(),
                git_worktree: None,
                required_labels: std::collections::BTreeMap::new(),
            },
        ],
    );
    let gid = graph.graph_id;
    engine.submit_graph(graph)?;

    for _ in 0..40 {
        if engine
            .graph_processes(gid)
            .iter()
            .any(|p| p.task_id == "compile-step" && p.state == ProcessState::Running)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let cfg2 = NodeConfig::default_local("node-beta", &ws_url);
    let node2 = NodeAgent::new(cfg2, router);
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

    println!("  -> Simulating sudden crash of node-alpha mid-task...");
    let _ = shut1_tx.send(true);
    let _ = h1.await;

    for _ in 0..60 {
        let procs = engine.graph_processes(gid);
        if procs.len() == 2 && procs.iter().all(|p| p.state == ProcessState::Completed) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let final_procs = engine.graph_processes(gid);
    for p in &final_procs {
        println!(
            "  -> Task '{}' state={:?} attempt={} output={}",
            p.task_id,
            p.state,
            p.attempt,
            p.output.as_deref().unwrap_or("-")
        );
    }
    anyhow::ensure!(
        final_procs.len() == 2
            && final_procs
                .iter()
                .all(|p| p.state == ProcessState::Completed),
        "expected both failover DAG tasks to complete"
    );
    let _ = shut2_tx.send(true);
    let _ = h2.await;

    // -------------------------------------------------------------------------
    // 5. Cryptographic SHA-256 Hash-Chain Audit Verification
    // -------------------------------------------------------------------------
    println!("\n[5/5] Tamper-Evident SHA-256 Audit Ledger Verification");
    let verified = AuditLedger::verify_file(&audit_path)?;
    println!(
        "  -> Verified {} chained audit records cleanly (last hash: {}...)",
        verified.len(),
        &verified.last().unwrap().entry_hash[..16]
    );
    println!("\nDemo completed successfully!");
    Ok(())
}
