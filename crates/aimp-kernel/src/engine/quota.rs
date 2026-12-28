use super::{KernelEngine, KernelError};
use crate::store::UsageRecord;
use aimp_model::{SupervisorAccount, SupervisorLimits};
use aimp_proto::{ProcessRecord, ProcessState};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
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
    monthly: HashMap<(i32, u32), HashMap<String, MonthlyUsage>>,
}

impl UsageBook {
    pub fn restore(records: Vec<UsageRecord>) -> Self {
        let mut book = Self::default();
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
    pub limits: SupervisorLimits,
    pub active: usize,
    pub queued: usize,
    pub month_utc: String,
    pub tokens: u64,
    pub estimated_cost_usd: f64,
    pub output_bytes: u64,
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
    fn observe(&mut self, process: &ProcessRecord) {
        if occupies_slot(process.state) {
            self.active += 1;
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
        for file in &process.artifact_files {
            self.output_bytes = self.output_bytes.saturating_add(file.size_bytes);
        }
    }

    fn budget_blocker(&self) -> Option<&'static str> {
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

impl KernelEngine {
    pub(crate) fn set_accounts(&self, accounts: &[SupervisorAccount]) {
        *self.inner.accounts.write().unwrap() = Some(
            accounts
                .iter()
                .map(|account| (account.id.clone(), account.clone()))
                .collect(),
        );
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
            let cfg = accounts.as_ref().and_then(|map| map.get(id));
            AccountQuota {
                user_id: id.to_owned(),
                month_utc: month_utc.clone(),
                limits: cfg.map(|a| a.limits.clone()).unwrap_or_default(),
                enabled: accounts.is_none() || cfg.is_some(),
                can_execute: accounts.is_none() || cfg.is_some_and(|a| a.allow_execution),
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
            let graphs = self.inner.graphs.read().unwrap();
            for p in processes.values() {
                let Some(id) = graphs.get(&p.graph_id).and_then(|g| g.owner_id.as_ref()) else {
                    continue;
                };
                if let Some(row) = rows.get_mut(id) {
                    row.observe(p);
                } else {
                    let mut row = make_row(id);
                    row.observe(p);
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
}
