//! Permission groups and reusable grant templates for batch Supervisor management.
use super::directory::{valid_id, Directory, DirectoryError, Grant, Record, Source};
use super::AuthPolicy;
use crate::KernelEngine;
use aimp_model::SupervisorLimits;
use aimp_proto::{AuditEvent, WorkerAccess};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct GroupTemplate {
    pub allow_execution: bool,
    pub access: WorkerAccess,
    pub limits: SupervisorLimits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub template: GroupTemplate,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GroupChange {
    Create {
        id: String,
        name: String,
        #[serde(default)]
        description: String,
        revision: Uuid,
        template: GroupTemplate,
    },
    Update {
        id: String,
        name: String,
        #[serde(default)]
        description: String,
        revision: Uuid,
        template: GroupTemplate,
        #[serde(default)]
        sync_members: bool,
    },
    Delete {
        id: String,
        revision: Uuid,
    },
    Apply {
        id: String,
        revision: Uuid,
        #[serde(default)]
        user_ids: Vec<String>,
        #[serde(default = "default_true")]
        assign_group: bool,
    },
    BatchStatus {
        revision: Uuid,
        user_ids: Vec<String>,
        enabled: bool,
    },
}

fn default_true() -> bool {
    true
}

fn builtin_presets() -> Vec<Value> {
    vec![
        json!({
            "id": "model-research",
            "name": "模型调研组（无执行）",
            "description": "仅允许调用模型 API，禁止代码与命令执行，限制 512 MiB NAS 空间。",
            "template": GroupTemplate {
                allow_execution: false,
                access: WorkerAccess::default(),
                limits: SupervisorLimits {
                    max_concurrent: Some(2),
                    priority: 0,
                    max_storage_bytes: Some(512 * 1024 * 1024),
                    ..Default::default()
                },
            }
        }),
        json!({
            "id": "dev-sandbox",
            "name": "受控研发组（隔离工作区）",
            "description": "允许在账号独立工作区执行代码与命令，中等优先级，2 GiB NAS 空间上限。",
            "template": GroupTemplate {
                allow_execution: true,
                access: WorkerAccess {
                    external_workspaces: false,
                    ..Default::default()
                },
                limits: SupervisorLimits {
                    max_concurrent: Some(2),
                    priority: 20,
                    max_storage_bytes: Some(2 * 1024 * 1024 * 1024),
                    ..Default::default()
                },
            }
        }),
        json!({
            "id": "core-priority",
            "name": "核心主力组（算力预留）",
            "description": "高优先级调度并预留 1 个集群槽位，保障关键任务随时可跑，10 GiB NAS 空间上限。",
            "template": GroupTemplate {
                allow_execution: true,
                access: WorkerAccess {
                    external_workspaces: false,
                    ..Default::default()
                },
                limits: SupervisorLimits {
                    max_concurrent: Some(4),
                    priority: 80,
                    reserved_slots: Some(1),
                    max_storage_bytes: Some(10 * 1024 * 1024 * 1024),
                    ..Default::default()
                },
            }
        }),
    ]
}

impl AuthPolicy {
    pub(crate) fn groups_view(&self) -> Value {
        let dir = self.directory.read().unwrap();
        self.render_groups_view(&dir)
    }

    pub(super) fn render_groups_view(&self, dir: &Directory) -> Value {
        let effective = self.effective(dir);
        let mut members_by_group: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (uid, grant) in &effective {
            if let Some(gid) = &grant.group_id {
                members_by_group
                    .entry(gid.clone())
                    .or_default()
                    .push(uid.clone());
            }
        }
        let groups: Vec<Value> = dir
            .groups
            .values()
            .map(|g| {
                let members = members_by_group.get(&g.id).cloned().unwrap_or_default();
                json!({
                    "id": g.id,
                    "name": g.name,
                    "description": g.description,
                    "template": g.template,
                    "members": members,
                    "member_count": members.len(),
                })
            })
            .collect();
        json!({
            "revision": dir.revision,
            "groups": groups,
            "members_by_group": members_by_group,
            "builtin_presets": builtin_presets(),
        })
    }

    pub(crate) fn change_group(
        &self,
        engine: &KernelEngine,
        change: GroupChange,
    ) -> Result<Value, DirectoryError> {
        use DirectoryError::*;
        use GroupChange::*;

        let mut current = self.directory.write().unwrap();
        let revision = match &change {
            Create { revision, .. }
            | Update { revision, .. }
            | Delete { revision, .. }
            | Apply { revision, .. }
            | BatchStatus { revision, .. } => *revision,
        };
        if current.revision != revision {
            return Err(Conflict);
        }

        let mut next = current.clone();
        let mut accounts_touched = false;
        let mut groups_touched = false;
        let mut affected_users: Vec<String> = Vec::new();
        let (group_id, action): (String, &'static str) = match change {
            Create {
                id,
                name,
                description,
                template,
                ..
            } => {
                if !valid_id(&id) {
                    return Err(Invalid("用户组 ID 无效或为系统保留名称".into()));
                }
                if name.trim().is_empty() || name.chars().count() > 64 {
                    return Err(Invalid("用户组名称不能为空且不超过 64 个字符".into()));
                }
                if next.groups.keys().any(|k| k.eq_ignore_ascii_case(&id)) {
                    return Err(Invalid("该用户组 ID 已存在".into()));
                }
                self.validate_grant(
                    &id,
                    template.allow_execution,
                    &template.access,
                    &template.limits,
                )
                .map_err(Invalid)?;
                next.groups.insert(
                    id.clone(),
                    PermissionGroup {
                        id: id.clone(),
                        name: name.trim().to_owned(),
                        description: description.trim().to_owned(),
                        template,
                    },
                );
                groups_touched = true;
                (id, "create")
            }
            Update {
                id,
                name,
                description,
                template,
                sync_members,
                ..
            } => {
                if !next.groups.contains_key(&id) {
                    return Err(Invalid("用户组不存在".into()));
                }
                if name.trim().is_empty() || name.chars().count() > 64 {
                    return Err(Invalid("用户组名称不能为空且不超过 64 个字符".into()));
                }
                self.validate_grant(
                    &id,
                    template.allow_execution,
                    &template.access,
                    &template.limits,
                )
                .map_err(Invalid)?;
                next.groups.insert(
                    id.clone(),
                    PermissionGroup {
                        id: id.clone(),
                        name: name.trim().to_owned(),
                        description: description.trim().to_owned(),
                        template: template.clone(),
                    },
                );
                groups_touched = true;
                if sync_members {
                    let members: Vec<String> = self
                        .effective(&next)
                        .into_iter()
                        .filter(|(_, g)| g.group_id.as_deref() == Some(id.as_str()))
                        .map(|(uid, _)| uid)
                        .collect();
                    for uid in members {
                        self.apply_template_to_user(&mut next, &uid, &template, Some(id.clone()))?;
                        affected_users.push(uid);
                        accounts_touched = true;
                    }
                }
                (id, if sync_members { "update_and_sync" } else { "update" })
            }
            Delete { id, .. } => {
                if next.groups.remove(&id).is_none() {
                    return Err(Invalid("用户组不存在".into()));
                }
                groups_touched = true;
                let members: Vec<String> = self
                    .effective(&next)
                    .into_iter()
                    .filter(|(_, g)| g.group_id.as_deref() == Some(id.as_str()))
                    .map(|(uid, _)| uid)
                    .collect();
                for uid in members {
                    self.detach_user_group(&mut next, &uid)?;
                    affected_users.push(uid);
                    accounts_touched = true;
                }
                (id, "delete")
            }
            Apply {
                id,
                user_ids,
                assign_group,
                ..
            } => {
                let Some(group) = next.groups.get(&id).cloned() else {
                    return Err(Invalid("用户组不存在".into()));
                };
                self.validate_grant(
                    &id,
                    group.template.allow_execution,
                    &group.template.access,
                    &group.template.limits,
                )
                .map_err(Invalid)?;
                let targets: Vec<String> = if user_ids.is_empty() {
                    self.effective(&next)
                        .into_iter()
                        .filter(|(_, g)| g.group_id.as_deref() == Some(id.as_str()))
                        .map(|(uid, _)| uid)
                        .collect()
                } else {
                    user_ids
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                };
                if targets.is_empty() {
                    return Err(Invalid("请至少选择一个目标 Supervisor 用户".into()));
                }
                for uid in targets {
                    let group_tag = if assign_group { Some(id.clone()) } else { None };
                    self.apply_template_to_user(&mut next, &uid, &group.template, group_tag)?;
                    affected_users.push(uid);
                    accounts_touched = true;
                }
                (id, "apply_template")
            }
            BatchStatus {
                user_ids, enabled, ..
            } => {
                let targets: Vec<String> = user_ids
                    .into_iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if targets.is_empty() {
                    return Err(Invalid("请至少选择一个目标 Supervisor 用户".into()));
                }
                for uid in targets {
                    self.set_user_enabled(&mut next, &uid, enabled)?;
                    affected_users.push(uid);
                    accounts_touched = true;
                }
                (
                    "_batch".into(),
                    if enabled {
                        "batch_enable"
                    } else {
                        "batch_disable"
                    },
                )
            }
        };

        next.revision = Uuid::new_v4();
        for uid in &affected_users {
            next.generations.insert(uid.clone(), next.revision);
            next.suspended.remove(uid);
        }

        if groups_touched {
            let group_json = serde_json::to_string(&next.groups).map_err(|_| Storage)?;
            if let Some(store) = engine.account_store() {
                store.save_supervisor_groups(&group_json).map_err(|e| {
                    tracing::error!("supervisor groups write failed: {e}");
                    Storage
                })?;
            }
        }
        if accounts_touched {
            let dir_json = serde_json::to_string(&next.records).map_err(|_| Storage)?;
            self.publish(engine, &next, Some(&dir_json)).map_err(|e| {
                tracing::error!("account directory batch write failed: {e}");
                Storage
            })?;
        }

        *current = next;
        if let Err(e) = engine.audit().append(
            None,
            None,
            "admin",
            AuditEvent::PermissionGroupChanged {
                group_id,
                action: action.into(),
                affected_users: affected_users.clone(),
                revision: current.revision,
            },
        ) {
            tracing::warn!("permission group audit failed: {e}");
        }

        let mut response = self.render_groups_view(&current);
        response["directory"] = self.view(&current);
        response["affected_users"] = json!(affected_users);
        drop(current);
        if accounts_touched {
            engine.schedule_ready_tasks();
        }
        Ok(response)
    }

    fn resolve_mutable_record(
        &self,
        dir: &Directory,
        uid: &str,
    ) -> Result<(Source, Grant), DirectoryError> {
        if let Some(rec) = dir.records.get(uid) {
            return Ok((rec.source.clone(), rec.grant.clone()));
        }
        if let Some(base) = self.configured().iter().find(|a| a.id == uid) {
            return Ok((
                Source::Configured(super::directory::fingerprint(base)),
                Grant::from_config(base),
            ));
        }
        Err(DirectoryError::Invalid(format!("用户 {uid} 不存在")))
    }

    fn apply_template_to_user(
        &self,
        dir: &mut Directory,
        uid: &str,
        template: &GroupTemplate,
        assign_group: Option<String>,
    ) -> Result<(), DirectoryError> {
        let (source, existing) = self.resolve_mutable_record(dir, uid)?;
        let group_id = assign_group.or(existing.group_id);
        let grant = Grant {
            enabled: existing.enabled,
            allow_execution: template.allow_execution,
            group_id,
            access: template.access.clone(),
            limits: template.limits.clone(),
        };
        dir.records
            .insert(uid.to_owned(), Record { source, grant });
        Ok(())
    }

    fn detach_user_group(&self, dir: &mut Directory, uid: &str) -> Result<(), DirectoryError> {
        let (source, mut grant) = self.resolve_mutable_record(dir, uid)?;
        grant.group_id = None;
        dir.records
            .insert(uid.to_owned(), Record { source, grant });
        Ok(())
    }

    fn set_user_enabled(
        &self,
        dir: &mut Directory,
        uid: &str,
        enabled: bool,
    ) -> Result<(), DirectoryError> {
        let (source, mut grant) = self.resolve_mutable_record(dir, uid)?;
        grant.enabled = enabled;
        dir.records
            .insert(uid.to_owned(), Record { source, grant });
        Ok(())
    }
}
