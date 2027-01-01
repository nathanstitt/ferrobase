//! The settings of server code of `serve` and the JSON log format (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 13 and 12.2 item 7; plan 2, Task 6).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test of the binary waits on its ready
//! line, on a frame, or on a line of its stderr; `HANG_GUARD` is a failure path only.
use crate::common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::Duration;

use clap::Parser;
use common::{PUBLIC_URL, Server, connect_as, example_copy, ferrobase};
use ferrobase::{ServerCodeFlags, ServerCodeSettings};
use ferrobase_js::{PoolSettings, RuntimeSettings};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use serde_json::json;

const MIB: usize = 1024 * 1024;

/// The flags of server code of `serve`, in the order of the table of spec section 13, then the flags of routes and of
/// `fetch` (ruling 33 of plan 3b), then the flag of the writes.
const FLAGS: [&str; 45] = [
    "--write-runtimes",
    "--shared-threads",
    "--runtime-memory-mb",
    "--shared-call-memory-mb",
    "--shared-thread-memory-mb",
    "--call-memory-max-mb",
    "--loaded-memory-max-mb",
    "--shared-turn-limit-ms",
    "--shared-idle-runtimes",
    "--server-sessions",
    "--after-hook-concurrency",
    "--runtime-load-limit-ms",
    "--hook-limit-ms",
    "--before-commit-limit-ms",
    "--transaction-hook-limit-ms",
    "--hook-wall-limit-ms",
    "--guard-limit-ms",
    "--call-limit-ms",
    "--call-wall-limit-ms",
    "--transaction-limit-ms",
    "--transaction-wall-limit-ms",
    "--migration-step-limit-ms",
    "--read-hold-max-ms",
    "--hook-depth",
    "--runtime-queue-limit",
    "--runtime-queue-wait-ms",
    "--after-hook-backlog",
    "--job-concurrency",
    "--job-attempts",
    "--job-retry-base-ms",
    "--job-retry-max-ms",
    "--failed-job-retention-days",
    "--route-calls",
    "--route-wait-ms",
    "--route-body-limit-mb",
    "--route-stream-limit-mb",
    "--route-stream-limit-ms",
    "--route-stream-calls",
    "--route-stream-grace-ms",
    "--route-stream-min-bytes-per-second",
    "--fetch-allow-cidr",
    "--fetch-calls",
    "--fetch-connections",
    "--writes-max-change-bytes",
    "--writes-drain-chunk-rows",
];

/// A command line of the flags of server code alone.
#[derive(Parser)]
struct Line {
    #[command(flatten)]
    flags: ServerCodeFlags,
}

fn parse(args: &[&str]) -> Result<ServerCodeFlags, clap::Error> {
    Line::try_parse_from(std::iter::once("serve").chain(args.iter().copied())).map(|line| line.flags)
}

/// The settings of the command line `args`.
fn settings_of(args: &[&str]) -> ServerCodeSettings {
    parse(args).unwrap_or_else(|error| panic!("{error}")).settings().unwrap_or_else(|error| panic!("{error:#}"))
}

fn ms(count: u64) -> Duration {
    Duration::from_millis(count)
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZero::get)
}

#[test]
fn the_defaults_are_those_of_the_spec() {
    let settings = ServerCodeSettings::default();
    let n = cores();
    let shared_threads = (n / 4).max(1);
    let write_runtimes = n.saturating_sub(shared_threads).max(2);
    let day = Duration::from_secs(24 * 3600);
    let ServerCodeSettings {
        write_runtimes: got_write_runtimes,
        shared_threads: got_shared_threads,
        runtime_memory_mb,
        shared_call_memory_mb,
        shared_thread_memory_mb,
        call_memory_max_mb,
        shared_turn_limit,
        shared_idle_runtimes,
        always_reuse_runtimes,
        server_sessions,
        after_hook_concurrency,
        runtime_load_limit,
        hook_limit,
        before_commit_limit,
        transaction_hook_limit,
        hook_wall_limit,
        guard_limit,
        call_limit,
        call_wall_limit,
        transaction_limit,
        transaction_wall_limit,
        migration_step_limit,
        read_hold_max,
        hook_depth,
        runtime_queue_limit,
        runtime_queue_wait,
        after_hook_backlog,
        job_concurrency,
        job_attempts,
        job_retry_base,
        job_retry_max,
        failed_job_retention,
        route_calls,
        route_wait,
        route_body_limit_mb,
        route_stream_limit_mb,
        route_stream_limit,
        route_stream_calls,
        route_stream_grace,
        route_stream_min_rate,
        fetch_allow_cidr,
        fetch_calls,
        fetch_connections,
        listeners,
        public_url,
        development,
        max_change_bytes,
        drain_chunk_rows,
        loaded_memory_max_mb,
    } = settings.clone();
    assert_eq!(drain_chunk_rows, 1000);
    assert_eq!(route_stream_calls, 16.min((shared_threads * 102 / 2).max(1)), "Task 11: its own cap, at most the route calls");
    assert_eq!((route_stream_grace, route_stream_min_rate), (ms(30_000), 16 * 1024));
    assert_eq!(loaded_memory_max_mb, 64);
    assert_eq!((public_url, development), (None, false), "the start sets them, not a flag");
    assert_eq!(max_change_bytes, 256 * 1024 * 1024);
    assert_eq!(listeners, ferrobase::listener_settings::ListenerSettings::default());
    assert_eq!(settings.pool().listener_calls, (shared_threads * 102 / 4).max(1), "a quarter of the places");
    assert_eq!(got_write_runtimes, write_runtimes);
    assert_eq!(got_shared_threads, shared_threads);
    assert_eq!(runtime_memory_mb, 128);
    assert_eq!(shared_call_memory_mb, 16);
    assert_eq!(shared_thread_memory_mb, 2048);
    assert_eq!(call_memory_max_mb, 256);
    assert_eq!(shared_turn_limit, ms(1000));
    assert_eq!(shared_idle_runtimes, 2);
    assert!(!always_reuse_runtimes, "only dev and test-server set it, never a default");
    assert_eq!(server_sessions, (write_runtimes / 2).max(1));
    assert_eq!(after_hook_concurrency, (2 * shared_threads).min(shared_threads * 128 / 2).max(1));
    assert_eq!(runtime_load_limit, ms(5000));
    assert_eq!(hook_limit, ms(100));
    assert_eq!(before_commit_limit, ms(100));
    assert_eq!(transaction_hook_limit, ms(5000));
    assert_eq!(hook_wall_limit, ms(5000));
    assert_eq!(guard_limit, ms(100));
    assert_eq!(call_limit, ms(10_000));
    assert_eq!(call_wall_limit, ms(30_000));
    assert_eq!(transaction_limit, ms(1000));
    assert_eq!(transaction_wall_limit, ms(3000));
    assert_eq!(migration_step_limit, ms(600_000));
    assert_eq!(read_hold_max, ms(600_000));
    assert_eq!(hook_depth, 8);
    assert_eq!(runtime_queue_limit, 1000);
    assert_eq!(runtime_queue_wait, ms(5000));
    assert_eq!(after_hook_backlog, 10_000);
    assert_eq!(job_concurrency, 4 * shared_threads);
    assert_eq!(job_attempts, 5);
    assert_eq!(job_retry_base, ms(10_000));
    assert_eq!(job_retry_max, ms(3_600_000));
    assert_eq!(failed_job_retention, 7 * day);
    assert_eq!(route_calls, (shared_threads * 102 / 2).max(1));
    assert_eq!(route_wait, ms(5000));
    assert_eq!(route_body_limit_mb, 1);
    assert_eq!(route_stream_limit_mb, 1024);
    assert_eq!(route_stream_limit, ms(600_000));
    assert!(fetch_allow_cidr.is_empty());
    assert_eq!(fetch_calls, 8);
    assert_eq!(fetch_connections, 256);
    assert_eq!(settings.pool().places_of_a_thread(), 102);
    assert!(write_runtimes + shared_threads >= 3);
    // No flag gives the defaults.
    assert_eq!(settings_of(&[]), settings);
}

