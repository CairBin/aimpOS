use aimp_proto::{RuntimeKind, RuntimeSpec};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("runtime specification mismatch: expected {expected:?}, got {actual:?}")]
    SpecMismatch {
        expected: RuntimeKind,
        actual: RuntimeKind,
    },
    #[error("runtime binary or daemon unavailable: {0}")]
    Unavailable(String),
    #[error("execution failed (exit={code:?}): {stderr}")]
    ExecutionFailed { code: Option<i32>, stderr: String },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("container/process not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerHandle {
    pub id: String,
    pub kind: RuntimeKind,
    pub workdir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecSpec {
    pub command: String,
    pub workdir: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Unified OS-level driver treating containers as processes and in-container executions as threads.
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    fn kind(&self) -> RuntimeKind;

    async fn health_check(&self) -> Result<(), RuntimeError>;

    async fn spawn_process(
        &self,
        name: &str,
        spec: &RuntimeSpec,
    ) -> Result<ContainerHandle, RuntimeError>;

    async fn exec_thread(
        &self,
        handle: &ContainerHandle,
        exec: &ExecSpec,
    ) -> Result<ExecOutput, RuntimeError>;

    async fn stop_process(&self, handle: &ContainerHandle) -> Result<(), RuntimeError>;

    async fn remove_process(&self, handle: &ContainerHandle) -> Result<(), RuntimeError>;
}
