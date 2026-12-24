//! `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`): the change source of the dev session and the
//! file watcher that is the change source of the product, the rules of what goes to a page, the events, the frames of
//! the dev socket, the checks of a request, the site in memory, the dev sockets, the session with its loop, and the
//! command ([`dev`]).
pub mod app_ids;
pub mod ca;
pub mod change;
pub mod classify;
pub mod clients;
pub mod device;
pub mod events;
pub mod frames;
pub mod guard;
pub mod lan;
pub mod missing;
pub mod multipart;
pub mod native;
pub mod native_log;
pub mod native_sockets;
pub mod rules;
pub mod secret;
pub mod session;
pub mod site;
pub mod symbolicate;
pub mod tls;
pub mod trust;
pub mod watcher;

use std::{
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context, bail};
use tokio::sync::{
    broadcast::{self, error::RecvError},
    oneshot, watch,
};

use crate::{Settings, build_command::Interrupt};
use change::ChangeSource;
use events::Event;
use session::{BackendThreads, DevSession, RunningDatabase, SessionOptions, SessionTls};
use watcher::{WatchRoots, WatcherSource};

/// What `ferrobase dev` is made from (spec 5).
pub struct DevArgs {
    /// The app directory.
    pub app: PathBuf,
    /// The data directory.
    pub data: PathBuf,
    /// The port on `127.0.0.1` (0 is a free port).
    pub port: u16,
    /// False with `--no-fast-refresh`.
    pub fast_refresh: bool,
    /// The watcher reads the file system at an interval (`--watch-poll`).
    pub watch_poll: bool,
    /// The platforms that get a native engine (`--native`), each one time.
    pub native: Vec<ferrobase_build::Platform>,
    /// The LAN listener (`--lan` and `--device`), checked already by [`lan::parse`] and [`lan::check_ours`].
    pub lan: Option<lan::Lan>,
    /// The port of each HTTPS listener (`--tls`, `--tls-port`; 0 is a free port), or none.
    pub tls: Option<u16>,
    /// The settings of the backend.
    pub settings: Settings,
    /// `--seed`: `Some(env)` seeds at the start with the environment that `--env` names (`Some(None)`: the setting
    /// `seed.env`, else `dev`; plan 4d, ruling 21).
    pub seed: Option<Option<String>>,
}

/// Reads a file from the disk for an answer of the dev server: the only read site of the dev server for a request (a
/// public file of the site, the source lines of an error). The test hook `test_hooks::file_reads` counts each read, so
/// a test can prove that a request read no file.
///
/// # Errors
///
/// The errors of [`std::fs::read`].
pub fn read_for_request(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    #[cfg(feature = "test-support")]
    crate::test_hooks::record_read(path);
    std::fs::read(path)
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

/// The longest time that a second signal waits for the last close of the database before the process exits.
const LAST_CLOSE_LIMIT: Duration = Duration::from_secs(1);

/// The listener of `ferrobase dev` until the stop starts: then it drops the socket of the listener, so that a new
/// connection is refused (review 26: no client gets in after the sockets closed), and tells `closed`.
struct UntilStop<L> {
    inner: Option<L>,
    addr: SocketAddr,
    stop: watch::Receiver<bool>,
    closed: Option<oneshot::Sender<()>>,
}

impl<L> axum::serve::Listener for UntilStop<L>
where
    L: axum::serve::Listener<Addr = SocketAddr>,
{
    type Io = L::Io;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Some(inner) = self.inner.as_mut() else { return std::future::pending().await };
            let stop = &mut self.stop;
            let stopped = async move {
                // A sender that is gone sends no stop.
                if stop.wait_for(|stopped| *stopped).await.map(|_| ()).is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                () = stopped => {}
                accepted = inner.accept() => return accepted,
            }
            self.inner = None;
            if let Some(closed) = self.closed.take() {
                // The receiver is gone only when the stop no longer waits for it.
                let _ = closed.send(());
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.addr)
    }
}

/// A server of one listener, boxed, so that the HTTP and the HTTPS servers of a start go into one list.
type Served = std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>>;

