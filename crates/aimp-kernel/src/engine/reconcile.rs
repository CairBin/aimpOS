//! NAS / Object Storage Auto-Reconciliation:
//! Compares physical objects in ObjectStore against SQLite process & workspace references
//! to detect legacy/orphaned files, missing/dangling URIs, and per-user capacity drift.
use super::workspace_sync::blob_key_for;
use super::{KernelEngine, KernelError};
use aimp_proto::AuditEvent;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

const SYSTEM: &str = "_system";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanedObjectInfo {
    pub key: String,
    pub uri: String,
    pub size_bytes: u64,
    pub owner_id: String,
    pub category: String,
    pub prunable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingReferenceInfo {
    pub process_id: Uuid,
    pub graph_id: Uuid,
    pub task_id: String,
    pub owner_id: String,
    pub kind: String,
    pub key: String,
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserStorageDrift {
    pub user_id: String,
    pub storage_namespace: String,
    pub tracked_bytes: u64,
    pub physical_bytes: u64,
    pub drift_bytes: i64,
    pub orphaned_count: usize,
    pub orphaned_bytes: u64,
    pub missing_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageReconcileReport {
    pub scan_id: Uuid,
    pub scanned_at: DateTime<Utc>,
    pub failed_deletions: usize,
    pub backend: String,
    pub scanned_objects: usize,
    pub scanned_bytes: u64,
    pub tracked_objects: usize,
    pub tracked_bytes: u64,
    pub orphaned_objects: Vec<OrphanedObjectInfo>,
    pub missing_references: Vec<MissingReferenceInfo>,
    pub user_drifts: Vec<UserStorageDrift>,
    pub pruned_objects: usize,
    pub reclaimed_bytes: u64,
    pub healthy: bool,
}

fn infer_owner_and_category(key: &str) -> (String, &'static str) {
    if let Some(rest) = key.strip_prefix("users/") {
        if let Some((uid, sub)) = rest.split_once('/') {
            let cat = if sub.starts_with("workspaces/") {
                "orphaned_workspace"
            } else if sub.starts_with("deliverables/") {
                "legacy_deliverable"
            } else {
                "unreferenced_file"
            };
            return (uid.to_string(), cat);
        }
    }
    if key.starts_with("_aimp_workspaces/") {
        return (SYSTEM.to_string(), "orphaned_workspace");
    }
    (SYSTEM.to_string(), "legacy_deliverable")
}

fn is_reserved_system_key(key: &str) -> bool {
    [
        "_aimp_backups/",
        "_aimp_local_backups/",
        "_aimp_probe/",
        "backups/",
    ]
    .iter()
    .any(|p| key.starts_with(p))
}

// Keep unknown files and old unscoped archives report-only, even on a shared NAS.
fn managed_key(key: &str) -> bool {
    if key.trim() != key
        || key.contains(['\\', '\0'])
        || key
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return false;
    }
    let Some((uid, path)) = key.strip_prefix("users/").and_then(|r| r.split_once('/')) else {
        return false;
    };
    if !aimp_proto::valid_account_name(uid) || uid.eq_ignore_ascii_case(SYSTEM) {
        return false;
    }
    let uuid = |s: &str| s.len() == 32 && Uuid::parse_str(s).is_ok();
    if let Some(id) = path
        .strip_prefix("workspaces/v1/")
        .and_then(|k| k.strip_suffix(".json"))
    {
        return uuid(id);
    }
    path.strip_prefix("deliverables/")
        .and_then(|p| p.split_once('/'))
        .is_some_and(|(dir, file)| {
            uuid(dir.split('_').next().unwrap_or_default())
                && file.split_once('_').is_some_and(|(index, _)| {
                    index.len() >= 2 && index.bytes().all(|b| b.is_ascii_digit())
                })
        })
}

impl KernelEngine {
    pub fn last_storage_reconcile(&self) -> Option<StorageReconcileReport> {
        self.inner.last_reconcile.read().unwrap().clone()
    }

    /// Scans the active ObjectStore, cross-checks every physical object against SQLite process &
    /// workspace metadata, reports orphans / missing references / per-user drift, and optionally
    /// safely prunes confirmed orphaned objects (skipping active in-flight owners and backups).
    pub async fn reconcile_storage(
        &self,
        prune_scan: Option<Uuid>,
        user_filter: Option<&str>,
        actor: &str,
    ) -> Result<StorageReconcileReport, KernelError> {
        if self.supervisor.is_some() {
            return Err(KernelError::ExecutionDenied);
        }

        // Serialize with storage maintenance (offload/purge/retire) to prevent TOCTOU deletion races.
        let _maintenance = self.inner.storage_maintenance.lock().await;

        let store = self.object_store();
        let backend = store.backend_label();
        let preview = if let Some(id) = prune_scan {
            let cached = self
                .last_storage_reconcile()
                .filter(|r| {
                    r.scan_id == id
                        && r.backend == backend
                        && Utc::now().signed_duration_since(r.scanned_at)
                            <= chrono::Duration::minutes(15)
                })
                .ok_or_else(|| {
                    KernelError::InvalidConfig("对账预览已过期或存储已变更，请重新扫描".into())
                })?;
            if user_filter.is_some_and(|s| !aimp_proto::valid_account_name(s)) {
                return Err(KernelError::InvalidConfig("请指定有效的清理用户".into()));
            }
            Some(
                cached
                    .orphaned_objects
                    .into_iter()
                    .filter(|o| o.prunable)
                    .map(|o| (o.key, (o.uri, o.size_bytes)))
                    .collect::<HashMap<_, _>>(),
            )
        } else {
            None
        };
        let raw_objects = store.list_objects("").await.map_err(|e| {
            if std::sync::Arc::ptr_eq(&store, &self.object_store()) {
                *self.inner.last_reconcile.write().unwrap() = None;
                self.inner
                    .reconcile_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            KernelError::InvalidConfig(format!("object store list failed: {e}"))
        })?;

        let physical_objects: Vec<_> = raw_objects
            .into_iter()
            .filter(|o| !is_reserved_system_key(&o.key))
            .collect();
        let physical_map: HashMap<String, u64> = physical_objects
            .iter()
            .map(|o| (o.key.clone(), o.size_bytes))
            .collect();

        // Snapshot all tracked references and in-flight owners under read locks.
        struct TrackedRef {
            process_id: Uuid,
            graph_id: Uuid,
            task_id: String,
            owner_id: String,
            kind: &'static str,
            key: String,
            uri: String,
            declared_bytes: u64,
        }

        let (tracked_refs, in_flight_owners) = {
            let procs = self.inner.processes.read().unwrap();
            let graphs = self.inner.graphs.read().unwrap();
            let mut refs = Vec::<TrackedRef>::new();
            let mut active_owners = HashSet::<String>::new();
            let mut seen_ws_blobs = HashSet::<Uuid>::new();

            for p in procs.values() {
                let owner = graphs
                    .get(&p.graph_id)
                    .and_then(|g| g.owner_id.clone())
                    .unwrap_or_else(|| SYSTEM.to_string());
                if !p.state.is_terminal() {
                    active_owners.insert(owner.clone());
                }
                let text_bytes = p
                    .output_bytes
                    .unwrap_or_else(|| p.output.as_ref().map_or(0, |s| s.len() as u64));
                let mut track = |uri: &Option<String>, kind: &'static str, declared_bytes| {
                    if let Some(uri) = uri {
                        let key = store.key_from_uri(uri).unwrap_or_default();
                        if key.is_empty() {
                            // A backend switch may leave valid objects under a prior URI scheme.
                            active_owners.insert(owner.clone());
                        }
                        refs.push(TrackedRef {
                            process_id: p.process_id,
                            graph_id: p.graph_id,
                            task_id: p.task_id.clone(),
                            owner_id: owner.clone(),
                            kind,
                            key,
                            uri: uri.clone(),
                            declared_bytes,
                        });
                    }
                };
                track(&p.artifact_uri, "deliverable_md", text_bytes);
                track(
                    &p.html_artifact_uri,
                    "deliverable_html",
                    p.html_artifact_bytes,
                );
                track(
                    &p.artifact_bundle_uri,
                    "bundle_zip",
                    p.artifact_bundle_bytes,
                );
                for f in &p.artifact_files {
                    track(&f.uri, "artifact_file", f.size_bytes);
                }
                if let Some(ws) = &p.workspace {
                    for (kind, blob_opt) in [
                        ("workspace_head", ws.head.as_ref()),
                        ("workspace_checkpoint", ws.checkpoint.as_ref()),
                    ] {
                        if let Some(blob) = blob_opt {
                            if seen_ws_blobs.insert(blob.id) {
                                let key = blob_key_for(blob);
                                let uri = store.uri_for(&key);
                                refs.push(TrackedRef {
                                    process_id: p.process_id,
                                    graph_id: p.graph_id,
                                    task_id: p.task_id.clone(),
                                    owner_id: owner.clone(),
                                    kind,
                                    key,
                                    uri,
                                    declared_bytes: blob.bytes,
                                });
                            }
                        }
                    }
                }
            }
            (refs, active_owners)
        };
        let mut in_flight_owners = in_flight_owners;
        in_flight_owners.extend(self.inner.pending_storage.lock().unwrap().keys().cloned());
        // Read user storage snapshot after releasing processes/graphs read guards to preserve lock order.
        let tracked_storage_by_user: HashMap<String, u64> = self
            .list_user_storage()
            .into_iter()
            .map(|u| (u.user_id, u.total_bytes))
            .collect();

        let mut referenced_keys = HashSet::<String>::new();
        let mut missing_references = Vec::<MissingReferenceInfo>::new();
        let mut tracked_bytes = 0u64;
        let mut key_to_owner = HashMap::<String, String>::new();

        for r in &tracked_refs {
            referenced_keys.insert(r.key.clone());
            key_to_owner.insert(r.key.clone(), r.owner_id.clone());
            tracked_bytes = tracked_bytes.saturating_add(r.declared_bytes);
            if !physical_map.contains_key(&r.key) {
                missing_references.push(MissingReferenceInfo {
                    process_id: r.process_id,
                    graph_id: r.graph_id,
                    task_id: r.task_id.clone(),
                    owner_id: r.owner_id.clone(),
                    kind: r.kind.to_string(),
                    key: r.key.clone(),
                    uri: r.uri.clone(),
                });
            }
        }

        let mut orphaned_objects = Vec::<OrphanedObjectInfo>::new();
        for obj in &physical_objects {
            if !referenced_keys.contains(&obj.key) {
                let (owner_id, category) = infer_owner_and_category(&obj.key);
                orphaned_objects.push(OrphanedObjectInfo {
                    key: obj.key.clone(),
                    uri: obj.uri.clone(),
                    size_bytes: obj.size_bytes,
                    prunable: managed_key(&obj.key) && !in_flight_owners.contains(&owner_id),
                    owner_id,
                    category: category.to_string(),
                });
            }
        }

        let mut pruned_objects = 0usize;
        let mut reclaimed_bytes = 0u64;
        let mut pruned_keys = HashSet::<String>::new();

        let mut failed_deletions = 0;
        if let Some(approved) = &preview {
            let filter_norm = user_filter.map(str::trim).filter(|s| !s.is_empty());
            for orphan in &orphaned_objects {
                if let Some(target_user) = filter_norm {
                    if orphan.owner_id != target_user {
                        continue;
                    }
                }
                // Safety guard: never prune objects under an owner with active in-flight writes.
                if !orphan.prunable
                    || !approved
                        .get(&orphan.key)
                        .is_some_and(|(uri, size)| *uri == orphan.uri && *size == orphan.size_bytes)
                {
                    continue;
                }
                if !std::sync::Arc::ptr_eq(&store, &self.object_store()) {
                    return Err(KernelError::InvalidConfig(
                        "存储配置已变更，请重新扫描".into(),
                    ));
                }
                match store.delete_object(&orphan.key).await {
                    Ok(()) => {
                        pruned_objects += 1;
                        reclaimed_bytes = reclaimed_bytes.saturating_add(orphan.size_bytes);
                        pruned_keys.insert(orphan.key.clone());
                    }
                    Err(err) => {
                        failed_deletions += 1;
                        tracing::warn!(key = %orphan.key, %err, "failed to prune orphaned NAS object");
                    }
                }
            }
            orphaned_objects.retain(|o| !pruned_keys.contains(&o.key));
        }

        // Compute per-user physical vs tracked capacity drift after any pruning.
        #[derive(Default)]
        struct DriftAcc {
            physical_bytes: u64,
            orphaned_count: usize,
            orphaned_bytes: u64,
            missing_count: usize,
        }
        let mut per_user: BTreeMap<String, DriftAcc> = BTreeMap::new();
        for uid in tracked_storage_by_user.keys() {
            per_user.entry(uid.clone()).or_default();
        }
        for obj in &physical_objects {
            if pruned_keys.contains(&obj.key) {
                continue;
            }
            let owner = key_to_owner
                .get(&obj.key)
                .cloned()
                .unwrap_or_else(|| infer_owner_and_category(&obj.key).0);
            let acc = per_user.entry(owner).or_default();
            acc.physical_bytes = acc.physical_bytes.saturating_add(obj.size_bytes);
        }
        for orphan in &orphaned_objects {
            let entry = per_user.entry(orphan.owner_id.clone()).or_default();
            entry.orphaned_count += 1;
            entry.orphaned_bytes = entry.orphaned_bytes.saturating_add(orphan.size_bytes);
        }
        for miss in &missing_references {
            per_user
                .entry(miss.owner_id.clone())
                .or_default()
                .missing_count += 1;
        }

        let user_drifts: Vec<UserStorageDrift> = per_user
            .into_iter()
            .map(|(uid, acc)| {
                let tracked = tracked_storage_by_user.get(&uid).copied().unwrap_or(0);
                let drift_bytes = (i128::from(acc.physical_bytes) - i128::from(tracked))
                    .clamp(i64::MIN.into(), i64::MAX.into())
                    as i64;
                let storage_namespace = if uid == SYSTEM {
                    "/ (admin/system)".to_string()
                } else {
                    format!("users/{uid}/")
                };
                UserStorageDrift {
                    user_id: uid,
                    storage_namespace,
                    tracked_bytes: tracked,
                    physical_bytes: acc.physical_bytes,
                    drift_bytes,
                    orphaned_count: acc.orphaned_count,
                    orphaned_bytes: acc.orphaned_bytes,
                    missing_count: acc.missing_count,
                }
            })
            .collect();

        let scanned_objects = physical_objects.len().saturating_sub(pruned_keys.len());
        let scanned_bytes: u64 = physical_objects
            .iter()
            .filter(|o| !pruned_keys.contains(&o.key))
            .map(|o| o.size_bytes)
            .fold(0u64, u64::saturating_add);
        let healthy = orphaned_objects.is_empty()
            && missing_references.is_empty()
            && user_drifts.iter().all(|d| d.drift_bytes == 0);

        let report = StorageReconcileReport {
            scan_id: Uuid::new_v4(),
            failed_deletions,
            scanned_at: Utc::now(),
            backend,
            scanned_objects,
            scanned_bytes,
            tracked_objects: referenced_keys.len(),
            tracked_bytes,
            orphaned_objects,
            missing_references,
            user_drifts,
            pruned_objects,
            reclaimed_bytes,
            healthy,
        };

        {
            let current = self.inner.object_store.read().unwrap();
            if !std::sync::Arc::ptr_eq(&store, &current) {
                return Err(KernelError::InvalidConfig(
                    "存储配置已变更，请重新扫描".into(),
                ));
            }
            self.inner
                .reconcile_failed
                .store(false, std::sync::atomic::Ordering::Relaxed);
            *self.inner.last_reconcile.write().unwrap() = Some(report.clone());
        }

        if preview.is_some() || !report.healthy {
            let event = AuditEvent::StorageReconciled {
                scanned_objects: report.scanned_objects,
                orphaned_objects: report.orphaned_objects.len(),
                missing_references: report.missing_references.len(),
                pruned_objects: report.pruned_objects,
                reclaimed_bytes: report.reclaimed_bytes,
                operation_id: Uuid::new_v4(),
            };
            self.persist_governance(&[], &[], actor, &event)?;
        }

        Ok(report)
    }
}
