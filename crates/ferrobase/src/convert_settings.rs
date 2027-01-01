//! The settings of the convert service (spec 2d section 19): the number of workers, the wait for a place, and the
//! memory, CPU time and wall time of one worker, and whether a worker needs Landlock (its read limit on Linux); and the
//! number of workers of the background pool (ruling 24 of plan mail-2). Each key has a flag, and the flag wins over the
//! other sources.
use std::time::Duration;

use anyhow::Context as _;
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry};
use ferrobase_convert::service::{Convert, ConvertSettings, WorkerCommand};

use crate::serve_settings::{boolean, whole};

/// `convert.workers`, `convert.waitMs`, `convert.memoryMb`, `convert.cpuMs`, `convert.timeoutMs`,
/// `convert.requireLandlock`, `convert.backgroundWorkers`. Each is a key of the shard: the process has one convert
/// service, and its places, limits and sandbox are the same for each org.
pub(crate) const KEYS: &[KeySpec] = &[
    KeySpec { key: "convert.workers", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.waitMs", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.memoryMb", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.cpuMs", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.timeoutMs", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.requireLandlock", place: Place::Deployment, repeat: false, level: Level::Shard },
    KeySpec { key: "convert.backgroundWorkers", place: Place::Deployment, repeat: false, level: Level::Shard },
];

/// True for a key of [`KEYS`].
pub(crate) fn is_key(key: &str) -> bool {
    KEYS.iter().any(|spec| spec.key == key)
}

/// The flag of each key of [`KEYS`].
pub(crate) const FLAGS: &[(&str, &str)] = &[
    ("convert.workers", "--convert-workers"),
    ("convert.waitMs", "--convert-wait-ms"),
    ("convert.memoryMb", "--convert-memory-mb"),
    ("convert.cpuMs", "--convert-cpu-ms"),
    ("convert.timeoutMs", "--convert-timeout-ms"),
    ("convert.requireLandlock", "--convert-require-landlock"),
    ("convert.backgroundWorkers", "--convert-background-workers"),
];

/// The range of `convert.workers`: each one is a process with its own memory limit. The `value_parser` of each flag
/// below holds the same numbers.
const WORKERS: (u64, u64) = (1, 64);
/// The range of `convert.backgroundWorkers` (ruling 24 of plan mail-2): the same as `convert.workers`.
const BACKGROUND_WORKERS: (u64, u64) = (1, 64);
/// The range of `convert.waitMs`: up to ten minutes.
const WAIT_MS: (u64, u64) = (0, 600_000);
/// The range of `convert.memoryMb`.
const MEMORY_MB: (u64, u64) = (64, 65_536);
/// The range of `convert.cpuMs`: one second to one hour.
const CPU_MS: (u64, u64) = (1_000, 3_600_000);
/// The range of `convert.timeoutMs`: one second to one hour.
const TIMEOUT_MS: (u64, u64) = (1_000, 3_600_000);

/// What the command line gives for the keys of `KEYS`: a flag that is not given is `None`, and the layers decide.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ConvertGiven {
    /// The most conversions that run at the same time, each in its own process (1 to 64, default 2).
    #[arg(long = "convert-workers", value_name = "N", value_parser = clap::value_parser!(u64).range(1..=64))]
    pub workers: Option<u64>,
    /// How long a conversion waits for a free worker, in ms (0 to 600000, default 10000). Then it fails with
    /// `server_busy`. A conversion of server code also stops its wait 1 s before the wall limit of its call.
    #[arg(long = "convert-wait-ms", value_name = "MS", value_parser = clap::value_parser!(u64).range(0..=600_000))]
    pub wait_ms: Option<u64>,
    /// The address space of one worker, in MiB (64 to 65536, default 1024).
    #[arg(long = "convert-memory-mb", value_name = "MB", value_parser = clap::value_parser!(u64).range(64..=65_536))]
    pub memory_mb: Option<u64>,
    /// The CPU time of one worker, in ms (1000 to 3600000, default 60000).
    #[arg(long = "convert-cpu-ms", value_name = "MS", value_parser = clap::value_parser!(u64).range(1_000..=3_600_000))]
    pub cpu_ms: Option<u64>,
    /// The wall time of one worker, in ms; at its end the server kills it (1000 to 3600000, default 120000).
    #[arg(long = "convert-timeout-ms", value_name = "MS", value_parser = clap::value_parser!(u64).range(1_000..=3_600_000))]
    pub timeout_ms: Option<u64>,
    /// On Linux, refuse to convert on a kernel with no Landlock, the read limit of a worker (true or false, default
    /// true). With false, a worker there runs with no read limit and the server logs a WARN. No effect on macOS, where a
    /// worker has no read limit.
    #[arg(long = "convert-require-landlock", value_name = "BOOL", value_parser = clap::value_parser!(bool))]
    pub require_landlock: Option<bool>,
    /// The most background conversions (the attachment text of mail) that run at the same time, apart from
    /// `--convert-workers` (1 to 64, default 1). A background conversion never waits for a worker, and one org runs one
    /// of them at a time.
    #[arg(long = "convert-background-workers", value_name = "N", value_parser = clap::value_parser!(u64).range(1..=64))]
    pub background_workers: Option<u64>,
}

