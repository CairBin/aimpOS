use crate::traits::{ContainerHandle, ContainerRuntime, ExecOutput, ExecSpec, RuntimeError};
use aimp_proto::{RuntimeKind, RuntimeSpec};
use async_trait::async_trait;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct DockerRuntime {
    pub binary: String,
}

impl Default for DockerRuntime {
    fn default() -> Self {
        Self {
            binary: "docker".to_string(),
        }
    }
}

impl DockerRuntime {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }

    pub fn build_run_args(name: &str, spec: &RuntimeSpec) -> Result<Vec<String>, RuntimeError> {
        let RuntimeSpec::Docker {
            image,
            cpus,
            memory_mb,
            gpus,
            workdir,
            env,
            mounts,
        } = spec
        else {
            return Err(RuntimeError::SpecMismatch {
                expected: RuntimeKind::Docker,
                actual: spec.kind(),
            });
        };

        let mut args = vec![
            "run".to_string(),
            "-d".to_string(),
            "--label".to_string(),
            "io.aimp.task=true".to_string(),
            "--name".to_string(),
            name.to_string(),
        ];

        if let Some(c) = cpus {
            args.push("--cpus".to_string());
            args.push(format!("{c}"));
        }
        if let Some(m) = memory_mb {
            args.push("--memory".to_string());
            args.push(format!("{m}m"));
        }
        if let Some(g) = gpus {
            args.push("--gpus".to_string());
            args.push(g.clone());
        }
        if let Some(wd) = workdir {
            args.push("-w".to_string());
            args.push(wd.clone());
        }
        for (k, v) in env {
            args.push("-e".to_string());
            args.push(format!("{k}={v}"));
        }
        for mount in mounts {
            let mode = if mount.read_only { "ro" } else { "rw" };
            args.push("-v".to_string());
            args.push(format!(
                "{}:{}:{}",
                mount.host_path, mount.container_path, mode
            ));
        }

        args.push(image.clone());
        // Keep container alive as an OS process host so threads can `docker exec` into it.
        args.extend(["sh".to_string(), "-c".to_string(), "sleep infinity".to_string()]);
        Ok(args)
    }
}

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Docker
    }

    async fn health_check(&self) -> Result<(), RuntimeError> {
        let output = Command::new(&self.binary)
            .args(["info", "--format", "{{.ServerVersion}}"])
            .output()
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("docker check failed: {e}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(RuntimeError::Unavailable(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ))
        }
    }

    async fn spawn_process(
        &self,
        name: &str,
        spec: &RuntimeSpec,
    ) -> Result<ContainerHandle, RuntimeError> {
        let args = Self::build_run_args(name, spec)?;
        let workdir = match spec {
            RuntimeSpec::Docker { workdir, .. } => workdir.clone(),
            _ => None,
        };
        let output = Command::new(&self.binary).args(&args).output().await?;
        if !output.status.success() {
            return Err(RuntimeError::ExecutionFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let container_id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(ContainerHandle {
            id: container_id,
            kind: RuntimeKind::Docker,
            workdir,
        })
    }

    async fn exec_thread(
        &self,
        handle: &ContainerHandle,
        exec: &ExecSpec,
    ) -> Result<ExecOutput, RuntimeError> {
        let mut args = vec!["exec".to_string()];
        if let Some(wd) = exec.workdir.as_ref().or(handle.workdir.as_ref()) {
            args.push("-w".to_string());
            args.push(wd.clone());
        }
        for (k, v) in &exec.env {
            args.push("-e".to_string());
            args.push(format!("{k}={v}"));
        }
        args.push(handle.id.clone());
        args.extend(["sh".to_string(), "-c".to_string(), exec.command.clone()]);

        let output = Command::new(&self.binary).args(&args).output().await?;
        Ok(ExecOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }

    async fn stop_process(&self, handle: &ContainerHandle) -> Result<(), RuntimeError> {
        let output = Command::new(&self.binary)
            .args(["stop", "-t", "5", &handle.id])
            .output()
            .await?;
        if output.status.success() {
            Ok(())
        } else {
            Err(RuntimeError::ExecutionFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    async fn remove_process(&self, handle: &ContainerHandle) -> Result<(), RuntimeError> {
        let output = Command::new(&self.binary)
            .args(["rm", "-f", &handle.id])
            .output()
            .await?;
        if output.status.success() {
            Ok(())
        } else {
            Err(RuntimeError::ExecutionFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_proto::VolumeMount;
    use std::collections::BTreeMap;

    #[test]
    fn builds_docker_run_args_with_resource_limits() {
        let mut env = BTreeMap::new();
        env.insert("RUST_LOG".to_string(), "info".to_string());
        let spec = RuntimeSpec::Docker {
            image: "rust:1.85".into(),
            cpus: Some(2.0),
            memory_mb: Some(4096),
            gpus: Some("all".into()),
            workdir: Some("/workspace".into()),
            env,
            mounts: vec![VolumeMount {
                host_path: "/tmp/wt1".into(),
                container_path: "/workspace".into(),
                read_only: false,
            }],
        };

        let args = DockerRuntime::build_run_args("aimp-proc-1", &spec).unwrap();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--label", "io.aimp.task=true"]));
        assert!(args.contains(&"--cpus".to_string()));
        assert!(args.contains(&"4096m".to_string()));
        assert!(args.contains(&"--gpus".to_string()));
        assert!(args.contains(&"/tmp/wt1:/workspace:rw".to_string()));
        assert!(args.contains(&"rust:1.85".to_string()));
    }
}
