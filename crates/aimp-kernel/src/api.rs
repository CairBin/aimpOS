use crate::auth::{
    session_cookie, AccountChange, DirectoryError, GroupChange, Principal, SESSION_COOKIE_NAME,
    SESSION_SECONDS,
};
pub use crate::auth::{AuthPolicy, AuthRole};
use crate::bench::{run_runtime_benchmark, RuntimeBenchRequest};
use crate::engine::{fleet, KernelError};
use crate::engine::{
    AssetDiffRequest, FollowUpRequest, KernelEngine, ModelTestChatRequest,
    ModelTierHotUpdateRequest, NotificationHotUpdateRequest, StorageHotUpdateRequest,
    SupervisorHotUpdateRequest,
};
use crate::milestone::MilestoneStartRequest;
use crate::planner::GoalPlanRequest;
use crate::scheduler::CreateScheduleRequest;
use crate::swarm::{compile_swarm_request_with_defaults, SwarmCompileRequest};
use aimp_proto::{KernelToNode, NodeToKernel, SupervisionVerdict, TaskGraph};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

const DASHBOARD_HTML: &str = include_str!("../assets/dashboard.html");

#[derive(Debug, Deserialize)]
struct KillRequest {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    password: String,
}

#[derive(Debug, Deserialize)]
struct ResumeAllRequest {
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
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoragePurgeRequest {
    scope: String,
}

#[derive(Debug, Default, Deserialize)]
struct ReconcileQuery {
    #[serde(default)]
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileRequest {
    #[serde(default)]
    prune_orphans: bool,
    scan_id: Option<Uuid>,
    #[serde(default)]
    user_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBackupRequest {
    #[serde(default)]
    encrypt: bool,
    #[serde(default)]
    upload_to_oss: bool,
    #[serde(default)]
    label: Option<String>,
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

#[derive(Debug, Deserialize)]
struct ProcessFileQuery {
    path: String,
    #[serde(default)]
    download: Option<String>,
}

pub fn build_router(engine: KernelEngine) -> Router {
    build_router_with_rbac(engine, AuthPolicy::default())
}

/// Builds the Kernel HTTP & WebSocket Relay router with optional Admin Bearer Token authentication.
pub fn build_router_with_auth(engine: KernelEngine, auth_token: Option<String>) -> Router {
    build_router_with_rbac(engine, AuthPolicy::new(auth_token, None))
}

/// Routes exposed to supervisors must use the scoped engine supplied by the auth middleware.
pub fn build_router_with_rbac(engine: KernelEngine, policy: AuthPolicy) -> Router {
    try_build_router_with_rbac(engine, policy).expect("invalid Kernel account directory")
}

/// Validate persisted grants before the listener and background scheduler start.
pub fn try_build_router_with_rbac(
    engine: KernelEngine,
    mut policy: AuthPolicy,
) -> Result<Router, String> {
    policy.bind_registry(&engine)?;
    policy.initialize_directory(&engine)?;
    Ok(router_with_directory(engine, Arc::new(policy), true))
}

/// Builds separated `(web_router, ws_router)` sharing the exact same `AuthPolicy` & sessions:
/// - `web_router`: serves Web Console (`/`), `/health`, and `/api/v1/*` (no WebSocket routes)
/// - `ws_router`: serves `/ws/node` (compute node relay), `/ws/logs` (live logs), and `/health`
pub fn try_build_split_routers_with_rbac(
    engine: KernelEngine,
    mut policy: AuthPolicy,
) -> Result<(Router, Router), String> {
    policy.bind_registry(&engine)?;
    policy.initialize_directory(&engine)?;
    let policy_arc = Arc::new(policy);
    let web = router_with_directory(engine.clone(), policy_arc.clone(), false);
    let ws = ws_only_router(engine, policy_arc);
    Ok((web, ws))
}

fn ws_only_router(engine: KernelEngine, policy_arc: Arc<AuthPolicy>) -> Router {
    let logs = Router::new().route("/ws/logs", get(ws_logs_stream));
    let relay = Router::new()
        .route("/ws/node", get(ws_node_relay))
        .route_layer(middleware::from_fn(require_cluster_role));
    let protected_ws = logs
        .merge(relay)
        .route_layer(middleware::from_fn_with_state(
            (policy_arc.clone(), engine),
            require_rbac_auth,
        ))
        .layer(Extension(policy_arc));

    Router::new()
        .route("/health", get(health))
        .merge(protected_ws)
}

fn router_with_directory(
    engine: KernelEngine,
    policy_arc: Arc<AuthPolicy>,
    include_ws: bool,
) -> Router {

    let tasks = Router::new()
        .route("/api/v1/worker/update", post(worker_update))
        .route("/api/v1/resources/users", get(user_resources))
        .route("/api/v1/auth/whoami", get(auth_whoami))
        .route("/api/v1/overview", get(overview))
        .route("/api/v1/assets", get(list_assets))
        .route("/api/v1/assets/diff", post(diff_assets))
        .route("/api/v1/nodes", get(list_nodes))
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
            "/api/v1/graphs/:graph_id/bundle.zip",
            get(download_graph_bundle_zip),
        )
        .route(
            "/api/v1/deliverables/:graph_id/:filename",
            get(download_deliverable),
        )
        .route("/api/v1/milestones", get(list_milestones))
        .route("/api/v1/milestones/start", post(start_milestone))
        .route("/api/v1/goals/plan-and-run", post(plan_and_run_goal))
        .route("/api/v1/swarm/compile-submit", post(swarm_compile_submit))
        .route("/api/v1/processes/:process_id/kill", post(kill_process))
        .route("/api/v1/processes/:process_id/resume", post(resume_process))
        .route("/api/v1/quota/resume-all", post(resume_all_paused_quota))
        .route(
            "/api/v1/processes/:process_id/output",
            get(fetch_process_output),
        )
        .route(
            "/api/v1/processes/:process_id/files",
            get(list_process_files),
        )
        .route(
            "/api/v1/processes/:process_id/files/raw",
            get(read_process_file),
        )
        .route(
            "/api/v1/processes/:process_id/bundle.zip",
            get(download_process_bundle_zip),
        )
        .route("/api/v1/approvals", get(list_approvals))
        .route(
            "/api/v1/approvals/:request_id/decide",
            post(decide_approval),
        )
        .route("/api/v1/costs", get(cost_summary))
        .route("/api/v1/logs", get(list_logs))
        .route("/api/v1/audit", get(list_audit))
        .route("/api/v1/audit/summary", get(audit_summary))
        .route("/api/v1/storage/users", get(list_user_storage))
        .route(
            "/api/v1/storage/users/:user_id/purge",
            post(purge_user_storage),
        );
    let tasks = if include_ws {
        tasks.route("/ws/logs", get(ws_logs_stream))
    } else {
        tasks
    };

    let admin = Router::new()
        .route(
            "/api/v1/admin/operations",
            get(operations_view).post(change_operations),
        )
        .route("/api/v1/admin/backups/run", post(run_scheduled_backup))
        .route("/api/v1/admin/nodes", get(admin_nodes).post(change_node))
        .route(
            "/api/v1/admin/accounts",
            get(admin_accounts).post(change_account),
        )
        .route(
            "/api/v1/admin/groups",
            get(admin_groups).post(change_group),
        )
        .route(
            "/api/v1/admin/backups",
            get(list_control_plane_backups).post(create_control_plane_backup),
        )
        .route(
            "/api/v1/admin/backups/:filename/download",
            get(download_control_plane_backup),
        )
        .route(
            "/api/v1/admin/backups/:filename/verify",
            post(verify_control_plane_backup),
        )
        .route_layer(middleware::from_fn(require_protected_admin));

    let cluster = Router::new()
        .route("/api/v1/monitor/summary", get(monitor_summary))
        .route(
            "/api/v1/cluster/deploy-wizard/presets",
            get(list_deploy_wizard_presets),
        )
        .route("/api/v1/cluster/deploy-wizard", post(run_deploy_wizard))
        .route("/api/v1/bench/runtime", post(bench_runtime))
        .route("/api/v1/nodes/join-command", get(node_join_command))
        .route("/api/v1/gc/run", post(run_gc))
        .route("/api/v1/storage/migrate-db", post(migrate_db_storage))
        .route("/api/v1/storage/test", post(test_storage))
        .route(
            "/api/v1/storage/reconcile",
            get(get_storage_reconcile).post(run_storage_reconcile),
        )
        .route("/api/v1/balances", get(provider_balances))
        .route("/api/v1/doctor", get(run_doctor))
        .route("/api/v1/config/runtime", get(runtime_config))
        .route("/api/v1/config/storage", post(hot_update_storage))
        .route("/api/v1/config/supervisor", post(hot_update_supervisor))
        .route("/api/v1/config/model-presets", get(list_model_presets))
        .route("/api/v1/config/models", post(hot_update_model_tier))
        .route("/api/v1/config/models/probe", post(probe_models))
        .route("/api/v1/config/models/test-chat", post(test_model_chat))
        .route("/api/v1/config/overrides", delete(clear_overrides))
        .route(
            "/api/v1/schedules",
            get(list_schedules).post(create_schedule),
        )
        .route("/api/v1/schedules/:id/toggle", post(toggle_schedule))
        .route("/api/v1/schedules/:id/run-now", post(run_schedule_now))
        .route("/api/v1/schedules/:id", delete(delete_schedule))
        .route(
            "/api/v1/notifications/config",
            get(notification_config).post(hot_update_notifications),
        )
        .route("/api/v1/notifications/test", post(test_notification));
    let cluster = if include_ws {
        cluster.route("/ws/node", get(ws_node_relay))
    } else {
        cluster
    }
    .route_layer(middleware::from_fn(require_cluster_role));

    let protected = tasks
        .merge(cluster)
        .merge(admin)
        .route_layer(middleware::from_fn_with_state(
            (policy_arc.clone(), engine.clone()),
            require_rbac_auth,
        ))
        .layer(Extension(policy_arc.clone()));

    let public_auth = Router::new()
        .route("/api/v1/auth/status", get(auth_status))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/logout", post(auth_logout))
        .layer(Extension(policy_arc))
        .layer(Extension(engine));

    Router::new()
        .route("/", get(dashboard))
        .route("/health", get(health))
        .merge(public_auth)
        .merge(protected)
}

fn worker_denied(reason: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error":reason}))).into_response()
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error":"forbidden for this account"})),
    )
        .into_response()
}

async fn require_protected_admin(
    Extension(principal): Extension<Principal>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
    req: Request,
    next: Next,
) -> Response {
    if principal.role != AuthRole::Admin || !policy.is_protected() {
        return forbidden();
    }
    next.run(req).await
}

async fn require_cluster_role(
    Extension(principal): Extension<Principal>,
    req: Request,
    next: Next,
) -> Response {
    if principal.role == AuthRole::Supervisor {
        return forbidden();
    }
    next.run(req).await
}

async fn require_rbac_auth(
    State((policy, engine)): State<(Arc<AuthPolicy>, KernelEngine)>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(principal) = policy.resolve(req.headers()) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized: login required or invalid Bearer token" })),
        )
            .into_response();
    };
    let path = req.uri().path();
    let relay = path == "/ws/node";
    let allowed = match principal.role {
        AuthRole::Node => relay || path == "/api/v1/worker/update",
        AuthRole::Admin => {
            !relay
                || !policy.is_protected()
                || (!policy.has_role(AuthRole::Node) && req.headers().contains_key(AUTHORIZATION))
        }
        AuthRole::ReadOnly => {
            !relay
                && (req.method() == Method::GET
                    || (req.method() == Method::POST && path == "/api/v1/assets/diff"))
        }
        AuthRole::Supervisor => !relay,
    };
    if !allowed {
        return forbidden();
    }
    req.extensions_mut()
        .insert(engine.scoped(principal.supervisor.clone()));
    req.extensions_mut().insert(principal);
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
    response
}

