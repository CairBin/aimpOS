//! Single-writer Kernel account directory. The database never receives a raw credential.
use super::{AuthPolicy, AuthRole, Principal, Supervisor};
use crate::KernelEngine;
use aimp_model::{SupervisorAccount, SupervisorLimits};
use aimp_proto::{AuditEvent, WorkerAccess};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) fn valid_id(id: &str) -> bool {
    aimp_proto::valid_account_name(id)
        && aimp_proto::valid_workspace_name(id)
        && !["admin", "readonly", "node", "system", "_system", "_batch"]
            .iter()
            .any(|s| s.eq_ignore_ascii_case(id))
}

pub(crate) fn matches(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub(super) enabled: bool,
    pub(super) allow_execution: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) group_id: Option<String>,
    pub(super) access: WorkerAccess,
    pub(super) limits: SupervisorLimits,
}

impl Grant {
    pub(super) fn from_config(a: &SupervisorAccount) -> Self {
        Self {
            enabled: true,
            allow_execution: a.allow_execution,
            group_id: a.group_id.clone(),
            access: a.access.clone(),
            limits: a.limits.clone(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Source {
    Issued([u8; 32]),
    // Prevent a previously saved override from silently defeating a new TOML policy.
    Configured([u8; 32]),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) source: Source,
    pub(super) grant: Grant,
}

#[derive(Default, Clone)]
pub(super) struct Directory {
    pub(super) records: BTreeMap<String, Record>,
    pub(super) groups: BTreeMap<String, super::groups::PermissionGroup>,
    pub(super) revision: Uuid,
    pub(super) generations: BTreeMap<String, Uuid>,
    pub(super) suspended: BTreeSet<String>,
}

impl Directory {
    pub(super) fn generation(&self, id: &str) -> Option<Uuid> {
        self.generations.get(id).copied()
    }

    pub(super) fn apply(&self, mut p: Principal) -> Option<Principal> {
        if let Some(user) = &mut p.supervisor {
            if let Some(record) = self.records.get(&user.id) {
                if !record.grant.enabled || self.suspended.contains(&user.id) {
                    return None;
                }
                user.allow_execution = record.grant.allow_execution;
            }
            p.generation = self.generation(&user.id);
        }
        Some(p)
    }

    pub(super) fn issued(&self, digest: &[u8; 32]) -> Option<Principal> {
        let (id, _) = self
            .records
            .iter()
            .find(|(_, r)| matches!(&r.source, Source::Issued(hash) if matches(hash, digest)))?;
        let mut p = Principal::new(AuthRole::Supervisor);
        p.supervisor = Some(Supervisor {
            id: id.clone(),
            allow_execution: false,
        });
        self.apply(p)
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AccountChange {
    Create {
        id: String,
        revision: Uuid,
        grant: Grant,
    },
    Update {
        id: String,
        revision: Uuid,
        grant: Grant,
    },
    Rotate {
        id: String,
        revision: Uuid,
    },
    Reset {
        id: String,
        revision: Uuid,
    },
}

pub(crate) enum DirectoryError {
    Conflict,
    Invalid(String),
    Storage,
}

pub(super) fn fingerprint(a: &SupervisorAccount) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(a).expect("serializable account")).into()
}

fn issue() -> (Source, String) {
    let token = format!(
        "aimp_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    (
        Source::Issued(Sha256::digest(token.as_bytes()).into()),
        token,
    )
}

impl AuthPolicy {
    pub(crate) fn bind_registry(&mut self, engine: &KernelEngine) -> Result<(), String> {
        let names = self
            .credentials
            .iter()
            .filter_map(|(_, p)| p.node_name.clone())
            .collect();
        let shared = self
            .credentials
            .iter()
            .any(|(_, p)| p.role == AuthRole::Node && p.node_name.is_none());
        let admin = self.has_role(AuthRole::Admin);
        self.registry = engine.registry();
        self.registry.write().unwrap().bind(names, shared, admin)
    }

    fn node_names(&self) -> BTreeSet<String> {
        self.credentials
            .iter()
            .filter_map(|(_, p)| p.node_name.clone())
            .chain(self.registry.read().unwrap().issued_names().cloned())
            .collect()
    }

    pub(super) fn validate_grant(
        &self,
        id: &str,
        execute: bool,
        access: &WorkerAccess,
        limits: &SupervisorLimits,
    ) -> Result<(), String> {
        if access.sync_workspaces && (access.external_workspaces || !execute) {
            return Err(format!(
                "sync_workspaces requires managed execution for {id}"
            ));
        }
        if access.external_workspaces && !execute {
            return Err(format!(
                "external_workspaces requires allow_execution for {id}"
            ));
        }
        if let Some(nodes) = &access.nodes {
            let names = self.node_names();
            for name in nodes {
                if !names.contains(name.as_str()) {
                    return Err(format!("unknown or invalid node {name} for {id}"));
                }
            }
        }
        if limits
            .monthly_cost_usd
            .is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err(format!("invalid monthly_cost_usd for {id}"));
        }
        if !(-100..=100).contains(&limits.priority) {
            return Err(format!("priority must be between -100 and 100 for {id}"));
        }
        if let (Some(reserved), Some(max_c)) = (limits.reserved_slots, limits.max_concurrent) {
            if reserved > max_c {
                return Err(format!(
                    "reserved_slots ({reserved}) cannot exceed max_concurrent ({max_c}) for {id}"
                ));
            }
        }
        if let (Some(res_cpu), Some(max_cpu)) = (
            limits.reserved_docker_cpu_millis,
            limits.worker.docker_cpu_millis,
        ) {
            if res_cpu > max_cpu {
                return Err(format!(
                    "reserved_docker_cpu_millis ({res_cpu}) cannot exceed docker_cpu_millis ({max_cpu}) for {id}"
                ));
            }
        }
        if let (Some(res_mem), Some(max_mem)) = (
            limits.reserved_docker_memory_mb,
            limits.worker.docker_memory_mb,
        ) {
            if res_mem > max_mem {
                return Err(format!(
                    "reserved_docker_memory_mb ({res_mem}) cannot exceed docker_memory_mb ({max_mem}) for {id}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn configured(&self) -> &[SupervisorAccount] {
        self.accounts.as_deref().unwrap_or_default()
    }

    pub(super) fn effective(&self, dir: &Directory) -> BTreeMap<String, Grant> {
        let mut all = self
            .configured()
            .iter()
            .map(|a| (a.id.clone(), Grant::from_config(a)))
            .collect::<BTreeMap<_, _>>();
        for (id, record) in &dir.records {
            if matches!(record.source, Source::Issued(_)) || all.contains_key(id) {
                let mut grant = record.grant.clone();
                grant.enabled &= !dir.suspended.contains(id);
                all.insert(id.clone(), grant);
            }
        }
        all
    }

    pub(super) fn publish(
        &self,
        engine: &KernelEngine,
        dir: &Directory,
        event: Option<&AuditEvent>,
    ) -> Result<(), crate::StoreError> {
        let accounts = self
            .effective(dir)
            .into_iter()
            .map(|(id, g)| {
                (
                    SupervisorAccount {
                        id,
                        token_env: String::new(),
                        allow_execution: g.allow_execution,
                        group_id: g.group_id,
                        access: g.access,
                        limits: g.limits,
                    },
                    g.enabled,
                )
            })
            .collect();
        let data = event
            .map(|e| -> Result<_, serde_json::Error> {
                Ok((
                    serde_json::to_string(&dir.records)?,
                    serde_json::to_string(&dir.groups)?,
                    e,
                ))
            })
            .transpose()?;
        engine.publish_accounts(accounts, data)
    }

    pub(crate) fn initialize_directory(&self, engine: &KernelEngine) -> Result<(), String> {
        let mut dir = Directory {
            revision: Uuid::new_v4(),
            ..Default::default()
        };
        if let Some(store) = engine.account_store() {
            if let Some(raw) = store.account_directory().map_err(|e| e.to_string())? {
                dir.records = serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid supervisor directory: {e}"))?;
                if !dir.records.is_empty() && !self.has_role(AuthRole::Admin) {
                    return Err(
                        "saved supervisor directory requires an administrator credential".into(),
                    );
                }
            }
            if let Some(raw_groups) = store.supervisor_groups().map_err(|e| e.to_string())? {
                dir.groups = serde_json::from_str(&raw_groups)
                    .map_err(|e| format!("invalid supervisor groups: {e}"))?;
            }
        }
        let mut names = BTreeSet::new();
        let mut hashes: BTreeSet<_> = self.credentials.iter().map(|(h, _)| *h).collect();
        for hash in self.registry.read().unwrap().issued_hashes() {
            if !hashes.insert(hash) {
                return Err("duplicate saved node credential".into());
            }
        }
        for (id, rec) in &dir.records {
            if !valid_id(id) || !names.insert(id.to_ascii_lowercase()) {
                return Err(format!(
                    "invalid, reserved or duplicate saved supervisor {id}"
                ));
            }
            let base = self
                .configured()
                .iter()
                .find(|a| a.id.eq_ignore_ascii_case(id));
            match rec.source {
                Source::Issued(hash) => {
                    if base.is_some() || !hashes.insert(hash) {
                        return Err(format!("duplicate identity or credential for {id}"));
                    }
                }
                Source::Configured(hash) => {
                    if base.is_some_and(|a| a.id != *id) {
                        return Err(format!("ambiguous supervisor spelling for {id}"));
                    }
                    if base.is_none_or(|a| fingerprint(a) != hash) {
                        dir.suspended.insert(id.clone());
                    }
                }
            }
            let g = &rec.grant;
            if self
                .validate_grant(id, g.allow_execution, &g.access, &g.limits)
                .is_err()
            {
                dir.suspended.insert(id.clone());
            }
        }
        if self.accounts.is_some() || !dir.records.is_empty() {
            self.publish(engine, &dir, None)
                .map_err(|e| e.to_string())?;
        }
        engine.flush_governance();
        *self.directory.write().unwrap() = dir;
        Ok(())
    }

    pub(super) fn view(&self, dir: &Directory) -> Value {
        let accounts = self.effective(dir).into_iter().map(|(id, grant)| {
            let source = match dir.records.get(&id).map(|r| &r.source) {
                Some(Source::Issued(_)) => "issued",
                Some(Source::Configured(_)) => "override",
                None => "config",
            };
            json!({"id":id, "source":source, "suspended":dir.suspended.contains(&id), "grant":grant})
        }).collect::<Vec<_>>();
        let groups: Vec<Value> = dir
            .groups
            .values()
            .map(|g| json!({"id": g.id, "name": g.name, "description": g.description}))
            .collect();
        json!({"revision":dir.revision, "nodes": self.node_names(), "accounts":accounts, "groups": groups})
    }

    pub(crate) fn directory_view(&self) -> Value {
        self.view(&self.directory.read().unwrap())
    }

    pub(crate) fn change_account(
        &self,
        engine: &KernelEngine,
        change: AccountChange,
    ) -> Result<Value, DirectoryError> {
        use AccountChange::*;
        use DirectoryError::*;
        let (id, revision, action) = match &change {
            Create { id, revision, .. } => (id.clone(), *revision, "create"),
            Update { id, revision, .. } => (id.clone(), *revision, "update"),
            Reset { id, revision } => (id.clone(), *revision, "reset"),
            Rotate { id, revision } => (id.clone(), *revision, "rotate"),
        };
        let mut current = self.directory.write().unwrap();
        if current.revision != revision {
            return Err(Conflict);
        }
        if !valid_id(&id) {
            return Err(Invalid("用户 ID 无效或为系统保留名称".into()));
        }
        let mut next = current.clone();
        let base = self.configured().iter().find(|a| a.id == id);
        let mut token = None;
        if let Create { grant, .. } | Update { grant, .. } = &change {
            self.validate_grant(&id, grant.allow_execution, &grant.access, &grant.limits)
                .map_err(Invalid)?;
        }
        match change {
            Create { grant, .. } => {
                if self
                    .credentials
                    .iter()
                    .any(|(_, p)| p.user_id().eq_ignore_ascii_case(&id))
                    || next.records.keys().any(|s| s.eq_ignore_ascii_case(&id))
                    || engine.owns_history(&id)
                {
                    return Err(Invalid("该 ID 已存在或关联历史数据，请换一个 ID".into()));
                }
                let (source, secret) = issue();
                token = Some(secret);
                next.records.insert(id.clone(), Record { grant, source });
            }
            Update { grant, .. } => {
                let source = if let Some(a) = base {
                    Source::Configured(fingerprint(a))
                } else {
                    next.records
                        .get(&id)
                        .filter(|r| matches!(r.source, Source::Issued(_)))
                        .ok_or_else(|| Invalid("用户不存在".into()))?
                        .source
                        .clone()
                };
                next.records.insert(id.clone(), Record { grant, source });
            }
            Rotate { .. } => {
                let record = next
                    .records
                    .get_mut(&id)
                    .filter(|r| matches!(r.source, Source::Issued(_)))
                    .ok_or_else(|| Invalid("仅可重置由控制台签发的令牌".into()))?;
                let (source, secret) = issue();
                record.source = source;
                token = Some(secret);
            }
            Reset { .. } => {
                if base.is_none() || next.records.remove(&id).is_none() {
                    return Err(Invalid("该账号没有可恢复的配置".into()));
                }
            }
        }
        if action != "rotate" {
            next.suspended.remove(&id);
        }
        next.revision = Uuid::new_v4();
        next.generations.insert(id.clone(), next.revision);
        let before = self.effective(&current);
        let after = self.effective(&next);
        let event = AuditEvent::SupervisorAccountChanged {
            enabled: after.get(&id).is_some_and(|g| g.enabled),
            changes: (action != "rotate")
                .then(|| json!({"before":before.get(&id), "after":after.get(&id)})),
            user_id: id,
            action: action.into(),
            revision: next.revision,
        };
        self.publish(engine, &next, Some(&event)).map_err(|e| {
            tracing::error!("account directory write failed: {e}");
            Storage
        })?;
        *current = next;
        let mut response = self.view(&current);
        if let Some(token) = token {
            response["token"] = json!(token);
        }
        drop(current);
        engine.schedule_ready_tasks();
        Ok(response)
    }
}

#[cfg(test)]
mod tests;
