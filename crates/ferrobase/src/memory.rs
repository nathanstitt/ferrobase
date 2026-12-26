//! The memory of the process, for `ferrobase build`, and the free memory of the system, for the memory check of an
//! operation (plan 4c, ruling 23).

use std::path::Path;

/// The free memory (ruling 23), or `None` on a system with no reader.
#[must_use]
pub fn available_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    free_with_cgroup(&meminfo, Path::new("/sys/fs/cgroup"), &own)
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

/// The free memory of the cgroup of the process.
#[must_use]
pub fn cgroup_free(root: &Path, proc_cgroup: &str) -> Option<u64> {
    let own = proc_cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    // A `..` or an empty part is dropped, so the path cannot leave `root`.
    let parts: Vec<&str> = own.trim().split('/').filter(|part| !part.is_empty() && *part != "." && *part != "..").collect();
    (0..=parts.len()).filter_map(|depth| level_free(&parts[..depth].iter().fold(root.to_path_buf(), |dir, part| dir.join(part)))).min()
}

/// What one cgroup directory has left: `memory.max` less `memory.current`, where the inactive file cache of
/// `memory.stat` does not count as used (the kernel can drop it). `None` when it has no number limit.
fn level_free(dir: &Path) -> Option<u64> {
    let number = |name: &str| std::fs::read_to_string(dir.join(name)).ok()?.trim().parse::<u64>().ok();
    let limit = number("memory.max")?;
    let current = number("memory.current")?;
    let cache = std::fs::read_to_string(dir.join("memory.stat"))
        .ok()
        .and_then(|stat| stat.lines().find_map(|line| line.strip_prefix("inactive_file ")?.trim().parse::<u64>().ok()));
    Some(limit.saturating_sub(current.saturating_sub(cache.unwrap_or(0))))
}

/// The free memory of the system from `meminfo`, lowered by the cgroup of the process (`proc_cgroup` is the text of
/// `/proc/self/cgroup`; `root` is the mount of cgroup v2).
#[must_use]
pub fn free_with_cgroup(meminfo: &str, root: &Path, proc_cgroup: &str) -> Option<u64> {
    let available = free_of(meminfo, None, None)?;
    Some(cgroup_free(root, proc_cgroup).map_or(available, |free| available.min(free)))
}

/// The need of a loaded idle pool of `settings` (ruling 23): one runtime of each write runtime, and on each shared thread
/// one call place for each runtime that the thread keeps (`PoolSettings::kept_runtimes`; g105), at least one (a call)
/// and at most the places of the thread. It is not a cap of the calls.
///
/// Each runtime counts its call memory, the growth cap and the loaded size (`ferrobase_js::place_bytes`; G125). The
/// loaded size is the largest one of the runtimes that this start loaded: 0 before the first load, as at the open of an
/// org of a shard.
#[must_use]
pub fn pool_need_bytes(settings: &ferrobase_js::PoolSettings) -> u64 {
    let wide = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    let place = |call_memory: usize| wide(ferrobase_js::place_bytes(settings.counts.loaded_bytes(), call_memory));
    let runtimes = wide(settings.write_runtimes).saturating_mul(place(settings.runtime.memory_bytes));
    let places = settings.kept_runtimes().min(settings.places_of_a_thread()).max(1);
    let calls = wide(settings.shared_threads).saturating_mul(wide(places)).saturating_mul(place(settings.shared_call_memory_bytes));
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
