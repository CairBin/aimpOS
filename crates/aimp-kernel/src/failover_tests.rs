//! End-to-end tests for node disconnect, automatic task migration, cross-node workspace
//! consistency, stale-worker fencing, maintenance exclusion, and detached approval recovery.
use crate::auth::Supervisor;
use crate::{KernelEngine, LocalObjectStore, SqliteStateStore};
use aimp_model::SupervisorAccount;
use aimp_proto::{
    encode_base64, ActionKind, KernelToNode, ModelCatalog, ModelTier, NodeCapabilities,
    NodeMetrics, ProcessState, RuntimeKind, RuntimeSpec, SupervisionRequest, SupervisionVerdict,
    TaskGraph, TaskUnit, WorkerAccess, WorkerKind, WorkspaceFile, WorkspaceImage,
};
use aimp_supervisor::AuditLedger;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

fn register_sync_worker(
    engine: &KernelEngine,
    node_id: &str,
    name: &str,
    max_processes: u32,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut models: ModelCatalog = BTreeMap::new();
    models.insert(ModelTier::Weak, vec!["mock-weak".into()]);
    engine.register_node(
        node_id.to_string(),
        name.to_string(),
        NodeCapabilities {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 4,
            memory_mb: 8192,
            gpu_count: 0,
            runtimes: vec![RuntimeKind::HostProcess, RuntimeKind::Mock],
            labels: BTreeMap::new(),
            worker_models: Some(models),
            supports_worker_limits: true,
            supports_workspace_sync: true,
        },
        NodeMetrics {
            cpu_usage_pct: 10.0,
            free_memory_mb: 6000,
            gpu_usage_pct: None,
            active_processes: 0,
            max_processes,
        },
        tx,
    );
    rx
}

fn synced_project_graph(project: &str, task_id: &str) -> TaskGraph {
    TaskGraph::new(
        format!("sync-{task_id}"),
        vec![TaskUnit {
            id: task_id.into(),
            name: task_id.into(),
            description: "cross-node synced workspace task".into(),
            worker: WorkerKind::ShellCommand {
                command: "echo ok".into(),
            },
            runtime: RuntimeSpec::HostProcess {
                workdir: Some(project.into()),
                env: BTreeMap::new(),
            },
            model_tier: ModelTier::Weak,
            allow_escalation: false,
            depends_on: vec![],
            required_labels: BTreeMap::new(),
            resource_claims: vec![],
            git_worktree: None,
            budget: Default::default(),
            acceptance: Default::default(),
        }],
    )
}

fn ws_image(attempt: u32, path: &str, body: &[u8]) -> WorkspaceImage {
    WorkspaceImage {
        attempt,
        files: vec![WorkspaceFile {
            path: path.into(),
            content_base64: encode_base64(body),
            executable: false,
        }],
    }
}

async fn recv_dispatch(
    rx: &mut mpsc::UnboundedReceiver<KernelToNode>,
) -> (Uuid, Option<WorkspaceImage>) {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for task dispatch")
            .expect("worker channel closed")
        {
            KernelToNode::DispatchTask {
                process_id,
                workspace_image,
                ..
            } => return (process_id, workspace_image),
            _ => continue,
        }
    }
}