#[test]
fn a_default_follows_the_flags_that_are_given() {
    let four = settings_of(&["--shared-threads", "4"]);
    assert_eq!(four.job_concurrency, 16);
    assert_eq!(four.after_hook_concurrency, 4 * 2, "two for each shared thread, below half of the places");
    assert_eq!(four.write_runtimes, cores().saturating_sub(4).max(2));
    assert_eq!(settings_of(&["--shared-threads", "4", "--job-concurrency", "3"]).job_concurrency, 3);
    // Two places for each thread: half of the 8 places (4) is below two for each thread (8).
    let two = settings_of(&["--shared-threads", "4", "--shared-thread-memory-mb", "40", "--loaded-memory-max-mb", "1"]);
    assert_eq!(two.after_hook_concurrency, 4 * 2 / 2);
    // One place on one thread: at least 1.
    let one = settings_of(&["--shared-threads", "1", "--shared-thread-memory-mb", "21", "--loaded-memory-max-mb", "1"]);
    assert_eq!(one.after_hook_concurrency, 1);
    assert_eq!(settings_of(&["--write-runtimes", "9"]).server_sessions, 4);
}

/// Ruling 5 of lane hook-limit-cpu (owner decision 2026-12-22): the wall limit for hooks follows the transaction limit
/// for hooks when it is not given, so that the worst hold of the writer does not grow; a given value wins. It reaches
/// the hooks of the writer and the guards.
#[test]
fn the_wall_limit_for_hooks_follows_the_transaction_limit_for_hooks() {
    let followed = settings_of(&["--transaction-hook-limit-ms", "7000"]);
    assert_eq!(followed.hook_wall_limit, ms(7000));
    let given = settings_of(&["--transaction-hook-limit-ms", "7000", "--hook-wall-limit-ms", "9000"]);
    assert_eq!(given.hook_wall_limit, ms(9000));
    assert_eq!(given.hooks().wall, ms(9000));
    assert_eq!(given.hooks().transaction, ms(7000));
    assert_eq!(given.pool().guard_limits.wall, ms(9000));
}

/// Ruling 5 of lane hook-limit-cpu: a given wall limit for hooks below the transaction limit for hooks refuses the
/// start, with a message that names both. The twin: an equal value passes.
#[test]
fn a_wall_limit_for_hooks_below_the_transaction_limit_for_hooks_is_refused() {
    let below_default = parse(&["--hook-wall-limit-ms", "4999"]).unwrap();
    let error = format!("{:#}", below_default.settings().unwrap_err());
    assert!(error.contains("--hook-wall-limit-ms (4999)") && error.contains("--transaction-hook-limit-ms (5000)"), "{error}");
    let below_given = parse(&["--transaction-hook-limit-ms", "300", "--hook-wall-limit-ms", "299"]).unwrap();
    let error = format!("{:#}", below_given.settings().unwrap_err());
    assert!(error.contains("--hook-wall-limit-ms (299)") && error.contains("--transaction-hook-limit-ms (300)"), "{error}");
    let equal = settings_of(&["--transaction-hook-limit-ms", "300", "--hook-wall-limit-ms", "300"]);
    assert_eq!((equal.transaction_hook_limit, equal.hook_wall_limit), (ms(300), ms(300)));
}

/// G112: a given wall backstop of `db.transaction` below its CPU limit refuses the start, with a message that names
/// both. A value equal to the limit passes, the default follows a limit above 3 s, and the values reach the writer.
#[test]
fn transaction_wall_below_transaction_limit_is_refused() {
    let below_default = parse(&["--transaction-wall-limit-ms", "999"]).unwrap();
    let error = format!("{:#}", below_default.settings().unwrap_err());
    assert!(error.contains("--transaction-wall-limit-ms (999)") && error.contains("--transaction-limit-ms (1000)"), "{error}");
    let below_given = parse(&["--transaction-limit-ms", "300", "--transaction-wall-limit-ms", "299"]).unwrap();
    let error = format!("{:#}", below_given.settings().unwrap_err());
    assert!(error.contains("--transaction-wall-limit-ms (299)") && error.contains("--transaction-limit-ms (300)"), "{error}");
    let equal = settings_of(&["--transaction-limit-ms", "300", "--transaction-wall-limit-ms", "300"]);
    assert_eq!((equal.transaction_limit, equal.transaction_wall_limit), (ms(300), ms(300)));
    assert_eq!((equal.hooks().db_transaction, equal.hooks().db_transaction_wall), (ms(300), ms(300)));
    assert_eq!(settings_of(&["--transaction-limit-ms", "7000"]).transaction_wall_limit, ms(7000));
}

/// Ruling 16 of g88: the wall backstop of the call limit is three call limits when it is not given, and a given value
/// wins. It reaches the pool (the `after` runs and the jobs) and the routes (also the functions and the function rules of
/// channels, JS and Rust). Mutation: the default follows the call limit (×1) → 4000.
#[test]
fn the_wall_limit_is_three_times_the_call_limit_by_default() {
    let followed = settings_of(&["--call-limit-ms", "4000"]);
    assert_eq!((followed.call_limit, followed.call_wall_limit), (ms(4000), ms(12_000)));
    assert_eq!(followed.pool().call_wall_limit, Some(ms(12_000)));
    assert_eq!((followed.routes().limits.call, followed.routes().limits.call_wall), (ms(4000), ms(12_000)));
    let given = settings_of(&["--call-limit-ms", "4000", "--call-wall-limit-ms", "5000"]);
    assert_eq!(given.call_wall_limit, ms(5000));
    assert_eq!(given.pool().call_wall_limit, Some(ms(5000)));
    assert_eq!(given.routes().limits.call_wall, ms(5000));
    // Three call limits that do not fit a `u64` of milliseconds saturate; the start log and `config show` read it.
    let large = settings_of(&["--call-limit-ms", &u64::MAX.to_string()]);
    assert_eq!(large.call_wall_limit, Duration::from_millis(u64::MAX).saturating_mul(3));
}

/// Ruling 16 of g88: a given wall limit below the call limit refuses the start, with a message that names both flags.
/// The twin: an equal value passes. Mutation: no check → the start goes on with a backstop below the CPU limit.
#[test]
fn a_wall_limit_below_the_call_limit_refuses_the_start() {
    let below_default = parse(&["--call-wall-limit-ms", "9999"]).unwrap();
    let error = format!("{:#}", below_default.settings().unwrap_err());
    assert!(error.contains("--call-wall-limit-ms (9999)") && error.contains("--call-limit-ms (10000)"), "{error}");
    let below_given = parse(&["--call-limit-ms", "300", "--call-wall-limit-ms", "299"]).unwrap();
    let error = format!("{:#}", below_given.settings().unwrap_err());
    assert!(error.contains("--call-wall-limit-ms (299)") && error.contains("--call-limit-ms (300)"), "{error}");
    let equal = settings_of(&["--call-limit-ms", "300", "--call-wall-limit-ms", "300"]);
    assert_eq!((equal.call_limit, equal.call_wall_limit), (ms(300), ms(300)));
}

/// The key `serverCode.callWallLimitMs` of the configuration file sets the wall backstop of the call limit; the default
/// follows `serverCode.callLimitMs` of the file; a value of the file below the call limit refuses the start, and the
/// message names both settings and the file.
#[test]
fn the_config_key_sets_the_wall_limit_of_the_call_limit() {
    let given = code_of_file("[serverCode]\ncallWallLimitMs = 40000\n").unwrap();
    assert_eq!(given.call_wall_limit, ms(40_000));
    let followed = code_of_file("[serverCode]\ncallLimitMs = 6000\n").unwrap();
    assert_eq!(followed.call_wall_limit, ms(18_000));
    let error = format!("{:#}", code_of_file("[serverCode]\ncallLimitMs = 6000\ncallWallLimitMs = 5999\n").unwrap_err());
    assert!(error.contains("--call-wall-limit-ms") && error.contains("--call-limit-ms") && error.contains("ferrobase.toml"), "{error}");
}

