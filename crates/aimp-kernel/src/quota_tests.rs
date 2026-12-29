use crate::account_tests::{accounts, get_json, graph, server};
use crate::{AuthPolicy, KernelEngine, KernelError, SqliteStateStore};
use aimp_model::{AimpConfig, MockLlmProvider};
use aimp_proto::{
    KernelToNode, ModelTier, NodeCapabilities, NodeMetrics, ProcessState, RuntimeKind,
};
use aimp_supervisor::AuditLedger;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

fn config(limits: &str) -> AimpConfig {
    AimpConfig::from_toml_str(&format!(
        r#"
        [[kernel.supervisors]]
        id = "alice"
        token_env = "AIMP_TEST_A"
        limits = {{ {limits} }}

        [[kernel.supervisors]]
        id = "bob"
        token_env = "AIMP_TEST_B"
        allow_execution = true
    "#
    ))
    .unwrap()
}

fn users(engine: &KernelEngine, limits: &str) -> (KernelEngine, KernelEngine) {
    engine.attach_runtime_config(config(limits), None);
    let user = |token| engine.scoped(accounts().authenticate(token).unwrap().supervisor);
    (user("test-a"), user("test-b"))
}

fn worker(engine: &KernelEngine, slots: u32) -> mpsc::UnboundedReceiver<KernelToNode> {
    register(
        engine,
        "worker",
        slots,
        Some(
            [(ModelTier::Weak, vec!["mock".into()])]
                .into_iter()
                .collect(),
        ),
    )
}

fn register(
    engine: &KernelEngine,
    name: &str,
    slots: u32,
    catalog: Option<aimp_proto::ModelCatalog>,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    engine.register_node(
        name.into(),
        name.into(),
        NodeCapabilities {
            supports_workspace_sync: true,
            supports_worker_limits: true,
            worker_models: catalog,
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 4,
            memory_mb: 4096,
            gpu_count: 0,
            runtimes: vec![RuntimeKind::HostProcess],
            labels: Default::default(),
        },
        NodeMetrics {
            max_processes: slots,
            ..Default::default()
        },
        tx,
    );
    rx
}

fn next(rx: &mut mpsc::UnboundedReceiver<KernelToNode>) -> Uuid {
    let KernelToNode::DispatchTask { process_id, .. } = rx.try_recv().unwrap() else {
        panic!("expected a dispatch");
    };
    process_id
}

fn task(engine: &KernelEngine, title: &str) -> Uuid {
    engine.submit_graph(graph(title)).unwrap()[0].process_id
}

fn finish(engine: &KernelEngine, pid: Uuid) {
    engine.handle_process_update(
        "worker",
        pid,
        ProcessState::Completed,
        None,
        None,
        None,
        None,
    );
}

#[tokio::test]
async fn single_slot_rotates_between_users_and_system_across_passes() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let (alice, bob) = users(&engine, "");
    let mut rx = worker(&engine, 1);
    let a1 = task(&alice, "first");
    let mut incompatible = graph("gpu-only");
    incompatible.units[0]
        .required_labels
        .insert("gpu".into(), "yes".into());
    alice.submit_graph(incompatible).unwrap();
    let a2 = task(&alice, "second");
    let b1 = task(&bob, "third");
    let system = task(&engine, "system");

    // A stale heartbeat cannot free a scheduled slot or move the cursor.
    engine.heartbeat(
        "worker",
        NodeMetrics {
            max_processes: 1,
            ..Default::default()
        },
    );
    engine.schedule_ready_tasks();
    for expected in [a1, b1, system, a2] {
        assert_eq!(next(&mut rx), expected);
        assert!(rx.is_empty());
        finish(&engine, expected);
    }
    assert_eq!(alice.account_quotas()[0].queued, 1);
    assert!(rx.is_empty());
}

