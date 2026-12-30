//! Local operations policies. Persist changes together with their audit outbox entries.
use super::{vault, ControlPlaneBackupInfo, KernelEngine, KernelError, SqliteStateStore};
use aimp_proto::AuditEvent;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    filename: String,
    sha256: String,
    at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Policy {
    revision: Uuid,
    interval_hours: Option<u32>,
    keep_last: usize,
    worker_version: Option<String>,
    history: Vec<Receipt>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            revision: Uuid::nil(),
            interval_hours: None,
            keep_last: 7,
            worker_version: None,
            history: vec![],
        }
    }
}
impl Policy {
    fn validate(&self) -> Result<(), String> {
        if !(1..=365).contains(&self.keep_last)
            || self.interval_hours.is_some_and(|h| !(1..=720).contains(&h))
        {
            return Err("间隔须为 1–720 小时，保留份数须为 1–365".into());
        }
        if let Some(v) = &self.worker_version {
            let version = semver::Version::parse(v).map_err(|_| "版本格式应为 1.2.3")?;
            if !version.pre.is_empty() || !version.build.is_empty() || v.len() > 48 {
                return Err("仅接受正式发布的三段版本号".into());
            }
        }
        Ok(())
    }
    fn next(&self) -> Option<DateTime<Utc>> {
        self.interval_hours.map(|h| {
            self.history
                .first()
                .and_then(|r| r.at.checked_add_signed(Duration::hours(h.into())))
                .unwrap_or_else(Utc::now)
        })
    }
}

#[derive(Default)]
struct State {
    policy: Policy,
    failure: Option<(DateTime<Utc>, String)>,
}
#[derive(Default)]
pub(super) struct Operations {
    state: Mutex<State>,
    auto: tokio::sync::Mutex<()>,
    pub(super) writer: tokio::sync::Mutex<()>,
}
impl Operations {
    pub(super) fn load(store: &SqliteStateStore) -> Result<Self, KernelError> {
        let ops = Self::default();
        if let Some(raw) = store.operation_policy()? {
            let policy: Policy = serde_json::from_str(&raw).map_err(crate::StoreError::from)?;
            policy.validate().map_err(KernelError::InvalidConfig)?;
            ops.state.lock().unwrap().policy = policy;
        }
        Ok(ops)
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    Backup {
        revision: Uuid,
        enabled: bool,
        interval_hours: u32,
        keep_last: usize,
    },
    Workers {
        revision: Uuid,
        version: String,
    },
}

impl KernelEngine {
    pub(crate) fn operations_view(&self) -> Value {
        let state = self.inner.operations.state.lock().unwrap();
        let p = &state.policy;
        let next = p.next().map(|d| {
            state
                .failure
                .as_ref()
                .map_or(d, |(at, _)| d.max(*at + Duration::minutes(5)))
        });
        json!({"revision":p.revision,"worker_version":p.worker_version, "kernel_version":env!("CARGO_PKG_VERSION"),
            "backup":{"enabled":p.interval_hours.is_some(),"interval_hours":p.interval_hours.unwrap_or(24),
            "keep_last":p.keep_last,"key_ready":vault::key().is_ok(),"retained":p.history.len(),
            "last_success":p.history.first().map(|r|r.at),"next_run":next,
            "last_error":state.failure.as_ref().map(|(_,e)|e), "running":self.inner.operations.auto.try_lock().is_err()}})
    }
    fn save_policy(&self, p: &Policy, actor: &str, summary: String) -> Result<(), KernelError> {
        let raw = serde_json::to_string(p).map_err(crate::StoreError::from)?;
        self.persist_governance(
            &[("operations_v1", &raw)],
            &[],
            actor,
            &AuditEvent::ConfigChanged {
                section: "operations".into(),
                summary: format!("{summary} [{}]", Uuid::new_v4()),
            },
        )?;
        Ok(())
    }
    pub(crate) fn change_operations(&self, change: Change, actor: &str) -> Result<(), String> {
        if self.supervisor.is_some() {
            return Err("需要管理员权限".into());
        }
        let _guard = self
            .inner
            .operations
            .auto
            .try_lock()
            .map_err(|_| "正在自动备份，请稍后重试")?;
        let mut state = self.inner.operations.state.lock().unwrap();
        let mut next = state.policy.clone();
        let (revision, summary, backup) = match change {
            Change::Backup {
                revision,
                enabled,
                interval_hours,
                keep_last,
            } => {
                if enabled {
                    vault::key()?;
                }
                next.interval_hours = enabled.then_some(interval_hours);
                next.keep_last = keep_last;
                (revision,format!("backup enabled={enabled} interval_hours={interval_hours} keep_last={keep_last}"),true)
            }
            Change::Workers { revision, version } => {
                let v = version.trim();
                next.worker_version = (!v.is_empty()).then(|| v.to_owned());
                (revision, format!("worker version={v}"), false)
            }
        };
        if revision != next.revision {
            return Err("设置已变更，请刷新后重试".into());
        }
        next.validate()?;
        next.revision = Uuid::new_v4();
        self.save_policy(&next, actor, summary)
            .map_err(|e| e.to_string())?;
        state.policy = next;
        if backup {
            state.failure = None;
        }
        Ok(())
    }

