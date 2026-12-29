use crate::{ArtifactFilePayload, NodeCapabilities, RuntimeSpec, TaskUnit, WorkerKind};
use serde::{Deserialize, Serialize};

/// Aggregate Docker reservations, per-account routed attempts, and one result's logical size.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerLimits {
    pub docker_cpu_millis: Option<u64>,
    pub docker_memory_mb: Option<u64>,
    pub docker_gpus: Option<u32>,
    pub max_rpm: Option<u32>,
    pub max_task_output_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerResources {
    pub cpu_millis: u64,
    pub memory_mb: u64,
    pub gpus: u32,
}

impl DockerResources {
    pub fn plus(self, rhs: Self) -> Self {
        Self {
            cpu_millis: self.cpu_millis.saturating_add(rhs.cpu_millis),
            memory_mb: self.memory_mb.saturating_add(rhs.memory_mb),
            gpus: self.gpus.saturating_add(rhs.gpus),
        }
    }

    /// Also handles old unrestricted tasks. Treat opaque GPU selectors as using all devices.
    pub fn requested(runtime: &RuntimeSpec) -> Self {
        match runtime {
            RuntimeSpec::Docker {
                cpus,
                memory_mb,
                gpus,
                ..
            } => Self {
                cpu_millis: cpus.map_or(0, |v| (f64::from(v) * 1000.0).round() as u64),
                memory_mb: memory_mb.unwrap_or(0),
                gpus: gpus.as_deref().map_or(0, |v| v.parse().unwrap_or(u32::MAX)),
            },
            _ => Self::default(),
        }
    }

    pub fn fits(self, used: Self, limits: &WorkerLimits) -> bool {
        limits
            .docker_cpu_millis
            .is_none_or(|n| self.cpu_millis <= n.saturating_sub(used.cpu_millis))
            && limits
                .docker_memory_mb
                .is_none_or(|n| self.memory_mb <= n.saturating_sub(used.memory_mb))
            && limits
                .docker_gpus
                .is_none_or(|n| self.gpus <= n.saturating_sub(used.gpus))
    }

    pub fn fits_node(self, used: Self, caps: &NodeCapabilities, limits: &WorkerLimits) -> bool {
        self.fits(
            used,
            &WorkerLimits {
                docker_cpu_millis: limits
                    .docker_cpu_millis
                    .map(|_| u64::from(caps.cpu_cores) * 1000),
                docker_memory_mb: limits.docker_memory_mb.map(|_| caps.memory_mb),
                docker_gpus: limits.docker_gpus.map(|_| caps.gpu_count),
                ..Default::default()
            },
        )
    }
}

impl WorkerLimits {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// Run both before admission and on the worker. Never silently remove a Docker limit.
    pub fn check_task(&self, task: &TaskUnit) -> Result<(), &'static str> {
        if self.max_rpm == Some(0)
            && matches!(
                task.worker,
                WorkerKind::LlmApi { .. } | WorkerKind::CodingAgent { .. }
            )
        {
            return Err("worker model calls are disabled");
        }
        let RuntimeSpec::Docker {
            cpus,
            memory_mb,
            gpus,
            env,
            ..
        } = &task.runtime
        else {
            return Ok(());
        };
        let request = DockerResources::requested(&task.runtime);
        if let Some(limit) = self.docker_cpu_millis {
            let Some(value) = cpus else {
                return Err("Docker cpus must be specified");
            };
            if !value.is_finite()
                || request.cpu_millis < 10
                || request.cpu_millis > limit
                || request.cpu_millis as f32 / 1000.0 != *value
            {
                return Err("invalid Docker cpus or exceeds docker_cpu_millis");
            }
        }
        if let Some(limit) = self.docker_memory_mb {
            if !memory_mb.is_some_and(|n| n > 0 && n <= limit && n <= i64::MAX as u64 / 1_048_576) {
                return Err("Docker memory_mb must be positive and within docker_memory_mb");
            }
        }
        if let Some(limit) = self.docker_gpus {
            if env.keys().any(|k| {
                k.split('=')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("NVIDIA_VISIBLE_DEVICES"))
            }) {
                return Err("GPU visibility is managed by the worker");
            }
            if let Some(value) = gpus {
                if request.gpus == 0 || request.gpus > limit || request.gpus.to_string() != *value {
                    return Err("Docker gpus must be a positive decimal count within docker_gpus");
                }
            }
        }
        Ok(())
    }

    pub fn check_output(
        &self,
        output: Option<&str>,
        files: &[ArtifactFilePayload],
    ) -> Result<(), &'static str> {
        let Some(limit) = self.max_task_output_bytes else {
            return Ok(());
        };
        let mut remaining = limit
            .checked_sub(output.map_or(0, |s| s.len() as u64))
            .ok_or("result exceeds max_task_output_bytes")?;
        for file in files {
            remaining = remaining
                .checked_sub(file.size_bytes)
                .ok_or("result exceeds max_task_output_bytes")?;
            let bytes =
                crate::decode_base64(&file.content_base64).map_err(|_| "invalid result file")?;
            if bytes.len() as u64 != file.size_bytes {
                return Err("invalid result file size");
            }
        }
        Ok(())
    }
}
