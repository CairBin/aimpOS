use aimp_kernel::{
    compile_swarm_request, ClusterOverview, CostSummary, FollowUpRequest, GoalPlanRequest,
    GoalPlanResponse, GraphSummary, KernelEngine, MilestoneProject, MilestoneStartRequest,
    PendingHumanApproval, ProviderBalanceInfo, SwarmCompileRequest,
};
use aimp_proto::{AuditRecord, NodeInfo, ProcessRecord, SupervisionVerdict, TaskGraph};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_KERNEL_URL: &str = "http://127.0.0.1:7070";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpConnectionConfig {
    #[serde(default)]
    pub kernel_url: Option<String>,
    #[serde(default)]
    pub auth_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectionStatusView {
    pub kernel_url: String,
    pub token_configured: bool,
    pub token_masked: Option<String>,
    pub config_path: Option<String>,
    pub writable: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectionUpdate {
    pub kernel_url: Option<String>,
    pub auth_token: Option<String>,
    pub clear_token: bool,
    pub persist: bool,
}

pub fn default_connection_file_path() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("AIMP_MCP_CONFIG_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    Some(home.join(".aimp").join("mcp-connection.json"))
}

pub fn normalize_kernel_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Kernel 地址不能为空".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Kernel 地址不能包含空白字符".into());
    }
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| "Kernel 地址必须以 http:// 或 https:// 开头".to_string())?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Kernel 地址缺少主机名或 IP".into());
    }
    Ok(trimmed.to_string())
}

pub fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() >= 8 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("****{tail}")
    } else {
        "****".to_string()
    }
}

pub fn load_saved_connection(path: &Path) -> Option<McpConnectionConfig> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut cfg: McpConnectionConfig = serde_json::from_str(&raw).ok()?;
    cfg.kernel_url = cfg
        .kernel_url
        .as_deref()
        .and_then(|u| normalize_kernel_url(u).ok());
    cfg.auth_token = cfg
        .auth_token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    Some(cfg)
}

pub fn save_connection_file(path: &Path, cfg: &McpConnectionConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("无法创建配置目录 {}: {e}", parent.display()))?;
        }
    }
    let serialized = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("序列化连接配置失败: {e}"))?;
    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, serialized.as_bytes())
        .map_err(|e| format!("写入临时配置文件失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("保存配置文件 {} 失败: {e}", path.display()))?;
    Ok(())
}

#[derive(Debug, Error)]
pub enum McpBackendError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("kernel returned HTTP {status}: {body}")]
    RemoteStatus { status: u16, body: String },
    #[error("kernel error: {0}")]
    Kernel(String),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

#[async_trait]
pub trait KernelBackend: Send + Sync {
    async fn whoami(&self) -> Result<Value, McpBackendError>;
    async fn overview(&self) -> Result<ClusterOverview, McpBackendError>;
    async fn list_nodes(&self) -> Result<Vec<NodeInfo>, McpBackendError>;
    async fn list_leases(&self) -> Result<Value, McpBackendError>;
    async fn compile_and_submit(
        &self,
        req: SwarmCompileRequest,
    ) -> Result<Value, McpBackendError>;
    async fn plan_and_run_goal(
        &self,
        req: GoalPlanRequest,
    ) -> Result<GoalPlanResponse, McpBackendError>;
    async fn start_milestone_project(
        &self,
        req: MilestoneStartRequest,
    ) -> Result<MilestoneProject, McpBackendError>;
    async fn submit_graph(&self, graph: TaskGraph) -> Result<Value, McpBackendError>;
    async fn graph_processes(&self, graph_id: Uuid) -> Result<Vec<ProcessRecord>, McpBackendError>;
    async fn kill_process(
        &self,
        process_id: Uuid,
        reason: String,
    ) -> Result<ProcessRecord, McpBackendError>;
    async fn list_approvals(&self) -> Result<Vec<PendingHumanApproval>, McpBackendError>;
    async fn decide_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
        expected_detached: bool,
    ) -> Result<PendingHumanApproval, McpBackendError>;
    async fn cost_summary(&self) -> Result<CostSummary, McpBackendError>;
    async fn audit_records(&self) -> Result<Vec<AuditRecord>, McpBackendError>;
    async fn list_graphs(&self, limit: usize) -> Result<Vec<GraphSummary>, McpBackendError>;
    async fn provider_balances(
        &self,
        refresh: bool,
    ) -> Result<Vec<ProviderBalanceInfo>, McpBackendError>;
    async fn follow_up_graph(
        &self,
        graph_id: Uuid,
        req: FollowUpRequest,
    ) -> Result<GoalPlanResponse, McpBackendError>;
    async fn resume_all_paused_quota(&self, reason: String) -> Result<Value, McpBackendError>;
    fn kernel_url(&self) -> String {
        format!("{DEFAULT_KERNEL_URL}/")
    }
    fn connection_status(&self) -> ConnectionStatusView {
        ConnectionStatusView {
            kernel_url: self.kernel_url().trim_end_matches('/').to_string(),
            token_configured: false,
            token_masked: None,
            config_path: None,
            writable: false,
        }
    }
    fn update_connection(&self, _update: ConnectionUpdate) -> Result<ConnectionStatusView, String> {
        Err("当前内嵌模式不支持动态修改远端连接".into())
    }
}

