//! The `ferrobase` command: `build` builds an app, `serve` builds, migrates and serves it.
use std::path::PathBuf;

use anyhow::bail;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "The Ferrobase server framework")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build the web app into a directory, and build and check the server code.
    Build {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build, migrate and serve the app.
    Serve {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        data: PathBuf,
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Accept an unverified user id from each client.
        #[arg(long)]
        insecure_dev_auth: bool,
    },
}

/// Logs go to stderr: stdout carries only the JSON ready line of `serve`. `RUST_LOG` sets the
/// filter (for example `RUST_LOG=debug`); the default is `info`, with Rolldown's
/// own spans at `warn`. A span's fields (a build's duration,
/// a write's result) show on the line that closes it.
fn init_tracing() {
    use std::io::IsTerminal;
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,rolldown=warn"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(filter)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .init();
}

fn main() {
    let cli = Cli::parse();
    init_tracing();
    let result = tokio::runtime::Runtime::new().map_err(Into::into).and_then(|runtime| runtime.block_on(run(cli.command)));
    if let Err(error) = result {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

async fn run(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Build { app, out } => ferrobase::build(&app, &out).await,
        Command::Serve { app, data, port, insecure_dev_auth } => {
            if !insecure_dev_auth {
                bail!(
                    "the thin slice has no authentication. Start with --insecure-dev-auth to accept an unverified user id from each client. Do not use it outside development."
                );
            }
            ferrobase::serve(&app, &data, port).await
        }
    }
}