#[tokio::test]
async fn one_pass_interleaves_owners_caps_parallelism_and_reclaims_slots() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let (alice, bob) = users(&engine, "max_concurrent = 1");
    let aa = [task(&alice, "a1"), task(&alice, "a2")];
    let bb = [task(&bob, "b1"), task(&bob, "b2")];
    let mut rx = worker(&engine, 4);
    let first = next(&mut rx);
    assert!(aa.contains(&first));
    assert!(bb.contains(&next(&mut rx)));
    assert!(bb.contains(&next(&mut rx)));
    assert!(rx.is_empty());
    engine.handle_process_update(
        "worker",
        first,
        ProcessState::WaitingApproval,
        None,
        None,
        None,
        None,
    );
    engine.schedule_ready_tasks();
    let q = &alice.account_quotas()[0];
    assert_eq!((q.active, q.queued), (1, 1));
    assert_eq!(q.blocked_by.as_deref(), Some("max_concurrent"));
    assert!(rx.is_empty());
    engine.handle_process_update(
        "worker",
        first,
        ProcessState::PausedQuota,
        None,
        None,
        None,
        None,
    );
    let second = next(&mut rx);
    assert!(aa.contains(&second) && second != first);
    assert_eq!(engine.mark_node_offline("worker"), 3);
    let mut rx = worker(&engine, 4);
    let resumed: Vec<_> = (0..3).map(|_| next(&mut rx)).collect();
    assert!(resumed.contains(&second) && !resumed.contains(&first));
    assert!(rx.is_empty());
}

#[tokio::test]
async fn preview_fallback_is_metered_persistently_and_exhaustion_returns_429() {
    let store = SqliteStateStore::in_memory().unwrap();
    let provider = Arc::new(MockLlmProvider::new("planner", |_| {
        Ok("invalid JSON".into())
    }));
    let open = || {
        KernelEngine::from_store(
            store.clone(),
            AuditLedger::in_memory(),
            Some(provider.clone()),
            "mock",
        )
        .unwrap()
    };
    let engine = open();
    let (alice, bob) = users(&engine, "monthly_tokens = 1");
    let base = server(&engine).await;
    let c = Client::new();
    let plan = || {
        c.post(format!("{base}/api/v1/goals/plan-and-run"))
            .bearer_auth("test-a")
            .json(&json!({"goal":"summarize", "auto_dispatch":false}))
            .send()
    };
    assert_eq!(plan().await.unwrap().status(), StatusCode::ACCEPTED);
    assert!(alice.list_graphs().is_empty());
    assert_eq!(alice.cost_summary().total_calls, 1);
    assert_eq!(bob.cost_summary().total_calls, 0);
    let who = get_json(&c, &base, "auth/whoami", "test-a").await;
    assert_eq!(who["quota"]["blocked_by"], "monthly_tokens");
    assert_eq!(who["quota"]["tokens"], alice.cost_summary().total_tokens);
    let own = get_json(&c, &base, "overview", "test-b").await;
    assert_eq!(own["account_quotas"].as_array().unwrap().len(), 1);
    assert_eq!(own["account_quotas"][0]["user_id"], "bob");
    assert_eq!(engine.overview().account_quotas.len(), 2);
    let blocked = plan().await.unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["blocked_by"],
        "monthly_tokens"
    );
    assert_eq!(provider.calls_for(ModelTier::Strong), 1);
    let restored = open();
    let (alice, bob) = users(&restored, "monthly_tokens = 1");
    assert!(matches!(
        alice.submit_graph(graph("no")),
        Err(KernelError::QuotaExceeded("monthly_tokens"))
    ));
    task(&bob, "yes");
}

#[tokio::test]
async fn cost_and_output_thresholds_stop_new_work_and_do_not_discard_results() {
    for (limit, reason) in [
        ("monthly_cost_usd = 0.01", "monthly_cost_usd"),
        ("max_output_bytes = 6", "max_output_bytes"),
    ] {
        let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
        let (alice, bob) = users(&engine, limit);
        let mut rx = worker(&engine, 1);
        let g = graph("billable");
        let gid = g.graph_id;
        let pid = alice.submit_graph(g).unwrap()[0].process_id;
        assert_eq!(next(&mut rx), pid);
        task(&alice, "already admitted");
        engine.record_model_usage(
            Some(gid),
            Some("one".into()),
            "mock".into(),
            "mock".into(),
            ModelTier::Weak,
            1_000_000,
            0,
            10,
        );
        engine.handle_process_update(
            "worker",
            pid,
            ProcessState::Completed,
            None,
            None,
            Some("中文".into()),
            None,
        );
        assert!(rx.is_empty());
        let q = &alice.account_quotas()[0];
        assert_eq!(q.output_bytes, 6);
        assert_eq!(q.queued, 1);
        assert_eq!(q.blocked_by.as_deref(), Some(reason));
        assert_eq!(
            alice.fetch_process_output(pid).await.unwrap().output,
            "中文"
        );
        assert_eq!(task(&bob, "other"), next(&mut rx));
        assert!(matches!(
            alice.submit_graph(graph("rejected")),
            Err(KernelError::QuotaExceeded(_))
        ));
    }
}

