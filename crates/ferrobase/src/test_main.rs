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
        /// The port on 127.0.0.1; 0 is a free port.
        #[arg(long, default_value_t = 0)]
        port: u16,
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
    },
}

/// One `--set KEY=VALUE`.
fn parse_set(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((key, value)) if !key.trim().is_empty() => Ok((key.trim().to_string(), value.to_string())),
        _ => Err("must be KEY=VALUE".to_string()),
    }
}

/// Logs go to stderr: stdout carries only the JSON ready line.
fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_ansi(false).with_env_filter(filter).init();
}

async fn run(command: Command) -> anyhow::Result<()> {
    let Command::Serve { app, data, port, public_url, set, aggregate_interval_ms, test_provider } = command;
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
    let mut flags = vec![("http.publicUrl".to_string(), public_url)];
    flags.extend(set);
    let settings = ferrobase::Settings {
        retention: ferrobase::Retention::default(),
        sync,
        auth: ferrobase::AuthStart { flags, env_file: None },
        allow_acl: false,
        ..ferrobase::Settings::default()
    };
    ferrobase::serve_for_tests(&app, &data, port, settings, provider.as_ref()).await
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing();
    // At each start, whatever the log level: the test clock route lets any client move the server's clock (review of
    // Task 16).
    eprintln!("warning: ferrobase-test is a test binary: never run in production (its test route moves the server's clock)");
    let result = tokio::runtime::Runtime::new().map_err(anyhow::Error::from).and_then(|runtime| runtime.block_on(run(cli.command)));
    let _ = std::io::stdout().flush();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
