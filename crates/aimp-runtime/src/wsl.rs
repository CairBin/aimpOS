use crate::traits::{ContainerHandle, ContainerRuntime, ExecOutput, ExecSpec, RuntimeError};
use aimp_proto::{RuntimeKind, RuntimeSpec};
use async_trait::async_trait;
use tokio::process::Command;
use uuid::Uuid;

/// Runtime adapter supporting Windows WSL2 instances and custom `wslc`-style container wrappers.
#[derive(Debug, Clone)]
pub struct WslRuntime {
    pub wsl_binary: String,
    pub default_wrapper: Option<String>,
}

impl Default for WslRuntime {
    fn default() -> Self {
        Self {
            wsl_binary: "wsl".to_string(),
            default_wrapper: None,
        }
    }
}

fn decode_wsl_output(bytes: &[u8]) -> String {
    let looks_utf16le = bytes.len() >= 4
        && (bytes.starts_with(&[0xFF, 0xFE])
            || bytes
                .iter()
                .skip(1)
                .step_by(2)
                .take(16)
                .filter(|&&b| b == 0)
                .count()
                >= 4);
    if looks_utf16le {
        let slice = if bytes.starts_with(&[0xFF, 0xFE]) {
            &bytes[2..]
        } else {
            bytes
        };
        let u16s: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s)
            .trim_start_matches('\u{FEFF}')
            .to_string();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Wraps a POSIX shell command with an optional `ulimit -v` virtual-memory limit (in MB)
/// for deterministic resource-quota isolation inside WSL2 Linux instances.
pub fn wrap_with_memory_limit(command: &str, memory_mb: Option<u64>) -> String {
    match memory_mb {
        Some(mb) if mb > 0 => {
            let kb = mb.saturating_mul(1024);
            format!("ulimit -v {kb} 2>/dev/null || true; {command}")
        }
        _ => command.to_string(),
    }
}

/// Builds a Windows `WSLENV` value appending `<KEY>/u` flags so custom environment
/// variables propagate cleanly from Windows into WSL2 Linux child processes.
pub fn build_wslenv<'a>(
    existing: Option<&str>,
    keys: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut entries: Vec<String> = existing
        .unwrap_or("")
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    for key in keys {
        let trimmed = key.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("WSLENV") {
            continue;
        }
        let already = entries
            .iter()
            .any(|e| e.split('/').next().unwrap_or("").eq_ignore_ascii_case(trimmed));
        if !already {
            entries.push(format!("{trimmed}/u"));
        }
    }
    entries.join(":")
}

impl WslRuntime {
    pub fn build_exec_args(
        distro: Option<&str>,
        wrapper_cmd: Option<&str>,
        exec: &ExecSpec,
    ) -> (String, Vec<String>) {
        if let Some(wrapper) = wrapper_cmd {
            let mut args = vec!["exec".to_string()];
            if let Some(d) = distro {
                args.push("--distro".to_string());
                args.push(d.to_string());
            }
            if let Some(wd) = &exec.workdir {
                args.push("--workdir".to_string());
                args.push(wd.clone());
            }
            args.push("--".to_string());
            args.extend(["sh".to_string(), "-c".to_string(), exec.command.clone()]);
            return (wrapper.to_string(), args);
        }

        let mut args = Vec::new();
        if let Some(d) = distro {
            args.push("-d".to_string());
            args.push(d.to_string());
        }
        if let Some(wd) = &exec.workdir {
            args.push("--cd".to_string());
            args.push(wd.clone());
        }
        args.push("--".to_string());
        args.extend(["sh".to_string(), "-c".to_string(), exec.command.clone()]);
        ("wsl".to_string(), args)
    }
}

#[async_trait]
impl ContainerRuntime for WslRuntime {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Wsl
    }

    async fn health_check(&self) -> Result<(), RuntimeError> {
        let output = Command::new(&self.wsl_binary)
            .arg("--status")
            .output()
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("wsl unavailable: {e}")))?;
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
        let RuntimeSpec::Wsl {
            distro,
            wrapper_cmd,
            workdir,
            ..
        } = spec
        else {
            return Err(RuntimeError::SpecMismatch {
                expected: RuntimeKind::Wsl,
                actual: spec.kind(),
            });
        };

        let meta_id = format!(
            "wsl:{}:{}:{}-{}",
            distro.as_deref().unwrap_or("default"),
            wrapper_cmd
                .as_deref()
                .or(self.default_wrapper.as_deref())
                .unwrap_or("native"),
            name,
            Uuid::new_v4().simple()
        );

        Ok(ContainerHandle {
            id: meta_id,
            kind: RuntimeKind::Wsl,
            workdir: workdir.clone(),
        })
    }

    async fn exec_thread(
        &self,
        handle: &ContainerHandle,
        exec: &ExecSpec,
    ) -> Result<ExecOutput, RuntimeError> {
        let parts: Vec<&str> = handle.id.splitn(4, ':').collect();
        let distro = parts
            .get(1)
            .copied()
            .filter(|d| *d != "default" && !d.is_empty());
        let wrapper = parts
            .get(2)
            .copied()
            .filter(|w| *w != "native" && !w.is_empty());

        let mut merged_exec = exec.clone();
        if merged_exec.workdir.is_none() {
            merged_exec.workdir = handle.workdir.clone();
        }

        let (bin, args) = Self::build_exec_args(distro, wrapper, &merged_exec);
        let mut cmd = Command::new(if bin == "wsl" { &self.wsl_binary } else { &bin });
        cmd.args(&args);
        if !merged_exec.env.is_empty() {
            for (k, v) in &merged_exec.env {
                cmd.env(k, v);
            }
            let existing_wslenv = std::env::var("WSLENV").ok();
            let wslenv = build_wslenv(
                existing_wslenv.as_deref(),
                merged_exec.env.keys().map(String::as_str),
            );
            if !wslenv.is_empty() {
                cmd.env("WSLENV", wslenv);
            }
        }
        let output = cmd.kill_on_drop(true).output().await?;
        Ok(ExecOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: decode_wsl_output(&output.stdout),
            stderr: decode_wsl_output(&output.stderr),
        })
    }

    async fn stop_process(&self, _handle: &ContainerHandle) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn remove_process(&self, _handle: &ContainerHandle) -> Result<(), RuntimeError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn builds_wsl_and_wslc_exec_args() {
        let exec = ExecSpec {
            command: "cargo test".into(),
            workdir: Some("/repo".into()),
            env: BTreeMap::new(),
        };

        let (bin, args) = WslRuntime::build_exec_args(Some("Ubuntu"), None, &exec);
        assert_eq!(bin, "wsl");
        assert_eq!(args[0..4], ["-d", "Ubuntu", "--cd", "/repo"]);

        let (bin2, args2) = WslRuntime::build_exec_args(Some("Ubuntu"), Some("wslc"), &exec);
        assert_eq!(bin2, "wslc");
        assert!(args2.contains(&"--distro".to_string()));
        assert!(args2.contains(&"Ubuntu".to_string()));

        let wslenv = build_wslenv(
            Some("EXISTING_VAR/p"),
            ["AIMP_BENCH_MARKER", "EXISTING_VAR", "FOO"],
        );
        assert_eq!(wslenv, "EXISTING_VAR/p:AIMP_BENCH_MARKER/u:FOO/u");
    }
}
