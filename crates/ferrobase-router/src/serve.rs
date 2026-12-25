//! `ferrobase-router serve --root <dir>` (plan 9-2): the start of the router. This part reads and checks the settings
//! and the root, takes the lock of the root, reaps leftover shards, opens the store, and serves the admin socket until
//! SIGTERM or SIGINT; then it stops each shard. The hooks of the admin ops are the [`Lifecycle`] of the orgs (ruling
//! 51). The HTTP front ([`Front`]) serves `router.http.bind`.
use std::{collections::BTreeSet, io::Write as _, path::Path, sync::Arc, time::Duration};

use ferrobase_log::{
    database::{DatabaseConfig, LogError},
    layer::Delivery,
};
use ferrobase_sync::time::{SystemTimer, Timer};
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use ferrobase_tls::acme_http::Roots;

use crate::{
    admin::{self, ADMIN_SOCKET, Admin, AdminHooks},
    builds::{BuildError, Builds},
    child::KILL_AFTER,
    dns::{DnsLookup, DnsStartError, HickoryDns},
    front::{Drained, Front},
    hostnames::Hostnames,
    idle::Idle,
    lifecycle::Lifecycle,
    lock::{LockError, RootLock},
    mail::{MAIL_DRAIN, MailFront, Spool},
    mail_domains::MailDomains,
    org_events::OrgEvents,
    packages::OrgOps,
    place::{Placement, binary_key},
    privileged::{PrivError, Privileged},
    rollout::Rollouts,
    root::{Root, RootError},
    settings::{HostSystem, RouterSettings, SettingsError},
    store::{Store, StoreError},
    supervise::{STOP_GRACE, Shards, SuperviseError},
    tls::{RouterTls, RouterTlsError, TlsHooks, serve_http01},
};

