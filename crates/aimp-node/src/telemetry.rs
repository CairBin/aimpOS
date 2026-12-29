use std::sync::Mutex;

#[derive(Debug, Clone, Copy, Default)]
pub struct HostTelemetry {
    pub total_memory_mb: u64,
    pub free_memory_mb: u64,
    pub cpu_usage_pct: f32,
}

/// Native OS telemetry sampler (Win32 kernel32, Linux /proc, macOS Mach)
/// reporting live host CPU utilization and available memory for cluster load-balancing.
#[derive(Default)]
pub struct HostTelemetrySampler {
    prev_cpu: Mutex<Option<(u64, u64)>>,
}

impl HostTelemetrySampler {
    pub fn new() -> Self {
        let sampler = Self::default();
        // Prime initial CPU counter so the first heartbeat already has a real delta.
        let _ = sampler.sample();
        sampler
    }

    pub fn sample(&self) -> HostTelemetry {
        let (total_mb, free_mb) = sample_memory_mb();
        let cpu_pct = match sample_cpu_ticks() {
            Some((idle, total)) => {
                let mut prev = self.prev_cpu.lock().unwrap();
                let pct = match *prev {
                    Some((prev_idle, prev_total)) if total > prev_total => {
                        let d_idle = idle.saturating_sub(prev_idle);
                        let d_total = total.saturating_sub(prev_total);
                        let busy = d_total.saturating_sub(d_idle);
                        ((busy as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0) as f32
                    }
                    _ => 0.0,
                };
                *prev = Some((idle, total));
                pct
            }
            None => 0.0,
        };
        HostTelemetry {
            total_memory_mb: total_mb,
            free_memory_mb: free_mb,
            cpu_usage_pct: (cpu_pct * 10.0).round() / 10.0,
        }
    }
}

#[cfg(target_os = "windows")]
fn sample_memory_mb() -> (u64, u64) {
    #[allow(dead_code)]
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 {
        (
            status.ull_total_phys / (1024 * 1024),
            status.ull_avail_phys / (1024 * 1024),
        )
    } else {
        (0, 0)
    }
}

#[cfg(target_os = "windows")]
fn sample_cpu_ticks() -> Option<(u64, u64)> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }
    impl FileTime {
        fn as_u64(self) -> u64 {
            ((self.dw_high_date_time as u64) << 32) | (self.dw_low_date_time as u64)
        }
    }
    extern "system" {
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    let mut idle = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let mut kernel = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let mut user = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok != 0 {
        // On Windows, `kernel` already includes `idle`.
        let total = kernel.as_u64().saturating_add(user.as_u64());
        Some((idle.as_u64(), total))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn sample_memory_mb() -> (u64, u64) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    if total_kb == 0 {
        (0, 0)
    } else {
        (total_kb / 1024, avail_kb / 1024)
    }
}

#[cfg(target_os = "linux")]
fn sample_cpu_ticks() -> Option<(u64, u64)> {
    let raw = std::fs::read_to_string("/proc/stat").ok()?;
    let first = raw.lines().next()?;
    let nums: Vec<u64> = first
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(*nums.get(4).unwrap_or(&0));
    let total: u64 = nums.iter().sum();
    Some((idle, total))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn sample_memory_mb() -> (u64, u64) {
    (0, 0)
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn sample_cpu_ticks() -> Option<(u64, u64)> {
    None
}

// Retain one host port for this process instead of acquiring a send right on each tick.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn mac_host() -> libc::mach_port_t {
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

#[cfg(target_os = "macos")]
fn sample_memory_mb() -> (u64, u64) {
    let mut total = 0u64;
    let mut size = std::mem::size_of_val(&total);
    let mut stats = std::mem::MaybeUninit::<libc::vm_statistics>::zeroed();
    let mut count = (std::mem::size_of::<libc::vm_statistics>()
        / std::mem::size_of::<libc::integer_t>()) as u32;
    // SAFETY: each output buffer matches its selector, with byte and word counts respectively.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        if page <= 0
            || libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                std::ptr::addr_of_mut!(total).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) != 0
            || libc::host_statistics(
                mac_host(),
                libc::HOST_VM_INFO,
                stats.as_mut_ptr().cast(),
                &mut count,
            ) != libc::KERN_SUCCESS
        {
            return (0, 0);
        }
        let stats = stats.assume_init();
        let reclaimable =
            (u64::from(stats.free_count) + u64::from(stats.inactive_count)) * page as u64;
        (total >> 20, reclaimable.min(total) >> 20)
    }
}

#[cfg(target_os = "macos")]
fn sample_cpu_ticks() -> Option<(u64, u64)> {
    let mut load = std::mem::MaybeUninit::<libc::host_cpu_load_info>::zeroed();
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: HOST_CPU_LOAD_INFO fills exactly the four integer counters in this structure.
    unsafe {
        if libc::host_statistics(
            mac_host(),
            libc::HOST_CPU_LOAD_INFO,
            load.as_mut_ptr().cast(),
            &mut count,
        ) != libc::KERN_SUCCESS
        {
            return None;
        }
        let ticks = load.assume_init().cpu_ticks.map(u64::from);
        Some((
            ticks[libc::CPU_STATE_IDLE as usize],
            ticks.into_iter().sum(),
        ))
    }
}

/// Best effort, only used by workers advertising GPUs. Unknown is distinct from zero load.
pub(crate) async fn gpu_load() -> Option<f32> {
    let mut cmd = tokio::process::Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=utilization.gpu",
        "--format=csv,noheader,nounits",
    ])
    .kill_on_drop(true)
    .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    gpu_average(std::str::from_utf8(&output.stdout).ok()?)
}

fn gpu_average(raw: &str) -> Option<f32> {
    let mut total = 0.0;
    let mut count = 0;
    for row in raw.lines().filter(|line| !line.trim().is_empty()) {
        let pct: f32 = row.trim().parse().ok()?;
        if !(0.0..=100.0).contains(&pct) {
            return None;
        }
        total += pct;
        count += 1;
    }
    (count > 0).then(|| total / count as f32)
}

#[cfg(test)]
mod tests {
    #[test]
    fn gpu_reports_distinguish_idle_from_unavailable() {
        assert_eq!(super::gpu_average("0"), Some(0.0));
        assert_eq!(super::gpu_average("30\r\n70\r\n"), Some(50.0));
        for raw in ["", "N/A", "101", "NaN", "20\nN/A"] {
            assert_eq!(super::gpu_average(raw), None);
        }
    }

    use super::*;

    #[test]
    fn samples_real_host_memory_and_bounded_cpu() {
        let sampler = HostTelemetrySampler::new();
        std::thread::sleep(std::time::Duration::from_millis(25));
        let snap = sampler.sample();
        assert!(snap.total_memory_mb >= 256);
        assert!(snap.free_memory_mb <= snap.total_memory_mb);
        assert!((0.0..=100.0).contains(&snap.cpu_usage_pct));
    }
}
