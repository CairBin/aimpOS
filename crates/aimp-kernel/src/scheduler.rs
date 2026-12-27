use aimp_proto::AutonomyMode;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use uuid::Uuid;

fn default_true() -> bool {
    true
}

fn default_full_auto() -> AutonomyMode {
    AutonomyMode::FullAuto
}

fn default_squads() -> usize {
    4
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: Uuid,
    pub name: String,
    pub goal: String,
    pub interval_secs: u64,
    #[serde(default = "default_full_auto")]
    pub autonomy: AutonomyMode,
    #[serde(default = "default_squads")]
    pub max_squads: usize,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: DateTime<Utc>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default)]
    pub last_graph_id: Option<Uuid>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateScheduleRequest {
    pub name: String,
    pub goal: String,
    /// Interval in seconds (clamped to >= 60s to prevent runaway loops).
    pub interval_secs: u64,
    #[serde(default = "default_full_auto")]
    pub autonomy: AutonomyMode,
    #[serde(default = "default_squads")]
    pub max_squads: usize,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Lightweight persistent schedule registry for unattended 7x24 AIMP background runs.
pub struct ScheduleRegistry {
    jobs: RwLock<Vec<ScheduledJob>>,
    persist_path: Option<PathBuf>,
}

impl ScheduleRegistry {
    pub fn in_memory() -> Self {
        Self {
            jobs: RwLock::new(Vec::new()),
            persist_path: None,
        }
    }

    pub fn open_file(path: impl AsRef<Path>) -> Self {
        let p = path.as_ref().to_path_buf();
        let loaded = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<ScheduledJob>>(&raw).ok())
            .unwrap_or_default();
        Self {
            jobs: RwLock::new(loaded),
            persist_path: Some(p),
        }
    }

    fn flush_locked(&self, jobs: &[ScheduledJob]) {
        if let Some(path) = &self.persist_path {
            if let Ok(json) = serde_json::to_string_pretty(jobs) {
                let _ = std::fs::write(path, json);
            }
        }
    }

    pub fn list(&self) -> Vec<ScheduledJob> {
        self.jobs.read().unwrap().clone()
    }

    pub fn get(&self, id: Uuid) -> Option<ScheduledJob> {
        self.jobs
            .read()
            .unwrap()
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    pub fn create(&self, req: CreateScheduleRequest) -> Result<ScheduledJob, String> {
        let name = req.name.trim().to_string();
        let goal = req.goal.trim().to_string();
        if name.is_empty() || goal.is_empty() {
            return Err("schedule name and goal cannot be empty".to_string());
        }
        let interval_secs = req.interval_secs.max(60);
        let now = Utc::now();
        let job = ScheduledJob {
            id: Uuid::new_v4(),
            name,
            goal,
            interval_secs,
            autonomy: req.autonomy,
            max_squads: req.max_squads.clamp(2, 8),
            workspace_dir: req.workspace_dir.filter(|s| !s.trim().is_empty()),
            enabled: req.enabled,
            created_at: now,
            last_run_at: None,
            next_run_at: now + ChronoDuration::seconds(interval_secs as i64),
            run_count: 0,
            last_graph_id: None,
            last_error: None,
        };
        let mut jobs = self.jobs.write().unwrap();
        jobs.push(job.clone());
        self.flush_locked(&jobs);
        Ok(job)
    }

    pub fn toggle(&self, id: Uuid) -> Option<ScheduledJob> {
        let mut jobs = self.jobs.write().unwrap();
        let job = jobs.iter_mut().find(|j| j.id == id)?;
        job.enabled = !job.enabled;
        if job.enabled {
            job.next_run_at = Utc::now() + ChronoDuration::seconds(job.interval_secs as i64);
        }
        let out = job.clone();
        self.flush_locked(&jobs);
        Some(out)
    }

    pub fn delete(&self, id: Uuid) -> bool {
        let mut jobs = self.jobs.write().unwrap();
        let before = jobs.len();
        jobs.retain(|j| j.id != id);
        let removed = jobs.len() != before;
        if removed {
            self.flush_locked(&jobs);
        }
        removed
    }

    pub fn due_jobs(&self, now: DateTime<Utc>) -> Vec<ScheduledJob> {
        self.jobs
            .read()
            .unwrap()
            .iter()
            .filter(|j| j.enabled && j.next_run_at <= now)
            .cloned()
            .collect()
    }

    pub fn record_run(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        graph_id: Option<Uuid>,
        err: Option<String>,
    ) {
        let mut jobs = self.jobs.write().unwrap();
        if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
            job.last_run_at = Some(now);
            job.next_run_at = now + ChronoDuration::seconds(job.interval_secs as i64);
            job.run_count += 1;
            if let Some(gid) = graph_id {
                job.last_graph_id = Some(gid);
            }
            job.last_error = err;
            self.flush_locked(&jobs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_registry_creates_persists_toggles_and_detects_due_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schedules.json");
        let reg = ScheduleRegistry::open_file(&path);
        let job = reg
            .create(CreateScheduleRequest {
                name: "Nightly Audit".into(),
                goal: "Summarize repo status".into(),
                interval_secs: 30, // clamped to 60
                autonomy: AutonomyMode::FullAuto,
                max_squads: 3,
                workspace_dir: None,
                enabled: true,
            })
            .unwrap();
        assert_eq!(job.interval_secs, 60);
        assert!(reg.due_jobs(Utc::now()).is_empty());
        assert_eq!(
            reg.due_jobs(Utc::now() + ChronoDuration::seconds(120)).len(),
            1
        );

        let toggled = reg.toggle(job.id).unwrap();
        assert!(!toggled.enabled);
        assert!(reg
            .due_jobs(Utc::now() + ChronoDuration::seconds(120))
            .is_empty());

        // Reload from disk verifies persistence.
        let reloaded = ScheduleRegistry::open_file(&path);
        assert_eq!(reloaded.list().len(), 1);
        assert!(!reloaded.list()[0].enabled);
        assert!(reloaded.delete(job.id));
        assert!(reloaded.list().is_empty());
    }
}
