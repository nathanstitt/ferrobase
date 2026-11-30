//! The `ferrobase` command: `build` builds an app, `serve` builds, migrates and serves it.
mod app;
mod hooks;
mod http;

use std::{io::Write, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use app::App;
use clap::{Parser, Subcommand};
use ferrobase_data::{Database, Options, User};
use ferrobase_js::HookRuntime;
use ferrobase_sync::server::Hub;

const HOOK_TIME_LIMIT: Duration = Duration::from_millis(100);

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
        Command::Build { app, out } => {
            let app = App::load(&app)?;
            // The bundle is built and loaded to check it; `serve` builds its own, so it is not written.
            build_server(&app).await?;
            build_web(&app, &out, true).await
        }
        Command::Serve { app, data, port, insecure_dev_auth } => {
            if !insecure_dev_auth {
                bail!(
                    "the thin slice has no authentication. Start with --insecure-dev-auth to accept an unverified user id from each client. Do not use it outside development."
                );
            }
            serve(&app, &data, port).await
        }
    }
}

/// Web build warnings go to stderr, one line each, and do not stop anything.
async fn build_web(app: &App, out: &std::path::Path, minify: bool) -> anyhow::Result<()> {
    let output = ferrobase_build::build_web(&app.dir, out, minify)
        .await
        .with_context(|| format!("the web build of {} failed", app.dir.display()))?;
    for warning in output.warnings {
        tracing::warn!(diagnostic = %warning.replace('\n', " "), "web build warning");
    }
    Ok(())
}

/// Takes an exclusive lock on `<data>/lock`, so that a second server cannot run on the same data
/// directory: two writers would make two change feeds of one database, and the second start would
/// clear the web files of the first. The OS drops the lock when the process ends, also on a crash.
fn lock_data_dir(data: &std::path::Path) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(data).with_context(|| format!("cannot create the data directory {}", data.display()))?;
    let path = data.join("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("the data directory {} is in use by another ferrobase server (it holds {})", data.display(), path.display())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(anyhow::Error::new(error).context(format!("cannot lock {}", path.display()))),
    }
}

/// Builds the server bundle and loads it once, so that an import, a throw at load or a wrong export
/// shape fails here. The writer thread could not report a bundle that fails to load.
async fn build_server(app: &App) -> anyhow::Result<String> {
    let bundle = ferrobase_build::build_server_bundle(&app.dir)
        .await
        .with_context(|| format!("the server code of {} failed to build", app.dir.display()))?;
    HookRuntime::new(&bundle, HOOK_TIME_LIMIT).with_context(|| format!("the server code of {} failed to load", app.dir.display()))?;
    Ok(bundle)
}

async fn serve(app_dir: &std::path::Path, data: &std::path::Path, port: u16) -> anyhow::Result<()> {
    // First, before anything reads or writes the data directory; held until the process ends.
    let _lock = lock_data_dir(data)?;
    tracing::info!(data = %data.display(), "data directory locked");
    let app = App::load(app_dir)?;
    let bundle = build_server(&app).await?;
    let web = data.join("web");
    build_web(&app, &web, false).await?;

    let hub = Hub::new();
    let (hooks, load_failure) = hooks::factory(bundle, HOOK_TIME_LIMIT);
    let options = Options { hooks, on_commit: hub.on_commit() };
    let db_dir = data.join("db");
    std::fs::create_dir_all(&db_dir).with_context(|| format!("cannot create {}", db_dir.display()))?;
    let database = Database::open(&db_dir, app.schema.clone(), options)
        .with_context(|| format!("cannot open the database in {}", db_dir.display()))?;
    // `open` returns before the writer thread runs the hooks factory; the writer answers this empty
    // batch only after the factory has run, so the failure slot is final after it.
    database.write(&User { id: String::new() }, Vec::new()).map_err(|e| anyhow::anyhow!("the database writer is not ready: {e}"))?;
    if let Some(message) = load_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        bail!("the server code of {} failed to load: {message}", app.dir.display());
    }
    tracing::info!(db = %db_dir.display(), "database open");
    for package in &app.packages {
        let migrations = package.dir.join("migrations");
        if migrations.is_dir() {
            let applied = database
                .migrate(&package.name, &migrations)
                .with_context(|| format!("the migrations of package \"{}\" failed", package.name))?;
            tracing::info!(package = %package.name, applied = applied.len(), "migrations done");
        }
    }
    database.check_tables().with_context(|| format!("the database in {} does not fit the schema", db_dir.display()))?;
    tracing::info!(collections = app.schema.collections.len(), "tables match the schema");
    let seq = database.seq().map_err(|e| anyhow::anyhow!("cannot read the sequence number: {e}"))?;
    hub.attach(Arc::new(database));

    let listener =
        tokio::net::TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
    let url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    tracing::info!(%url, "listening");
    let ready = serde_json::json!({"event": "ready", "url": url, "seq": seq});
    println!("{ready}");
    std::io::stdout().flush()?;
    axum::serve(listener, http::app_router(hub, web)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The native parts (SQLite with the preupdate hook, QuickJS, Rolldown) must build and run on each target.
    #[test]
    fn native_dependencies_work() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let options: Vec<String> =
            db.prepare("PRAGMA compile_options").unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert!(options.iter().any(|o| o == "ENABLE_PREUPDATE_HOOK"), "SQLite has no preupdate hook: {options:?}");

        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let sum: i32 = context.with(|ctx| ctx.eval("1 + 2").unwrap());
        assert_eq!(sum, 3);

        // Rolldown: the type must link; a build runs in Task 8.
        let _ = rolldown::BundlerOptions::default();
    }
}