/// Ruling 16 of g88 (owner answer Q11): the `ready` of `serve` tells as `callLimitMs` the wall backstop of the call
/// limit, the longest time that a call can take, so the wait of the client for a call still covers it. Mutation: the
/// hub gets the CPU limit → 4000.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ready_call_limit_of_serve_is_the_wall_backstop() {
    let app = crate::server_code::fixture_copy("rpc");
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &["--call-limit-ms", "4000"]);
    let (_client, ready) = connect_as(server.port(), data.path(), "alice", None).await;
    assert_eq!(ready["limits"]["callLimitMs"], 12_000, "{ready}");
}

/// A start whose data directory holds `ferrobase.toml` with `text`: the settings of server code, or the error.
fn code_of_file(text: &str) -> anyhow::Result<ServerCodeSettings> {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let start = ferrobase::AuthStart { flags: vec![("http.publicUrl".into(), PUBLIC_URL.into())], ..Default::default() };
    let registry = ferrobase::serve_settings::registry().unwrap();
    let layers = ferrobase::serve_settings::layers(dir.path(), None, None, &start).unwrap();
    ferrobase::serve_settings::check(&layers, &registry).unwrap();
    let mut flags = ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry)?;
    flags.settings_with_sources(&filled)
}

/// The key `serverCode.hookWallLimitMs` of the configuration file sets the wall limit for hooks; the default follows
/// `serverCode.transactionHookLimitMs` of the file; a value of the file below the transaction limit for hooks refuses
/// the start, and the message names both settings and the file.
#[test]
fn the_config_key_sets_the_wall_limit_for_hooks() {
    let given = code_of_file("[serverCode]\nhookWallLimitMs = 8000\n").unwrap();
    assert_eq!(given.hook_wall_limit, ms(8000));
    let followed = code_of_file("[serverCode]\ntransactionHookLimitMs = 6000\n").unwrap();
    assert_eq!(followed.hook_wall_limit, ms(6000));
    let error = format!("{:#}", code_of_file("[serverCode]\ntransactionHookLimitMs = 6000\nhookWallLimitMs = 5999\n").unwrap_err());
    assert!(
        error.contains("--hook-wall-limit-ms") && error.contains("--transaction-hook-limit-ms") && error.contains("ferrobase.toml"),
        "{error}"
    );
}

/// `--read-hold-max-ms` / `serverCode.readHoldMaxMs` (plan user-sql-read, design 2a): the longest hold of a read as a
/// user, 600,000 ms by default. It reaches the limits of the writer (`HookLimits::read_hold_max`), beside the default
/// work budget of a statement (30 s). The flag and the key set it; 0 is refused with the name of the flag.
#[test]
fn read_hold_max_defaults_to_600000() {
    let default = settings_of(&[]);
    assert_eq!(default.read_hold_max, ms(600_000));
    assert_eq!((default.hooks().read_hold_max, default.hooks().read_statement), (ms(600_000), ms(30_000)));
    let flag = settings_of(&["--read-hold-max-ms", "1234"]);
    assert_eq!((flag.read_hold_max, flag.hooks().read_hold_max), (ms(1234), ms(1234)));
    let key = code_of_file("[serverCode]\nreadHoldMaxMs = 4321\n").unwrap();
    assert_eq!(key.hooks().read_hold_max, ms(4321));
    let error = parse(&["--read-hold-max-ms", "0"]).unwrap_err();
    assert!(error.to_string().contains("--read-hold-max-ms"), "{error}");
}

/// `--call-memory-max-mb` / `serverCode.callMemoryMaxMb` (plan user-sql-read, ruling 16): the most memory that a package
/// can give the call of one of its routes (`routeMemoryMb`), 256 MiB by default. It reaches the pool in bytes. A value
/// below `--shared-call-memory-mb`, or above the call memory of the whole places of a thread
/// (`floor(--shared-thread-memory-mb / (1.25 * --shared-call-memory-mb)) * --shared-call-memory-mb`), refuses the start
/// with the names; the equal values pass.
#[test]
fn call_memory_max_defaults_to_256_and_is_checked() {
    let default = settings_of(&[]);
    assert_eq!(default.call_memory_max_mb, 256);
    assert_eq!(default.pool().call_memory_max_bytes, 256 * MIB);
    let flag = settings_of(&["--call-memory-max-mb", "64"]);
    assert_eq!((flag.call_memory_max_mb, flag.pool().call_memory_max_bytes), (64, 64 * MIB));
    let key = code_of_file("[serverCode]\ncallMemoryMaxMb = 48\n").unwrap();
    assert_eq!(key.call_memory_max_mb, 48);
    let below = parse(&["--call-memory-max-mb", "15"]).unwrap();
    let error = format!("{:#}", below.settings().unwrap_err());
    assert!(error.contains("--call-memory-max-mb (15)") && error.contains("--shared-call-memory-mb (16)"), "{error}");
    let above = parse(&["--shared-thread-memory-mb", "128", "--call-memory-max-mb", "129"]).unwrap();
    let error = format!("{:#}", above.settings().unwrap_err());
    assert!(error.contains("--call-memory-max-mb (129)") && error.contains("--shared-thread-memory-mb (128)"), "{error}");
    let from_file = format!("{:#}", code_of_file("[serverCode]\ncallMemoryMaxMb = 4096\n").unwrap_err());
    assert!(from_file.contains("--call-memory-max-mb") && from_file.contains("ferrobase.toml"), "{from_file}");
    let low_end = settings_of(&["--call-memory-max-mb", "16"]);
    assert_eq!(low_end.call_memory_max_mb, 16);
    // 6 places of 20 MiB.
    let high_end = settings_of(&["--shared-thread-memory-mb", "128", "--call-memory-max-mb", "96"]);
    assert_eq!(high_end.call_memory_max_mb, 96);
    let error = parse(&["--call-memory-max-mb", "0"]).unwrap_err();
    assert!(error.to_string().contains("--call-memory-max-mb"), "{error}");
    // The default follows the sizes that are given: it stays between the memory of a call and of the whole places of a
    // thread.
    assert_eq!(settings_of(&["--shared-thread-memory-mb", "128"]).call_memory_max_mb, 96);
    assert_eq!(settings_of(&["--shared-call-memory-mb", "512"]).call_memory_max_mb, 512);
}

/// `--loaded-memory-max-mb` / `serverCode.loadedMemoryMaxMb` (G148): the most loaded size of one runtime, 64 MiB by
/// default. It reaches the pool in bytes. It does not depend on the memory of a call, so a value below it is taken.
#[test]
fn loaded_memory_max_defaults_to_64_and_reaches_the_pool() {
    let loaded = |settings: ServerCodeSettings| settings.pool().runtime.loaded_memory_max_bytes;
    assert_eq!(settings_of(&[]).loaded_memory_max_mb, 64);
    assert_eq!(loaded(settings_of(&[])), 64 * MIB);
    let flag = settings_of(&["--loaded-memory-max-mb", "40"]);
    assert_eq!((flag.loaded_memory_max_mb, loaded(flag)), (40, 40 * MIB));
    let key = code_of_file("[serverCode]\nloadedMemoryMaxMb = 48\n").unwrap();
    assert_eq!(key.loaded_memory_max_mb, 48);
    assert_eq!(settings_of(&["--loaded-memory-max-mb", "1"]).loaded_memory_max_mb, 1);
    let error = parse(&["--loaded-memory-max-mb", "0"]).unwrap_err();
    assert!(error.to_string().contains("--loaded-memory-max-mb"), "{error}");
    let from_file = format!("{:#}", code_of_file("[serverCode]\nloadedMemoryMaxMb = 0\n").unwrap_err());
    assert!(from_file.contains("loadedMemoryMaxMb") && from_file.contains("ferrobase.toml"), "{from_file}");
}

