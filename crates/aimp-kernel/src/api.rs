use crate::bench::{run_runtime_benchmark, RuntimeBenchRequest};
use crate::engine::{
    AssetDiffRequest, FollowUpRequest, KernelEngine, ModelTierHotUpdateRequest,
    NotificationHotUpdateRequest, StorageHotUpdateRequest, SupervisorHotUpdateRequest,
};
use crate::milestone::MilestoneStartRequest;
use crate::planner::GoalPlanRequest;
use crate::scheduler::CreateScheduleRequest;
use crate::swarm::{compile_swarm_request, SwarmCompileRequest};
use aimp_proto::{KernelToNode, NodeToKernel, SupervisionVerdict, TaskGraph};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

const DASHBOARD_HTML: &str = include_str!("../assets/dashboard.html");

#[derive(Debug, Deserialize)]
struct KillRequest {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphsQuery {
    #[serde(default)]
    include_archived: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct AuditQuery {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct BalancesQuery {
    #[serde(default)]
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AssetsQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    has_html: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthRole {
    Admin,
    ReadOnly,
}

#[derive(Debug, Clone, Default)]
pub struct AuthPolicy {
    pub admin_token: Option<String>,
    pub readonly_token: Option<String>,
}

impl AuthPolicy {
    pub fn new(admin_token: Option<String>, readonly_token: Option<String>) -> Self {
        Self {
            admin_token: admin_token.filter(|t| !t.trim().is_empty()),
            readonly_token: readonly_token.filter(|t| !t.trim().is_empty()),
        }
    }

    pub fn is_protected(&self) -> bool {
        self.admin_token.is_some() || self.readonly_token.is_some()
    }
}

pub fn build_router(engine: KernelEngine) -> Router {
    build_router_with_rbac(engine, AuthPolicy::default())
}

/// Builds the Kernel HTTP & WebSocket Relay router with optional Admin Bearer Token authentication.
pub fn build_router_with_auth(engine: KernelEngine, auth_token: Option<String>) -> Router {
    build_router_with_rbac(engine, AuthPolicy::new(auth_token, None))
}

/// Builds the Kernel router with Multi-Role RBAC (`admin_token` full access + `readonly_token` observer).
pub fn build_router_with_rbac(engine: KernelEngine, policy: AuthPolicy) -> Router {
    let policy_arc = Arc::new(policy);

    let protected = Router::new()
        .route("/api/v1/auth/whoami", get(auth_whoami))
        .route("/api/v1/overview", get(overview))
        .route("/api/v1/assets", get(list_assets))
        .route("/api/v1/assets/diff", post(diff_assets))
        .route("/api/v1/bench/runtime", post(bench_runtime))
        .route("/api/v1/nodes", get(list_nodes))
        .route("/api/v1/nodes/join-command", get(node_join_command))
        .route("/api/v1/leases", get(list_leases))
        .route("/api/v1/graphs", get(list_graphs).post(submit_graph))
        .route("/api/v1/graphs/:graph_id/processes", get(graph_processes))
        .route("/api/v1/graphs/:graph_id/archive", post(archive_graph))
        .route("/api/v1/graphs/:graph_id/follow-up", post(follow_up_graph))
        .route(
            "/api/v1/graphs/:graph_id/deliverables",
            get(list_deliverables),
        )
        .route(
            "/api/v1/deliverables/:graph_id/:filename",
            get(download_deliverable),
        )
        .route("/api/v1/gc/run", post(run_gc))
        .route("/api/v1/milestones", get(list_milestones))
        .route("/api/v1/milestones/start", post(start_milestone))
        .route("/api/v1/goals/plan-and-run", post(plan_and_run_goal))
        .route("/api/v1/swarm/compile-submit", post(swarm_compile_submit))
        .route("/api/v1/processes/:process_id/kill", post(kill_process))
        .route(
            "/api/v1/processes/:process_id/output",
            get(fetch_process_output),
        )
        .route("/api/v1/storage/migrate-db", post(migrate_db_storage))
        .route("/api/v1/storage/test", post(test_storage))
        .route("/api/v1/balances", get(provider_balances))
        .route("/api/v1/doctor", get(run_doctor))
        .route("/api/v1/config/runtime", get(runtime_config))
        .route("/api/v1/config/storage", post(hot_update_storage))
        .route("/api/v1/config/supervisor", post(hot_update_supervisor))
        .route("/api/v1/config/models", post(hot_update_model_tier))
        .route("/api/v1/config/models/probe", post(probe_models))
        .route("/api/v1/schedules", get(list_schedules).post(create_schedule))
        .route("/api/v1/schedules/:id/toggle", post(toggle_schedule))
        .route("/api/v1/schedules/:id/run-now", post(run_schedule_now))
        .route("/api/v1/schedules/:id", delete(delete_schedule))
        .route(
            "/api/v1/notifications/config",
            get(notification_config).post(hot_update_notifications),
        )
        .route("/api/v1/notifications/test", post(test_notification))
        .route("/api/v1/approvals", get(list_approvals))
        .route("/api/v1/approvals/:request_id/decide", post(decide_approval))
        .route("/api/v1/costs", get(cost_summary))
        .route("/api/v1/logs", get(list_logs))
        .route("/api/v1/audit", get(list_audit))
        .route("/ws/node", get(ws_node_relay))
        .route("/ws/logs", get(ws_logs_stream))
        .route_layer(middleware::from_fn_with_state(
            policy_arc.clone(),
            require_rbac_auth,
        ))
        .layer(Extension(policy_arc))
        .with_state(engine);

    Router::new()
        .route("/", get(dashboard))
        .route("/health", get(health))
        .merge(protected)
}

async fn require_rbac_auth(
    State(policy): State<Arc<AuthPolicy>>,
    mut req: Request,
    next: Next,
) -> Response {
    if !policy.is_protected() {
        req.extensions_mut().insert(AuthRole::Admin);
        return next.run(req).await;
    }

    let header_tok = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::to_string);

    let query_tok = req.uri().query().and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
    });

