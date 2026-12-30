//! Policy follows the authenticated node name, while assignments belong to a relay session.
use super::{occupies_slot, KernelEngine, SqliteStateStore, StoreError};
use crate::auth::{AuthRole, Principal};
use aimp_proto::{AuditEvent, ModelTier, NodeInfo, NodeMetrics};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, RwLock};
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Active,
    Maintenance,
    Disabled,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Issued {
    hash: [u8; 32],
    generation: Uuid,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    mode: Mode,
    issued: Option<Issued>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Register {
        name: String,
        revision: Uuid,
    },
    Rotate {
        name: String,
        revision: Uuid,
    },
    SetMode {
        name: String,
        revision: Uuid,
        mode: Mode,
    },
}

#[derive(Debug)]
pub(crate) enum Failure {
    Conflict(&'static str),
    Invalid(&'static str),
    Storage,
}

#[derive(Default)]
pub(crate) struct Registry {
    rules: BTreeMap<String, Rule>,
    revision: Uuid,
    configured: BTreeSet<String>,
    shared: bool,
    latest: BTreeMap<String, NodeInfo>,
}

pub(crate) type SharedRegistry = Arc<RwLock<Registry>>;

pub(crate) struct Admission {
    pub worker_version: Option<String>,
    pub tiers: Vec<ModelTier>,
    pub generation: Option<Uuid>,
    pub bound: bool,
    pub disconnect: Option<oneshot::Sender<()>>,
}

#[derive(Serialize)]
pub(super) struct Sample {
    at: DateTime<Utc>,
    cpu: f32,
    available_mb: u64,
    gpu: Option<f32>,
    active: u32,
}

impl Sample {
    pub(super) fn new(m: &NodeMetrics) -> Self {
        Self {
            at: Utc::now(),
            cpu: m.cpu_usage_pct,
            available_mb: m.free_memory_mb,
            gpu: m.gpu_usage_pct,
            active: m.active_processes,
        }
    }

    pub(super) fn record(history: &mut VecDeque<Self>, m: &NodeMetrics) {
        let point = Self::new(m);
        if history
            .back()
            .is_some_and(|prev| (point.at - prev.at).num_milliseconds() < 1000)
        {
            return;
        }
        if history.len() >= 60 {
            history.pop_front();
        }
        history.push_back(point);
    }
}

impl Registry {
    pub(super) fn restore(
        store: &SqliteStateStore,
        history: Vec<NodeInfo>,
    ) -> Result<SharedRegistry, StoreError> {
        let mut result = Self {
            revision: Uuid::new_v4(),
            ..Self::default()
        };
        if let Some(raw) = store.node_registry()? {
            result.rules = serde_json::from_str(&raw)?;
        }
        for info in history {
            result.remember(info);
        }
        Ok(Arc::new(RwLock::new(result)))
    }

    pub(super) fn remember(&mut self, mut info: NodeInfo) {
        info.online = false;
        if self
            .latest
            .get(&info.name)
            .is_none_or(|old| old.last_heartbeat <= info.last_heartbeat)
        {
            self.latest.insert(info.name.clone(), info);
        }
    }

    pub(crate) fn bind(
        &mut self,
        names: BTreeSet<String>,
        shared: bool,
        admin: bool,
    ) -> Result<(), String> {
        self.configured = names;
        self.shared = shared;
        if self.has_issued() && (!admin || shared) {
            return Err("console-issued nodes require admin authentication and cannot coexist with node_token_env".into());
        }
        let mut seen: BTreeSet<_> = self
            .configured
            .iter()
            .map(|n| n.to_ascii_lowercase())
            .collect();
        for (name, rule) in &self.rules {
            if !aimp_proto::valid_account_name(name)
                || (rule.issued.is_some() && !seen.insert(name.to_ascii_lowercase()))
            {
                return Err(format!("invalid or conflicting node identity: {name}"));
            }
        }
        Ok(())
    }

    pub(crate) fn issued_hashes(&self) -> impl Iterator<Item = [u8; 32]> + '_ {
        self.rules
            .values()
            .filter_map(|r| r.issued.as_ref().map(|i| i.hash))
    }

    pub(crate) fn issued_names(&self) -> impl Iterator<Item = &String> {
        self.rules
            .iter()
            .filter_map(|(name, rule)| rule.issued.as_ref().map(|_| name))
    }

    pub(crate) fn has_issued(&self) -> bool {
        self.issued_names().next().is_some()
    }

    pub(crate) fn identify(&self, digest: &[u8; 32]) -> Option<Principal> {
        self.rules.iter().find_map(|(name, rule)| {
            let issued = rule.issued.as_ref()?;
            if rule.mode == Mode::Disabled || !crate::auth::digest_matches(&issued.hash, digest) {
                return None;
            }
            let mut principal = Principal::new(AuthRole::Node);
            principal.node_name = Some(name.clone());
            principal.generation = Some(issued.generation);
            Some(principal)
        })
    }

    pub(crate) fn disabled(&self, name: &str) -> bool {
        self.rules
            .get(name)
            .is_some_and(|r| r.mode == Mode::Disabled)
    }

    // Re-check after WS upgrade under the dispatch lock, before any keys or tasks are sent.
    pub(super) fn admit(&self, name: &str, permit: &Admission) -> Option<Mode> {
        if !permit.bound && self.has_issued() {
            return None;
        }
        let rule = self.rules.get(name);
        let generation = rule.and_then(|r| r.issued.as_ref().map(|i| i.generation));
        if generation != permit.generation || self.disabled(name) {
            return None;
        }
        Some(rule.map(|r| r.mode).unwrap_or_default())
    }
}

impl KernelEngine {
    pub(crate) fn registry(&self) -> SharedRegistry {
        self.inner.registry.clone()
    }

