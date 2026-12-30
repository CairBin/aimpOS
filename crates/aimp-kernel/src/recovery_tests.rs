use crate::account_tests::{accounts, graph, server};
use crate::{
    KernelEngine, KernelError, MilestoneStatus, ModelTierHotUpdateRequest, SqliteStateStore,
};
use aimp_model::{AimpConfig, ModelSlotConfig, ProviderKind};
use aimp_proto::{
    ActionKind, KernelToNode, ModelTier, NodeCapabilities, NodeMetrics, NodeToKernel, ProcessState,
    RuntimeKind, SupervisionRequest, SupervisionVerdict,
};
use aimp_supervisor::AuditLedger;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use uuid::Uuid;

fn open(store: &SqliteStateStore) -> KernelEngine {
    KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "local").unwrap()
}

fn user(engine: &KernelEngine, token: &str) -> KernelEngine {
    engine.scoped(accounts().authenticate(token).unwrap().supervisor)
}

fn capabilities() -> NodeCapabilities {
    NodeCapabilities {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpu_cores: 4,
        memory_mb: 4096,
        gpu_count: 0,
        runtimes: vec![RuntimeKind::HostProcess],
        labels: Default::default(),
        supports_workspace_sync: true,
        supports_worker_limits: true,
        worker_models: Some(
            [ModelTier::Weak, ModelTier::Medium, ModelTier::Strong]
                .into_iter()
                .map(|t| (t, vec!["demo".into()]))
                .collect(),
        ),
    }
}

fn worker(
    engine: &KernelEngine,
    name: &str,
    tiers: Vec<ModelTier>,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    engine.register_authenticated_node(
        name.into(),
        name.into(),
        capabilities(),
        NodeMetrics::default(),
        tx,
        tiers,
    );
    rx
}

async fn ask(engine: &KernelEngine, node: &str) -> (Uuid, Uuid, Uuid) {
    let g = graph("request");
    let gid = g.graph_id;
    let pid = user(engine, "test-b").submit_graph(g).unwrap()[0].process_id;
    let id = Uuid::new_v4();
    engine
        .handle_supervision_ask(
            node,
            SupervisionRequest {
                request_id: id,
                process_id: pid,
                graph_id: gid,
                task_id: "one".into(),
                worker_model: "test".into(),
                active_tier: ModelTier::Weak,
                action_kind: ActionKind::ShellCommand,
                payload: "deploy".into(),
                target_paths: vec![],
                diff_preview: Some("review".into()),
                tokens_used: 0,
                elapsed_secs: 0,
            },
        )
        .await;
    (id, gid, pid)
}

fn approve() -> SupervisionVerdict {
    SupervisionVerdict::Approve {
        reason: "ok".into(),
        stdin_response: Some("y".into()),
    }
}

#[tokio::test]
async fn detached_approval_survives_multiple_restarts_and_never_replies_to_a_new_session() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("recovery.db");
    let reopen =
        || KernelEngine::open_sqlite(&path, AuditLedger::in_memory(), None, "mock").unwrap();
    let (id, gid, pid) = {
        let engine = reopen();
        let _worker = worker(&engine, "first", vec![]);
        let ids = ask(&engine, "first").await;
        assert!(!engine.list_pending_approvals()[0].detached);
        ids
    };
    for _ in 0..2 {
        let engine = reopen();
        let rx = worker(&engine, "first", vec![]);
        assert!(rx.is_empty());
        let p = &engine.graph_processes(gid)[0];
        assert_eq!(p.state, ProcessState::WaitingApproval);
        assert!(p.node_id.is_none());
        assert_eq!(user(&engine, "test-b").account_quotas()[0].active, 0);
        assert!(user(&engine, "test-a").list_pending_approvals().is_empty());
        assert!(user(&engine, "test-a")
            .decide_human_approval(id, approve())
            .is_err());
        let a = &user(&engine, "test-b").list_pending_approvals()[0];
        assert!(a.detached);
        assert_eq!(a.diff_preview.as_deref(), Some("review"));
        assert_eq!(
            engine.resume_process(pid).unwrap().state,
            ProcessState::WaitingApproval
        );
    }
    let engine = reopen();
    let mut rx = worker(&engine, "first", vec![]);
    assert!(matches!(
        user(&engine, "test-b").decide_human_approval(id, approve()),
        Err(KernelError::ApprovalSessionChanged)
    ));
    assert!(rx.is_empty());
    user(&engine, "test-b")
        .decide_reviewed_approval(id, approve(), true)
        .unwrap();
    assert!(
        matches!(rx.try_recv().unwrap(), KernelToNode::DispatchTask { process_id, .. } if process_id == pid)
    );
    assert!(matches!(
        engine.decide_human_approval(id, approve()),
        Err(KernelError::ApprovalNotFound(_))
    ));
    assert!(rx.is_empty());
    assert!(reopen().list_pending_approvals().is_empty());
}

