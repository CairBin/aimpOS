//! End-to-end tests for Phase 21 Cluster Ops:
//! 1. Cluster Deployment Wizard (presets + split-port config generation)
//! 2. NAS Auto-Reconciliation (orphans, missing references, per-user drift, safe pruning)
//! 3. Control-Plane Backup, Verify, Download, and Offline Restore
//! 4. Cluster Monitor Summary (machines, user resources, anomaly alerts)
use crate::auth::Supervisor;
use crate::{
    build_router_with_rbac, restore_backup_archive, verify_backup_archive_bytes, AuthPolicy,
    KernelEngine, LocalObjectStore, ObjectStore, SqliteStateStore,
};
use aimp_model::{SupervisorAccount, SupervisorLimits};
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

async fn serve(engine: &KernelEngine, policy: AuthPolicy) -> String {
    let app = build_router_with_rbac(engine.clone(), policy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/api/v1")
}

fn mock_graph(task_id: &str) -> TaskGraph {
    TaskGraph::new(
        "ops-test",
        vec![TaskUnit {
            id: task_id.into(),
            name: task_id.into(),
            description: "ops test unit".into(),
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
        }],
    )
}

fn register_worker(
    engine: &KernelEngine,
    node_id: &str,
    name: &str,
    cpu_pct: f32,
) -> mpsc::UnboundedReceiver<KernelToNode> {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut models: ModelCatalog = BTreeMap::new();
    models.insert(ModelTier::Weak, vec!["mock-weak".into()]);
    engine.register_node(
        node_id.into(),
        name.into(),
        NodeCapabilities {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 8,
            memory_mb: 16384,
            gpu_count: 1,
            runtimes: vec![RuntimeKind::Mock, RuntimeKind::HostProcess],
            labels: BTreeMap::from([("env".into(), "lan".into())]),
            worker_models: Some(models),
            supports_worker_limits: true,
            supports_workspace_sync: true,
        },
        NodeMetrics {
            cpu_usage_pct: cpu_pct,
            free_memory_mb: 8192,
            gpu_usage_pct: Some(25.0),
            active_processes: 0,
            max_processes: 4,
        },
        tx,
    );
    rx
}

#[tokio::test]
async fn deploy_wizard_generates_machine_configs_with_split_ws_port() {
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_runtime_endpoint_info("0.0.0.0:7070", true);
    engine.set_runtime_ws_endpoint(Some("0.0.0.0:7071".into()));

    let policy = AuthPolicy::new(Some("adm-1".into()), Some("ro-1".into()));
    let base = serve(&engine, policy).await;
    let http = Client::new();

    let presets: Vec<Value> = http
        .get(format!("{base}/cluster/deploy-wizard/presets"))
        .bearer_auth("adm-1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(presets.len(), 5);
    for preset in &presets {
        let req = serde_json::from_value(json!({"profile":preset["id"], "kernel_host":"::1",
            "labels":{"dotted.name": "a \"quoted\" value & more"}}))
        .unwrap();
        let bundle = engine.generate_deploy_wizard(req).unwrap();
        let cfg = aimp_model::AimpConfig::from_toml_str(&bundle.files[0].content).unwrap();
        if bundle.profile != "pi_synology_kernel" {
            assert_eq!(cfg.node.labels["dotted.name"], "a \"quoted\" value & more");
            assert_eq!(cfg.node.kernel_ws_url, "ws://[::1]:7071/ws/node");
            assert!(bundle
                .commands
                .iter()
                .all(|c| !c.command.contains("quoted")));
        }
    }
    for invalid in [
        json!({"profile":"unknown"}),
        json!({"node_name":"hello world"}),
        json!({"kernel_host":"example.com; invalid"}),
        json!({"web_port":0}),
        json!({"runtimes":["bad"]}),
        json!({"profile":"pi_synology_kernel", "storage_endpoint":"https://user:pass@nas"}),
    ] {
        let response = http
            .post(format!("{base}/cluster/deploy-wizard"))
            .bearer_auth("adm-1")
            .json(&invalid)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }

    let docker_bundle: Value = http
        .post(format!("{base}/cluster/deploy-wizard"))
        .bearer_auth("adm-1")
        .json(&json!({
            "profile": "linux_docker_pool",
            "node_name": "nas-worker",
            "kernel_host": "192.168.10.20",
            "scale": 4
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        docker_bundle["kernel_ws_url"],
        "ws://192.168.10.20:7071/ws/node"
    );
    assert_eq!(docker_bundle["files"].as_array().unwrap().len(), 2);
    let worker_toml = docker_bundle["files"][0]["content"].as_str().unwrap();
    assert!(worker_toml.contains("name = \"nas-worker\""));
    assert!(worker_toml.contains("ws://192.168.10.20:7071/ws/node"));
    assert!(!worker_toml.contains("adm-1"));
    let compose = docker_bundle["files"][1]["content"].as_str().unwrap();
    for i in 1..=4 {
        assert!(compose.contains(&format!("nas-worker-{i}")));
        assert!(compose.contains(&format!("AIMP_NODE_TOKEN=${{AIMP_NODE_TOKEN_{i}:?")));
    }

    let pi_bundle: Value = http
        .post(format!("{base}/cluster/deploy-wizard"))
        .bearer_auth("adm-1")
        .json(&json!({
            "profile": "pi_synology_kernel",
            "kernel_host": "192.168.10.20"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let compose = pi_bundle["files"][1]["content"].as_str().unwrap();
    assert!(compose.contains("AIMP_WS_BIND=0.0.0.0:7071"));
    assert!(compose.contains("7071:7071"));
    let cfg =
        aimp_model::AimpConfig::from_toml_str(pi_bundle["files"][0]["content"].as_str().unwrap())
            .unwrap();
    assert_eq!(cfg.storage.backend, aimp_model::StorageBackendKind::Local);
    engine.set_runtime_ws_endpoint(None);
    let bundle = engine.generate_deploy_wizard(serde_json::from_value(json!({
        "profile":"pi_synology_kernel", "web_port":8082, "storage_endpoint":"http://storage.lan:9000/"
    })).unwrap()).unwrap();
    assert_eq!(bundle.files[1].content.matches("8082:8082").count(), 1);
    let cfg = aimp_model::AimpConfig::from_toml_str(&bundle.files[0].content).unwrap();
    assert_eq!(
        cfg.storage.endpoint.as_deref(),
        Some("http://storage.lan:9000")
    );
}

#[tokio::test]
async fn nas_reconcile_detects_orphans_missing_refs_drift_and_safely_prunes() {
    let tmp = tempfile::tempdir().unwrap();
    let obj = Arc::new(LocalObjectStore::new(tmp.path()));
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_object_store(obj.clone(), 64);
    engine.set_accounts(&[SupervisorAccount {
        id: "alice".into(),
        token_env: String::new(),
        allow_execution: false,
        group_id: None,
        limits: Default::default(),
        access: Default::default(),
    }]);

    let mut rx = register_worker(&engine, "w1", "worker-1", 15.0);
    let alice = engine.scoped(Some(Supervisor {
        id: "alice".into(),
        allow_execution: false,
    }));

    // 1. Complete a tracked 500-byte deliverable for alice
    let g = mock_graph("t1");
    let g_id = g.graph_id;
    alice.submit_graph(g).unwrap();
    let pid = match rx.try_recv().unwrap() {
        KernelToNode::DispatchTask { process_id, .. } => process_id,
        other => panic!("unexpected: {other:?}"),
    };
    engine
        .handle_process_update_full(
            "w1",
            pid,
            ProcessState::Completed,
            None,
            None,
            Some("X".repeat(500)),
            None,
            None,
            None,
            vec![],
        )
        .await;

    // 2. Plant 2 orphan files + 1 reserved backup archive (must NEVER be flagged/pruned!)
    obj.put_object(
        "users/alice/deliverables/0123456789abcdef0123456789abcdef_old/01_orphan.md",
        &[b'O'; 300],
        "text/markdown",
    )
    .await
    .unwrap();
    obj.put_object(
        "users/alice/workspaces/v1/0123456789abcdef0123456789abcdef.json",
        &[b'W'; 200],
        "application/json",
    )
    .await
    .unwrap();
    obj.put_object("_aimp_backups/keep.zip", b"backup-bytes", "application/zip")
        .await
        .unwrap();

    let policy = AuthPolicy::new(Some("adm-rec".into()), None);
    let base = serve(&engine, policy).await;
    let http = Client::new();

    // 3. Run non-destructive reconcile -> detects 2 orphans & +500B drift for alice
    let rep: Value = http
        .get(format!("{base}/storage/reconcile?refresh=true"))
        .bearer_auth("adm-rec")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rep["healthy"], false);
    assert_eq!(rep["orphaned_objects"].as_array().unwrap().len(), 2);
    assert_eq!(rep["missing_references"].as_array().unwrap().len(), 0);
    let alice_drift = rep["user_drifts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["user_id"] == "alice")
        .unwrap();
    assert_eq!(alice_drift["tracked_bytes"], 500);
    assert_eq!(alice_drift["physical_bytes"], 1000);
    assert_eq!(alice_drift["drift_bytes"], 500);

    for body in [
        json!({"prune_orphans":true}),
        json!({"prune_orphans":true,"scan_id":uuid::Uuid::new_v4()}),
    ] {
        let resp = http
            .post(format!("{base}/storage/reconcile"))
            .bearer_auth("adm-rec")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // 4. Prune orphans -> removes the 2 orphans, preserves tracked file & _aimp_backups/keep.zip
    let pruned: Value = http
        .post(format!("{base}/storage/reconcile"))
        .bearer_auth("adm-rec")
        .json(&json!({ "prune_orphans": true, "scan_id":rep["scan_id"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pruned["pruned_objects"], 2);
    assert_eq!(pruned["reclaimed_bytes"], 500);
    assert_eq!(pruned["healthy"], true);
    assert!(obj.get_object("_aimp_backups/keep.zip").await.is_ok());

    // 5. Delete tracked deliverable behind Kernel's back -> detects missing reference & -500B drift
    let uri = engine.graph_processes(g_id)[0]
        .artifact_uri
        .clone()
        .unwrap();
    let key = obj.key_from_uri(&uri).unwrap();
    obj.delete_object(&key).await.unwrap();

    let after_del: Value = http
        .get(format!("{base}/storage/reconcile?refresh=true"))
        .bearer_auth("adm-rec")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_del["healthy"], false);
    assert_eq!(after_del["missing_references"].as_array().unwrap().len(), 1);
    let alice_miss = after_del["user_drifts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["user_id"] == "alice")
        .unwrap();
    assert_eq!(alice_miss["drift_bytes"], -500);
}

#[tokio::test]
async fn control_plane_backup_verify_download_and_offline_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("live-state.db");
    let audit_path = tmp.path().join("live-audit.jsonl");
    let backup_dir = tmp.path().join("backups");
    let obj_dir = tmp.path().join("oss");

    let ledger = AuditLedger::open_file(&audit_path).unwrap();
    let engine = KernelEngine::open_sqlite(&db_path, ledger, None, "mock").unwrap();
    engine.set_backup_directory(&backup_dir);
    let obj = Arc::new(LocalObjectStore::new(&obj_dir));
    engine.set_object_store(obj.clone(), 128);

    // Populate state: submit a graph & record audit events
    let g = mock_graph("backup-t1");
    let gid = g.graph_id;
    engine.submit_graph(g).unwrap();

    let policy = AuthPolicy::new(Some("adm-bak".into()), Some("ro-bak".into()));
    let base = serve(&engine, policy).await;
    let http = Client::new();

    // Read-only user must NOT access backup endpoints
    let ro_resp = http
        .get(format!("{base}/admin/backups"))
        .bearer_auth("ro-bak")
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status(), StatusCode::FORBIDDEN);

    // Create backup with OSS mirror
    let created: Value = http
        .post(format!("{base}/admin/backups"))
        .bearer_auth("adm-bak")
        .json(&json!({ "upload_to_oss": true, "label": "pre-upgrade" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fname = created["filename"].as_str().unwrap().to_string();
    assert!(created["oss_uri"]
        .as_str()
        .unwrap()
        .contains("_aimp_backups/"));

    // Verify backup via API
    let verified: Value = http
        .post(format!("{base}/admin/backups/{fname}/verify"))
        .bearer_auth("adm-bak")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["sqlite_integrity"], "ok");
    assert_eq!(verified["audit_verified"], true);

    // Download archive bytes & verify tamper detection on a flipped copy
    let zip_bytes = http
        .get(format!("{base}/admin/backups/{fname}/download"))
        .bearer_auth("adm-bak")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(verify_backup_archive_bytes(&fname, &zip_bytes).ok);
    let mut bad_zip = zip_bytes.to_vec();
    let mid = bad_zip.len() / 2;
    bad_zip[mid] ^= 0xFF;
    assert!(!verify_backup_archive_bytes(&fname, &bad_zip).ok);

    // Rebuilding a structurally valid ZIP cannot bypass coverage and row-count checks.
    for field in ["entries", "graphs_total", "audit_head_hash"] {
        let mut files = crate::artifacts::read_zip_archive(&zip_bytes).unwrap();
        let manifest = &mut files
            .iter_mut()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1;
        let mut data: Value = serde_json::from_slice(manifest).unwrap();
        match field {
            "entries" => {
                data[field].as_array_mut().unwrap().pop();
            }
            "graphs_total" => data[field] = json!(100),
            _ => data[field] = json!("changed"),
        }
        *manifest = serde_json::to_vec(&data).unwrap();
        assert!(
            !verify_backup_archive_bytes(&fname, &crate::artifacts::build_zip_archive(&files)).ok,
            "{field}"
        );
    }

    // Offline restore into a clean directory and verify full state + audit chain integrity
    let restore_dir = tmp.path().join("restored");
    let archive_path = backup_dir.join(&fname);
    let restored_db = restore_dir.join("restored.db");
    let restored_audit = restore_dir.join("restored-audit.jsonl");
    let restored_sched = restore_dir.join("aimp-schedules.json");
    let restored_ov = restore_dir.join("aimp.overrides.json");

    assert!(KernelEngine::open_backup_source(&db_path, &audit_path).is_err());
    assert!(restore_backup_archive(
        &archive_path,
        &db_path,
        &audit_path,
        &restored_sched,
        &restored_ov,
        true
    )
    .is_err());
    assert!(engine.list_graphs().iter().any(|g| g.graph_id == gid));
    std::fs::create_dir_all(&restore_dir).unwrap();
    std::fs::write(&restored_sched, b"untouched").unwrap();
    assert!(restore_backup_archive(
        &archive_path,
        &restored_db,
        &restored_audit,
        &restored_sched,
        &restored_ov,
        false
    )
    .is_err());
    assert!(!restored_db.exists());
    assert_eq!(std::fs::read(&restored_sched).unwrap(), b"untouched");
    std::fs::remove_file(&restored_sched).unwrap();
    let rep = restore_backup_archive(
        &archive_path,
        &restored_db,
        &restored_audit,
        &restored_sched,
        &restored_ov,
        false,
    )
    .unwrap();
    assert_eq!(rep.sqlite_integrity, "ok");

    // Re-running without force must refuse overwrite; with force creates .pre-restore.* safety copies
    assert!(restore_backup_archive(
        &archive_path,
        &restored_db,
        &restored_audit,
        &restored_sched,
        &restored_ov,
        false
    )
    .is_err());
    std::fs::write(&restored_ov, b"old settings").unwrap();
    let rep2 = restore_backup_archive(
        &archive_path,
        &restored_db,
        &restored_audit,
        &restored_sched,
        &restored_ov,
        true,
    )
    .unwrap();
    assert!(rep2.pre_restore_backups.len() >= 3);
    assert!(!restored_ov.exists());
    {
        let offline = KernelEngine::open_backup_source(&restored_db, &restored_audit).unwrap();
        assert!(SqliteStateStore::open(&restored_db).is_err());
        let copy = offline
            .create_control_plane_backup(false, None, "cli")
            .await
            .unwrap();
        assert_eq!(copy.graphs_total, 1);
        assert!(
            verify_backup_archive_bytes(&copy.filename, &std::fs::read(copy.local_path).unwrap())
                .ok
        );
    }

    // Boot a brand-new KernelEngine from the restored files
    let restored_ledger = AuditLedger::open_file(&restored_audit).unwrap();
    assert!(AuditLedger::verify_records(&restored_ledger.records()).is_ok());
    let restored_engine =
        KernelEngine::open_sqlite(&restored_db, restored_ledger, None, "mock").unwrap();
    assert!(restored_engine
        .list_graphs()
        .iter()
        .any(|g| g.graph_id == gid));
}

#[tokio::test]
async fn cluster_monitor_aggregates_machines_users_and_anomaly_alerts() {
    let tmp = tempfile::tempdir().unwrap();
    let obj = Arc::new(LocalObjectStore::new(tmp.path()));
    let store = SqliteStateStore::in_memory().unwrap();
    let engine = KernelEngine::from_store(store, AuditLedger::in_memory(), None, "mock").unwrap();
    engine.set_object_store(obj.clone(), 64);
    engine.set_accounts(&[SupervisorAccount {
        id: "alice".into(),
        token_env: String::new(),
        allow_execution: false,
        group_id: Some("dev".into()),
        limits: SupervisorLimits {
            priority: 50,
            reserved_slots: Some(1),
            max_storage_bytes: Some(0), // zero storage cap -> immediately blocked
            ..Default::default()
        },
        access: Default::default(),
    }]);

    // 1. High-CPU online node (95%)
    let _rx = register_worker(&engine, "hot-1", "gpu-box", 95.0);
    // 2. Plant an orphan object & run reconcile so monitor surfaces NAS drift alert
    obj.put_object(
        "users/alice/deliverables/stray.md",
        b"orphan",
        "text/markdown",
    )
    .await
    .unwrap();
    let _ = engine.reconcile_storage(None, None, "admin").await.unwrap();

    let policy = AuthPolicy::new(Some("adm-mon".into()), Some("ro-mon".into()));
    let base = serve(&engine, policy).await;
    let http = Client::new();

    let mon: Value = http
        .get(format!("{base}/monitor/summary"))
        .bearer_auth("ro-mon")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mon["health"], "critical");
    assert_eq!(mon["online_nodes"], 1);
    assert_eq!(mon["total_gpus"], 1);
    assert_eq!(mon["machines"].as_array().unwrap().len(), 1);
    let alerts = mon["alerts"].as_array().unwrap();
    assert!(alerts.iter().any(|a| a["id"] == "node-cpu-gpu-box"));
    assert!(alerts.iter().any(|a| a["id"] == "user-blocked-alice"));
    assert!(alerts.iter().any(|a| a["id"] == "nas-reconcile-drift"));
}

#[tokio::test]
async fn reconcile_protects_shared_files_new_objects_and_open_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    let obj = Arc::new(LocalObjectStore::new(tmp.path()));
    engine.set_object_store(obj.clone(), 128);
    let old = "users/alice/workspaces/v1/11111111111111111111111111111111.json";
    let new = "users/alice/workspaces/v1/22222222222222222222222222222222.json";
    let keep = [
        "family/photo.jpg",
        "users/alice/deliverables/personal.txt",
        "backups/local.zip",
        "_aimp_local_backups/keep.zip",
    ];
    for k in keep.into_iter().chain([old]) {
        obj.put_object(k, b"abc", "text/plain").await.unwrap();
    }
    let preview = engine.reconcile_storage(None, None, "admin").await.unwrap();
    assert_eq!(
        preview
            .orphaned_objects
            .iter()
            .filter(|o| o.prunable)
            .count(),
        1
    );
    let base = serve(&engine, AuthPolicy::new(None, None)).await;
    let http = Client::new();
    assert_eq!(
        http.post(format!("{base}/storage/reconcile"))
            .json(&json!({"prune_orphans":true,"scan_id":preview.scan_id}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(format!("{base}/admin/backups"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    obj.put_object(new, b"abc", "text/plain").await.unwrap();
    obj.put_object(old, b"changed", "text/plain").await.unwrap();
    let pruned = engine
        .reconcile_storage(Some(preview.scan_id), None, "admin")
        .await
        .unwrap();
    assert_eq!(pruned.pruned_objects, 0);
    assert!(engine
        .reconcile_storage(Some(preview.scan_id), None, "admin")
        .await
        .is_err());
    for k in keep.into_iter().chain([old, new]) {
        assert!(obj.get_object(k).await.is_ok(), "{k}");
    }
}

#[test]
fn managed_wizard_separates_the_software_repository_and_web_port() {
    let engine = KernelEngine::new(AuditLedger::in_memory(), None, "mock");
    for profile in ["linux_docker_pool", "win_wsl", "macos"] {
        let b=engine.generate_deploy_wizard(serde_json::from_value(json!({
            "profile":profile,"kernel_host":"kernel.lan","web_port":8080,"ws_port":7071,"use_tls":true,
            "scale":2,"managed_updates":true
        })).unwrap()).unwrap();
        assert_eq!(b.kernel_ws_url, "wss://kernel.lan:7071/ws/node");
        if profile == "linux_docker_pool" {
            let yml = &b.files[1].content;
            assert!(yml.contains("./managed/worker-1:"));
            assert!(yml.contains("./managed/worker-2:"));
            assert_eq!(yml.matches("./releases:/releases:ro").count(), 2);
            assert_eq!(yml.matches("https://kernel.lan:8080").count(), 2);
        } else {
            assert!(b.commands[0].command.contains("node managed"));
            assert!(b.commands[0]
                .command
                .contains("--control-url https://kernel.lan:8080"));
        }
    }
}
