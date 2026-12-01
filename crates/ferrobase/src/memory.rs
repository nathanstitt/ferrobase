//! The memory of the process, for `ferrobase build`.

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
