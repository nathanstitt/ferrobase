//! One app as a value (plan 9-1, Task 1): [`Instance::open`] is the start of one app (its database, hub, pool,
//! services and router), and [`Instance::close`] is its stop in order. `serve` is an instance with a port
//! ([`Embedding::Standalone`]). A shard holds many instances that bind no socket ([`Embedding::Supervised`]): it gives
//! each request to the router of its instance. `test-server` binds its port itself and opens each instance under it
//! ([`Embedding::Bound`]).

use std::{collections::BTreeSet, future::Future, path::Path, sync::Arc};

use ferrobase_auth::{Auth, http::HttpState};
use ferrobase_data::Database;
use ferrobase_js::{Cron, EngineCounts, Jobs};
use ferrobase_sync::server::{CLOSE_SERVICE_RESTART, Hub};
use tracing::Instrument as _;

use crate::{
    AuthServe, Settings, StartParts, StartRefusal, Started, backend,
    backend::StopError,
    backup_service, data_http, file_settings, files_http, help_values, http, live, log_service, mail_service, operation, push_http,
    push_service, reload, routes_http, rust_runtime, test_server, tls_http, tls_service,
    upgrades::{attempt::AttemptContext, ops::OperationsOps},
};
use live::Live;

/// How an instance meets the world: a standalone `serve` binds its port and TLS; a supervised instance binds nothing.
pub enum Embedding {
    /// `serve`: the HTTP listener on 127.0.0.1 and this port (0 for a free one), the TLS service of `tls.mode`, the
    /// listeners of `listeners.bind`, the reload on SIGHUP, the setup token on stderr.
    Standalone {
        /// The port on 127.0.0.1.
        port: u16,
    },
    /// `test-server` (plan test-e2e, ruling 1a): `Standalone` in all but the HTTP listener. The caller has bound
    /// 127.0.0.1 and this port, and serves it with [`Instance::router`]: the open binds no HTTP socket and gives no
    /// listeners to serve, so a new instance can open under the same listener. TLS is refused: its listeners would have
    /// no server.
    Bound {
        /// The port on 127.0.0.1 that the caller has bound.
        port: u16,
    },
    /// One org of a shard: no TCP socket, no TLS service, no SIGHUP, no ready line and no setup token. The control socket
    /// stays, for the data directory. The settings come from `layers` and the files of the org, never from the flags or
    /// the environment of the process; a key of the shard in a file of the org refuses the open (`shard_level_key`).
    Supervised {
        /// The name of the org.
        org: String,
        /// The settings and the env file that the supervisor gives (plan 9-1, ruling 7).
        layers: crate::shard_settings::OrgLayers,
        /// The routing layer of the process (plan 9-1, ruling 16), whose dispatch is the global subscriber of the shard.
        /// The instance registers its own delivery for its `org` span there.
        log_routes: ferrobase_log::LogRoutes,
        /// The supervisor of the org (plan 9-1, ruling 22): the events of its packages go there.
        supervisor: Arc<dyn ferrobase_packages::Supervisor>,
        /// The one convert service of the shard: the org converts with it in the place of a service of its own, so the
        /// places of `convert.workers` are for all orgs of the process together. A call of the org runs in its `org`
        /// span, so its lines go to the org.
        convert: Arc<ferrobase_convert::service::Convert>,
    },
}

/// What [`Instance::open`] opens: the app, the data directory, the settings, and how the instance meets the world.
pub struct InstanceSpec<'a> {
    /// The app directory.
    pub app_dir: &'a Path,
    /// The data directory. The open holds its lock until the close.
    pub data: &'a Path,
    /// A directory of `ferrobase build` to serve in place of a build.
    pub prebuilt: Option<&'a Path>,
    /// Whether the web build has source maps that are served.
    pub source_maps: bool,
    /// The settings with a default. With `Supervised`, each section of keys is resolved from the layers of the org in the
    /// place of the value here; the parts that are not keys stay (`shard_settings::org_start`).
    pub settings: Settings,
    /// The parts of auth that differ between the binaries.
    pub auth: AuthServe,
    /// The engine counts of this start (ruling 6 of plan 9-0): each pool of the instance counts there, and
    /// [`Instance::kept_full`] resolves when they pass their bound.
    pub engine_counts: Arc<EngineCounts>,
    /// How the instance meets the world.
    pub embedding: Embedding,
}

/// What [`Instance::open`] gives: the instance and its ready value.
pub struct Opened {
    /// The open instance. Close it with [`Instance::close`].
    pub instance: Instance,
    /// The ready value: `{"event":"ready","seq":...,"buildId":...}`, and with `Standalone` the `url` of the listener and
    /// the `tls` ports when TLS is on; `updates` and `listeners` when present; `seed` (`day`, `startMs`,
    /// `utcOffsetMinutes`) when the start seeded.
    pub ready: serde_json::Value,
}

/// The parts of a standalone instance that `serve_until` uses: its listeners and the reload on SIGHUP.
pub(crate) struct Serving {
    /// The loopback listener first, then the TLS listener and the listeners of `tls.httpPort`.
    pub(crate) servers: Vec<tls_service::Serving>,
}

