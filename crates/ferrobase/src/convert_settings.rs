//! The settings of the convert service (spec 2d section 19): the number of workers, the wait for a place, and the
//! memory, CPU time and wall time of one worker. Each key has a flag, and the flag wins over the other sources.
use std::time::Duration;

use anyhow::Context as _;
use ferrobase_config::{KeySpec, Layers, Place, Registry};
use ferrobase_convert::service::{Convert, ConvertSettings, WorkerCommand};

use crate::serve_settings::whole;

/// `convert.workers`, `convert.waitMs`, `convert.memoryMb`, `convert.cpuMs`, `convert.timeoutMs`.
pub(crate) const KEYS: [KeySpec; 5] = [
    KeySpec { key: "convert.workers", place: Place::Deployment, repeat: false },
    KeySpec { key: "convert.waitMs", place: Place::Deployment, repeat: false },
    KeySpec { key: "convert.memoryMb", place: Place::Deployment, repeat: false },
    KeySpec { key: "convert.cpuMs", place: Place::Deployment, repeat: false },
    KeySpec { key: "convert.timeoutMs", place: Place::Deployment, repeat: false },
];

/// The flag of each key of [`KEYS`].
pub(crate) const FLAGS: [(&str, &str); 5] = [
    ("convert.workers", "--convert-workers"),
    ("convert.waitMs", "--convert-wait-ms"),
    ("convert.memoryMb", "--convert-memory-mb"),
    ("convert.cpuMs", "--convert-cpu-ms"),
    ("convert.timeoutMs", "--convert-timeout-ms"),
];

/// The range of `convert.workers`: each one is a process with its own memory limit. The `value_parser` of each flag
/// below holds the same numbers.
const WORKERS: (u64, u64) = (1, 64);
/// The range of `convert.waitMs`: up to ten minutes.
const WAIT_MS: (u64, u64) = (0, 600_000);
/// The range of `convert.memoryMb`.
const MEMORY_MB: (u64, u64) = (64, 65_536);
/// The range of `convert.cpuMs`: one second to one hour.
const CPU_MS: (u64, u64) = (1_000, 3_600_000);
/// The range of `convert.timeoutMs`: one second to one hour.
const TIMEOUT_MS: (u64, u64) = (1_000, 3_600_000);

/// What the command line gives for the keys of [`KEYS`]: a flag that is not given is `None`, and the layers decide.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ConvertGiven {
    /// The most conversions that run at the same time, each in its own process (1 to 64, default 2).
    #[arg(long = "convert-workers", value_name = "N", value_parser = clap::value_parser!(u64).range(1..=64))]
    pub workers: Option<u64>,
    /// How long a conversion waits for a free worker, in ms (0 to 600000, default 30000). Then it fails with
    /// `server_busy`.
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
        ];
        given.into_iter().filter_map(|(is_given, key)| is_given.then_some(key)).collect()
    }
}

/// The convert service of a start: its workers are this binary with the argument `convert-worker`.
///
/// # Errors
/// The path of the running binary is not known. There is no other path to try: a worker must be this very binary.
pub(crate) fn service_of(settings: ConvertSettings) -> anyhow::Result<Convert> {
    let command = WorkerCommand::current_binary()
        .context("cannot start: the path of this program is not known, so the convert workers cannot be started")?;
    Ok(Convert::new(settings, command))
}

/// The test route `GET /_test/convert` (feature `test-support`): the settings that the one service of the app was made
/// with.
#[cfg(feature = "test-support")]
pub(crate) fn test_router(convert: std::sync::Weak<Convert>) -> axum::Router {
    axum::Router::new().route(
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
                    })
                }
                None => serde_json::json!({ "error": "the server stops" }),
            };
            async move { axum::Json(body) }
        }),
    )
}

/// The value of each key of [`KEYS`]: the flag if given, else the layers, else the default.
///
/// # Errors
/// A value out of its range or not a whole number (the message names the key and its source).
pub(crate) fn resolve(given: &ConvertGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ConvertSettings> {
    let defaults = ConvertSettings::default();
    let from = |key: &str, (min, max): (u64, u64), flag: Option<u64>, default: u64| -> anyhow::Result<u64> {
        match flag {
            Some(value) => Ok(value),
            None => Ok(whole(layers, registry, key, min, max)?.map_or(default, |(value, _)| value)),
        }
    };
    let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    let workers = from("convert.workers", WORKERS, given.workers, u64::try_from(defaults.workers).unwrap_or(u64::MAX))?;
    Ok(ConvertSettings {
        workers: usize::try_from(workers).context("the setting convert.workers does not fit this machine")?,
        wait: Duration::from_millis(from("convert.waitMs", WAIT_MS, given.wait_ms, millis(defaults.wait))?),
        memory_mb: from("convert.memoryMb", MEMORY_MB, given.memory_mb, defaults.memory_mb)?,
        cpu_ms: from("convert.cpuMs", CPU_MS, given.cpu_ms, defaults.cpu_ms)?,
        timeout: Duration::from_millis(from("convert.timeoutMs", TIMEOUT_MS, given.timeout_ms, millis(defaults.timeout))?),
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
        ];
        assert_eq!(ranges.len(), FLAGS.len());
        let parses = |flag: &str, value: u64| Cli::try_parse_from(["t", flag, &value.to_string()]).is_ok();
        for (flag, (low, high)) in ranges {
            assert!(parses(flag, low) && parses(flag, high), "{flag}: the ends of the range");
            assert!(!parses(flag, high + 1), "{flag}: above the range");
            if let Some(below) = low.checked_sub(1) {
                assert!(!parses(flag, below), "{flag}: below the range");
            }
        }
    }
}
