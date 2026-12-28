//! CPU topology detection and thread/process pinning for big.LITTLE / Prime-core SoCs.

use std::fs;
use std::io;

const CPU_SYSFS: &str = "/sys/devices/system/cpu";

/// Returns `(cpu_index, cpuinfo_max_freq_khz)` for every online-visible CPU, fastest first.
/// Missing frequency information is reported as 0 and sorts last.
pub fn cpus_by_performance() -> Vec<(usize, u64)> {
    let mut cpus = Vec::new();
    let Ok(entries) = fs::read_dir(CPU_SYSFS) else {
        return cpus;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(idx) = name
            .to_string_lossy()
            .strip_prefix("cpu")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        let freq = fs::read_to_string(format!("{CPU_SYSFS}/cpu{idx}/cpufreq/cpuinfo_max_freq"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        cpus.push((idx, freq));
    }
    cpus.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    cpus
}

/// CPUs that share the highest max frequency: the "performance" cluster.
/// If frequencies are unavailable, returns every CPU so pinning never leaves an empty set.
pub fn performance_cores() -> Vec<usize> {
    let cpus = cpus_by_performance();
    let Some(&(_, top)) = cpus.first() else {
        return Vec::new();
    };
    if top == 0 {
        return cpus.into_iter().map(|(i, _)| i).collect();
    }
    cpus.into_iter()
        .filter(|&(_, f)| f == top)
        .map(|(i, _)| i)
        .collect()
}

/// CPUs outside the performance cluster (efficiency cores), used for background work.
pub fn efficiency_cores() -> Vec<usize> {
    let perf = performance_cores();
    cpus_by_performance()
        .into_iter()
        .map(|(i, _)| i)
        .filter(|i| !perf.contains(i))
        .collect()
}

/// Pins `pid` (a process or, on Linux, a single thread id) to the given CPUs.
pub fn set_affinity(pid: libc::pid_t, cpus: &[usize]) -> io::Result<()> {
    if cpus.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty CPU set"));
    }
    // SAFETY: cpu_set_t is a plain bitmask; zeroed is a valid initial value.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for &cpu in cpus {
        // SAFETY: CPU_SET only writes a bit inside `set`.
        unsafe { libc::CPU_SET(cpu, &mut set) };
    }
    // SAFETY: `set` is a valid, initialised cpu_set_t of the size we pass.
    let rc = unsafe {
        libc::sched_setaffinity(pid, std::mem::size_of::<libc::cpu_set_t>(), &set)
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Pins a process to the performance cluster. Returns the CPUs used.
pub fn pin_to_performance(pid: u32) -> io::Result<Vec<usize>> {
    let cores = performance_cores();
    set_affinity(pid as libc::pid_t, &cores)?;
    Ok(cores)
}
