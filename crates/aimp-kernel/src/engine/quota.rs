use super::{KernelEngine, KernelError};
use crate::store::UsageRecord;
use aimp_model::{SupervisorAccount, SupervisorLimits};
use aimp_proto::{AuditEvent, DockerResources, ProcessRecord, ProcessState, TaskUnit};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use uuid::Uuid;

#[derive(Default)]
struct MonthlyUsage {
    tokens: u64,
    cost_usd: f64,
}

/// Keep a monthly index so a scheduler pass never scans the entire usage history.
#[derive(Default)]
pub(super) struct UsageBook {
    pub records: Vec<UsageRecord>,
    worker_permits: HashMap<String, VecDeque<i64>>,
    monthly: HashMap<(i32, u32), HashMap<String, MonthlyUsage>>,
}

impl UsageBook {
    pub fn restore(records: Vec<UsageRecord>, permits: Vec<(String, i64)>) -> Self {
        let mut book = Self::default();
        for (owner, stamp) in permits {
            book.worker_permits
                .entry(owner)
                .or_default()
                .push_back(stamp);
        }
        for record in records {
            book.push(record);
        }
        book
    }

    pub fn push(&mut self, record: UsageRecord) {
        if let Some(id) = &record.owner_id {
            let month = (record.timestamp.year(), record.timestamp.month());
            let usage = self
                .monthly
                .entry(month)
                .or_default()
                .entry(id.clone())
                .or_default();
            usage.tokens = usage
                .tokens
                .saturating_add(record.prompt_tokens)
                .saturating_add(record.completion_tokens);
            usage.cost_usd += record.estimated_cost_usd;
        }
        self.records.push(record);
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountQuota {
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub limits: SupervisorLimits,
    #[serde(default)]
    pub access: aimp_proto::WorkerAccess,
    #[serde(default)]
    pub docker_reserved: DockerResources,
    #[serde(default)]
    pub worker_calls_last_minute: usize,
    pub active: usize,
    pub queued: usize,
    pub month_utc: String,
    pub tokens: u64,
    pub estimated_cost_usd: f64,
    pub output_bytes: u64,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub reserved_slots: usize,
    #[serde(default)]
    pub reserved_docker_cpu_millis: u64,
    #[serde(default)]
    pub reserved_docker_memory_mb: u64,
    #[serde(default)]
    pub storage_namespace: String,
    #[serde(default)]
    pub deliverable_bytes: u64,
    #[serde(default)]
    pub workspace_snapshot_bytes: u64,
    #[serde(default)]
    pub storage_used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_limit_bytes: Option<u64>,
    pub blocked_by: Option<String>,
    pub enabled: bool,
    pub can_execute: bool,
}

pub(super) fn occupies_slot(state: ProcessState) -> bool {
    matches!(
        state,
        ProcessState::Scheduled
            | ProcessState::Running
            | ProcessState::Migrating
            | ProcessState::WaitingApproval
    )
}

impl AccountQuota {
    fn observe(
        &mut self,
        process: &ProcessRecord,
        task: Option<&TaskUnit>,
        seen_workspace_blobs: &mut HashSet<Uuid>,
    ) {
        if occupies_slot(process.state) && process.node_id.is_some() {
            self.active += 1;
            if let Some(task) = task {
                self.docker_reserved = self
                    .docker_reserved
                    .plus(DockerResources::requested(&task.runtime));
            }
        } else if matches!(
            process.state,
            ProcessState::Pending | ProcessState::Orphaned
        ) {
            self.queued += 1;
        }
        let bytes = process
            .output_bytes
            .unwrap_or_else(|| process.output.as_ref().map_or(0, |s| s.len() as u64));
        self.output_bytes = self.output_bytes.saturating_add(bytes);
        if process.artifact_uri.is_some() {
            self.deliverable_bytes = self.deliverable_bytes.saturating_add(bytes);
        }
        self.deliverable_bytes = self
            .deliverable_bytes
            .saturating_add(process.html_artifact_bytes)
            .saturating_add(process.artifact_bundle_bytes);
        for file in &process.artifact_files {
            self.output_bytes = self.output_bytes.saturating_add(file.size_bytes);
            if file.uri.is_some() {
                self.deliverable_bytes = self.deliverable_bytes.saturating_add(file.size_bytes);
            }
        }
        if let Some(ws) = &process.workspace {
            for blob in ws.head.iter().chain(ws.checkpoint.iter()) {
                if seen_workspace_blobs.insert(blob.id) {
                    self.workspace_snapshot_bytes =
                        self.workspace_snapshot_bytes.saturating_add(blob.bytes);
                }
            }
        }
        self.storage_used_bytes = self
            .deliverable_bytes
            .saturating_add(self.workspace_snapshot_bytes);
    }

    pub(super) fn budget_blocker(&self) -> Option<&'static str> {
        if !self.enabled {
            Some("account_disabled")
        } else if self
            .limits
            .monthly_tokens
            .is_some_and(|max| self.tokens >= max)
        {
            Some("monthly_tokens")
        } else if self
            .limits
            .monthly_cost_usd
            .is_some_and(|max| self.estimated_cost_usd >= max)
        {
            Some("monthly_cost_usd")
        } else if self
            .limits
            .max_output_bytes
            .is_some_and(|max| self.output_bytes >= max)
        {
            Some("max_output_bytes")
        } else if self
            .limits
            .max_storage_bytes
            .is_some_and(|max| self.storage_used_bytes >= max)
        {
            Some("max_storage_bytes")
        } else {
            None
        }
    }

    pub(super) fn refresh(&mut self) {
        self.blocked_by = self
            .budget_blocker()
            .or_else(|| {
                self.limits
                    .max_concurrent
                    .filter(|&max| self.active >= max)
                    .map(|_| "max_concurrent")
            })
            .map(str::to_owned);
    }
}

pub(super) struct AccountEntry {
    pub config: SupervisorAccount,
    pub enabled: bool,
}

impl KernelEngine {
    pub(crate) fn account_store(&self) -> Option<&crate::SqliteStateStore> {
        self.inner.store.as_ref()
    }