impl ConvertGiven {
    /// The key of each flag that is given.
    pub(crate) fn given_keys(&self) -> Vec<&'static str> {
        let given = [
            (self.workers.is_some(), "convert.workers"),
            (self.wait_ms.is_some(), "convert.waitMs"),
            (self.memory_mb.is_some(), "convert.memoryMb"),
            (self.cpu_ms.is_some(), "convert.cpuMs"),
            (self.timeout_ms.is_some(), "convert.timeoutMs"),
            (self.require_landlock.is_some(), "convert.requireLandlock"),
            (self.background_workers.is_some(), "convert.backgroundWorkers"),
        ];
        given.into_iter().filter_map(|(is_given, key)| is_given.then_some(key)).collect()
    }
}

/// The convert service of a start: its workers are this binary with the argument `convert-worker`.
///
/// # Errors
/// The path of the running binary is not known. There is no other path to try: a worker must be this very binary.
pub(crate) fn service_of(settings: ConvertSettings) -> anyhow::Result<Convert> {
    Ok(Convert::new(settings, worker_command()?))
}

/// The command of a convert worker: this binary with the argument `convert-worker`.
///
/// # Errors
/// The path of the running binary is not known. There is no other path to try: a worker must be this very binary.
pub fn worker_command() -> anyhow::Result<WorkerCommand> {
    WorkerCommand::current_binary().context("cannot start: the path of this program is not known, so the convert workers cannot be started")
}

/// The test route `GET /_test/convert` (feature `test-support`): the settings that the one service of the app was made
/// with. The routes of [`place_test_router`] come with it.
#[cfg(feature = "test-support")]
pub(crate) fn test_router(convert: std::sync::Weak<Convert>, gate: ferrobase_convert::service::BackgroundGate) -> axum::Router {
    let places = place_test_router(convert.clone(), gate);
    axum::Router::new()
        .route(
            "/_test/convert",
            axum::routing::get(move || {
                let body = match convert.upgrade() {
                    Some(convert) => {
                        let settings = convert.settings();
                        serde_json::json!({
                            "workers": settings.workers,
                            "waitMs": u64::try_from(settings.wait.as_millis()).unwrap_or(u64::MAX),
                            "memoryMb": settings.memory_mb,
                            "cpuMs": settings.cpu_ms,
                            "timeoutMs": u64::try_from(settings.timeout.as_millis()).unwrap_or(u64::MAX),
                            "requireLandlock": settings.require_landlock,
                            "backgroundWorkers": settings.background_workers,
                        })
                    }
                    None => serde_json::json!({ "error": "the server stops" }),
                };
                async move { axum::Json(body) }
            }),
        )
        .merge(places)
}