    // Suppress brief reconnects, intentional downtime and alerts from superseded sessions.
    pub(super) fn notify_lost_node(
        &self,
        name: String,
        id: String,
        orphaned: usize,
        approvals: usize,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        {
            let cfg = self.inner.runtime_config.read().unwrap();
            if !cfg.notifications.enabled || !cfg.notifications.notify_on_node_offline {
                return;
            }
        }
        let engine = self.clone();
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            if !engine.offline_alert_due(&name, &id) {
                return;
            }
            let config = engine.inner.runtime_config.read().unwrap().notifications.clone();
            if !config.enabled || !config.notify_on_node_offline || config.resolve_webhook_url().is_none() {
                return;
            }
            let payload = crate::NotificationPayload {
                event: crate::NotificationEventKind::NodeOffline,
                title: format!("计算节点 {name} 已离线"),
                body: format!("超过 10 秒未重连。断线时有 {orphaned} 个进程等待重新调度，{approvals} 个审批需要人工处理。"),
                link: None,
                timestamp: Utc::now(),
            };
            let result = crate::notifier::send_webhook_notification(&config, &payload).await;
            engine.push_log(None, None, "notify", format!("node offline webhook for {name}, ok={}", result.ok));
        });
    }

    fn offline_alert_due(&self, name: &str, id: &str) -> bool {
        let _schedule = self.inner.schedule_lock.lock().unwrap();
        let registry = self.inner.registry.read().unwrap();
        registry.latest.get(name).is_some_and(|n| n.node_id == id)
            && registry
                .rules
                .get(name)
                .is_none_or(|r| r.mode == Mode::Active)
            && !self
                .inner
                .nodes
                .read()
                .unwrap()
                .values()
                .any(|n| n.info.name == name)
    }

    pub(crate) fn fleet_view(&self) -> Value {
        let _schedule = self.inner.schedule_lock.lock().unwrap();
        let registry = self.inner.registry.read().unwrap();
        let nodes = self.inner.nodes.read().unwrap();
        let mut names = registry.configured.clone();
        names.extend(registry.issued_names().cloned());
        names.extend(nodes.values().map(|n| n.info.name.clone()));
        let mut rows = Vec::new();
        for name in names {
            let rule = registry.rules.get(&name);
            let source = if registry.configured.contains(&name) {
                "config"
            } else if rule.is_some_and(|r| r.issued.is_some()) {
                "issued"
            } else {
                "shared"
            };
            let mut sessions = nodes
                .values()
                .filter(|n| n.info.name == name)
                .collect::<Vec<_>>();
            sessions.sort_by_key(|n| &n.info.node_id);
            let live = sessions
                .iter()
                .map(|n| json!({"info":n.info, "samples":n.samples, "upgrading":n.upgrading()}))
                .collect::<Vec<_>>();
            rows.push(json!({
                "name":name, "source":source, "mode":rule.map(|r| r.mode).unwrap_or_default(),
                "sessions": live, "last_seen":registry.latest.get(&name).map(|n| n.last_heartbeat)
            }));
        }
        json!({"revision":registry.revision, "nodes":rows, "shared":registry.shared,
            "has_unbound_sessions":nodes.values().any(|n| !n.bound)})
    }

    pub(crate) fn fleet_change(&self, command: Command) -> Result<Value, Failure> {
        use Failure::*;
        let (name, revision, mode, action) = match command {
            Command::Register { name, revision } => (name, revision, Mode::Maintenance, "register"),
            Command::Rotate { name, revision } => (name, revision, Mode::Disabled, "rotate"),
            Command::SetMode {
                name,
                revision,
                mode,
            } => (name, revision, mode, "set_mode"),
        };
        if !aimp_proto::valid_account_name(&name) || !aimp_proto::valid_workspace_name(&name) {
            return Err(Invalid(
                "节点名称无效，请使用 1 到 64 位英文字母、数字、点、横线或下划线",
            ));
        }
        let store = self.inner.store.as_ref().ok_or(Storage)?;
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let mut reg = self.inner.registry.write().unwrap();
        if reg.revision != revision {
            return Err(Conflict("节点设置已变化，请刷新后重试"));
        }
        let mut rules = reg.rules.clone();
        let mut token = None;
        let mut nodes = self.inner.nodes.write().unwrap();
        let previous = rules.get(&name);
        let issued = previous.is_some_and(|r| r.issued.is_some());
        if action == "register" {
            if reg.shared || nodes.values().any(|n| !n.bound) {
                return Err(Conflict("请先迁移共享口令并断开未绑定身份的节点"));
            }
            if reg
                .configured
                .iter()
                .chain(rules.keys())
                .any(|id| id.eq_ignore_ascii_case(&name))
                || reg.latest.keys().any(|id| id.eq_ignore_ascii_case(&name))
            {
                return Err(Conflict("节点名称已配置或有历史记录，请使用新名称"));
            }
        } else if !issued && !reg.configured.contains(&name) {
            return Err(Invalid("仅可管理已绑定独立凭据的节点"));
        }
        if action == "rotate" && !(issued && reg.disabled(&name)) {
            return Err(Invalid("仅可轮换已停用的控制台节点令牌"));
        }
        if mode == Mode::Disabled {
            let assigned = self.inner.processes.read().unwrap();
            if nodes.values().filter(|n| n.info.name == name).any(|n| {
                n.info.metrics.active_processes > 0
                    || assigned.values().any(|p| {
                        p.node_id.as_ref() == Some(&n.info.node_id) && occupies_slot(p.state)
                    })
            }) {
                return Err(Conflict(
                    "节点仍有运行任务或待审批进程，请先进入维护模式并等候排空",
                ));
            }
        }
        let rule = rules.entry(name.clone()).or_default();
        rule.mode = mode;
        if action != "set_mode" {
            let raw = format!(
                "aimp_node_{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            );
            rule.issued = Some(Issued {
                hash: Sha256::digest(raw.as_bytes()).into(),
                generation: Uuid::new_v4(),
            });
            token = Some(raw);
        }
        let data = serde_json::to_string(&rules).map_err(|_| Storage)?;
        let revision = Uuid::new_v4();
        let event = AuditEvent::NodePolicyChanged {
            name: name.clone(),
            action: action.into(),
            mode: match mode {
                Mode::Active => "active",
                Mode::Maintenance => "maintenance",
                Mode::Disabled => "disabled",
            }
            .into(),
            revision,
        };
        store
            .save_governance(&[("node_registry_v1", &data)], &[], "admin", &event)
            .map_err(|e| {
                tracing::error!("failed to save node registry: {e}");
                Storage
            })?;
        reg.rules = rules;
        reg.revision = revision;
        // Only idle sessions can be removed here. Running work uses the normal failover path.
        nodes.retain(|_, n| {
            if n.info.name != name {
                return true;
            }
            if mode == Mode::Disabled {
                n.info.online = false;
                reg.remember(n.info.clone());
                if let Some(close) = n.disconnect.take() {
                    let _ = close.send(());
                }
                return false;
            }
            n.info.maintenance = mode == Mode::Maintenance;
            true
        });
        drop(nodes);
        drop(reg);
        self.flush_governance();
        self.push_log(
            None,
            None,
            "kernel",
            format!("node '{name}' policy changed ({action})"),
        );
        drop(schedule);
        if mode == Mode::Active {
            self.schedule_ready_tasks();
        }
        let mut view = self.fleet_view();
        if let Some(raw) = token {
            view["token"] = json!(raw);
        }
        Ok(view)
    }
}

#[cfg(test)]
mod tests;
