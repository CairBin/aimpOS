use super::*;
use crate::account_tests::{accounts, graph, server};
use crate::AuthPolicy;
use aimp_proto::{KernelToNode, NodeCapabilities, ProcessState, RuntimeKind};
use aimp_supervisor::AuditLedger;
use reqwest::{Client, StatusCode};
use tokio::sync::mpsc;

fn open(store: &SqliteStateStore) -> KernelEngine {
    KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap()
}

fn revision(engine: &KernelEngine) -> Uuid {
    engine.inner.registry.read().unwrap().revision
}

fn mode(engine: &KernelEngine, name: &str, mode: Mode) -> Result<Value, Failure> {
    engine.fleet_change(Command::SetMode {
        name: name.into(),
        revision: revision(engine),
        mode,
    })
}

fn connect(
    engine: &KernelEngine,
    name: &str,
    id: &str,
    generation: Option<Uuid>,
) -> Option<mpsc::UnboundedReceiver<KernelToNode>> {
    let (tx, rx) = mpsc::unbounded_channel();
    engine.register_session(
        id.into(),
        name.into(),
        NodeCapabilities {
            supports_workspace_sync: true,
            supports_worker_limits: true,
            worker_models: Some(
                [(ModelTier::Weak, vec!["mock".into()])]
                    .into_iter()
                    .collect(),
            ),
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 4,
            memory_mb: 4096,
            gpu_count: 0,
            runtimes: vec![RuntimeKind::HostProcess],
            labels: Default::default(),
        },
        NodeMetrics {
            max_processes: 2,
            ..Default::default()
        },
        tx,
        Admission {
            worker_version: None,
            tiers: vec![],
            generation,
            bound: true,
            disconnect: None,
        },
    )?;
    Some(rx)
}

fn configured(engine: &KernelEngine) {
    engine
        .inner
        .registry
        .write()
        .unwrap()
        .bind(
            ["alpha".into(), "beta".into()].into_iter().collect(),
            false,
            true,
        )
        .unwrap();
}

#[tokio::test]
async fn maintenance_drains_then_resumes_and_rejects_stale_changes() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    configured(&engine);
    let mut rx = connect(&engine, "alpha", "session-1", None).unwrap();
    let pid = engine.submit_graph(graph("running")).unwrap()[0].process_id;
    assert!(matches!(
        rx.try_recv(),
        Ok(KernelToNode::DispatchTask { .. })
    ));
    let old = revision(&engine);
    mode(&engine, "alpha", Mode::Maintenance).unwrap();
    assert!(engine.list_nodes()[0].maintenance);
    assert!(matches!(
        mode(&engine, "alpha", Mode::Disabled),
        Err(Failure::Conflict(_))
    ));
    assert!(matches!(
        engine.fleet_change(Command::SetMode {
            name: "alpha".into(),
            mode: Mode::Active,
            revision: old
        }),
        Err(Failure::Conflict(_))
    ));
    let queued = graph("wait");
    let gid = queued.graph_id;
    engine.submit_graph(queued).unwrap();
    engine.heartbeat("session-1", NodeMetrics::default());
    engine.handle_process_update(
        "session-1",
        pid,
        ProcessState::Completed,
        None,
        None,
        None,
        None,
    );
    assert_eq!(engine.graph_processes(gid)[0].state, ProcessState::Pending);
    assert!(rx.is_empty());
    mode(&engine, "alpha", Mode::Disabled).unwrap();
    assert!(engine.list_nodes().is_empty());
    assert!(connect(&engine, "alpha", "blocked", None).is_none());
    drop(engine);

    let recovered = open(&store);
    configured(&recovered);
    assert!(recovered.fleet_view()["nodes"][0]["last_seen"].is_string());
    assert!(connect(&recovered, "alpha", "blocked-2", None).is_none());
    mode(&recovered, "alpha", Mode::Maintenance).unwrap();
    let mut rx = connect(&recovered, "alpha", "session-2", None).unwrap();
    assert!(rx.is_empty());
    mode(&recovered, "alpha", Mode::Active).unwrap();
    assert!(matches!(
        rx.try_recv(),
        Ok(KernelToNode::DispatchTask { .. })
    ));
    assert_eq!(
        recovered.graph_processes(gid)[0].node_id.as_deref(),
        Some("session-2")
    );
}

#[tokio::test]
async fn failover_skips_maintenance_and_reconnect_suppresses_alerts() {
    let engine = open(&SqliteStateStore::in_memory().unwrap());
    configured(&engine);
    let _active = connect(&engine, "alpha", "old", None).unwrap();
    mode(&engine, "beta", Mode::Maintenance).unwrap();
    let mut other = connect(&engine, "beta", "other", None).unwrap();
    let task = graph("failover");
    let gid = task.graph_id;
    engine.submit_graph(task).unwrap();
    assert_eq!(engine.mark_node_offline("old"), 1);
    assert_eq!(engine.mark_node_offline("old"), 0);
    assert!(engine.offline_alert_due("alpha", "old"));
    assert!(other.is_empty());
    mode(&engine, "beta", Mode::Active).unwrap();
    assert!(matches!(
        other.try_recv(),
        Ok(KernelToNode::DispatchTask { .. })
    ));
    assert_eq!(
        engine.graph_processes(gid)[0].node_id.as_deref(),
        Some("other")
    );
    let _new = connect(&engine, "alpha", "new", None).unwrap();
    assert!(!engine.offline_alert_due("alpha", "old"));
    engine.mark_node_offline("new");
    assert!(!engine.offline_alert_due("alpha", "old"));
    assert!(engine.offline_alert_due("alpha", "new"));
    mode(&engine, "alpha", Mode::Maintenance).unwrap();
    assert!(!engine.offline_alert_due("alpha", "new"));
}