    let provided = header_tok.or(query_tok);
    let role = match provided.as_deref() {
        Some(tok) if policy.admin_token.as_deref() == Some(tok) => Some(AuthRole::Admin),
        Some(tok) if policy.readonly_token.as_deref() == Some(tok) => Some(AuthRole::ReadOnly),
        _ => None,
    };

    let Some(role) = role else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized: missing or invalid Bearer token" })),
        )
            .into_response();
    };

    if role == AuthRole::ReadOnly {
        let method = req.method();
        let path = req.uri().path();
        let read_allowed = path != "/ws/node"
            && (*method == Method::GET
                || (*method == Method::POST && path == "/api/v1/assets/diff"));
        if !read_allowed {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "forbidden: read-only observer token cannot execute write operations or node relay"
                })),
            )
                .into_response();
        }
    }

    req.extensions_mut().insert(role);
    next.run(req).await
}

async fn auth_whoami(
    Extension(role): Extension<AuthRole>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
) -> impl IntoResponse {
    Json(json!({
        "auth_mode": if policy.is_protected() { "rbac" } else { "open" },
        "role": role,
        "can_write": role == AuthRole::Admin,
        "readonly_token_enabled": policy.readonly_token.is_some()
    }))
}

async fn list_assets(
    State(engine): State<KernelEngine>,
    Query(q): Query<AssetsQuery>,
) -> impl IntoResponse {
    Json(engine.list_assets(q.q.as_deref(), q.has_html.unwrap_or(false), q.limit))
}

