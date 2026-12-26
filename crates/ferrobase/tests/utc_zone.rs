//! Local time in server JS is UTC on every host (lane js-utc): the binary starts itself again with `TZ=UTC` when `TZ` is
//! not `UTC`, in `main` directly after the convert-worker check, before any thread starts and before any descriptor is
//! opened. Cron schedules are UTC too. The fixture `tests/fixtures/utc_zone` has the package `zone`, whose seed,
//! `before` hook and route compute local-time values in server JS.
//!
//! The host zones are POSIX TZ strings, so that no tzdata is needed. No test sleeps or bounds a time: each wait is on a
//! line or on the end of a process, and `HANG_GUARD` is a failure path only.
#![cfg(unix)]
use crate::common;

use std::{
    ffi::OsStr,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::ffi::OsStrExt as _,
    path::Path,
    process::{Child, ChildStderr, Stdio},
    sync::mpsc::Receiver,
};

use common::{
    PUBLIC_URL, copy_dir, ferrobase, ferrobase_test, guarded_output,
    seed::{db_of, table},
    serve_command, start_command, wait_guarded,
};
use ferrobase::utc_zone::{REEXEC_LINE, SHOW_REEXEC_ENV as SHOW_REEXEC};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/utc_zone");
/// Auckland: UTC+12, and UTC+13 from the last Sunday of September (2027-09-26) to the first Sunday of April.
const AUCKLAND: &str = "NZST-12NZDT,M9.5.0,M4.1.0/3";
/// Los Angeles: UTC-8, and UTC-7 from the second Sunday of March (2027-03-14, where 02:30 does not exist).
const LOS_ANGELES: &str = "PST8PDT,M3.2.0,M11.1.0";
const HELD_LINE: &str = "held at the first step of main";

/// The values that the server JS of the fixture computes, as UTC gives them.
fn utc_values() -> Value {
    json!({
        "midnight": "2027-09-26T00:00:00.000Z",
        "gap": "2027-03-14T02:30:00.000Z",
        "offsetSeptember": 0,
        "offsetJanuary": 0,
        "hours": 12,
        "setHours": "2027-09-26T00:00:00.000Z",
        "parsedLocal": "2027-09-26T00:00:00.000Z",
    })
}

/// A copy of the fixture with a link to the example's `node_modules` (the schema imports `@ferrobase/client/schema`).
fn zone_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(common::EXAMPLE).join("node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// The JSON text of the field `field` of the one row of `zone_dates`.
fn stored(db: &Path, field: &str) -> Value {
    let rows = table(db, "zone_dates");
    assert_eq!(rows.len(), 1, "one seeded row: {rows:?}");
    let text = rows[0][field].as_str().unwrap_or_else(|| panic!("no text in {field}: {rows:?}"));
    serde_json::from_str(text).unwrap()
}

/// The seed (and the `before` hook of the row it puts) and the route of the fixture, with the host zone `zone`.
fn server_js_has_utc_local_time(zone: &str) {
    let app = zone_app();
    let data = ferrobase_testlog::private_tempdir();
    // Before the seed: the seed or the serve can plan the `_cron` row.
    let started = now_ms();
    let mut seed =
        ferrobase(&["seed", "--data", data.path().to_str().unwrap(), "--app", app.path().to_str().unwrap(), "--env", "test", "--json"]);
    seed.arg("--test-held-limits").env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL).env("TZ", zone);
    let output = guarded_output(&mut seed);
    assert!(output.status.success(), "the seed failed: {}", String::from_utf8_lossy(&output.stderr));
    let db = db_of(data.path());
    assert_eq!(stored(&db, "seed"), utc_values(), "the seed with TZ={zone}");
    assert_eq!(stored(&db, "hook"), utc_values(), "the before hook with TZ={zone}");
    let server = start_command(serve_command(app.path(), data.path()).env("TZ", zone));
    let answer = ureq::get(&format!("{}/api/zone/dates", server.url)).call().unwrap().into_string().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), utc_values(), "the route with TZ={zone}");
    let cron = table(&db, "_cron");
    let gap: Vec<_> = cron.iter().filter(|row| row["package"] == "zone" && row["name"] == "gap").collect();
    assert_eq!(gap.len(), 1, "the schedule of the fixture: {cron:?}");
    assert_eq!(gap[0]["next_at"].as_i64(), Some(next_gap_after(started)), "the next run of `30 2 14 3 *` with TZ={zone}");
}