/// The test routes of the places of the service (feature `test-support`), for a test that holds places in the request
/// span of an app (`tests/shard_convert.rs`):
///
/// - `POST /_test/convert/gate`: one `test.gate` call; the answer comes when the gate opens: `{"ok":true}`, or the code
///   of the failure (`server_busy` when no place was free).
/// - `GET /_test/convert/running/above/{count}`: waits until more than `count` workers of the service run, then gives
///   the count. A test reads the count (`running`) before a call, then waits for the call to start its worker.
/// - `GET /_test/convert/running`: the count of workers that run now.
/// - `POST /_test/convert/open-gate`: opens the gate of the service.
/// - `POST /_test/convert/background-gate`: one `test.gate` call in the background pool with the org gate of the
///   backend (ruling 24 of plan mail-2); the answer comes when the gate of the service opens: `{"ok":true}`, or the
///   code of the failure (`server_busy` at once when no background place is free or the org gate is held).
#[cfg(feature = "test-support")]
fn place_test_router(convert: std::sync::Weak<Convert>, org_gate: ferrobase_convert::service::BackgroundGate) -> axum::Router {
    use std::sync::Arc;
    let stopped = || serde_json::json!({ "error": "the server stops" });
    let background = convert.clone();
    let gate = convert.clone();
    let now = convert.clone();
    let above = convert.clone();
    let open = convert;
    let running_above = move |convert: Option<Arc<Convert>>, count: usize| async move {
        let Some(convert) = convert else { return axum::Json(stopped()) };
        let mut running = convert.running_workers();
        // The sender is a field of the service, which this request holds, so the wait ends only when a worker starts.
        let seen = running.wait_for(|running| *running > count).await.map(|running| *running);
        axum::Json(seen.map_or_else(|_| stopped(), |running| serde_json::json!({ "running": running })))
    };
    axum::Router::new()
        .route(
            "/_test/convert/gate",
            axum::routing::post(move || {
                let convert = gate.upgrade();
                async move {
                    let Some(convert) = convert else { return axum::Json(stopped()) };
                    let body = match convert.run_test_op(ferrobase_convert::request::Op::TestGate).await {
                        Ok(_) => serde_json::json!({ "ok": true }),
                        Err(cause) => serde_json::json!({ "code": ferrobase_convert::service::ConvertError::from(cause).code() }),
                    };
                    axum::Json(body)
                }
            }),
        )
        .route(
            "/_test/convert/background-gate",
            axum::routing::post(move || {
                let convert = background.upgrade();
                let org_gate = org_gate.clone();
                async move {
                    let Some(convert) = convert else { return axum::Json(stopped()) };
                    // The wall time of the service (`convert.timeoutMs`): the smaller of the two is the one of the call.
                    let call = convert.run_test_op_background(&org_gate, ferrobase_convert::request::Op::TestGate, Duration::MAX);
                    let body = match call.await {
                        Ok(_) => serde_json::json!({ "ok": true }),
                        Err(cause) => serde_json::json!({ "code": ferrobase_convert::service::ConvertError::from(cause).code() }),
                    };
                    axum::Json(body)
                }
            }),
        )
        .route(
            "/_test/convert/running",
            axum::routing::get(move || {
                let body = match now.upgrade() {
                    Some(convert) => serde_json::json!({ "running": *convert.running_workers().borrow() }),
                    None => stopped(),
                };
                async move { axum::Json(body) }
            }),
        )
        .route(
            "/_test/convert/running/above/{count}",
            axum::routing::get(move |axum::extract::Path(count): axum::extract::Path<usize>| running_above(above.upgrade(), count)),
        )
        .route(
            "/_test/convert/open-gate",
            axum::routing::post(move || {
                let body = match open.upgrade() {
                    Some(convert) => {
                        convert.open_gate();
                        serde_json::json!({ "ok": true })
                    }
                    None => stopped(),
                };
                async move { axum::Json(body) }
            }),
        )
}