#[tokio::test]
async fn stale_approval_page_cannot_request_an_unintended_retry() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    let base = server(&engine).await;
    let _rx = worker(&engine, "old", vec![]);
    let (id, gid, _) = ask(&engine, "old").await;
    engine.mark_node_offline("old");
    let client = reqwest::Client::new();
    let url = format!("{base}/api/v1/approvals/{id}/decide");
    for (account, query, status) in [
        ("test-a", "?expected_detached=true", 404),
        ("test-b", "", 409),
        ("test-b", "?expected_detached=false", 409),
        ("test-b", "?expected_detached=true", 200),
        ("test-b", "?expected_detached=true", 404),
    ] {
        let result = client
            .post(format!("{url}{query}"))
            .bearer_auth(account)
            .json(&approve())
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), status);
    }
    let restored = open(&store);
    assert!(restored.list_pending_approvals().is_empty());
    assert_eq!(
        restored.graph_processes(gid)[0].state,
        ProcessState::Pending
    );
}

#[tokio::test]
async fn disconnect_keeps_pending_requests_and_terminal_decisions_are_durable() {
    for kill in [false, true] {
        let store = SqliteStateStore::in_memory().unwrap();
        let engine = open(&store);
        let _rx = worker(&engine, "gone", vec![]);
        let (id, gid, pid) = ask(&engine, "gone").await;
        engine.mark_node_offline("gone");
        assert!(engine.list_pending_approvals()[0].detached);
        let rx = worker(&engine, "new", vec![]);
        if kill {
            engine.kill_process(pid, "stop").unwrap();
        } else {
            engine
                .decide_reviewed_approval(
                    id,
                    SupervisionVerdict::Reject {
                        reason: "no".into(),
                        feedback: "stop".into(),
                    },
                    true,
                )
                .unwrap();
        }
        assert!(rx.is_empty());
        let restored = open(&store);
        assert!(restored.list_pending_approvals().is_empty());
        assert_eq!(
            restored.graph_processes(gid)[0].state,
            if kill {
                ProcessState::Killed
            } else {
                ProcessState::Failed
            }
        );
    }
}

#[tokio::test]
async fn pending_stage_is_reconciled_once_after_a_crash_between_graphs() {
    let store = SqliteStateStore::in_memory().unwrap();
    let first = {
        let engine = open(&store);
        let owner = user(&engine, "test-a");
        owner
            .start_milestone_project(
                serde_json::from_value(json!({
                    "goal":"summarize notes", "milestones_count":2,"squads_per_milestone":2
                }))
                .unwrap(),
            )
            .await
            .unwrap()
    };
    let gid = first.stages[0].graph_id.unwrap();
    // Simulate power loss just after the final worker committed its result.
    for mut p in open(&store).graph_processes(gid) {
        p.state = ProcessState::Completed;
        p.output = Some("retained summary".into());
        store.update_process_record(&p).unwrap();
    }
    let engine = open(&store);
    assert!(user(&engine, "test-b").list_milestone_projects().is_empty());
    for _ in 0..5 {
        engine.reconcile_milestones();
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while engine.list_graphs().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let engine = open(&store);
    engine.reconcile_milestones();
    let project = &user(&engine, "test-a").list_milestone_projects()[0];
    assert_eq!(project.current_stage, 2);
    assert!(project.stages[0]
        .summary
        .as_ref()
        .unwrap()
        .contains("retained summary"));
    assert_eq!(project.project_id, first.project_id);
    let second = project.stages[1].graph_id.unwrap();
    assert_ne!(second, gid);
    assert_eq!(user(&engine, "test-a").list_graphs().len(), 2);
    let mut rx = worker(&engine, "next", vec![]);
    while let Ok(KernelToNode::DispatchTask {
        process_id,
        graph_id,
        ..
    }) = rx.try_recv()
    {
        assert_eq!(graph_id, second);
        engine.handle_process_update(
            "next",
            process_id,
            ProcessState::Completed,
            None,
            None,
            None,
            None,
        );
    }
    let restored = open(&store);
    restored.reconcile_milestones();
    assert_eq!(
        restored.list_milestone_projects()[0].status,
        MilestoneStatus::Completed
    );
    assert_eq!(restored.list_graphs().len(), 2);
}

#[tokio::test]
async fn failed_stage_does_not_advance_or_wait_forever_for_dependent_work() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    let p = engine
        .start_milestone_project(serde_json::from_value(json!({"goal":"test"})).unwrap())
        .await
        .unwrap();
    let gid = p.stages[0].graph_id.unwrap();
    engine
        .kill_process(engine.graph_processes(gid)[0].process_id, "cancelled")
        .unwrap();
    let recovered = open(&store);
    recovered.reconcile_milestones();
    assert_eq!(
        recovered.list_milestone_projects()[0].status,
        MilestoneStatus::Failed
    );
    assert_eq!(recovered.list_graphs().len(), 1);
}

