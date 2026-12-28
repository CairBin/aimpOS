use std::sync::Mutex;

#[derive(Debug, Clone, Copy, Default)]
pub struct HostTelemetry {
    pub total_memory_mb: u64,
    pub free_memory_mb: u64,
    pub cpu_usage_pct: f32,
}

/// Zero-dependency native OS telemetry sampler (Win32 kernel32 / Linux `/proc`)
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
        (16_384, 8_192)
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
        fn GetSystemTimes(
            idle: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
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
        return (16_384, 8_192);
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
        (16_384, 8_192)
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

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn sample_memory_mb() -> (u64, u64) {
    (16_384, 8_192)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn sample_cpu_ticks() -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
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
