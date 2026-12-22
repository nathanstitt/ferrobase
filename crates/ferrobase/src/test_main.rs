//! The `ferrobase-test` command: `serve` as the binary `ferrobase` serves, for the client tests (plan Task 16), with a
//! clock that `POST /api/auth/_test/clock` moves. Built only with the feature `test-support`; never ship it.
//!
//! It takes only the flags that the client tests give. A `hello` takes a token; the users are made with
//! `ferrobase auth create-user` through the control socket.
use std::{io::Write as _, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "The Ferrobase server with a test clock, for the client tests only")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build, migrate and serve the app, as `ferrobase serve`, with a clock that the test route moves. Stdout holds
    /// the JSON ready line.
    Serve {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The port on 127.0.0.1 (key http.port); 0 is a free port. With no flag and no value of http.port, a free port.
        #[arg(long)]
        port: Option<u16>,
        /// The public URL of the server (`http.publicUrl`).
        #[arg(long, value_name = "URL")]
        public_url: String,
        /// A start-time setting, as `ferrobase serve --set`.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// The least time between two runs of a dirty aggregate, in ms.
        #[arg(long, value_name = "MS")]
        aggregate_interval_ms: Option<u64>,
        /// Also start the test OIDC provider of `ferrobase-auth` (plan Task 35) on a free port of 127.0.0.1. The
        /// server's provider requests reach its plain HTTP origin, and it signs its ID tokens on the server's clock.
        /// Before the ready line, stdout holds `{"event":"test_provider","issuer":...}`.
        #[arg(long)]
        test_provider: bool,
        /// The binary acts as if it lacked this Rust package (the test of `package_unavailable`); repeat it for more.
        #[arg(long = "test-without-rust-package", value_name = "NAME", hide = true)]
        test_without_rust_package: Vec<String>,
        /// A seed run of the control op `seed.run` logs `seed_run_held` after it took the lock of the run, and waits for a
        /// line on stdin.
        #[arg(long, hide = true)]
        test_hold_seed: bool,
    },
    /// Opens the app as one `Instance` (plan 9-1, Task 3), prints its ready value as one JSON line on stdout, and closes
    /// it. With `--org`, an org of a shard on the layers of `--set` and `--env-file`; else a standalone instance on
    /// `--port`, whose `--set` values are flags.
    InstanceOpen {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The name of the org: the instance is supervised.
        #[arg(long)]
        org: Option<String>,
        /// The env file of the supervisor; required with `--org`.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// A setting: of the supervisor with `--org`, else as `ferrobase serve --set`.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// The port of a standalone instance on 127.0.0.1; 0 is a free port.
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// A directory of `ferrobase build`; an org of a shard needs one.
        #[arg(long, value_name = "DIR")]
        prebuilt: Option<PathBuf>,
    },
    /// `ferrobase config`, with the registry of the test keys (`probe.secret`): the shipped binary has none of them.
    Config {
        #[command(subcommand)]
        command: ferrobase::config_command::ConfigCommand,
    },
    /// Runs the seeds of the app (plan 4d, Task 6) and prints the report as JSON on stdout. A fresh run makes a new
    /// database in `--dir`; `--in-place` opens a backend on the database of `--dir` and seeds it.
    SeedRun {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The scratch directory of a fresh run, or the data directory of an in-place run.
        #[arg(long)]
        dir: PathBuf,
        /// The name of the environment; the default is `test`.
        #[arg(long)]
        env: Option<String>,
        /// Seeds the database of `--dir`, which holds rows already.
        #[arg(long)]
        in_place: bool,
        /// The time of the system for `seed.clock = today`, in ms.
        #[arg(long, value_name = "MS")]
        test_system_now_ms: Option<i64>,
        /// The limit of a seed call, in ms.
        #[arg(long, value_name = "MS")]
        seed_limit_ms: Option<u64>,
        /// A Rust seed meets its limit when it calls `SeedContext::at_limit_for_tests`, not on a timer.
        #[arg(long)]
        test_seed_limit_on_signal: bool,
        /// The runtime memory limit of the server code, in MiB (the operator's setting).
        #[arg(long, value_name = "MB")]
        test_runtime_memory_mb: Option<usize>,
        /// No hook limit, call limit or turn limit of the run comes by real time (as `serve --test-held-limits`).
        #[arg(long)]
        test_held_limits: bool,
    },
    /// Runs the start path of the seed (plan 4d, Task 7) on a locked data directory: an empty database gets the snapshot
    /// of its environment, a database with data is left for an in-place run. Prints `{"key","made","inPlace"}` as JSON on
    /// stdout.
    SeedSnapshot {
        /// The app directory; the cache is `<app>/.ferrobase/cache`.
        #[arg(long)]
        app: PathBuf,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The name of the environment; the default is `test`.
        #[arg(long)]
        env: Option<String>,
        /// The maker logs `seed_snapshot_lock_held` and waits for a line on stdin after it took the lock.
        #[arg(long, hide = true)]
        test_hold_make: bool,
        /// The start logs `seed_snapshot_restore_held` and waits for a line on stdin after it holds the lock of the restore.
        #[arg(long, hide = true)]
        test_hold_restore: bool,
        /// The runtime memory limit of the server code, in MiB (the operator's setting).
        #[arg(long, value_name = "MB")]
        test_runtime_memory_mb: Option<usize>,
        /// No hook limit, call limit or turn limit of the make comes by real time (as `serve --test-held-limits`).
        #[arg(long)]
        test_held_limits: bool,
    },
}

