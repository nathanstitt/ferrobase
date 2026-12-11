//! `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`): the change source of the dev session and the
//! file watcher that is the change source of the product, the rules of what goes to a page, the events, the frames of
//! the dev socket, the checks of a request, the site in memory, the dev sockets, the session with its loop, and the
//! command ([`dev`]).
pub mod change;
pub mod classify;
pub mod clients;
pub mod events;
pub mod frames;
pub mod guard;
pub mod rules;
pub mod session;
pub mod site;
pub mod watcher;

use std::{io::Write, path::PathBuf};

use anyhow::{Context, bail};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::{Settings, dev_users::DevUser};
#[cfg(not(feature = "test-support"))]
use change::ChangeSource;
use events::Event;
use session::{DevSession, SessionOptions};
use watcher::{WatchRoots, WatcherSource};

/// What `ferrobase dev` is made from (spec 5).
pub struct DevArgs {
    /// The app directory.
    pub app: PathBuf,
    /// The data directory.
    pub data: PathBuf,
    /// The port on `127.0.0.1` (0 is a free port).
    pub port: u16,
    /// The users that `--dev-user` adds.
    pub dev_users: Vec<DevUser>,
    /// False with `--no-fast-refresh`. Stage 1 has no Fast Refresh: [`dev`] does not read it.
    pub fast_refresh: bool,
    /// The watcher reads the file system at an interval (`--watch-poll`).
    pub watch_poll: bool,
    /// The settings of the backend.
    pub settings: Settings,
}

/// Writes `line` to stdout and flushes it.
fn print_line(line: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(line.as_bytes())?;
    stdout.flush()
}

/// Prints each event of `events` as one JSON line on stdout, until the session ends. A receiver that falls behind loses
/// the oldest events: it prints the events that it still has and logs one warning for each loss.
async fn print_events(mut events: broadcast::Receiver<Event>) {
    loop {
        match events.recv().await {
            Ok(event) => {
                if let Err(error) = print_line(&event.line()) {
                    tracing::warn!(%error, "the events are not printed: stdout cannot be written");
                    return;
                }
            }
            Err(RecvError::Lagged(missed)) => tracing::warn!(missed, "the event lines fell behind: some events are not printed"),
            Err(RecvError::Closed) => return,
        }
    }
}

/// Runs the dev server until the process ends. Prints each event as one JSON line on stdout.
///
/// The order: the file watcher starts (so that a change during the first build is not lost), the listener binds
/// `127.0.0.1:<port>`, the session starts (the lock of the data directory, the backend, the first web build), the
/// `ready` line goes to stdout, and then the server and the loop of the session run.
///
/// # Errors
///
/// A failure at start that is no build error of the app (the app directory, the watcher, a port in use, a locked data
/// directory, a backend that does not start), a server that stops, a watcher that ends, or a backend that does not stop
/// at the end of the loop.
pub async fn dev(args: DevArgs) -> anyhow::Result<()> {
    let DevArgs { app, data, port, dev_users, fast_refresh: _, watch_poll, settings } = args;
    tracing::warn!("ferrobase dev is for development only: it serves source text and accepts an unverified user id");
    let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
    let watcher = WatcherSource::start(&WatchRoots::of(&app, &data)?, watch_poll)?;
    #[cfg(feature = "test-support")]
    let (source, end_hook) = crate::test_hooks::dev_end_on_stdin(Box::new(watcher));
    #[cfg(not(feature = "test-support"))]
    let source: Box<dyn ChangeSource> = Box::new(watcher);
    let tcp = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
    let port = tcp.local_addr().context("the address of the listener")?.port();
    let url = format!("http://127.0.0.1:{port}");
    // Stage 1: the session prepares no Fast Refresh, whatever `--no-fast-refresh` says (Task 30 gives the flag's value).
    let options = SessionOptions { app, data, dev_users, fast_refresh: false, settings, port };
    let session = DevSession::start(options, source).await?;
    #[cfg(feature = "test-support")]
    if let Some(end_hook) = end_hook {
        // A hook whose thread has ended has no one to tell.
        let _ = end_hook.send(session.backend_hooks());
    }
    // The events of the loop come after `ready`: the receiver exists before the loop runs.
    let events = session.events();
    print_line(&session.ready(&url).line()).context("cannot write the ready line to stdout")?;
    tracing::info!(%url, "listening");
    tokio::spawn(print_events(events));
    let router = session.router();
    tokio::select! {
        served = axum::serve(ferrobase_sync::server::listener(tcp), router) => {
            served.context("the server stopped")?;
            bail!("the server stopped")
        }
        ran = session.run() => {
            ran?;
            bail!("the file watcher stopped: start ferrobase dev again")
        }
    }
}
