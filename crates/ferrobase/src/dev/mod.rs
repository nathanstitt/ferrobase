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

use std::{io::Write, path::PathBuf, pin::Pin};

use anyhow::{Context, bail};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::{Settings, build_command::Interrupt, dev_users::DevUser};
use change::{ChangeSource, Waiting};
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

/// How `ferrobase dev` stopped in order: a signal came (SIGINT or SIGTERM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    /// The name of the signal.
    pub signal: &'static str,
}

impl Stopped {
    /// The exit code: 128 and the number of the signal, as a shell gives for a process that the signal ended (130 for
    /// SIGINT, 143 for SIGTERM). Never 0 (spec 5).
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        if self.signal == "SIGINT" { 130 } else { 143 }
    }
}

/// The change source of the product until SIGINT or SIGTERM: then it ends, so that the loop of the session ends and
/// stops in order (the sockets close, the backend and its database stop).
struct UntilSignal {
    inner: Box<dyn ChangeSource>,
    interrupt: Interrupt,
}

impl ChangeSource for UntilSignal {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>> {
        Box::pin(async move {
            if self.interrupt.received().is_some() {
                return None;
            }
            // Either future can be dropped with no loss: the inner source is cancel-safe (review of Task 23).
            tokio::select! {
                biased;
                _ = self.interrupt.wait() => None,
                waiting = self.inner.next() => waiting,
            }
        })
    }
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

/// Runs the dev server until SIGINT or SIGTERM. Prints each event as one JSON line on stdout.
///
/// The order: SIGINT and SIGTERM are caught (from here on a signal stops the server in order), the file watcher starts
/// (so that a change during the first build is not lost), the listener binds `127.0.0.1:<port>`, the session starts
/// (the lock of the data directory, the backend, the first web build), the `ready` line goes to stdout, and then the
/// server and the loop of the session run. A signal ends the change source: the loop ends its batch, closes the dev
/// sockets and the engine, and stops the backend (the sync sockets close and the database stops).
///
/// # Errors
///
/// A failure at start that is no build error of the app (the signal handlers, the app directory, the watcher, a port in
/// use, a locked data directory, a backend that does not start), a server that stops, a watcher that ends, or a backend
/// that does not stop at the end of the loop.
pub async fn dev(args: DevArgs) -> anyhow::Result<Stopped> {
    let DevArgs { app, data, port, dev_users, fast_refresh: _, watch_poll, settings } = args;
    tracing::warn!("ferrobase dev is for development only: it serves source text and accepts an unverified user id");
    let interrupt = Interrupt::listen().context("cannot catch SIGINT and SIGTERM")?;
    let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
    let watcher = WatcherSource::start(&WatchRoots::of(&app, &data)?, watch_poll)?;
    let source: Box<dyn ChangeSource> = Box::new(UntilSignal { inner: Box::new(watcher), interrupt: interrupt.clone() });
    #[cfg(feature = "test-support")]
    let (source, end_hook) = crate::test_hooks::dev_end_on_stdin(source);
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
            match interrupt.received() {
                Some(signal) => {
                    tracing::info!(signal, "stopped");
                    Ok(Stopped { signal })
                }
                None => bail!("the file watcher stopped: start ferrobase dev again"),
            }
        }
    }
}