fn auth_info(policy: &AuthPolicy, principal: Option<&Principal>) -> serde_json::Value {
    json!({
        "auth_mode": if policy.is_protected() { "rbac" } else { "open" },
        "protected": policy.is_protected(),
        "authenticated": principal.is_some(),
        "role": principal.map(|p| p.role),
        "user_id": principal.map(Principal::user_id),
        "can_write": principal.is_some_and(Principal::can_write),
        "can_execute": principal.is_some_and(Principal::can_execute),
        "readonly_token_enabled": policy.has_role(AuthRole::ReadOnly)
    })
}

async fn auth_status(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Extension(engine): Extension<KernelEngine>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut info = auth_info(&policy, policy.resolve(&headers).as_ref());
    let (ws_port, ws_separated) = engine.ws_endpoint_info();
    info["ws_port"] = json!(ws_port);
    info["ws_separated"] = json!(ws_separated);
    Json(info)
}

async fn auth_login(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Response {
    if !policy.is_protected() {
        return Json(
            json!({ "ok": true, "protected": false, "role": AuthRole::Admin, "can_write": true }),
        )
        .into_response();
    }
    let Some(principal) = policy
        .authenticate(req.password.trim())
        .filter(|p| p.role != AuthRole::Node)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "无效的登录口令"})),
        )
            .into_response();
    };
    let mut data = auth_info(&policy, Some(&principal));
    data["ok"] = json!(true);
    policy.logout(&headers);
    let key = policy.login(principal);
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={key}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_SECONDS}"
    );
    ([(SET_COOKIE, cookie)], Json(data)).into_response()
}