/// The server of `router` on `inner` (a TCP or a TLS listener): it stops taking connections at the stop. The receiver
/// tells when its socket is gone.
fn serve_until_stop<L>(inner: L, addr: SocketAddr, stop: watch::Receiver<bool>, router: axum::Router) -> (Served, oneshot::Receiver<()>)
where
    L: axum::serve::Listener<Addr = SocketAddr>,
{
    let (closed, on_closed) = oneshot::channel();
    // HTTP/1.1 only: the workspace turns on `hyper/http2` for push (1e-7 ruling 2), and the guards of the server are
    // designs of HTTP/1.
    let inner = ferrobase_sync::http1_only::Http1Listener::new(inner);
    let listener = UntilStop { inner: Some(inner), addr, stop, closed: Some(closed) };
    // axum gives the peer address (`ConnectInfo<SocketAddr>`, for the guard) of a `TapIo` listener of any kind, and of
    // no other listener of ours: the tap does nothing more.
    let listener = axum::serve::ListenerExt::tap_io(listener, |_| {});
    // The guard reads the peer of each connection (spec 13 of 5e). An unread request body is read after the answer.
    let router = ferrobase_tls::linger::lingering(router);
    let serve = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>());
    (Box::pin(std::future::IntoFuture::into_future(serve)), on_closed)
}

/// Ends each task of the list when it drops, so that no listener task of `ferrobase dev` lives after the command.
struct EndAtDrop(Vec<tokio::task::AbortHandle>);

impl Drop for EndAtDrop {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// What `--tls` binds before the start: the HTTPS twin of the loopback listener, and of the LAN listener.
struct TlsStart {
    config: Arc<rustls::ServerConfig>,
    loopback: (tokio::net::TcpListener, SocketAddr),
    lan: Option<(tokio::net::TcpListener, SocketAddr)>,
    ca_pem: String,
}

/// A loopback listener, and the LAN listener on its port when there is a LAN address.
type BoundPair = ((tokio::net::TcpListener, SocketAddr), Option<(tokio::net::TcpListener, SocketAddr)>);

/// Binds 127.0.0.1 on `port` (0: a free port) and, with `lan`, that address on the same port. A bind that fails is a start
/// failure that names its address. With a port that is given, the LAN address binds first: the LAN address is the one
/// that the developer chose, so a LAN address in use is named as the failure, also when 127.0.0.1 has the port in use
/// too. With port 0 the loopback listener binds first, as the LAN listener takes the port that it got.
async fn bind_with_lan(port: u16, lan: Option<std::net::IpAddr>) -> anyhow::Result<BoundPair> {
    async fn bind(addr: SocketAddr) -> anyhow::Result<(tokio::net::TcpListener, SocketAddr)> {
        let tcp = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("cannot listen on {addr}"))?;
        let bound = tcp.local_addr().with_context(|| format!("the address of the listener on {addr}"))?;
        Ok((tcp, bound))
    }
    let loopback = SocketAddr::from(([127, 0, 0, 1], port));
    match lan {
        Some(address) if port != 0 => {
            let lan = bind(SocketAddr::new(address, port)).await?;
            Ok((bind(loopback).await?, Some(lan)))
        }
        Some(address) => {
            let loopback = bind(loopback).await?;
            let lan = bind(SocketAddr::new(address, loopback.1.port())).await?;
            Ok((loopback, Some(lan)))
        }
        None => Ok((bind(loopback).await?, None)),
    }
}

/// Loads or makes the CA of this user, makes the server certificate in memory, and binds the HTTPS listeners on
/// `port` (0: a free port; the LAN twin takes the port that the loopback twin got).
async fn start_tls(port: u16, lan: Option<&lan::Lan>) -> anyhow::Result<TlsStart> {
    let home = std::env::home_dir().context("--tls: the home directory of this user is not known")?;
    let dir = ca::ca_dir(|name| std::env::var(name).ok(), &home, cfg!(target_os = "macos"))?;
    let (ca, certificate) = tls::prepare(&dir, lan.map(|lan| lan.address), time::OffsetDateTime::now_utc())?;
    let config = tls::server_config(certificate).context("--tls: rustls refuses the server certificate")?;
    let (loopback, lan) = bind_with_lan(port, lan.map(|lan| lan.address)).await?;
    Ok(TlsStart { config, loopback, lan, ca_pem: ca.cert_pem().to_string() })
}

