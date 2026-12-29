use aimp_kernel::{
    compile_swarm_request, ClusterOverview, CostSummary, FollowUpRequest, GoalPlanRequest,
    GoalPlanResponse, GraphSummary, KernelEngine, MilestoneProject, MilestoneStartRequest,
    PendingHumanApproval, ProviderBalanceInfo, SwarmCompileRequest,
};
use aimp_proto::{AuditRecord, NodeInfo, ProcessRecord, SupervisionVerdict, TaskGraph};
use async_trait::async_trait;
use serde_json::{json, Value};
use thiserror::Error;
use uuid::Uuid;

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
        "http://127.0.0.1:7070/".to_string()
    }
}

/// HTTP client bridging an MCP Server process to a remote `aimp-kernel` control plane.
#[derive(Clone)]
pub struct HttpKernelClient {
    base_url: String,
    auth_token: Option<String>,
    client: reqwest::Client,
}

impl HttpKernelClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_token(base_url, None)
    }

    pub fn with_token(base_url: impl Into<String>, auth_token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            auth_token: auth_token.filter(|t| !t.trim().is_empty()),
            client: reqwest::Client::new(),
        }
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.auth_token {
            Some(tok) => req.bearer_auth(tok),
            None => req,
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
        let resp = self
            .apply_auth(
                self.client
                    .get(format!("{}/api/v1/auth/whoami", self.base_url)),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn overview(&self) -> Result<ClusterOverview, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .get(format!("{}/api/v1/overview", self.base_url)),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn list_nodes(&self) -> Result<Vec<NodeInfo>, McpBackendError> {
        let resp = self
            .apply_auth(self.client.get(format!("{}/api/v1/nodes", self.base_url)))
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn list_leases(&self) -> Result<Value, McpBackendError> {
        let resp = self
            .apply_auth(self.client.get(format!("{}/api/v1/leases", self.base_url)))
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn compile_and_submit(
        &self,
        req: SwarmCompileRequest,
    ) -> Result<Value, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/swarm/compile-submit", self.base_url))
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
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/goals/plan-and-run", self.base_url))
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
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/milestones/start", self.base_url))
                    .json(&req),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn submit_graph(&self, graph: TaskGraph) -> Result<Value, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/graphs", self.base_url))
                    .json(&graph),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn graph_processes(&self, graph_id: Uuid) -> Result<Vec<ProcessRecord>, McpBackendError> {
        let resp = self
            .apply_auth(self.client.get(format!(
                "{}/api/v1/graphs/{graph_id}/processes",
                self.base_url
            )))
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn kill_process(
        &self,
        process_id: Uuid,
        reason: String,
    ) -> Result<ProcessRecord, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .post(format!(
                        "{}/api/v1/processes/{process_id}/kill",
                        self.base_url
                    ))
                    .json(&json!({ "reason": reason })),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn list_approvals(&self) -> Result<Vec<PendingHumanApproval>, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .get(format!("{}/api/v1/approvals", self.base_url)),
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
        let resp = self
            .apply_auth(
                self.client
                    .post(format!(
                        "{}/api/v1/approvals/{request_id}/decide?expected_detached={expected_detached}",
                        self.base_url
                    ))
                    .json(&verdict),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn cost_summary(&self) -> Result<CostSummary, McpBackendError> {
        let resp = self
            .apply_auth(self.client.get(format!("{}/api/v1/costs", self.base_url)))
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn audit_records(&self) -> Result<Vec<AuditRecord>, McpBackendError> {
        let resp = self
            .apply_auth(self.client.get(format!("{}/api/v1/audit", self.base_url)))
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn list_graphs(&self, limit: usize) -> Result<Vec<GraphSummary>, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .get(format!("{}/api/v1/graphs?limit={limit}", self.base_url)),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn provider_balances(
        &self,
        refresh: bool,
    ) -> Result<Vec<ProviderBalanceInfo>, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .get(format!("{}/api/v1/balances?refresh={refresh}", self.base_url)),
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
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/graphs/{graph_id}/follow-up", self.base_url))
                    .json(&req),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    async fn resume_all_paused_quota(&self, reason: String) -> Result<Value, McpBackendError> {
        let resp = self
            .apply_auth(
                self.client
                    .post(format!("{}/api/v1/quota/resume-all", self.base_url))
                    .json(&json!({ "reason": reason })),
            )
            .send()
            .await?;
        Self::parse_json(resp).await
    }

    fn kernel_url(&self) -> String {
        format!("{}/", self.base_url)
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