/// One `--set KEY=VALUE`.
fn parse_set(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((key, value)) if !key.trim().is_empty() => Ok((key.trim().to_string(), value.to_string())),
        _ => Err("must be KEY=VALUE".to_string()),
    }
}

/// Logs go to stderr: stdout carries only the JSON ready line. The hold (`ferrobase_log::held`) is the outermost layer,
/// as in `ferrobase`: this binary serves the sync websocket too.
fn init_tracing() {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    // A global filter, as before: a per-layer filter here would keep a refusal of a question with no event after it
    // (see `AskEachTime` in main.rs) and lose the next line of that thread.
    let inner =
        tracing_subscriber::registry().with(filter).with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_ansi(false));
    let hold = ferrobase_log::held::Hold::over(&inner);
    inner.with(hold).init();
}

/// The registry of the shipped binary and the test keys: for `serve` and for `config`.
fn registry() -> anyhow::Result<ferrobase_config::Registry> {
    Ok(ferrobase::serve_settings::registry_with(ferrobase_config::test_keys())?)
}

async fn run(command: Command) -> anyhow::Result<u8> {
    let (app, data, port, public_url, set, aggregate_interval_ms, test_provider, without_rust, hold_seed) = match command {
        Command::Serve {
            app,
            data,
            port,
            public_url,
            set,
            aggregate_interval_ms,
            test_provider,
            test_without_rust_package,
            test_hold_seed,
        } => (app, data, port, public_url, set, aggregate_interval_ms, test_provider, test_without_rust_package, test_hold_seed),
        Command::InstanceOpen { app, data, org, env_file, set, port, prebuilt } => {
            return instance_open(&app, &data, org, env_file, set, port, prebuilt).await;
        }
        Command::Config { command } => {
            let outcome = ferrobase::config_command::run(command, registry()?).await?;
            print!("{}", outcome.stdout);
            eprint!("{}", outcome.stderr);
            return Ok(outcome.code);
        }
        Command::SeedRun {
            app,
            dir,
            env,
            in_place,
            test_system_now_ms,
            seed_limit_ms,
            test_seed_limit_on_signal,
            test_runtime_memory_mb,
            test_held_limits,
        } => {
            let args = ferrobase::seed_run::SeedForTests {
                app,
                dir,
                env,
                in_place,
                system_now_ms: test_system_now_ms,
                limit_ms: seed_limit_ms,
                limit_on_signal: test_seed_limit_on_signal,
                runtime_memory_mb: test_runtime_memory_mb,
                held_limits: test_held_limits,
            };
            println!("{}", ferrobase::seed_run::seed_for_tests(args).await?);
            return Ok(0);
        }
        Command::SeedSnapshot { app, data, env, test_hold_make, test_hold_restore, test_runtime_memory_mb, test_held_limits } => {
            let args = ferrobase::seed_snapshot::SnapshotForTests {
                app,
                data,
                env,
                hold_make: test_hold_make,
                hold_restore: test_hold_restore,
                runtime_memory_mb: test_runtime_memory_mb,
                held_limits: test_held_limits,
            };
            println!("{}", ferrobase::seed_snapshot::snapshot_for_tests(args).await?);
            return Ok(0);
        }
    };
    // It lives as long as the server: dropping it stops it.
    let provider = if test_provider {
        let provider = ferrobase_auth::test_provider::TestProvider::start().await;
        let line = serde_json::json!({"event": "test_provider", "issuer": provider.issuer()});
        println!("{line}");
        std::io::stdout().flush()?;
        Some(provider)
    } else {
        None
    };
    let defaults = ferrobase::SyncSettings::default();
    let sync = ferrobase::SyncSettings {
        aggregate_interval: aggregate_interval_ms.map_or(defaults.aggregate_interval, std::time::Duration::from_millis),
        ..defaults
    };
    let flags = vec![("http.publicUrl".to_string(), public_url)];
    let start = ferrobase::AuthStart { flags, set, ..Default::default() };
    // The same read as `serve`: each `--set` key is read by its group, and a key that no group knows refuses the start.
    // A `--port` flag and a `--set http.port` together are refused, as in `serve`. With no flag and no value of
    // `http.port`, the port is 0 (a free port) in place of the 8080 of `serve`: the read and its check of the TLS ports
    // see the port that this server binds.
    let given = ferrobase::serve_settings::ServeGiven { port, default_port: Some(0), ..Default::default() };
    let code = ferrobase::ServerCodeFlags::default();
    ferrobase::serve_settings::refuse_doubled(&given, &code, &start.set)?;
    let read = ferrobase::serve_settings::read(&given, code, start, (&data, &app, None), registry()?, sync)?;
    let (port, source_maps) = (read.port, read.source_maps);
    let settings =
        ferrobase::Settings { test: ferrobase::TestSeams { without_rust, hold_seed, ..ferrobase::TestSeams::default() }, ..read.settings };
    ferrobase::serve_for_tests(&app, &data, port, source_maps, settings, provider.as_ref()).await.map(|()| 0)
}