/// A thread memory that is not a whole number of places: the most memory of a call is the call memory of the whole
/// places of a thread. A thread of 100 MiB has 5 places of 20 MiB, so calls of 16 MiB have 80 MiB at most.
#[test]
fn call_memory_max_is_a_whole_number_of_places() {
    let sizes = ["--shared-thread-memory-mb", "100", "--shared-call-memory-mb", "16"];
    assert_eq!(settings_of(&sizes).call_memory_max_mb, 80, "the default is clamped to the whole places of a thread");
    let whole = settings_of(&[&sizes[..], &["--call-memory-max-mb", "80"]].concat());
    assert_eq!(whole.call_memory_max_mb, 80);
    let above = parse(&[&sizes[..], &["--call-memory-max-mb", "100"]].concat()).unwrap();
    let error = format!("{:#}", above.settings().unwrap_err());
    assert!(
        error.contains("--call-memory-max-mb (100)") && error.contains("--shared-thread-memory-mb (100)") && error.contains("80"),
        "{error}"
    );
}

#[test]
fn a_thread_total_below_the_memory_of_a_call_is_refused() {
    let flags = parse(&["--shared-call-memory-mb", "16", "--shared-thread-memory-mb", "8"]).unwrap();
    let error = format!("{:#}", flags.settings().unwrap_err());
    assert!(error.contains("--shared-thread-memory-mb") && error.contains("--shared-call-memory-mb"), "{error}");
    let one_place = settings_of(&["--shared-call-memory-mb", "16", "--shared-thread-memory-mb", "21", "--loaded-memory-max-mb", "1"]);
    assert_eq!(one_place.pool().places_of_a_thread(), 1);
}

/// A start refuses when one place of a shared thread (the most loaded size, the call memory and a quarter of it) is
/// above the memory of the thread (G148).
#[test]
fn a_place_that_does_not_fit_the_shared_thread_is_refused() {
    let sizes = |thread| ["--shared-call-memory-mb", "16", "--loaded-memory-max-mb", "64", "--shared-thread-memory-mb", thread];
    let error = format!("{:#}", parse(&sizes("83")).unwrap().settings().unwrap_err());
    for name in ["--shared-thread-memory-mb", "serverCode.sharedThreadMemoryMb", "--loaded-memory-max-mb", "serverCode.loadedMemoryMaxMb"] {
        assert!(error.contains(name), "no {name} in: {error}");
    }
    assert_eq!(settings_of(&sizes("84")).pool().places_of_a_thread(), 4);
}

/// The ruling after review 5 of 3a: a first retry delay above the largest is refused at start, with a message that
/// names the two flags. The twins: equal values pass, and a base above the default largest delay is refused too.
#[test]
fn a_retry_base_above_the_retry_max_is_refused() {
    let flags = parse(&["--job-retry-base-ms", "5000", "--job-retry-max-ms", "4000"]).unwrap();
    let error = format!("{:#}", flags.settings().unwrap_err());
    assert!(error.contains("--job-retry-base-ms (5000)") && error.contains("--job-retry-max-ms (4000)"), "{error}");
    let above_default = parse(&["--job-retry-base-ms", "3600001"]).unwrap();
    assert!(above_default.settings().is_err(), "a base above the default largest delay passed");
    let equal = settings_of(&["--job-retry-base-ms", "4000", "--job-retry-max-ms", "4000"]);
    assert_eq!((equal.job_retry_base, equal.job_retry_max), (ms(4000), ms(4000)));
}

