use crate::traits::{ContainerHandle, ContainerRuntime, ExecOutput, ExecSpec, RuntimeError};
use aimp_proto::{RuntimeKind, RuntimeSpec};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::process::Command;
use uuid::Uuid;

/// Runs isolated thread-level commands as host OS child processes (useful when Docker is absent
/// or for lightweight trusted sub-tasks).
#[derive(Debug, Default, Clone)]
pub struct HostProcessRuntime;

#[async_trait]
impl ContainerRuntime for HostProcessRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::HostProcess
    }

    async fn health_check(&self) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn spawn_process(
        &self,
        name: &str,
        spec: &RuntimeSpec,
    ) -> Result<ContainerHandle, RuntimeError> {
        let workdir = match spec {
            RuntimeSpec::HostProcess { workdir, .. } => workdir.clone(),
            _ => {
                return Err(RuntimeError::SpecMismatch {
                    expected: RuntimeKind::HostProcess,
                    actual: spec.kind(),
                })
            }
        };

        Ok(ContainerHandle {
            id: format!("host-{name}-{}", Uuid::new_v4().simple()),
            kind: RuntimeKind::HostProcess,
            workdir,
        })
    }

    async fn exec_thread(
        &self,
        handle: &ContainerHandle,
        exec: &ExecSpec,
    ) -> Result<ExecOutput, RuntimeError> {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &exec.command]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", &exec.command]);
            c
        };

        if let Some(wd) = exec.workdir.as_ref().or(handle.workdir.as_ref()) {
            cmd.current_dir(wd);
        }
        for (k, v) in &exec.env {
            cmd.env(k, v);
        }

        let output = cmd.kill_on_drop(true).output().await?;
        Ok(ExecOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }

    async fn stop_process(&self, _handle: &ContainerHandle) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn remove_process(&self, _handle: &ContainerHandle) -> Result<(), RuntimeError> {
        Ok(())
    }
}

/// Deterministic in-memory runtime for testing scheduling, failover, and supervision without containers.
#[derive(Debug, Default, Clone)]
pub struct MockRuntime {
    active: Arc<Mutex<HashMap<String, Vec<String>>>>,
    fail_on_substring: Option<String>,
}

impl MockRuntime {
    pub fn with_failure_trigger(substring: impl Into<String>) -> Self {
        Self {
            active: Arc::new(Mutex::new(HashMap::new())),
            fail_on_substring: Some(substring.into()),
        }
    }

    pub fn executed_commands(&self, handle_id: &str) -> Vec<String> {
        self.active
            .lock()
            .unwrap()
            .get(handle_id)
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl ContainerRuntime for MockRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Mock
    }

    async fn health_check(&self) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn spawn_process(
        &self,
        name: &str,
        _spec: &RuntimeSpec,
    ) -> Result<ContainerHandle, RuntimeError> {
        let id = format!("mock-{name}-{}", Uuid::new_v4().simple());
        self.active.lock().unwrap().insert(id.clone(), Vec::new());
        Ok(ContainerHandle {
            id,
            kind: RuntimeKind::Mock,
            workdir: None,
        })
    }

    async fn exec_thread(
        &self,
        handle: &ContainerHandle,
        exec: &ExecSpec,
    ) -> Result<ExecOutput, RuntimeError> {
        {
            let mut guard = self.active.lock().unwrap();
            guard
                .entry(handle.id.clone())
                .or_default()
                .push(exec.command.clone());
        }
        if let Some(trigger) = &self.fail_on_substring {
            if exec.command.contains(trigger) {
                return Ok(ExecOutput {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("mock injected failure on `{trigger}`"),
                });
            }
        }
        Ok(ExecOutput {
            exit_code: 0,
            stdout: format!("mock_ok: {}", exec.command),
            stderr: String::new(),
        })
    }

    async fn stop_process(&self, _handle: &ContainerHandle) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn remove_process(&self, handle: &ContainerHandle) -> Result<(), RuntimeError> {
        self.active.lock().unwrap().remove(&handle.id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn host_process_executes_command() {
        let rt = HostProcessRuntime;
        let handle = rt
            .spawn_process(
                "unit",
                &RuntimeSpec::HostProcess {
                    workdir: None,
                    env: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        let out = rt
            .exec_thread(
                &handle,
                &ExecSpec {
                    command: "echo hello_aimp".into(),
                    workdir: None,
                    env: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("hello_aimp"));
    }
}