#[tokio::test]
async fn signed_in_admin_only_and_node_credentials_never_grant_web_access() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    let base = server(&engine).await;
    let client = Client::new();
    let url = format!("{base}/api/v1/admin/nodes");
    for token in ["test-a", "test-observer"] {
        for req in [client.get(&url), client.post(&url)] {
            assert_eq!(
                req.bearer_auth(token).send().await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    let register = json!({"name":"gpu-host","action":"register","revision":revision(&engine)});
    let res = client
        .post(&url)
        .bearer_auth("test-admin")
        .json(&register)
        .send()
        .await
        .unwrap();
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    let res: Value = res.json().await.unwrap();
    let secret = res["token"].as_str().unwrap();
    assert_eq!(res["nodes"][0]["mode"], "maintenance");
    assert!(!engine.fleet_view().to_string().contains(secret));
    assert!(!store.node_registry().unwrap().unwrap().contains(secret));
    assert!(!serde_json::to_string(&engine.audit().records())
        .unwrap()
        .contains(secret));
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/auth/login"))
            .json(&json!({"password":secret}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let restored = open(&store);
    assert!(AuthPolicy::default().bind_registry(&restored).is_err());
    let mut policy = accounts();
    policy.bind_registry(&restored).unwrap();
    policy.initialize_directory(&restored).unwrap();
    let principal = policy.authenticate(secret).unwrap();
    assert_eq!(principal.node_name.as_deref(), Some("gpu-host"));
    assert!(principal.model_tiers.is_empty());
    assert!(policy.directory_view()["nodes"]
        .as_array()
        .unwrap()
        .contains(&json!("gpu-host")));
    let mut rx = connect(&restored, "gpu-host", "live", principal.generation).unwrap();
    mode(&restored, "gpu-host", Mode::Disabled).unwrap();
    assert!(rx.recv().await.is_none());
    assert!(policy.authenticate(secret).is_none());
    let rotated = restored
        .fleet_change(Command::Rotate {
            name: "gpu-host".into(),
            revision: revision(&restored),
        })
        .unwrap();
    mode(&restored, "gpu-host", Mode::Maintenance).unwrap();
    assert!(connect(&restored, "gpu-host", "obsolete", principal.generation).is_none());
    assert!(policy.authenticate(secret).is_none());
    assert!(policy
        .authenticate(rotated["token"].as_str().unwrap())
        .is_some());
}

#[test]
fn shared_credentials_and_bad_state_fail_closed() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    engine
        .inner
        .registry
        .write()
        .unwrap()
        .bind(BTreeSet::new(), true, true)
        .unwrap();
    let register = Command::Register {
        name: "linux".into(),
        revision: revision(&engine),
    };
    assert!(matches!(
        engine.fleet_change(register),
        Err(Failure::Conflict(_))
    ));
    assert!(store.node_registry().unwrap().is_none());
    store
        .save_governance(
            &[("node_registry_v1", "not-json")],
            &[],
            "admin",
            &aimp_proto::AuditEvent::ConfigChanged {
                section: "test".into(),
                summary: "test".into(),
            },
        )
        .unwrap();
    assert!(KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").is_err());
}

#[tokio::test]
async fn managed_updates_drain_the_right_session_and_survive_kernel_restart() {
    use crate::engine::operations::{WorkerPoll, Change};
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = open(&store);
    configured(&engine);
    let id = Uuid::new_v4();
    let session = format!("alpha:managed-{id}@test");
    let mut rx = connect(&engine, "alpha", &session, None).unwrap();
    engine
        .inner
        .nodes
        .write()
        .unwrap()
        .get_mut(&session)
        .unwrap()
        .info
        .worker_version = Some("0.1.0".into());
    let policy = |version: &str| Change::Workers {
        version: version.into(),
        revision: Uuid::nil(),
    };
    assert!(engine.change_operations(policy("../bad"), "admin").is_err());
    engine.change_operations(policy("0.2.0"), "admin").unwrap();
    assert!(engine.change_operations(policy("0.3.0"), "admin").is_err());
    let pid = engine.submit_graph(graph("running")).unwrap()[0].process_id;
    assert!(matches!(
        rx.try_recv(),
        Ok(KernelToNode::DispatchTask { .. })
    ));
    let ask = |name: &str, id, ready: Option<&str>| {
        engine
            .worker_poll(
                name,
                WorkerPoll {
                    id,
                    ready: ready.map(str::to_string),
                },
            )
            .unwrap()
    };
    assert_eq!(ask("beta", id, Some("0.2.0"))["registered"], false);
    assert_eq!(
        ask("alpha", Uuid::new_v4(), Some("0.2.0"))["registered"],
        false
    );
    assert_eq!(ask("alpha", id, Some("0.3.0"))["restart"], false);
    assert_eq!(ask("alpha", id, Some("0.2.0"))["restart"], false);
    assert_eq!(ask("alpha", id, None)["registered"], true);
    let queued = graph("queued");
    let gid = queued.graph_id;
    engine.submit_graph(queued).unwrap();
    engine.handle_process_update(
        &session,
        pid,
        ProcessState::Completed,
        None,
        None,
        None,
        None,
    );
    engine.heartbeat(&session, NodeMetrics::default());
    assert_eq!(engine.graph_processes(gid)[0].state, ProcessState::Pending);
    assert_eq!(ask("alpha", id, Some("0.2.0"))["restart"], true);
    assert_eq!(open(&store).operations_view()["worker_version"], "0.2.0");
}