/// One app: database, hub, pool, services and its router. Dropping it without `close` is a defect (a debug assertion).
pub struct Instance {
    /// Fires the debug assertion of a drop without `close`. First, so that it runs before the other fields drop.
    must_close: MustClose,
    /// Closes the database in order when a panic unwinds the instance.
    _close_on_panic: CloseOnPanic,
    /// The full app router.
    router: axum::Router,
    /// The thumbnail work of the file routes, for a test.
    #[cfg(feature = "test-support")]
    thumb_work: Arc<crate::thumbs_http::ThumbWork>,
    /// The engine counts of the start.
    engine_counts: Arc<EngineCounts>,
    /// The listeners of a standalone instance, until `serve_until` takes them.
    serving: Option<Serving>,
    /// The TLS service (the SIGHUP reload of its files) and the end of its tasks, when `tls.mode` is on.
    tls_handle: Option<Arc<ferrobase_tls::service::Tls>>,
    tls_guard: Option<ferrobase_tls::service::TlsGuard>,
    /// The reload on SIGHUP (spec 7.6).
    reloader: Arc<reload::Reloader>,
    /// The hourly trim of the files. Ended at the close, before the database closes.
    trim: files_http::TrimGuard,
    /// The hourly retention trim of the audit log. Dropped at the close, before the database closes.
    audit_trim: crate::audit_trim::AuditTrim,
    /// The auth service: the mail queue of auth closes at the stop.
    mail: Arc<Auth>,
    /// The automatic upgrades of `serve`; `None` where none run. It ends at the close, before the package operations.
    scheduler: Option<crate::upgrades::Scheduler>,
    operations: Option<Arc<operation::live::Operations>>,
    backup: Option<backup_service::BackupGuard>,
    control: backend::Control,
    hub: Arc<Hub>,
    rust: Arc<rust_runtime::RustRunning>,
    /// The JS listeners (plan 3c-2): they stop after the sync sockets and before the Rust packages.
    js_listeners: crate::listener_service::JsListeners,
    mailer: Arc<mail_service::MailService>,
    push: Arc<push_service::PushService>,
    /// The convert service of the instance (with `Supervised`, a clone of the one of the shard), kept for the stop.
    convert: Arc<ferrobase_convert::service::Convert>,
    files: Arc<ferrobase_data::files::Files>,
    cron: Option<Arc<Cron>>,
    jobs: Arc<Jobs>,
    /// The after runner (ruling 8 of g88).
    after: Arc<Jobs>,
    /// The cell of the changes of `users`: the close waits for its worker before the database closes.
    user_changes: Arc<ferrobase_auth::UserChanges>,
    database: Arc<Database>,
    live: Arc<live::Live>,
    /// Stops the Yjs writer when the instance ends.
    writer: crate::backend::WriterStop,
    /// The log delivery. Before `lock`, so that it drops (and stops) before the lock is released.
    log: Option<log_service::LogGuard>,
    /// The `org` span of a supervised instance (plan 9-1, ruling 16); `Span::none()` for `serve`.
    span: tracing::Span,
    /// The log of a supervised instance: the registration of its delivery for its span. The close drops it last, after
    /// the log stops.
    org_log: Option<ferrobase_log::OrgDispatch>,
    /// The lock of the data directory. Last, so that it drops last.
    lock: crate::DataDirLock,
}

/// The read-only mode of an instance, apart from the instance (plan 9-1, Task 6). It does not keep the database open:
/// after the close of the instance, each call fails with `WriterError::Stopped`.
#[derive(Clone)]
pub struct ReadOnlyHandle {
    database: std::sync::Weak<Database>,
    /// The `org` span of the instance, for the lines of the enter and the leave.
    span: tracing::Span,
}

impl ReadOnlyHandle {
    /// The mode, while the database is open.
    #[must_use]
    pub fn read_only(&self) -> Option<ferrobase_data::ReadOnly> {
        self.database.upgrade().map(|database| database.read_only())
    }

    /// Turns the mode on as [`Instance::enter_read_only`], with `limit` as the end of the time of the hooks and
    /// `past_limit` as what happens after it (`Database::enter_read_only_within`).
    ///
    /// # Errors
    ///
    /// `Stopped` for a closed database or a writer that stopped; `HooksLimit` when the hooks did not end before `limit`
    /// with `PastLimit::Fail` (the mode is then as it was before the enter); `Seq`.
    pub async fn enter_within(
        &self,
        limit: ferrobase_data::read_only::BoxFuture<'static, ()>,
        past_limit: ferrobase_data::read_only::PastLimit,
    ) -> Result<u64, ferrobase_data::WriterError> {
        let Some(database) = self.database.upgrade() else { return Err(ferrobase_data::WriterError::Stopped) };
        database.enter_read_only_within(limit, past_limit).instrument(self.span.clone()).await
    }

    /// Turns the mode off, as [`Instance::leave_read_only`]. Does nothing after the close.
    pub fn leave(&self) {
        if let Some(database) = self.database.upgrade() {
            self.span.in_scope(|| database.leave_read_only());
        }
    }
}

/// The debug assertion of an [`Instance`] that drops without [`Instance::close`] (or the drop of `serve_until` at an exit
/// that has no stop in order, `Instance::drop_unclosed`). A drop during a panic is not a defect of the caller.
struct MustClose {
    /// True after `close` or `drop_unclosed`.
    closed: bool,
}

impl Drop for MustClose {
    fn drop(&mut self) {
        debug_assert!(self.closed || std::thread::panicking(), "an Instance dropped without close");
    }
}

/// Closes the database in order when a panic unwinds `serve` after its start. Without it, the close waits for the
/// drop of the last holder of the database, which can be a task of the runtime (the job runner, a connection), and
/// `main` gives the runtime 200 ms to end after a panic: a close that waits for the disk longer left the mark of an
/// open database (`a_panic_at_the_stop_ends_the_process_with_a_failure_status`, a run on a loaded machine). Here the
/// close runs on the thread of the panic, before the runtime ends. It runs outside the `org` span of a supervised
/// instance, so its lines go to the log of the process.
struct CloseOnPanic(Arc<Database>);

impl Drop for CloseOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // A failed close leaves the mark of an open database, and the next start replaces the database id: safe,
            // and there is no caller to tell during a panic.
            let _ = self.0.close();
        }
    }
}

impl Instance {
    /// Opens one app: the start of `serve` (the lock of the data directory, the build, the database and its migrations,
    /// the pool, the services, the Rust packages, the control socket), then its router. With `Standalone`, also the TLS
    /// service, the listeners of `listeners.bind`, the HTTP listener, and the setup token on stderr.
    ///
    /// A supervised instance holds a root span `org` (field `org = <name>`, plan 9-1, ruling 16), and registers its own
    /// delivery for that span in the routing layer of the process (`log_routes` of the embedding): its log database and
    /// its Sentry client from its env file. Its open, each request to its router, its read-only mode,
    /// `writer_end` and its close run in the span, and the tasks and threads that they start with the helpers of
    /// `ferrobase_log` keep it, so the routing layer gives their lines to the org.
    ///
    /// # Errors
    ///
    /// As `serve`; `data_dir_locked` for a data directory that another instance or process holds; with `Supervised`,
    /// `prebuilt_required` with no `prebuilt`, `shard_level_key` for a key of the shard in a file of the org,
    /// `private_target` for an egress target of an org file on a loopback or private host, `invalid_config` for
    /// `tls.mode` on or a bind in `listeners.bind` that the supervisor gives, `listener_in_shard` for an active Rust
    /// package that does not take each listener that it declares as a bound listener or a JS listener of the bundle,
    /// and a refusal of the test server.
    pub async fn open(spec: InstanceSpec<'_>) -> anyhow::Result<Opened> {
        match &spec.embedding {
            Embedding::Supervised { org, log_routes, .. } => {
                let org_log = log_routes.org(org);
                let span = org_log.span.clone();
                Instance::open_in(spec, Some(org_log)).instrument(span).await
            }
            Embedding::Standalone { .. } | Embedding::Bound { .. } => Instance::open_in(spec, None).await,
        }
    }