    pub(super) fn automatic_backup_failed(&self)->bool{
        let state=self.inner.operations.state.lock().unwrap();
        state.policy.interval_hours.is_some() && state.failure.is_some()
    }
    pub(super) fn automatic_backup_due(&self) -> bool {
        let state = self.inner.operations.state.lock().unwrap();
        let now = Utc::now();
        state
            .failure
            .as_ref()
            .is_none_or(|(at, _)| now >= *at + Duration::minutes(5))
            && state.policy.next().is_some_and(|d| d <= Utc::now())
    }

    pub(crate) async fn run_automatic_backup(
        &self,
        actor: &str,
    ) -> Result<ControlPlaneBackupInfo, String> {
        if self.supervisor.is_some() {
            return Err("需要管理员权限".into());
        }
        let _run = self
            .inner
            .operations
            .auto
            .try_lock()
            .map_err(|_| "已有自动备份正在运行")?;
        if self
            .inner
            .operations
            .state
            .lock()
            .unwrap()
            .policy
            .interval_hours
            .is_none()
        {
            return Err("尚未启用自动备份".into());
        }
        if actor == "scheduler" && !self.automatic_backup_due() {
            return Err("尚未到达备份时间".into());
        }
        let result = async {
            let key = vault::key()?;
            let info = self
                .write_backup(false, Some("自动备份".into()), actor, Some(key), true)
                .await
                .map_err(|e| e.to_string())?;
            self.rotate_auto(&info, &key, actor)?;
            Ok::<_, String>(info)
        }
        .await;
        self.inner.operations.state.lock().unwrap().failure =
            result.as_ref().err().map(|e| (Utc::now(), e.clone()));
        result
    }