async fn diff_assets(
    State(engine): State<KernelEngine>,
    Json(req): Json<AssetDiffRequest>,
) -> impl IntoResponse {
    match engine
        .diff_assets(req.left_process_id, req.right_process_id)
        .await
    {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(crate::engine::KernelError::ProcessNotFound(pid)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("process asset not found: {pid}") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn bench_runtime(Json(req): Json<RuntimeBenchRequest>) -> impl IntoResponse {
    let report = run_runtime_benchmark(req).await;
    (StatusCode::OK, Json(report)).into_response()
}

async fn dashboard() -> Html<&'static str> {
    Html(DASHBOARD_HTML)
}

async fn health() -> impl IntoResponse {
    Json(json!({ "status": "ok", "service": "aimp-kernel" }))
}

async fn overview(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.overview())
}

async fn list_nodes(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_nodes())
}

async fn node_join_command(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.node_join_command())
}

async fn list_leases(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.leases().active_leases())
}

async fn list_graphs(
    State(engine): State<KernelEngine>,
    Query(q): Query<GraphsQuery>,
) -> impl IntoResponse {
    let include_archived = q.include_archived.unwrap_or(false);
    Json(engine.list_graphs_filtered(include_archived, q.limit))
}

async fn archive_graph(
    State(engine): State<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.archive_graph(graph_id) {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn run_gc(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.run_gc())
}

async fn list_deliverables(
    State(engine): State<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.list_graph_deliverables(graph_id) {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn download_deliverable(
    State(engine): State<KernelEngine>,
    Path((graph_id, filename)): Path<(Uuid, String)>,
) -> impl IntoResponse {
    match engine.read_graph_deliverable(graph_id, &filename) {
        Ok((content, content_type)) => (
            StatusCode::OK,
            [(CONTENT_TYPE, content_type)],
            content,
        )
            .into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_milestones(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_milestone_projects())
}

async fn start_milestone(
    State(engine): State<KernelEngine>,
    Json(req): Json<MilestoneStartRequest>,
) -> impl IntoResponse {
    match engine.start_milestone_project(req).await {
        Ok(proj) => (StatusCode::ACCEPTED, Json(proj)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_approvals(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_pending_approvals())
}

async fn decide_approval(
    State(engine): State<KernelEngine>,
    Path(request_id): Path<Uuid>,
    Json(verdict): Json<SupervisionVerdict>,
) -> impl IntoResponse {
    match engine.decide_human_approval(request_id, verdict) {
        Ok(resolved) => (StatusCode::OK, Json(resolved)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn cost_summary(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.cost_summary())
}

async fn list_logs(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.recent_logs())
}

async fn submit_graph(
    State(engine): State<KernelEngine>,
    Json(graph): Json<TaskGraph>,
) -> impl IntoResponse {
    let graph_id = graph.graph_id;
    match engine.submit_graph(graph) {
        Ok(processes) => (
            StatusCode::ACCEPTED,
            Json(json!({ "graph_id": graph_id, "processes": processes })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn plan_and_run_goal(
    State(engine): State<KernelEngine>,
    Json(req): Json<GoalPlanRequest>,
) -> impl IntoResponse {
    match engine.plan_and_run_goal(req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn swarm_compile_submit(
    State(engine): State<KernelEngine>,
    Json(req): Json<SwarmCompileRequest>,
) -> impl IntoResponse {
    let graph = match compile_swarm_request(req) {
        Ok(g) => g,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("compilation failed: {err}") })),
            )
                .into_response();
        }
    };
    let graph_id = graph.graph_id;
    let unit_count = graph.units.len();
    match engine.submit_graph(graph) {
        Ok(processes) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "graph_id": graph_id,
                "compiled_units": unit_count,
                "processes": processes
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kill_process(
    State(engine): State<KernelEngine>,
    Path(process_id): Path<Uuid>,
    body: Option<Json<KillRequest>>,
) -> impl IntoResponse {
    let reason = body
        .and_then(|Json(b)| b.reason)
        .unwrap_or_else(|| "killed via operator API".to_string());
    match engine.kill_process(process_id, reason) {
        Ok(proc) => (StatusCode::OK, Json(proc)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn fetch_process_output(
    State(engine): State<KernelEngine>,
    Path(process_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.fetch_process_output(process_id).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn migrate_db_storage(State(engine): State<KernelEngine>) -> impl IntoResponse {
    match engine.migrate_db_outputs_to_object_store().await {
        Ok(rep) => (StatusCode::OK, Json(rep)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn test_storage(State(engine): State<KernelEngine>) -> impl IntoResponse {
    let rep = engine.test_object_store().await;
    let status = if rep.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(rep)).into_response()
}

async fn follow_up_graph(
    State(engine): State<KernelEngine>,
    Path(graph_id): Path<Uuid>,
    Json(req): Json<FollowUpRequest>,
) -> impl IntoResponse {
    match engine.follow_up_graph(graph_id, req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(crate::engine::KernelError::GraphNotFound(id)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("graph not found: {id}") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn provider_balances(
    State(engine): State<KernelEngine>,
    Query(q): Query<BalancesQuery>,
) -> impl IntoResponse {
    let list = engine.provider_balances(q.refresh.unwrap_or(false)).await;
    Json(list)
}

async fn run_doctor(State(engine): State<KernelEngine>) -> impl IntoResponse {
    let rep = engine.run_doctor().await;
    Json(rep)
}

async fn runtime_config(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.runtime_config_view())
}

async fn hot_update_storage(
    State(engine): State<KernelEngine>,
    Json(req): Json<StorageHotUpdateRequest>,
) -> impl IntoResponse {
    match engine.hot_update_storage(req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn hot_update_supervisor(
    State(engine): State<KernelEngine>,
    Json(req): Json<SupervisorHotUpdateRequest>,
) -> impl IntoResponse {
    match engine.hot_update_supervisor(req) {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn hot_update_model_tier(
    State(engine): State<KernelEngine>,
    Json(req): Json<ModelTierHotUpdateRequest>,
) -> impl IntoResponse {
    match engine.hot_update_model_tier(req) {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn probe_models(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.probe_models().await)
}

async fn list_schedules(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_schedules())
}

async fn create_schedule(
    State(engine): State<KernelEngine>,
    Json(req): Json<CreateScheduleRequest>,
) -> impl IntoResponse {
    match engine.create_schedule(req) {
        Ok(job) => (StatusCode::CREATED, Json(job)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn toggle_schedule(
    State(engine): State<KernelEngine>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.toggle_schedule(id) {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn run_schedule_now(
    State(engine): State<KernelEngine>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.run_schedule_now(id).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_schedule(
    State(engine): State<KernelEngine>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.delete_schedule(id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn notification_config(State(engine): State<KernelEngine>) -> impl IntoResponse {
    Json(engine.notification_config_view())
}

async fn hot_update_notifications(
    State(engine): State<KernelEngine>,
    Json(req): Json<NotificationHotUpdateRequest>,
) -> impl IntoResponse {
    Json(engine.hot_update_notifications(req))
}

async fn test_notification(State(engine): State<KernelEngine>) -> impl IntoResponse {
    let rep = engine.test_notification().await;
    let status = if rep.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(rep)).into_response()
}

async fn graph_processes(
    State(engine): State<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> impl IntoResponse {
    Json(engine.graph_processes(graph_id))
}

async fn list_audit(
    State(engine): State<KernelEngine>,
    Query(q): Query<AuditQuery>,
) -> impl IntoResponse {
    let mut records = engine.audit().records();
    if let Some(lim) = q.limit {
        if records.len() > lim {
            records = records.split_off(records.len() - lim);
        }
    }
    Json(records)
}

async fn ws_logs_stream(
    ws: WebSocketUpgrade,
    State(engine): State<KernelEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_logs_socket(socket, engine))
}

async fn handle_logs_socket(mut socket: WebSocket, engine: KernelEngine) {
    // Send recent buffered logs first.
    let history = engine.recent_logs();
    for entry in history.iter().rev().take(40).rev() {
        if let Ok(text) = serde_json::to_string(entry) {
            if socket.send(Message::Text(text)).await.is_err() {
                return;
            }
        }
    }

    let mut rx = engine.subscribe_logs();
    while let Ok(entry) = rx.recv().await {
        if let Ok(text) = serde_json::to_string(&entry) {
            if socket.send(Message::Text(text)).await.is_err() {
                break;
            }
        }
    }
}

async fn ws_node_relay(
    ws: WebSocketUpgrade,
    State(engine): State<KernelEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_socket(socket, engine))
}

async fn handle_node_socket(socket: WebSocket, engine: KernelEngine) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<KernelToNode>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Ok(text) = serde_json::to_string(&msg) {
                if ws_tx.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut registered_node_id: Option<String> = None;

    while let Some(Ok(frame)) = ws_rx.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        match serde_json::from_str::<NodeToKernel>(&text) {
            Ok(NodeToKernel::Register {
                node_id,
                name,
                capabilities,
                metrics,
            }) => {
                let session_id =
                    engine.register_node(node_id.clone(), name, capabilities, metrics, tx.clone());
                registered_node_id = Some(node_id);
                let _ = tx.send(KernelToNode::Registered { session_id });
            }
            Ok(NodeToKernel::Heartbeat { node_id, metrics }) => {
                engine.heartbeat(&node_id, metrics);
            }
            Ok(NodeToKernel::ProcessUpdate {
                process_id,
                state,
                container_id,
                checkpoint,
                output,
                error,
                patch,
            }) => {
                if let Some(nid) = registered_node_id.clone() {
                    let eng = engine.clone();
                    tokio::spawn(async move {
                        eng.handle_process_update_with_patch(
                            &nid,
                            process_id,
                            state,
                            container_id,
                            checkpoint,
                            output,
                            error,
                            patch,
                        )
                        .await;
                    });
                }
            }
            Ok(NodeToKernel::ProcessLog {
                process_id,
                stream,
                line,
            }) => {
                debug!(%process_id, %stream, %line, "node process log");
                engine.push_log(Some(process_id), None, stream, line);
            }
            Ok(NodeToKernel::ModelUsage {
                graph_id,
                task_id,
                provider,
                model,
                tier,
                prompt_tokens,
                completion_tokens,
                latency_ms,
            }) => {
                engine.record_model_usage(
                    Some(graph_id),
                    Some(task_id),
                    provider,
                    model,
                    tier,
                    prompt_tokens,
                    completion_tokens,
                    latency_ms,
                );
            }
            Ok(NodeToKernel::SupervisionAsk { request }) => {
                if let Some(nid) = registered_node_id.clone() {
                    let eng = engine.clone();
                    tokio::spawn(async move {
                        eng.handle_supervision_ask(&nid, request).await;
                    });
                }
            }
            Err(err) => {
                warn!("malformed node wire message: {err}");
            }
        }
    }

    writer.abort();
    if let Some(nid) = registered_node_id {
        engine.mark_node_offline(&nid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SqliteStateStore;
    use aimp_supervisor::AuditLedger;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn web_console_overview_and_swarm_compile_endpoints_work() {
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

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let html = client.get(&base).send().await.unwrap().text().await.unwrap();
        assert!(html.contains("AIMP Kernel Console"));

        let resp = client
            .post(format!("{base}/api/v1/swarm/compile-submit"))
            .json(&json!({
                "title": "web-api-test",
                "tasks": [
                    {
                        "id": "plan",
                        "description": "Design API",
                        "model_tier": "strong",
                        "runtime_kind": "mock",
                        "command": "echo plan"
                    },
                    {
                        "id": "code",
                        "description": "Write code",
                        "depends_on": ["plan"],
                        "model_tier": "weak",
                        "runtime_kind": "mock",
                        "command": "echo code",
                        "lock_paths": ["src/api.rs"]
                    }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::ACCEPTED);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["compiled_units"], 2);
        let pid = body["processes"][0]["process_id"].as_str().unwrap();

        let ov: serde_json::Value = client
            .get(format!("{base}/api/v1/overview"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ov["graphs_total"], 1);
        assert_eq!(ov["processes_total"], 2);
        assert_eq!(ov["audit_verified"], true);
        assert!(ov["persistence"].as_str().unwrap().starts_with("sqlite:"));

        let costs: serde_json::Value = client
            .get(format!("{base}/api/v1/costs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(costs["total_calls"], 0);

        let killed: serde_json::Value = client
            .post(format!("{base}/api/v1/processes/{pid}/kill"))
            .json(&json!({ "reason": "operator test abort" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(killed["state"], "killed");

        let planned = client
            .post(format!("{base}/api/v1/goals/plan-and-run"))
            .json(&json!({
                "goal": "制作一个复古像素小镇多小组游戏样段方案",
                "autonomy": "full_auto",
                "max_squads": 4
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(planned.status(), reqwest::StatusCode::ACCEPTED);
        let plan_body: serde_json::Value = planned.json().await.unwrap();
        assert_eq!(plan_body["autonomy"], "full_auto");
        assert!(plan_body["compiled_units"].as_u64().unwrap() >= 3);
        assert!(!plan_body["processes"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn bearer_auth_blocks_unauthenticated_api_and_allows_valid_token() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let app = build_router_with_auth(engine, Some("super-secret-cluster-token".into()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let health = client.get(format!("{base}/health")).send().await.unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);

        let unauth = client
            .get(format!("{base}/api/v1/overview"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let authed = client
            .get(format!("{base}/api/v1/overview"))
            .bearer_auth("super-secret-cluster-token")
            .send()
            .await
            .unwrap();
        assert_eq!(authed.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn rbac_separates_admin_readonly_observer_and_unauthenticated_clients() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let app = build_router_with_rbac(
            engine,
            AuthPolicy::new(Some("admin-secret".into()), Some("observer-readonly".into())),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Unauthenticated -> 401
        let unauth = client
            .get(format!("{base}/api/v1/auth/whoami"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 2. Read-only observer can read whoami & overview & assets -> 200
        let obs_who: serde_json::Value = client
            .get(format!("{base}/api/v1/auth/whoami"))
            .bearer_auth("observer-readonly")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(obs_who["role"], "read_only");
        assert_eq!(obs_who["can_write"], false);

        // 3. Read-only observer is strictly blocked from write endpoints -> 403
        let obs_write = client
            .post(format!("{base}/api/v1/gc/run"))
            .bearer_auth("observer-readonly")
            .send()
            .await
            .unwrap();
        assert_eq!(obs_write.status(), reqwest::StatusCode::FORBIDDEN);

        let obs_bench = client
            .post(format!("{base}/api/v1/bench/runtime"))
            .bearer_auth("observer-readonly")
            .json(&json!({ "runtime": "mock", "concurrency": 1, "iterations": 1 }))
            .send()
            .await
            .unwrap();
        assert_eq!(obs_bench.status(), reqwest::StatusCode::FORBIDDEN);

        // 4. Admin can read and execute writes -> 200
        let adm_who: serde_json::Value = client
            .get(format!("{base}/api/v1/auth/whoami"))
            .bearer_auth("admin-secret")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(adm_who["role"], "admin");
        assert_eq!(adm_who["can_write"], true);

        let adm_bench = client
            .post(format!("{base}/api/v1/bench/runtime"))
            .bearer_auth("admin-secret")
            .json(&json!({ "runtime": "mock", "concurrency": 2, "iterations": 2 }))
            .send()
            .await
            .unwrap();
        assert_eq!(adm_bench.status(), reqwest::StatusCode::OK);
    }
}