/// Review 6 of 3a, item 2: each count has a largest value (spec 13), and a value above it is refused at start with a
/// message that names the flag; also a derived default (the job concurrency of many shared threads). A large job
/// concurrency panicked in the semaphore of tokio before. The twins: each largest value passes.
#[test]
fn a_count_above_its_largest_value_is_refused_with_its_name() {
    let largest: [(&str, usize, &[&str]); 18] = [
        ("--route-calls", ferrobase::MAX_ROUTE_CALLS, &[]),
        ("--route-wait-ms", usize::try_from(ferrobase::MAX_ROUTE_WAIT_MS).unwrap(), &[]),
        ("--route-body-limit-mb", ferrobase::MAX_ROUTE_BODY_LIMIT_MB, &[]),
        ("--route-stream-limit-mb", ferrobase::MAX_ROUTE_STREAM_LIMIT_MB, &[]),
        ("--route-stream-limit-ms", usize::try_from(ferrobase::MAX_ROUTE_STREAM_LIMIT_MS).unwrap(), &[]),
        ("--route-stream-calls", ferrobase::MAX_ROUTE_CALLS, &[]),
        ("--route-stream-grace-ms", usize::try_from(ferrobase::MAX_ROUTE_STREAM_GRACE_MS).unwrap(), &[]),
        ("--route-stream-min-bytes-per-second", usize::try_from(ferrobase::MAX_ROUTE_STREAM_MIN_RATE).unwrap(), &[]),
        ("--fetch-calls", ferrobase::MAX_FETCH_CALLS, &[]),
        ("--fetch-connections", ferrobase::MAX_FETCH_CONNECTIONS, &[]),
        ("--write-runtimes", ferrobase::MAX_WRITE_RUNTIMES, &[]),
        ("--shared-threads", ferrobase::MAX_SHARED_THREADS, &[]),
        ("--shared-idle-runtimes", ferrobase::MAX_IDLE_RUNTIMES, &[]),
        ("--after-hook-concurrency", ferrobase::MAX_AFTER_HOOK_CONCURRENCY, &[]),
        ("--runtime-queue-limit", ferrobase::MAX_RUNTIME_QUEUE_LIMIT, &[]),
        ("--after-hook-backlog", ferrobase::MAX_AFTER_HOOK_BACKLOG, &[]),
        ("--job-concurrency", ferrobase::MAX_JOB_CONCURRENCY, &[]),
        ("--server-sessions", ferrobase::MAX_WRITE_RUNTIMES - 1, &["--write-runtimes", "1024"]),
    ];
    for (flag, max, more) in largest {
        let (at, above) = (max.to_string(), (max + 1).to_string());
        let passes = parse(&[&[flag, at.as_str()], more].concat()).unwrap().settings();
        assert!(passes.is_ok(), "{flag} {at}: {passes:?}");
        let refused = parse(&[&[flag, above.as_str()], more].concat()).map(|flags| flags.settings());
        let error = match refused {
            Ok(Err(error)) => format!("{error:#}"),
            Ok(Ok(settings)) => panic!("{flag} {above} passed: {settings:?}"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains(flag), "{flag} {above}: {error}");
    }
    let huge = parse(&["--job-concurrency", &usize::MAX.to_string()]).unwrap().settings();
    assert!(huge.is_err(), "{huge:?}");
    let attempts = parse(&["--job-attempts", "101"]).map(|flags| flags.settings().is_err());
    assert!(!matches!(attempts, Ok(false)), "--job-attempts 101 passed");
}

/// Review 7 of 3a, item 5: a derived default above its largest value is clamped to it, not refused (only a value that
/// is given is refused): 256 threads of 1,048,576 places give a default of 134,217,728 route calls at one time, and
/// 256 threads a job concurrency of 1,024. Red before the fix: the derived default was refused. Mutation: the clamp of
/// a derived default is removed → refused again.
#[test]
fn a_derived_default_above_its_largest_value_is_clamped() {
    let derived = settings_of(&["--shared-threads", "256", "--shared-call-memory-mb", "1", "--shared-thread-memory-mb", "1048576"]);
    assert_eq!(derived.route_calls, ferrobase::MAX_ROUTE_CALLS);
    // Two `after` runs for each thread (g105): the default stays far below its largest value.
    assert_eq!(derived.after_hook_concurrency, 256 * 2);
    assert_eq!(derived.job_concurrency, 1024);
    // The twin: the same value given is refused with the name of its flag.
    let given = (ferrobase::MAX_AFTER_HOOK_CONCURRENCY + 1).to_string();
    let error = format!("{:#}", parse(&["--after-hook-concurrency", &given]).unwrap().settings().unwrap_err());
    assert!(error.contains("--after-hook-concurrency"), "{error}");
}

/// Review 6 of 3a, item 4: one write runtime always stays free of server sessions. The twin: one less passes.
#[test]
fn server_sessions_at_or_above_the_write_runtimes_are_refused() {
    for sessions in ["4", "5"] {
        let flags = parse(&["--write-runtimes", "4", "--server-sessions", sessions]).unwrap();
        let error = format!("{:#}", flags.settings().unwrap_err());
        assert!(error.contains("--server-sessions") && error.contains("--write-runtimes"), "{error}");
    }
    assert_eq!(settings_of(&["--write-runtimes", "4", "--server-sessions", "3"]).server_sessions, 3);
    assert_eq!(settings_of(&["--write-runtimes", "2"]).server_sessions, 1);
    // The ruling of review 7 of 3a: one write runtime gives a default of 0 server sessions; only a given value at or
    // above it is refused.
    assert_eq!(settings_of(&["--write-runtimes", "1"]).server_sessions, 0);
    let error = format!("{:#}", parse(&["--write-runtimes", "1", "--server-sessions", "1"]).unwrap().settings().unwrap_err());
    assert!(error.contains("--server-sessions") && error.contains("--write-runtimes"), "{error}");
}

/// The ruling of review 7 of 3a, item 6: `serve --write-runtimes 1` starts, with 0 server sessions. Red before the
/// ruling: the start was refused. Mutation: `PoolSettings::refusal` refuses 0 server sessions again → no
/// `server_code_settings` line (the start fails).
#[test]
fn one_write_runtime_starts_with_no_server_session() {
    let app = example_with_looping_hook();
    // The example's `drive` and `driveref` define jobs, which need a server session: the app of this test has hooks only.
    std::fs::remove_dir_all(app.path().join("packages/drive")).unwrap();
    std::fs::remove_dir_all(app.path().join("packages/driveref")).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let (_server, stderr) = spawn_serve(app.path(), data.path(), &["--write-runtimes", "1", "--log-format", "json"], "ferrobase=info");
    let started = line_where(stderr, |line| line.contains("server_code_settings"));
    let started: serde_json::Value = serde_json::from_str(&started).unwrap_or_else(|error| panic!("{error}: {started}"));
    assert_eq!(
        (started["fields"]["write_runtimes"].as_u64(), started["fields"]["server_sessions"].as_u64()),
        (Some(1), Some(0)),
        "{started}"
    );
}

/// Review 8 of 3a, item 3 (ruling): an app whose server code has jobs or `after` hooks (the example has both) does not
/// start with 0 server sessions; the error names `--write-runtimes` and `--server-sessions`. The twin is
/// `one_write_runtime_starts_with_no_server_session` (hooks only). Red before the ruling: the example started.
#[test]
fn jobs_with_no_server_session_refuse_the_start() {
    let data = ferrobase_testlog::private_tempdir();
    let output = ferrobase(&[
        "serve",
        "--app",
        common::EXAMPLE,
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
        "--write-runtimes",
        "1",
    ])
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the example started with 0 server sessions: {stderr}");
    assert!(stderr.contains("--server-sessions") && stderr.contains("--write-runtimes"), "{stderr}");
    assert!(stderr.contains("jobs, after hooks or function registry entries"), "{stderr}");
}

#[test]
fn each_flag_sets_its_field() {
    // The default of the route calls follows the cores and the places, so a fixed number can be it.
    let route_calls = ServerCodeSettings::default().route_calls + 1;
    let route_calls_value = route_calls.to_string();
    let values = [
        "47",
        "5",
        "7",
        "9",
        "99",
        "67",
        "71",
        "11",
        // Not the default (2), so that the given value is seen.
        "3",
        "13",
        "15",
        "17",
        "19",
        "21",
        "23",
        "6001",
        "25",
        "27",
        "30001",
        "29",
        "6003",
        "61",
        "65",
        "4",
        "31",
        "33",
        "35",
        "37",
        "39",
        "41",
        "43",
        "45",
        &route_calls_value,
        "53",
        "3",
        "55",
        "57",
        // At most the route calls, and not the default (16).
        "7",
        "69",
        "73",
        "10.0.0.0/8",
        "59",
        "63",
        "2097153",
        "77",
    ];
    let args: Vec<&str> = FLAGS.iter().zip(values).flat_map(|(flag, value)| [*flag, value]).collect();
    let settings = settings_of(&args);
    let day = Duration::from_secs(24 * 3600);
    let expected = ServerCodeSettings {
        write_runtimes: 47,
        shared_threads: 5,
        runtime_memory_mb: 7,
        shared_call_memory_mb: 9,
        shared_thread_memory_mb: 99,
        call_memory_max_mb: 67,
        loaded_memory_max_mb: 71,
        shared_turn_limit: ms(11),
        shared_idle_runtimes: 3,
        // No key and no flag of `serve` sets it.
        always_reuse_runtimes: false,
        server_sessions: 13,
        after_hook_concurrency: 15,
        runtime_load_limit: ms(17),
        hook_limit: ms(19),
        before_commit_limit: ms(21),
        transaction_hook_limit: ms(23),
        hook_wall_limit: ms(6001),
        guard_limit: ms(25),
        call_limit: ms(27),
        call_wall_limit: ms(30_001),
        transaction_limit: ms(29),
        transaction_wall_limit: ms(6003),
        migration_step_limit: ms(61),
        read_hold_max: ms(65),
        hook_depth: 4,
        runtime_queue_limit: 31,
        runtime_queue_wait: ms(33),
        after_hook_backlog: 35,
        job_concurrency: 37,
        job_attempts: 39,
        job_retry_base: ms(41),
        job_retry_max: ms(43),
        failed_job_retention: 45 * day,
        route_calls,
        route_wait: ms(53),
        route_body_limit_mb: 3,
        route_stream_limit_mb: 55,
        route_stream_limit: ms(57),
        route_stream_calls: 7,
        route_stream_grace: ms(69),
        route_stream_min_rate: 73,
        fetch_allow_cidr: vec!["10.0.0.0/8".parse().unwrap()],
        fetch_calls: 59,
        fetch_connections: 63,
        // The flags of server code do not set the limits of the listeners (`ListenerSettings::resolve` reads them).
        listeners: ferrobase::listener_settings::ListenerSettings::default(),
        public_url: None,
        development: false,
        max_change_bytes: 2_097_153,
        drain_chunk_rows: 77,
    };
    assert_eq!(settings, expected);
    // Each value differs from its default.
    let defaults = ServerCodeSettings::default();
    for (flag, value) in FLAGS.iter().zip(values) {
        // A largest retry delay of 43 ms needs a first delay that is not above it; 13 server sessions need more write
        // runtimes than the default of a small machine.
        let base: &[&str] = match *flag {
            "--job-retry-max-ms" => &["--job-retry-base-ms", "41"],
            "--server-sessions" => &["--write-runtimes", "47"],
            _ => &[],
        };
        let alone = settings_of(&[&[*flag, value], base].concat());
        assert_ne!(alone, defaults, "{flag} {value} changes nothing");
    }

    // The list of the test is the list that `serve --help` prints.
    let help = ferrobase(&["serve", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    let prefixes = [
        "--write-runtimes",
        "--shared",
        "--server",
        "--runtime",
        "--hook",
        "--before-commit",
        "--transaction",
        "--migration-step",
        "--read-hold",
        "--guard",
        "--call",
        "--loaded",
        "--after-hook",
        "--job",
        "--failed-job",
        "--route",
        "--fetch",
        "--writes",
    ];
    let printed: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim_start().split([' ', '=']).next())
        .filter(|flag| prefixes.iter().any(|prefix| flag.starts_with(prefix)))
        .collect();
    assert_eq!(printed, FLAGS, "{text}");
}

#[test]
fn zero_is_refused_for_a_limit() {
    for flag in FLAGS {
        let parsed = parse(&[flag, "0"]);
        if flag == "--shared-idle-runtimes" {
            // Not a limit: a given 0 keeps no idle runtime (the default is 2).
            assert_eq!(parsed.unwrap().settings().unwrap().shared_idle_runtimes, 0);
            continue;
        }
        let Err(error) = parsed else { panic!("{flag} 0 is taken") };
        assert!(error.to_string().contains(flag), "{flag}: {error}");
    }
}

#[test]
fn the_pool_settings_come_from_the_server_code_settings() {
    let settings = ServerCodeSettings {
        write_runtimes: 3,
        shared_threads: 2,
        runtime_memory_mb: 5,
        shared_call_memory_mb: 9,
        shared_thread_memory_mb: 63,
        call_memory_max_mb: 45,
        loaded_memory_max_mb: 29,
        shared_turn_limit: ms(11),
        shared_idle_runtimes: 4,
        always_reuse_runtimes: true,
        server_sessions: 1,
        after_hook_concurrency: 6,
        runtime_load_limit: ms(13),
        hook_limit: ms(15),
        before_commit_limit: ms(17),
        transaction_hook_limit: ms(19),
        hook_wall_limit: ms(26),
        guard_limit: ms(21),
        call_limit: ms(23),
        call_wall_limit: ms(67),
        transaction_limit: ms(25),
        hook_depth: 3,
        runtime_queue_limit: 27,
        runtime_queue_wait: ms(29),
        after_hook_backlog: 31,
        route_calls: 10,
        fetch_allow_cidr: vec!["10.0.0.0/8".parse().unwrap(), "fd00::/8".parse().unwrap()],
        fetch_calls: 3,
        fetch_connections: 77,
        public_url: Some("https://app.example/".parse().unwrap()),
        development: true,
        ..ServerCodeSettings::default()
    };
    let pool = settings.pool();
    assert_eq!(pool.places_of_a_thread(), 5);
    let PoolSettings {
        write_runtimes,
        shared_threads,
        runtime,
        shared_call_memory_bytes,
        shared_thread_memory_bytes,
        call_memory_max_bytes,
        turn_limit,
        idle_runtimes,
        always_reuse_runtimes,
        call_limit,
        call_wall_limit,
        queue_limit,
        queue_wait,
        server_sessions,
        after_backlog,
        after_calls,
        route_calls,
        stream_calls,
        registry_calls,
        registry_wait,
        listener_calls,
        listener_wait,
        guard_limits,
        egress,
        registries,
        package_config,
        seed,
        serial,
        seed_turn_limit,
        seed_timers,
        counts,
        public_url,
        development,
    } = pool;
    assert_eq!(stream_calls, settings.route_stream_calls);
    assert_eq!(public_url.as_ref().map(url::Url::as_str), Some("https://app.example/"));
    assert!(development);
    // `App::pool_settings` gives the counts of the start; the settings alone give a new value.
    assert_eq!((counts.abandoned(), counts.kept()), (0, 0));
    assert!(seed.is_none());
    assert!(seed_timers.is_none());
    // The `serve` pool is not a seed run's: it runs many calls at once and gives no seed call a limit of its own.
    assert!(!serial);
    assert_eq!(seed_turn_limit, None);
    assert!(!settings.jobs().wait_for_after);
    assert!(registries.decls().is_empty());
    assert_eq!(*package_config, ferrobase_js::PackageConfig::default());
    // A quarter of 2 threads of 5 places.
    assert_eq!(registry_calls, 2);
    assert_eq!(registry_wait, Duration::from_secs(5));
    // A quarter of the places too (plan 3c-2, ruling 11).
    assert_eq!(listener_calls, 2);
    assert_eq!(listener_wait, Duration::from_secs(5));
    assert_eq!(write_runtimes, 3);
    assert_eq!(shared_threads, 2);
    assert_eq!(runtime, RuntimeSettings { memory_bytes: 5 * MIB, loaded_memory_max_bytes: 29 * MIB, load_limit: ms(13) });
    assert_eq!(shared_call_memory_bytes, 9 * MIB);
    assert_eq!(shared_thread_memory_bytes, 63 * MIB);
    assert_eq!(call_memory_max_bytes, 45 * MIB);
    assert_eq!(turn_limit, ms(11));
    assert_eq!(idle_runtimes, 4);
    assert!(always_reuse_runtimes);
    assert_eq!(call_limit, ms(23));
    assert_eq!(call_wall_limit, Some(ms(67)));
    assert_eq!(queue_limit, 27);
    assert_eq!(queue_wait, ms(29));
    assert_eq!(server_sessions, 1);
    assert_eq!(after_backlog, 31);
    assert_eq!(after_calls, 6);
    assert_eq!(route_calls, 10);
    assert_eq!(guard_limits, settings.hooks());
    assert_eq!(egress.allow, settings.fetch_allow_cidr);
    assert_eq!((egress.per_call, egress.connections), (3, 77));
    assert_eq!(settings.egress().allow, settings.fetch_allow_cidr);
    let hooks = settings.hooks();
    assert_eq!(
        (hooks.record, hooks.commit, hooks.transaction, hooks.wall, hooks.db_transaction, hooks.guard, hooks.depth),
        (ms(15), ms(17), ms(19), ms(26), ms(25), ms(21), 3)
    );
    let jobs = settings.jobs();
    assert_eq!(
        (jobs.concurrency, jobs.attempts, jobs.retry_base, jobs.retry_max, jobs.failed_retention),
        (settings.job_concurrency, settings.job_attempts, settings.job_retry_base, settings.job_retry_max, settings.failed_job_retention)
    );
}

/// The default of `--route-calls` follows the places of the shared threads (half of them), and is at most its largest
/// value; a given value is the setting of the pool.
#[test]
fn the_default_route_calls_follow_the_places() {
    let sizes = ["--shared-threads", "2", "--shared-call-memory-mb", "9", "--shared-thread-memory-mb", "63"];
    let two = settings_of(&[&sizes[..], &["--loaded-memory-max-mb", "1"]].concat());
    // 2 shared threads of 5 places: half of 10.
    assert_eq!((two.route_calls, two.pool().route_calls), (5, 5));
    let derived = settings_of(&["--shared-threads", "256", "--shared-call-memory-mb", "1", "--shared-thread-memory-mb", "1048576"]);
    assert_eq!(derived.route_calls, ferrobase::MAX_ROUTE_CALLS);
    assert_eq!(settings_of(&["--route-calls", "5"]).pool().route_calls, 5);
}

/// The route flags are the limits of the HTTP side of routes (`ServerCodeSettings::routes`).
#[test]
fn the_route_flags_are_the_limits_of_the_http_side() {
    let routes = settings_of(&[]).routes();
    assert_eq!((routes.body_limit, routes.stream_limit), (MIB as u64, 1024 * MIB as u64));
    assert_eq!((routes.limits.wait, routes.limits.stream_call), (ms(5000), ms(600_000)));
    assert_eq!((routes.stream_grace, routes.stream_min_rate), (ms(30_000), 16 * 1024));
    let given = settings_of(&["--route-stream-grace-ms", "5", "--route-stream-min-bytes-per-second", "6"]).routes();
    assert_eq!((given.stream_grace, given.stream_min_rate), (ms(5), 6));
    let routes = settings_of(&[
        "--route-wait-ms",
        "7",
        "--route-body-limit-mb",
        "3",
        "--route-stream-limit-mb",
        "5",
        "--route-stream-limit-ms",
        "9",
        "--call-limit-ms",
        "11",
        "--call-wall-limit-ms",
        "13",
    ])
    .routes();
    assert_eq!((routes.body_limit, routes.stream_limit), (3 * MIB as u64, 5 * MIB as u64));
    assert_eq!((routes.limits.wait, routes.limits.stream_call, routes.limits.call), (ms(7), ms(9), ms(11)));
    assert_eq!(routes.limits.call_wall, ms(13));
}

/// `--fetch-allow-cidr` is repeatable, takes IPv4 and IPv6 ranges, and reaches the limits of `fetch` and the pool.
#[test]
fn the_fetch_flags_are_the_limits_of_fetch() {
    let egress = settings_of(&[]).egress();
    assert_eq!((egress.allow.len(), egress.per_call, egress.connections), (0, 8, 256));
    let settings = settings_of(&[
        "--fetch-allow-cidr",
        "10.0.0.0/8",
        "--fetch-allow-cidr",
        "fd00::/8",
        "--fetch-calls",
        "3",
        "--fetch-connections",
        "77",
    ]);
    let want: Vec<ipnet::IpNet> = vec!["10.0.0.0/8".parse().unwrap(), "fd00::/8".parse().unwrap()];
    let egress = settings.egress();
    assert_eq!((egress.allow.clone(), egress.per_call, egress.connections), (want.clone(), 3, 77));
    let pool = settings.pool().egress;
    assert_eq!((pool.allow, pool.per_call, pool.connections), (want, 3, 77));
}

/// A range that is not a CIDR refuses the start, and the message names the flag and the bad text.
#[test]
fn a_malformed_cidr_is_refused_with_its_flag() {
    for bad in ["10.0.0.0", "10.0.0.0/33", "fd00::/129", "10.0.0/8", "localhost", "10.0.0.0/", "/8", ""] {
        let Err(error) = parse(&["--fetch-allow-cidr", bad]) else { panic!("{bad:?} was taken as a range") };
        let text = error.to_string();
        assert!(text.contains("--fetch-allow-cidr") && text.contains(bad), "{bad:?}: {text}");
    }
    // A bad range among good ones refuses too.
    assert!(parse(&["--fetch-allow-cidr", "10.0.0.0/8", "--fetch-allow-cidr", "nope"]).is_err());
}

/// The caps that the review of Task 16 set: a wait of one minute and a body of 256 MiB at most; a value one above is refused
/// with the flag.
#[test]
fn the_wait_and_body_caps_are_one_minute_and_256_mib() {
    assert_eq!((ferrobase::MAX_ROUTE_WAIT_MS, ferrobase::MAX_ROUTE_BODY_LIMIT_MB), (60_000, 256));
    assert!(parse(&["--route-wait-ms", "60000", "--route-body-limit-mb", "256"]).unwrap().settings().is_ok());
    for (flag, over) in [("--route-wait-ms", "60001"), ("--route-body-limit-mb", "257")] {
        let Err(error) = parse(&[flag, over]).unwrap().settings() else { panic!("{flag} {over} was taken") };
        assert!(format!("{error:#}").contains(flag), "{error:#}");
    }
}

/// A range with a prefix of 0 bits opens every address, loopback and the metadata address too: the start refuses it, with the
/// name of the flag. A range of 1 bit stays allowed (the owner chose a wide range on purpose).
#[test]
fn a_range_of_all_addresses_is_refused_with_its_flag() {
    for all in ["0.0.0.0/0", "::/0", "10.0.0.0/0"] {
        let Err(error) = parse(&["--fetch-allow-cidr", all]) else { panic!("{all} was taken") };
        let text = error.to_string();
        assert!(text.contains("--fetch-allow-cidr") && text.contains(all), "{all}: {text}");
    }
    assert!(parse(&["--fetch-allow-cidr", "128.0.0.0/1"]).is_ok());
}

/// A range that overlaps loopback, link-local or a cloud metadata address is named, with what it covers; a private range
/// that does not is not.
#[test]
fn the_ranges_that_reach_a_sensitive_address_are_named() {
    let covered = |range: &str| -> Vec<&'static str> {
        settings_of(&["--fetch-allow-cidr", range]).sensitive_ranges().into_iter().map(|(_, what)| what).collect()
    };
    assert!(covered("10.0.0.0/8").is_empty());
    assert!(covered("fc00::/8").is_empty());
    assert_eq!(covered("fd00::/8"), ["cloud metadata"], "the IPv6 metadata address of AWS is in fd00::/8");
    assert_eq!(covered("127.0.0.0/8"), ["loopback"]);
    assert_eq!(covered("127.0.0.1/32"), ["loopback"]);
    assert_eq!(covered("::1/128"), ["loopback"]);
    assert_eq!(covered("169.254.0.0/16"), ["link-local", "cloud metadata"], "the metadata address is in the link-local range");
    assert_eq!(covered("fe80::/10"), ["link-local"]);
    assert_eq!(covered("169.254.169.254/32"), ["link-local", "cloud metadata"]);
    assert_eq!(covered("100.100.100.200/32"), ["cloud metadata"]);
    assert_eq!(covered("fd00:ec2::/32"), ["cloud metadata"]);
    // A wide range covers several, each one named one time.
    assert_eq!(covered("128.0.0.0/1"), ["link-local", "cloud metadata"]);
    assert_eq!(covered("0.0.0.0/1"), ["loopback", "cloud metadata"]);
}

/// A copy of the example app whose server code has one `before` hook on `notes/notes` create: it logs one line, and it
/// never ends for the title `loop`.
fn example_with_looping_hook() -> tempfile::TempDir {
    let app = example_copy();
    std::fs::write(
        app.path().join("packages/notes/server/index.ts"),
        "import { hooks, log } from 'ferrobase:server'\n\n\
         hooks.before('notes/notes', 'create', ({ record }) => {\n\
         \x20   log.info('notes.create', 'the hook of the settings test', { n: 1 })\n\
         \x20   if (record.title === 'loop') for (;;) {}\n\
         })\n",
    )
    .unwrap();
    app
}

/// `serve` of `app` on `data` with stderr piped and `more` arguments: no `--test-held-limits` unless `more` has it.
fn spawn_serve(app: &Path, data: &Path, more: &[&str], rust_log: &str) -> (Server, BufReader<std::process::ChildStderr>) {
    let mut command = common::serve_command_public(app, data, PUBLIC_URL);
    command.args(more).env("RUST_LOG", rust_log);
    let mut child: Child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, stderr)
}