#[tokio::test]
async fn disconnect_migrates_task_and_preserves_cross_node_workspace_consistency() {
    let tmp = tempfile::tempdir().unwrap();
    let obj = Arc::new(LocalObjectStore::new(tmp.path()));
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_object_store(obj, 128);
    engine.set_accounts(&[SupervisorAccount {
        id: "alice".into(),
        token_env: String::new(),
        allow_execution: true,
        group_id: None,
        limits: Default::default(),
        access: WorkerAccess {
            sync_workspaces: true,
            external_workspaces: false,
            ..Default::default()
        },
    }]);

    let alice = engine.scoped(Some(Supervisor {
        id: "alice".into(),
        allow_execution: true,
    }));

    // 1. Worker A joins and executes task-1 on project "demo/app", publishing generation 1 ("v1-data")
    let mut rx_a = register_sync_worker(&engine, "node-a-s1", "worker-a", 2);
    let g1 = synced_project_graph("demo/app", "step1");
    let g1_id = g1.graph_id;
    alice.submit_graph(g1).unwrap();
    let (pid1, img1) = recv_dispatch(&mut rx_a).await;
    let att1 = img1.as_ref().unwrap().attempt;
    assert_eq!(att1, 1);
    assert!(img1.unwrap().files.is_empty());

    engine
        .receive_worker_result(
            "node-a-s1",
            pid1,
            ProcessState::Completed,
            None,
            None,
            Some("step1 ok".into()),
            None,
            None,
            None,
            vec![],
            Some(ws_image(att1, "state.txt", b"v1-data")),
        )
        .await;
    assert_eq!(
        engine.graph_processes(g1_id)[0]
            .workspace
            .as_ref()
            .unwrap()
            .generation,
        1
    );

    // 2. Worker B joins as failover peer; task-2 dispatches to node-a (higher score or first available)
    let g2 = synced_project_graph("demo/app", "step2");
    let g2_id = g2.graph_id;
    alice.submit_graph(g2).unwrap();
    let (pid2, img2_a) = recv_dispatch(&mut rx_a).await;
    assert_eq!(img2_a.as_ref().unwrap().attempt, 1);
    assert_eq!(img2_a.unwrap().files[0].path, "state.txt");

    // 3. Register Worker B and abruptly disconnect Worker A mid-flight!
    let mut rx_b = register_sync_worker(&engine, "node-b-s1", "worker-b", 2);
    engine.mark_node_offline("node-a-s1");

    // Worker B must receive migrated task-2 (attempt 2) with exact generation-1 workspace snapshot
    let (pid2_b, img2_b) = recv_dispatch(&mut rx_b).await;
    assert_eq!(pid2_b, pid2);
    let restored = img2_b.expect("migrated task must restore consistent workspace image");
    let att2_b = restored.attempt;
    assert_eq!(att2_b, 2);
    assert_eq!(restored.files.len(), 1);
    assert_eq!(restored.files[0].path, "state.txt");
    assert_eq!(restored.files[0].content_base64, encode_base64(b"v1-data"));

    // 4. Stale worker fencing: Worker A reconnects and sends late attempt-1 completion -> MUST BE IGNORED
    let _rx_a2 = register_sync_worker(&engine, "node-a-s2", "worker-a", 2);
    engine
        .receive_worker_result(
            "node-a-s1",
            pid2,
            ProcessState::Completed,
            None,
            None,
            Some("stale-a".into()),
            None,
            None,
            None,
            vec![],
            Some(ws_image(1, "state.txt", b"CORRUPTED-STALE")),
        )
        .await;
    assert_ne!(
        engine.graph_processes(g2_id)[0].state,
        ProcessState::Completed
    );

    // 5. Worker B completes attempt 2 cleanly -> generation 2 published!
    engine
        .receive_worker_result(
            "node-b-s1",
            pid2,
            ProcessState::Completed,
            None,
            None,
            Some("step2 ok on b".into()),
            None,
            None,
            None,
            vec![],
            Some(ws_image(att2_b, "state.txt", b"v2-migrated-ok")),
        )
        .await;
    let p2 = engine.graph_processes(g2_id).pop().unwrap();
    assert_eq!(p2.state, ProcessState::Completed);
    assert_eq!(p2.workspace.as_ref().unwrap().generation, 2);
    assert!(engine
        .visible_audit()
        .iter()
        .any(|r| r.event.kind_name() == "task_migrated"));
}

#[tokio::test]
async fn migration_skips_maintenance_node_and_recovers_detached_approval() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();

    // Register node-a (active) and node-b (maintenance via fleet_change) and node-c (active)
    let mut rx_a = register_sync_worker(&engine, "na-1", "node-a", 1);

    let g = synced_project_graph("demo/approval", "t1");
    let g_id = g.graph_id;
    engine.submit_graph(g).unwrap();
    let (pid, _) = recv_dispatch(&mut rx_a).await;

    // Put task into WaitingApproval on node-a
    let req_id = Uuid::new_v4();
    engine
        .handle_supervision_ask(
            "na-1",
            SupervisionRequest {
                request_id: req_id,
                graph_id: g_id,
                task_id: "t1".into(),
                process_id: pid,
                worker_model: "mock".into(),
                active_tier: ModelTier::Weak,
                action_kind: ActionKind::ShellCommand,
                payload: "deploy --prod && curl https://example.com".into(),
                target_paths: vec![],
                diff_preview: Some("needs review".into()),
                tokens_used: 0,
                elapsed_secs: 0,
            },
        )
        .await;

    // Register node-b (bound with dedicated credential) and place it in maintenance mode; register healthy node-c
    engine
        .registry()
        .write()
        .unwrap()
        .bind(["node-b".into()].into_iter().collect(), false, true)
        .unwrap();
    let mut rx_b = register_sync_worker(&engine, "nb-1", "node-b", 2);
    let rev = Uuid::parse_str(engine.fleet_view()["revision"].as_str().unwrap()).unwrap();
    engine
        .fleet_change(crate::engine::fleet::Command::SetMode {
            name: "node-b".into(),
            revision: rev,
            mode: crate::engine::fleet::Mode::Maintenance,
        })
        .unwrap();
    let mut rx_c = register_sync_worker(&engine, "nc-1", "node-c", 2);

    // Disconnect node-a -> pending approval becomes detached
    engine.mark_node_offline("na-1");
    let pending = engine.list_pending_approvals();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].detached);

    // Approve retry with expected_detached = true -> must migrate to healthy node-c, NEVER maintenance node-b!
    engine
        .decide_reviewed_approval(
            req_id,
            SupervisionVerdict::Approve {
                reason: "retry on healthy worker".into(),
                stdin_response: Some("y".into()),
            },
            true,
        )
        .unwrap();

    let (pid_c, _) = recv_dispatch(&mut rx_c).await;
    assert_eq!(pid_c, pid);
    assert_eq!(engine.graph_processes(g_id)[0].attempt, 2);
    assert!(
        rx_b.try_recv().is_err(),
        "maintenance node-b must NOT receive migrated task!"
    );
}