#[derive(Debug, Clone)]
struct ConnectionState {
    base_url: String,
    auth_token: Option<String>,
}

/// HTTP client bridging an MCP Server process to a remote `aimp-kernel` control plane.
#[derive(Clone)]
pub struct HttpKernelClient {
    state: Arc<RwLock<ConnectionState>>,
    config_path: Option<PathBuf>,
    client: reqwest::Client,
}

impl HttpKernelClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_token(base_url, None)
    }

    pub fn with_token(base_url: impl Into<String>, auth_token: Option<String>) -> Self {
        Self::with_persistence(base_url, auth_token, None)
    }

    pub fn with_persistence(
        base_url: impl Into<String>,
        auth_token: Option<String>,
        config_path: Option<PathBuf>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            state: Arc::new(RwLock::new(ConnectionState {
                base_url: base_url.into().trim().trim_end_matches('/').to_string(),
                auth_token: auth_token
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty()),
            })),
            config_path,
            client,
        }
    }

    fn snapshot_conn(&self) -> ConnectionState {
        self.state.read().unwrap().clone()
    }

    fn apply_auth(
        token: Option<&str>,
        req: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        match token {
            Some(tok) if !tok.is_empty() => req.bearer_auth(tok),
            _ => req,
        }
    }

    fn build_status(&self, st: &ConnectionState) -> ConnectionStatusView {
        ConnectionStatusView {
            kernel_url: st.base_url.clone(),
            token_configured: st.auth_token.is_some(),
            token_masked: st.auth_token.as_deref().map(mask_token),
            config_path: self
                .config_path
                .as_ref()
                .map(|p| p.display().to_string()),
            writable: true,
        }
    }

    async fn parse_json<T: serde::de::DeserializeOwned>(
        resp: reqwest::Response,
    ) -> Result<T, McpBackendError> {
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(McpBackendError::RemoteStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(serde_json::from_str(&text)?)
    }
}