async fn auth_logout(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    headers: HeaderMap,
) -> Response {
    policy.logout(&headers);
    let cookie = format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    ([(SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
}

async fn auth_whoami(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
) -> impl IntoResponse {
    let mut info = auth_info(&policy, Some(&principal));
    if principal.supervisor.is_some() {
        if let Some(row) = engine.account_quotas().first() {
            info["access"] = json!(row.access);
            info["quota"] = json!(row);
        }
    }
    Json(info)
}

async fn user_resources(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.resource_consumption())
}
async fn operations_view(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.operations_view())
}
async fn change_operations(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Json(change): Json<crate::engine::operations::Change>,
) -> Response {
    match engine.change_operations(change, principal.user_id()) {
        Ok(()) => Json(engine.operations_view()).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error":e}))).into_response(),
    }
}
async fn run_scheduled_backup(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
) -> Response {
    match engine.run_automatic_backup(principal.user_id()).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error":e}))).into_response(),
    }
}
async fn worker_update(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<crate::engine::operations::WorkerPoll>,
) -> Response {
    if principal.role != AuthRole::Node {
        return forbidden();
    }
    let Some(name) = principal.node_name else {
        return forbidden();
    };
    match engine.worker_poll(&name, req) {
        Some(status) => Json(status).into_response(),
        None => forbidden(),
    }
}

async fn admin_nodes(Extension(engine): Extension<KernelEngine>) -> Response {
    Json(engine.fleet_view()).into_response()
}

