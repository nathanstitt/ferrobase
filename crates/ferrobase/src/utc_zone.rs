//! Local time in server JS is UTC on every host (lane js-utc, ruling 1). QuickJS reads the zone of the process from the
//! C library, which reads `TZ`. In a zone with an offset, QuickJS also gives wrong instants: `set_date_fields` (used by
//! the `Date` constructor with fields, the parse of text with no zone, and the local setters) adds
//! `getTimezoneOffset(ti)` where `ti` is the local time taken as UTC, so it reads the offset at a time that is wrong by the
//! offset itself, and near a daylight-time change it takes the offset of the other side. With `TZ=UTC` the offset is 0
//! at each instant, so local and UTC methods agree and the error cannot happen.
//!
//! Each `main` calls [`exec_on_utc`] directly after the convert-worker check, before any thread starts and before any
//! descriptor is opened: when `TZ` is not exactly `UTC`, the process execs its own binary again with the same
//! arguments, the same environment plus `TZ=UTC`, and the same descriptors. The convert worker runs no JS and keeps the
//! empty environment of its spawn.
//! The exec keeps the pid, so a `LISTEN_PID` check still names the process. No `unsafe` (`setenv`, `tzset`) is needed:
//! the new image starts with `TZ=UTC` in its environment, and so never execs again.
use std::process::ExitCode;

/// The zone of the process, as the value of `TZ`.
pub const ZONE: &str = "UTC";

/// With this variable set, a test binary (feature `test-support`) writes [`REEXEC_LINE`] to stderr just before the
/// exec, so that a test can count the execs. Without it the binary writes nothing: the tests that read stderr exactly
/// do not see the line.
#[cfg(feature = "test-support")]
pub const SHOW_REEXEC_ENV: &str = "FERROBASE_TEST_SHOW_REEXEC";

/// The line of [`SHOW_REEXEC_ENV`].
#[cfg(feature = "test-support")]
pub const REEXEC_LINE: &str = "reexec: TZ=UTC";

/// Execs the running binary with `TZ=UTC` when `TZ` is not exactly `UTC`. Call it in `main` directly after the
/// convert-worker check, before any thread starts and before any descriptor is opened.
///
/// Returns `None` when `TZ` is `UTC` already: `main` goes on. When the exec fails, a line on stderr and `Some` of exit
/// code 1: the process never goes on in the host zone. On success it does not return.
#[cfg(unix)]
#[must_use]
pub fn exec_on_utc() -> Option<ExitCode> {
    use std::os::unix::process::CommandExt as _;

    if std::env::var_os("TZ").is_some_and(|zone| zone == ZONE) {
        #[cfg(target_os = "linux")]
        name_after_binary();
        return None;
    }
    let program = match ferrobase_convert::service::running_binary() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("error: the running binary is not known, so it cannot start again with TZ=UTC: {error}");
            return Some(ExitCode::FAILURE);
        }
    };
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(&program);
    if let Some(arg0) = args.next() {
        command.arg0(arg0);
    }
    // Stdio and the other descriptors are inherited as they are; the environment is inherited, plus `TZ` and the zone of
    // the caller (ruling 25 of plan test-e2e: `test e2e` gives it back to Playwright).
    command.args(args).env("TZ", ZONE).env(CALLER_ZONE_ENV, kept_zone(std::env::var_os("TZ").as_deref()));
    #[cfg(feature = "test-support")]
    if std::env::var_os(SHOW_REEXEC_ENV).is_some() {
        eprintln!("{REEXEC_LINE}");
    }
    let error = command.exec();
    eprintln!(
        "error: the binary could not start again with TZ=UTC ({}): {error}; set TZ=UTC in the environment to skip this step",
        program.display()
    );
    Some(ExitCode::FAILURE)
}