    pub(crate) fn owns_history(&self, id: &str) -> bool {
        let owned =
            |owner: &Option<String>| owner.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(id));
        let has_graph = self
            .inner
            .graphs
            .read()
            .unwrap()
            .values()
            .any(|g| owned(&g.owner_id));
        let has_project = self
            .inner
            .milestones
            .read()
            .unwrap()
            .values()
            .any(|m| owned(&m.owner_id));
        has_graph
            || has_project
            || self
                .inner
                .usage
                .read()
                .unwrap()
                .records
                .iter()
                .any(|r| owned(&r.owner_id))
    }

    pub(crate) fn publish_accounts(
        &self,
        accounts: Vec<(SupervisorAccount, bool)>,
        data: Option<(String, String, &AuditEvent)>,
    ) -> Result<(), crate::StoreError> {
        let _guard = self.inner.schedule_lock.lock().unwrap();
        if let Some((records, groups, event)) = data {
            self.persist_governance(
                &[
                    ("supervisor_directory_v1", &records),
                    ("supervisor_groups_v1", &groups),
                ],
                &[],
                "admin",
                event,
            )?;
        }
        *self.inner.accounts.write().unwrap() = Some(
            accounts
                .into_iter()
                .map(|(config, enabled)| (config.id.clone(), AccountEntry { config, enabled }))
                .collect(),
        );
        Ok(())
    }

    pub(crate) fn set_accounts(&self, accounts: &[SupervisorAccount]) {
        self.publish_accounts(accounts.iter().cloned().map(|a| (a, true)).collect(), None)
            .expect("installing accounts without writing SQLite");
    }

    pub(super) fn owner_for_usage(&self, graph_id: Option<Uuid>) -> Option<String> {
        self.supervisor.as_ref().map(|s| s.id.clone()).or_else(|| {
            self.inner
                .graphs
                .read()
                .unwrap()
                .get(&graph_id?)?
                .owner_id
                .clone()
        })
    }