#[test]
fn only_authorized_tiers_get_keys_at_join_and_during_updates() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "test");
    let slot = |key: &str| ModelSlotConfig {
        provider: ProviderKind::OpenaiCompat,
        model: "model".into(),
        base_url: None,
        api_key_env: None,
        api_key: Some(key.into()),
        max_rpm: 5,
    };
    let mut cfg = AimpConfig {
        supervisor: Some(slot("review-only")),
        ..Default::default()
    };
    cfg.models.weak = Some(slot("tier-only"));
    engine.attach_runtime_config(cfg, None);
    let mut allowed = worker(&engine, "allowed", vec![ModelTier::Weak]);
    let denied = worker(&engine, "other", vec![ModelTier::Medium]);
    let shared = worker(&engine, "shared", vec![]);
    assert!(
        matches!(allowed.try_recv().unwrap(), KernelToNode::UpdateModelTier { api_key:Some(key), .. } if key=="tier-only")
    );
    let update = |tier: &str, key: Option<String>, base_url: Option<String>| {
        engine
            .hot_update_model_tier(ModelTierHotUpdateRequest {
                tier: tier.into(),
                provider: ProviderKind::OpenaiCompat,
                model: "new".into(),
                base_url,
                api_key: key,
                max_rpm: None,
                fallbacks: None,
                persist_to_toml: false,
            })
            .unwrap();
    };
    update("weak", Some("rotated".into()), None);
    assert!(
        matches!(allowed.try_recv().unwrap(), KernelToNode::UpdateModelTier { api_key:Some(key), .. } if key=="rotated")
    );
    update("medium", None, None);
    update("weak", None, Some("https://different.invalid".into()));
    assert!(allowed.is_empty() && denied.is_empty() && shared.is_empty());
}

#[tokio::test]
async fn silent_websocket_times_out_and_releases_the_assigned_process() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "test");
    let mut cfg = AimpConfig::default();
    cfg.kernel.heartbeat_timeout_secs = 1;
    engine.attach_runtime_config(cfg, None);
    let base = server(&engine).await;
    let mut req = format!("{}/ws/node", base.replace("http://", "ws://"))
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("authorization", "Bearer test-admin".parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let send = NodeToKernel::Register {
        worker_version: None,
        node_id: "stale".into(),
        name: "stale".into(),
        capabilities: capabilities(),
        metrics: NodeMetrics::default(),
    };
    ws.send(Message::Text(serde_json::to_string(&send).unwrap()))
        .await
        .unwrap();
    ws.next().await.unwrap().unwrap();
    let work = graph("recover");
    let gid = work.graph_id;
    let pid = engine.submit_graph(work).unwrap()[0].process_id;
    let mut standby = worker(&engine, "standby", vec![]);
    tokio::time::timeout(Duration::from_secs(4), async {
        let msg = standby.recv().await.unwrap();
        assert!(matches!(msg,KernelToNode::DispatchTask {process_id,..} if process_id==pid));
    })
    .await
    .unwrap();
    assert_eq!(engine.list_nodes().len(), 1);
    let p = &engine.graph_processes(gid)[0];
    assert_eq!(p.attempt, 2);
    assert_eq!(p.node_id.as_deref(), Some("standby"));
}