/// The value of each key of [`KEYS`]: the flag if given, else the layers, else the default.
///
/// # Errors
/// `invalid_config`: a value out of its range or not a whole number, or a `convert.requireLandlock` that is not true or
/// false (the message names the key and its source).
pub(crate) fn resolve(given: &ConvertGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ConvertSettings> {
    resolve_values(given, layers, registry).map_err(|error| crate::invalid_config(format!("{error:#}")))
}

fn resolve_values(given: &ConvertGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ConvertSettings> {
    let defaults = ConvertSettings::default();
    let from = |key: &str, (min, max): (u64, u64), flag: Option<u64>, default: u64| -> anyhow::Result<u64> {
        match flag {
            Some(value) => Ok(value),
            None => Ok(whole(layers, registry, key, min, max)?.map_or(default, |(value, _)| value)),
        }
    };
    let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    let workers = from("convert.workers", WORKERS, given.workers, u64::try_from(defaults.workers).unwrap_or(u64::MAX))?;
    let background_workers = from(
        "convert.backgroundWorkers",
        BACKGROUND_WORKERS,
        given.background_workers,
        u64::try_from(defaults.background_workers).unwrap_or(u64::MAX),
    )?;
    Ok(ConvertSettings {
        workers: usize::try_from(workers).context("the setting convert.workers does not fit this machine")?,
        wait: Duration::from_millis(from("convert.waitMs", WAIT_MS, given.wait_ms, millis(defaults.wait))?),
        memory_mb: from("convert.memoryMb", MEMORY_MB, given.memory_mb, defaults.memory_mb)?,
        cpu_ms: from("convert.cpuMs", CPU_MS, given.cpu_ms, defaults.cpu_ms)?,
        timeout: Duration::from_millis(from("convert.timeoutMs", TIMEOUT_MS, given.timeout_ms, millis(defaults.timeout))?),
        require_landlock: match given.require_landlock {
            Some(value) => value,
            None => boolean(layers, registry, "convert.requireLandlock")?.map_or(defaults.require_landlock, |(value, _)| value),
        },
        background_workers: usize::try_from(background_workers)
            .context("the setting convert.backgroundWorkers does not fit this machine")?,
    })
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        convert: ConvertGiven,
    }

    /// The range of each flag is the range of its key: the ends parse, and one step outside each end does not.
    #[test]
    fn the_ranges_of_the_flags_are_the_ranges_of_the_keys() {
        let ranges = [
            ("--convert-workers", WORKERS),
            ("--convert-wait-ms", WAIT_MS),
            ("--convert-memory-mb", MEMORY_MB),
            ("--convert-cpu-ms", CPU_MS),
            ("--convert-timeout-ms", TIMEOUT_MS),
            ("--convert-background-workers", BACKGROUND_WORKERS),
        ];
        // Each flag but `--convert-require-landlock`, which takes a boolean (LL4 below).
        assert_eq!(ranges.len() + 1, FLAGS.len());
        let parses = |flag: &str, value: u64| Cli::try_parse_from(["t", flag, &value.to_string()]).is_ok();
        for (flag, (low, high)) in ranges {
            assert!(parses(flag, low) && parses(flag, high), "{flag}: the ends of the range");
            assert!(!parses(flag, high + 1), "{flag}: above the range");
            if let Some(below) = low.checked_sub(1) {
                assert!(!parses(flag, below), "{flag}: below the range");
            }
        }
    }

    /// The settings of `layers`, with the flags of `args`.
    fn resolved(args: &[&str], layers: &Layers) -> anyhow::Result<ConvertSettings> {
        let given = Cli::try_parse_from(std::iter::once("t").chain(args.iter().copied())).expect("the flags parse").convert;
        let registry = crate::serve_settings::registry_with([]).expect("the registry is made");
        resolve(&given, layers, &registry)
    }

    /// Layers with `--set convert.requireLandlock=<value>`.
    fn set(value: &str) -> Layers {
        Layers { set_flags: vec![("convert.requireLandlock".to_string(), value.to_string())], ..Layers::default() }
    }

    // LL4: `convert.requireLandlock` is true by default, takes true and false from a layer and from its flag (the flag
    // wins), and refuses each other value.
    #[test]
    fn require_landlock_has_its_default_and_its_values() {
        assert!(resolved(&[], &Layers::default()).expect("the defaults resolve").require_landlock, "fail closed by default");
        assert!(!resolved(&[], &set("false")).expect("false resolves").require_landlock);
        assert!(resolved(&[], &set("true")).expect("true resolves").require_landlock);
        assert!(!resolved(&["--convert-require-landlock", "false"], &set("true")).expect("the flag resolves").require_landlock);
        assert!(resolved(&["--convert-require-landlock", "true"], &set("false")).expect("the flag resolves").require_landlock);
        let bad = resolved(&[], &set("maybe"));
        assert!(bad.as_ref().is_err_and(|error| error.to_string().contains("convert.requireLandlock")), "{:?}", bad.map(|_| ()));
        for value in ["maybe", "1", ""] {
            assert!(Cli::try_parse_from(["t", "--convert-require-landlock", value]).is_err(), "{value:?}");
        }
        let given = Cli::try_parse_from(["t", "--convert-require-landlock", "false"]).expect("the flag parses").convert;
        assert_eq!(given.given_keys(), ["convert.requireLandlock"]);
        assert!(FLAGS.contains(&("convert.requireLandlock", "--convert-require-landlock")));
    }
}