    /// The open of `spec`; `org_log` is the log of a supervised instance, whose span the caller has entered.
    async fn open_in(spec: InstanceSpec<'_>, org_log: Option<ferrobase_log::OrgDispatch>) -> anyhow::Result<Opened> {
        let InstanceSpec { app_dir, data, prebuilt, source_maps, settings, auth, engine_counts, embedding } = spec;
        let listen = match &embedding {
            Embedding::Standalone { port } => crate::Listen::Bind(*port),
            Embedding::Bound { port } => {
                if settings.tls.on() {
                    let message = "a bound instance serves plain HTTP on the listener of its caller, and starts no TLS service";
                    return Err(StartRefusal::new("invalid_config", message).into());
                }
                crate::Listen::Bound(*port)
            }
            Embedding::Supervised { .. } => crate::Listen::None,
        };
        let port = listen.port();
        if port.is_none() && settings.harness.is_some() {
            return Err(StartRefusal::new("invalid_config", "the test server listens on a port; a supervised instance has none").into());
        }
        // A shard never builds (plan 9-1, ruling 2b): a build of an org would read the environment of the shard process
        // (its `FERROBASE_PUBLIC_*` values) into the bundle of the org.
        if port.is_none() && prebuilt.is_none() {
            let message = "an org of a shard opens a directory of `ferrobase build`; give its prebuilt directory";
            return Err(StartRefusal::new("prebuilt_required", message).into());
        }
        let prebuilt_native = crate::ota::prebuilt_platforms(&settings.native.prebuilt);
        if let Some(platform) =
            settings.native.platforms.iter().find(|platform| !prebuilt_native.contains(platform)).filter(|_| port.is_none())
        {
            let message = format!("an org of a shard builds no native bundle; give a prebuilt native directory of {platform}");
            return Err(StartRefusal::new("prebuilt_required", message).into());
        }
        // An org of a shard reads its own layers, before the lock and before the database opens (plan 9-1, ruling 7).
        let (settings, held) = match &embedding {
            Embedding::Standalone { .. } | Embedding::Bound { .. } => (settings, None),
            Embedding::Supervised { layers, .. } => {
                let org = crate::shard_settings::org_start(layers, data, app_dir, prebuilt, settings)?;
                let mut settings = org.settings;
                // The start opens the log database of the org and binds its Sentry client on this delivery.
                settings.delivery = org_log.as_ref().map(|org_log| org_log.delivery.clone());
                (settings, Some(org.held))
            }
        };
        let span = org_log.as_ref().map_or_else(tracing::Span::none, |org_log| org_log.span.clone());
        let harness = settings.harness.clone();
        let (harness_control_on, from_prebuilt) = (harness.is_some(), prebuilt.is_some());
        let route_settings = settings.server_code.routes();
        let file_settings = settings.files.clone();
        // `serve` does not reload its settings: SIGHUP builds the app again and nothing else, so the topic of the start is
        // the current one for the life of the process.
        let apns_topic = settings.push.apns_topic().map(str::to_owned);
        let tls_settings = settings.tls.clone();
        // The live `upgrades.*`: a write of the operator sets them, with the order of the write.
        let upgrades = Arc::new(tokio::sync::watch::Sender::new((0, settings.upgrades.clone())));
        let supervised = matches!(embedding, Embedding::Supervised { .. });
        let AuthServe { timer: auth_timer, api, opened } = auth;
        #[cfg(feature = "test-support")]
        let (kill_writer, hold_job_ends, hold_after_guards) =
            (settings.test.kill_writer, settings.test.hold_job_ends, settings.test.hold_after_guards);
        let (supervisor, shard_convert) = match &embedding {
            Embedding::Standalone { .. } | Embedding::Bound { .. } => (None, None),
            Embedding::Supervised { supervisor, convert, .. } => (Some(Arc::clone(supervisor)), Some(Arc::clone(convert))),
        };
        // The audit trim waits on the timer of auth, as the trim of auth does; it reads the time of the database.
        let (audit_timer, audit_settings) = (auth_timer.clone(), settings.audit);
        let parts = StartParts { auth_timer, counts: engine_counts.clone(), held, supervisor, convert: shard_convert };
        let Started {
            lock,
            log,
            database,
            hub,
            site,
            listener,
            seq,
            build_id,
            live,
            operations,
            jobs,
            after,
            cron,
            reloader,
            ota,
            updates,
            seed,
            auth,
            files,
            thumbs,
            mailer,
            push,
            convert,
            convert_background,
            backup,
            control,
            tls,
            rust,
            listeners,
            js_listeners,
            calls,
            config,
            user_changes,
            writer,
        } = crate::start(app_dir, data, listen, source_maps, prebuilt, settings, parts).await?;
        let listener_port = match &embedding {
            Embedding::Standalone { .. } | Embedding::Supervised { .. } => {
                listener.as_ref().map(tokio::net::TcpListener::local_addr).transpose()?.map(|address| address.port())
            }
            Embedding::Bound { port } => Some(*port),
        };
        // `ferrobase test-server` listens on a free port: the URLs of its files name the address of the listener (which is
        // also its public URL, plan test-e2e ruling 6a), so that a client of the test server can fetch them.
        if let (Some(_), Some(port)) = (&harness, listener_port) {
            files.bind_origin(format!("http://127.0.0.1:{port}"));
        }
        opened(&auth);
        // While no superuser exists: the setup token of this start (1c spec 16.2), on stderr directly and never through
        // the logger, so it is not in Sentry or in the log database. A supervised instance has none (`Auth::supervise`).
        // `ferrobase test-server` takes the bare token in place of the line, for its ready line on stdout and its reset
        // answer (plan test-e2e, ruling 5): the token of a database that it made and removes.
        let setup_token = match &harness {
            Some(_) => auth.take_setup_token(),
            None => {
                if let Some(line) = auth.setup_token_line().map_err(|error| anyhow::anyhow!(error.message))? {
                    eprintln!("{line}");
                }
                None
            }
        };
        // The rule of plain HTTP of each route that reads or gives a session: loopback, a trusted proxy (which ends TLS in
        // front of the server) or TLS. One value for `/api/auth`, the routes, the files and the sync socket.
        let plain_http = http::serve_plain_http(&auth);
        // The clock of the database: the system clock, or the shifted clock of `ferrobase test-server`.
        let files_clock: Arc<dyn ferrobase_data::Clock> = match &harness {
            Some(harness) => harness.clock.clone(),
            None => Arc::new(ferrobase_data::SystemClock),
        };
        // The notifier of the runs is one value of the instance.
        let run_board = crate::operator_http::RunBoard::new();
        let attempts = AttemptContext {
            database: database.clone(),
            auth: auth.clone(),
            board: run_board.clone(),
            clock: files_clock.clone(),
            result_job: upgrades.borrow().1.result_job.clone(),
            installed: installed_packages(&live),
        };
        // The automatic upgrades that a stop cut end first: the marking of the other runs would else give their run the
        // end of the package operation, with no report (lane D, ruling 22).
        let marking = attempts.clone();
        ferrobase_log::spawn_blocking(move || crate::upgrades::attempt::mark_at_start(&marking)).await??;
        // The runs of operator functions that a stop left active end now, after the start marked the package operations
        // and before a route serves (plan G16 PR 2, ruling 15).
        let marking = database.clone();
        ferrobase_log::spawn_blocking(move || crate::operator_http::mark_at_start(&marking)).await??;
        // Only `serve` of an app source runs automatic upgrades (lane D). A later failure of the open drops the
        // scheduler, which aborts it.
        let not_here = match &embedding {
            Embedding::Supervised { .. } => Some("an org of a shard"),
            Embedding::Bound { .. } => Some("an instance in the process of its caller"),
            Embedding::Standalone { .. } if harness_control_on => Some("test-server"),
            Embedding::Standalone { .. } if from_prebuilt => Some("serve --prebuilt"),
            Embedding::Standalone { .. } => None,
        };
        let (scheduler, no_scheduler) = match (&operations, not_here) {
            (Some(operations), None) => {
                let ops = Arc::new(OperationsOps::new(operations.clone(), database.clone()));
                (Some(crate::upgrades::start(attempts, ops, upgrades.subscribe())), None)
            }
            (_, reason) => {
                let reason = reason.unwrap_or("no package operations");
                crate::upgrades::warn_not_here(&upgrades.borrow().1, reason);
                (None, Some(reason))
            }
        };
        let mail = auth.clone();
        let auth_http = HttpState::new(auth, hub.clone()).with_plain_http(plain_http.clone());
        let url = listener_port.map(|port| format!("http://127.0.0.1:{port}"));
        match (&url, &embedding) {
            (Some(url), _) => tracing::info!(%url, "listening"),
            (None, Embedding::Supervised { org, .. }) => tracing::info!(%org, "the instance is open; it listens on no port"),
            (None, Embedding::Standalone { .. } | Embedding::Bound { .. }) => {}
        }
        // Each line of the start is in the log database when the ready line comes.
        if let Some(log) = &log {
            log.flush().await?;
        }
        // The keys in the order of the ready line of `serve`: `event`, `url`, `seq`, `buildId`.
        let mut ready = serde_json::json!({"event": "ready"});
        if let Some(url) = &url {
            ready["url"] = serde_json::json!(url);
        }
        ready["seq"] = serde_json::json!(seq);
        ready["buildId"] = serde_json::json!(build_id);
        if let Some(updates) = updates {
            ready["updates"] = serde_json::Value::Object(updates);
        }
        if let Some(tls) = &tls {
            let http_port = tls.http01.as_ref().map(|(_, port)| *port);
            ready["tls"] = serde_json::json!({"port": tls.tls_port, "httpPort": http_port});
        }
        if !listeners.is_empty() {
            ready["listeners"] = serde_json::json!(listeners);
        }
        if let Some(seed) = &seed {
            ready["seed"] = seed.to_json();
        }
        if let Some(token) = setup_token {
            ready["setupToken"] = serde_json::json!(token);
        }
        // The hooks of the tests below read stdin. A shard holds many supervised instances on one stdin, so they start only
        // for a standalone instance (plan 9-1, Task 6); a test of a supervised instance calls the seams directly
        // (`Instance::kill_writer_for_tests`, `Instance::jobs_for_tests`).
        #[cfg(feature = "test-support")]
        let (kill_writer, hold_job_ends) = (kill_writer && port.is_some(), hold_job_ends && port.is_some());
        #[cfg(feature = "test-support")]
        if hold_after_guards && port.is_some() {
            // A line `arm` holds the next user's write after its guards (the writes of the setup of a test run before
            // it). Each other line lets the oldest held write go on. An arm before the release of the write before it
            // holds the next attempt of that write (plan dav-4, Task 3e). The end of stdin, or a database that has gone,
            // ends the seam and lets each held write go on.
            let held = Arc::downgrade(&database);
            ferrobase_log::spawn(async move {
                let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
                let mut releases: std::collections::VecDeque<std::sync::mpsc::Sender<()>> = std::collections::VecDeque::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    match tokio::io::AsyncBufReadExt::read_line(&mut stdin, &mut line).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    if line.trim() != "arm" {
                        if let Some(release) = releases.pop_front() {
                            let _ = release.send(());
                        }
                        continue;
                    }
                    let Some(ferrobase_data::GuardHold { reached, release }) =
                        held.upgrade().map(|database| database.hold_after_guards_for_tests(1))
                    else {
                        return;
                    };
                    tracing::info!(event = "guards_armed", "the next write after its guards waits (--test-hold-after-guards)");
                    ferrobase_log::spawn_blocking(move || {
                        if reached.recv().is_ok() {
                            tracing::info!(event = "guards_held", "a write waits after its guards (--test-hold-after-guards)");
                        }
                    });
                    releases.push_back(release);
                }
            });
        }
        #[cfg(feature = "test-support")]
        if kill_writer {
            let killed = database.clone();
            ferrobase_log::spawn(async move {
                let mut line = String::new();
                let _ = tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(tokio::io::stdin()), &mut line).await;
                killed.kill_writer_for_tests();
            });
        }
        #[cfg(feature = "test-support")]
        if hold_job_ends {
            jobs.hold_ends_for_tests();
            let held = jobs.held_ends_for_tests(1);
            ferrobase_log::spawn(async move {
                held.await;
                tracing::info!(event = "job_end_held", "a job run waits before the end of its row (--test-hold-job-ends)");
            });
            let released = Arc::downgrade(&jobs);
            ferrobase_log::spawn(async move {
                let mut line = String::new();
                let _ = tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(tokio::io::stdin()), &mut line).await;
                if let Some(jobs) = released.upgrade() {
                    jobs.release_ends_for_tests();
                }
                tracing::info!(event = "job_ends_released", "the held job runs go on");
            });
        }
        // The control routes of `ferrobase test-server`, and no other command (ruling 26). The check at the top of the
        // open makes the test server standalone, so it has a port.
        let harness_control = harness.zip(listener_port).map(|(harness, port)| {
            let running = test_server::Running {
                jobs: Arc::downgrade(&jobs),
                after: Arc::downgrade(&after),
                cron: cron.as_ref().map(Arc::downgrade),
                clock: harness.clock,
                auth: mail.clone(),
                mail: Arc::downgrade(&mailer),
                push: Arc::downgrade(&push),
                hub: Arc::downgrade(&hub),
                database: Arc::downgrade(&database),
                // As the data handles of the packages: the pool and its writer generation, read one time for each write.
                code: crate::live::pinned_code_of(&live),
            };
            test_server::control_router(Arc::new(running), port, harness.control)
        });
        // The routes of the Rust packages: those of the live generation, which an operation replaces (a package that it
        // installs is inactive until a restart, ruling 7 of plan 4c). Each request reads the generation once.
        let rust_source: rust_runtime::RoutesSource = {
            let live = Arc::downgrade(&live);
            Arc::new(move || live.upgrade().map_or_default(|live| live.current().rust_routes.clone()))
        };
        // The caller of a route is the identity of 1c's authenticator, and `request.url` has the public origin. The pool is
        // the one of the live generation (fact C30).
        let route_service = Arc::new(
            routes_http::RouteService::new(
                Box::new({
                    let live = Arc::downgrade(&live);
                    move || live.upgrade().map(|live| live.current().pool.clone())
                }),
                Arc::new(routes_http::AuthRouteCaller::of(&mail)),
                route_settings,
                mail.settings().public_origin(),
                Arc::new(ferrobase_data::SystemClock),
            )
            .with_plain_http(plain_http.clone())
            .with_rust(rust_source.clone())
            // A browser start of a route needs an origin that `/api/auth` allows: one list for both (checklist 7).
            .with_origins({
                let hub = hub.clone();
                Box::new(move |origin| ferrobase_sync::server::origin_is_allowed(&hub, origin))
            }),
        );
        // The claimed paths of the Rust packages follow the pool of the live generation (plan dav-1c, ruling 8): a reload
        // or an operation that changes the pool generation changes the claims at the next request.
        let top_level = rust_runtime::TopLevel::new(rust_source, Arc::new(routes_http::AuthRouteCaller::of(&mail)), plain_http.clone())
            .with_claims(live.weak_pool_source());
        // The frame functions of the pages run on the pool of the same service, with its caller and limits.
        let pages = crate::page_frames::WebPages::new(site, Some(route_service.clone()));
        let routes = routes_http::router(route_service);
        // The files service is one value of the start: no generation replaces it, and the pool of an operation gets it in
        // its step 4 (`backend::attach_services`).
        let redirect = matches!(file_settings.store, file_settings::StoreChoice::S3(ref keys) if keys.redirect);
        // The v1 data API serves its two file paths with the same service.
        let file_service = Arc::new(
            files_http::FileService::new(
                Box::new({
                    let files = files.clone();
                    move || Some(files.clone())
                }),
                Arc::new(routes_http::AuthRouteCaller::of(&mail)),
                &file_settings,
                files_clock.clone(),
            )
            .with_redirect(redirect)
            .with_thumbs(thumbs)
            .with_plain_http(plain_http.clone()),
        );
        #[cfg(feature = "test-support")]
        let thumb_work = file_service.thumb_work().clone();
        let file_routes = files_http::router(file_service.clone());
        // The push device routes: the same caller source and the same rule of plain HTTP as the file routes.
        let push_routes = push_http::serve_router(&mail, files_clock.clone(), apns_topic);
        // The limits of the v1 data API use the clock of the database too.
        let data_clock = files_clock.clone();
        // Ended at the close, before the database closes; dropped (aborted) at each other end of the instance.
        let trim = files_http::TrimGuard::new(files_http::start_trim(&files, files_clock.clone()));
        // Dropped at the close, before the database closes, and at each other end of the instance.
        let audit_trim = crate::audit_trim::start(&database, audit_timer, audit_settings, None)?;
        let help_routes = help_values::router(Arc::new(help_values::HelpRoutes {
            values: live.help_source(),
            caller: Arc::new(routes_http::AuthRouteCaller::of(&mail)),
            plain_http: http::serve_plain_http(&mail),
        }));
        // The v1 data API (plan remote-cli-1, Task 13): the database, the pool of the live generation and the call service
        // of the hub, with the caller source and the rule of plain HTTP of the other routes. It holds the live value, the
        // database and the call service weakly, as the other sources of the routes do (the hub holds the call service).
        let data_backend: data_http::BackendSource = {
            let (live, database, calls) = (Arc::downgrade(&live), Arc::downgrade(&database), Arc::downgrade(&calls));
            Arc::new(move || {
                let (live, database, calls) = (live.upgrade()?, database.upgrade()?, calls.upgrade()?);
                let pool = live.current().pool.clone();
                let build = pool.current_build();
                let code: Arc<dyn ferrobase_data::ServerCode> = pool;
                Some(data_http::ApiBackend { database, code, calls, build })
            })
        };
        // The operator routes (plan G16 PR 2) hold the auth service weakly, as the other sources of the routes do.
        let operator_auth: crate::operator_http::AuthSource = {
            let auth = Arc::downgrade(&mail);
            Arc::new(move || auth.upgrade())
        };
        let operator = crate::operator_http::OperatorService::new(operator_auth)
            .with_board(run_board)
            .with_data_dir(data.to_path_buf())
            .with_config(config)
            .with_upgrades(upgrades)
            .with_no_scheduler(no_scheduler)
            .with_supervised(supervised);
        let operator = match &operations {
            Some(operations) => operator.with_operations(Arc::downgrade(operations)),
            None => operator,
        };
        #[cfg(feature = "test-support")]
        let operator = match &scheduler {
            Some(scheduler) => operator.with_auto_upgrade(scheduler.runner()),
            None => operator,
        };
        let data_routes = data_http::router(Arc::new(
            data_http::DataApi::new(data_backend, Arc::new(routes_http::AuthRouteCaller::of(&mail)), plain_http.clone(), data_clock)
                .with_files(file_service)
                .with_operator(Arc::new(operator)),
        ));
        let routes = routes.merge(file_routes).merge(push_routes).merge(help_routes).merge(data_routes);
        #[cfg(feature = "test-support")]
        let routes = routes
            .merge(live::test_router(Arc::downgrade(&live)))
            .merge(crate::convert_settings::test_router(Arc::downgrade(&convert), convert_background))
            .merge(log_test_router());
        // The Rust packages hold their own clones of the org gate; only the test routes keep this one.
        #[cfg(not(feature = "test-support"))]
        drop(convert_background);
        let routes = match harness_control {
            Some(control) => routes.merge(control),
            None => routes,
        };
        // The auth guard and the throttle of routes read the peer address (`ConnectInfo`).
        let port80_rule = plain_http.clone();
        let sync = http::SyncSocket { hub: hub.clone(), caller: Arc::new(routes_http::AuthRouteCaller::of(&mail)) };
        let router = http::app_router(sync, plain_http, api(auth_http), routes, pages, ota, top_level);
        // Each request of a supervised instance runs in the `org` span of its org (ruling 16).
        let router = match &org_log {
            Some(_) => router.layer(axum::middleware::from_fn_with_state(span.clone(), in_org_span)),
            None => router,
        };
        // With TLS on, each answer carries HSTS (ruling 10), also the loopback one. An answer that hyper makes before the
        // router sees the request (a head that does not parse, a head over the limit) cannot carry it: no layer is below
        // hyper. A supervised instance has no TLS service (the open refused `tls.mode` on).
        let (loopback_app, tls_handle, tls_guard, mut servers) = match tls {
            Some(started) => {
                let tls_serving = started.serve(&tls_settings, &port80_rule, router.clone());
                (tls_http::hsts_layer(router.clone()), Some(tls_serving.tls), Some(tls_serving.guard), tls_serving.servers)
            }
            None => (router.clone(), None, None, Vec::new()),
        };
        let serving = listener.map(|listener| {
            servers.insert(0, tls_service::serving(ferrobase_sync::server::listener(listener), loopback_app));
            Serving { servers }
        });
        let instance = Instance {
            must_close: MustClose { closed: false },
            _close_on_panic: CloseOnPanic(database.clone()),
            router,
            #[cfg(feature = "test-support")]
            thumb_work,
            engine_counts,
            serving,
            tls_handle,
            tls_guard,
            reloader,
            trim,
            audit_trim,
            mail,
            scheduler,
            operations,
            backup,
            control,
            hub,
            rust,
            js_listeners,
            mailer,
            push,
            convert,
            files,
            cron,
            jobs,
            after,
            user_changes,
            database,
            live,
            log,
            span,
            org_log,
            lock,
            writer,
        };
        Ok(Opened { instance, ready })
    }

    /// The full app router, with `ConnectInfo` expected on each request.
    pub fn router(&self) -> axum::Router {
        self.router.clone()
    }

    /// The listeners of the started Rust packages of a supervised instance, by full name (plan 9-1, ruling 19); none for
    /// `serve`. The listener socket of a shard sends each connection of the org through them.
    #[must_use]
    pub fn listener_doors(&self) -> rust_runtime::ListenerDoors {
        self.rust.doors.clone()
    }

    /// The `org` span of a supervised instance; `Span::none()` for `serve`.
    #[must_use]
    pub fn span(&self) -> tracing::Span {
        self.span.clone()
    }

    /// The auth service of the instance, which its control socket serves: a shard runs the ops of `POST /org/control` on
    /// it (plan 9-2, ruling 42).
    #[must_use]
    pub(crate) fn auth(&self) -> Arc<Auth> {
        Arc::clone(&self.mail)
    }

    /// The sync sockets of the hub that are open now (`Hub::open_sockets`).
    #[must_use]
    pub fn open_sockets(&self) -> usize {
        self.hub.open_sockets()
    }

    /// The throttle of the auth service, so that a test can spend the budget of one key (plan 9-1, Task 7).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn throttle_for_tests(&self) -> Arc<ferrobase_auth::throttle::Throttle> {
        self.mail.throttle().clone()
    }

    /// Resolves when a pool's kept-runtime bound (9-0 `EngineCounts`) is full.
    pub fn kept_full(&self) -> impl Future<Output = ()> + Send + 'static {
        self.engine_counts.clone().full()
    }

    /// Resolves when the writer of the database ends: a writer that dies takes no more writes, so the caller stops the
    /// instance (part 1 fixes, M3). The text names the end. The wait ends at the close too (`Closed`), and frees its
    /// thread then. The wait does not own the database: a panic that unwinds the caller still closes it in order.
    pub fn writer_end(&self) -> impl Future<Output = String> + Send + 'static {
        let watched = self.database.writer_watch();
        async move {
            // A thread of its own, not of the blocking pool of the runtime: the end of a runtime waits for each task of
            // its pool, and this wait ends only with the writer (plan 9-1, Task 6: an org of a shard that a test does not
            // close would hold the end of the runtime).
            let (sent, ended) = tokio::sync::oneshot::channel();
            let on_thread = watched.clone();
            let spawned = ferrobase_log::thread("writer-end").spawn(move || {
                let _ = sent.send(on_thread.wait());
            });
            if spawned.is_err() {
                // No thread for the wait: the blocking pool waits in its place.
                return match ferrobase_log::spawn_blocking(move || watched.wait()).await {
                    Ok(end) => format!("{end:?}"),
                    Err(error) => format!("the wait for the writer failed: {error}"),
                };
            }
            match ended.await {
                Ok(end) => format!("{end:?}"),
                Err(error) => format!("the wait for the writer failed: {error}"),
            }
        }
        .instrument(self.span.clone())
    }

    /// The read-only mode of the app (plan 9-1, ruling 14): while it is on, each write is refused with `read_only`.
    #[must_use]
    pub fn read_only(&self) -> ferrobase_data::ReadOnly {
        self.database.read_only()
    }

    /// Turns the read-only mode on: waits for the batch in progress of the writer, turns the mode on and runs the hooks
    /// of `ReadOnly::on_enter`. Returns the sequence number of the last commit.
    ///
    /// # Errors
    ///
    /// The writer has stopped, or the sequence number cannot be read.
    pub async fn enter_read_only(&self) -> Result<u64, ferrobase_data::WriterError> {
        self.database.enter_read_only().instrument(self.span.clone()).await
    }

    /// Turns the read-only mode off: the app takes writes again, and the job runner and the scheduler go on.
    pub fn leave_read_only(&self) {
        self.span.in_scope(|| self.database.leave_read_only());
    }

    /// A handle of the read-only mode that does not hold the instance (plan 9-1, Task 6): the shard keeps it beside the
    /// instance, so that a close can take the instance while the handle stays.
    #[must_use]
    pub fn read_only_handle(&self) -> ReadOnlyHandle {
        ReadOnlyHandle { database: Arc::downgrade(&self.database), span: self.span.clone() }
    }

    /// Makes the writer thread of the database panic (`Database::kill_writer_for_tests`), as a defect of the writer would.
    #[cfg(feature = "test-support")]
    pub fn kill_writer_for_tests(&self) {
        self.database.kill_writer_for_tests();
    }

    /// Holds the next write command of the kind `kind` on the writer (`Database::hold_next_write_for_tests`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_next_write_for_tests(&self, kind: &'static str) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        self.database.hold_next_write_for_tests(kind)
    }

    /// The settings of the pool of the live generation and the sizes of the pool of database readers: a test reads the
    /// sizes that an open gave (plan 9-1, Task 3).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn sizes_for_tests(&self) -> (ferrobase_js::PoolSettings, ferrobase_data::Readers) {
        let pool = self.live.current().pool.settings().clone();
        (pool, self.database.readers())
    }

    /// The readers that the pool of database readers holds idle at a moment when no read holds one, waited for at most
    /// `guard` (`Database::idle_readers_when_free_for_tests`). The reads of an org after its open (jobs, hooks) hold
    /// readers at times, so an instant count can be any number from 0 up.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn idle_readers_when_free_for_tests(&self, guard: std::time::Duration) -> Option<usize> {
        self.database.idle_readers_when_free_for_tests(guard)
    }

    /// The thumbnail work of the file routes: a test reads its counters to see that server code shares it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn thumb_work_for_tests(&self) -> Arc<crate::thumbs_http::ThumbWork> {
        self.thumb_work.clone()
    }

    /// The job runner of the app, for the waits of a test (`Jobs::read_only_waits_for_tests`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn jobs_for_tests(&self) -> Arc<Jobs> {
        self.jobs.clone()
    }

    /// The after runner of the app (ruling 8 of g88), for the waits of a test (`Jobs::idle`, `Jobs::after_failures`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn after_for_tests(&self) -> Arc<Jobs> {
        self.after.clone()
    }

    /// The listeners of a standalone instance, one time: `serve_until` serves them until the stop.
    pub(crate) fn take_serving(&mut self) -> Option<Serving> {
        self.serving.take()
    }

    /// The reload on SIGHUP: the build of the app again, and the files of the TLS service (files mode).
    pub(crate) fn reload(&self) {
        self.reloader.request();
        if let Some(tls) = &self.tls_handle {
            tls.reload();
        }
    }

    /// Drops the instance with no stop in order, as `serve` does at an end that has no stop (the end of a listener, a
    /// writer that died, a ready line that failed): each part stops at its drop.
    pub(crate) fn drop_unclosed(mut self) {
        self.must_close.closed = true;
    }

    /// The stop of `serve` (`close_code` for the hub's sockets).
    ///
    /// # Errors
    ///
    /// A stop that failed (`StopError`): after it the data directory must not open again in the process.
    pub async fn close(self, close_code: u16) -> Result<(), StopError> {
        self.close_holding(close_code, ()).await
    }

    /// [`Instance::close`], with `held` dropped after the log stops and before the lock of the data directory is
    /// released: `serve_until` gives its listeners, so that the port is free only when the data directory is.
    pub(crate) async fn close_holding<H: Send>(self, close_code: u16, held: H) -> Result<(), StopError> {
        let span = self.span.clone();
        self.close_in(close_code, held).instrument(span).await
    }

    /// The close of [`Instance::close_holding`], in the `org` span of the instance.
    async fn close_in<H: Send>(self, close_code: u16, held: H) -> Result<(), StopError> {
        // `lock` comes first, so that it drops last: the log delivery stops (a drop of its guard does it on an early exit)
        // before the lock of the data directory is released. The registration of the log of the org comes next, so that
        // it ends after the log stops.
        let Instance {
            lock: _lock,
            org_log: _org_log,
            span: _,
            mut must_close,
            _close_on_panic,
            router,
            #[cfg(feature = "test-support")]
                thumb_work: _,
            engine_counts: _,
            serving,
            tls_handle,
            tls_guard,
            reloader,
            trim,
            audit_trim,
            mail,
            scheduler,
            operations,
            backup,
            control,
            hub,
            rust,
            js_listeners,
            mailer,
            push,
            convert,
            files,
            cron,
            jobs,
            after,
            user_changes,
            database,
            live,
            writer: _writer,
            log,
        } = self;
        // A local after `_lock`, so that it drops before the lock also at an early return.
        let held = held;
        must_close.closed = true;
        let reason = if close_code == CLOSE_SERVICE_RESTART { "the server restarts" } else { "the server stops" };
        // First each sync socket closes with `close_code` (the hub takes no new upgrade from then on), as at the final stop
        // of `dev`: a write on the way gets its real answer or none (the client sends it again with its key), never the
        // `server_busy` of a closed writer, which makes a queued write with a later write on the wire end as overtaken
        // (spec 2c). The wait is bounded: a hook ends within its limits, and a socket that does not close in time is cut
        // when the process ends. No call of server code is waited for (spec section 8.10): the writer ends the command
        // that runs and removes the mark of an open database. The runner stops first, so that it claims no job; a run
        // that it cuts stays `running` and the next start recovers it (spec 11.5). The control socket goes first: a clean
        // exit removes its file, and no CLI command reaches a server that stops. The trim ends before it, as in `dev`: no
        // sweep runs when the database closes. The backup schedule ends before both: its cancel flag stops a copy within
        // one step, and a set that was cut has no seal.
        // A package operation ends before all of them (ruling 51 of plan 4c): a step before its hold is cancelled, its hold
        // is waited for (never cut), and its drain is cut. Its `package.ops` waiter then gets the row before the socket
        // stops. The scheduler of the automatic upgrades ends before the operations, so that it starts no new attempt:
        // the next start ends one that is cut.
        if let Some(scheduler) = scheduler {
            scheduler.end().await;
        }
        if let Some(operations) = &operations {
            operations.stop().await;
        }
        // No generation changes from here: the mark of its seat rule is final for the direct CLI.
        crate::seat_code::mark_live(&database, &live).await;
        if let Some(backup) = backup {
            backup.end().await;
        }
        trim.end().await;
        // No new run of the audit trim starts, and a run on the way starts no further step; a step that runs ends with its
        // write, before the writer closes.
        drop(audit_trim);
        control.stop().await;
        if tokio::time::timeout(backend::STOP_LIMIT, hub.close_all(close_code, reason)).await.is_err() {
            tracing::warn!(event = "sockets_not_closed", "the sync sockets did not close in time; the database closes now");
        }
        // The JS listeners (spec 8.9): each connection gets the close reply, and a call in flight is cut at the grace time
        // of the listen layer, which bounds the wait. They use the pool and the database, so they end before both.
        js_listeners.stop().await;
        // The services of the Rust packages use the database and the pool: they end before both.
        if tokio::time::timeout(backend::STOP_LIMIT, rust.stop()).await.is_err() {
            tracing::warn!(event = "packages_not_stopped", "the services of a Rust package did not end in time; the database closes now");
        }
        // The TLS service ends after the Rust packages (the reverse of the start, mail-1a): a package can release a name
        // while it stops. It ends before the database: its renewal tasks and the files check end, an order in progress is
        // dropped, and no write of the store follows the end (plan 1e-8, ruling 21).
        if let Some(guard) = tls_guard {
            guard.end().await;
        }
        // Each mail that still waits for a worker is logged as dropped (1c review 22, item 4).
        mail.close_mail();
        drop(mail);
        // This is one holder of the mail service. The pool (for server code) and the auth service (as its `Mailer`) hold
        // it too, so the sender ends when the last of them drops, at the end of this function. `close_mail` above drops
        // each mail that waits for a worker; a mail that a worker already sends ends with it or at that drop. The sender
        // ends its runtime without a wait, so a send in progress is not waited for.
        drop(mailer);
        // A conversion that runs ends with its call; the service has no task of its own. With `Supervised` this is a clone
        // of the service of the shard, which stays for the other orgs and stops at the drop of the shard.
        drop(convert);
        // As the mail service: the pool holds the push service too, and a send in progress ends with its call.
        drop(push);
        // This is one holder of the files service, as in the stop of a backend of `dev`: the pool and the file router
        // hold it too, and none of them stops the close of the database.
        drop(files);
        drop(tls_handle);
        drop(hub);
        drop(cron);
        drop(jobs);
        drop(after);
        drop(operations);
        // The effects of the `users` changes of the last commits write through the writer: they end before it closes, as
        // at the stop of a backend. A row that is left goes at the next start.
        if tokio::time::timeout(backend::STOP_LIMIT, user_changes.settled()).await.is_err() {
            tracing::warn!(event = "user_changes_not_settled", "the user changes did not end in time; the database closes now");
        }
        let closed = ferrobase_log::spawn_blocking(move || database.close()).await;
        match closed {
            Err(error) => return Err(StopError::Close(format!("the stop of the database did not end: {error}"))),
            Ok(Err(error)) => return Err(StopError::Close(format!("the database did not close in order: {error}"))),
            Ok(Ok(())) => {}
        }
        // The pool of the live generation ends on a blocking thread, never on this worker (ruling 30 of plan 4c).
        let pool = live.current().pool.clone();
        drop(live);
        if let Err(error) = ferrobase_log::spawn_blocking(move || pool.retire()).await {
            return Err(StopError::Close(format!("the stop of the pool did not end: {error}")));
        }
        // After the last line of the stop is logged, and before the lock is released: the writer of the log ends and the
        // Sentry client closes (its own deadline).
        if let Some(log) = log
            && let Err(error) = log.stop().await
        {
            return Err(StopError::Close(format!("{error:#}")));
        }
        drop((held, serving, router, reloader));
        Ok(())
    }
}

