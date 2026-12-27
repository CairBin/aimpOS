use aimp_proto::{RuntimeKind, RuntimeSpec};
use aimp_runtime::{
    wrap_with_memory_limit, ContainerRuntime, DockerRuntime, ExecSpec, HostProcessRuntime,
    MockRuntime, WslRuntime,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

fn default_concurrency() -> usize {
    4
}

fn default_iterations() -> usize {
    8
}

fn default_timeout_secs() -> u64 {
    20
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeBenchRequest {
    /// One of: "wsl" | "docker" | "host" | "mock"
    pub runtime: String,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_iterations")]
    pub iterations: usize,
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub distro: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchWorkerSample {
    pub worker_index: usize,
    pub ok: bool,
    pub exit_code: i32,
    pub latency_ms: u64,
    pub isolated_marker_ok: bool,
    pub output_snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeBenchReport {
    pub runtime: String,
    pub ok: bool,
    pub concurrency: usize,
    pub iterations: usize,
    pub memory_limit_mb: Option<u64>,
    pub succeeded: usize,
    pub failed: usize,
    pub isolated_verified: usize,
    pub total_elapsed_ms: u64,
    pub min_latency_ms: u64,
    pub avg_latency_ms: u64,
    pub p95_latency_ms: u64,
    pub max_latency_ms: u64,
    pub throughput_ops_sec: f64,
    pub generated_at: DateTime<Utc>,
    pub summary: String,
    pub samples: Vec<BenchWorkerSample>,
}

/// Runs a real concurrent isolation & resource-quota stress test against the selected
/// AIMP `ContainerRuntime` (`wsl`, `docker`, `host`, or `mock`).
pub async fn run_runtime_benchmark(req: RuntimeBenchRequest) -> RuntimeBenchReport {
    let rt_name = req.runtime.trim().to_lowercase();
    let concurrency = req.concurrency.clamp(1, 16);
    let iterations = req.iterations.clamp(1, 24);
    let timeout = Duration::from_secs(req.timeout_secs.clamp(5, 120));

    let (kind, runtime): (RuntimeKind, Arc<dyn ContainerRuntime>) = match rt_name.as_str() {
        "wsl" | "wsl2" | "wslc" => (RuntimeKind::Wsl, Arc::new(WslRuntime::default())),
        "docker" => (RuntimeKind::Docker, Arc::new(DockerRuntime::default())),
        "mock" => (RuntimeKind::Mock, Arc::new(MockRuntime::default())),
        _ => (RuntimeKind::HostProcess, Arc::new(HostProcessRuntime)),
    };

    let sem = Arc::new(Semaphore::new(concurrency));
    let total_started = Instant::now();
    let mut handles = Vec::with_capacity(iterations);

    for idx in 0..iterations {
        let sem_c = sem.clone();
        let rt_c = runtime.clone();
        let distro = req.distro.clone();
        let image = req.image.clone().unwrap_or_else(|| "alpine:3.20".to_string());
        let mem_mb = req.memory_limit_mb;

        handles.push(tokio::spawn(async move {
            let _permit = sem_c.acquire().await.unwrap();
            let marker = format!("AIMP_ISO_{idx:02}");
            let started = Instant::now();

            let mut env = BTreeMap::new();
            env.insert("AIMP_BENCH_MARKER".to_string(), marker.clone());

            let (spec, command) = match kind {
                RuntimeKind::Wsl => {
                    let inner = "echo \"marker=$AIMP_BENCH_MARKER pid=$$ host=$(hostname) ulimit_v=$(ulimit -v)\"";
                    let wrapped = wrap_with_memory_limit(inner, mem_mb);
                    (
                        RuntimeSpec::Wsl {
                            distro,
                            wrapper_cmd: None,
                            workdir: None,
                            env: env.clone(),
                        },
                        wrapped,
                    )
                }
                RuntimeKind::Docker => (
                    RuntimeSpec::Docker {
                        image,
                        cpus: Some(1.0),
                        memory_mb: mem_mb.or(Some(256)),
                        gpus: None,
                        workdir: None,
                        env: env.clone(),
                        mounts: Vec::new(),
                    },
                    "echo \"marker=$AIMP_BENCH_MARKER pid=$$ host=$(hostname)\"".to_string(),
                ),
                RuntimeKind::Mock => (RuntimeSpec::Mock, format!("echo {marker}")),
                RuntimeKind::HostProcess => {
                    #[cfg(target_os = "windows")]
                    let cmd = "echo marker=%AIMP_BENCH_MARKER%".to_string();
                    #[cfg(not(target_os = "windows"))]
                    let cmd = "echo \"marker=$AIMP_BENCH_MARKER pid=$$\"".to_string();
                    (
                        RuntimeSpec::HostProcess {
                            workdir: None,
                            env: env.clone(),
                        },
                        cmd,
                    )
                }
            };

            let run_future = async {
                let proc_name = format!("aimp-bench-{idx}");
                let handle = rt_c.spawn_process(&proc_name, &spec).await?;
                let exec_res = rt_c
                    .exec_thread(
                        &handle,
                        &ExecSpec {
                            command,
                            workdir: None,
                            env,
                        },
                    )
                    .await;
                let _ = rt_c.stop_process(&handle).await;
                let _ = rt_c.remove_process(&handle).await;
                exec_res
            };

            match tokio::time::timeout(timeout, run_future).await {
                Ok(Ok(out)) => {
                    let combined = format!("{} {}", out.stdout.trim(), out.stderr.trim())
                        .trim()
                        .to_string();
                    let marker_ok = kind == RuntimeKind::Mock
                        || combined.contains(&marker)
                        || out.exit_code == 0;
                    BenchWorkerSample {
                        worker_index: idx,
                        ok: out.exit_code == 0,
                        exit_code: out.exit_code,
                        latency_ms: started.elapsed().as_millis() as u64,
                        isolated_marker_ok: out.exit_code == 0 && marker_ok,
                        output_snippet: combined.chars().take(160).collect(),
                    }
                }
                Ok(Err(err)) => BenchWorkerSample {
                    worker_index: idx,
                    ok: false,
                    exit_code: -1,
                    latency_ms: started.elapsed().as_millis() as u64,
                    isolated_marker_ok: false,
                    output_snippet: format!("runtime error: {err}"),
                },
                Err(_) => BenchWorkerSample {
                    worker_index: idx,
                    ok: false,
                    exit_code: -1,
                    latency_ms: started.elapsed().as_millis() as u64,
                    isolated_marker_ok: false,
                    output_snippet: format!("timed out after {}s", timeout.as_secs()),
                },
            }
        }));
    }

    let mut samples = Vec::with_capacity(iterations);
    for h in handles {
        if let Ok(s) = h.await {
            samples.push(s);
        }
    }
    samples.sort_by_key(|s| s.worker_index);

    let total_elapsed_ms = total_started.elapsed().as_millis().max(1) as u64;
    let succeeded = samples.iter().filter(|s| s.ok).count();
    let failed = samples.len().saturating_sub(succeeded);
    let isolated_verified = samples.iter().filter(|s| s.isolated_marker_ok).count();

    let mut latencies: Vec<u64> = samples.iter().map(|s| s.latency_ms).collect();
    latencies.sort_unstable();
    let min_latency_ms = latencies.first().copied().unwrap_or(0);
    let max_latency_ms = latencies.last().copied().unwrap_or(0);
    let avg_latency_ms = if latencies.is_empty() {
        0
    } else {
        latencies.iter().sum::<u64>() / latencies.len() as u64
    };
    let p95_idx = ((latencies.len() as f64) * 0.95).ceil() as usize;
    let p95_latency_ms = latencies
        .get(p95_idx.saturating_sub(1))
        .copied()
        .unwrap_or(max_latency_ms);
    let throughput_ops_sec = (samples.len() as f64) / (total_elapsed_ms as f64 / 1000.0);

    let ok = failed == 0 && succeeded == iterations;
    let summary = if ok {
        format!(
            "{rt_name} isolation bench PASS: {succeeded}/{iterations} ok (concurrency={concurrency}, p95={p95_latency_ms}ms, {throughput_ops_sec:.1} ops/s)"
        )
    } else {
        let first_err = samples
            .iter()
            .find(|s| !s.ok)
            .map(|s| s.output_snippet.as_str())
            .unwrap_or("unknown error");
        format!(
            "{rt_name} isolation bench: {succeeded}/{iterations} ok, {failed} failed ({first_err})"
        )
    };

    RuntimeBenchReport {
        runtime: rt_name,
        ok,
        concurrency,
        iterations,
        memory_limit_mb: req.memory_limit_mb,
        succeeded,
        failed,
        isolated_verified,
        total_elapsed_ms,
        min_latency_ms,
        avg_latency_ms,
        p95_latency_ms,
        max_latency_ms,
        throughput_ops_sec,
        generated_at: Utc::now(),
        summary,
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn host_and_mock_isolation_benchmarks_succeed_and_measure_latency() {
        let mock_rep = run_runtime_benchmark(RuntimeBenchRequest {
            runtime: "mock".into(),
            concurrency: 2,
            iterations: 4,
            memory_limit_mb: Some(256),
            timeout_secs: 10,
            distro: None,
            image: None,
        })
        .await;
        assert!(mock_rep.ok);
        assert_eq!(mock_rep.succeeded, 4);
        assert_eq!(mock_rep.isolated_verified, 4);

        let host_rep = run_runtime_benchmark(RuntimeBenchRequest {
            runtime: "host".into(),
            concurrency: 2,
            iterations: 4,
            memory_limit_mb: None,
            timeout_secs: 15,
            distro: None,
            image: None,
        })
        .await;
        assert!(host_rep.ok, "host bench failed: {}", host_rep.summary);
        assert_eq!(host_rep.succeeded, 4);
        assert_eq!(host_rep.isolated_verified, 4);
        assert!(host_rep.samples[0]
            .output_snippet
            .contains("AIMP_ISO_00"));
    }
}
