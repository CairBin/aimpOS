use crate::{
    auth::Supervisor, compile_swarm_request, KernelEngine, LocalObjectStore, SqliteStateStore,
};
use aimp_model::AimpConfig;
use aimp_proto::{
    KernelToNode, NodeCapabilities, NodeMetrics, ProcessState, RuntimeKind, WorkspaceFile,
    WorkspaceImage,
};
use aimp_supervisor::AuditLedger;
use serde_json::json;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

fn kernel(db: &SqliteStateStore, root: &Path) -> KernelEngine {
    let engine =
        KernelEngine::from_store(db.clone(), AuditLedger::in_memory(), None, "test").unwrap();
    let cfg = AimpConfig::from_toml_str(
        r#"
        [[kernel.supervisors]]
        id = "alpha"
        token_env = "TEST_ALPHA"
        allow_execution = true
        access = { sync_workspaces = true }
        [[kernel.supervisors]]
        id = "beta"
        token_env = "TEST_BETA"
        allow_execution = true
        access = { sync_workspaces = true }
    "#,
    )
    .unwrap();
    engine.attach_runtime_config(cfg, None);
    engine.set_object_store(Arc::new(LocalObjectStore::new(root)), 240);
    engine
}
fn submit(engine: &KernelEngine, owner: &str, project: &str) -> (Uuid, Uuid) {
    let task = serde_json::from_value(json!({
        "title":"report", "tasks":[{"id":"one","description":"report","command":"echo test","workdir":project}]
    })).unwrap();
    let user = engine.scoped(Some(Supervisor {
        id: owner.into(),
        allow_execution: true,
    }));
    let record = user
        .submit_graph(compile_swarm_request(task).unwrap())
        .unwrap()
        .remove(0);
    (record.graph_id, record.process_id)
}

type Rx = mpsc::UnboundedReceiver<KernelToNode>;
fn worker(engine: &KernelEngine, node: &str, sync: bool) -> Rx {
    let (tx, rx) = mpsc::unbounded_channel();
    engine.register_node(
        node.into(),
        node.into(),
        NodeCapabilities {
            supports_workspace_sync: sync,
            supports_worker_limits: true,
            worker_models: Some(Default::default()),
            os: "linux".into(),
            arch: "test".into(),
            cpu_cores: 4,
            memory_mb: 4096,
            gpu_count: 0,
            runtimes: vec![RuntimeKind::HostProcess],
            labels: Default::default(),
        },
        NodeMetrics::default(),
        tx,
    );
    rx
}
async fn dispatched(rx: &mut Rx, pid: Uuid) -> WorkspaceImage {
    let Some(KernelToNode::DispatchTask {
        process_id,
        workspace_image: Some(image),
        ..
    }) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
    else {
        panic!("no synchronized dispatch")
    };
    assert_eq!(process_id, pid);
    image
}
fn file(content: &[u8]) -> WorkspaceFile {
    WorkspaceFile {
        path: "docs/test.bin".into(),
        content_base64: aimp_proto::encode_base64(content),
        executable: false,
    }
}
async fn result(
    engine: &KernelEngine,
    node: &str,
    pid: Uuid,
    state: ProcessState,
    image: WorkspaceImage,
) {
    engine
        .receive_worker_result(
            node,
            pid,
            state,
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
            Some(image),
        )
        .await;
}
async fn failed(engine: &KernelEngine, gid: Uuid) -> String {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let p = engine.graph_processes(gid).remove(0);
            if p.state == ProcessState::Failed {
                return p.error.unwrap();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn same_project_is_serial_isolated_and_restored_on_a_different_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteStateStore::in_memory().unwrap();
    let engine = kernel(&db, tmp.path());
    let old = worker(&engine, "legacy", false);
    let (_, a) = submit(&engine, "alpha", "game/demo");
    assert!(old.is_empty());
    let mut rx = worker(&engine, "win", true);
    let mut image = dispatched(&mut rx, a).await;
    assert!(image.files.is_empty());
    image.files.push(file(b"alpha"));
    let (gid, next) = submit(&engine, "alpha", "game\\demo");
    assert_eq!(engine.graph_processes(gid)[0].state, ProcessState::Pending);
    let (_, b) = submit(&engine, "beta", "game/demo");
    let mut other = dispatched(&mut rx, b).await;
    assert!(other.files.is_empty());
    other.files.push(file(b"beta"));
    result(&engine, "win", b, ProcessState::Completed, other).await;
    result(&engine, "win", a, ProcessState::Completed, image).await;
    let first = dispatched(&mut rx, next).await;
    assert_eq!(first.files, vec![file(b"alpha")]);
    engine.mark_node_offline("win");
    let mut other = worker(&engine, "linux", true);
    let mut second = dispatched(&mut other, next).await;
    assert_eq!(second.files, first.files);
    assert_eq!(second.attempt, 2);
    result(&engine, "win", next, ProcessState::Completed, first).await;
    assert_eq!(
        engine.graph_processes(gid)[0].state,
        ProcessState::Migrating
    );
    second.files.clear();
    result(&engine, "linux", next, ProcessState::Completed, second).await;
    assert_eq!(
        engine.graph_processes(gid)[0]
            .workspace
            .as_ref()
            .unwrap()
            .generation,
        2
    );
    drop(engine);
    let engine = kernel(&db, tmp.path());
    let mut rx = worker(&engine, "mac", true);
    let (_, a) = submit(&engine, "alpha", "game/demo");
    assert!(dispatched(&mut rx, a).await.files.is_empty());
    let (_, b) = submit(&engine, "beta", "game/demo");
    assert_eq!(dispatched(&mut rx, b).await.files, vec![file(b"beta")]);
}

#[tokio::test]
async fn quota_pause_is_private_and_stale_checkpoint_cannot_overwrite_project() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteStateStore::in_memory().unwrap();
    let engine = kernel(&db, tmp.path());
    let mut rx = worker(&engine, "first", true);
    let (gid, pid) = submit(&engine, "alpha", "notes");
    let mut image = dispatched(&mut rx, pid).await;
    image.files.push(file(b"draft"));
    result(&engine, "first", pid, ProcessState::PausedQuota, image).await;
    drop(engine);
    let engine = kernel(&db, tmp.path());
    let mut rx = worker(&engine, "second", true);
    engine.resume_process(pid).unwrap();
    let restored = dispatched(&mut rx, pid).await;
    assert_eq!(restored.files, vec![file(b"draft")]);
    result(&engine, "second", pid, ProcessState::PausedQuota, restored).await;
    let (_, other) = submit(&engine, "alpha", "notes");
    let mut fresh = dispatched(&mut rx, other).await;
    assert!(fresh.files.is_empty());
    fresh.files.push(file(b"new"));
    result(&engine, "second", other, ProcessState::Completed, fresh).await;
    engine.resume_process(pid).unwrap();
    assert!(failed(&engine, gid)
        .await
        .contains("changed since quota pause"));
    assert!(rx.is_empty());
    let (_, third) = submit(&engine, "alpha", "notes");
    assert_eq!(dispatched(&mut rx, third).await.files, vec![file(b"new")]);
}