/// `instance-open`: opens one instance, prints its ready value, and closes it in order.
async fn instance_open(
    app: &std::path::Path,
    data: &std::path::Path,
    org: Option<String>,
    env_file: Option<PathBuf>,
    set: Vec<(String, String)>,
    port: u16,
    prebuilt: Option<PathBuf>,
) -> anyhow::Result<u8> {
    let backup = ferrobase::backup_settings::BackupSettings {
        target: ferrobase::backup_settings::BackupTargetChoice::Local {
            dir: ferrobase::backup_settings::BackupSettings::default_dir(data),
        },
        ..Default::default()
    };
    let (embedding, auth) = match org {
        Some(org) => {
            let Some(env_file) = env_file else { anyhow::bail!("--org needs --env-file") };
            let layers = ferrobase::shard_settings::OrgLayers::new(set.into_iter().collect(), env_file);
            // Routes of its own: the global subscriber of this binary is its stderr layer, so the delivery of the org
            // opens its log database but takes no line of the global subscriber; `instance-open` only opens and closes.
            let log_routes = ferrobase_log::LogRoutes::new(false);
            // `instance-open` has no supervisor that reads the events of the org: they go nowhere.
            let supervisor = std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor);
            // The convert service that a shard gives each org; `instance-open` converts nothing, so the defaults do.
            let worker = ferrobase::convert_settings::worker_command()?;
            let convert = std::sync::Arc::new(ferrobase_convert::service::Convert::new(Default::default(), worker));
            (ferrobase::Embedding::Supervised { org, layers, log_routes, supervisor, convert }, ferrobase::AuthStart::default())
        }
        None => (ferrobase::Embedding::Standalone { port }, ferrobase::AuthStart { set, ..Default::default() }),
    };
    let settings = ferrobase::Settings { auth, backup, ..ferrobase::Settings::default() };
    let spec = ferrobase::InstanceSpec {
        app_dir: app,
        data,
        prebuilt: prebuilt.as_deref(),
        source_maps: false,
        settings,
        auth: ferrobase::AuthServe::product(),
        engine_counts: ferrobase_js::EngineCounts::new(),
        embedding,
    };
    let ferrobase::Opened { instance, ready } = ferrobase::Instance::open(spec).await?;
    println!("{ready}");
    std::io::stdout().flush()?;
    instance.close(1001).await.map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(0)
}

fn main() -> ExitCode {
    // As in `ferrobase` (ruling 7): the convert service of this binary starts this binary again as its worker, so the
    // worker is the first step, before the arguments, the log and the runtime.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(ferrobase_convert::worker::WORKER_ARG)) {
        return ferrobase_convert::worker::run();
    }
    // As in `ferrobase`: server JS runs on UTC, so the binary execs itself with `TZ=UTC` when `TZ` is another zone.
    if let Some(code) = ferrobase::utc_zone::exec_on_utc() {
        return code;
    }
    let cli = Cli::parse();
    init_tracing();
    // At each start, whatever the log level: the test clock route lets any client move the server's clock (review of
    // Task 16).
    eprintln!("warning: ferrobase-test is a test binary: never run in production (its test route moves the server's clock)");
    let result = tokio::runtime::Runtime::new().map_err(anyhow::Error::from).and_then(|runtime| runtime.block_on(run(cli.command)));
    let _ = std::io::stdout().flush();
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