    pub(super) fn save_usage(&self, record: UsageRecord) {
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.record_usage(&record) {
                tracing::warn!("failed to persist usage record: {err}");
            }
        }
        self.inner.usage.write().unwrap().push(record);
    }

    /// All identities share one dispatch queue, even when a scoped request triggers it.
    pub(super) fn quota_snapshot(&self, now: DateTime<Utc>) -> BTreeMap<String, AccountQuota> {
        let accounts = self.inner.accounts.read().unwrap();
        let mut rows = BTreeMap::new();
        let month_utc = now.format("%Y-%m").to_string();
        let make_row = |id: &str| {
            let entry = accounts.as_ref().and_then(|map| map.get(id));
            let cfg = entry.map(|e| &e.config);
            let enabled = accounts.is_none() || entry.is_some_and(|e| e.enabled);
            let limits = cfg.map(|a| a.limits.clone()).unwrap_or_default();
            AccountQuota {
                user_id: id.to_owned(),
                group_id: cfg.and_then(|a| a.group_id.clone()),
                month_utc: month_utc.clone(),
                access: cfg.map(|a| a.access.clone()).unwrap_or_default(),
                priority: limits.priority,
                reserved_slots: limits.reserved_slots.unwrap_or(0),
                reserved_docker_cpu_millis: limits.reserved_docker_cpu_millis.unwrap_or(0),
                reserved_docker_memory_mb: limits.reserved_docker_memory_mb.unwrap_or(0),
                storage_namespace: format!("users/{id}/"),
                storage_limit_bytes: limits.max_storage_bytes,
                limits,
                enabled,
                can_execute: enabled && cfg.is_none_or(|a| a.allow_execution),
                ..Default::default()
            }
        };
        if let Some(map) = &*accounts {
            for id in map.keys() {
                rows.insert(id.clone(), make_row(id));
            }
        } else if let Some(user) = &self.supervisor {
            let mut row = make_row(&user.id);
            row.can_execute = user.allow_execution;
            rows.insert(user.id.clone(), row);
        }
        {
            let processes = self.inner.processes.read().unwrap();
            let units = self.inner.task_units.read().unwrap();
            let graphs = self.inner.graphs.read().unwrap();
            let mut seen_blobs: HashMap<String, HashSet<Uuid>> = HashMap::new();
            for p in processes.values() {
                let Some(id) = graphs.get(&p.graph_id).and_then(|g| g.owner_id.as_ref()) else {
                    continue;
                };
                let blobs = seen_blobs.entry(id.clone()).or_default();
                if let Some(row) = rows.get_mut(id) {
                    row.observe(p, units.get(&p.process_id), blobs);
                } else {
                    let mut row = make_row(id);
                    row.observe(p, units.get(&p.process_id), blobs);
                    rows.insert(id.clone(), row);
                }
            }
        }
        let book = self.inner.usage.read().unwrap();
        if let Some(month) = book.monthly.get(&(now.year(), now.month())) {
            for (id, usage) in month {
                let row = rows.entry(id.clone()).or_insert_with(|| make_row(id));
                row.tokens = usage.tokens;
                row.estimated_cost_usd = usage.cost_usd;
            }
        }
        for row in rows.values_mut() {
            if let Some(window) = book.worker_permits.get(&row.user_id) {
                let cutoff = now.timestamp_millis() - 60_000;
                row.worker_calls_last_minute =
                    window.len() - window.partition_point(|&ms| ms <= cutoff);
            }
            row.refresh();
        }
        rows
    }

    pub fn account_quotas(&self) -> Vec<AccountQuota> {
        self.quota_snapshot(Utc::now())
            .into_values()
            .filter(|row| self.supervisor.as_ref().is_none_or(|s| row.user_id == s.id))
            .collect()
    }

    /// Concurrency throttles dispatch only. Already admitted graphs stay queued.
    pub(super) fn check_budget(&self) -> Result<(), KernelError> {
        if let Some(user) = &self.supervisor {
            let snapshot = self.quota_snapshot(Utc::now());
            let row = snapshot.get(&user.id).ok_or(KernelError::ExecutionDenied)?;
            if let Some(reason) = row.budget_blocker() {
                return Err(KernelError::QuotaExceeded(reason));
            }
        }
        Ok(())
    }

    /// Hold admission until the process record reflects the PUT, including while
    /// an upload is awaiting I/O. No synchronous lock crosses an await.
    pub(super) fn reserve_storage(
        &self,
        owner_id: Option<&str>,
        bytes: u64,
        resource: &str,
    ) -> Result<Option<StoragePermit>, (u64, u64)> {
        let Some(uid) = owner_id else { return Ok(None) };
        let _admission = self.inner.schedule_lock.lock().unwrap();
        let pending = self
            .inner
            .pending_storage
            .lock()
            .unwrap()
            .get(uid)
            .copied()
            .unwrap_or_default();
        // Read pending first: releasing an earlier permit means its bytes have
        // already become visible to this snapshot, or the write was cancelled.
        let snapshot = self.quota_snapshot(Utc::now());
        let Some(row) = snapshot.get(uid) else {
            return Err((0, 0));
        };
        let used = row.storage_used_bytes.saturating_add(pending);
        if let Some(limit) = row.limits.max_storage_bytes {
            if used.checked_add(bytes).is_none_or(|v| v > limit) {
                let _ = self.inner.audit.append(
                    None,
                    None,
                    uid,
                    AuditEvent::StorageQuotaExceeded {
                        user_id: uid.to_owned(),
                        used_bytes: used,
                        incoming_bytes: bytes,
                        limit_bytes: limit,
                        resource: resource.to_owned(),
                    },
                );
                return Err((used, limit));
            }
        }
        let mut holds = self.inner.pending_storage.lock().unwrap();
        let held = holds.entry(uid.to_owned()).or_default();
        *held = held.saturating_add(bytes);
        Ok(Some(StoragePermit {
            engine: self.clone(),
            uid: uid.to_owned(),
            bytes,
        }))
    }
}