/// The names of the packages of the set that serves now, for the result job of an automatic upgrade.
fn installed_packages(live: &Arc<Live>) -> Arc<dyn Fn() -> BTreeSet<String> + Send + Sync> {
    let live = Arc::downgrade(live);
    Arc::new(move || {
        let Some(live) = live.upgrade() else { return BTreeSet::new() };
        let current = live.current();
        current.inputs.app.packages.iter().map(|package| package.name.as_str().to_string()).collect()
    })
}

/// The layer of the router of a supervised instance: the request runs in the `org` span of its org, so that its lines,
/// and the tasks that it starts with the helpers of `ferrobase_log`, go to the org (plan 9-1, ruling 16). `Instrumented`
/// also drops the handler future in the span, when a client goes away. Hyper polls the answer body after the handler
/// returns, on a task that `axum` starts with no span: the body is an [`InOrgSpan`], so each poll and its drop also run
/// in the span (Task 4b).
async fn in_org_span(
    axum::extract::State(span): axum::extract::State<tracing::Span>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let response = next.run(request).instrument(span.clone()).await;
    response.map(|body| axum::body::Body::new(InOrgSpan { body, span }))
}

/// An answer body that hyper polls in the `org` span of its org; its drop also runs in the span.
struct InOrgSpan {
    body: axum::body::Body,
    span: tracing::Span,
}

