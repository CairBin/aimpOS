use crate::{
    build_router_with_rbac, compile_swarm_request, AuthPolicy, KernelEngine, SqliteStateStore,
    SwarmCompileRequest,
};
use aimp_proto::{ActionKind, ModelTier, ProcessState, SupervisionRequest, TaskGraph};
use aimp_supervisor::AuditLedger;
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use uuid::Uuid;

pub(super) fn accounts() -> AuthPolicy {
    let mut policy = AuthPolicy::new(Some("test-admin".into()), Some("test-observer".into()));
    policy.add_supervisor("alice", "test-a", false).unwrap();
    policy.add_supervisor("bob", "test-b", true).unwrap();
    policy
}

pub(super) fn graph(title: &str) -> TaskGraph {
    let draft: SwarmCompileRequest = serde_json::from_value(json!({
        "title":title, "tasks":[{"id":"one", "description":"text only"}]
    }))
    .unwrap();
    compile_swarm_request(draft).unwrap()
}

pub(super) async fn server(engine: &KernelEngine) -> String {
    let app = build_router_with_rbac(engine.clone(), accounts());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

pub(super) async fn get_json(c: &Client, base: &str, path: &str, token: &str) -> Value {
    c.get(format!("{base}/api/v1/{path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn submit(c: &Client, base: &str, token: &str, graph: &TaskGraph) -> Uuid {
    let result: Value = c
        .post(format!("{base}/api/v1/graphs"))
        .bearer_auth(token)
        .json(graph)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    serde_json::from_value(result["processes"][0]["process_id"].clone()).unwrap()
}

#[test]
fn rejects_ambiguous_or_missing_accounts() {
    let mut policy = accounts();
    for (id, token) in [
        ("alice", "new"),
        ("Admin", "new"),
        ("eve", "test-a"),
        ("eve", "test-admin"),
        ("eve", "test-observer"),
        ("a/b", "new"),
    ] {
        assert!(policy.add_supervisor(id, token, false).is_err());
    }
    let config = aimp_model::AimpConfig::from_toml_str(
        r#"
        [[kernel.supervisors]]
        id = "example"
        token_env = "AIMP_MISSING_TEST_ONLY_64C46C"
    "#,
    )
    .unwrap();
    assert!(AuthPolicy::default().with_accounts(&config.kernel).is_err());
}

#[tokio::test]
async fn sessions_are_revocable_and_supervisors_have_no_cluster_access() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let base = server(&engine).await;
    let c = Client::new();
    let response = c
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json!({"password":"test-a"}))
        .send()
        .await
        .unwrap();
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let request = || {
        c.get(format!("{base}/api/v1/auth/whoami"))
            .header("cookie", cookie)
    };
    let who: Value = request().send().await.unwrap().json().await.unwrap();
    assert_eq!(who["role"], "supervisor");
    assert_eq!(who["user_id"], "alice");
    assert_eq!(who["can_write"], true);
    assert_eq!(who["can_execute"], false);
    assert_eq!(
        request()
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for path in [
        "/ws/node",
        "/api/v1/config/runtime",
        "/api/v1/schedules",
        "/api/v1/balances",
        "/api/v1/doctor",
    ] {
        assert_eq!(
            c.get(format!("{base}{path}"))
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    for path in [
        "gc/run",
        "bench/runtime",
        "config/models",
        "notifications/test",
        "schedules",
    ] {
        assert_eq!(
            c.post(format!("{base}/api/v1/{path}"))
                .bearer_auth("test-b")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    c.post(format!("{base}/api/v1/auth/logout"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        request().send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        c.get(format!("{base}/api/v1/graphs?token=test-admin"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn ownership_is_server_assigned_and_survives_restart_and_rotation() {
    let store = SqliteStateStore::in_memory().unwrap();
    let open =
        || KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
    let engine = open();
    let base = server(&engine).await;
    let c = Client::new();
    let mut a = graph("alpha");
    a.owner_id = Some("bob".into());
    let pid = submit(&c, &base, "test-a", &a).await;
    let duplicate = c
        .post(format!("{base}/api/v1/graphs"))
        .bearer_auth("test-b")
        .json(&a)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    submit(&c, &base, "test-b", &graph("beta")).await;
    submit(&c, &base, "test-admin", &graph("legacy")).await;
    let list = get_json(&c, &base, "graphs?limit=1", "test-a").await;
    assert_eq!(list[0]["title"], "alpha");
    assert_eq!(list[0]["owner_id"], "alice");
    assert_eq!(list[0]["processes"][0]["process_id"], pid.to_string());
    assert_eq!(
        get_json(&c, &base, "graphs", "test-observer")
            .await
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let body = "long output ".repeat(90);
    engine.handle_process_update(
        "mock",
        pid,
        ProcessState::Completed,
        None,
        None,
        Some(body.clone()),
        None,
    );
    engine.archive_graph(a.graph_id).unwrap();
    assert_eq!(engine.fetch_process_output(pid).await.unwrap().output, body);
    let recovered = open();
    let mut policy = AuthPolicy::default();
    policy.add_supervisor("alice", "rotated", false).unwrap();
    let alice = recovered.scoped(policy.authenticate("rotated").unwrap().supervisor);
    assert_eq!(alice.list_graphs().len(), 1);
    assert!(alice.list_graphs_filtered(false, None).is_empty());
    assert_eq!(alice.fetch_process_output(pid).await.unwrap().output, body);
    assert_eq!(alice.graph_processes(a.graph_id)[0].process_id, pid);
    assert_eq!(recovered.list_graphs().len(), 3);
}

#[tokio::test]
async fn scope_covers_outputs_downloads_usage_audit_approval_and_log_streams() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let base = server(&engine).await;
    let c = Client::new();
    let a = graph("alpha");
    let b = graph("beta");
    let pa = submit(&c, &base, "test-a", &a).await;
    let pb = submit(&c, &base, "test-b", &b).await;
    let gid = b.graph_id;
    for (id, pid, label, tokens) in [(a.graph_id, pa, "alpha", 10), (gid, pb, "beta", 20)] {
        engine.record_model_usage(
            Some(id),
            Some("one".into()),
            "mock".into(),
            "mock".into(),
            ModelTier::Weak,
            tokens,
            1,
            1,
        );
        engine.push_log(Some(pid), None, "test", label);
        engine.handle_process_update(
            "mock",
            pid,
            ProcessState::Completed,
            None,
            None,
            Some(format!("<html><body>{label}</body></html>")),
            None,
        );
    }
    let overview = get_json(&c, &base, "overview", "test-a").await;
    assert_eq!(overview["graphs_total"], 1);
    assert_eq!(overview["processes_total"], 1);
    assert_eq!(overview["total_tokens"], 11);
    assert_eq!(
        get_json(&c, &base, "costs", "test-a").await["total_calls"],
        1
    );
    for path in ["graphs", "logs", "audit", "assets"] {
        let rows = get_json(&c, &base, path, "test-a").await;
        assert!(!rows.as_array().unwrap().is_empty());
        assert!(!rows.to_string().contains("beta"));
    }
    for path in [
        format!("graphs/{gid}/processes"),
        format!("graphs/{gid}/deliverables"),
        format!("graphs/{gid}/bundle.zip"),
        format!("deliverables/{gid}/INDEX.md"),
        format!("processes/{pb}/output"),
        format!("processes/{pb}/files"),
        format!("processes/{pb}/files/raw?path=output.md"),
        format!("processes/{pb}/bundle.zip"),
    ] {
        let resp = c
            .get(format!("{base}/api/v1/{path}"))
            .bearer_auth("test-a")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let raw = c
        .get(format!(
            "{base}/api/v1/processes/{pa}/files/raw?path=preview.html"
        ))
        .bearer_auth("test-a")
        .send()
        .await
        .unwrap();
    assert!(raw.status().is_success());
    assert!(raw.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    for path in [
        format!("graphs/{gid}/archive"),
        format!("graphs/{gid}/follow-up"),
        format!("processes/{pb}/kill"),
        format!("processes/{pb}/resume"),
        "assets/diff".into(),
    ] {
        let resp = c
            .post(format!("{base}/api/v1/{path}"))
            .bearer_auth("test-a")
            .json(&json!({"instruction":"next","left_process_id":pa,"right_process_id":pb}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let pending = graph("approval");
    let pending_pid = submit(&c, &base, "test-b", &pending).await;
    let request_id = Uuid::new_v4();
    engine
        .handle_supervision_ask(
            "mock",
            SupervisionRequest {
                request_id,
                graph_id: pending.graph_id,
                process_id: pending_pid,
                task_id: "one".into(),
                worker_model: "test".into(),
                active_tier: ModelTier::Weak,
                action_kind: ActionKind::ShellCommand,
                payload: "deploy".into(),
                target_paths: vec![],
                diff_preview: None,
                tokens_used: 0,
                elapsed_secs: 0,
            },
        )
        .await;
    assert_eq!(get_json(&c, &base, "approvals", "test-a").await, json!([]));
    for (token, status) in [
        ("test-a", StatusCode::NOT_FOUND),
        ("test-b", StatusCode::OK),
    ] {
        let resp = c
            .post(format!("{base}/api/v1/approvals/{request_id}/decide"))
            .bearer_auth(token)
            .json(&json!({"decision":"approve","reason":"reviewed"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), status);
    }
    let mut request = format!("{}/ws/logs", base.replace("http://", "ws://"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-a".parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    engine.push_log(Some(pb), None, "test", "beta-live");
    engine.push_log(Some(pa), None, "test", "alpha-live");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let text = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(!text.contains("beta"));
            if text.contains("alpha-live") {
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn supervisor_submissions_and_bulk_resume_stay_in_scope() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let base = server(&engine).await;
    let c = Client::new();
    let swarm =
        json!({"title":"shell","tasks":[{"id":"sh","description":"test","command":"echo ok"}]});
    let post = |path: &str, token: &str, body: Value| {
        c.post(format!("{base}/api/v1/{path}"))
            .bearer_auth(token)
            .json(&body)
            .send()
    };
    assert_eq!(
        post("swarm/compile-submit", "test-a", swarm.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post("swarm/compile-submit", "test-b", swarm)
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(
            "goals/plan-and-run",
            "test-a",
            json!({"goal":"run", "workspace_dir":"."})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    let a = graph("alpha");
    let b = graph("beta");
    let pa = submit(&c, &base, "test-a", &a).await;
    let pb = submit(&c, &base, "test-b", &b).await;
    for pid in [pa, pb] {
        engine.handle_process_update(
            "mock",
            pid,
            ProcessState::PausedQuota,
            None,
            None,
            None,
            None,
        );
    }
    let result: Value = post("quota/resume-all", "test-a", json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["resumed_process_ids"], json!([pa]));
    assert_eq!(
        engine.graph_processes(b.graph_id)[0].state,
        ProcessState::PausedQuota
    );
    let path = format!("graphs/{}/follow-up", a.graph_id);
    assert_eq!(
        post(&path, "test-a", json!({"instruction":"next"}))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post("milestones/start", "test-a", json!({"goal":"test"}))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(get_json(&c, &base, "milestones", "test-b").await, json!([]));
    assert_eq!(
        get_json(&c, &base, "graphs", "test-a")
            .await
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn concurrent_model_events_are_counted_once() {
    let ledger = AuditLedger::in_memory();
    let concurrent = ledger.clone();
    let model = aimp_model::MockLlmProvider::new("mock", move |_| {
        // A different worker records usage while the reviewer awaits its own response.
        concurrent
            .append(
                Some(Uuid::new_v4()),
                Some("other".into()),
                "worker",
                aimp_proto::AuditEvent::ModelInvoked {
                    provider: "other".into(),
                    model: "other".into(),
                    tier: ModelTier::Weak,
                    prompt_tokens: 77,
                    completion_tokens: 4,
                    latency_ms: 2,
                },
            )
            .unwrap();
        Ok(r#"{"decision":"approve","reason":"ok"}"#.into())
    });
    let engine = KernelEngine::new(ledger, Some(std::sync::Arc::new(model)), "mock");
    let a = graph("review");
    let graph_id = a.graph_id;
    let pid = engine.submit_graph(a).unwrap()[0].process_id;
    engine
        .handle_supervision_ask(
            "mock",
            SupervisionRequest {
                request_id: Uuid::new_v4(),
                graph_id,
                process_id: pid,
                task_id: "one".into(),
                worker_model: "test".into(),
                active_tier: ModelTier::Weak,
                action_kind: ActionKind::ModelProposal,
                payload: "review".into(),
                target_paths: vec![],
                diff_preview: None,
                tokens_used: 0,
                elapsed_secs: 0,
            },
        )
        .await;
    let costs = engine.cost_summary();
    assert_eq!(costs.total_calls, 1);
    assert_eq!(costs.by_model[0].model, "mock");
}

#[test]
fn legacy_directories_are_only_visible_to_the_original_full_id() {
    let tmp = tempfile::tempdir().unwrap();
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let legacy = tmp.path().join("00000000_project");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(
        legacy.join("INDEX.md"),
        format!("# project\n\n- Graph ID: `{a}`\n"),
    )
    .unwrap();
    let resolve = |id| crate::artifacts::graph_deliverable_dir(tmp.path(), id, "project");
    assert_eq!(resolve(a), legacy);
    assert_ne!(resolve(b), legacy);
}
