//! This process's CPU and memory, read from `/proc/self` (Linux; elsewhere
//! nothing is exported):
//!
//! - `process_cpu_seconds_total` — user + system CPU time (cumulative)
//! - `process_cpu_user_seconds_total`, `process_cpu_system_seconds_total`
//! - `process_resident_memory_bytes` — RSS (`VmRSS`)
//! - `process_resident_memory_peak_bytes` — peak RSS (`VmHWM`)
//! - `process_virtual_memory_bytes` — `VmSize`
//! - `process_threads`, `process_open_fds`
//!
//! The Prometheus `job` label tells the services apart.

use std::time::Duration;

/// Linux reports `/proc/<pid>/stat` times in USER_HZ, fixed at 100 for
/// userspace whatever the kernel's tick rate.
const USER_HZ: f64 = 100.0;

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Sample {
    pub user_seconds: f64,
    pub system_seconds: f64,
    pub rss_bytes: u64,
    pub rss_peak_bytes: u64,
    pub virtual_bytes: u64,
    pub threads: u64,
    pub open_fds: u64,
}

pub(crate) fn spawn_sampler() {
    if read().is_none() {
        tracing::debug!("no /proc/self: process metrics disabled");
        return;
    }
    let interval = std::env::var("MTM_PROCESS_SAMPLE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .filter(|ms: &u64| *ms > 0)
        .map_or(Duration::from_secs(5), Duration::from_millis);
    let spawned = std::thread::Builder::new()
        .name("process-metrics".into())
        .spawn(move || {
            loop {
                if let Some(sample) = read() {
                    record(&sample);
                }
                std::thread::sleep(interval);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "process metrics sampler not started");
    }
}

/// CPU times are cumulative but exported as float gauges: the `metrics`
/// counter type is integral, and whole seconds would hide a quiet service.
/// `rate(process_cpu_seconds_total[1m])` is cores in use.
fn record(sample: &Sample) {
    metrics::gauge!("process_cpu_seconds_total").set(sample.user_seconds + sample.system_seconds);
    metrics::gauge!("process_cpu_user_seconds_total").set(sample.user_seconds);
    metrics::gauge!("process_cpu_system_seconds_total").set(sample.system_seconds);
    metrics::gauge!("process_resident_memory_bytes").set(sample.rss_bytes as f64);
    metrics::gauge!("process_resident_memory_peak_bytes").set(sample.rss_peak_bytes as f64);
    metrics::gauge!("process_virtual_memory_bytes").set(sample.virtual_bytes as f64);
    metrics::gauge!("process_threads").set(sample.threads as f64);
    metrics::gauge!("process_open_fds").set(sample.open_fds as f64);
}

fn read() -> Option<Sample> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let mut sample = parse(&stat, &status)?;
    sample.open_fds = std::fs::read_dir("/proc/self/fd").map_or(0, |dir| dir.count() as u64);
    Some(sample)
}

/// `/proc/self/stat` for CPU times (fields 14 and 15, after the
/// parenthesised command name, which may contain spaces) and
/// `/proc/self/status` for memory and threads (`kB` values).
fn parse(stat: &str, status: &str) -> Option<Sample> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    // after_name starts at field 3 (state): utime is field 14, stime 15.
    let ticks = |field: usize| -> Option<f64> { fields.get(field - 3)?.parse::<f64>().ok() };
    let kib = |key: &str| -> u64 {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.trim().strip_suffix("kB"))
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(0, |kib| kib * 1024)
    };
    let threads = status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_default();
    Some(Sample {
        user_seconds: ticks(14)? / USER_HZ,
        system_seconds: ticks(15)? / USER_HZ,
        rss_bytes: kib("VmRSS:"),
        rss_peak_bytes: kib("VmHWM:"),
        virtual_bytes: kib("VmSize:"),
        threads,
        open_fds: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_and_status() {
        // A command name with spaces and a parenthesis, as comm allows.
        let stat = "4242 (mm (worker) 1) S 1 4242 4242 0 -1 4194560 2000 0 0 0 250 75 0 0 20 0 \
                    9 0 123456 1048576000 30000 18446744073709551615";
        let status = "Name:\tmm\nVmPeak:\t 1100000 kB\nVmSize:\t 1024000 kB\nVmHWM:\t  130000 kB\n\
                      VmRSS:\t  120000 kB\nThreads:\t9\n";
        let sample = parse(stat, status).expect("parses");
        assert_eq!(
            sample,
            Sample {
                user_seconds: 2.5,
                system_seconds: 0.75,
                rss_bytes: 120_000 * 1024,
                rss_peak_bytes: 130_000 * 1024,
                virtual_bytes: 1_024_000 * 1024,
                threads: 9,
                open_fds: 0,
            }
        );
    }

    #[test]
    fn reads_this_process() {
        let Some(sample) = read() else { return };
        assert!(sample.rss_bytes > 0);
        assert!(sample.threads >= 1);
        assert!(sample.open_fds >= 1);
    }
}