/// After the second signal: a last close of the database (at most [`LAST_CLOSE_LIMIT`]), then the process exits at
/// once with the code of the first signal. A stop in order that cannot end (a held write, a build that does not end)
/// then does not hold the developer (review 26).
async fn exit_at_second_signal(mut interrupt: Interrupt, database: Arc<OnceLock<RunningDatabase>>, threads: BackendThreads) {
    interrupt.second().await;
    let stopped = Stopped { signal: interrupt.received().unwrap_or("SIGINT") };
    tracing::warn!("a second signal: the server exits now, with no stop in order");
    let running = async {
        if let Some(database) = database.get() {
            database.close_within(LAST_CLOSE_LIMIT).await;
        }
    };
    // Also the database of a start that still runs (review 29): the running database is not that one yet.
    tokio::join!(running, threads.close_starting_within(LAST_CLOSE_LIMIT));
    let _ = std::io::stdout().flush();
    std::process::exit(i32::from(stopped.exit_code()));
}

/// The port that a stock React Native debug binary asks for.
const STOCK_PORT: u16 = 8081;

/// The log lines of a native session: `ferrobase dev device` sets up the running devices, and a stock binary asks on
/// 8081, so another port needs one of the three ways of spec 12 of 5e.
fn log_native_help(port: u16) {
    tracing::info!("run `ferrobase dev device --port {port}` to set up the running simulators and Android devices");
    if port != STOCK_PORT {
        tracing::info!(
            "a stock debug binary asks for port {STOCK_PORT}: start with `--port {STOCK_PORT}`, build the binary for port {port}, \
             or on iOS let `ferrobase dev device` write `RCT_jsLocation`"
        );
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
/// (so that a change during the first build is not lost), the listener binds `127.0.0.1:<port>` (with `--lan`, the LAN
/// address on the same port too: with a given port the LAN address binds first, with port 0 the loopback address binds
/// first; see `bind_with_lan`), the session starts
/// (the lock of the data directory, the backend, the first web build), the `ready` line goes to stdout, and then the
/// server and the loop of the session run.
///
/// The first signal starts the stop in order at once (review 26): during the start, the start is cancelled (what it
/// opened closes as it is dropped), and a start of the backend that runs goes on: `dev` waits for it with the lock of
/// the data directory held, and stops the backend that it gave (ruling 1 after Task 29). Later, the listener closes,
/// the running turn of the loop is cancelled, and the loop closes the dev sockets and the engine, stops the backend (the
/// sync sockets close with 1001 and the database stops), and waits for a start or a stop of a restart that the stop
/// cancelled, with the lock of the data directory held (review 27, ruling 2 after Task 29). These waits have no time
/// limit: a second signal exits at once, after a last close of the database.
///
/// # Errors
///
/// A failure at start that is no build error of the app (the signal handlers, the app directory, the watcher, a port in
/// use, a locked data directory, a backend that does not start), a server that stops, a watcher that ends, or a backend
/// that does not stop at the end of the loop.
pub async fn dev(args: DevArgs) -> anyhow::Result<Stopped> {
    let DevArgs { app, data, port, fast_refresh, watch_poll, native, lan, tls, settings, seed } = args;
    tracing::warn!("ferrobase dev is for development only: it serves the source text of the app");
    let mut interrupt = Interrupt::listen().context("cannot catch SIGINT and SIGTERM")?;
    let database = Arc::new(OnceLock::new());
    let threads = BackendThreads::default();
    ferrobase_log::spawn(exit_at_second_signal(interrupt.clone(), database.clone(), threads.clone()));
    let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
    let (watcher, watch) = WatcherSource::start(&WatchRoots::of(&app, &data)?, watch_poll)?;
    let source: Box<dyn ChangeSource> = Box::new(watcher);
    #[cfg(feature = "test-support")]
    let (source, end_hook) = crate::test_hooks::dev_end_on_stdin(source);
    // The LAN listener binds one address of the machine, never `0.0.0.0`, on the port of the loopback listener.
    let ((tcp, addr), lan_tcp) = bind_with_lan(port, lan.as_ref().map(|lan| lan.address)).await?;
    let port = addr.port();
    let url = format!("http://127.0.0.1:{port}");
    // The HTTPS twins of `--tls` (spec 14 of 5e): the CA, the server certificate in memory, and their sockets.
    let tls_start = match tls {
        Some(tls_port) => Some(start_tls(tls_port, lan.as_ref()).await?),
        None => None,
    };
    let started_native = !native.is_empty();
    let options = SessionOptions {
        app,
        data,
        fast_refresh,
        watch,
        settings,
        seed,
        port,
        threads: threads.clone(),
        native,
        lan: lan.clone(),
        #[cfg(feature = "test-support")]
        lan_port: None,
        tls: tls_start.as_ref().map(|tls| SessionTls { port: tls.loopback.1.port(), ca_pem: tls.ca_pem.clone() }),
    };
    let session = tokio::select! {
        biased;
        signal = interrupt.wait() => {
            tracing::info!(signal, "stopped during the start");
            // The start of the backend runs on with the lock held: wait for it (ruling 1 after Task 29).
            threads.end().await?;
            return Ok(Stopped { signal });
        }
        session = DevSession::start(options, source) => session?,
    };
    let _ = database.set(session.running_database());
    #[cfg(feature = "test-support")]
    for hook in end_hook.into_iter().chain(crate::test_hooks::dev_hold_write_on_stdin()) {
        // A hook whose thread has ended has no one to tell.
        let _ = hook.send(session.backend_hooks());
    }
    // The events of the loop come after `ready`: the receiver exists before the loop runs.
    let events = session.events();
    print_line(&session.ready(&url).line()).context("cannot write the ready line to stdout")?;
    tracing::info!(%url, "listening");
    if started_native {
        log_native_help(port);
    }
    if let Some(lan) = &lan {
        let devices = lan.devices.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        tracing::info!("the LAN listener {} answers only {devices}", SocketAddr::new(lan.address, port));
    }
    if let Some(tls) = &tls_start {
        tracing::info!(url = %format!("https://127.0.0.1:{}", tls.loopback.1.port()), "listening with TLS");
        // TLS review, item 1: a phone gets the CA over plain HTTP, so the user compares this value on the phone.
        if let Some(fingerprint) = ca::fingerprint_of_pem(&tls.ca_pem) {
            tracing::info!(
                "the development CA has the SHA-256 fingerprint {fingerprint}: compare it on a phone before you trust the CA there"
            );
        }
        if let Some((_, lan_addr)) = &tls.lan {
            tracing::info!("the LAN listener {lan_addr} (TLS) answers only the same devices, also a browser on them");
        }
    }
    ferrobase_log::spawn(print_events(events));
    let (stop_listener, stop) = watch::channel(false);
    let mut served: Vec<Served> = Vec::new();
    let mut closed: Vec<oneshot::Receiver<()>> = Vec::new();
    let mut add = |(serve, on_closed): (Served, oneshot::Receiver<()>)| {
        served.push(serve);
        closed.push(on_closed);
    };
    add(serve_until_stop(ferrobase_sync::server::listener(tcp), addr, stop.clone(), session.router()));
    // The LAN listener has the router of its own lists: the guard applies the devices, the LAN host and the LAN origin.
    if let (Some(lan), Some((tcp, lan_addr))) = (&lan, lan_tcp) {
        add(serve_until_stop(ferrobase_sync::server::listener(tcp), lan_addr, stop.clone(), session.router_for(lan.lists(port))));
    }
    // Each HTTPS twin has the lists of its HTTP twin with the TLS port (spec 13 of 5e); the TLS twin of the LAN listener
    // also serves a web client of a listed device (decision D4). The listener applies the peers before the handshake.
    if let Some(TlsStart { config, loopback: (tcp, tls_addr), lan: lan_tls, .. }) = tls_start {
        let lists = session.loopback_lists_on(tls_addr.port());
        let listener = tls::TlsListener::with_config(tcp, config.clone(), lists.clone());
        add(serve_until_stop(listener, tls_addr, stop.clone(), session.router_for_tls(lists)));
        if let (Some(lan), Some((tcp, lan_addr))) = (&lan, lan_tls) {
            let lists = lan.tls_lists(lan_addr.port());
            let listener = tls::TlsListener::with_config(tcp, config, lists.clone());
            add(serve_until_stop(listener, lan_addr, stop.clone(), session.router_for_tls(lists)));
        }
    }
    drop(stop);
    // G40: each listener runs in its own task, so a long turn of the loop (a synchronous step of a batch) does not stop
    // new connections. The guard aborts each listener task when the command returns, on each path out (also on an
    // error or a panic of the loop). On a normal stop, `close_listener` closed each socket before that.
    let listeners: Vec<_> = served.into_iter().map(ferrobase_log::spawn).collect();
    let _listeners_end = EndAtDrop(listeners.iter().map(tokio::task::JoinHandle::abort_handle).collect());
    let first_signal = {
        let mut interrupt = interrupt.clone();
        async move {
            interrupt.wait().await;
        }
    };
    let close_listener = async move {
        stop_listener.send_replace(true);
        // Each listener tells when its socket is gone; a listener that is gone already has nothing to close.
        for on_closed in closed {
            let _ = on_closed.await;
        }
        tracing::info!("stopping: the listeners are closed");
    };
    tokio::select! {
        (ended, _, others) = futures_util::future::select_all(listeners) => {
            // One listener ended: abort the others first, so that no listener accepts a connection while the backend
            // stops.
            for other in &others {
                other.abort();
            }
            // The loop of the session is dropped here: its drop gives the backend the orderly stop on a thread of
            // `threads`. Wait for it with the lock of the data directory held before the exit (review 30). (axum 0.8's
            // serve loop has no exit today, so only a panic of a listener task reaches this branch.)
            threads.end().await?;
            // A panic of a listener task comes here as a join error.
            ended.context("a listener task of the server failed")?.context("the server stopped")?;
            bail!("the server stopped")
        }
        ran = session.run_until(first_signal, close_listener) => {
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

#[cfg(test)]
mod tests {
    use axum::routing::get;

    use super::serve_until_stop;

    /// Serves a router with `serve_until_stop` on a plain TCP listener (which has no head guard of its own, so the
    /// check of the dev server is what the test sees) and gives the port.
    async fn dev_server() -> (u16, tokio::sync::watch::Sender<bool>) {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let router = axum::Router::new().route("/", get(|| async { "ok" }));
        let (served, _closed) = serve_until_stop(tcp, addr, stopped, router);
        ferrobase_log::spawn(served);
        (addr.port(), stop)
    }

    /// Part 1e-7, ruling 2: `reqwest` turns on `hyper/http2` for the build, and the dev server stays on HTTP/1.1.
    #[tokio::test]
    async fn the_dev_server_gives_no_http2_answer() {
        let (port, _stop) = dev_server().await;
        let url = format!("http://127.0.0.1:{port}/");
        let h2 = ferrobase_client_tls::builder().unwrap().no_proxy().http2_prior_knowledge().build().unwrap();
        let answer = h2.get(&url).send().await;
        assert!(answer.is_err(), "an HTTP/2 request with prior knowledge is not answered: {:?}", answer.map(|r| r.version()));
        // The twin: an HTTP/1.1 request to the same server is answered.
        let h1 = ferrobase_client_tls::builder().unwrap().no_proxy().http1_only().build().unwrap();
        let answer = h1.get(&url).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.version(), reqwest::Version::HTTP_11);
    }
}