#[test]
fn migration_recovers_old_ledger_owners_and_months_roll_over_by_utc() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("quota.db");
    let open = || KernelEngine::open_sqlite(&path, AuditLedger::in_memory(), None, "mock").unwrap();
    {
        let engine = open();
        let (alice, _) = users(&engine, "");
        let g = graph("legacy");
        let gid = g.graph_id;
        alice.submit_graph(g).unwrap();
        engine.record_model_usage(
            Some(gid),
            None,
            "mock".into(),
            "mock".into(),
            ModelTier::Weak,
            13,
            17,
            5,
        );
    }
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "ALTER TABLE usage_ledger DROP COLUMN owner_id;
            UPDATE meta SET value='3' WHERE key='schema_version';
            UPDATE usage_ledger SET timestamp='2020-01-31T23:59:59Z';",
        )
        .unwrap();
    }
    for _ in 0..2 {
        let engine = open();
        let (alice, bob) = users(&engine, "monthly_tokens = 1");
        assert_eq!(alice.cost_summary().total_tokens, 30);
        assert_eq!(bob.cost_summary().total_tokens, 0);
        assert_eq!(alice.account_quotas()[0].tokens, 0);
        task(&alice, "new month");
    }
}

#[test]
fn invalid_limits_do_not_silently_disable_protection() {
    assert!(AimpConfig::from_toml_str(
        r#"
        [[kernel.supervisors]]
        id = "alice"
        token_env = "AIMP_TEST_A"
        limits = { max_concurent = 1 }
    "#
    )
    .is_err());
    for value in ["-1.0", "inf", "nan"] {
        let cfg = config(&format!("monthly_cost_usd = {value}"));
        let err = AuthPolicy::default()
            .with_accounts(&cfg.kernel)
            .err()
            .unwrap();
        assert!(err.contains("monthly_cost_usd"));
    }
}

#[test]
fn parallel_submissions_share_one_limit_and_never_duplicate_dispatches() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let (alice, _) = users(&engine, "max_concurrent = 3");
    let mut rx = worker(&engine, 10);
    let barrier = std::sync::Barrier::new(12);
    std::thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| {
                barrier.wait();
                task(&alice, "parallel");
            });
        }
    });
    let dispatched: std::collections::HashSet<_> = (0..3).map(|_| next(&mut rx)).collect();
    assert_eq!(dispatched.len(), 3);
    assert!(rx.is_empty());
    let row = &alice.account_quotas()[0];
    assert_eq!((row.active, row.queued), (3, 9));
    assert_eq!(row.blocked_by.as_deref(), Some("max_concurrent"));
}

#[test]
fn disabled_and_downgraded_owners_cannot_run_old_tasks_after_recovery() {
    let store = SqliteStateStore::in_memory().unwrap();
    let open =
        || KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
    let engine = open();
    let (alice, bob) = users(&engine, "");
    task(&alice, "removed");
    let mut privileged = graph("code");
    privileged.units[0]
        .acceptance
        .verify_commands
        .push("echo ok".to_string());
    bob.submit_graph(privileged).unwrap();
    let text = task(&bob, "still allowed");
    let recovered = open();
    let mut cfg = config("");
    cfg.kernel.supervisors.remove(0);
    cfg.kernel.supervisors[0].allow_execution = false;
    recovered.attach_runtime_config(cfg, None);
    let mut rx = worker(&recovered, 8);
    assert_eq!(next(&mut rx), text);
    assert!(rx.is_empty());
    let rows = recovered.account_quotas();
    assert_eq!(rows[0].blocked_by.as_deref(), Some("account_disabled"));
    assert_eq!((rows[1].active, rows[1].queued), (1, 1));
}

#[tokio::test]
async fn metered_milestone_roadmap_stops_following_planner_at_monthly_limit() {
    let model = Arc::new(MockLlmProvider::new("roadmap", |_| {
        Ok("invalid JSON".into())
    }));
    let engine = KernelEngine::new(AuditLedger::in_memory(), Some(model.clone()), "mock");
    let (alice, bob) = users(&engine, "monthly_tokens = 1");
    let req = serde_json::from_value(json!({"goal":"multi-stage task"})).unwrap();
    assert!(matches!(
        alice.start_milestone_project(req).await,
        Err(KernelError::QuotaExceeded("monthly_tokens"))
    ));
    assert_eq!(model.calls_for(ModelTier::Strong), 1);
    assert_eq!(alice.cost_summary().total_calls, 1);
    assert_eq!(bob.cost_summary().total_calls, 0);
}