#[async_trait]
impl KernelBackend for HttpKernelClient {
    async fn whoami(&self) -> Result<Value, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .get(format!("{}/api/v1/auth/whoami", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn overview(&self) -> Result<ClusterOverview, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .get(format!("{}/api/v1/overview", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn list_nodes(&self) -> Result<Vec<NodeInfo>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client.get(format!("{}/api/v1/nodes", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn list_leases(&self) -> Result<Value, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client.get(format!("{}/api/v1/leases", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn compile_and_submit(
        &self,
        req: SwarmCompileRequest,
    ) -> Result<Value, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/swarm/compile-submit", conn.base_url))
                .json(&req),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn plan_and_run_goal(
        &self,
        req: GoalPlanRequest,
    ) -> Result<GoalPlanResponse, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/goals/plan-and-run", conn.base_url))
                .json(&req),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn start_milestone_project(
        &self,
        req: MilestoneStartRequest,
    ) -> Result<MilestoneProject, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/milestones/start", conn.base_url))
                .json(&req),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn submit_graph(&self, graph: TaskGraph) -> Result<Value, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/graphs", conn.base_url))
                .json(&graph),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn graph_processes(&self, graph_id: Uuid) -> Result<Vec<ProcessRecord>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client.get(format!(
                "{}/api/v1/graphs/{graph_id}/processes",
                conn.base_url
            )),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn kill_process(
        &self,
        process_id: Uuid,
        reason: String,
    ) -> Result<ProcessRecord, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!(
                    "{}/api/v1/processes/{process_id}/kill",
                    conn.base_url
                ))
                .json(&json!({ "reason": reason })),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn list_approvals(&self) -> Result<Vec<PendingHumanApproval>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .get(format!("{}/api/v1/approvals", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn decide_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
        expected_detached: bool,
    ) -> Result<PendingHumanApproval, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!(
                    "{}/api/v1/approvals/{request_id}/decide?expected_detached={expected_detached}",
                    conn.base_url
                ))
                .json(&verdict),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn cost_summary(&self) -> Result<CostSummary, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client.get(format!("{}/api/v1/costs", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn audit_records(&self) -> Result<Vec<AuditRecord>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client.get(format!("{}/api/v1/audit", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn list_graphs(&self, limit: usize) -> Result<Vec<GraphSummary>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .get(format!("{}/api/v1/graphs?limit={limit}", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn provider_balances(
        &self,
        refresh: bool,
    ) -> Result<Vec<ProviderBalanceInfo>, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .get(format!("{}/api/v1/balances?refresh={refresh}", conn.base_url)),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn follow_up_graph(
        &self,
        graph_id: Uuid,
        req: FollowUpRequest,
    ) -> Result<GoalPlanResponse, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/graphs/{graph_id}/follow-up", conn.base_url))
                .json(&req),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    async fn resume_all_paused_quota(&self, reason: String) -> Result<Value, McpBackendError> {
        let conn = self.snapshot_conn();
        let resp = Self::apply_auth(
            conn.auth_token.as_deref(),
            self.client
                .post(format!("{}/api/v1/quota/resume-all", conn.base_url))
                .json(&json!({ "reason": reason })),
        )
        .send()
        .await?;
        Self::parse_json(resp).await
    }

    fn kernel_url(&self) -> String {
        format!("{}/", self.snapshot_conn().base_url)
    }

    fn connection_status(&self) -> ConnectionStatusView {
        let st = self.snapshot_conn();
        self.build_status(&st)
    }

    fn update_connection(&self, update: ConnectionUpdate) -> Result<ConnectionStatusView, String> {
        let mut next = self.snapshot_conn();
        if let Some(raw_url) = update.kernel_url {
            next.base_url = normalize_kernel_url(&raw_url)?;
        }
        if update.clear_token {
            next.auth_token = None;
        } else if let Some(tok) = update.auth_token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                next.auth_token = Some(trimmed.to_string());
            }
        }
        if update.persist {
            if let Some(path) = &self.config_path {
                let file_cfg = McpConnectionConfig {
                    kernel_url: Some(next.base_url.clone()),
                    auth_token: next.auth_token.clone(),
                };
                save_connection_file(path, &file_cfg)?;
            }
        }
        *self.state.write().unwrap() = next.clone();
        Ok(self.build_status(&next))
    }
}

/// Direct in-process backend wrapping `KernelEngine` (useful for embedded mode & tests).
#[derive(Clone)]
pub struct DirectKernelBackend {
    engine: KernelEngine,
}

impl DirectKernelBackend {
    pub fn new(engine: KernelEngine) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl KernelBackend for DirectKernelBackend {
    async fn whoami(&self) -> Result<Value, McpBackendError> {
        Ok(
            json!({"auth_mode":"in_process", "role":"admin", "user_id":"admin", "can_write":true, "can_execute":true}),
        )
    }

    async fn overview(&self) -> Result<ClusterOverview, McpBackendError> {
        Ok(self.engine.overview())
    }

    async fn list_nodes(&self) -> Result<Vec<NodeInfo>, McpBackendError> {
        Ok(self.engine.list_nodes())
    }

    async fn list_leases(&self) -> Result<Value, McpBackendError> {
        Ok(serde_json::to_value(self.engine.leases().active_leases())?)
    }

    async fn compile_and_submit(
        &self,
        req: SwarmCompileRequest,
    ) -> Result<Value, McpBackendError> {
        let graph =
            compile_swarm_request(req).map_err(|e| McpBackendError::Kernel(e.to_string()))?;
        let graph_id = graph.graph_id;
        let compiled_units = graph.units.len();
        let processes = self
            .engine
            .submit_graph(graph)
            .map_err(|e| McpBackendError::Kernel(e.to_string()))?;
        Ok(json!({
            "graph_id": graph_id,
            "compiled_units": compiled_units,
            "processes": processes
        }))
    }

    async fn plan_and_run_goal(
        &self,
        req: GoalPlanRequest,
    ) -> Result<GoalPlanResponse, McpBackendError> {
        self.engine
            .plan_and_run_goal(req)
            .await
            .map_err(|e| McpBackendError::Kernel(e.to_string()))
    }

    async fn start_milestone_project(
        &self,
        req: MilestoneStartRequest,
    ) -> Result<MilestoneProject, McpBackendError> {
        self.engine
            .start_milestone_project(req)
            .await
            .map_err(|e| McpBackendError::Kernel(e.to_string()))
    }

    async fn submit_graph(&self, graph: TaskGraph) -> Result<Value, McpBackendError> {
        let graph_id = graph.graph_id;
        let processes = self
            .engine
            .submit_graph(graph)
            .map_err(|e| McpBackendError::Kernel(e.to_string()))?;
        Ok(json!({
            "graph_id": graph_id,
            "processes": processes
        }))
    }

    async fn graph_processes(&self, graph_id: Uuid) -> Result<Vec<ProcessRecord>, McpBackendError> {
        Ok(self.engine.graph_processes(graph_id))
    }

    async fn kill_process(
        &self,
        process_id: Uuid,
        reason: String,
    ) -> Result<ProcessRecord, McpBackendError> {
        self.engine
            .kill_process(process_id, reason)
            .map_err(|e| McpBackendError::Kernel(e.to_string()))
    }

    async fn list_approvals(&self) -> Result<Vec<PendingHumanApproval>, McpBackendError> {
        Ok(self.engine.list_pending_approvals())
    }

    async fn decide_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
        expected_detached: bool,
    ) -> Result<PendingHumanApproval, McpBackendError> {
        self.engine
            .decide_reviewed_approval(request_id, verdict, expected_detached)
            .map_err(|e| McpBackendError::Kernel(e.to_string()))
    }

    async fn cost_summary(&self) -> Result<CostSummary, McpBackendError> {
        Ok(self.engine.cost_summary())
    }

    async fn audit_records(&self) -> Result<Vec<AuditRecord>, McpBackendError> {
        Ok(self.engine.audit().records())
    }

    async fn list_graphs(&self, limit: usize) -> Result<Vec<GraphSummary>, McpBackendError> {
        Ok(self.engine.list_graphs_filtered(false, Some(limit)))
    }

    async fn provider_balances(
        &self,
        refresh: bool,
    ) -> Result<Vec<ProviderBalanceInfo>, McpBackendError> {
        Ok(self.engine.provider_balances(refresh).await)
    }

    async fn follow_up_graph(
        &self,
        graph_id: Uuid,
        req: FollowUpRequest,
    ) -> Result<GoalPlanResponse, McpBackendError> {
        self.engine
            .follow_up_graph(graph_id, req)
            .await
            .map_err(|e| McpBackendError::Kernel(e.to_string()))
    }

    async fn resume_all_paused_quota(&self, reason: String) -> Result<Value, McpBackendError> {
        let ids = self.engine.resume_all_paused_quota(&reason);
        Ok(json!({
            "resumed_count": ids.len(),
            "resumed_process_ids": ids,
            "reason": reason
        }))
    }
}