impl http_body::Body for InOrgSpan {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<bytes::Bytes>, axum::Error>>> {
        let this = &mut *self;
        let _entered = this.span.enter();
        std::pin::Pin::new(&mut this.body).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

impl Drop for InOrgSpan {
    fn drop(&mut self) {
        let body = std::mem::replace(&mut self.body, axum::body::Body::empty());
        let _entered = self.span.enter();
        drop(body);
    }
}

/// The test routes of the log dispatch (`tests/org_logs.rs`, plan 9-1, Task 4): a task that panics, a blocking task that
/// logs the marker of the body at `warn`, and an answer body that logs the marker at `warn` when it is polled.
#[cfg(feature = "test-support")]
fn log_test_router() -> axum::Router {
    use axum::routing::post;
    axum::Router::new()
        .route(
            "/_test/log/panic-in-task",
            post(|| async {
                let task = ferrobase_log::spawn(async { panic!("org-logs-panic-marker") });
                axum::Json(serde_json::json!({ "panicked": task.await.is_err_and(|error| error.is_panic()) }))
            }),
        )
        .route(
            "/_test/log/blocking",
            post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
                let marker = body["marker"].as_str().unwrap_or_default().to_owned();
                let logged = ferrobase_log::spawn_blocking(move || tracing::warn!(target: "ferrobase::test", %marker, "org_log_test"));
                axum::Json(serde_json::json!({ "ok": logged.await.is_ok() }))
            }),
        )
        .route(
            "/_test/log/body",
            post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
                let marker = body["marker"].as_str().unwrap_or_default().to_owned();
                // The body logs the marker when hyper polls it, after the handler returned.
                let chunks = futures_util::stream::once(async move {
                    tracing::warn!(target: "ferrobase::test", %marker, "org_log_test");
                    Ok::<_, std::convert::Infallible>(bytes::Bytes::from_static(b"{\"ok\":true}"))
                });
                axum::body::Body::from_stream(chunks)
            }),
        )
        .route(HEADERS_PATH_FOR_TESTS, axum::routing::get(echo_headers))
}