async fn change_node(
    Extension(engine): Extension<KernelEngine>,
    Json(command): Json<fleet::Command>,
) -> Response {
    use fleet::Failure::*;
    match engine.fleet_change(command) {
        Ok(view) => Json(view).into_response(),
        Err(Conflict(error)) => (StatusCode::CONFLICT, Json(json!({"error":error}))).into_response(),
        Err(Invalid(error)) => (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response(),
        Err(Storage) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":"节点设置无法写入 SQLite"}))).into_response(),
    }
}

async fn admin_accounts(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Extension(engine): Extension<KernelEngine>,
) -> Response {
    if engine.account_store().is_none() {
        return directory_unavailable();
    }
    Json(policy.directory_view()).into_response()
}

fn directory_unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":"用户管理需要可用的 SQLite 状态库"}))).into_response()
}

async fn change_account(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Extension(engine): Extension<KernelEngine>,
    Json(change): Json<AccountChange>,
) -> Response {
    if engine.account_store().is_none() {
        return directory_unavailable();
    }
    match policy.change_account(&engine, change) {
        Ok(view) => Json(view).into_response(),
        Err(DirectoryError::Conflict) => (StatusCode::CONFLICT, Json(json!({"error":"用户列表已更新，请重新加载后再修改"}))).into_response(),
        Err(DirectoryError::Invalid(error)) => (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response(),
        Err(DirectoryError::Storage) => directory_unavailable(),
    }
}

async fn admin_groups(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Extension(engine): Extension<KernelEngine>,
) -> Response {
    if engine.account_store().is_none() {
        return directory_unavailable();
    }
    Json(policy.groups_view()).into_response()
}

async fn change_group(
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Extension(engine): Extension<KernelEngine>,
    Json(change): Json<GroupChange>,
) -> Response {
    if engine.account_store().is_none() {
        return directory_unavailable();
    }
    match policy.change_group(&engine, change) {
        Ok(view) => Json(view).into_response(),
        Err(DirectoryError::Conflict) => (
            StatusCode::CONFLICT,
            Json(json!({"error":"用户组或账号目录已更新，请重新加载后再操作"})),
        )
            .into_response(),
        Err(DirectoryError::Invalid(error)) => {
            (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response()
        }
        Err(DirectoryError::Storage) => directory_unavailable(),
    }
}

async fn list_user_storage(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_user_storage())
}

async fn purge_user_storage(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Path(user_id): Path<String>,
    Json(req): Json<StoragePurgeRequest>,
) -> Response {
    match engine
        .purge_user_storage(&user_id, &req.scope, principal.user_id())
        .await
    {
        Err(KernelError::Store(_)) => directory_unavailable(),
        Ok(report) => Json(report).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_assets(
    Extension(engine): Extension<KernelEngine>,
    Query(q): Query<AssetsQuery>,
) -> impl IntoResponse {
    Json(engine.list_assets(q.q.as_deref(), q.has_html.unwrap_or(false), q.limit))
}

async fn diff_assets(
    Extension(engine): Extension<KernelEngine>,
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

async fn overview(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.overview())
}

async fn list_nodes(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_nodes())
}

async fn node_join_command(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.node_join_command())
}

async fn list_leases(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.visible_leases())
}

async fn list_graphs(
    Extension(engine): Extension<KernelEngine>,
    Query(q): Query<GraphsQuery>,
) -> impl IntoResponse {
    let include_archived = q.include_archived.unwrap_or(false);
    Json(engine.list_graphs_filtered(include_archived, q.limit))
}