/// The exec of `/proc/self/exe` makes the kernel name the process `exe` (the base name of the exec path), so `ps`,
/// `pgrep ferrobase` and the journal field `_COMM` would show `exe`. This names it again after the file name of its
/// binary (cut to the 15 bytes that the kernel keeps). It runs on the main thread before any other thread starts, so
/// the name of the thread is the name of the process. A process with another name (a start with `TZ=UTC` and no exec)
/// is left as it is. A failure is ignored: the name is cosmetic.
#[cfg(target_os = "linux")]
fn name_after_binary() {
    use std::os::unix::ffi::OsStrExt as _;

    if std::fs::read("/proc/self/comm").ok().as_deref() != Some(b"exe\n".as_slice()) {
        return;
    }
    let Ok(binary) = std::env::current_exe() else {
        return;
    };
    let Some(name) = binary.file_name() else {
        return;
    };
    // The link of a binary that was deleted or replaced after the start ends with this mark.
    let name = name.as_bytes();
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    if name == b"exe" {
        return;
    }
    let name = name.get(..15).unwrap_or(name);
    if let Ok(name) = std::ffi::CString::new(name) {
        let _ = nix::sys::prctl::set_name(&name);
    }
}

/// The private variable in which the exec keeps the `TZ` of the caller: `unset` when the caller had none, else `set:` and
/// the value. Only `ferrobase test e2e` reads it, and gives the zone back to its Playwright child (plan test-e2e, ruling
/// 25); the engine stays on UTC.
pub const CALLER_ZONE_ENV: &str = "FERROBASE_CALLER_TZ";

/// The value of [`CALLER_ZONE_ENV`] for the `TZ` `zone` of the caller.
#[cfg(unix)]
fn kept_zone(zone: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    match zone {
        None => "unset".into(),
        Some(zone) => {
            let mut kept = std::ffi::OsString::from("set:");
            kept.push(zone);
            kept
        }
    }
}

/// The `TZ` of the caller of this process: `None` when the caller had none. With no kept value, the process started
/// with `TZ=UTC` and did not exec, so the caller had `UTC`. A kept value of another form counts as none kept.
#[cfg(unix)]
#[must_use]
pub fn caller_zone() -> Option<std::ffi::OsString> {
    caller_zone_of(std::env::var_os(CALLER_ZONE_ENV).as_deref())
}

/// [`caller_zone`] of the kept value `kept`.
#[cfg(unix)]
fn caller_zone_of(kept: Option<&std::ffi::OsStr>) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt as _;
    let Some(kept) = kept else { return Some(ZONE.into()) };
    if kept.as_bytes() == b"unset" {
        return None;
    }
    match kept.as_bytes().strip_prefix(b"set:") {
        Some(zone) => Some(std::ffi::OsStr::from_bytes(zone).to_os_string()),
        None => Some(ZONE.into()),
    }
}

/// No system other than unix can exec in place. The process does not go on in the host zone: it starts only with
/// `TZ=UTC` set.
#[cfg(not(unix))]
#[must_use]
pub fn exec_on_utc() -> Option<ExitCode> {
    if std::env::var_os("TZ").is_some_and(|zone| zone == ZONE) {
        return None;
    }
    eprintln!("error: set TZ=UTC to start ferrobase on this system (server JS runs on UTC)");
    Some(ExitCode::FAILURE)
}

#[cfg(all(test, unix))]
mod tests {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    use super::{ZONE, caller_zone_of, kept_zone};

    #[test]
    fn the_kept_zone_gives_back_the_zone_of_the_caller() {
        let odd = OsStr::from_bytes(b"zone-\xff");
        for zone in [None, Some(OsStr::new("")), Some(OsStr::new("Europe/Berlin")), Some(odd)] {
            let kept = kept_zone(zone);
            assert_eq!(caller_zone_of(Some(&kept)).as_deref(), zone, "{kept:?}");
        }
        assert_eq!(caller_zone_of(None).as_deref(), Some(OsStr::new(ZONE)), "no exec: the caller had UTC");
        assert_eq!(caller_zone_of(Some(OsStr::new("other"))).as_deref(), Some(OsStr::new(ZONE)));
    }
}