/// The path of the test route that echoes the headers and the peer of its request, as the router of the app sees them
/// (`tests/shard_http.rs`, plan 9-1, Task 7; feature `test-support`).
#[cfg(feature = "test-support")]
pub const HEADERS_PATH_FOR_TESTS: &str = "/_test/shard/headers";

/// `GET` [`HEADERS_PATH_FOR_TESTS`]: `{headers: {<name>: [<value>, …]}, peer}`. A value that is not text is empty. The
/// answer also sets the header that marks an answer of the shard itself, two times, as an app could: the shard must
/// remove each value (plan 9-2, ruling R-7-1).
#[cfg(feature = "test-support")]
async fn echo_headers(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
) -> impl axum::response::IntoResponse {
    let mut echoed: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
    for (name, value) in &headers {
        echoed.entry(name.as_str().to_string()).or_default().push(value.to_str().unwrap_or_default().to_string());
    }
    // Two values of the mark under one name (a `HeaderMap` keeps no case of a name, so a second spelling is the same
    // name): the shard must remove each value, not only the first.
    let mut marker = axum::http::HeaderMap::new();
    for _ in 0..2 {
        if let Ok(name) = axum::http::HeaderName::from_bytes(b"ferrobase-shard-answer") {
            marker.append(name, axum::http::HeaderValue::from_static(ferrobase_shard_protocol::SHARD_ANSWER_VALUE));
        }
    }
    (marker, axum::Json(serde_json::json!({ "headers": echoed, "peer": peer.to_string() })))
}
