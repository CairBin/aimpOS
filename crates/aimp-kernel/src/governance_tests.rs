use crate::auth::Supervisor;
use crate::{
    build_router_with_rbac, AuthPolicy, KernelEngine, LocalObjectStore, SqliteStateStore,
};
use aimp_model::{ProviderKind, SupervisorAccount, SupervisorLimits};
use aimp_proto::{
    KernelToNode, ModelCatalog, ModelTier, NodeCapabilities, NodeMetrics, ProcessState,
    RuntimeKind, RuntimeSpec, TaskGraph, TaskUnit, WorkerKind,
};
use aimp_supervisor::AuditLedger;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use uuid::Uuid;

fn as_user(engine: &KernelEngine, id: &str) -> KernelEngine {
    engine.scoped(Some(Supervisor {
        id: id.into(),
        allow_execution: false,
    }))
}

async fn serve(engine: &KernelEngine, policy: AuthPolicy) -> String {
    let app = build_router_with_rbac(engine.clone(), policy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/api/v1")
}

fn mock_task(id: &str) -> TaskUnit {
    TaskUnit {
        id: id.into(),
        name: format!("Task {id}"),
        description: "governance test unit".into(),
        worker: WorkerKind::LlmApi {
            system_prompt: String::new(),
            prompt: "hello".into(),
        },
        runtime: RuntimeSpec::Mock,
        model_tier: ModelTier::Weak,
        allow_escalation: false,
        depends_on: vec![],
        required_labels: BTreeMap::new(),
        resource_claims: vec![],
        git_worktree: None,
        budget: Default::default(),
        acceptance: Default::default(),
    }
}

fn mock_graph(owner: Option<&str>, task_ids: &[&str]) -> TaskGraph {
    let mut g = TaskGraph::new(
        "governance-test",
        task_ids.iter().map(|id| mock_task(id)).collect(),
    );
    g.owner_id = owner.map(ToOwned::to_owned);
    g
}

fn register_mock_node(
    engine: &KernelEngine,
    name: &str,
    max_processes: u32,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut models: ModelCatalog = BTreeMap::new();
    models.insert(ModelTier::Weak, vec!["mock-weak".into()]);
    engine.register_node(
        format!("node-{name}"),
        name.into(),
        NodeCapabilities {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 4,
            memory_mb: 8192,
            gpu_count: 0,
            runtimes: vec![RuntimeKind::Mock, RuntimeKind::HostProcess],
            labels: BTreeMap::new(),
            worker_models: Some(models),
            supports_worker_limits: true,
            supports_workspace_sync: false,
        },
        NodeMetrics {
            cpu_usage_pct: 5.0,
            free_memory_mb: 7000,
            gpu_usage_pct: None,
            active_processes: 0,
            max_processes,
        },
        tx,
    );
    rx
}

#[tokio::test]
async fn permission_groups_create_batch_apply_persist_and_delete() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine =
        KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
    let policy = AuthPolicy::new(Some("admin-secret".into()), Some("ro-secret".into()));
    let base = serve(&engine, policy).await;
    let http = Client::new();

    // 1. Load directory and create alice + bob
    let dir: Value = http
        .get(format!("{base}/admin/accounts"))
        .bearer_auth("admin-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut rev = dir["revision"].as_str().unwrap().to_owned();

    for uid in ["alice", "bob"] {
        let resp: Value = http
            .post(format!("{base}/admin/accounts"))
            .bearer_auth("admin-secret")
            .json(&json!({
                "action": "create",
                "revision": rev,
                "id": uid,
                "grant": {
                    "enabled": true,
                    "allow_execution": false,
                    "access": {},
                    "limits": {}
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        rev = resp["revision"].as_str().unwrap().to_owned();
    }

    // 2. Create permission group `core-team`
    let grp_resp: Value = http
        .post(format!("{base}/admin/groups"))
        .bearer_auth("admin-secret")
        .json(&json!({
            "action": "create",
            "revision": rev,
            "id": "core-team",
            "name": "核心研发组",
            "description": "高优先级 + 1 槽位预留 + 2KB 存储上限",
            "template": {
                "allow_execution": true,
                "access": {},
                "limits": {
                    "max_concurrent": 3,
                    "priority": 60,
                    "reserved_slots": 1,
                    "max_storage_bytes": 2048
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    rev = grp_resp["revision"].as_str().unwrap().to_owned();
    assert_eq!(grp_resp["groups"].as_array().unwrap().len(), 1);

    // 3. Batch-apply group template to alice and bob
    let apply_resp: Value = http
        .post(format!("{base}/admin/groups"))
        .bearer_auth("admin-secret")
        .json(&json!({
            "action": "apply",
            "revision": rev,
            "id": "core-team",
            "user_ids": ["alice", "bob"],
            "assign_group": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    rev = apply_resp["revision"].as_str().unwrap().to_owned();
    assert_eq!(apply_resp["affected_users"].as_array().unwrap().len(), 2);

    let quotas = engine.account_quotas();
    for uid in ["alice", "bob"] {
        let q = quotas.iter().find(|q| q.user_id == uid).unwrap();
        assert_eq!(q.group_id.as_deref(), Some("core-team"));
        assert_eq!(q.priority, 60);
        assert_eq!(q.reserved_slots, 1);
        assert_eq!(q.storage_limit_bytes, Some(2048));
        assert!(q.can_execute);
    }

    // 4. Update group with sync_members = true -> pushes priority 90 to both members
    let upd_resp: Value = http
        .post(format!("{base}/admin/groups"))
        .bearer_auth("admin-secret")
        .json(&json!({
            "action": "update",
            "revision": rev,
            "id": "core-team",
            "name": "核心研发组 v2",
            "description": "提权",
            "sync_members": true,
            "template": {
                "allow_execution": true,
                "access": {},
                "limits": {
                    "max_concurrent": 4,
                    "priority": 90,
                    "reserved_slots": 1,
                    "max_storage_bytes": 4096
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    rev = upd_resp["revision"].as_str().unwrap().to_owned();
    assert!(engine.account_quotas().iter().all(|q| q.priority == 90));

    // 5. Verify SQLite persistence across policy restart
    let restarted_engine =
        KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
    let restarted_policy = AuthPolicy::new(Some("admin-secret".into()), None);
    let _ = build_router_with_rbac(restarted_engine.clone(), restarted_policy);
    assert_eq!(restarted_engine.account_quotas().len(), 2);
    assert!(restarted_engine
        .account_quotas()
        .iter()
        .all(|q| q.group_id.as_deref() == Some("core-team") && q.priority == 90));

    // 6. Batch disable bob, then delete group (detaches group_id without breaking grant)
    let dis_resp: Value = http
        .post(format!("{base}/admin/groups"))
        .bearer_auth("admin-secret")
        .json(&json!({
            "action": "batch_status",
            "revision": rev,
            "user_ids": ["bob"],
            "enabled": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    rev = dis_resp["revision"].as_str().unwrap().to_owned();
    assert!(
        !engine
            .account_quotas()
            .iter()
            .find(|q| q.user_id == "bob")
            .unwrap()
            .enabled
    );

    let del_resp = http
        .post(format!("{base}/admin/groups"))
        .bearer_auth("admin-secret")
        .json(&json!({
            "action": "delete",
            "revision": rev,
            "id": "core-team"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(engine
        .account_quotas()
        .iter()
        .all(|q| q.group_id.is_none() && q.priority == 90));
}

#[tokio::test]
async fn priority_scheduling_and_slot_reservation_protects_vip_compute() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    engine.set_accounts(&[
        SupervisorAccount {
            id: "low".into(),
            token_env: String::new(),
            allow_execution: false,
            group_id: None,
            limits: SupervisorLimits {
                priority: -10,
                ..Default::default()
            },
            access: Default::default(),
        },
        SupervisorAccount {
            id: "vip".into(),
            token_env: String::new(),
            allow_execution: false,
            group_id: None,
            limits: SupervisorLimits {
                priority: 80,
                reserved_slots: Some(1),
                ..Default::default()
            },
            access: Default::default(),
        },
    ]);

    // 2-slot node: vip reserves 1 slot, so `low` may only consume 1 surplus slot.
    let mut rx = register_mock_node(&engine, "pool-1", 2);
    let low_graph = mock_graph(Some("low"), &["l1", "l2"]);
    as_user(&engine, "low").submit_graph(low_graph).unwrap();

    // Expect exactly 1 dispatch for `low`, and the 2nd task stays Pending protecting vip's reserved slot.
    let first = rx.try_recv().expect("low should get 1 surplus slot");
    assert!(matches!(first, KernelToNode::DispatchTask { .. }));
    assert!(
        rx.try_recv().is_err(),
        "low must NOT steal vip's reserved slot!"
    );

    // Now `vip` submits a task: it must dispatch IMMEDIATELY into its reserved slot!
    let vip_graph = mock_graph(Some("vip"), &["v1"]);
    as_user(&engine, "vip").submit_graph(vip_graph).unwrap();
    let second = rx
        .try_recv()
        .expect("vip must immediately claim its reserved slot");
    match second {
        KernelToNode::DispatchTask { task, .. } => assert_eq!(task.id, "v1"),
        other => panic!("unexpected message: {other:?}"),
    }

    // Priority ordering test on a fresh 1-slot engine where both queue before node joins.
    let engine2 = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    engine2.set_accounts(&[
        SupervisorAccount {
            id: "aaa-low".into(),
            token_env: String::new(),
            allow_execution: false,
            group_id: None,
            limits: SupervisorLimits {
                priority: -5,
                ..Default::default()
            },
            access: Default::default(),
        },
        SupervisorAccount {
            id: "zzz-high".into(),
            token_env: String::new(),
            allow_execution: false,
            group_id: None,
            limits: SupervisorLimits {
                priority: 50,
                ..Default::default()
            },
            access: Default::default(),
        },
    ]);
    as_user(&engine2, "aaa-low")
        .submit_graph(mock_graph(Some("aaa-low"), &["low-first"]))
        .unwrap();
    as_user(&engine2, "zzz-high")
        .submit_graph(mock_graph(Some("zzz-high"), &["high-second"]))
        .unwrap();
    let mut rx2 = register_mock_node(&engine2, "single-slot", 1);
    let dispatched = rx2.try_recv().expect("high-priority task should dispatch");
    match dispatched {
        KernelToNode::DispatchTask { task, .. } => {
            assert_eq!(
                task.id, "high-second",
                "higher priority user must dispatch ahead of alphabetically earlier lower-priority user"
            );
        }
        other => panic!("unexpected message: {other:?}"),
    }
}

#[tokio::test]
async fn isolated_user_storage_namespace_quota_enforcement_and_purge() {
    let tmp = tempfile::tempdir().unwrap();
    let obj_store = Arc::new(LocalObjectStore::new(tmp.path()));
    let store = SqliteStateStore::in_memory().unwrap();
    let engine =
        KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_object_store(obj_store.clone(), 64);
    engine.set_accounts(&[SupervisorAccount {
        id: "alice".into(),
        token_env: String::new(),
        allow_execution: false,
        group_id: None,
        limits: SupervisorLimits {
            max_storage_bytes: Some(1000),
            ..Default::default()
        },
        access: Default::default(),
    }]);

    let mut rx = register_mock_node(&engine, "n1", 4);

    // 1. Complete a 600-byte task for alice -> offloaded under users/alice/deliverables/...
    let g1 = mock_graph(Some("alice"), &["t1"]);
    let g1_id = g1.graph_id;
    as_user(&engine, "alice").submit_graph(g1).unwrap();
    let pid1 = match rx.try_recv().unwrap() {
        KernelToNode::DispatchTask { process_id, .. } => process_id,
        other => panic!("unexpected: {other:?}"),
    };
    let body1 = "A".repeat(600);
    engine
        .handle_process_update_full(
            "node-n1",
            pid1,
            ProcessState::Completed,
            None,
            None,
            Some(body1),
            None,
            None,
            None,
            vec![],
        )
        .await;

    let p1 = engine.graph_processes(g1_id).pop().unwrap();
    let uri1 = p1.artifact_uri.expect("deliverable should offload to object store");
    assert!(
        uri1.starts_with("local://users/alice/deliverables/"),
        "expected user-isolated namespace, got {uri1}"
    );
    let storage_rows = engine.list_user_storage();
    let alice_st = storage_rows.iter().find(|r| r.user_id == "alice").unwrap();
    assert_eq!(alice_st.deliverable_bytes, 600);
    assert_eq!(alice_st.total_bytes, 600);
    assert_eq!(alice_st.limit_bytes, Some(1000));
    assert!(!alice_st.blocked);

    // 2. Complete a 700-byte task -> 600 + 700 > 1000 triggers write-time storage quota block + audit!
    let g2 = mock_graph(Some("alice"), &["t2"]);
    let g2_id = g2.graph_id;
    as_user(&engine, "alice").submit_graph(g2).unwrap();
    let pid2 = match rx.try_recv().unwrap() {
        KernelToNode::DispatchTask { process_id, .. } => process_id,
        other => panic!("unexpected: {other:?}"),
    };
    let body2 = "B".repeat(700);
    engine
        .handle_process_update_full(
            "node-n1",
            pid2,
            ProcessState::Completed,
            None,
            None,
            Some(body2),
            None,
            None,
            None,
            vec![],
        )
        .await;

    let p2 = engine.graph_processes(g2_id).pop().unwrap();
    assert!(
        p2.artifact_uri.is_none(),
        "second deliverable exceeding NAS quota must NOT be written to object store"
    );
    let storage_events = engine.filtered_audit(&crate::AuditFilter {
        category: Some("storage".into()),
        ..Default::default()
    });
    assert!(storage_events
        .iter()
        .any(|r| r.event.kind_name() == "storage_quota_exceeded"));

    // 3. Purge alice's NAS storage -> deletes files, reclaims 600 bytes, records UserStoragePurged
    let report = engine
        .purge_user_storage("alice", "all", "admin")
        .await
        .unwrap();
    assert_eq!(report.deleted_objects, 1);
    assert_eq!(report.reclaimed_bytes, 600);
    assert_eq!(report.remaining_bytes, 0);

    let storage_events_after = engine.filtered_audit(&crate::AuditFilter {
        category: Some("storage".into()),
        user_id: Some("alice".into()),
        ..Default::default()
    });
    assert!(storage_events_after
        .iter()
        .any(|r| r.event.kind_name() == "user_storage_purged"));
}

#[tokio::test]
async fn audit_center_filters_categories_and_aggregates_resource_consumption() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine =
        KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_accounts(&[SupervisorAccount {
        id: "alice".into(),
        token_env: String::new(),
        allow_execution: false,
        group_id: Some("research".into()),
        limits: SupervisorLimits {
            priority: 40,
            reserved_slots: Some(1),
            max_storage_bytes: Some(1024 * 1024),
            ..Default::default()
        },
        access: Default::default(),
    }]);

    // Trigger ConfigChanged audit event
    engine
        .hot_update_model_tier(crate::ModelTierHotUpdateRequest {
            tier: "weak".into(),
            provider: ProviderKind::Mock,
            model: "mock-fast".into(),
            base_url: None,
            api_key: None,
            max_rpm: Some(100),
            fallbacks: None,
            persist_to_toml: false,
        })
        .unwrap();

    // Record usage scoped to alice
    as_user(&engine, "alice").record_model_usage(
        None,
        Some("t1".into()),
        "openai_compat".to_string(),
        "deepseek-chat".to_string(),
        ModelTier::Weak,
        1200,
        300,
        450,
    );
    // Also persist a direct UsageRecord owned by alice via SQLite-backed helper
    let _ = engine.audit().append(
        None,
        None,
        "admin",
        aimp_proto::AuditEvent::SupervisorAccountChanged {
            user_id: "alice".into(),
            action: "update".into(),
            enabled: true,
            revision: Uuid::new_v4(),
            changes: None,
        },
    );
    let _ = engine.audit().append(
        None,
        None,
        "admin",
        aimp_proto::AuditEvent::NodePolicyChanged {
            name: "win-main".into(),
            action: "set_mode".into(),
            mode: "maintenance".into(),
            revision: Uuid::new_v4(),
        },
    );

    let policy = AuthPolicy::new(Some("admin-secret".into()), Some("ro-secret".into()));
    let base = serve(&engine, policy).await;
    let http = Client::new();

    let perm_events: Vec<Value> = http
        .get(format!("{base}/audit?category=permissions"))
        .bearer_auth("ro-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(perm_events.len() >= 2);
    assert!(perm_events
        .iter()
        .any(|e| e["event"]["kind"] == "config_changed"));
    assert!(perm_events
        .iter()
        .any(|e| e["event"]["kind"] == "supervisor_account_changed"));

    let node_events: Vec<Value> = http
        .get(format!("{base}/audit?category=nodes"))
        .bearer_auth("ro-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(node_events.len(), 1);
    assert_eq!(node_events[0]["event"]["name"], "win-main");

    let summary: Value = http
        .get(format!("{base}/audit/summary"))
        .bearer_auth("ro-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(summary["audit_verified"], true);
    assert!(summary["counts"]["permissions"].as_u64().unwrap() >= 2);
    assert_eq!(summary["counts"]["nodes"], 1);
    let rows = summary["resource_consumption"].as_array().unwrap();
    let alice = rows.iter().find(|r| r["user_id"] == "alice").unwrap();
    assert_eq!(alice["group_id"], "research");
    assert_eq!(alice["priority"], 40);
    assert_eq!(alice["reserved_slots"], 1);
    assert_eq!(alice["storage_limit_bytes"], 1024 * 1024);
    assert_eq!(alice["total_tokens"], 1500);
    assert_eq!(alice["model_calls"], 1);
}

#[tokio::test]
async fn split_web_and_ws_ports_isolate_routes_and_share_auth() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    let policy = AuthPolicy::new(Some("split-admin".into()), Some("split-ro".into()));
    let (web_app, ws_app) =
        crate::try_build_split_routers_with_rbac(engine.clone(), policy).unwrap();

    let web_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web_addr = web_listener.local_addr().unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    engine.set_runtime_endpoint_info(web_addr.to_string(), true);
    engine.set_runtime_ws_endpoint(Some(ws_addr.to_string()));

    tokio::spawn(async move { axum::serve(web_listener, web_app).await.unwrap() });
    tokio::spawn(async move { axum::serve(ws_listener, ws_app).await.unwrap() });

    let http = Client::new();

    // 1. Web port reports separated WS port in /api/v1/auth/status and /api/v1/nodes/join-command
    let status: Value = http
        .get(format!("http://{web_addr}/api/v1/auth/status"))
        .bearer_auth("split-admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["ws_separated"], true);
    assert_eq!(status["ws_port"], ws_addr.port());

    let join: Value = http
        .get(format!("http://{web_addr}/api/v1/nodes/join-command"))
        .bearer_auth("split-admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(join["kernel_ws_url"]
        .as_str()
        .unwrap()
        .ends_with(&format!(":{}/ws/node", ws_addr.port())));

    // 2. Web port does NOT serve /ws/node or /ws/logs (404), while WS port does NOT serve /api/v1/overview (404)
    let web_ws_resp = http
        .get(format!("http://{web_addr}/ws/logs"))
        .bearer_auth("split-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(web_ws_resp.status(), StatusCode::NOT_FOUND);

    let ws_api_resp = http
        .get(format!("http://{ws_addr}/api/v1/overview"))
        .bearer_auth("split-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(ws_api_resp.status(), StatusCode::NOT_FOUND);

    // 3. Dedicated WS port accepts authenticated WebSocket on /ws/logs using the shared AuthPolicy
    let mut req = format!("ws://{ws_addr}/ws/logs")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Authorization", HeaderValue::from_static("Bearer split-ro"));
    let (_socket, resp) = tokio_tungstenite::connect_async(req)
        .await
        .expect("dedicated WS port must accept authenticated /ws/logs connection");
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);

    // 4. Unauthenticated connection on dedicated WS port is rejected with 401
    let bad_req = format!("ws://{ws_addr}/ws/logs")
        .into_client_request()
        .unwrap();
    let err = tokio_tungstenite::connect_async(bad_req)
        .await
        .expect_err("unauthenticated WS connection must be rejected");
    assert!(err.to_string().contains("401"));
}

fn lab_account(id: &str) -> SupervisorAccount {
    SupervisorAccount {
        id: id.into(),
        token_env: String::new(),
        allow_execution: false,
        group_id: None,
        access: Default::default(),
        limits: Default::default(),
    }
}

#[tokio::test]
async fn inaccessible_workers_do_not_satisfy_reservations_and_flexible_work_uses_spare_worker() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let mut vip = lab_account("vip");
    vip.access.nodes = Some(vec!["one".into()]);
    vip.limits.reserved_slots = Some(1);
    let mut low = lab_account("low");
    low.access.nodes = vip.access.nodes.clone();
    engine.set_accounts(&[vip, low, lab_account("flex")]);
    let mut one = register_mock_node(&engine, "one", 1);
    let mut two = register_mock_node(&engine, "two", 1);
    for user in ["low", "flex", "vip"] {
        as_user(&engine, user)
            .submit_graph(mock_graph(Some(user), &[user]))
            .unwrap();
    }
    assert!(matches!(one.try_recv(), Ok(KernelToNode::DispatchTask {task,..}) if task.id == "vip"));
    assert!(
        matches!(two.try_recv(), Ok(KernelToNode::DispatchTask {task,..}) if task.id == "flex")
    );
}

struct DelayedStore {
    local: LocalObjectStore,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
    fail_delete: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::ObjectStore for DelayedStore {
    fn backend_label(&self) -> String {
        self.local.backend_label()
    }
    fn uri_for(&self, key: &str) -> String {
        self.local.uri_for(key)
    }
    fn key_from_uri(&self, uri: &str) -> Option<String> {
        self.local.key_from_uri(uri)
    }
    fn public_url_for(&self, _: &str) -> Option<String> {
        None
    }
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, crate::ObjectStoreError> {
        self.local.get_object(key).await
    }
    async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        kind: &str,
    ) -> Result<String, crate::ObjectStoreError> {
        self.entered.notify_one();
        self.resume.notified().await;
        self.local.put_object(key, bytes, kind).await
    }
    async fn delete_object(&self, key: &str) -> Result<(), crate::ObjectStoreError> {
        if self.fail_delete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::ObjectStoreError::RemoteStatus {
                status: 503,
                body: "offline".into(),
            });
        }
        self.local.delete_object(key).await
    }
    async fn list_objects(
        &self,
        prefix: &str,
    ) -> Result<Vec<crate::object_store::StoredObjectInfo>, crate::ObjectStoreError> {
        self.local.list_objects(prefix).await
    }
}

#[tokio::test]
async fn pending_upload_holds_quota_and_failed_delete_survives_restart_for_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let objects = Arc::new(DelayedStore {
        local: LocalObjectStore::new(tmp.path()),
        entered: Default::default(),
        resume: Default::default(),
        fail_delete: true.into(),
    });
    let db = SqliteStateStore::in_memory().unwrap();
    let mut account = lab_account("alice");
    account.limits.max_storage_bytes = Some(1000);
    let open = || {
        let engine =
            KernelEngine::from_store(db.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
        engine.set_object_store(objects.clone(), 64);
        engine.set_accounts(std::slice::from_ref(&account));
        engine
    };
    let engine = open();
    let mut rx = register_mock_node(&engine, "n1", 2);
    let graph = mock_graph(Some("alice"), &["a", "b"]);
    let gid = graph.graph_id;
    as_user(&engine, "alice").submit_graph(graph).unwrap();
    let mut complete = || {
        let KernelToNode::DispatchTask { process_id, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        let e = engine.clone();
        tokio::spawn(async move {
            e.handle_process_update_full(
                "node-n1",
                process_id,
                ProcessState::Completed,
                None,
                None,
                Some("x".repeat(600)),
                None,
                None,
                None,
                vec![],
            )
            .await;
        })
    };
    let first = complete();
    let timeout = std::time::Duration::from_secs(3);
    tokio::time::timeout(timeout, objects.entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(timeout, complete())
        .await
        .expect("second PUT should be refused before I/O")
        .unwrap();
    objects.resume.notify_one();
    first.await.unwrap();
    assert_eq!(engine.account_quotas()[0].storage_used_bytes, 600);
    let report = engine
        .purge_user_storage("alice", "all", "admin")
        .await
        .unwrap();
    assert_eq!(
        (
            report.failed_objects,
            report.deleted_objects,
            report.reclaimed_bytes,
            report.remaining_bytes
        ),
        (1, 0, 0, 600)
    );
    assert!(matches!(
        engine.audit().records().last().unwrap().event,
        aimp_proto::AuditEvent::UserStoragePurged {
            failed_objects: Some(1),
            reclaimed_bytes: 0,
            ..
        }
    ));
    let reopened = open();
    assert_eq!(
        reopened
            .graph_processes(gid)
            .iter()
            .filter(|p| p.artifact_uri.is_some())
            .count(),
        1
    );
    assert!(as_user(&reopened, "_system")
        .purge_user_storage("_system", "all", "_system")
        .await
        .is_err());
    objects
        .fail_delete
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let retry = reopened
        .purge_user_storage("alice", "all", "admin")
        .await
        .unwrap();
    assert_eq!(
        (
            retry.failed_objects,
            retry.deleted_objects,
            retry.reclaimed_bytes,
            retry.remaining_bytes
        ),
        (0, 1, 600, 0)
    );
    assert_eq!(open().account_quotas()[0].storage_used_bytes, 0);
}

#[test]
fn durable_audit_replays_once_after_interrupted_ack() {
    let db = SqliteStateStore::in_memory().unwrap();
    let event = aimp_proto::AuditEvent::SupervisorAccountChanged {
        user_id: "alice".into(),
        action: "update".into(),
        enabled: true,
        revision: Uuid::new_v4(),
        changes: None,
    };
    db.save_governance(
        &[
            ("supervisor_directory_v1", "{}"),
            ("supervisor_groups_v1", "{}"),
        ],
        &[],
        "admin",
        &event,
    )
    .unwrap();
    let ledger = AuditLedger::in_memory();
    db.flush_governance(&ledger).unwrap();
    // Simulate a crash between the journal append and acknowledgement.
    db.save_governance(&[], &[], "admin", &event).unwrap();
    db.flush_governance(&ledger).unwrap();
    assert_eq!(ledger.records().len(), 1);
    assert!(AuditLedger::verify_records(&ledger.records()).is_ok());
}

#[tokio::test]
async fn encoded_html_and_zip_bytes_are_billed_and_reclaimed() {
    let tmp = tempfile::tempdir().unwrap();
    let e = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    e.set_object_store(Arc::new(LocalObjectStore::new(tmp.path())), 64);
    e.set_accounts(&[lab_account("alice")]);
    let mut rx = register_mock_node(&e, "n1", 1);
    let g = mock_graph(Some("alice"), &["page"]);
    let gid = g.graph_id;
    as_user(&e, "alice").submit_graph(g).unwrap();
    let KernelToNode::DispatchTask { process_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    let file = aimp_proto::ArtifactFilePayload {
        path: "hello.txt".into(),
        content_base64: aimp_proto::encode_base64(b"hello"),
        content_type: "text/plain".into(),
        size_bytes: 5,
        sha256: String::new(),
        is_binary: false,
    };
    let body = format!(
        "<!DOCTYPE html><html><body>{}</body></html>",
        "a".repeat(200)
    );
    e.handle_process_update_full(
        "node-n1",
        process_id,
        ProcessState::Completed,
        None,
        None,
        Some(body),
        None,
        None,
        None,
        vec![file],
    )
    .await;
    let p = e.graph_processes(gid).remove(0);
    assert!(p.artifact_bundle_bytes > 0 && p.html_artifact_bytes > 0);
    let mut actual = 0;
    for uri in [
        p.artifact_uri,
        p.html_artifact_uri,
        p.artifact_bundle_uri,
        p.artifact_files[0].uri.clone(),
    ] {
        let key = e.object_store().key_from_uri(&uri.unwrap()).unwrap();
        actual += std::fs::metadata(tmp.path().join(key)).unwrap().len();
    }
    assert_eq!(e.account_quotas()[0].storage_used_bytes, actual);
    let report = e
        .purge_user_storage("alice", "deliverables", "admin")
        .await
        .unwrap();
    assert_eq!(
        (
            report.deleted_objects,
            report.reclaimed_bytes,
            report.remaining_bytes
        ),
        (4, actual, 0)
    );
}

#[test]
fn audit_file_outage_is_visible_and_recoverable() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("audit.jsonl");
    let ledger = AuditLedger::open_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let db = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(db.clone(), ledger, None, "mock").unwrap();
    let event = aimp_proto::AuditEvent::NodePolicyChanged {
        name: "n".into(),
        action: "set_mode".into(),
        mode: "active".into(),
        revision: Uuid::new_v4(),
    };
    db.save_governance(&[], &[], "admin", &event).unwrap();
    assert!(engine.audit_center_summary().audit_pending);
    std::fs::remove_dir(&path).unwrap();
    assert!(!engine.audit_center_summary().audit_pending);
    assert_eq!(AuditLedger::verify_file(&path).unwrap().len(), 1);
}

#[tokio::test]
async fn migration_while_uploading_cannot_publish_or_overwrite_the_retry() {
    use crate::ObjectStore;
    let tmp = tempfile::tempdir().unwrap();
    let slow = Arc::new(DelayedStore {
        local: LocalObjectStore::new(tmp.path()),
        entered: Default::default(),
        resume: Default::default(),
        fail_delete: false.into(),
    });
    let engine = KernelEngine::from_store(
        SqliteStateStore::in_memory().unwrap(),
        AuditLedger::in_memory(),
        None,
        "mock",
    )
    .unwrap();
    engine.set_accounts(&[lab_account("alice")]);
    engine.set_object_store(slow.clone(), 64);
    let mut first = register_mock_node(&engine, "first", 1);
    let graph = mock_graph(Some("alice"), &["upload"]);
    let gid = graph.graph_id;
    as_user(&engine, "alice").submit_graph(graph).unwrap();
    let KernelToNode::DispatchTask { process_id, .. } = first.try_recv().unwrap() else {
        panic!()
    };
    let old = engine.clone();
    let pending = tokio::spawn(async move {
        old.handle_process_update_full(
            "node-first",
            process_id,
            ProcessState::Completed,
            None,
            None,
            Some("a".repeat(200)),
            None,
            None,
            None,
            vec![],
        )
        .await;
    });
    let timeout = std::time::Duration::from_secs(3);
    tokio::time::timeout(timeout, slow.entered.notified())
        .await
        .unwrap();
    let mut second = register_mock_node(&engine, "second", 1);
    engine.mark_node_offline("node-first");
    let KernelToNode::DispatchTask {
        process_id: retry, ..
    } = tokio::time::timeout(timeout, second.recv())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(process_id, retry);
    engine.set_object_store(Arc::new(LocalObjectStore::new(tmp.path())), 64);
    engine
        .handle_process_update_full(
            "node-second",
            retry,
            ProcessState::Completed,
            None,
            None,
            Some("b".repeat(300)),
            None,
            None,
            None,
            vec![],
        )
        .await;
    slow.resume.notify_one();
    pending.await.unwrap();
    let result = engine.graph_processes(gid).pop().unwrap();
    assert_eq!(result.output_bytes, Some(300));
    let key = slow.key_from_uri(&result.artifact_uri.unwrap()).unwrap();
    assert_eq!(slow.get_object(&key).await.unwrap(), vec![b'b'; 300]);
    assert_eq!(engine.account_quotas()[0].storage_used_bytes, 300);
}

#[tokio::test]
async fn resources_scope_live_assignments_usage_and_task_totals_to_the_signed_in_user() {
    let db = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(db, AuditLedger::in_memory(), None, "mock").unwrap();
    let base = crate::account_tests::server(&engine).await;
    let mut alice = lab_account("alice");
    alice.limits.monthly_tokens = Some(2000);
    engine.set_accounts(&[alice, lab_account("bob")]);
    let mut rx = register_mock_node(&engine, "n1", 2);
    let g = mock_graph(Some("alice"), &["a"]);
    let gid = g.graph_id;
    as_user(&engine, "alice").submit_graph(g).unwrap();
    let KernelToNode::DispatchTask { process_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    engine.record_model_usage(
        Some(gid),
        Some("a".into()),
        "mock".into(),
        "mock".into(),
        ModelTier::Weak,
        100,
        20,
        1,
    );
    let http = Client::new();
    let get = |token: &str| {
        http.get(format!("{base}/api/v1/resources/users"))
            .bearer_auth(token)
    };
    let rows: Vec<serde_json::Value> = get("test-a").send().await.unwrap().json().await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["user_id"], "alice");
    assert_eq!(row["total_tokens"], 120);
    assert_eq!(row["monthly_tokens"], 2000);
    assert_eq!(row["active_processes"], 1);
    assert_eq!(row["nodes_in_use"], 1);
    engine.handle_process_update(
        "node-n1",
        process_id,
        ProcessState::Completed,
        None,
        None,
        None,
        None,
    );
    let admin: Vec<serde_json::Value> = get("test-admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        admin.iter().find(|r| r["user_id"] == "alice").unwrap()["completed_tasks"],
        1
    );
    let bob: Vec<serde_json::Value> = get("test-b").send().await.unwrap().json().await.unwrap();
    assert_eq!(bob.len(), 1);
    assert_eq!(bob[0]["total_tokens"], 0);
    assert_eq!(bob[0]["completed_tasks"], 0);
    for token in ["test-a", "test-observer"] {
        let r = http
            .get(format!("{base}/api/v1/admin/operations"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }
}