    fn rotate_auto(
        &self,
        info: &ControlPlaneBackupInfo,
        key: &[u8; 32],
        actor: &str,
    ) -> Result<(), String> {
        let mut p = self.inner.operations.state.lock().unwrap().policy.clone();
        let receipt = Receipt {
            filename: info.filename.clone(),
            sha256: info.sha256.clone(),
            at: info.created_at,
        };
        let read_verified = |r: &Receipt| -> Result<(), String> {
            if !r.filename.starts_with("aimp-backup-auto-") || !r.filename.ends_with(".aimpbak") {
                return Err("不属于自动备份".into());
            }
            let bytes = self
                .read_control_plane_backup_bytes(&r.filename)
                .map_err(|e| e.to_string())?;
            if format!("{:x}", Sha256::digest(&bytes)) != r.sha256 {
                return Err("磁盘副本摘要已变更".into());
            }
            vault::open(&bytes, key)?;
            Ok(())
        };
        read_verified(&receipt)?;
        p.history.insert(0, receipt);
        let mut expired = Vec::new();
        if p.history.len() > p.keep_last {
            expired = p.history.split_off(p.keep_last);
        }
        let mut removed = 0;
        let mut skipped = 0;
        for r in expired {
            if read_verified(&r).is_err() {
                skipped += 1;
                continue;
            }
            match std::fs::remove_file(self.backup_directory().join(&r.filename)) {
                Ok(()) => removed += 1,
                Err(_) => {
                    skipped += 1;
                    p.history.push(r);
                }
            }
        }
        self.save_policy(
            &p,
            actor,
            format!(
                "automatic backup {}, removed={removed}, protected_or_failed={skipped}",
                info.filename
            ),
        )
        .map_err(|e| e.to_string())?;
        self.inner.operations.state.lock().unwrap().policy = p;
        if skipped > 0 {
            self.push_log(
                None,
                None,
                "backup",
                format!("轮换跳过或未能删除 {skipped} 个历史备份，请检查备份目录"),
            );
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerPoll {
    pub id: Uuid,
    pub ready: Option<String>,
}

impl KernelEngine {
    // Only the bound worker may stop dispatch to its own live session. Expire the
    // hold automatically if the launcher disappears before restarting its child.
    pub(crate) fn worker_poll(&self, name: &str, req: WorkerPoll) -> Option<Value> {
        let _schedule = self.inner.schedule_lock.lock().unwrap();
        if self.inner.registry.read().unwrap().disabled(name) {
            return None;
        }
        let target = self
            .inner
            .operations
            .state
            .lock()
            .unwrap()
            .policy
            .worker_version
            .clone();
        let prefix = format!("{name}:managed-{}@", req.id);
        let mut nodes = self.inner.nodes.write().unwrap();
        let worker = nodes.values_mut().find(|n| {
            n.info.online && n.bound && n.info.name == name && n.info.node_id.starts_with(&prefix)
        });
        let Some(n) = worker else {
            return Some(json!({"target":target,"registered":false,"restart":false}));
        };
        let current = n.info.worker_version.as_deref();
        let ready = req
            .ready
            .as_deref()
            .zip(target.as_deref())
            .is_some_and(|(v, t)| {
                v == t
                    && current
                        .and_then(|c| semver::Version::parse(c).ok())
                        .is_some_and(|c| semver::Version::parse(t).is_ok_and(|v| v > c))
            });
        let mut restart = false;
        if ready {
            n.upgrade_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(90));
            restart = n.info.metrics.active_processes == 0
                && !self.inner.processes.read().unwrap().values().any(|p| {
                    p.node_id.as_deref() == Some(&n.info.node_id)
                        && !p.state.is_terminal()
                        && p.state != aimp_proto::ProcessState::PausedQuota
                });
        } else if target.is_none() || req.ready.is_some() {
            n.upgrade_until = None;
        }
        Some(json!({"target":target,"registered":true,"current":current,"restart":restart}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_supervisor::AuditLedger;
    #[tokio::test]
    async fn automatic_rotation_preserves_manual_untracked_and_damaged_archives() {
        let tmp = tempfile::tempdir().unwrap();
        let db = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(db.clone(), AuditLedger::in_memory(), None, "mock").unwrap();
        engine.set_backup_directory(tmp.path());
        assert!(!engine.automatic_backup_due());
        {
            let mut state = engine.inner.operations.state.lock().unwrap();
            state.policy.interval_hours = Some(2);
            state.policy.keep_last = 1;
        }
        assert!(engine.automatic_backup_due());
        let key = [42; 32];
        let auto = || engine.write_backup(false, None, "scheduler", Some(key), true);
        let manual = engine
            .write_backup(false, None, "admin", Some(key), false)
            .await
            .unwrap();
        let other = tmp.path().join("aimp-backup-auto-untracked.aimpbak");
        std::fs::write(&other, b"untracked").unwrap();
        let a = auto().await.unwrap();
        assert!(a.encrypted && a.automatic);
        engine.rotate_auto(&a, &key, "scheduler").unwrap();
        let b = auto().await.unwrap();
        assert!(engine.rotate_auto(&b, &[84; 32], "scheduler").is_err());
        assert!(std::path::Path::new(&a.local_path).exists());
        engine.rotate_auto(&b, &key, "scheduler").unwrap();
        assert!(!std::path::Path::new(&a.local_path).exists());
        std::fs::write(&b.local_path, b"changed").unwrap();
        let c = auto().await.unwrap();
        engine.rotate_auto(&c, &key, "scheduler").unwrap();
        assert!(std::path::Path::new(&manual.local_path).exists());
        assert_eq!(std::fs::read(other).unwrap(), b"untracked");
        assert_eq!(std::fs::read(&b.local_path).unwrap(), b"changed");
        assert_eq!(engine.operations_view()["backup"]["retained"], 1);
        assert!(!engine.automatic_backup_due());
        let restored =
            KernelEngine::from_store(db, AuditLedger::in_memory(), None, "mock").unwrap();
        assert_eq!(restored.operations_view()["backup"]["interval_hours"], 2);
        assert!(!restored.automatic_backup_due());
    }
}
