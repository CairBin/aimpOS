use super::{apply_worktree_to_runtime, NodeConfig};
use aimp_model::{resolve_scoped_path, ModelRouter};
use aimp_proto::{ExecutionScope, ProcessId, TaskUnit};
use std::path::{Path, PathBuf};

/// Use the configured, node-local root. Check every component before creating a
/// child so an existing link cannot redirect directory creation to a sibling.
fn account_dir(
    root: &Path,
    user: &str,
    project: Option<&str>,
    pid: ProcessId,
) -> Result<PathBuf, String> {
    let root = std::path::absolute(root).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let base = root.canonicalize().map_err(|e| e.to_string())?;
    let relative = match project {
        Some(name) => format!("user-{user}.ws/projects/{}", name.replace('\\', "/")),
        None => format!("user-{user}.ws/tasks/{}", pid.simple()),
    };
    let mut path = root;
    for part in relative.split('/') {
        path = resolve_scoped_path(&path, part)?;
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.to_string()),
        }
        if !path.is_dir()
            || !path
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&base)
        {
            return Err("invalid workspace directory".into());
        }
    }
    // Keep the ordinary absolute spelling for Docker and WSL on Windows.
    Ok(path)
}

pub(super) fn prepare(
    config: &NodeConfig,
    router: &ModelRouter,
    scope: Option<&ExecutionScope>,
    pid: ProcessId,
    task: &mut TaskUnit,
) -> Result<(ModelRouter, Option<PathBuf>), String> {
    if !config.runtimes.contains(&task.runtime.kind()) {
        return Err("runtime not advertised by this worker".into());
    }
    let Some(scope) = scope else {
        return Ok((router.clone(), None));
    };
    scope.check_task(task)?;
    if scope.worker_limits.docker_gpus.is_some() {
        if let aimp_proto::RuntimeSpec::Docker { gpus: None, env, .. } = &mut task.runtime {
            // Override a CUDA base image's default device visibility on CPU-only runs.
            env.insert("NVIDIA_VISIBLE_DEVICES".into(), "void".into());
        }
    }
    if !scope
        .access
        .matches_worker(&config.name, task, &router.catalog())
    {
        return Err("worker or worker model no longer matches account permissions".into());
    }
    let scoped = router.scoped(&scope.access);
    if task.text_only() || scope.access.external_workspaces {
        return Ok((scoped, None));
    }
    if scope.synced_project(task).is_some() {
        // The caller materializes an isolated checkout under this process directory.
        let parent = account_dir(&config.workspace_root, &scope.user_id, None, pid)?;
        return Ok((scoped, Some(parent)));
    }
    let path = account_dir(
        &config.workspace_root,
        &scope.user_id,
        task.requested_workdir(),
        pid,
    )?;
    apply_worktree_to_runtime(&mut task.runtime, &path);
    Ok((scoped, Some(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_proto::{RuntimeKind, RuntimeSpec, WorkerAccess, WorkerKind};

    fn scope(user: &str) -> ExecutionScope {
        ExecutionScope {
            user_id: user.into(),
            allow_execution: true,
            access: WorkerAccess::default(),
            worker_limits: Default::default(),
        }
    }

    fn task(runtime: &str, dir: Option<&str>) -> TaskUnit {
        let draft = serde_json::from_value(serde_json::json!({
            "title": "workspace", "tasks": [{
                "id":"one", "description":"write report", "command":"echo yes",
                "runtime_kind":runtime, "workdir":dir, "image":"demo:1", "wsl_distro":"Ubuntu"
            }]
        }))
        .unwrap();
        aimp_kernel::compile_swarm_request(draft)
            .unwrap()
            .units
            .remove(0)
    }

    #[test]
    fn named_projects_are_private_and_docker_commands_use_the_container_path() {
        let tmp = tempfile::tempdir().unwrap();
        let mut node = NodeConfig::default_local("builder", "");
        node.workspace_root = tmp.path().to_path_buf();
        node.runtimes = vec![
            RuntimeKind::HostProcess,
            RuntimeKind::Docker,
            RuntimeKind::Wsl,
        ];
        let run = |id: &str, runtime: &str, dir: Option<&str>| {
            let mut task = task(runtime, dir);
            let (_, root) = prepare(
                &node,
                &ModelRouter::new(),
                Some(&scope(id)),
                ProcessId::new_v4(),
                &mut task,
            )
            .unwrap();
            (task, root.unwrap())
        };
        let (host, a) = run("alice", "host_process", Some("project/demo"));
        assert_eq!(Path::new(host.requested_workdir().unwrap()), a);
        std::fs::write(a.join("report.txt"), "alice").unwrap();
        let (wsl, b) = run("bob", "wsl", Some("project/demo"));
        assert_eq!(Path::new(wsl.requested_workdir().unwrap()), b);
        assert!(!b.join("report.txt").exists());
        let (docker, same) = run("alice", "docker", Some("project/demo"));
        assert_eq!(same, a);
        let RuntimeSpec::Docker {
            mounts, workdir, ..
        } = docker.runtime
        else {
            panic!()
        };
        assert_eq!(workdir.as_deref(), Some("/workspace"));
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].container_path, "/workspace");
        assert_eq!(Path::new(&mounts[0].host_path), a);
        assert_ne!(
            run("alice", "host_process", None).1,
            run("alice", "host_process", None).1
        );
    }

    #[test]
    fn unauthorized_work_never_creates_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let mut node = NodeConfig::default_local("builder", "");
        node.workspace_root = tmp.path().join("never");
        let denied = |scope: ExecutionScope, mut task: TaskUnit| {
            assert!(prepare(
                &node,
                &ModelRouter::new(),
                Some(&scope),
                ProcessId::new_v4(),
                &mut task
            )
            .is_err());
        };
        for name in [
            "..",
            "/etc",
            "C:/project",
            r"..\other",
            "//server",
            "sub/../other",
            "foo:ads",
            "NUL.txt",
            "dir.",
        ] {
            denied(scope("alice"), task("host_process", Some(name)));
        }
        denied(scope("../alice"), task("host_process", Some("ok")));
        let mut wrong = scope("alice");
        wrong.access.nodes = Some(vec!["elsewhere".into()]);
        denied(wrong, task("host_process", None));
        denied(scope("alice"), task("docker", None));
        assert!(!node.workspace_root.exists());
    }

    #[test]
    fn supervisor_cannot_inject_mount_wrapper_or_host_pty() {
        let mut who = scope("alice");
        who.access.docker_images = Some(vec!["demo:1".into()]);
        who.access.wsl_distros = Some(vec!["Ubuntu".into()]);
        let mut docker = task("docker", None);
        who.check_task(&docker).unwrap();
        if let RuntimeSpec::Docker { mounts, .. } = &mut docker.runtime {
            mounts.push(aimp_proto::VolumeMount {
                host_path: "/".into(),
                container_path: "/x".into(),
                read_only: true,
            });
        }
        assert!(who.check_task(&docker).is_err());
        let mut wsl = task("wsl", None);
        who.check_task(&wsl).unwrap();
        if let RuntimeSpec::Wsl { wrapper_cmd, .. } = &mut wsl.runtime {
            *wrapper_cmd = Some("host-wrapper".into());
        }
        assert!(who.check_task(&wsl).is_err());
        let mut pty = task("docker", None);
        pty.worker = WorkerKind::CliAgent {
            program: "cli".into(),
            args: vec![],
            approval_patterns: vec![],
            initial_prompt: None,
        };
        assert!(who.check_task(&pty).is_err());
        who.access.docker_images = Some(vec![]);
        who.access.wsl_distros = Some(vec![]);
        assert!(who.check_task(&task("docker", None)).is_err());
        assert!(who.check_task(&task("wsl", None)).is_err());
    }
}
