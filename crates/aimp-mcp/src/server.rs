use crate::backend::{ConnectionUpdate, KernelBackend, McpBackendError};
use aimp_kernel::{FollowUpRequest, GoalPlanRequest, MilestoneStartRequest, SwarmCompileRequest};
use aimp_proto::{SupervisionVerdict, TaskGraph};
use aimp_supervisor::AuditLedger;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub const MONITOR_APP_URI: &str = "ui://aimp/monitor.html";
const MONITOR_APP_HTML: &str = include_str!("../assets/monitor_app.html");

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

/// Standard Model Context Protocol (MCP) JSON-RPC 2.0 Server enabling external AI Agents
/// and Swarm orchestrators to act as "compilers" submitting DAGs to `aimp-kernel`.
pub struct McpServer<B: KernelBackend> {
    backend: Arc<B>,
}

impl<B: KernelBackend> McpServer<B> {
    pub fn new(backend: Arc<B>) -> Self {
        Self { backend }
    }

    fn ok_resp(id: Value, result: Value) -> String {
        serde_json::to_string(&JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        })
        .unwrap()
    }

    fn err_resp(id: Value, code: i32, message: impl Into<String>) -> String {
        serde_json::to_string(&JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        })
        .unwrap()
    }

    fn tool_definitions() -> Value {
        json!({
            "tools": [
                {
                    "name": "aimp_whoami",
                    "description": "Show this supervisor's authenticated user ID, role, worker access rules, execution permissions, quota limits, current usage and dispatch blocker. Never returns credentials.",
                    "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
                },
                {
                    "name": "aimp_cluster_status",
                    "description": "Inspect AIMP cluster overview, online compute nodes, container runtimes (Docker/WSL/Host), active resource leases, and SHA-256 audit chain integrity.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                },
                {
                    "name": "aimp_milestone_start",
                    "description": "Start a large multi-milestone project (2..5 sequential milestones M1 -> M2 -> ... -> Mn). Each milestone runs as a clean parallel squad DAG and automatically rolls forward to the next milestone upon completion with compacted handoff summaries.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["goal"],
                        "properties": {
                            "goal": { "type": "string" },
                            "title": { "type": "string" },
                            "milestones_count": { "type": "integer", "description": "2..5 milestones (default 3)" },
                            "squads_per_milestone": { "type": "integer", "description": "2..8 squads per milestone (default 4)" },
                            "autonomy": { "type": "string", "enum": ["full_auto", "supervised"] },
                            "workspace_dir": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "aimp_goal_plan_and_run",
                    "description": "Invoke AIMP's built-in 00 Master Planner to automatically decompose a high-level natural-language goal (game production, research report, content studio, or software engineering) into a multi-squad DAG and run it autonomously without manual confirmation when autonomy='full_auto'.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["goal"],
                        "properties": {
                            "goal": { "type": "string", "description": "Natural-language goal description" },
                            "title": { "type": "string", "description": "Optional short title" },
                            "autonomy": { "type": "string", "enum": ["full_auto", "supervised"], "description": "Default full_auto (no human confirmation pauses)" },
                            "max_squads": { "type": "integer", "description": "Target squad count (2..8, default 4)" },
                            "workspace_dir": { "type": "string", "description": "Optional workspace path context" },
                            "auto_dispatch": { "type": "boolean", "description": "Dispatch immediately after planning (default true)" }
                        }
                    }
                },
                {
                    "name": "aimp_compile_and_submit",
                    "description": "Agent-as-Compiler / Swarm Adapter tool: compiles a high-level multi-model task plan (DAG dependencies, Strong/Medium/Weak tiers, Docker/WSL/Host runtimes, file locks, Git worktrees) into validated TaskGraph IR and dispatches it to aimp-kernel.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["title", "tasks"],
                        "properties": {
                            "title": { "type": "string", "description": "Human-readable title of the task graph" },
                            "tasks": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["id", "description"],
                                    "properties": {
                                        "id": { "type": "string" },
                                        "name": { "type": "string" },
                                        "description": { "type": "string" },
                                        "depends_on": { "type": "array", "items": { "type": "string" } },
                                        "model_tier": { "type": "string", "enum": ["weak", "medium", "strong"] },
                                        "allow_escalation": { "type": "boolean" },
                                        "runtime_kind": { "type": "string", "enum": ["docker", "wsl", "host_process", "mock"] },
                                        "image": { "type": "string" },
                                        "cpus": { "type": "number", "minimum": 0.01, "description": "Docker CPU cores, for example 0.5 for 500 millicores." },
                                        "memory_mb": { "type": "integer", "minimum": 1, "description": "Docker memory in MiB." },
                                        "gpus": { "type": "string", "description": "Docker GPU count as a decimal string. Omit for CPU-only." },
                                        "workdir": { "type": "string" },
                                        "command": { "type": "string" },
                                        "prompt": { "type": "string" },
                                        "system_prompt": { "type": "string" },
                                        "coding_agent": { "type": "boolean", "description": "Enable multi-turn autonomous file read/write/command tool loop" },
                                        "max_turns": { "type": "integer", "description": "Max tool turns for coding_agent (default 8)" },
                                        "cli_program": { "type": "string" },
                                        "lock_paths": { "type": "array", "items": { "type": "string" } },
                                        "read_paths": { "type": "array", "items": { "type": "string" } },
                                        "worktree_repo": { "type": "string" },
                                        "worktree_repo_url": { "type": "string", "description": "Remote Git URL for cross-machine node clone + patch sync" },
                                        "worktree_base_branch": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                },
                {
                    "name": "aimp_submit_task_graph",
                    "description": "Submit a raw pre-compiled aimp-proto TaskGraph JSON IR directly to aimp-kernel.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["graph"],
                        "properties": {
                            "graph": { "type": "object", "description": "Full TaskGraph IR object" }
                        }
                    }
                },
                {
                    "name": "aimp_get_graph_status",
                    "description": "Fetch live process records, states, model tiers, checkpoints, outputs, and errors for a submitted TaskGraph.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["graph_id"],
                        "properties": {
                            "graph_id": { "type": "string", "description": "UUID of the TaskGraph" }
                        }
                    }
                },
                {
                    "name": "aimp_list_leases",
                    "description": "List all currently active distributed resource leases (file paths, branches, GPUs, ports) to prevent concurrent conflicts.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                },
                {
                    "name": "aimp_kill_process",
                    "description": "Terminate a running or pending OS process on the cluster and release its distributed resource leases.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["process_id"],
                        "properties": {
                            "process_id": { "type": "string" },
                            "reason": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "aimp_list_approvals",
                    "description": "List all pending Human-in-the-Loop approval requests where a TaskSupervisor escalated an uncertain/high-risk action.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                },
                {
                    "name": "aimp_decide_approval",
                    "description": "Decide a pending approval. If detached, approve requeues the task and may repeat prior steps, reject fails it, and terminate kills it. A retry requires fresh approval for sensitive actions.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["request_id", "verdict"],
                        "properties": {
                            "request_id": { "type": "string" },
                            "expected_detached": { "type": "boolean", "description": "Set to the detached flag from the reviewed request. Required true for an interrupted session." },
                            "verdict": { "type": "object", "description": "SupervisionVerdict JSON object (e.g. {\"decision\":\"approve\",\"reason\":\"ok\"})" }
                        }
                    }
                },
                {
                    "name": "aimp_cost_summary",
                    "description": "Inspect cumulative token consumption, average latency, and estimated USD cost broken down by model and provider.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                },
                {
                    "name": "aimp_open_monitor",
                    "title": "AIMP Cluster Monitor",
                    "description": "Open the live AIMP OS Cluster Monitor UI (nodes, TaskGraph progress, real upstream model balances, SQLite/OSS storage status). Accepts empty arguments `{}`.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "refresh_balances": {
                                "type": "boolean",
                                "description": "Force-refresh live upstream provider balances (default false, uses 60s cache)"
                            }
                        }
                    },
                    "_meta": {
                        "ui": {
                            "resourceUri": MONITOR_APP_URI
                        },
                        "com.google.antigravity/ui": {
                            "entrypoints": [
                                {
                                    "type": "aux_pane",
                                    "title": "AIMP 集群监视器",
                                    "hideFloatingComposer": true
                                },
                                { "type": "global", "title": "AIMP OS" }
                            ]
                        }
                    }
                },
                {
                    "name": "aimp_resume_paused_quota",
                    "description": "Immediately wake and re-schedule all processes currently hibernated in PausedQuota state (after quota cooldown or top-up).",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "reason": {
                                "type": "string",
                                "description": "Optional audit reason for waking hibernated processes"
                            }
                        }
                    }
                },
                {
                    "name": "aimp_provider_balances",
                    "description": "Query real upstream account balances & remaining quotas (DeepSeek /user/balance, OpenRouter /api/v1/auth/key) configured in aimp-kernel.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "refresh": {
                                "type": "boolean",
                                "description": "Bypass the 60-second balance cache and query live upstream APIs"
                            }
                        }
                    }
                },
                {
                    "name": "aimp_follow_up_graph",
                    "description": "Launch an incremental v2/vN follow-up TaskGraph based on a completed graph's clean deliverables stored in Object Storage (OSS/Hybrid/Local).",
                    "inputSchema": {
                        "type": "object",
                        "required": ["graph_id", "instruction"],
                        "properties": {
                            "graph_id": { "type": "string", "description": "UUID of the source TaskGraph to iterate on" },
                            "instruction": { "type": "string", "description": "Refinement or new feature instructions for the next version" },
                            "title": { "type": "string", "description": "Optional custom title (defaults to bumping '· v2')" },
                            "autonomy": { "type": "string", "enum": ["full_auto", "supervised"] },
                            "max_squads": { "type": "integer", "description": "Target squad count (2..8)" },
                            "workspace_dir": { "type": "string" }
                        }
                    }
                },
                {
                    "name": "aimp_configure_connection",
                    "description": "App-only connection configuration tool used by the AIMP Cluster Monitor side pane to update Kernel URL and access token at runtime and persist to ~/.aimp/mcp-connection.json.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "kernel_url": {
                                "type": "string",
                                "description": "Kernel base URL, e.g. http://192.168.13.10:7070"
                            },
                            "auth_token": {
                                "type": "string",
                                "description": "Supervisor token or admin password (leave omitted/empty to keep existing token)"
                            },
                            "clear_token": {
                                "type": "boolean",
                                "description": "Clear saved access token"
                            },
                            "test_only": {
                                "type": "boolean",
                                "description": "Only probe current connection without modifying saved settings"
                            }
                        }
                    },
                    "_meta": {
                        "ui": {
                            "visibility": ["app"]
                        }
                    }
                },
                {
                    "name": "aimp_audit_trail",
                    "description": "Retrieve and cryptographically verify SHA-256 hash-chained supervisor & kernel audit records.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "task_id": { "type": "string", "description": "Optional task_id filter" },
                            "limit": { "type": "integer", "description": "Max recent records to return (default 50)" }
                        }
                    }
                }
            ]
        })
    }

    fn resource_definitions() -> Value {
        json!({
            "resources": [
                {
                    "uri": "aimp://cluster/overview",
                    "name": "AIMP Cluster Overview",
                    "description": "Live cluster nodes, process state counts, leases, persistence mode, and audit integrity.",
                    "mimeType": "application/json"
                },
                {
                    "uri": "aimp://audit/latest",
                    "name": "Latest Tamper-Evident Audit Records",
                    "description": "Most recent SHA-256 hash-chained supervision and scheduling records.",
                    "mimeType": "application/json"
                },
                {
                    "uri": MONITOR_APP_URI,
                    "name": "AIMP Cluster Monitor App",
                    "description": "Interactive SEP-1865 MCP App displaying AIMP cluster nodes, TaskGraphs, real upstream balances, and OSS storage status.",
                    "mimeType": "text/html;profile=mcp-app",
                    "_meta": {
                        "ui": {
                            "prefersBorder": false
                        }
                    }
                }
            ]
        })
    }

    async fn call_tool(&self, name: &str, args: Value) -> Result<Value, String> {
        match name {
            "aimp_whoami" => self.backend.whoami().await.map_err(|e| e.to_string()),
            "aimp_cluster_status" => {
                let overview = self
                    .backend
                    .overview()
                    .await
                    .map_err(|e| e.to_string())?;
                let nodes = self
                    .backend
                    .list_nodes()
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "overview": overview, "nodes": nodes }))
            }
            "aimp_milestone_start" => {
                let req: MilestoneStartRequest = serde_json::from_value(args)
                    .map_err(|e| format!("invalid milestone request: {e}"))?;
                let proj = self
                    .backend
                    .start_milestone_project(req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(proj).unwrap())
            }
            "aimp_goal_plan_and_run" => {
                let req: GoalPlanRequest =
                    serde_json::from_value(args).map_err(|e| format!("invalid goal plan request: {e}"))?;
                let resp = self
                    .backend
                    .plan_and_run_goal(req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(resp).unwrap())
            }
            "aimp_compile_and_submit" => {
                let req: SwarmCompileRequest =
                    serde_json::from_value(args).map_err(|e| format!("invalid swarm plan: {e}"))?;
                self.backend
                    .compile_and_submit(req)
                    .await
                    .map_err(|e| e.to_string())
            }
            "aimp_submit_task_graph" => {
                let raw = args
                    .get("graph")
                    .cloned()
                    .ok_or_else(|| "missing `graph` argument".to_string())?;
                let graph: TaskGraph =
                    serde_json::from_value(raw).map_err(|e| format!("invalid TaskGraph: {e}"))?;
                self.backend
                    .submit_graph(graph)
                    .await
                    .map_err(|e| e.to_string())
            }
            "aimp_get_graph_status" => {
                let gid_str = args
                    .get("graph_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `graph_id` string".to_string())?;
                let gid = Uuid::parse_str(gid_str).map_err(|e| format!("invalid UUID: {e}"))?;
                let procs = self
                    .backend
                    .graph_processes(gid)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "graph_id": gid, "processes": procs }))
            }
            "aimp_list_leases" => self
                .backend
                .list_leases()
                .await
                .map_err(|e| e.to_string()),
            "aimp_kill_process" => {
                let pid_str = args
                    .get("process_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `process_id` string".to_string())?;
                let pid = Uuid::parse_str(pid_str).map_err(|e| format!("invalid UUID: {e}"))?;
                let reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("killed via MCP client")
                    .to_string();
                let proc = self
                    .backend
                    .kill_process(pid, reason)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(proc).unwrap())
            }
            "aimp_list_approvals" => {
                let list = self
                    .backend
                    .list_approvals()
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "pending": list }))
            }
            "aimp_decide_approval" => {
                let req_str = args
                    .get("request_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `request_id` string".to_string())?;
                let req_id =
                    Uuid::parse_str(req_str).map_err(|e| format!("invalid UUID: {e}"))?;
                let raw_verdict = args
                    .get("verdict")
                    .cloned()
                    .ok_or_else(|| "missing `verdict` object".to_string())?;
                let verdict: SupervisionVerdict = serde_json::from_value(raw_verdict)
                    .map_err(|e| format!("invalid SupervisionVerdict: {e}"))?;
                let resolved = self
                    .backend
                    .decide_approval(req_id, verdict, args.get("expected_detached").and_then(Value::as_bool).unwrap_or(false))
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(resolved).unwrap())
            }
            "aimp_cost_summary" => {
                let summary = self
                    .backend
                    .cost_summary()
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(summary).unwrap())
            }
            "aimp_open_monitor" => {
                let refresh = args
                    .get("refresh_balances")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let connection = self.backend.connection_status();
                let kernel_url = self.backend.kernel_url();
                match self.backend.overview().await {
                    Ok(overview) => {
                        let identity = self.backend.whoami().await.ok();
                        let nodes = self.backend.list_nodes().await.unwrap_or_default();
                        let graphs = self.backend.list_graphs(12).await.unwrap_or_default();
                        let balances = self
                            .backend
                            .provider_balances(refresh)
                            .await
                            .unwrap_or_default();
                        let approvals = self.backend.list_approvals().await.unwrap_or_default();
                        Ok(json!({
                            "connected": true,
                            "connection_error": Value::Null,
                            "connection": connection,
                            "identity": identity,
                            "kernel_url": kernel_url,
                            "overview": overview,
                            "nodes": nodes,
                            "graphs": graphs,
                            "balances": balances,
                            "approvals": approvals
                        }))
                    }
                    Err(err) => {
                        let friendly = format_connection_error(&err);
                        Ok(json!({
                            "connected": false,
                            "connection_error": friendly,
                            "connection": connection,
                            "identity": Value::Null,
                            "kernel_url": kernel_url,
                            "overview": Value::Null,
                            "nodes": [],
                            "graphs": [],
                            "balances": [],
                            "approvals": []
                        }))
                    }
                }
            }
            "aimp_configure_connection" => {
                let test_only = args
                    .get("test_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let connection = if test_only {
                    self.backend.connection_status()
                } else {
                    let update = ConnectionUpdate {
                        kernel_url: args
                            .get("kernel_url")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        auth_token: args
                            .get("auth_token")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        clear_token: args
                            .get("clear_token")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        persist: true,
                    };
                    self.backend.update_connection(update)?
                };
                match self.backend.whoami().await {
                    Ok(identity) => {
                        let role = identity["role"].as_str().unwrap_or("unknown");
                        let uid = identity["user_id"].as_str().unwrap_or("anonymous");
                        Ok(json!({
                            "ok": true,
                            "message": format!("连接成功 · 当前身份：{uid} ({role})"),
                            "connection": connection,
                            "identity": identity
                        }))
                    }
                    Err(err) => Ok(json!({
                        "ok": false,
                        "message": format_connection_error(&err),
                        "connection": connection,
                        "identity": Value::Null
                    })),
                }
            }
            "aimp_resume_paused_quota" => {
                let reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("resumed via Antigravity MCP")
                    .to_string();
                self.backend
                    .resume_all_paused_quota(reason)
                    .await
                    .map_err(|e| e.to_string())
            }
            "aimp_provider_balances" => {
                let refresh = args
                    .get("refresh")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let balances = self
                    .backend
                    .provider_balances(refresh)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "balances": balances }))
            }
            "aimp_follow_up_graph" => {
                let gid_str = args
                    .get("graph_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `graph_id` string".to_string())?;
                let gid = Uuid::parse_str(gid_str).map_err(|e| format!("invalid UUID: {e}"))?;
                let req: FollowUpRequest = serde_json::from_value(args)
                    .map_err(|e| format!("invalid follow-up request: {e}"))?;
                let resp = self
                    .backend
                    .follow_up_graph(gid, req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(resp).unwrap())
            }
            "aimp_audit_trail" => {
                let records = self
                    .backend
                    .audit_records()
                    .await
                    .map_err(|e| e.to_string())?;
                let identity = self.backend.whoami().await.map_err(|e| e.to_string())?;
                let filtered_chain = identity["role"] == "supervisor";
                // Only the kernel has the complete chain for a supervisor's filtered view.
                let chain_valid = if filtered_chain {
                    self.backend
                        .overview()
                        .await
                        .map_err(|e| e.to_string())?
                        .audit_verified
                } else {
                    AuditLedger::verify_records(&records).is_ok()
                };
                let filter_task = args.get("task_id").and_then(Value::as_str);
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                let filtered: Vec<_> = records
                    .into_iter()
                    .filter(|r| match filter_task {
                        Some(tid) => r.task_id.as_deref() == Some(tid),
                        None => true,
                    })
                    .rev()
                    .take(limit)
                    .collect();
                Ok(json!({
                    "chain_verified": chain_valid,
                    "verified_by": if filtered_chain { "kernel" } else { "mcp" },
                    "returned": filtered.len(),
                    "records": filtered
                }))
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }

    async fn read_resource(&self, uri: &str) -> Result<Value, String> {
        match uri {
            "aimp://cluster/overview" => {
                let overview = self
                    .backend
                    .overview()
                    .await
                    .map_err(|e| e.to_string())?;
                let text = serde_json::to_string_pretty(&overview).unwrap();
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text
                    }]
                }))
            }
            "aimp://audit/latest" => {
                let records = self
                    .backend
                    .audit_records()
                    .await
                    .map_err(|e| e.to_string())?;
                let tail: Vec<_> = records.into_iter().rev().take(25).collect();
                let text = serde_json::to_string_pretty(&tail).unwrap();
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text
                    }]
                }))
            }
            MONITOR_APP_URI => {
                let html = std::env::var("AIMP_MONITOR_HTML")
                    .ok()
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| MONITOR_APP_HTML.to_string());
                Ok(json!({
                    "contents": [{
                        "uri": MONITOR_APP_URI,
                        "mimeType": "text/html;profile=mcp-app",
                        "text": html
                    }]
                }))
            }
            other => Err(format!("unknown resource URI: {other}")),
        }
    }

    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let req: JsonRpcRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(err) => {
                return Some(Self::err_resp(
                    Value::Null,
                    -32700,
                    format!("parse error: {err}"),
                ));
            }
        };

        // JSON-RPC notifications have no `id` and expect no reply.
        let id = req.id?;

        let response = match req.method.as_str() {
            "initialize" => Self::ok_resp(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {},
                        "resources": {}
                    },
                    "serverInfo": {
                        "name": "aimp-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ),
            "ping" => Self::ok_resp(id, json!({})),
            "tools/list" => Self::ok_resp(id, Self::tool_definitions()),
            "tools/call" => {
                let tool_name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tool_args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.call_tool(tool_name, tool_args).await {
                    Ok(payload) => {
                        let mut result_obj = json!({
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&payload).unwrap()
                            }],
                            "isError": false
                        });
                        if payload.is_object() {
                            result_obj["structuredContent"] = payload;
                        }
                        Self::ok_resp(id, result_obj)
                    }
                    Err(err_msg) => Self::ok_resp(
                        id,
                        json!({
                            "content": [{
                                "type": "text",
                                "text": err_msg
                            }],
                            "isError": true
                        }),
                    ),
                }
            }
            "resources/list" => Self::ok_resp(id, Self::resource_definitions()),
            "resources/read" => {
                let uri = req
                    .params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match self.read_resource(uri).await {
                    Ok(payload) => Self::ok_resp(id, payload),
                    Err(msg) => Self::err_resp(id, -32602, msg),
                }
            }
            other => Self::err_resp(id, -32601, format!("method not found: {other}")),
        };

        Some(response)
    }

    pub async fn serve_io<R, W>(&self, reader: R, mut writer: W) -> std::io::Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = reader.lines();
        while let Some(line) = lines.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle_line(&line).await {
                writer.write_all(reply.as_bytes()).await?;
                writer.write_all(b"\n").await?;
                writer.flush().await?;
            }
        }
        Ok(())
    }

    pub async fn serve_stdio(&self) -> std::io::Result<()> {
        let stdin = BufReader::new(tokio::io::stdin());
        let stdout = tokio::io::stdout();
        self.serve_io(stdin, stdout).await
    }
}