/// Reads lines of `stderr` on a thread until `found` holds for one; that line. The thread then reads the rest of
/// stderr, so that a full pipe never holds the server. `HANG_GUARD` is a failure path only.
fn line_where(stderr: BufReader<std::process::ChildStderr>, found: impl Fn(&str) -> bool + Send + 'static) -> String {
    let (sent, got) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let mut read = Vec::new();
        let mut lines = stderr.lines();
        while let Some(Ok(line)) = lines.next() {
            if found(&line) {
                let _ = sent.send(Ok(line));
                lines.for_each(drop);
                return;
            }
            read.push(line);
        }
        let _ = sent.send(Err(read.join("\n")));
    });
    match got.recv_timeout(HANG_GUARD) {
        Ok(Ok(line)) => line,
        Ok(Err(read)) => panic!("stderr ended with no such line:\n{read}"),
        Err(_) => panic!("no such line on stderr in {HANG_GUARD:?}"),
    }
}

fn note(id: &str, title: &str) -> serde_json::Value {
    json!([{ "op": "insert", "collection": "notes/notes", "row": { "id": test_id(id), "title": title, "private": false, "owner": test_id("alice") } }])
}

/// The start logs the hook limit of the flag. The behaviour (a hook ends at the limit of the flag and not at the
/// default) is `the_writer_ends_a_hook_at_the_hook_limit_of_the_flag_on_a_held_timer`: a write here would run on the real
/// clock, and a hook that never ends also ends at the default limit (review 6 of 3a, item 7).
#[test]
fn the_start_logs_the_hook_limit_of_the_flag() {
    let app = example_with_looping_hook();
    let data = ferrobase_testlog::private_tempdir();
    let more = ["--hook-limit-ms", "20", "--hook-wall-limit-ms", "6002", "--log-format", "json"];
    let (_server, stderr) = spawn_serve(app.path(), data.path(), &more, "ferrobase=info");
    let started = line_where(stderr, |line| line.contains("server_code_settings"));
    let started: serde_json::Value = serde_json::from_str(&started).unwrap_or_else(|error| panic!("{error}: {started}"));
    assert_eq!(started["fields"]["hook_limit_ms"], 20, "{started}");
    assert_eq!(started["fields"]["hook_wall_limit_ms"], 6002, "{started}");
}

