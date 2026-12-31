//! Local operations policies. Persist changes together with their audit outbox entries.
use super::{vault, ControlPlaneBackupInfo, KernelEngine, KernelError, SqliteStateStore};
use aimp_proto::{AuditEvent, BudgetLimit};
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

fn default_max_retries() -> u32 {
    BudgetLimit::default().max_retries
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskExecutionPolicy {
    /// Max seconds per task before anti-hang termination (`0` = unlimited).
    pub max_duration_secs: u64,
    /// Max tokens per task (`0` = unlimited).
    pub max_tokens: u64,
    /// Default max turns for `CodingAgent` tasks (`0` = unlimited; Stall Detector remains active).
    pub max_turns: u32,
    /// Repeated identical actions before escalation/termination (`0` = disabled).
    pub max_repeated_actions: u32,
    /// Consecutive dangerous-command rejections before termination (`0` = block without terminating).
    pub max_rejections: u32,
    /// Automatic retry attempts for non-fatal logical/quality failures (`0` = disabled, default 3).
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// Tracks whether an admin explicitly saved custom task limits (used to refresh retried tasks).
    #[serde(default)]
    pub customized: bool,
}

impl Default for TaskExecutionPolicy {
    fn default() -> Self {
        let budget = BudgetLimit::default();
        Self {
            max_duration_secs: budget.max_duration_secs,
            max_tokens: budget.max_tokens,
            max_turns: 12,
            max_repeated_actions: budget.max_repeated_actions,
            max_rejections: budget.max_rejections,
            max_retries: budget.max_retries,
            customized: false,
        }
    }
}

impl TaskExecutionPolicy {
    pub fn to_budget_limit(&self) -> BudgetLimit {
        BudgetLimit {
            max_tokens: self.max_tokens,
            max_duration_secs: self.max_duration_secs,
            max_repeated_actions: self.max_repeated_actions,
            max_rejections: self.max_rejections,
            max_retries: self.max_retries,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.max_duration_secs > 604_800 {
            return Err("单任务防卡死超时须为 0（无上限）或 1–604800 秒（7 天）".into());
        }
        if self.max_tokens > 100_000_000 {
            return Err("单任务 Token 上限须为 0（无上限）或不超过 100,000,000".into());
        }
        if self.max_turns > 1_000 {
            return Err("CodingAgent 最大轮次须为 0（无上限）或 1–1000 轮".into());
        }
        if self.max_repeated_actions > 100 {
            return Err("重复动作熔断阈值须为 0（关闭）或 1–100 次".into());
        }
        if self.max_rejections > 100 {
            return Err("安全拒绝熔断阈值须为 0（仅拦截）或 1–100 次".into());
        }
        if self.max_retries > 20 {
            return Err("逻辑失败自动重试次数须为 0–20 次".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Policy {
    revision: Uuid,
    interval_hours: Option<u32>,
    keep_last: usize,
    worker_version: Option<String>,
    history: Vec<Receipt>,
    #[serde(default)]
    task_limits: TaskExecutionPolicy,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            revision: Uuid::nil(),
            interval_hours: None,
            keep_last: 7,
            worker_version: None,
            history: vec![],
            task_limits: TaskExecutionPolicy::default(),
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
        self.task_limits.validate()?;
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
    TaskLimits {
        revision: Uuid,
        max_duration_secs: u64,
        max_tokens: u64,
        max_turns: u32,
        max_repeated_actions: u32,
        max_rejections: u32,
        #[serde(default = "default_max_retries")]
        max_retries: u32,
    },
}

impl KernelEngine {
    pub fn task_execution_policy(&self) -> TaskExecutionPolicy {
        self.inner
            .operations
            .state
            .lock()
            .unwrap()
            .policy
            .task_limits
            .clone()
    }

    pub(crate) fn operations_view(&self) -> Value {
        let state = self.inner.operations.state.lock().unwrap();
        let p = &state.policy;
        let next = p.next().map(|d| {
            state
                .failure
                .as_ref()
                .map_or(d, |(at, _)| d.max(*at + Duration::minutes(5)))
        });
        json!({
            "revision": p.revision,
            "worker_version": p.worker_version,
            "kernel_version": env!("CARGO_PKG_VERSION"),
            "task_limits": {
                "max_duration_secs": p.task_limits.max_duration_secs,
                "max_tokens": p.task_limits.max_tokens,
                "max_turns": p.task_limits.max_turns,
                "max_repeated_actions": p.task_limits.max_repeated_actions,
                "max_rejections": p.task_limits.max_rejections,
                "max_retries": p.task_limits.max_retries,
            },
            "backup": {
                "enabled": p.interval_hours.is_some(),
                "interval_hours": p.interval_hours.unwrap_or(24),
                "keep_last": p.keep_last,
                "key_ready": vault::key().is_ok(),
                "retained": p.history.len(),
                "last_success": p.history.first().map(|r| r.at),
                "next_run": next,
                "last_error": state.failure.as_ref().map(|(_, e)| e),
                "running": self.inner.operations.auto.try_lock().is_err()
            }
        })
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
            Change::TaskLimits {
                revision,
                max_duration_secs,
                max_tokens,
                max_turns,
                max_repeated_actions,
                max_rejections,
                max_retries,
            } => {
                next.task_limits = TaskExecutionPolicy {
                    max_duration_secs,
                    max_tokens,
                    max_turns,
                    max_repeated_actions,
                    max_rejections,
                    max_retries,
                    customized: true,
                };
                (
                    revision,
                    format!(
                        "task_limits max_duration_secs={max_duration_secs} max_tokens={max_tokens} max_turns={max_turns} max_repeated_actions={max_repeated_actions} max_rejections={max_rejections} max_retries={max_retries}"
                    ),
                    false,
                )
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

    #[test]
    fn task_limits_support_unlimited_zero_and_persist_across_restarts() {
        let db = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(db.clone(), AuditLedger::in_memory(), None, "mock").unwrap();

        let initial = engine.operations_view();
        assert_eq!(initial["task_limits"]["max_duration_secs"], 1800);
        assert_eq!(initial["task_limits"]["max_tokens"], 0);
        assert_eq!(initial["task_limits"]["max_turns"], 12);
        let rev: Uuid = serde_json::from_value(initial["revision"].clone()).unwrap();

        // Update all guardrails to unlimited (0).
        engine
            .change_operations(
                Change::TaskLimits {
                    revision: rev,
                    max_duration_secs: 0,
                    max_tokens: 0,
                    max_turns: 0,
                    max_repeated_actions: 0,
                    max_rejections: 0,
                    max_retries: 5,
                },
                "admin",
            )
            .unwrap();

        let updated = engine.task_execution_policy();
        assert_eq!(updated.max_duration_secs, 0);
        assert_eq!(updated.max_tokens, 0);
        assert_eq!(updated.max_turns, 0);
        assert_eq!(updated.max_repeated_actions, 0);
        assert_eq!(updated.max_rejections, 0);
        assert_eq!(updated.max_retries, 5);
        assert!(updated.customized);

        // Stale revision must be rejected.
        assert!(engine
            .change_operations(
                Change::TaskLimits {
                    revision: rev,
                    max_duration_secs: 600,
                    max_tokens: 0,
                    max_turns: 12,
                    max_repeated_actions: 3,
                    max_rejections: 3,
                    max_retries: 3,
                },
                "admin",
            )
            .is_err());

        // Reloading from SQLite restores persisted unlimited task limits.
        let restored =
            KernelEngine::from_store(db, AuditLedger::in_memory(), None, "mock").unwrap();
        let restored_limits = restored.task_execution_policy();
        assert_eq!(restored_limits, updated);
        assert_eq!(restored.operations_view()["task_limits"]["max_duration_secs"], 0);
        assert_eq!(restored.operations_view()["task_limits"]["max_turns"], 0);
    }

    #[tokio::test]
    async fn custom_unlimited_task_limits_flow_into_planned_goals_and_resumed_tasks() {
        let db = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(db, AuditLedger::in_memory(), None, "mock").unwrap();

        // First plan a goal under default limits (1800s, 12 turns).
        let first = engine
            .plan_and_run_goal(crate::GoalPlanRequest {
                goal: "Build modular demo".into(),
                title: Some("first".into()),
                autonomy: aimp_proto::AutonomyMode::FullAuto,
                max_squads: Some(2),
                workspace_dir: Some("C:/tmp/demo".into()),
                auto_dispatch: true,
            })
            .await
            .unwrap();
        let first_pid = first.processes[0].process_id;
        let orig_unit = engine
            .inner
            .task_units
            .read()
            .unwrap()
            .get(&first_pid)
            .cloned()
            .unwrap();
        assert_eq!(orig_unit.budget.max_duration_secs, 1800);

        // Simulate failure then switch policy to unlimited (0).
        engine
            .kill_process(first_pid, "duration budget exceeded")
            .unwrap();
        let rev: Uuid =
            serde_json::from_value(engine.operations_view()["revision"].clone()).unwrap();
        engine
            .change_operations(
                Change::TaskLimits {
                    revision: rev,
                    max_duration_secs: 0,
                    max_tokens: 0,
                    max_turns: 0,
                    max_repeated_actions: 0,
                    max_rejections: 0,
                    max_retries: 4,
                },
                "admin",
            )
            .unwrap();

        // 1. Retrying the previously killed task inherits unlimited budget & turns.
        engine.resume_process(first_pid).unwrap();
        let resumed_unit = engine
            .inner
            .task_units
            .read()
            .unwrap()
            .get(&first_pid)
            .cloned()
            .unwrap();
        assert_eq!(resumed_unit.budget.max_duration_secs, 0);
        assert_eq!(resumed_unit.budget.max_tokens, 0);
        if let aimp_proto::WorkerKind::CodingAgent { max_turns, .. } = resumed_unit.worker {
            assert_eq!(max_turns, 0);
        }

        // 2. Newly planned goals automatically inherit unlimited budget & turns.
        let second = engine
            .plan_and_run_goal(crate::GoalPlanRequest {
                goal: "Build second modular demo".into(),
                title: Some("second".into()),
                autonomy: aimp_proto::AutonomyMode::FullAuto,
                max_squads: Some(2),
                workspace_dir: Some("C:/tmp/demo2".into()),
                auto_dispatch: true,
            })
            .await
            .unwrap();
        let second_unit = engine
            .inner
            .task_units
            .read()
            .unwrap()
            .get(&second.processes[0].process_id)
            .cloned()
            .unwrap();
        assert_eq!(second_unit.budget.max_duration_secs, 0);
        assert_eq!(second_unit.budget.max_repeated_actions, 0);
        assert_eq!(second_unit.budget.max_rejections, 0);
        if let aimp_proto::WorkerKind::CodingAgent { max_turns, .. } = second_unit.worker {
            assert_eq!(max_turns, 0);
        }
    }

    #[tokio::test]
    async fn non_fatal_failure_auto_retries_and_fatal_error_fails_immediately() {
        let db = SqliteStateStore::in_memory().unwrap();
        let engine =
            KernelEngine::from_store(db, AuditLedger::in_memory(), None, "mock").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        engine.register_node(
            "n1".into(),
            "n1".into(),
            aimp_proto::NodeCapabilities {
                supports_workspace_sync: true,
                supports_worker_limits: true,
                worker_models: Some(Default::default()),
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu_cores: 4,
                memory_mb: 8192,
                gpu_count: 0,
                runtimes: vec![aimp_proto::RuntimeKind::HostProcess],
                labels: Default::default(),
            },
            aimp_proto::NodeMetrics::default(),
            tx,
        );

        let rev: Uuid =
            serde_json::from_value(engine.operations_view()["revision"].clone()).unwrap();
        engine
            .change_operations(
                Change::TaskLimits {
                    revision: rev,
                    max_duration_secs: 1800,
                    max_tokens: 0,
                    max_turns: 12,
                    max_repeated_actions: 3,
                    max_rejections: 3,
                    max_retries: 2,
                },
                "admin",
            )
            .unwrap();

        let proj = engine
            .start_milestone_project(crate::MilestoneStartRequest {
                goal: "Build pixel pelican demo".into(),
                title: Some("pelican-retry".into()),
                milestones_count: Some(2),
                squads_per_milestone: Some(2),
                autonomy: aimp_proto::AutonomyMode::FullAuto,
                workspace_dir: None,
            })
            .await
            .unwrap();
        let gid = proj.stages[0].graph_id.unwrap();
        let pid = engine.graph_processes(gid)[0].process_id;

        let get_proc = |id| engine.inner.processes.read().unwrap().get(&id).cloned().unwrap();
        while rx.try_recv().is_ok() {}
        assert_eq!(get_proc(pid).attempt, 1);

        // 1. Non-fatal logical failure -> auto-requeued & re-dispatched as attempt 2; milestone stays Running!
        engine.handle_process_update(
            "n1",
            pid,
            aimp_proto::ProcessState::Failed,
            None,
            None,
            None,
            Some("worker terminated by supervisor: submission contained only planning text".into()),
        );
        let after_retry_1 = get_proc(pid);
        assert_eq!(after_retry_1.attempt, 2);
        assert_eq!(after_retry_1.state, aimp_proto::ProcessState::Scheduled);
        assert_eq!(
            engine.list_milestone_projects()[0].status,
            crate::MilestoneStatus::Running
        );

        // 2. Fatal security error -> fails immediately without wasting remaining retries!
        engine.handle_process_update(
            "n1",
            pid,
            aimp_proto::ProcessState::Failed,
            None,
            None,
            None,
            Some("worker terminated by supervisor: blocked by security policy `rm -rf`".into()),
        );
        let after_fatal = get_proc(pid);
        assert_eq!(after_fatal.state, aimp_proto::ProcessState::Failed);
        assert_eq!(after_fatal.attempt, 2);
        assert_eq!(
            engine.list_milestone_projects()[0].status,
            crate::MilestoneStatus::Failed
        );
    }
}
