//! The measurements of G105 and G107 (Task 7 of the plan): one real-clock burst, with one line of numbers.
//!
//! Burst of `after` hooks (the default mode):
//!
//! ```text
//! cargo run --release -p ferrobase --features test-support --example after_burst -- \
//!     --users 1000 --threads 3 --call-limit-ms 3000 --idle 2 --after 6
//! ```
//!
//! `--after` is the total `--after-hook-concurrency` of the pool, not a value for each thread. The bundle is the server
//! build of a package that imports zod (`--zod`, default: the zod of `fixture/`, after `pnpm install --frozen-lockfile`
//! in `crates/ferrobase/examples/after_burst/fixture`), padded to the size of TinyCld's server code. Each `after` run adds
//! 1 to a KV counter in a transaction, and `ok_runs` is that counter: the runs that ended well. With `--users 0` the
//! probes run one after the other, so their p50 is the time of one route call: with a new runtime at `--idle 0`, with an
//! idle runtime at `--idle 2`.
//!
//! Burst of transactions (G107): `--tx 20 --threads 1 --idle 0 --tx-limit-ms 1000`.
//!
//! Each line of a run starts with the 1-minute load of the machine before and after the run (`/proc/loadavg`; `-` where
//! the file does not exist).
mod harness;

use std::path::PathBuf;
use std::time::Instant;

use ferrobase::ServerCodeFlags;
use harness::{Burst, TxBurst, run_burst, run_tx_burst, zod_bundle};

/// The writer threads of a burst, as the bar of Task 1.
const WRITERS: usize = 20;

/// The zod of the example's own lockfile (`fixture/pnpm-lock.yaml`, MIT).
const ZOD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/after_burst/fixture/node_modules/zod");

/// The version of zod that the lockfile pins: a run refuses any other.
const ZOD_VERSION: &str = "4.6.7";

/// The `version` of the `package.json` of the zod package at `zod`.
fn zod_version(zod: &std::path::Path) -> String {
    let file = zod.join("package.json");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    manifest["version"].as_str().unwrap_or_else(|| panic!("{} has no version", file.display())).to_string()
}

/// The arguments of one run.
#[derive(Debug, Default)]
struct Args {
    users: usize,
    threads: Option<usize>,
    idle: Option<usize>,
    after: Option<usize>,
    call_limit_ms: Option<u64>,
    tx: Option<usize>,
    tx_limit_ms: Option<u64>,
    zod: Option<PathBuf>,
}

/// The value after the flag `flag`, parsed.
fn value<T: std::str::FromStr>(flag: &str, raw: Option<String>) -> T
where
    T::Err: std::fmt::Display,
{
    let raw = raw.unwrap_or_else(|| panic!("{flag} needs a value"));
    raw.parse().unwrap_or_else(|error| panic!("{flag} {raw}: {error}"))
}

fn args() -> Args {
    let mut args = Args::default();
    let mut raw = std::env::args().skip(1);
    while let Some(flag) = raw.next() {
        match flag.as_str() {
            "--users" => args.users = value(&flag, raw.next()),
            "--threads" => args.threads = Some(value(&flag, raw.next())),
            "--idle" => args.idle = Some(value(&flag, raw.next())),
            "--after" => args.after = Some(value(&flag, raw.next())),
            "--call-limit-ms" => args.call_limit_ms = Some(value(&flag, raw.next())),
            "--tx" => args.tx = Some(value(&flag, raw.next())),
            "--tx-limit-ms" => args.tx_limit_ms = Some(value(&flag, raw.next())),
            "--zod" => args.zod = Some(value(&flag, raw.next())),
            other => panic!("unknown argument {other}"),
        }
    }
    args
}

/// The 1-minute load of the machine.
fn load() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|text| text.split_whitespace().next().map(str::to_string))
        .unwrap_or_else(|| "-".to_string())
}

/// A value of the settings, or `default` when the flag is not given.
fn shown<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "default".to_string(), |value| value.to_string())
}

fn main() {
    let before = load();
    let args = args();
    let flags = ServerCodeFlags {
        shared_threads: args.threads,
        shared_idle_runtimes: args.idle,
        after_hook_concurrency: args.after,
        call_limit_ms: args.call_limit_ms,
        transaction_limit_ms: args.tx_limit_ms,
        ..ServerCodeFlags::default()
    };
    let settings = format!(
        "threads={} idle={} after={} call_limit_ms={}",
        shown(args.threads),
        shown(args.idle),
        shown(args.after),
        shown(args.call_limit_ms)
    );
    if let Some(calls) = args.tx {
        let outcome = run_tx_burst(&TxBurst { calls, flags });
        println!(
            "load={before}/{} tx={calls} {settings} tx_limit_ms={} statuses={:?} counter={} abandoned={}",
            load(),
            shown(args.tx_limit_ms),
            outcome.statuses,
            outcome.counter,
            outcome.abandoned
        );
        return;
    }
    let zod = args.zod.unwrap_or_else(|| PathBuf::from(ZOD));
    let zod = zod.canonicalize().unwrap_or_else(|error| panic!("the zod package at {}: {error}", zod.display()));
    let version = zod_version(&zod);
    assert_eq!(version, ZOD_VERSION, "the zod package at {} has another version than the lockfile", zod.display());
    let began = Instant::now();
    let built = zod_bundle(&zod);
    println!("bundle bytes={} unpadded_bytes={} build_ms={}", built.bytes, built.unpadded_bytes, began.elapsed().as_millis());
    let outcome = run_burst(&Burst { users: args.users, writers: WRITERS, flags, bundle: built.bundle });
    println!(
        "load={before}/{} users={} {settings} ok_runs={} failed={} lost={} dropped={} abandoned={} probes={:?} probe_ms={:.1}/{:.1} settle_ms={} cpu_s={:.1}",
        load(),
        args.users,
        outcome.ok_runs,
        outcome.failed,
        outcome.lost,
        outcome.dropped,
        outcome.abandoned,
        outcome.probes,
        outcome.probe_ms.0,
        outcome.probe_ms.1,
        outcome.settle_ms,
        outcome.cpu_s
    );
}