#[tokio::test]
async fn failed_publication_and_corrupted_snapshot_do_not_start_empty_work() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteStateStore::in_memory().unwrap();
    let engine = kernel(&db, tmp.path());
    let mut rx = worker(&engine, "worker", true);
    let (gid, pid) = submit(&engine, "alpha", "docs");
    let mut image = dispatched(&mut rx, pid).await;
    image.files.push(file(b"first"));
    result(&engine, "worker", pid, ProcessState::Completed, image).await;
    let blob = engine
        .graph_processes(gid)
        .remove(0)
        .workspace
        .unwrap()
        .head
        .unwrap();
    let (bad, bad_pid) = submit(&engine, "alpha", "docs");
    let mut invalid = dispatched(&mut rx, bad_pid).await;
    invalid.files[0].path = "../escape".into();
    result(&engine, "worker", bad_pid, ProcessState::Completed, invalid).await;
    assert!(failed(&engine, bad)
        .await
        .contains("invalid workspace path"));
    let (bad, bad_pid) = submit(&engine, "alpha", "docs");
    let valid = dispatched(&mut rx, bad_pid).await;
    assert_eq!(valid.files, vec![file(b"first")]);
    let blocked = tmp.path().join("not-a-directory");
    std::fs::write(&blocked, b"occupied").unwrap();
    engine.set_object_store(Arc::new(LocalObjectStore::new(blocked)), 240);
    result(&engine, "worker", bad_pid, ProcessState::Completed, valid).await;
    assert!(failed(&engine, bad).await.contains("upload failed"));
    engine.set_object_store(Arc::new(LocalObjectStore::new(tmp.path())), 240);
    let rel_key = blob
        .object_key
        .clone()
        .unwrap_or_else(|| format!("_aimp_workspaces/v1/{}.json", blob.id.simple()));
    assert!(
        rel_key.starts_with("users/alpha/workspaces/v1/"),
        "expected isolated user workspace snapshot key, got {rel_key}"
    );
    let path = tmp.path().join(rel_key);
    std::fs::write(path, b"corrupt").unwrap();
    let (missing, _) = submit(&engine, "alpha", "docs");
    assert!(failed(&engine, missing).await.contains("checksum"));
    assert!(rx.is_empty());
}

#[tokio::test]
async fn purge_respects_inflight_work_and_removes_only_confirmed_workspace_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteStateStore::in_memory().unwrap();
    let e = kernel(&db, tmp.path());
    let mut rx = worker(&e, "win", true);
    let (_, first) = submit(&e, "alpha", "project");
    let mut image = dispatched(&mut rx, first).await;
    image.files.push(file(b"a"));
    let bytes = serde_json::to_vec(&image).unwrap().len() as u64;
    result(&e, "win", first, ProcessState::Completed, image).await;
    let (_, second) = submit(&e, "alpha", "project");
    let mut next = dispatched(&mut rx, second).await;
    assert!(e
        .purge_user_storage("alpha", "workspaces", "admin")
        .await
        .is_err());
    assert_eq!(e.account_quotas()[0].storage_used_bytes, bytes);
    next.files.push(WorkspaceFile {
        path: "b".into(),
        content_base64: aimp_proto::encode_base64(b"more"),
        executable: false,
    });
    let final_bytes = serde_json::to_vec(&next).unwrap().len() as u64;
    result(&e, "win", second, ProcessState::Completed, next).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while e.account_quotas()[0].storage_used_bytes != final_bytes {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let report = e
        .purge_user_storage("alpha", "workspaces", "admin")
        .await
        .unwrap();
    assert_eq!(
        (
            report.deleted_objects,
            report.reclaimed_bytes,
            report.remaining_bytes
        ),
        (1, final_bytes, 0)
    );
    let restored = kernel(&db, tmp.path());
    let mut rx = worker(&restored, "linux", true);
    let (_, third) = submit(&restored, "alpha", "project");
    assert!(dispatched(&mut rx, third).await.files.is_empty());
}