async fn archive_graph(
    Extension(engine): Extension<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.archive_graph(graph_id) {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(KernelError::Store(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to persist graph archive"})),
        )
            .into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn run_gc(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.run_gc())
}

async fn list_deliverables(
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
    Path((graph_id, filename)): Path<(Uuid, String)>,
) -> impl IntoResponse {
    match engine.read_graph_deliverable(graph_id, &filename) {
        Ok((content, content_type)) => sandbox_artifact(
            (StatusCode::OK, [(CONTENT_TYPE, content_type)], content).into_response(),
        ),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_milestones(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_milestone_projects())
}

fn quota_exceeded(reason: &str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(
            json!({"error": format!("supervisor quota exceeded: {reason}"), "blocked_by": reason}),
        ),
    )
        .into_response()
}

async fn start_milestone(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<MilestoneStartRequest>,
) -> impl IntoResponse {
    match engine.start_milestone_project(req).await {
        Ok(proj) => (StatusCode::ACCEPTED, Json(proj)).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_approvals(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_pending_approvals())
}

#[derive(Deserialize)]
struct ApprovalQuery {
    #[serde(default)]
    expected_detached: bool,
}

async fn decide_approval(
    Extension(engine): Extension<KernelEngine>,
    Path(request_id): Path<Uuid>,
    Query(reviewed): Query<ApprovalQuery>,
    Json(verdict): Json<SupervisionVerdict>,
) -> impl IntoResponse {
    match engine.decide_reviewed_approval(request_id, verdict, reviewed.expected_detached) {
        Err(err @ KernelError::ApprovalSessionChanged) => (
            StatusCode::CONFLICT,
            Json(json!({"error": err.to_string()})),
        )
            .into_response(),
        Ok(resolved) => (StatusCode::OK, Json(resolved)).into_response(),
        Err(KernelError::Store(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"could not persist approval decision"})),
        )
            .into_response(),
        Err(KernelError::InvalidConfig(msg)) => {
            (StatusCode::BAD_REQUEST, Json(json!({"error":msg}))).into_response()
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn cost_summary(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.cost_summary())
}

async fn list_logs(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.recent_logs())
}

async fn submit_graph(
    Extension(engine): Extension<KernelEngine>,
    Json(graph): Json<TaskGraph>,
) -> impl IntoResponse {
    let graph_id = graph.graph_id;
    match engine.submit_graph(graph) {
        Ok(processes) => (
            StatusCode::ACCEPTED,
            Json(json!({ "graph_id": graph_id, "processes": processes })),
        )
            .into_response(),
        Err(KernelError::DuplicateGraph(_)) => (
            StatusCode::CONFLICT,
            Json(json!({"error":"graph id already submitted"})),
        )
            .into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn plan_and_run_goal(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<GoalPlanRequest>,
) -> impl IntoResponse {
    match engine.plan_and_run_goal(req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn swarm_compile_submit(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<SwarmCompileRequest>,
) -> impl IntoResponse {
    let exec_policy = engine.task_execution_policy();
    let graph = match compile_swarm_request_with_defaults(
        req,
        &exec_policy.to_budget_limit(),
        exec_policy.max_turns,
    ) {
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
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kill_process(
    Extension(engine): Extension<KernelEngine>,
    Path(process_id): Path<Uuid>,
    body: Option<Json<KillRequest>>,
) -> impl IntoResponse {
    let reason = body
        .and_then(|Json(b)| b.reason)
        .unwrap_or_else(|| "killed via operator API".to_string());
    match engine.kill_process(process_id, reason) {
        Err(KernelError::Store(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"could not persist process termination"})),
        )
            .into_response(),
        Ok(proc) => (StatusCode::OK, Json(proc)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn resume_process(
    Extension(engine): Extension<KernelEngine>,
    Path(process_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.resume_process(process_id) {
        Ok(proc) => (StatusCode::OK, Json(proc)).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn resume_all_paused_quota(
    Extension(engine): Extension<KernelEngine>,
    body: Option<Json<ResumeAllRequest>>,
) -> impl IntoResponse {
    let reason = body
        .and_then(|Json(b)| b.reason)
        .unwrap_or_else(|| "manual operator resume".to_string());
    let resumed_ids = engine.resume_all_paused_quota(&reason);
    (
        StatusCode::OK,
        Json(json!({
            "resumed_count": resumed_ids.len(),
            "resumed_process_ids": resumed_ids,
            "reason": reason
        })),
    )
        .into_response()
}

async fn fetch_process_output(
    Extension(engine): Extension<KernelEngine>,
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

async fn list_process_files(
    Extension(engine): Extension<KernelEngine>,
    Path(process_id): Path<Uuid>,
) -> impl IntoResponse {
    match engine.process_files(process_id) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// A generated HTML/SVG file must never run with the console's origin or cookies.
fn sandbox_artifact(mut response: Response) -> Response {
    response.headers_mut().insert(
        "content-security-policy",
        HeaderValue::from_static(
            "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'",
        ),
    );
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn read_process_file(
    Extension(engine): Extension<KernelEngine>,
    Path(process_id): Path<Uuid>,
    Query(q): Query<ProcessFileQuery>,
) -> Response {
    match engine.read_process_file(process_id, &q.path).await {
        Ok((bytes, content_type, filename)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            if let Ok(ct) = HeaderValue::from_str(&content_type) {
                resp.headers_mut().insert(CONTENT_TYPE, ct);
            }
            let wants_download = matches!(
                q.download.as_deref().map(str::trim),
                Some("1" | "true" | "TRUE" | "yes")
            );
            if wants_download {
                let safe_name = filename.replace('"', "_");
                if let Ok(cd) =
                    HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
                {
                    resp.headers_mut().insert(CONTENT_DISPOSITION, cd);
                }
            }
            sandbox_artifact(resp)
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn download_process_bundle_zip(
    Extension(engine): Extension<KernelEngine>,
    Path(process_id): Path<Uuid>,
) -> Response {
    match engine.build_process_zip(process_id).await {
        Ok((bytes, filename)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/zip"));
            if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
                resp.headers_mut().insert(CONTENT_DISPOSITION, cd);
            }
            resp
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn download_graph_bundle_zip(
    Extension(engine): Extension<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> Response {
    match engine.build_graph_zip(graph_id).await {
        Ok((bytes, filename)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/zip"));
            if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
                resp.headers_mut().insert(CONTENT_DISPOSITION, cd);
            }
            resp
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn migrate_db_storage(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    match engine.migrate_db_outputs_to_object_store().await {
        Ok(rep) => (StatusCode::OK, Json(rep)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn test_storage(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    let rep = engine.test_object_store().await;
    let status = if rep.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(rep)).into_response()
}

async fn follow_up_graph(
    Extension(engine): Extension<KernelEngine>,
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
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(KernelError::WorkerDenied(reason)) => worker_denied(reason),
        Err(KernelError::QuotaExceeded(reason)) => quota_exceeded(reason),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn provider_balances(
    Extension(engine): Extension<KernelEngine>,
    Query(q): Query<BalancesQuery>,
) -> impl IntoResponse {
    let list = engine.provider_balances(q.refresh.unwrap_or(false)).await;
    Json(list)
}

async fn run_doctor(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    let rep = engine.run_doctor().await;
    Json(rep)
}

async fn runtime_config(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.runtime_config_view())
}

async fn hot_update_storage(
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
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

async fn probe_models(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.probe_models().await)
}

async fn list_model_presets(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.model_presets())
}

async fn test_model_chat(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<ModelTestChatRequest>,
) -> impl IntoResponse {
    Json(engine.test_model_chat(req).await)
}

async fn clear_overrides(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    let removed = engine.clear_overrides();
    Json(json!({ "cleared": true, "file_removed": removed }))
}

async fn list_schedules(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.list_schedules())
}

async fn create_schedule(
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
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
    Extension(engine): Extension<KernelEngine>,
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

async fn notification_config(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.notification_config_view())
}

async fn hot_update_notifications(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<NotificationHotUpdateRequest>,
) -> impl IntoResponse {
    Json(engine.hot_update_notifications(req))
}

async fn test_notification(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    let rep = engine.test_notification().await;
    let status = if rep.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(rep)).into_response()
}

async fn graph_processes(
    Extension(engine): Extension<KernelEngine>,
    Path(graph_id): Path<Uuid>,
) -> impl IntoResponse {
    if !engine.can_access_graph(graph_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"graph not found"})),
        )
            .into_response();
    }
    Json(engine.graph_processes(graph_id)).into_response()
}

async fn list_audit(
    Extension(engine): Extension<KernelEngine>,
    Query(q): Query<AuditQuery>,
) -> impl IntoResponse {
    let since = q
        .since
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    let until = q
        .until
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    let filter = crate::AuditFilter {
        category: q.category,
        actor: q.actor,
        user_id: q.user_id,
        kind: q.kind,
        q: q.q,
        since,
        until,
        limit: q.limit,
    };
    Json(engine.filtered_audit(&filter))
}

async fn audit_summary(Extension(engine): Extension<KernelEngine>) -> impl IntoResponse {
    Json(engine.audit_center_summary())
}

async fn monitor_summary(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
) -> impl IntoResponse {
    let mut report = engine.cluster_monitor_summary();
    if principal.role != AuthRole::Admin || !policy.is_protected() {
        if let Some(backup) = &mut report.latest_backup {
            backup.local_path.clear();
            backup.oss_uri = None;
            backup.label = None;
        }
    }
    Json(report)
}

async fn list_deploy_wizard_presets() -> impl IntoResponse {
    Json(crate::deploy_wizard_presets())
}

async fn run_deploy_wizard(
    Extension(engine): Extension<KernelEngine>,
    Json(req): Json<crate::DeployWizardRequest>,
) -> impl IntoResponse {
    match engine.generate_deploy_wizard(req) {
        Ok(bundle) => Json(bundle).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

async fn get_storage_reconcile(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<ReconcileQuery>,
) -> Response {
    if !q.refresh.unwrap_or(false) {
        if let Some(cached) = engine.last_storage_reconcile() {
            return Json(cached).into_response();
        }
    }
    match engine
        .reconcile_storage(None, None, principal.user_id())
        .await
    {
        Ok(rep) => Json(rep).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn run_storage_reconcile(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
    Json(body): Json<ReconcileRequest>,
) -> Response {
    if body.prune_orphans && (!policy.is_protected() || principal.role != AuthRole::Admin) {
        return forbidden();
    }
    if body.prune_orphans != body.scan_id.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"清理需要提供最近预览的 scan_id"})),
        )
            .into_response();
    }
    match engine
        .reconcile_storage(body.scan_id, body.user_id.as_deref(), principal.user_id())
        .await
    {
        Ok(rep) => Json(rep).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_control_plane_backups(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if principal.role != AuthRole::Admin {
        return forbidden();
    }
    Json(engine.list_control_plane_backups()).into_response()
}

async fn create_control_plane_backup(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Json(body): Json<CreateBackupRequest>,
) -> Response {
    if principal.role != AuthRole::Admin {
        return forbidden();
    }
    match engine
        .create_backup(
            body.upload_to_oss,
            body.label,
            principal.user_id(),
            body.encrypt,
            false,
        )
        .await
    {
        Ok(info) => Json(info).into_response(),
        Err(KernelError::ExecutionDenied) => forbidden(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn download_control_plane_backup(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Path(filename): Path<String>,
) -> Response {
    if principal.role != AuthRole::Admin {
        return forbidden();
    }
    match engine.read_control_plane_backup_bytes(&filename) {
        Ok(bytes) => {
            let safe_disp = filename.replace('"', "");
            let mut resp = bytes.into_response();
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static(if filename.ends_with(".aimpbak") {
                    "application/octet-stream"
                } else {
                    "application/zip"
                }),
            );
            if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_disp}\""))
            {
                resp.headers_mut()
                    .insert(axum::http::header::CONTENT_DISPOSITION, val);
            }
            resp
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn verify_control_plane_backup(
    Extension(engine): Extension<KernelEngine>,
    Extension(principal): Extension<Principal>,
    Path(filename): Path<String>,
) -> Response {
    if principal.role != AuthRole::Admin {
        return forbidden();
    }
    match engine.verify_control_plane_backup(&filename) {
        Ok(rep) => Json(rep).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn ws_logs_stream(
    Extension(principal): Extension<Principal>,
    ws: WebSocketUpgrade,
    Extension(engine): Extension<KernelEngine>,
    Extension(policy): Extension<Arc<AuthPolicy>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let cookie = if policy.is_protected() && !headers.contains_key(AUTHORIZATION) {
        session_cookie(&headers).map(str::to_owned)
    } else {
        None
    };
    ws.on_upgrade(move |socket| handle_logs_socket(socket, engine, policy, cookie, principal))
}

async fn handle_logs_socket(
    mut socket: WebSocket,
    engine: KernelEngine,
    policy: Arc<AuthPolicy>,
    cookie: Option<String>,
    principal: Principal,
) {
    let valid = || policy.is_current(&principal)
        && cookie.as_ref().is_none_or(|key| policy.session_principal(key).is_some());
    // Revoke idle sockets too, even when no new log entry arrives.
    let mut check_session = tokio::time::interval(std::time::Duration::from_secs(5));
    let mut rx = engine.subscribe_logs();
    let history = engine.recent_logs();
    for entry in history.iter().rev().take(40).rev() {
        if !valid() {
            return;
        }
        if let Ok(text) = serde_json::to_string(entry) {
            if socket.send(Message::Text(text)).await.is_err() {
                return;
            }
        }
    }
    loop {
        let entry = tokio::select! {
            _ = check_session.tick() => {
                if !valid() { break; }
                continue;
            }
            result = rx.recv() => match result {
                Ok(entry) => entry,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => continue,
            },
        };
        if !valid() {
            break;
        }
        if !engine.visible_log(&entry) {
            continue;
        }
        if let Ok(text) = serde_json::to_string(&entry) {
            if socket.send(Message::Text(text)).await.is_err() {
                break;
            }
        }
    }
}

async fn ws_node_relay(
    Extension(principal): Extension<Principal>,
    ws: WebSocketUpgrade,
    Extension(engine): Extension<KernelEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_socket(socket, engine, principal))
}

async fn handle_node_socket(socket: WebSocket, engine: KernelEngine, principal: Principal) {
    let expected_name = principal.node_name;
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

    let (close, mut closed) = tokio::sync::oneshot::channel();
    let mut close = Some(close);
    let mut registered_node_id: Option<String> = None;
    let mut wire_id: Option<String> = None;
    let heartbeat_timeout_secs = engine.heartbeat_timeout_secs();
    let timeout = std::time::Duration::from_secs(heartbeat_timeout_secs);
    let mut deadline = tokio::time::Instant::now() + timeout;

    loop {
        // Only a valid heartbeat advances the deadline. Traffic such as log messages
        // must not keep a stalled worker alive indefinitely.
        if tokio::time::Instant::now() >= deadline {
            warn!(node = ?registered_node_id, "worker heartbeat timed out");
            break;
        }
        let incoming = tokio::select! {
            _ = &mut closed => break,
            frame = tokio::time::timeout_at(deadline, ws_rx.next()) => frame,
        };
        let frame = match incoming {
            Ok(Some(Ok(frame))) => frame,
            Ok(_) => break,
            Err(_) => {
                warn!(node = ?registered_node_id, "worker heartbeat timed out");
                break;
            }
        };
        let Message::Text(text) = frame else {
            continue;
        };
        let node_id = registered_node_id.as_deref();
        if node_id.is_some_and(|id| !engine.current_node_channel(id, &tx)) {
            break;
        }
        match serde_json::from_str::<NodeToKernel>(&text) {
            Ok(NodeToKernel::Register {
                worker_version,
                node_id,
                name,
                capabilities,
                metrics,
            }) => {
                if registered_node_id.is_some()
                    || node_id.trim().is_empty()
                    || expected_name
                        .as_ref()
                        .is_some_and(|expected| expected != &name)
                {
                    break;
                }
                wire_id = Some(node_id.clone());
                // Separate relay identities even when two machines send the same client ID.
                let node_id = match &expected_name {
                    Some(bound) => format!("{bound}:{node_id}"),
                    None => node_id,
                };
                // Fence callbacks from an earlier session of the same worker.
                let node_id = format!("{node_id}@{}", Uuid::new_v4().simple());
                let Some(session_id) = engine.register_session(
                    node_id.clone(),
                    name,
                    capabilities,
                    metrics,
                    tx.clone(),
                    fleet::Admission {
                        worker_version,
                        tiers: principal.model_tiers.clone(),
                        generation: principal.generation,
                        bound: expected_name.is_some(),
                        disconnect: close.take(),
                    },
                ) else {
                    break;
                };
                registered_node_id = Some(node_id);
                deadline = tokio::time::Instant::now() + timeout;
                let _ = tx.send(KernelToNode::Registered {
                    session_id,
                    heartbeat_timeout_secs: Some(heartbeat_timeout_secs),
                });
            }
            Ok(NodeToKernel::ModelPermitRequest { process_id, request_id }) => {
                if let Some(id) = node_id {
                    let permit = engine.worker_permit(id, process_id);
                    let _ = tx.send(KernelToNode::ModelPermitReply { request_id, permit });
                }
            }
            Ok(NodeToKernel::ModelCatalogUpdated { models }) => {
                if let Some(id) = node_id {
                    engine.update_node_catalog(id, models);
                }
            }
            Ok(NodeToKernel::Heartbeat { node_id, metrics }) => {
                if let Some(id) = registered_node_id
                    .as_deref()
                    .filter(|_| wire_id.as_ref() == Some(&node_id))
                {
                    deadline = tokio::time::Instant::now() + timeout;
                    engine.heartbeat(id, metrics);
                    let _ = tx.send(KernelToNode::Ping);
                }
            }
            Ok(NodeToKernel::ProcessUpdate {
                workspace_image,
                process_id,
                state,
                container_id,
                checkpoint,
                output,
                error,
                patch,
                resume_after,
                artifact_files,
            }) => {
                if let Some(nid) = registered_node_id
                    .clone()
                    .filter(|id| engine.accepts_node_event(id, Some(process_id), None))
                {
                    if state == aimp_proto::ProcessState::Running {
                        // Preserve wire order for the initial Running frame and checkpoints.
                        engine.handle_process_update(
                            &nid,
                            process_id,
                            state,
                            container_id,
                            checkpoint,
                            output,
                            error,
                        );
                        continue;
                    }
                    let eng = engine.clone();
                    tokio::spawn(async move {
                        if !eng.accepts_node_event(&nid, Some(process_id), None) {
                            return;
                        }
                        eng.receive_worker_result(
                            &nid,
                            process_id,
                            state,
                            container_id,
                            checkpoint,
                            output,
                            error,
                            patch,
                            resume_after,
                            artifact_files,
                            workspace_image,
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
                if node_id.is_some_and(|id| engine.accepts_node_event(id, Some(process_id), None)) {
                    engine.push_log(Some(process_id), None, stream, line);
                }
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
                if !node_id.is_some_and(|id| {
                    engine.accepts_node_event(id, None, Some((graph_id, &task_id)))
                }) {
                    continue;
                }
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
                if let Some(nid) = registered_node_id.clone().filter(|id| {
                    engine.accepts_node_event(
                        id,
                        Some(request.process_id),
                        Some((request.graph_id, &request.task_id)),
                    )
                }) {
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
    if let Some(nid) = registered_node_id.filter(|id| engine.current_node_channel(id, &tx)) {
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

        let html = client
            .get(&base)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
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
            AuthPolicy::new(
                Some("admin-secret".into()),
                Some("observer-readonly".into()),
            ),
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

    #[tokio::test]
    async fn web_password_login_cookie_protects_api_and_logout_revokes_access() {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "deepseek-chat");
        let app = build_router_with_rbac(
            engine,
            AuthPolicy::new(
                Some("my-web-admin-pass".into()),
                Some("view-only-pass".into()),
            ),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Public /api/v1/auth/status reports protected & unauthenticated
        let st: serde_json::Value = client
            .get(format!("{base}/api/v1/auth/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["protected"], true);
        assert_eq!(st["authenticated"], false);

        // 2. Wrong password returns 401
        let bad = client
            .post(format!("{base}/api/v1/auth/login"))
            .json(&json!({ "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 3. Correct admin password sets HttpOnly derived cookie (NOT plaintext password)
        let ok = client
            .post(format!("{base}/api/v1/auth/login"))
            .json(&json!({ "password": "my-web-admin-pass" }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let set_cookie = ok
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("aimp_session="));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(!set_cookie.contains("my-web-admin-pass"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

        // 4. Subsequent API call with Cookie succeeds with admin role
        let ov = client
            .get(format!("{base}/api/v1/overview"))
            .header(reqwest::header::COOKIE, &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(ov.status(), reqwest::StatusCode::OK);

        let resume_all: serde_json::Value = client
            .post(format!("{base}/api/v1/quota/resume-all"))
            .header(reqwest::header::COOKIE, &cookie_pair)
            .json(&json!({ "reason": "test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resume_all["resumed_count"], 0);

        // 5. Logout clears cookie
        let logout = client
            .post(format!("{base}/api/v1/auth/logout"))
            .send()
            .await
            .unwrap();
        assert_eq!(logout.status(), reqwest::StatusCode::OK);
        let cleared = logout
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cleared.contains("Max-Age=0"));
    }
}
