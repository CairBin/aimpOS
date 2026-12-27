use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error("git command failed ({args}): {stderr}")]
    GitFailed { args: String, stderr: String },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeHandle {
    pub repo_path: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MergeCheckResult {
    Clean {
        merged_branch: String,
        target_branch: String,
    },
    Conflict {
        branch: String,
        conflicting_files: Vec<String>,
        diff_summary: String,
    },
}

/// Manages isolated `git worktree` sandboxes so concurrent coding workers never corrupt
/// each other's working trees or git index locks.
#[derive(Debug, Default, Clone)]
pub struct GitWorktreeManager;

impl GitWorktreeManager {
    async fn run_git(dir: &Path, args: &[&str]) -> Result<(bool, String, String), WorktreeError> {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .await?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        Ok((output.status.success(), stdout, stderr))
    }

    async fn run_git_ok(dir: &Path, args: &[&str]) -> Result<String, WorktreeError> {
        let (ok, stdout, stderr) = Self::run_git(dir, args).await?;
        if ok {
            Ok(stdout)
        } else {
            Err(WorktreeError::GitFailed {
                args: args.join(" "),
                stderr: stderr.trim().to_string(),
            })
        }
    }

    pub async fn create_worktree(
        &self,
        repo_path: impl AsRef<Path>,
        base_branch: &str,
        branch_name: &str,
        worktree_dir: impl AsRef<Path>,
    ) -> Result<WorktreeHandle, WorktreeError> {
        let repo = repo_path.as_ref().to_path_buf();
        let wt = worktree_dir.as_ref().to_path_buf();
        let wt_str = wt.to_string_lossy().to_string();

        Self::run_git_ok(
            &repo,
            &["worktree", "add", "-b", branch_name, &wt_str, base_branch],
        )
        .await?;

        Ok(WorktreeHandle {
            repo_path: repo,
            worktree_path: wt,
            branch: branch_name.to_string(),
            base_branch: base_branch.to_string(),
        })
    }

    pub async fn commit_all(
        &self,
        handle: &WorktreeHandle,
        message: &str,
    ) -> Result<bool, WorktreeError> {
        Self::run_git_ok(&handle.worktree_path, &["add", "-A"]).await?;
        let status = Self::run_git_ok(&handle.worktree_path, &["status", "--porcelain"]).await?;
        if status.trim().is_empty() {
            return Ok(false);
        }
        Self::run_git_ok(&handle.worktree_path, &["commit", "-m", message]).await?;
        Ok(true)
    }

    /// Rewinds the latest unmerged commit in the isolated worktree while preserving all files
    /// on disk so a worker can fix issues flagged by the Supervisor at the merge gate.
    pub async fn uncommit_last(&self, handle: &WorktreeHandle) -> Result<(), WorktreeError> {
        Self::run_git_ok(&handle.worktree_path, &["reset", "--mixed", "HEAD~1"]).await?;
        Ok(())
    }

    pub async fn diff_against_base(
        &self,
        handle: &WorktreeHandle,
    ) -> Result<String, WorktreeError> {
        let range = format!("{}...{}", handle.base_branch, handle.branch);
        Self::run_git_ok(&handle.repo_path, &["diff", &range]).await
    }

    /// Attempts to merge the isolated worktree branch back into the base branch.
    /// If a merge conflict occurs, aborts cleanly so the main repository remains healthy
    /// and returns conflict metadata for Supervisor / Strong-model adjudication.
    pub async fn merge_into_base(
        &self,
        handle: &WorktreeHandle,
    ) -> Result<MergeCheckResult, WorktreeError> {
        Self::run_git_ok(&handle.repo_path, &["checkout", &handle.base_branch]).await?;
        let (ok, _stdout, _stderr) = Self::run_git(
            &handle.repo_path,
            &[
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                &format!("aimp merge {}", handle.branch),
                &handle.branch,
            ],
        )
        .await?;

        if ok {
            return Ok(MergeCheckResult::Clean {
                merged_branch: handle.branch.clone(),
                target_branch: handle.base_branch.clone(),
            });
        }

        let (_, conflict_out, _) = Self::run_git(
            &handle.repo_path,
            &["diff", "--name-only", "--diff-filter=U"],
        )
        .await?;
        let (_, diff_summary, _) = Self::run_git(&handle.repo_path, &["diff"]).await?;
        let _ = Self::run_git(&handle.repo_path, &["merge", "--abort"]).await;

        let conflicting_files: Vec<String> = conflict_out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect();

        Ok(MergeCheckResult::Conflict {
            branch: handle.branch.clone(),
            conflicting_files,
            diff_summary,
        })
    }

    pub async fn remove_worktree(&self, handle: &WorktreeHandle) -> Result<(), WorktreeError> {
        let wt_str = handle.worktree_path.to_string_lossy().to_string();
        Self::run_git_ok(&handle.repo_path, &["worktree", "remove", "--force", &wt_str]).await?;
        let _ = Self::run_git(&handle.repo_path, &["branch", "-D", &handle.branch]).await;
        Ok(())
    }

    /// Clones a repository from a remote URL (HTTPS, SSH, or `file://`) onto a remote compute
    /// node into an isolated task directory and creates a dedicated branch.
    pub async fn clone_for_task(
        &self,
        repo_url: &str,
        base_branch: &str,
        branch_name: &str,
        target_dir: impl AsRef<Path>,
    ) -> Result<WorktreeHandle, WorktreeError> {
        let target = target_dir.as_ref().to_path_buf();
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let target_str = target.to_string_lossy().to_string();
        let is_remote_url = repo_url.starts_with("http://")
            || repo_url.starts_with("https://")
            || repo_url.starts_with("ssh://")
            || repo_url.starts_with("git@");
        let effective_source = if cfg!(windows) {
            repo_url.strip_prefix("file:///").unwrap_or(repo_url)
        } else {
            repo_url
        };

        if is_remote_url {
            let output = Command::new("git")
                .args([
                    "clone",
                    "--branch",
                    base_branch,
                    "--single-branch",
                    effective_source,
                    &target_str,
                ])
                .output()
                .await?;
            if !output.status.success() {
                return Err(WorktreeError::GitFailed {
                    args: format!("clone {repo_url}"),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Self::run_git_ok(&target, &["checkout", "-b", branch_name]).await?;
        } else {
            // Native git bundle transport for local/`file://` repos (avoids MSYS2 `sh.exe`
            // upload-pack crashes on Windows AppContainer sandboxes).
            let bundle_path = std::env::temp_dir().join(format!(
                "aimp-clone-{}.bundle",
                uuid::Uuid::new_v4().simple()
            ));
            let bundle_str = bundle_path.to_string_lossy().to_string();
            Self::run_git_ok(
                Path::new(effective_source),
                &["bundle", "create", &bundle_str, base_branch],
            )
            .await?;

            tokio::fs::create_dir_all(&target).await?;
            Self::run_git_ok(&target, &["init", "-b", "__aimp_init__"]).await?;
            let refspec = format!("refs/heads/{base_branch}:refs/heads/{base_branch}");
            let fetch_res = Self::run_git_ok(&target, &["fetch", &bundle_str, &refspec]).await;
            let _ = tokio::fs::remove_file(&bundle_path).await;
            fetch_res?;

            Self::run_git_ok(&target, &["checkout", base_branch]).await?;
            Self::run_git_ok(&target, &["checkout", "-b", branch_name]).await?;
        }

        // Ensure isolated clone can always commit even on fresh worker machines.
        let _ = Self::run_git(&target, &["config", "user.email", "aimp-node@example.com"]).await;
        let _ = Self::run_git(&target, &["config", "user.name", "AIMP Remote Node"]).await;

        Ok(WorktreeHandle {
            repo_path: target.clone(),
            worktree_path: target,
            branch: branch_name.to_string(),
            base_branch: base_branch.to_string(),
        })
    }

    /// Clones a repository using a node-local Git mirror/bundle cache pool under `cache_root`
    /// so repeated tasks against large multi-GB repositories reuse cached Git objects instead of
    /// re-downloading full history every time.
    pub async fn clone_for_task_cached(
        &self,
        repo_url: &str,
        base_branch: &str,
        branch_name: &str,
        target_dir: impl AsRef<Path>,
        cache_root: impl AsRef<Path>,
    ) -> Result<WorktreeHandle, WorktreeError> {
        let target = target_dir.as_ref().to_path_buf();
        let cache_dir = cache_root.as_ref().to_path_buf();
        tokio::fs::create_dir_all(&cache_dir).await?;
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let cache_key = fnv1a_hex(repo_url);
        let is_remote_url = repo_url.starts_with("http://")
            || repo_url.starts_with("https://")
            || repo_url.starts_with("ssh://")
            || repo_url.starts_with("git@");

        if is_remote_url {
            let mirror_path = cache_dir.join(format!("{cache_key}.git"));
            let mirror_str = mirror_path.to_string_lossy().to_string();
            if mirror_path.exists() {
                let _ = Self::run_git(&mirror_path, &["remote", "update", "--prune"]).await;
            } else {
                let _ = Command::new("git")
                    .args(["clone", "--mirror", repo_url, &mirror_str])
                    .output()
                    .await;
            }

            let target_str = target.to_string_lossy().to_string();
            let mut cmd = Command::new("git");
            cmd.arg("clone");
            if mirror_path.exists() {
                cmd.args(["--reference-if-able", &mirror_str]);
            }
            cmd.args([
                "--branch",
                base_branch,
                "--single-branch",
                repo_url,
                &target_str,
            ]);
            let output = cmd.output().await?;
            if !output.status.success() {
                return Err(WorktreeError::GitFailed {
                    args: format!("cached clone {repo_url}"),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Self::run_git_ok(&target, &["checkout", "-b", branch_name]).await?;
            let _ =
                Self::run_git(&target, &["config", "user.email", "aimp-node@example.com"]).await;
            let _ = Self::run_git(&target, &["config", "user.name", "AIMP Remote Node"]).await;
            return Ok(WorktreeHandle {
                repo_path: target.clone(),
                worktree_path: target,
                branch: branch_name.to_string(),
                base_branch: base_branch.to_string(),
            });
        }

        let effective_source = if cfg!(windows) {
            repo_url.strip_prefix("file:///").unwrap_or(repo_url)
        } else {
            repo_url
        };
        let cached_bundle = cache_dir.join(format!("{cache_key}-{base_branch}.bundle"));
        let bundle_str = cached_bundle.to_string_lossy().to_string();
        Self::run_git_ok(
            Path::new(effective_source),
            &["bundle", "create", &bundle_str, base_branch],
        )
        .await?;

        tokio::fs::create_dir_all(&target).await?;
        Self::run_git_ok(&target, &["init", "-b", "__aimp_init__"]).await?;
        let refspec = format!("refs/heads/{base_branch}:refs/heads/{base_branch}");
        Self::run_git_ok(&target, &["fetch", &bundle_str, &refspec]).await?;
        Self::run_git_ok(&target, &["checkout", base_branch]).await?;
        Self::run_git_ok(&target, &["checkout", "-b", branch_name]).await?;

        let _ = Self::run_git(&target, &["config", "user.email", "aimp-node@example.com"]).await;
        let _ = Self::run_git(&target, &["config", "user.name", "AIMP Remote Node"]).await;

        Ok(WorktreeHandle {
            repo_path: target.clone(),
            worktree_path: target,
            branch: branch_name.to_string(),
            base_branch: base_branch.to_string(),
        })
    }

    pub async fn remove_clone(&self, handle: &WorktreeHandle) -> Result<(), WorktreeError> {
        let path = handle.worktree_path.clone();
        if path.exists() {
            tokio::task::spawn_blocking(move || remove_dir_clearing_readonly(&path))
                .await
                .map_err(|e| WorktreeError::Io(std::io::Error::other(e.to_string())))??;
        }
        Ok(())
    }

    /// Applies a unified git patch received over the Cluster Relay from a remote node onto the
    /// canonical repository's `base_branch` and commits it cleanly.
    pub async fn apply_patch_and_commit(
        &self,
        repo_path: impl AsRef<Path>,
        base_branch: &str,
        branch_label: &str,
        patch: &str,
        commit_message: &str,
    ) -> Result<MergeCheckResult, WorktreeError> {
        if patch.trim().is_empty() {
            return Ok(MergeCheckResult::Clean {
                merged_branch: branch_label.to_string(),
                target_branch: base_branch.to_string(),
            });
        }
        let repo = repo_path.as_ref();
        Self::run_git_ok(repo, &["checkout", base_branch]).await?;

        let patch_file = std::env::temp_dir().join(format!(
            "aimp-patch-{}.diff",
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::write(&patch_file, patch).await?;
        let patch_str = patch_file.to_string_lossy().to_string();

        let (ok, _stdout, stderr) = Self::run_git(
            repo,
            &["apply", "--3way", "--whitespace=nowarn", &patch_str],
        )
        .await?;
        let _ = tokio::fs::remove_file(&patch_file).await;

        if !ok {
            let _ = Self::run_git(repo, &["reset", "--hard", "HEAD"]).await;
            return Ok(MergeCheckResult::Conflict {
                branch: branch_label.to_string(),
                conflicting_files: vec![],
                diff_summary: stderr.trim().to_string(),
            });
        }

        Self::run_git_ok(repo, &["add", "-A"]).await?;
        let status = Self::run_git_ok(repo, &["status", "--porcelain"]).await?;
        if !status.trim().is_empty() {
            Self::run_git_ok(repo, &["commit", "-m", commit_message]).await?;
        }

        Ok(MergeCheckResult::Clean {
            merged_branch: branch_label.to_string(),
            target_branch: base_branch.to_string(),
        })
    }
}

fn fnv1a_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub fn remove_dir_clearing_readonly(dir: &Path) -> std::io::Result<()> {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = remove_dir_clearing_readonly(&p);
            } else if let Ok(meta) = std::fs::metadata(&p) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(&p, perms);
                }
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    std::fs::remove_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn init_temp_repo() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        tokio::fs::create_dir_all(&repo).await.unwrap();

        for args in [
            ["init", "-b", "main"],
            ["config", "user.email", "aimp@example.com"],
            ["config", "user.name", "AIMP Bot"],
        ] {
            GitWorktreeManager::run_git_ok(&repo, &args).await.unwrap();
        }
        tokio::fs::write(repo.join("shared.txt"), "line1\nline2\n")
            .await
            .unwrap();
        GitWorktreeManager::run_git_ok(&repo, &["add", "-A"])
            .await
            .unwrap();
        GitWorktreeManager::run_git_ok(&repo, &["commit", "-m", "initial"])
            .await
            .unwrap();
        (tmp, repo)
    }

    #[tokio::test]
    async fn parallel_worktrees_merge_cleanly_and_detect_conflicts() {
        let (tmp, repo) = init_temp_repo().await;
        let mgr = GitWorktreeManager;

        let wt1 = mgr
            .create_worktree(&repo, "main", "aimp/task-1", tmp.path().join("wt1"))
            .await
            .unwrap();
        let wt2 = mgr
            .create_worktree(&repo, "main", "aimp/task-2", tmp.path().join("wt2"))
            .await
            .unwrap();

        // Non-overlapping edit in wt1 + conflicting edit in wt2 on shared.txt.
        tokio::fs::write(wt1.worktree_path.join("module_a.rs"), "pub fn a() {}\n")
            .await
            .unwrap();
        tokio::fs::write(wt1.worktree_path.join("shared.txt"), "worker1_edit\nline2\n")
            .await
            .unwrap();
        assert!(mgr.commit_all(&wt1, "task-1 work").await.unwrap());

        tokio::fs::write(wt2.worktree_path.join("shared.txt"), "worker2_edit\nline2\n")
            .await
            .unwrap();
        assert!(mgr.commit_all(&wt2, "task-2 work").await.unwrap());

        let res1 = mgr.merge_into_base(&wt1).await.unwrap();
        assert!(matches!(res1, MergeCheckResult::Clean { .. }));

        let res2 = mgr.merge_into_base(&wt2).await.unwrap();
        match res2 {
            MergeCheckResult::Conflict {
                conflicting_files, ..
            } => {
                assert_eq!(conflicting_files, vec!["shared.txt".to_string()]);
            }
            other => panic!("expected conflict, got {other:?}"),
        }

        mgr.remove_worktree(&wt1).await.unwrap();
        mgr.remove_worktree(&wt2).await.unwrap();
    }

    #[tokio::test]
    async fn remote_clone_and_patch_sync_applies_cleanly_to_canonical_repo() {
        let (tmp, repo) = init_temp_repo().await;
        let mgr = GitWorktreeManager;

        let url = format!("file:///{}", repo.display().to_string().replace('\\', "/"));
        let clone_dir = tmp.path().join("remote-node-clone");
        let clone_handle = mgr
            .clone_for_task(&url, "main", "aimp/remote-task", &clone_dir)
            .await
            .unwrap();

        tokio::fs::write(
            clone_handle.worktree_path.join("remote_feature.rs"),
            "pub fn from_remote() -> i32 { 7 }\n",
        )
        .await
        .unwrap();
        assert!(mgr.commit_all(&clone_handle, "remote work").await.unwrap());

        let patch = mgr.diff_against_base(&clone_handle).await.unwrap();
        assert!(patch.contains("remote_feature.rs"));
        mgr.remove_clone(&clone_handle).await.unwrap();

        let merge_res = mgr
            .apply_patch_and_commit(
                &repo,
                "main",
                "aimp/remote-task",
                &patch,
                "aimp apply remote patch",
            )
            .await
            .unwrap();
        assert!(matches!(merge_res, MergeCheckResult::Clean { .. }));
        let content = tokio::fs::read_to_string(repo.join("remote_feature.rs"))
            .await
            .unwrap();
        assert!(content.contains("from_remote"));
    }

    #[tokio::test]
    async fn cached_clone_populates_cache_pool_and_cleans_up_workdir() {
        let (tmp, repo) = init_temp_repo().await;
        let cache_root = tmp.path().join("git-cache");
        let clone_dir = tmp.path().join("task-clone");

        let mgr = GitWorktreeManager;
        let url = format!("file:///{}", repo.to_string_lossy().replace('\\', "/"));
        let handle = mgr
            .clone_for_task_cached(&url, "main", "aimp/cached-1", &clone_dir, &cache_root)
            .await
            .unwrap();
        assert!(handle.worktree_path.join("shared.txt").exists());
        assert!(std::fs::read_dir(&cache_root).unwrap().next().is_some());

        mgr.remove_clone(&handle).await.unwrap();
        assert!(!clone_dir.exists());
    }
}
