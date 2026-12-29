use crate::account_tests::{accounts, graph};
use crate::{KernelEngine, KernelError, SqliteStateStore};
use aimp_model::AimpConfig;
use aimp_proto::{
    ArtifactFilePayload, KernelToNode, ModelPermit, ModelTier, NodeCapabilities, NodeMetrics,
    ProcessState, RuntimeKind, RuntimeSpec, TaskGraph, WorkerLimits,
};
use aimp_supervisor::AuditLedger;
use tokio::sync::mpsc;
use uuid::Uuid;

fn config() -> AimpConfig {
    AimpConfig::from_toml_str(
        r#"
        [[kernel.supervisors]]
        id = "alice"
        token_env = "AIMP_TEST_A"
        limits.worker = { max_rpm = 1 }
        [[kernel.supervisors]]
        id = "bob"
        token_env = "AIMP_TEST_B"
        allow_execution = true
        [kernel.supervisors.limits.worker]
        docker_cpu_millis = 1500
        docker_memory_mb = 2048
        docker_gpus = 1
        max_rpm = 1
        max_task_output_bytes = 8
    "#,
    )
    .unwrap()
}

fn setup(store: &SqliteStateStore) -> (KernelEngine, KernelEngine, KernelEngine) {
    let engine =
        KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "demo").unwrap();
    engine.attach_runtime_config(config(), None);
    let user = |token| engine.scoped(accounts().authenticate(token).unwrap().supervisor);
    (engine.clone(), user("test-a"), user("test-b"))
}

fn node(
    engine: &KernelEngine,
    id: &str,
    supported: bool,
    gpu_count: u32,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    engine.register_node(
        id.into(),
        id.into(),
        NodeCapabilities {
            supports_workspace_sync: supported,
            supports_worker_limits: supported,
            worker_models: Some(
                [(ModelTier::Weak, vec!["demo".into()])]
                    .into_iter()
                    .collect(),
            ),
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 4,
            memory_mb: 4096,
            gpu_count,
            runtimes: vec![RuntimeKind::HostProcess, RuntimeKind::Docker],
            labels: Default::default(),
        },
        NodeMetrics::default(),
        tx,
    );
    rx
}

fn docker(cpu: Option<f32>, mb: Option<u64>, gpu: Option<&str>) -> TaskGraph {
    let mut g = graph("docker");
    g.units[0].runtime = RuntimeSpec::Docker {
        image: "demo:1".into(),
        cpus: cpu,
        memory_mb: mb,
        gpus: gpu.map(str::to_owned),
        workdir: None,
        env: Default::default(),
        mounts: vec![],
    };
    g
}

fn dispatched(rx: &mut mpsc::UnboundedReceiver<KernelToNode>) -> Uuid {
    let KernelToNode::DispatchTask {
        process_id,
        task,
        scope: Some(scope),
        ..
    } = rx.try_recv().unwrap()
    else {
        panic!("expected dispatch")
    };
    assert_eq!(scope.worker_limits.max_rpm, Some(1));
    scope.check_task(&task).unwrap();
    process_id
}

#[test]
fn docker_requires_bounded_requests_and_numeric_gpu_count() {
    let (_engine, _, bob) = setup(&SqliteStateStore::in_memory().unwrap());
    for g in [
        docker(None, Some(100), None),
        docker(Some(0.0), Some(100), None),
        docker(Some(0.0101), Some(100), None),
        docker(Some(1.501), Some(100), None),
        docker(Some(1.0), None, None),
        docker(Some(1.0), Some(0), None),
        docker(Some(1.0), Some(2049), None),
        docker(Some(1.0), Some(100), Some("all")),
        docker(Some(1.0), Some(100), Some("device=1")),
        docker(Some(1.0), Some(100), Some("2")),
    ] {
        assert!(matches!(
            bob.submit_graph(g),
            Err(KernelError::WorkerDenied(_))
        ));
    }
    assert!(bob.list_graphs_filtered(true, None).is_empty());
    bob.submit_graph(docker(Some(1.5), Some(2048), Some("1")))
        .unwrap();
}