#[test]
fn scoped_dispatch_waits_for_an_authorized_node_and_model_after_disconnect() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let mut cfg = config("");
    cfg.kernel.supervisors[0].access = aimp_proto::WorkerAccess {
        nodes: Some(vec!["trusted".into(), "legacy".into()]),
        models: Some(vec!["approved".into()]),
        tiers: Some(vec![ModelTier::Weak]),
        ..Default::default()
    };
    engine.attach_runtime_config(cfg, None);
    let alice = engine.scoped(accounts().authenticate("test-a").unwrap().supervisor);
    let models = || {
        [(ModelTier::Weak, vec!["approved".to_owned()])]
            .into_iter()
            .collect()
    };
    let wrong = register(&engine, "other", 4, Some(models()));
    let legacy = register(&engine, "legacy", 4, None);
    let mut trusted = register(
        &engine,
        "trusted",
        4,
        Some(
            [(ModelTier::Weak, vec!["forbidden".into()])]
                .into_iter()
                .collect(),
        ),
    );
    let only = alice.list_nodes();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].name, "trusted");
    assert!(only[0]
        .capabilities
        .worker_models
        .as_ref()
        .unwrap()
        .is_empty());
    let pid = task(&alice, "restricted");
    assert!(wrong.is_empty() && legacy.is_empty() && trusted.is_empty());
    engine.update_node_catalog("trusted", models());
    let KernelToNode::DispatchTask {
        scope: Some(scope),
        process_id,
        ..
    } = trusted.try_recv().unwrap()
    else {
        panic!()
    };
    assert_eq!(pid, process_id);
    assert_eq!(scope.user_id, "alice");
    assert!(!scope.allow_execution);
    assert_eq!(engine.mark_node_offline("trusted"), 1);
    assert!(wrong.is_empty() && legacy.is_empty());
    let mut back = register(&engine, "trusted", 4, Some(models()));
    assert_eq!(next(&mut back), pid);
}

#[tokio::test]
async fn access_is_checked_before_persistence_and_before_paid_planning() {
    let model = Arc::new(MockLlmProvider::new("plan", |_| Ok("{}".into())));
    let engine = KernelEngine::new(AuditLedger::in_memory(), Some(model.clone()), "mock");
    let mut cfg = config("");
    cfg.kernel.supervisors[1].access = aimp_proto::WorkerAccess {
        runtimes: Some(vec![RuntimeKind::HostProcess]),
        tiers: Some(vec![ModelTier::Weak]),
        ..Default::default()
    };
    engine.attach_runtime_config(cfg, None);
    let base = server(&engine).await;
    let c = Client::new();
    for (endpoint, body) in [
        (
            "goals/plan-and-run",
            json!({"goal":"code", "workspace_dir":"../alice"}),
        ),
        (
            "swarm/compile-submit",
            json!({"title":"denied", "tasks":[{"id":"one", "description":"test", "runtime_kind":"docker"}]}),
        ),
        (
            "swarm/compile-submit",
            json!({"title":"denied", "tasks":[{"id":"one", "description":"test", "model_tier":"strong"}]}),
        ),
        (
            "swarm/compile-submit",
            json!({"title":"denied", "tasks":[{"id":"one", "description":"test", "worktree_repo":"outside"}]}),
        ),
    ] {
        let response = c
            .post(format!("{base}/api/v1/{endpoint}"))
            .bearer_auth("test-b")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{body}");
    }
    assert!(engine.list_graphs().is_empty());
    assert_eq!(model.calls_for(ModelTier::Strong), 0);
}

#[test]
fn named_nodes_require_distinct_credentials_and_do_not_mix_with_shared_login() {
    let mut cfg = config("");
    cfg.kernel.node_token_env = Some("SHARED".into());
    cfg.kernel
        .node_tokens
        .insert("worker".into(), "PERSONAL".into());
    let err = AuthPolicy::default()
        .with_accounts(&cfg.kernel)
        .err()
        .unwrap();
    assert!(err.contains("choose either"));
    cfg.kernel.node_token_env = None;
    cfg.kernel.node_tokens.clear();
    cfg.kernel.supervisors[0].access.nodes = Some(vec!["worker".into()]);
    let err = AuthPolicy::default()
        .with_accounts(&cfg.kernel)
        .err()
        .unwrap();
    assert!(err.contains("unknown or invalid node"));
}