fn format_connection_error(err: &McpBackendError) -> String {
    match err {
        McpBackendError::RemoteStatus { status: 401, .. } => {
            "认证失败 (HTTP 401)：请在「连接设置」填写有效的访问令牌（Supervisor 令牌或管理员口令）。".into()
        }
        McpBackendError::RemoteStatus { status: 403, .. } => {
            "权限不足 (HTTP 403)：当前令牌无权访问该接口，请检查账号权限。".into()
        }
        McpBackendError::Http(e) => {
            format!("无法连接到 Kernel（请检查地址与网络连通性）：{e}")
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HttpKernelClient;
    use aimp_kernel::{build_router, KernelEngine, SqliteStateStore};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn mcp_stdio_end_to_end_compiles_submits_inspects_and_audits() {
        // Spin up a real SQLite-backed aimp-kernel HTTP server.
        let store = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(store, AuditLedger::in_memory(), None, "gemini-2.5-pro")
                .unwrap();
        let app = build_router(engine);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Arc::new(HttpKernelClient::new(format!("http://{addr}")));
        let server = Arc::new(McpServer::new(client));

        let (server_in_r, mut agent_in_w) = tokio::io::duplex(8192);
        let (agent_out_r, server_out_w) = tokio::io::duplex(8192);

        let srv_handle = tokio::spawn(async move {
            server
                .serve_io(BufReader::new(server_in_r), server_out_w)
                .await
                .unwrap();
        });

        let mut replies = BufReader::new(agent_out_r).lines();

        // 1. initialize
        agent_in_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        let r1: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r1["result"]["serverInfo"]["name"], "aimp-mcp");

        // 2. notifications/initialized (no response expected)
        agent_in_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();

        // 3. tools/list
        agent_in_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let r2: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r2["result"]["tools"].as_array().unwrap().len(), 18);

        // 4. tools/call -> aimp_compile_and_submit
        let compile_call = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "aimp_compile_and_submit",
                "arguments": {
                    "title": "mcp-swarm-job",
                    "tasks": [
                        {
                            "id": "design",
                            "description": "Architect solution",
                            "model_tier": "strong",
                            "runtime_kind": "mock",
                            "command": "echo design"
                        },
                        {
                            "id": "build",
                            "description": "Implement feature",
                            "depends_on": ["design"],
                            "model_tier": "weak",
                            "runtime_kind": "mock",
                            "command": "echo build",
                            "lock_paths": ["src/feature.rs"]
                        }
                    ]
                }
            }
        });
        agent_in_w
            .write_all(format!("{compile_call}\n").as_bytes())
            .await
            .unwrap();
        let r3: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r3["result"]["isError"], false);
        let payload: Value =
            serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let graph_id = payload["graph_id"].as_str().unwrap().to_string();
        assert_eq!(payload["compiled_units"], 2);

        // 5. tools/call -> aimp_get_graph_status
        let status_call = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "aimp_get_graph_status",
                "arguments": { "graph_id": graph_id }
            }
        });
        agent_in_w
            .write_all(format!("{status_call}\n").as_bytes())
            .await
            .unwrap();
        let r4: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        let status_payload: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status_payload["processes"].as_array().unwrap().len(), 2);

        // 6. tools/call -> aimp_audit_trail
        agent_in_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"aimp_audit_trail\",\"arguments\":{}}}\n",
            )
            .await
            .unwrap();
        let r5: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        let audit_payload: Value =
            serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(audit_payload["chain_verified"], true);

        // 7. resources/read -> aimp://cluster/overview
        agent_in_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"resources/read\",\"params\":{\"uri\":\"aimp://cluster/overview\"}}\n",
            )
            .await
            .unwrap();
        let r6: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        let ov_text = r6["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(ov_text.contains("\"graphs_total\": 1"));

        // 8. resources/read -> ui://aimp/monitor.html (SEP-1865 MCP App)
        agent_in_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"resources/read\",\"params\":{\"uri\":\"ui://aimp/monitor.html\"}}\n",
            )
            .await
            .unwrap();
        let r7: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            r7["result"]["contents"][0]["mimeType"],
            "text/html;profile=mcp-app"
        );
        assert!(r7["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("AIMP OS"));

        // 9. tools/call -> aimp_open_monitor (empty args entrypoint launch)
        agent_in_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"aimp_open_monitor\",\"arguments\":{}}}\n",
            )
            .await
            .unwrap();
        let r8: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r8["result"]["isError"], false);
        assert!(r8["result"]["structuredContent"]["overview"]["graphs_total"] == 1);

        drop(agent_in_w);
        srv_handle.await.unwrap();
    }

    #[tokio::test]
    async fn app_only_connection_config_hot_reloads_masks_token_and_handles_offline_monitor() {
        let cfg_path = std::env::temp_dir().join(format!("aimp-mcp-test-{}.json", Uuid::new_v4()));

        // Spin up a real RBAC-protected aimp-kernel HTTP server.
        let store = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
        let secret = "super-secret-admin-pass-9876";
        let app = aimp_kernel::build_router_with_auth(engine, Some(secret.to_string()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // Start client pointing at an unreachable port without a token.
        let client = Arc::new(HttpKernelClient::with_persistence(
            "http://127.0.0.1:1",
            None,
            Some(cfg_path.clone()),
        ));
        let server = Arc::new(McpServer::new(client));

        // 1. tools/list must hide aimp_configure_connection from the LLM model (`visibility: ["app"]`).
        let defs = McpServer::<HttpKernelClient>::tool_definitions();
        let cfg_tool = defs["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "aimp_configure_connection")
            .unwrap();
        assert_eq!(cfg_tool["_meta"]["ui"]["visibility"], json!(["app"]));

        // 2. aimp_open_monitor returns connected=false gracefully even when Kernel is unreachable.
        let offline = server.call_tool("aimp_open_monitor", json!({})).await.unwrap();
        assert_eq!(offline["connected"], false);
        assert!(offline["connection_error"].as_str().unwrap().contains("无法连接"));

        // 3. Hot-update URL + token via app-only tool -> connects immediately & never leaks raw secret.
        let updated = server
            .call_tool(
                "aimp_configure_connection",
                json!({
                    "kernel_url": format!("http://{addr}"),
                    "auth_token": secret
                }),
            )
            .await
            .unwrap();
        assert_eq!(updated["ok"], true);
        assert_eq!(updated["connection"]["token_configured"], true);
        assert_eq!(updated["connection"]["token_masked"], "****9876");
        assert!(!updated.to_string().contains(secret));

        // 4. Persisted JSON file holds the new settings for next restart.
        let saved = crate::backend::load_saved_connection(&cfg_path).unwrap();
        assert_eq!(saved.kernel_url.as_deref(), Some(format!("http://{addr}").as_str()));
        assert_eq!(saved.auth_token.as_deref(), Some(secret));

        // 5. Subsequent aimp_open_monitor succeeds without restarting the MCP server.
        let online = server.call_tool("aimp_open_monitor", json!({})).await.unwrap();
        assert_eq!(online["connected"], true);
        assert_eq!(online["connection"]["token_masked"], "****9876");

        let _ = std::fs::remove_file(&cfg_path);
    }
}
