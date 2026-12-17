//! The memory of the process, for `ferrobase build`, and the free memory of the system, for the memory check of an
//! operation (plan 4c, ruling 23).

/// The free memory (ruling 23), or `None` on a system with no reader.
#[must_use]
pub fn available_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let max = std::fs::read_to_string("/sys/fs/cgroup/memory.max").ok();
    let current = std::fs::read_to_string("/sys/fs/cgroup/memory.current").ok();
    free_of(&meminfo, max.as_deref(), current.as_deref())
}

/// The free memory from the text of `/proc/meminfo` (the `MemAvailable` line, in KiB), lowered to `memory.max -
/// memory.current` of cgroup v2 when both texts are given and `memory.max` is a number (`max` means no limit).
#[must_use]
pub fn free_of(meminfo: &str, cgroup_max: Option<&str>, cgroup_current: Option<&str>) -> Option<u64> {
    let available = meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix("MemAvailable:")?;
        let kib: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
        kib.checked_mul(1024)
    })?;
    // `max` (no limit) and a text that is not a number leave the meminfo value.
    let limit = cgroup_max.and_then(|text| text.trim().parse::<u64>().ok());
    let used = cgroup_current.and_then(|text| text.trim().parse::<u64>().ok());
    Some(match (limit, used) {
        (Some(limit), Some(used)) => available.min(limit.saturating_sub(used)),
        _ => available,
    })
}

/// The need of a loaded idle pool of `settings` (ruling 23): one runtime of each write runtime and one call place of
/// each shared thread. It is not a cap of the calls.
#[must_use]
pub fn pool_need_bytes(settings: &ferrobase_js::PoolSettings) -> u64 {
    let runtimes = (settings.write_runtimes as u64).saturating_mul(settings.runtime.memory_bytes as u64);
    let calls = (settings.shared_threads as u64).saturating_mul(settings.shared_call_memory_bytes as u64);
    runtimes.saturating_add(calls)
}

/// Refuses an operation whose `need` is above the `free` memory.
///
/// # Errors
/// The text `not_enough_memory` with the need and the free memory.
pub fn check_memory(need: u64, free: Option<u64>) -> Result<(), String> {
    match free {
        Some(free) if need > free => Err(format!("not_enough_memory: the operation needs {need} bytes and {free} bytes are free")),
        Some(_) => Ok(()),
        None => {
            tracing::info!("memory_check_skipped: this system has no reader of the free memory");
            Ok(())
        }
    }
}

/// The highest resident set size that this process has had, in bytes, from the operating system
/// (`getrusage`, `ru_maxrss`: bytes on macOS, KiB elsewhere). `None` where the platform gives no such
/// value (not Unix) or the call fails; the caller then reports no number.
#[must_use]
pub fn peak_resident_bytes() -> Option<u64> {
    #[cfg(unix)]
    {
        let usage = nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF).ok()?;
        let raw = u64::try_from(usage.max_rss()).ok()?;
        Some(if cfg!(target_os = "macos") { raw } else { raw.saturating_mul(1024) })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_running_test_process_has_a_peak_of_some_megabytes() {
        let peak = super::peak_resident_bytes().unwrap();
        assert!((1 << 20..1 << 40).contains(&peak), "{peak}");
    }
}
