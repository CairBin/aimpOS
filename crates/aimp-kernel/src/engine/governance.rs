//! Multi-user storage governance (isolated namespaces, capacity breakdown, purge)
//! and System Admin Audit Center (structured filtering & per-user resource analytics).
use super::workspace_sync::blob_key_for;
use super::{KernelEngine, KernelError};
use aimp_proto::{AuditEvent, AuditRecord};
use aimp_supervisor::AuditLedger;
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserStorageUsage {
    pub user_id: String,
    pub storage_namespace: String,
    pub deliverable_bytes: u64,
    pub workspace_snapshot_bytes: u64,
    pub total_bytes: u64,
    pub limit_bytes: Option<u64>,
    pub usage_pct: Option<f32>,
    pub artifact_objects: usize,
    pub workspace_snapshots: usize,
    pub blocked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserStoragePurgeReport {
    pub user_id: String,
    pub scope: String,
    pub deleted_objects: usize,
    pub failed_objects: usize,
    pub reclaimed_bytes: u64,
    pub remaining_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    pub category: Option<String>,
    pub actor: Option<String>,
    pub user_id: Option<String>,
    pub kind: Option<String>,
    pub q: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuditCategoryCounts {
    pub permissions: usize,
    pub nodes: usize,
    pub resources: usize,
    pub storage: usize,
    pub tasks: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserResourceConsumption {
    pub max_concurrent: Option<usize>,
    pub monthly_tokens: Option<u64>,
    pub monthly_cost_usd: Option<f64>,
    pub docker_allocated: aimp_proto::DockerResources,
    pub nodes_in_use: usize,
    pub completed_tasks: usize,
    pub failed_tasks: usize,
    pub killed_tasks: usize,
    pub waiting_approval: usize,
    pub paused_quota: usize,
    pub deliverable_bytes: u64,
    pub workspace_snapshot_bytes: u64,
    pub user_id: String,
    pub group_id: Option<String>,
    pub enabled: bool,
    pub priority: i32,
    pub reserved_slots: usize,
    pub active_processes: usize,
    pub queued_processes: usize,
    pub month_utc: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    pub model_calls: usize,
    pub storage_used_bytes: u64,
    pub storage_limit_bytes: Option<u64>,
    pub blocked_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditCenterSummary {
    pub audit_verified: bool,
    pub audit_pending: bool,
    pub total_events: usize,
    pub counts: AuditCategoryCounts,
    pub recent_permission_changes: Vec<AuditRecord>,
    pub recent_node_operations: Vec<AuditRecord>,
    pub recent_storage_events: Vec<AuditRecord>,
    pub resource_consumption: Vec<UserResourceConsumption>,
}

// Only the API encodes the system owner as a string. Never equate a missing
// graph with a system graph, or a legacy named account with the system owner.
const SYSTEM: &str = "_system";

fn display_owner(owner: Option<&str>) -> Option<&str> {
    match owner {
        Some(SYSTEM) => None,
        Some(id) => Some(id),
        None => Some(SYSTEM),
    }
}

struct WorkspacePurge<'a>(&'a KernelEngine);

impl Drop for WorkspacePurge<'_> {
    fn drop(&mut self) {
        *self.0.inner.purging_workspace.lock().unwrap() = None;
        self.0.schedule_ready_tasks();
    }
}

impl KernelEngine {
    pub(crate) fn flush_governance(&self) -> bool {
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.flush_governance(&self.inner.audit) {
                tracing::error!(%err, "audit pending in SQLite, will retry on next change, summary or restart");
                return false;
            }
        }
        true
    }

    pub(super) fn persist_governance(
        &self,
        settings: &[(&str, &str)],
        records: &[aimp_proto::ProcessRecord],
        actor: &str,
        event: &AuditEvent,
    ) -> Result<(), crate::StoreError> {
        if let Some(store) = &self.inner.store {
            store.save_governance(settings, records, actor, event)?;
            self.flush_governance();
        } else {
            self.inner
                .audit
                .append(None, None, actor, event.clone())
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    /// Returns per-user NAS/OSS isolated storage usage (deliverables + workspace snapshots).
    /// Admin sees all users + `_system`; Supervisor sees only their own namespace.
    pub fn list_user_storage(&self) -> Vec<UserStorageUsage> {
        let now = Utc::now();
        let quotas = self.quota_snapshot(now);
        let processes = self.inner.processes.read().unwrap();
        let graphs = self.inner.graphs.read().unwrap();

        #[derive(Default)]
        struct Acc {
            deliverable_bytes: u64,
            workspace_snapshot_bytes: u64,
            artifact_objects: usize,
            seen_blobs: HashSet<Uuid>,
        }

        let mut accs: BTreeMap<String, Acc> = BTreeMap::new();
        for uid in quotas.keys() {
            if uid != SYSTEM {
                accs.entry(uid.clone()).or_default();
            }
        }
        if self.supervisor.is_none() {
            accs.entry("_system".to_owned()).or_default();
        }

        for p in processes.values() {
            let Some(owner) = graphs
                .get(&p.graph_id)
                .and_then(|g| display_owner(g.owner_id.as_deref()))
            else {
                continue;
            };

            if let Some(sup) = &self.supervisor {
                if owner != sup.id {
                    continue;
                }
            }
            let entry = accs.entry(owner.to_owned()).or_default();
            let text_bytes = p
                .output_bytes
                .unwrap_or_else(|| p.output.as_ref().map_or(0, |s| s.len() as u64));
            if p.artifact_uri.is_some() {
                entry.deliverable_bytes = entry.deliverable_bytes.saturating_add(text_bytes);
                entry.artifact_objects += 1;
            }
            entry.deliverable_bytes = entry
                .deliverable_bytes
                .saturating_add(p.html_artifact_bytes)
                .saturating_add(p.artifact_bundle_bytes);
            if p.html_artifact_uri.is_some() {
                entry.artifact_objects += 1;
            }
            if p.artifact_bundle_uri.is_some() {
                entry.artifact_objects += 1;
            }
            for f in &p.artifact_files {
                if f.uri.is_some() {
                    entry.deliverable_bytes = entry.deliverable_bytes.saturating_add(f.size_bytes);
                    entry.artifact_objects += 1;
                }
            }
            if let Some(ws) = &p.workspace {
                for blob in ws.head.iter().chain(ws.checkpoint.iter()) {
                    if entry.seen_blobs.insert(blob.id) {
                        entry.workspace_snapshot_bytes =
                            entry.workspace_snapshot_bytes.saturating_add(blob.bytes);
                    }
                }
            }
        }

        let mut rows: Vec<UserStorageUsage> = accs
            .into_iter()
            .filter(|(uid, _)| self.supervisor.as_ref().is_none_or(|s| s.id == *uid))
            .map(|(uid, acc)| {
                let total_bytes = acc
                    .deliverable_bytes
                    .saturating_add(acc.workspace_snapshot_bytes);
                let quota = quotas.get(&uid).filter(|_| uid != SYSTEM);
                let limit_bytes = quota.and_then(|q| q.limits.max_storage_bytes);
                let usage_pct = limit_bytes.map(|lim| {
                    if lim == 0 {
                        if total_bytes > 0 {
                            100.0
                        } else {
                            0.0
                        }
                    } else {
                        ((total_bytes as f64 / lim as f64) * 100.0).min(999.9) as f32
                    }
                });
                let storage_namespace = if uid == "_system" {
                    "/ (admin/system)".to_owned()
                } else {
                    format!("users/{uid}/")
                };
                let blocked = limit_bytes.is_some_and(|lim| total_bytes >= lim);
                UserStorageUsage {
                    user_id: uid,
                    storage_namespace,
                    deliverable_bytes: acc.deliverable_bytes,
                    workspace_snapshot_bytes: acc.workspace_snapshot_bytes,
                    total_bytes,
                    limit_bytes,
                    usage_pct,
                    artifact_objects: acc.artifact_objects,
                    workspace_snapshots: acc.seen_blobs.len(),
                    blocked,
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            b.total_bytes
                .cmp(&a.total_bytes)
                .then(a.user_id.cmp(&b.user_id))
        });
        rows
    }

    /// Purges terminal-state deliverables and/or workspace snapshots belonging to `target_user_id`
    /// from NAS/OSS Object Storage and updates SQLite records to reclaim quota immediately.
    pub async fn purge_user_storage(
        &self,
        target_user_id: &str,
        scope: &str,
        actor: &str,
    ) -> Result<UserStoragePurgeReport, KernelError> {
        let target = target_user_id.trim();
        if target.is_empty() {
            return Err(KernelError::InvalidConfig("user_id cannot be empty".into()));
        }
        if let Some(sup) = &self.supervisor {
            if sup.id != target || target == SYSTEM {
                return Err(KernelError::ExecutionDenied);
            }
        }
        let scope_norm = match scope.trim().to_ascii_lowercase().as_str() {
            "all" => "all",
            "deliverables" => "deliverables",
            "workspaces" => "workspaces",
            other => {
                return Err(KernelError::InvalidConfig(format!(
                    "invalid purge scope '{other}' (expected all|deliverables|workspaces)"
                )));
            }
        };
        let purge_deliverables = matches!(scope_norm, "all" | "deliverables");
        let purge_workspaces = matches!(scope_norm, "all" | "workspaces");
        let _maintenance = self.inner.storage_maintenance.lock().await;
        let store = self.object_store();
        let owner = (target != SYSTEM).then_some(target);
        let mut keys = HashSet::new();
        let mut failed_objects = 0;
        let mut candidates = Vec::new();
        // Coordinate with dispatch, but never hold scheduler or process locks across I/O.
        let _pause = {
            let _schedule = self.inner.schedule_lock.lock().unwrap();
            let procs = self.inner.processes.read().unwrap();
            let graphs = self.inner.graphs.read().unwrap();
            for p in procs.values() {
                if graphs
                    .get(&p.graph_id)
                    .is_none_or(|g| g.owner_id.as_deref() != owner)
                {
                    continue;
                }
                if !p.state.is_terminal() {
                    if purge_workspaces && p.workspace.is_some() {
                        return Err(KernelError::InvalidConfig(
                            "工作区仍被任务引用，请先结束或恢复该任务".into(),
                        ));
                    }
                    continue;
                }
                candidates.push(p.process_id);
                if purge_deliverables {
                    for uri in p
                        .artifact_uri
                        .iter()
                        .chain(&p.html_artifact_uri)
                        .chain(&p.artifact_bundle_uri)
                        .chain(p.artifact_files.iter().filter_map(|f| f.uri.as_ref()))
                    {
                        if let Some(key) = store.key_from_uri(uri) {
                            keys.insert(key);
                        } else {
                            failed_objects += 1;
                        }
                    }
                }
                if let Some(ws) = p.workspace.as_ref().filter(|_| purge_workspaces) {
                    keys.extend(ws.head.iter().chain(&ws.checkpoint).map(blob_key_for));
                }
            }
            purge_workspaces.then(|| {
                *self.inner.purging_workspace.lock().unwrap() = Some(target.to_owned());
                WorkspacePurge(self)
            })
        };
        let mut deleted = HashSet::new();
        for key in keys {
            match store.delete_object(&key).await {
                Ok(()) => {
                    deleted.insert(key);
                }
                Err(err) => {
                    failed_objects += 1;
                    tracing::warn!(%key, %err, "purge failed; reference retained for retry");
                }
            }
        }
        let deleted_objects = deleted.len();
        let mut reclaimed_bytes = 0u64;
        let mut seen = HashSet::new();
        {
            let _schedule = self.inner.schedule_lock.lock().unwrap();
            let mut procs = self.inner.processes.write().unwrap();
            let mut updates = Vec::new();
            for pid in candidates {
                let Some(current) = procs.get(&pid).filter(|p| p.state.is_terminal()) else {
                    continue;
                };
                let mut rec = current.clone();
                let mut changed = false;
                if purge_deliverables {
                    let mut clear = |uri: &mut Option<String>, bytes: u64| {
                        if uri
                            .as_deref()
                            .and_then(|v| store.key_from_uri(v))
                            .is_some_and(|key| deleted.contains(&key))
                        {
                            *uri = None;
                            reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
                            changed = true;
                            true
                        } else {
                            false
                        }
                    };
                    clear(
                        &mut rec.artifact_uri,
                        rec.output_bytes
                            .unwrap_or_else(|| rec.output.as_ref().map_or(0, |s| s.len() as u64)),
                    );
                    if clear(&mut rec.html_artifact_uri, rec.html_artifact_bytes) {
                        rec.html_artifact_bytes = 0;
                    }
                    if clear(&mut rec.artifact_bundle_uri, rec.artifact_bundle_bytes) {
                        rec.artifact_bundle_bytes = 0;
                    }
                    for f in &mut rec.artifact_files {
                        clear(&mut f.uri, f.size_bytes);
                    }
                }
                if let Some(ws) = rec.workspace.as_mut().filter(|_| purge_workspaces) {
                    for slot in [&mut ws.head, &mut ws.checkpoint] {
                        if let Some(blob) =
                            slot.as_ref().filter(|b| deleted.contains(&blob_key_for(b)))
                        {
                            if seen.insert(blob.id) {
                                reclaimed_bytes = reclaimed_bytes.saturating_add(blob.bytes);
                            }
                            *slot = None;
                            changed = true;
                        }
                    }
                    if ws.head.is_none() && ws.checkpoint.is_none() && failed_objects == 0 {
                        rec.workspace = None;
                        changed = true;
                    }
                }
                if changed {
                    rec.updated_at = Utc::now();
                    updates.push(rec);
                }
            }
            self.persist_governance(
                &[],
                &updates,
                actor,
                &AuditEvent::UserStoragePurged {
                    user_id: target.to_owned(),
                    deleted_objects,
                    reclaimed_bytes,
                    failed_objects: Some(failed_objects),
                    operation_id: Some(Uuid::new_v4()),
                },
            )?;
            let mut cache = self.inner.recent_full_outputs.write().unwrap();
            for rec in updates {
                if rec.artifact_uri.is_none() {
                    cache.remove(&rec.process_id);
                }
                procs.insert(rec.process_id, rec);
            }
        }
        let remaining_bytes = self
            .list_user_storage()
            .into_iter()
            .find(|u| u.user_id == target)
            .map_or(0, |u| u.total_bytes);
        if !purge_workspaces {
            self.schedule_ready_tasks();
        }
        Ok(UserStoragePurgeReport {
            user_id: target.to_owned(),
            scope: scope_norm.to_owned(),
            deleted_objects,
            failed_objects,
            reclaimed_bytes,
            remaining_bytes,
        })
    }

    /// Queries visible audit records with structured filters (category, actor, user_id, kind, time range, search).
    pub fn filtered_audit(&self, filter: &AuditFilter) -> Vec<AuditRecord> {
        let mut records = self.visible_audit();
        let cat = filter
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        let actor_q = filter
            .actor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let user_q = filter
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let kind_q = filter
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let search_q = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let graphs = self.inner.graphs.read().unwrap();
        records.retain(|r| {
            if let Some(c) = cat {
                if !r.event.category().eq_ignore_ascii_case(c) {
                    return false;
                }
            }
            if let Some(a) = &actor_q {
                if !r.actor.to_ascii_lowercase().contains(a) {
                    return false;
                }
            }
            if let Some(k) = &kind_q {
                if r.event.kind_name() != k {
                    return false;
                }
            }
            if let Some(since) = filter.since {
                if r.timestamp < since {
                    return false;
                }
            }
            if let Some(until) = filter.until {
                if r.timestamp > until {
                    return false;
                }
            }
            if let Some(u) = &user_q {
                let graph_owner = r
                    .graph_id
                    .and_then(|gid| graphs.get(&gid))
                    .and_then(|g| g.owner_id.as_deref());
                let subject = r.event.subject_user_id();
                let affected_match = match &r.event {
                    AuditEvent::PermissionGroupChanged { affected_users, .. } => affected_users
                        .iter()
                        .any(|id| id.to_ascii_lowercase() == *u),
                    _ => false,
                };
                let matched = r
                    .actor
                    .strip_prefix("user:")
                    .unwrap_or(&r.actor)
                    .eq_ignore_ascii_case(u)
                    || subject.is_some_and(|s| s.to_ascii_lowercase() == *u)
                    || graph_owner.is_some_and(|s| s.to_ascii_lowercase() == *u)
                    || affected_match;
                if !matched {
                    return false;
                }
            }
            if let Some(q) = &search_q {
                let raw = serde_json::to_string(&r.event).unwrap_or_default();
                let hay = format!(
                    "{} {} {} {}",
                    r.actor,
                    r.task_id.as_deref().unwrap_or(""),
                    r.event.kind_name(),
                    raw
                )
                .to_ascii_lowercase();
                if !hay.contains(q) {
                    return false;
                }
            }
            true
        });

        if let Some(lim) = filter.limit {
            if records.len() > lim {
                records = records.split_off(records.len() - lim);
            }
        }
        records
    }

    /// Builds the System Admin Audit Center summary: tamper check, category counts,
    /// recent permission/node/storage changes, and per-user resource consumption table.
    pub fn audit_center_summary(&self) -> AuditCenterSummary {
        let audit_pending = !self.flush_governance();
        let all_records = self.inner.audit.records();
        let audit_verified = AuditLedger::verify_records(&all_records).is_ok();
        let records = self.visible_audit();
        let total_events = records.len();
        let mut counts = AuditCategoryCounts::default();
        let mut perm_events = Vec::new();
        let mut node_events = Vec::new();
        let mut storage_events = Vec::new();

        for r in &records {
            match r.event.category() {
                "permissions" => {
                    counts.permissions += 1;
                    perm_events.push(r.clone());
                }
                "nodes" => {
                    counts.nodes += 1;
                    node_events.push(r.clone());
                }
                "resources" => counts.resources += 1,
                "storage" => {
                    counts.storage += 1;
                    storage_events.push(r.clone());
                }
                _ => counts.tasks += 1,
            }
        }
        let take_latest = |mut v: Vec<AuditRecord>| -> Vec<AuditRecord> {
            v.reverse();
            v.truncate(20);
            v
        };

        AuditCenterSummary {
            audit_verified,
            audit_pending,
            total_events,
            counts,
            recent_permission_changes: take_latest(perm_events),
            recent_node_operations: take_latest(node_events),
            recent_storage_events: take_latest(storage_events),
            resource_consumption: self.resource_consumption(),
        }
    }
    /// Current assignments and storage, plus UTC-month model and terminal task totals.
    pub fn resource_consumption(&self) -> Vec<UserResourceConsumption> {
        let now = Utc::now();
        let month_utc = now.format("%Y-%m").to_string();
        let quotas = self.quota_snapshot(now);
        let storage_rows = self.list_user_storage();
        let storage_by_user: BTreeMap<String, &UserStorageUsage> = storage_rows
            .iter()
            .map(|r| (r.user_id.clone(), r))
            .collect();

        #[derive(Default)]
        struct UsageAgg {
            prompt: u64,
            completion: u64,
            cost: f64,
            calls: usize,
        }
        let mut monthly_usage: BTreeMap<String, UsageAgg> = BTreeMap::new();
        {
            let book = self.inner.usage.read().unwrap();
            for rec in &book.records {
                if rec.timestamp.year() != now.year() || rec.timestamp.month() != now.month() {
                    continue;
                }
                let Some(owner) = display_owner(rec.owner_id.as_deref()) else {
                    continue;
                };
                if let Some(sup) = &self.supervisor {
                    if owner != sup.id {
                        continue;
                    }
                }
                let entry = monthly_usage.entry(owner.to_owned()).or_default();
                entry.prompt = entry.prompt.saturating_add(rec.prompt_tokens);
                entry.completion = entry.completion.saturating_add(rec.completion_tokens);
                entry.cost += rec.estimated_cost_usd;
                entry.calls += 1;
            }
        }

        #[derive(Default)]
        struct Tasks {
            active: usize,
            queued: usize,
            completed: usize,
            failed: usize,
            killed: usize,
            approval: usize,
            paused: usize,
            nodes: HashSet<String>,
        }
        let mut tasks = BTreeMap::<String, Tasks>::new();
        {
            use aimp_proto::ProcessState::*;
            let processes = self.inner.processes.read().unwrap();
            let graphs = self.inner.graphs.read().unwrap();
            for p in processes.values() {
                let Some(graph) = graphs.get(&p.graph_id) else {
                    continue;
                };
                let uid = graph.owner_id.as_deref().unwrap_or(SYSTEM);
                if self.supervisor.as_ref().is_some_and(|s| s.id != uid) {
                    continue;
                }
                let t = tasks.entry(uid.into()).or_default();
                if super::occupies_slot(p.state) {
                    if let Some(id) = &p.node_id {
                        t.active += 1;
                        t.nodes.insert(id.clone());
                    }
                }
                let month =
                    p.updated_at.year() == now.year() && p.updated_at.month() == now.month();
                match p.state {
                    Completed if month => t.completed += 1,
                    Failed if month => t.failed += 1,
                    Killed if month => t.killed += 1,
                    Pending | Orphaned => t.queued += 1,
                    WaitingApproval => t.approval += 1,
                    PausedQuota => t.paused += 1,
                    _ => {}
                }
            }
        }
        let mut all_users: HashSet<String> = quotas.keys().cloned().collect();
        all_users.extend(monthly_usage.keys().cloned());
        all_users.extend(tasks.keys().cloned());
        all_users.extend(storage_by_user.keys().cloned());

        let mut consumption: Vec<UserResourceConsumption> = all_users
            .into_iter()
            .filter(|uid| self.supervisor.as_ref().is_none_or(|s| s.id == *uid))
            .map(|uid| {
                let t = tasks.remove(&uid).unwrap_or_default();
                let q = quotas.get(&uid).filter(|_| uid != SYSTEM);
                let u = monthly_usage.get(&uid);
                let st = storage_by_user.get(&uid);
                let prompt_tokens = u.map_or(0, |x| x.prompt);
                let completion_tokens = u.map_or(0, |x| x.completion);
                UserResourceConsumption {
                    max_concurrent: q.and_then(|x| x.limits.max_concurrent),
                    monthly_tokens: q.and_then(|x| x.limits.monthly_tokens),
                    monthly_cost_usd: q.and_then(|x| x.limits.monthly_cost_usd),
                    docker_allocated: q.map(|x| x.docker_reserved).unwrap_or_default(),
                    nodes_in_use: t.nodes.len(),
                    completed_tasks: t.completed,
                    failed_tasks: t.failed,
                    killed_tasks: t.killed,
                    waiting_approval: t.approval,
                    paused_quota: t.paused,
                    deliverable_bytes: st.map_or(0, |x| x.deliverable_bytes),
                    workspace_snapshot_bytes: st.map_or(0, |x| x.workspace_snapshot_bytes),
                    user_id: uid.clone(),
                    group_id: q.and_then(|x| x.group_id.clone()),
                    enabled: q.is_none_or(|x| x.enabled),
                    priority: q.map_or(0, |x| x.priority),
                    reserved_slots: q.map_or(0, |x| x.reserved_slots),
                    active_processes: q.map_or(t.active, |x| x.active),
                    queued_processes: q.map_or(t.queued, |x| x.queued),
                    month_utc: month_utc.clone(),
                    prompt_tokens,
                    completion_tokens,
                    total_tokens: prompt_tokens.saturating_add(completion_tokens),
                    estimated_cost_usd: u.map_or(0.0, |x| x.cost),
                    model_calls: u.map_or(0, |x| x.calls),
                    storage_used_bytes: st.map_or(0, |x| x.total_bytes),
                    storage_limit_bytes: q.and_then(|x| x.limits.max_storage_bytes),
                    blocked_by: q.and_then(|x| x.blocked_by.clone()),
                }
            })
            .collect();
        consumption.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then(b.storage_used_bytes.cmp(&a.storage_used_bytes))
                .then(a.user_id.cmp(&b.user_id))
        });

        consumption
    }
}