/// The time now, in ms since the epoch.
fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

/// `year`-03-14T02:30:00Z in ms since the epoch (the days come from the civil-date formula of Howard Hinnant).
fn march_14_0230_ms(year: i64) -> i64 {
    // The formula's year starts in March, so for a date in March it is the calendar year.
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    // March is month 0 of the formula's year; the 14th is day 13 of it.
    let day_of_year = 13;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    (days * 86_400 + 2 * 3_600 + 30 * 60) * 1_000
}

/// The first 02:30 UTC of 14 March after `ms`: the next run of the cron spec `30 2 14 3 *` in UTC.
fn next_gap_after(ms: i64) -> i64 {
    let year = 1970 + ms / 31_556_952_000;
    (year - 1..=year + 1).map(march_14_0230_ms).find(|at| *at > ms).unwrap()
}

#[test]
fn the_civil_date_of_the_cron_check() {
    assert_eq!(march_14_0230_ms(2027), 1_804_991_400_000);
    assert_eq!(next_gap_after(1_804_991_400_000 - 1), 1_804_991_400_000);
    assert_eq!(next_gap_after(1_804_991_400_000), march_14_0230_ms(2028));
}

#[test]
fn server_js_has_utc_local_time_in_auckland() {
    server_js_has_utc_local_time(AUCKLAND);
}

#[test]
fn server_js_has_utc_local_time_in_los_angeles() {
    server_js_has_utc_local_time(LOS_ANGELES);
}

/// The lines of `stderr`, read on their own thread. The channel ends at the end of the pipe.
fn lines_of(stderr: ChildStderr) -> Receiver<String> {
    let (sent, lines) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let mut reader = BufReader::new(stderr);
        loop {
            let mut line = Vec::new();
            if !matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
                break;
            }
            if sent.send(String::from_utf8_lossy(&line).trim_end().to_string()).is_err() {
                break;
            }
        }
    });
    lines
}

/// The lines before the held line of a binary started with `FERROBASE_TEST_HOLD_MAIN`. A second `reexec` line (an exec
/// that repeats) or no held line within `HANG_GUARD` kills the child and fails the test.
fn lines_before_held(child: &mut Child, lines: &Receiver<String>) -> Vec<String> {
    let mut before = Vec::new();
    loop {
        let Ok(line) = lines.recv_timeout(HANG_GUARD) else {
            let _ = child.kill();
            panic!("no held line within {HANG_GUARD:?}; the lines before: {before:?}");
        };
        if line == HELD_LINE {
            return before;
        }
        before.push(line);
        if before.iter().filter(|line| *line == REEXEC_LINE).count() > 1 {
            let _ = child.kill();
            panic!("the binary started itself again more than once: {before:?}");
        }
    }
}

/// Releases a held child and waits for its end; the lines it wrote after the held line.
fn release(child: &mut Child, lines: &Receiver<String>) -> (std::process::ExitStatus, Vec<String>) {
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let status = wait_guarded(child).unwrap_or_else(|message| panic!("{message}"));
    (status, lines.iter().collect())
}

/// The fields of `/proc/<pid>/<name>`, split at each NUL.
#[cfg(target_os = "linux")]
fn proc_fields(pid: u32, name: &str) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(format!("/proc/{pid}/{name}")).unwrap();
    bytes.split(|byte| *byte == 0).filter(|field| !field.is_empty()).map(<[u8]>::to_vec).collect()
}