#[tokio::test]
async fn log_format_json_writes_one_object_for_each_event_with_its_spans() {
    let app = example_with_looping_hook();
    let data = ferrobase_testlog::private_tempdir();
    let (server, stderr) =
        spawn_serve(app.path(), data.path(), &["--test-held-limits", "--log-format", "json"], "ferrobase::server_code=info");
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    let written = tokio::time::timeout(HANG_GUARD, alice.write("w1", note("n1", "a note"))).await.expect("no write result");
    assert_eq!(written["ok"], true, "{written}");
    let line = line_where(stderr, |line| line.contains("the hook of the settings test"));
    let event: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line}"));
    assert_eq!(event["fields"]["message"], "the hook of the settings test", "{event}");
    assert_eq!(event["fields"]["context"], "notes.create", "{event}");
    let spans: Vec<&str> =
        event["spans"].as_array().unwrap_or_else(|| panic!("{event}")).iter().filter_map(|span| span["name"].as_str()).collect();
    for name in ["connection", "write", "ferrobase.before"] {
        assert!(spans.contains(&name), "{name} is not in {spans:?}: {event}");
    }
    assert_eq!(event["span"]["name"], "ferrobase.before", "{event}");
}

/// Review 6 of 3a, item 1: the JSON format has the span events of the text format. The end of the span of a hook is
/// one object with the fields that the span records at its end, `outcome` and `duration_us`. Mutation: the JSON layer
/// has no `with_span_events(FmtSpan::CLOSE)` (the code before the fix) → no such object comes.
#[tokio::test]
async fn log_format_json_has_the_end_of_a_span_with_its_outcome_and_duration() {
    let app = example_with_looping_hook();
    let data = ferrobase_testlog::private_tempdir();
    let (server, stderr) =
        spawn_serve(app.path(), data.path(), &["--test-held-limits", "--log-format", "json"], "ferrobase::server_code=info");
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    let written = tokio::time::timeout(HANG_GUARD, alice.write("w1", note("n1", "a note"))).await.expect("no write result");
    assert_eq!(written["ok"], true, "{written}");
    let line = line_where(stderr, |line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|event| event["span"]["name"] == "ferrobase.before" && event["fields"]["message"] == "close")
    });
    let event: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line}"));
    assert_eq!(event["span"]["outcome"], "ok", "{event}");
    assert!(event["span"]["duration_us"].as_u64().is_some(), "{event}");
}