pub(super) struct StoragePermit {
    engine: KernelEngine,
    uid: String,
    bytes: u64,
}

impl Drop for StoragePermit {
    fn drop(&mut self) {
        let mut holds = self.engine.inner.pending_storage.lock().unwrap();
        if let Some(held) = holds.get_mut(&self.uid) {
            *held = held.saturating_sub(self.bytes);
            if *held == 0 {
                holds.remove(&self.uid);
            }
        }
    }
}

impl KernelEngine {
    fn process_owner_id(&self, pid: Uuid) -> Option<String> {
        let gid = self.inner.processes.read().unwrap().get(&pid)?.graph_id;
        self.inner
            .graphs
            .read()
            .unwrap()
            .get(&gid)?
            .owner_id
            .clone()
    }

    pub(super) fn process_worker_limits(&self, pid: Uuid) -> Option<aimp_proto::WorkerLimits> {
        let id = self.process_owner_id(pid)?;
        self.inner
            .accounts
            .read()
            .unwrap()
            .as_ref()?
            .get(&id)
            .map(|a| a.config.limits.worker.clone())
    }

    /// Only a currently assigned session can spend an owner's rolling budget.
    /// Commit the permit before replying. Completion or failure cannot refund a call.
    pub(crate) fn worker_permit(&self, node: &str, pid: Uuid) -> aimp_proto::ModelPermit {
        use aimp_proto::ModelPermit::*;
        let _schedule = self.inner.schedule_lock.lock().unwrap();
        if !self.accepts_node_event(node, Some(pid), None) {
            return Denied;
        }
        let Some(owner) = self.process_owner_id(pid) else {
            return Denied;
        };
        let Some(limit) = self
            .inner
            .accounts
            .read()
            .unwrap()
            .as_ref()
            .and_then(|accounts| accounts.get(&owner))
            .filter(|account| account.enabled)
            .and_then(|account| account.config.limits.worker.max_rpm)
        else {
            return Denied;
        };
        if limit == 0 {
            return Denied;
        }
        let mut book = self.inner.usage.write().unwrap();
        let window = book.worker_permits.entry(owner.clone()).or_default();
        let now = Utc::now().timestamp_millis();
        while window.front().is_some_and(|&ts| ts <= now - 60_000) {
            window.pop_front();
        }
        if window.len() >= limit as usize {
            let ts = window[window.len() - limit as usize];
            return RetryAfterMs((ts - now + 60_000).clamp(1, 60_000) as u64);
        }
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.record_worker_permit(&owner, now) {
                tracing::warn!("failed to persist worker permit: {err}");
                return Denied;
            }
        }
        // Keep the queue ordered even after a backwards wall clock adjustment.
        window.insert(window.partition_point(|&ts| ts <= now), now);
        Granted
    }
}