/// The exec happens once and keeps the process: one `reexec` line before the held line; the held process has the pid
/// of the spawned child, `TZ=UTC`, the other variables, and the arguments unchanged (one is
/// not UTF-8); stdin and stderr still work. The twin of `no_exec_when_the_zone_is_utc`.
#[test]
fn the_exec_happens_once_and_keeps_the_process() {
    let odd = OsStr::from_bytes(b"not-utf8-\xff\xfe");
    let mut command = ferrobase(&["seed"]);
    command.arg(odd).env("TZ", AUCKLAND).env("FERROBASE_TEST_HOLD_MAIN", "1").env(SHOW_REEXEC, "1").env("ZONE_TEST_EXTRA", "kept");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let lines = lines_of(child.stderr.take().unwrap());
    let before = lines_before_held(&mut child, &lines);
    assert_eq!(before, [REEXEC_LINE], "one exec, just before the held line");
    #[cfg(target_os = "linux")]
    {
        // `child.id()` is the pid that the spawn gave. The environment there has `TZ=UTC`, which only the exec sets: so
        // the process at that pid is the one after the exec, and the exec kept the pid.
        let pid = child.id();
        let environ = proc_fields(pid, "environ");
        assert!(environ.contains(&b"TZ=UTC".to_vec()), "TZ=UTC: {environ:?}");
        assert!(environ.contains(&b"ZONE_TEST_EXTRA=kept".to_vec()), "the other variables are kept: {environ:?}");
        assert_eq!(environ.iter().filter(|field| field.starts_with(b"TZ=")).count(), 1, "one TZ: {environ:?}");
        let cmdline = proc_fields(pid, "cmdline");
        let want = [env!("CARGO_BIN_EXE_ferrobase").as_bytes(), b"seed", odd.as_bytes()].map(<[u8]>::to_vec);
        let shown: Vec<_> = cmdline.iter().map(|field| String::from_utf8_lossy(field)).collect();
        assert_eq!(cmdline, want, "the arguments are kept: {shown:?}");
        // The exec of `/proc/self/exe` names the process `exe`; the step names it again after its binary, so that `ps`,
        // `pgrep ferrobase` and the journal show `ferrobase`.
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
        assert_eq!(name, "ferrobase\n", "the process name");
    }
    let (status, after) = release(&mut child, &lines);
    assert!(!after.iter().any(|line| line == REEXEC_LINE), "no exec after the first: {after:?}");
    // The binary goes on after the release and reads its arguments: clap refuses the one that is not UTF-8.
    assert_eq!(status.code(), Some(2), "{after:?}");
}

/// The reexec lines that `ferrobase-test --help` writes with the host zone `zone`.
fn test_binary_reexec_lines(zone: &str) -> usize {
    let mut command = ferrobase_test(&["--help"]);
    command.env("TZ", zone).env(SHOW_REEXEC, "1");
    let output = guarded_output(&mut command);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stderr).lines().filter(|line| *line == REEXEC_LINE).count()
}

/// `ferrobase-test` (the binary of the client tests) runs its server JS on UTC too: one exec in another zone, none in
/// UTC.
#[test]
fn the_test_binary_execs_once_on_utc() {
    assert_eq!(test_binary_reexec_lines(AUCKLAND), 1, "one exec with TZ={AUCKLAND}");
    assert_eq!(test_binary_reexec_lines("UTC"), 0, "no exec with TZ=UTC");
}

/// With `TZ=UTC` already set, the binary does not start itself again.
#[test]
fn no_exec_when_the_zone_is_utc() {
    let mut command = ferrobase(&["seed"]);
    command.env("TZ", "UTC").env("FERROBASE_TEST_HOLD_MAIN", "1").env(SHOW_REEXEC, "1");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let lines = lines_of(child.stderr.take().unwrap());
    assert_eq!(lines_before_held(&mut child, &lines), Vec::<String>::new(), "no reexec line");
    let (_, after) = release(&mut child, &lines);
    assert!(!after.iter().any(|line| line == REEXEC_LINE), "{after:?}");
}