/// A held timer that only the test moves.
struct MovedTimer {
    base: std::time::Instant,
    offset: std::sync::Mutex<Duration>,
}

impl ferrobase_data::HookTimer for MovedTimer {
    fn now(&self) -> std::time::Instant {
        self.base + *self.offset.lock().unwrap()
    }

    /// Moves with the wall clock on a runtime thread (named `ferrobase-js`) only: the CPU clock of a serving thread does
    /// not move, so a move counts once.
    fn thread_cpu(&self) -> Option<Duration> {
        let on_runtime = std::thread::current().name().is_some_and(|name| name.starts_with("ferrobase-js"));
        Some(if on_runtime { *self.offset.lock().unwrap() } else { Duration::ZERO })
    }

    fn held(&self) -> bool {
        true
    }
}

/// A layer of the log that sends one message when an event with the field `context` = `notes.create` comes: the
/// `before` hook of `example_with_looping_hook` runs.
struct HookRuns(std::sync::Mutex<std::sync::mpsc::Sender<()>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HookRuns {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Context(bool);
        impl tracing::field::Visit for Context {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0 |= field.name() == "context" && value == "notes.create";
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut context = Context(false);
        event.record(&mut context);
        if context.0 {
            let _ = self.0.lock().unwrap().send(());
        }
    }
}

/// The ruling after review 5 of 3a: a behaviour test proves that the writer gets `--hook-limit-ms`. The server runs in
/// this process on a held timer that the test moves: after the hook started its endless loop, the test moves the
/// timer by the limit of the flag (20 ms), and the write ends with `hook_timeout`. The default limit (100 ms) is not
/// reached by that move, so no time-out could come from it.
///
/// Mutation: `Options::hook_limits` gets `HookLimits::default()` in place of `server_code.hooks()` → the hook is not
/// ended by the move, and the test fails at its hang guard.
#[cfg(unix)]
#[test]
fn the_writer_ends_a_hook_at_the_hook_limit_of_the_flag_on_a_held_timer() {
    use tracing_subscriber::layer::SubscriberExt;
    let app = example_with_looping_hook();
    // The server runs in this process, so it keeps the umask of the test, and its control socket refuses a data
    // directory with a group bit (a tempdir under umask 002 has 775).
    let data = ferrobase_testlog::private_tempdir();
    let timer = std::sync::Arc::new(MovedTimer { base: std::time::Instant::now(), offset: std::sync::Mutex::new(Duration::ZERO) });
    let (runs, hook_ran) = std::sync::mpsc::channel();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(HookRuns(std::sync::Mutex::new(runs))));
    // Each thread of the runtime (also its blocking threads, where the pool starts) logs to the layer of the test: the
    // threads of the pool take the dispatcher of the thread that starts them. The test thread has it too, until after
    // the runtime drops (declared first, dropped last): the spawn helpers carry the default of the test thread, and a
    // span made under one default and closed under another is released through the wrong registry (fix I).
    let _default = tracing::dispatcher::set_default(&dispatch);
    let thread_dispatch = dispatch.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(move || std::mem::forget(tracing::dispatcher::set_default(&thread_dispatch)))
        .build()
        .unwrap();
    let (sent, url) = tokio::sync::oneshot::channel::<String>();
    let settings = ferrobase::Settings {
        server_code: settings_of(&["--hook-limit-ms", "20"]),
        auth: ferrobase::AuthStart { flags: vec![("http.publicUrl".to_string(), PUBLIC_URL.to_string())], ..Default::default() },
        test: ferrobase::TestSeams { timer: Some(timer.clone()), ..ferrobase::TestSeams::default() },
        // `Settings::default` has no data directory to resolve, so its `backup.dir` is empty and `serve` refuses it (the
        // start then ends before the ready line, and `url` is dropped).
        backup: ferrobase::backup_settings::BackupSettings {
            target: ferrobase::backup_settings::BackupTargetChoice::Local {
                dir: ferrobase::backup_settings::BackupSettings::default_dir(data.path()),
            },
            ..Default::default()
        },
        ..ferrobase::Settings::default()
    };
    let (app_dir, data_dir) = (app.path().to_path_buf(), data.path().to_path_buf());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = ferrobase_log::spawn_on(runtime.handle(), async move {
        let serve = ferrobase::Serve {
            app_dir: &app_dir,
            data: &data_dir,
            port: 0,
            source_maps: false,
            prebuilt: None,
            settings,
            auth: ferrobase::AuthServe::product(),
            engine_counts: ferrobase_js::EngineCounts::new(),
        };
        let ends = ferrobase::Ends {
            stop: async move {
                let _ = stopped.await;
                "SIGTERM"
            },
            ready: Box::new(move |line: &serde_json::Value| {
                let _ = sent.send(line["url"].as_str().unwrap_or_default().to_string());
                Ok(())
            }),
        };
        ferrobase::serve_until(serve, ends).await
    });
    let looped = runtime.block_on(async {
        let url = tokio::time::timeout(HANG_GUARD, url).await.expect("the server is ready").unwrap();
        let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
        let (mut alice, _) = connect_as(port, data.path(), "alice", None).await;
        let write = ferrobase_log::spawn(async move { alice.write("w1", note("n1", "loop")).await });
        // The hook logs before its loop: the writer has set the deadline of the hook from the timer.
        let ran = ferrobase_log::spawn_blocking(move || hook_ran.recv_timeout(HANG_GUARD)).await.unwrap();
        assert!(ran.is_ok(), "the hook did not run in {HANG_GUARD:?}");
        *timer.offset.lock().unwrap() += Duration::from_millis(20);
        let ended = tokio::time::timeout(HANG_GUARD, write).await;
        if ended.is_err() {
            // The failure path: the hook still loops. The timer moves past each limit so that the server can stop.
            *timer.offset.lock().unwrap() += Duration::from_secs(3600);
        }
        ended.map(Result::unwrap)
    });
    let _ = stop.send(());
    let ended = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, server).await.expect("serve did not stop").unwrap() });
    let Ok(looped) = looped else { panic!("the hook did not end at the limit of the flag (20 ms) after a move of the timer by 20 ms") };
    assert_eq!(looped["error"]["code"], "hook_timeout", "{looped}");
    assert!(ended.is_ok(), "{ended:?}");
    drop(dispatch);
}