/// A start error of the router.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// `router.toml` or the uid checks.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The root directory.
    #[error(transparent)]
    Root(#[from] RootError),
    /// The lock of the root: another router runs on it.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The control store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The privileged steps: the root helper (ruling 37) or the root of `Direct` mode.
    #[error(transparent)]
    Privileged(#[from] PrivError),
    /// The start checks of the shards (the cgroup settings).
    #[error(transparent)]
    Shards(#[from] SuperviseError),
    /// The start clean-up of the builds.
    #[error(transparent)]
    Builds(#[from] BuildError),
    /// The admin socket or a signal handler.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The TLS of the front (9-3 ruling 3): the files, the ACME client or the TLS store.
    #[error(transparent)]
    Tls(#[from] RouterTlsError),
    /// The DNS resolver of the proofs of custom host names (9-3 ruling 10).
    #[error(transparent)]
    Dns(#[from] DnsStartError),
    /// The log database `<root>/control/db/logs.sqlite` (ruling 23).
    #[error("the log database: {0}")]
    Log(#[from] LogError),
    /// The subscriber of the log: another one is set already.
    #[error("the log subscriber cannot start: {0}")]
    Subscriber(#[from] tracing_subscriber::util::TryInitError),
    /// The SHA-256 of `router.ferrobaseBin` cannot be read (the shard key holds it, ruling 8).
    #[error("cannot read the SHA-256 of router.ferrobaseBin {}: {source}", .path.display())]
    Binary {
        /// The path of the binary.
        path: std::path::PathBuf,
        /// The error of the read.
        source: std::io::Error,
    },
}

/// The longest wait of the stop of the router for the requests in flight (ruling 19).
pub const STOP_DRAIN: Duration = Duration::from_secs(10);

/// The days that a line of the router's log database is kept (the default of the core, `log.keepDays`).
pub const LOG_KEEP_DAYS: u32 = 14;

/// The stop of the router (ruling 19): the front accepts no more requests and waits up to [`STOP_DRAIN`] for the ones
/// in flight; each shard gets SIGTERM (it closes its orgs with their drain), and SIGKILL after [`STOP_GRACE`]; then it
/// waits until each org that a shard held was released and its directory went back. After it no pid file of a shard
/// is left, so the next start reaps nothing (K5).
///
/// The stop has a bound on `timer`: [`STOP_GRACE`] + [`KILL_AFTER`] for the end of the shards, then [`STOP_GRACE`] for
/// the release of the orgs. A root helper that answers nothing cannot hang it. After the bound one `error` line names
/// the shards and the orgs that are left, and the stop ends. That is safe: in `Direct` mode the drop of the runtime
/// drops the task guards of the children, and they kill them (ruling 57); in `Helper` mode the helper stops the
/// children of a session when its control connection closes (ruling 40); and the next start gives each org directory
/// back ([`Lifecycle::give_back_all`]) and reaps each leftover shard.
///
/// The mail front `mail` (plan 9-3, Task 7) stops its accept with the front, and drains its connections for
/// [`MAIL_DRAIN`] at the same time as the front drains; the shards stop after both drains.
pub async fn stop(front: &Front, mail: Option<&MailFront>, shards: &Shards, placement: &Placement, timer: &dyn Timer) -> Stopped {
    front.stop();
    if let Some(mail) = mail {
        mail.stop();
    }
    let mail_drain = async {
        match mail {
            Some(mail) => Some(mail.drain(MAIL_DRAIN).await),
            None => None,
        }
    };
    let (drained, mail_drained) = tokio::join!(front.drain(STOP_DRAIN), mail_drain);
    let (mail_waited, mail_cut) = mail_drained.map_or((0, 0), |mail| (mail.waited, mail.cut));
    tracing::info!(waited = drained.waited, cut = drained.cut, mail_waited, mail_cut, "the requests in flight ended; the shards stop");
    let shards_end = timer.now_ms().saturating_add(ms(STOP_GRACE + KILL_AFTER));
    let shards_ended = tokio::select! {
        () = shards.stop_all(STOP_GRACE) => true,
        () = timer.sleep_until(shards_end) => false,
    };
    // From the end of the shards, or from the bound when they did not end: the same time on each clock.
    let orgs_end = timer.now_ms().min(shards_end).saturating_add(ms(STOP_GRACE));
    let orgs_released = tokio::select! {
        () = placement.wait_empty() => true,
        () = timer.sleep_until(orgs_end) => false,
    };
    let stopped = Stopped { drained, mail_drained, shards_left: shards.live_names(), orgs_left: placement.held() };
    if !(shards_ended && orgs_released) {
        tracing::error!(
            shards = ?stopped.shards_left,
            orgs = ?stopped.orgs_left,
            "the stop did not end in its time (the root helper does not answer?); the router ends, and the next start reaps the shards and gives the org directories back"
        );
    }
    stopped
}

/// The milliseconds of `length`.
fn ms(length: Duration) -> i64 {
    i64::try_from(length.as_millis()).unwrap_or(i64::MAX)
}

/// The end of [`stop`].
#[derive(Debug)]
pub struct Stopped {
    /// The requests in flight at the stop.
    pub drained: Drained,
    /// The mail connections at the stop, when the router has a mail front.
    pub mail_drained: Option<Drained>,
    /// The shards that did not end in their time.
    pub shards_left: BTreeSet<String>,
    /// The orgs whose release did not end in its time.
    pub orgs_left: BTreeSet<String>,
}

/// The subscriber of `serve` (ruling 23): a stderr layer with the filter of `RUST_LOG` (default `info`), and the
/// delivery layer of the log database, which [`run`] opens after the lock of the root. Call it once, before [`run`].
///
/// # Errors
///
/// [`ServeError::Subscriber`] when the process has a subscriber already.
pub fn init_log() -> Result<Delivery, ServeError> {
    use tracing_subscriber::{Layer as _, layer::SubscriberExt as _, util::SubscriberInitExt as _};
    let (delivery, parts) = Delivery::new(Arc::new(ferrobase_data::SystemClock));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let stderr = tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_ansi(false).with_filter(filter);
    tracing_subscriber::registry().with(parts).with(stderr).try_init()?;
    Ok(delivery)
}

/// Runs the router of `root` until SIGTERM or SIGINT. The order of the start (checklist 7): the lock of the root, then
/// the log database (when `log` is given), then the reap of leftover shards (in `Helper` mode the helper runs it before
/// it answers `Hello`), then the bind of the admin socket and of the front, and the first accept. After the binds it
/// writes one line to stdout:
/// `{"event":"ready","adminSocket":"<path>","httpAddress":"<address of the front>","reaped":[<pid>…]}`. At the stop
/// (ruling 19) it stops the accept of the front, waits up to [`STOP_DRAIN`] for the requests in flight, stops each
/// shard, removes the socket file, ends the log writer, and unlocks the root.
///
/// # Errors
///
/// A [`ServeError`] of the start.
pub async fn run(root: &Path, log: Option<Delivery>) -> Result<(), ServeError> {
    let settings = RouterSettings::load(root)?;
    let mode = settings.check_uids(&HostSystem)?;
    let root = Root::check(root, mode)?;
    // Before the reap and before the bind, which removes the socket of an earlier router.
    let lock = RootLock::take(&root)?;
    if let Some(delivery) = &log {
        let config = DatabaseConfig { level: tracing::level_filters::LevelFilter::INFO, keep_days: LOG_KEEP_DAYS };
        delivery.open_database(&root.path().join("control"), config)?;
    }
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    // The privileged steps (ruling 41): in `Helper` mode the start stops when the helper does not answer as root or its
    // `Hello` names another value (ruling 37).
    let privileged = Arc::new(Privileged::start(mode, &settings, Arc::clone(&timer)).await?);
    let reaped = privileged.reap().await?;
    for pid in &reaped {
        tracing::warn!(pid, "the start killed a leftover shard of an earlier router");
    }
    let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer))?;
    let store = Store::open(&root)?;
    let settings = Arc::new(settings);
    let builds = Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await?;
    // The shard key holds the hash of the binary as the router reads it at its start (ruling 8); the builds read it.
    let binary = binary_key(builds.binary_sha256()).ok_or_else(|| ServeError::Binary {
        path: settings.ferrobase_bin.clone(),
        source: std::io::Error::other("the hash is not 64 lower hex digits"),
    })?;
    let placement = Placement::new(&settings, shards.clone(), binary, Arc::clone(&timer));
    let lifecycle = Lifecycle::new(
        Arc::clone(&settings),
        store.clone(),
        placement.clone(),
        builds.clone(),
        Arc::clone(&privileged),
        shards.clone(),
        Arc::clone(&timer),
    );
    // Before any open: a crash can have left an org directory with a uid of the range (ruling 40, K6).
    let given = lifecycle.give_back_all().await?;
    tracing::info!(given, "the org directories went back to the router's uid");
    let _recovery = lifecycle.start_recovery();
    let idle = Idle::new(lifecycle.clone(), placement.clone(), shards.clone(), store.clone(), Arc::clone(&settings), Arc::clone(&timer));
    let sweep = idle.start().map_err(|error| ServeError::Io(std::io::Error::other(error)))?;
    // The public sockets are bound before the TLS service starts, so a validation of its first order finds a port that
    // listens (9-3 ruling 4); the accept starts after the start steps below.
    let http = tokio::net::TcpListener::bind(settings.http_bind).await?;
    let http_address = http.local_addr()?;
    let http01 = match settings.tls.http_bind {
        Some(address) => Some(tokio::net::TcpListener::bind(address).await?),
        None => None,
    };
    // The mail ports (9-3 rulings 17 and 22); a mail port needs TLS (the settings check it).
    let mut mail_listeners = Vec::new();
    for port in &settings.mail.ports {
        mail_listeners.push((port.clone(), tokio::net::TcpListener::bind(port.bind).await?));
    }
    // The spool of the MX ports (9-3 ruling 22): the start removes each file that a crash left (checklist 26).
    let (spool, removed) = Spool::start(root.path(), settings.mail.spool_max_mb.saturating_mul(1024 * 1024))?;
    if removed > 0 {
        tracing::warn!(removed, "the start removed spool files that an earlier router left");
    }
    let tls = RouterTls::start(&settings, &store, Arc::new(ferrobase_data::SystemClock), &Roots::System).await?.map(Arc::new);
    // The custom host names (9-3 rulings 9 to 14): the table of the front, and their checks again on the timer.
    let dns: Arc<dyn DnsLookup> = Arc::new(HickoryDns::new(settings.dns.resolver)?);
    let hostnames = Hostnames::start(store.clone(), Arc::clone(&settings), dns, Arc::clone(&timer), lifecycle.clone(), tls.clone()).await?;
    let checks = hostnames.start_checks().map_err(|error| ServeError::Io(std::io::Error::other(error)))?;
    let front = Front::with_hosts(lifecycle.clone(), Arc::clone(&settings), Arc::clone(&timer), hostnames.table());
    // The mail domains (9-3 ruling 16) share the DNS and its places with the host names.
    let mail_domains =
        MailDomains::start(store.clone(), Arc::clone(&settings), Arc::clone(&timer), lifecycle.clone(), tls.clone(), hostnames.clone())
            .await?;
    let domain_checks = mail_domains.start_checks().map_err(|error| ServeError::Io(std::io::Error::other(error)))?;
    // The mail front (9-3 rulings 17 to 21): the org of a connection comes from its TLS server name, through the tables
    // of the verified host names and mail domains.
    let mail = match &tls {
        Some(tls) if !mail_listeners.is_empty() => Some(
            MailFront::new(
                Arc::clone(&settings),
                lifecycle.clone(),
                Arc::clone(&timer),
                tls,
                hostnames.table(),
                mail_domains.table(),
                Some(spool),
            )
            .map_err(RouterTlsError::from)?,
        ),
        _ => None,
    };
    // Each open org polls its events from here on (9-3 ruling 14); the open owns the poll.
    let org_events = OrgEvents::new(Arc::clone(&timer), hostnames.clone(), mail_domains.clone());
    lifecycle.set_org_events(&org_events);
    // The snapshot of a reverted move stays 7 days (9-3 ruling 24); the resume below sweeps once too.
    let snapshots = lifecycle.start_snapshot_sweep().map_err(|error| ServeError::Io(std::io::Error::other(error)))?;
    // The close of suspend and delete, the rebuild of `org plan --now`, the create, the package operations and the
    // purge run under the org lock (rulings 20, 21 and 51).
    // The rollouts of a binary of `bin/` (9-3 ruling 30): one at a time, its steps under the org lock.
    let rollouts = Rollouts::new(store.clone(), lifecycle.clone(), Arc::clone(&privileged), Arc::clone(&settings), Arc::clone(&timer));
    let ops = OrgOps::new(lifecycle, store.clone(), builds, Arc::clone(&privileged), Arc::clone(&settings), Arc::clone(&timer));
    let hooks: Arc<dyn AdminHooks> = match &tls {
        Some(tls) => Arc::new(TlsHooks::new(Arc::new(ops.clone()), Arc::clone(tls))),
        None => Arc::new(ops.clone()),
    };
    let admin = Admin::start(store.clone(), &settings, hooks, Arc::clone(&timer))
        .await?
        .with_hostnames(hostnames.clone())
        .with_mail_domains(mail_domains.clone())
        .with_rollouts(rollouts.clone());
    for slug in admin.resume_purges() {
        // `Hostnames::start` and `MailDomains::start` removed the names and the mail domains of the org already.
        tracing::warn!(slug = %slug, "the purge of this org was cut by a restart; it goes on");
    }
    // Before the admin socket and the public port: an operation that a stop cut is restored, and a cut purge ends.
    ops.resume(admin.resume_purges()).await;
    // Checklist 24: after the cut moves and copies ended, a rollout that a stop cut goes on.
    rollouts.resume_after_start().await;
    drop(ferrobase_spawn::spawn_detached(async move { rollouts.run_until_idle().await }));
    // A purge that a stop cut releases the TLS name of its org too (9-3 ruling 4).
    if let Some(tls) = &tls {
        for slug in admin.resume_purges() {
            if let Err(error) = tls.release(&tls.org_name(slug)).await {
                tracing::error!(org = %slug, code = error.code(), "the TLS name of a purged org cannot be released");
            }
        }
    }
    // B2: a restore that fails later (for example while the root helper is lost) is tried again with no restart.
    let admin = Arc::new(admin);
    let restores = admin.start_restore_retry().map_err(|error| ServeError::Io(std::io::Error::other(error)))?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = admin::bind(&root)?;
    let socket = root.path().join(ADMIN_SOCKET);
    let ready = json!({
        "event": "ready",
        "adminSocket": socket.to_string_lossy(),
        "httpAddress": http_address.to_string(),
        "reaped": reaped,
    });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{ready}")?;
    stdout.flush()?;
    drop(stdout);
    // `router.http.tls`: the front ends TLS (9-3 rulings 7 and 8), else plain HTTP behind a proxy.
    let web = async {
        match &tls {
            Some(tls) if settings.http_tls => front.serve_tls(tls.listener(http, &settings, Arc::clone(&timer))).await,
            _ => front.serve(http).await,
        }
    };
    // Each mail port accepts until the stop of the mail front.
    let mail_tasks: Vec<_> = match &mail {
        Some(mail) => mail_listeners
            .into_iter()
            .map(|(port, listener)| {
                let mail = mail.clone();
                ferrobase_spawn::spawn(async move { mail.serve(port, listener).await })
            })
            .collect(),
        None => Vec::new(),
    };
    // `router.tls.httpBind`: only HTTP-01 answers and redirects to `https` (9-3 ruling 3).
    let http01 = async {
        match (http01, &tls) {
            (Some(listener), Some(tls)) => serve_http01(listener, tls.challenges(), Arc::clone(&settings), hostnames.table()).await,
            _ => std::future::pending().await,
        }
    };
    tokio::select! {
        () = admin::serve(listener, Arc::clone(&admin)) => {}
        () = web => {}
        () = http01 => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    tracing::info!("the router stops");
    // No park and no stop of an empty shard runs during the stop.
    drop(sweep);
    drop(snapshots);
    drop(restores);
    drop(checks);
    drop(domain_checks);
    stop(&front, mail.as_ref(), &shards, &placement, &*timer).await;
    drop(mail_tasks);
    if let Some(tls) = &tls {
        // No write of the TLS store comes after this: the log writer and the lock of the root end after it.
        tls.end().await;
    }
    // B7: a failed remove does not stop the end of the log writer and the unlock of the root.
    if let Err(error) = std::fs::remove_file(&socket) {
        tracing::error!(path = %socket.display(), error = %error, "the admin socket cannot be removed at the stop");
    }
    if let Some(delivery) = log {
        // The writer ends before the lock of the root goes.
        let _ = ferrobase_spawn::spawn_blocking(move || delivery.stop()).await;
    }
    drop(lock);
    Ok(())
}
