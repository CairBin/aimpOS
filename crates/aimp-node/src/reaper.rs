use aimp_workspace::remove_dir_clearing_readonly;
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tokio::process::Command;
use tracing::{debug, info};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReaperReport {
    pub removed_clone_dirs: usize,
    pub removed_docker_containers: usize,
}

/// Scans `clone_root` (e.g. `<temp>/aimp-clones`) for orphaned task directories whose names do
/// not match any active process short ID and whose age exceeds `min_age`, removing them safely.
pub fn reap_orphan_temp_dirs(
    clone_root: &Path,
    active_short_ids: &HashSet<String>,
    min_age: Duration,
) -> usize {
    let Ok(entries) = std::fs::read_dir(clone_root) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if active_short_ids.iter().any(|id| name.contains(id.as_str())) {
            continue;
        }
        let is_old_enough = if min_age.is_zero() {
            true
        } else {
            entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .map(|age| age >= min_age)
                .unwrap_or(false)
        };
        if is_old_enough && remove_dir_clearing_readonly(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Only stopped task containers are eligible. The kernel and worker services may
/// share this Docker daemon, and other nodes can own running task containers.
pub async fn reap_orphan_docker_containers(active_short_ids: &HashSet<String>) -> usize {
    let Ok(out) = Command::new("docker")
        .args([
            "ps",
            "-a",
            "--filter",
            "label=io.aimp.task=true",
            "--filter",
            "status=exited",
            "--no-trunc",
            "--format",
            "{{.ID}} {{.Names}}",
        ])
        .output()
        .await
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut removed = 0usize;
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((container_id, name)) = line.split_once(' ') else {
            continue;
        };
        if container_id.len() != 64
            || !container_id.bytes().all(|c| c.is_ascii_hexdigit())
            || !name.starts_with("aimp-task-")
            || active_short_ids.iter().any(|id| name.contains(id.as_str()))
        {
            continue;
        }
        if let Ok(rm) = Command::new("docker")
            .args(["rm", container_id])
            .output()
            .await
        {
            if rm.status.success() {
                removed += 1;
            }
        }
    }
    removed
}

/// Runs a full orphan cleanup sweep (stale clone directories + orphaned `aimp-*` Docker containers).
pub async fn reap_orphan_resources(
    clone_root: &Path,
    active_short_ids: &HashSet<String>,
    min_age: Duration,
) -> ReaperReport {
    let root = clone_root.to_path_buf();
    let active_for_fs = active_short_ids.clone();
    let removed_clone_dirs =
        tokio::task::spawn_blocking(move || reap_orphan_temp_dirs(&root, &active_for_fs, min_age))
            .await
            .unwrap_or(0);
    let removed_docker_containers = reap_orphan_docker_containers(active_short_ids).await;

    let report = ReaperReport {
        removed_clone_dirs,
        removed_docker_containers,
    };
    if report.removed_clone_dirs > 0 || report.removed_docker_containers > 0 {
        info!(
            removed_clone_dirs = report.removed_clone_dirs,
            removed_docker_containers = report.removed_docker_containers,
            "node orphan reaper reclaimed stale resources"
        );
    } else {
        debug!("node orphan reaper found no stale resources");
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn reaps_stale_orphan_dirs_while_preserving_active_process_dirs() {
        let tmp = TempDir::new().unwrap();
        let active_dir = tmp.path().join("task_a-11223344");
        let orphan_dir = tmp.path().join("task_old-deadbeef");
        std::fs::create_dir_all(&active_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("stale.txt"), "old").unwrap();

        let mut active = HashSet::new();
        active.insert("11223344".to_string());

        let removed = reap_orphan_temp_dirs(tmp.path(), &active, Duration::ZERO);
        assert_eq!(removed, 1);
        assert!(active_dir.exists());
        assert!(!orphan_dir.exists());
    }
}