#[test]
fn docker_reservations_span_workers_release_and_skip_oversized_waiters() {
    let (engine, _, bob) = setup(&SqliteStateStore::in_memory().unwrap());
    let mut old = node(&engine, "old", false, 4);
    let mut first = node(&engine, "first", true, 1);
    let mut second = node(&engine, "second", true, 1);
    let pid = bob
        .submit_graph(docker(Some(1.0), Some(1536), Some("1")))
        .unwrap()[0]
        .process_id;
    let (busy, idle) = if first.is_empty() {
        ("second", &mut first)
    } else {
        ("first", &mut second)
    };
    assert!(old.is_empty());
    // Each exceeds a different aggregate dimension although another node is idle.
    for g in [
        docker(Some(0.6), Some(128), None),
        docker(Some(0.2), Some(600), None),
        docker(Some(0.2), Some(128), Some("1")),
    ] {
        assert_eq!(bob.submit_graph(g).unwrap()[0].state, ProcessState::Pending);
    }
    let small = bob
        .submit_graph(docker(Some(0.5), Some(512), None))
        .unwrap()[0]
        .process_id;
    assert_eq!(dispatched(idle), small);
    let row = &bob.account_quotas()[0];
    assert_eq!((row.active, row.queued), (2, 3));
    assert_eq!(row.docker_reserved.cpu_millis, 1500);
    assert_eq!(row.docker_reserved.memory_mb, 2048);
    assert_eq!(row.docker_reserved.gpus, 1);
    engine.handle_process_update(busy, pid, ProcessState::Completed, None, None, None, None);
    let row = &bob.account_quotas()[0];
    assert!(row.queued < 3);
    assert!(row.docker_reserved.cpu_millis <= 1500 && row.docker_reserved.memory_mb <= 2048);
    assert!(old.try_recv().is_err());
}

#[test]
fn scheduler_respects_node_capacity_and_current_policy_on_restart() {
    let store = SqliteStateStore::in_memory().unwrap();
    let (engine, _, bob) = setup(&store);
    let _rx = node(&engine, "cpu", true, 0);
    let gid = bob
        .submit_graph(docker(Some(1.0), Some(1024), Some("1")))
        .unwrap()[0]
        .graph_id;
    assert_eq!(bob.graph_processes(gid)[0].state, ProcessState::Pending);
    let (recovered, _, bob) = setup(&store);
    let mut cfg = config();
    cfg.kernel.supervisors[1].limits.worker.docker_gpus = Some(0);
    recovered.attach_runtime_config(cfg, None);
    let mut gpu = node(&recovered, "gpu", true, 1);
    assert!(gpu.is_empty());
    recovered.attach_runtime_config(config(), None);
    recovered.schedule_ready_tasks();
    assert_eq!(dispatched(&mut gpu), bob.graph_processes(gid)[0].process_id);
}

#[test]
fn rolling_permits_follow_owners_across_sessions_and_restart() {
    let store = SqliteStateStore::in_memory().unwrap();
    let (engine, alice, bob) = setup(&store);
    let mut first = node(&engine, "first", true, 0);
    let a = alice.submit_graph(graph("a")).unwrap()[0].process_id;
    assert_eq!(dispatched(&mut first), a);
    assert_eq!(engine.worker_permit("other", a), ModelPermit::Denied);
    assert_eq!(engine.worker_permit("first", a), ModelPermit::Granted);
    let mut second = node(&engine, "second", true, 0);
    let b = alice.submit_graph(graph("b")).unwrap()[0].process_id;
    assert_eq!(dispatched(&mut second), b);
    assert!(matches!(
        engine.worker_permit("second", b),
        ModelPermit::RetryAfterMs(1..=60_000)
    ));
    let p = bob.submit_graph(graph("c")).unwrap().remove(0);
    assert_eq!(
        engine.worker_permit(p.node_id.as_ref().unwrap(), p.process_id),
        ModelPermit::Granted
    );
    let (recovered, alice, _) = setup(&store);
    let _rx = node(&recovered, "new", true, 0);
    assert_eq!(alice.account_quotas()[0].worker_calls_last_minute, 1);
    assert_eq!(recovered.worker_permit("first", a), ModelPermit::Denied);
    assert!(matches!(
        recovered.worker_permit("new", a),
        ModelPermit::RetryAfterMs(_)
    ));
}

#[tokio::test]
async fn oversized_or_misreported_output_fails_before_archival() {
    let (engine, _, bob) = setup(&SqliteStateStore::in_memory().unwrap());
    let _rx = node(&engine, "cpu", true, 0);
    for (text, reported, expected) in [
        ("12345", 4, ProcessState::Failed),
        ("1234", 1, ProcessState::Failed),
        ("123456789", 0, ProcessState::Failed),
    ] {
        let p = bob.submit_graph(graph("result")).unwrap().remove(0);
        let files = vec![ArtifactFilePayload {
            path: "result.txt".into(),
            size_bytes: reported,
            content_base64: aimp_proto::encode_base64(b"test"),
            content_type: "text/plain".into(),
            sha256: String::new(),
            is_binary: false,
        }];
        engine
            .handle_process_update_full(
                "cpu",
                p.process_id,
                ProcessState::Completed,
                None,
                None,
                Some(text.into()),
                None,
                None,
                None,
                files,
            )
            .await;
        let saved = &bob.graph_processes(p.graph_id)[0];
        assert_eq!(saved.state, expected);
        assert!(
            saved.output.is_none()
                && saved.artifact_files.is_empty()
                && saved.artifact_uri.is_none()
        );
    }
    let limit = WorkerLimits {
        max_task_output_bytes: Some(8),
        ..Default::default()
    };
    assert!(limit.check_output(Some("中文ab"), &[]).is_ok());
    assert!(limit.check_output(Some("中文abc"), &[]).is_err());
}
