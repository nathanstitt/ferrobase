//! `ferrobase test-server`: the harness of the tests of an app (ruling 25).
//!
//! It is `serve` on 127.0.0.1 with a free port, a temporary data directory that it makes and removes (there is no option
//! for a data directory: the control routes move the clock, so they must never reach a real database), a shifted clock,
//! and the control routes below `/_test/`. The control router is merged only when `Settings::harness` is set, and only
//! [`run`] sets it: `serve` and `dev` have none of the routes.
use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Weak},
};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use ferrobase_auth::{Actor, Auth, AuthError, ops, ops::UserCreate, random};
use ferrobase_data::ShiftedClock;
use ferrobase_js::{Cron, Jobs, Pool};
use futures_util::FutureExt;
use serde::Deserialize;
use serde_json::json;

use crate::{Settings, build_command::json_line};

/// What the control routes act on.
pub trait Control: Send + Sync {
    /// Resolves when no `after` hook runs or waits.
    fn settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Resolves when no schedule is due, no job runs and no job is due.
    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Moves the clock forward and gives the time now, in milliseconds since the Unix epoch; `None` (and the clock does not
    /// move) when the time would overflow.
    fn advance(&self, by_ms: i64) -> Option<i64>;
    /// Makes a user of `role` (a superuser when `superuser`) and a session of it.
    fn user(&self, role: String, superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>>;
    /// Makes a session of the user that has `email` (a seeded user, whose password the test does not need).
    fn session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>>;
}

/// A user that `/_test/user` made: its id and an access token of a new session of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUser {
    /// The id of the user.
    pub id: String,
    /// The access token.
    pub token: String,
}

/// Why `/_test/user` made no user: the status and the error of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRefusal {
    /// The HTTP status.
    pub status: StatusCode,
    /// The code of the error.
    pub code: String,
    /// What went wrong, for a person.
    pub message: String,
}

/// What `serve` takes of the harness.
///
/// Only this module can make one ([`run`]), so no library caller can put the control routes on a real data directory.
#[derive(Debug, Clone)]
pub struct Harness {
    /// The clock of the writer, so of the jobs, the cron and the timers. The limits of the hooks and of the calls stay on
    /// real time (ruling 27).
    pub(crate) clock: Arc<ShiftedClock>,
}

/// The arguments of `ferrobase test-server`.
#[derive(Debug, Clone)]
pub struct TestServerArgs {
    /// The app directory.
    pub app: PathBuf,
    /// A directory of `ferrobase build` to serve in place of a build.
    pub prebuilt: Option<PathBuf>,
    /// The seed environment (`--env`); `None`: the setting `seed.env`, else `test`.
    pub env: Option<String>,
    /// The limits of routes and of `fetch` (`--route-*` and `--fetch-*`). Each setting of server code that no flag gives
    /// comes from the layers, as for `serve` (the process env; the data directory is new, so it has no `.env`): a test
    /// can raise the limit of an `after` hook that waits for the test.
    pub server_code: crate::ServerCodeFlags,
    /// The binds and the limits of the listeners (`--listen`, `--listeners-*`; plan 3c-2, ruling 4). Each key that no flag
    /// gives comes from the layers, as for `serve`. Each JS listener that no `--listen` names is bound on 127.0.0.1 with a
    /// free port (ruling 5).
    pub listeners: crate::listener_settings::ListenerFlags,
}

/// `ferrobase test-server --app <dir> [--prebuilt <dir>]`: `serve` with a temporary data directory, the shifted clock and
/// the control routes. It prints one ready line `{"event":"ready","url":...,"buildId":...}` (with `"listeners":
/// {"<package>.<name>": port}` when a listener is bound) and stops at the end of its stdin or at SIGTERM or SIGINT, then
/// removes its data directory and its build directory. It binds its listener itself and serves the instance through a
/// [`Slot`]; SIGHUP is ignored (plan test-e2e, rulings 1a and 1b).
///
/// # Errors
///
/// As `serve`, and a temporary directory that cannot be made or removed.
pub async fn run(args: TestServerArgs) -> anyhow::Result<()> {
    let data = data_dir()?;
    private_database_files(data.path()).context("cannot make the database files of the test server private")?;
    let signals = crate::stop_signal().context("cannot catch SIGTERM and SIGINT")?;
    let stop = async move {
        tokio::select! {
            signal = signals => signal,
            () = stdin_ended() => "the end of stdin",
        }
    };
    let ready = |line: &serde_json::Value| -> anyhow::Result<()> {
        use std::io::Write;
        let mut ready = json!({"event": "ready", "url": line["url"], "buildId": line["buildId"]});
        if let Some(listeners) = line.get("listeners") {
            ready["listeners"] = listeners.clone();
        }
        print!("{}", json_line(&ready));
        std::io::stdout().flush()?;
        Ok(())
    };
    // As `dev` (1c spec 24): the public URL is the server's own address, with no port; a local origin may open a socket on
    // any port. The URLs of files must be exact: the open gives them the port of the listener.
    let mut flags = vec![("http.publicUrl".to_string(), "http://127.0.0.1".to_string())];
    // The flags of the listeners are flags of their keys: the layers check each value as the value of its key.
    flags.extend(args.listeners.flags());
    let auth = crate::AuthStart { flags, no_config: true, ..crate::AuthStart::default() };
    // The environment of the seed (ruling 20): `--env`, else `seed.env`, else `test`. The start seeds only an app that a
    // package seeds; an app with no seed writes no cache. The layers are the start's own, read one time here.
    let registry = crate::serve_settings::registry().context("cannot make the registry of the settings")?;
    let layers = crate::serve_settings::layers(data.path(), Some(&args.app), args.prebuilt.as_deref(), &auth)?;
    let seed_on_start = crate::seed_snapshot::on_start_of(args.env.as_deref(), &args.app, &layers, &registry, "test")?;
    let mut server_code = args.server_code;
    let filled = server_code.fill_from(&layers, &registry)?;
    let mut server_code = server_code.settings_with_sources(&filled)?;
    server_code.listeners = crate::listener_settings::ListenerSettings::resolve(&layers, &registry, server_code.places())?;
    // `@ferrobase/client/testing` gives each listener of the ready line the host 127.0.0.1 (the line has the ports only),
    // so a bind on another address is refused here, with its key.
    only_ipv4_loopback(&crate::listener_settings::resolve(&layers, &registry)?)?;
    let settings = Settings {
        // The clock of the writer and of the JS listeners (their idle and frame limits; plan 3c-2, ruling 17, fact B4).
        harness: Some(Harness { clock: Arc::new(ShiftedClock::new()) }),
        js_listener_defaults: true,
        server_code,
        auth,
        layers: Some(layers),
        seed_on_start: Some(seed_on_start),
        ..Settings::default()
    };
    // The one listener of the process (ruling 1a): each instance opens under it, so the URL stays.
    let tcp = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.context("cannot listen on 127.0.0.1")?;
    // Without `--prebuilt`, one build for the life of the process, outside the data directory (ruling 1c).
    let web = match &args.prebuilt {
        Some(dir) => Web::Prebuilt(dir.clone()),
        None => Web::Build(
            crate::private_temp::private_tempdir("ferrobase-test-build-").context("cannot make the build directory of the test server")?,
        ),
    };
    let served = serve_bound(Bound { app: &args.app, data: data.path(), web: &web, settings }, tcp, stop, ready).await;
    // The database closed in order before `serve_bound` returned: nothing writes in the directories now.
    let removed = data.close().context("cannot remove the temporary data directory of the test server");
    // A quiet leak remains after a stop during the build, as for `ferrobase build`: a blocking React Compiler cache
    // worker that runs past `UNWIND_GRACE` is not waited for, and can make `<build>/cache/...` again after this removal.
    let removed = removed.and(web.close().context("cannot remove the build directory of the test server"));
    match (served, removed) {
        (Err(error), removed) => {
            if let Err(removal) = removed {
                tracing::warn!(error = %removal, "a temporary directory of the test server was not removed");
            }
            Err(error)
        }
        (Ok(()), removed) => removed,
    }
}

/// The web build that each instance of the test server opens.
enum Web {
    /// `--prebuilt`: a directory of `ferrobase build`, used as it is.
    Prebuilt(PathBuf),
    /// No `--prebuilt`: a private directory (0700) that holds the one build of the process, in `web`, and its React
    /// Compiler cache. It is outside the data directory, so that a new data directory needs no new build (ruling 1c).
    Build(tempfile::TempDir),
}

impl Web {
    /// Removes the build directory; a prebuilt directory stays.
    fn close(self) -> std::io::Result<()> {
        match self {
            Web::Prebuilt(_) => Ok(()),
            Web::Build(dir) => dir.close(),
        }
    }
}

/// What each instance of the test server opens: the app, the data directory, the web build and the settings.
struct Bound<'a> {
    app: &'a Path,
    data: &'a Path,
    web: &'a Web,
    settings: Settings,
}

/// The test server on `tcp` until `stop`: the build when there is no prebuilt directory, then the instance, opened with
/// `Embedding::Bound` and served through its [`Slot`]. As `serve_until`, it stops in order at `stop` and at the kept
/// runtimes (then with an error), and with an error at the end of the writer; it ignores SIGHUP (ruling 1b: `main` does).
async fn serve_bound(
    bound: Bound<'_>,
    tcp: tokio::net::TcpListener,
    stop: impl Future<Output = &'static str>,
    ready: impl FnOnce(&serde_json::Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let Bound { app, data, web, settings } = bound;
    tokio::pin!(stop);
    let port = tcp.local_addr().context("cannot read the port of the listener")?.port();
    let built;
    let prebuilt = match web {
        Web::Prebuilt(dir) => dir.as_path(),
        Web::Build(dir) => {
            let (interrupt, interrupted) = crate::build_command::Interrupt::manual();
            let build = build_once(app, dir.path(), interrupted);
            tokio::pin!(build);
            built = tokio::select! {
                built = &mut build => built?,
                signal = &mut stop => {
                    tracing::info!(event = "stopping", signal, "a signal stops the server during its build");
                    // The build is stopped, not dropped: its task ends and deletes its staging directory before `run`
                    // removes the build directory (a dropped build would go on writing there).
                    interrupt.send_replace(Some(signal));
                    match build.await {
                        Ok(_) => tracing::info!(event = "build_stopped", "the build had ended before the stop"),
                        Err(error) => tracing::info!(event = "build_stopped", error = %format!("{error:#}"), "the build stopped"),
                    }
                    return Ok(());
                }
            };
            built.as_path()
        }
    };
    let engine_counts = ferrobase_js::EngineCounts::new();
    let kept = engine_counts.clone().full();
    tokio::pin!(kept);
    let spec = crate::InstanceSpec {
        app_dir: app,
        data,
        prebuilt: Some(prebuilt),
        source_maps: false,
        settings,
        auth: crate::AuthServe::product(),
        engine_counts,
        embedding: crate::Embedding::Bound { port },
    };
    let crate::Opened { instance, ready: line } = tokio::select! {
        opened = crate::Instance::open(spec) => opened?,
        signal = &mut stop => {
            // As `serve_until`: the dropped open is the orderly stop of the database.
            tracing::info!(event = "stopping", signal, "a signal stops the server during its start");
            return Ok(());
        }
        () = &mut kept => {
            tracing::info!(event = "stopping", "the engine kept too many runtimes; the server stops during its start");
            anyhow::bail!("kept_runtimes_full: the engine kept more runtimes than its bound; the server stopped in order");
        }
    };
    if let Err(error) = ready(&line) {
        instance.drop_unclosed();
        return Err(error);
    }
    // A writer that dies takes no more writes: the server stops (part 1 fixes, M3).
    let writer_end = instance.writer_end();
    tokio::pin!(writer_end);
    let slot = Slot::new(instance);
    let mut served = slot.serve(tcp);
    let kept_full = tokio::select! {
        served = &mut served => {
            slot.drop_unclosed().await;
            served?;
            return Ok(());
        }
        signal = &mut stop => {
            tracing::info!(event = "stopping", signal, "a signal stops the server");
            false
        }
        () = &mut kept => {
            tracing::info!(event = "stopping", "the engine kept too many runtimes; the server stops");
            true
        }
        end = &mut writer_end => {
            tracing::error!(event = "stopping", writer = %end, "writer_died: the writer of the database ended; the server stops");
            slot.drop_unclosed().await;
            anyhow::bail!("writer_died: the writer of the database ended ({end}); the server stopped");
        }
    };
    // The listener accepts no connection during the close (its accept future is not polled): a new connection waits in
    // the backlog and is reset when the listener drops after the close. A connection that it accepted before goes on to
    // its end on its own task, so each open sync socket gets its close frame.
    slot.close(ferrobase_sync::server::CLOSE_GOING_AWAY).await?;
    drop(served);
    if kept_full {
        anyhow::bail!("kept_runtimes_full: the engine kept more runtimes than its bound; the server stopped in order");
    }
    Ok(())
}

/// The one web build of a test server with no `--prebuilt` (ruling 1c), by the code path of `ferrobase build`, into
/// `<dir>/web` with its React Compiler cache in `<dir>/cache`. As `serve` with no `--prebuilt`, the generated types of the
/// server code are written first (a step of the build, so the interrupt stops it too); a write that fails is a warning,
/// unless the server code then needs the field module (`server_fields_stale`, with the command to run). The output has no
/// schema-version define, which the test server does not check (F9). `interrupt` stops it in order: when this returns,
/// the task of the build has ended and its staging directory is deleted.
async fn build_once(app_dir: &Path, dir: &Path, interrupt: crate::build_command::Interrupt) -> anyhow::Result<PathBuf> {
    let out = dir.join("web");
    let args = crate::build_command::BuildArgs {
        app: app_dir.to_path_buf(),
        out: out.clone(),
        data: None,
        source_maps: None,
        minify: false,
        max_memory_mb: None,
        time_limit_seconds: None,
        json: false,
        react_compiler: true,
        cache: Some(dir.join("cache")),
        runtime_load_limit: None,
    };
    match crate::build_command::build_with(&args, Some(interrupt), crate::build_command::TypesFirst::Write).await {
        Ok(report) => {
            for warning in &report.warnings {
                tracing::warn!(code = %warning.code, "{}", warning.message);
            }
            Ok(out)
        }
        Err(failure) => {
            // The code of the first error leads (`interrupted` for a stop), as the first word of a refusal.
            let code = failure.errors.first().map_or("build_failed", |error| error.code.as_str()).to_string();
            let text = crate::build_command::render_failure(false, &failure).stderr;
            anyhow::bail!("{code}: the web build of the test server failed\n{}", text.trim_end())
        }
    }
}

/// The instance that `test-server` serves now, under the one listener of the process (plan test-e2e, ruling 1a): the
/// instance and a clone of its router, as an org of a shard holds them. Each request, a WebSocket upgrade too, goes to the
/// router of the current instance, so a new instance can take the place of the old one under the same port.
pub struct Slot {
    /// The router of the current instance; `None` after the close. A request clones it and lets the lock go before it
    /// runs.
    router: tokio::sync::RwLock<Option<Router>>,
    /// The current instance, until the close takes it.
    instance: tokio::sync::Mutex<Option<crate::Instance>>,
}

impl Slot {
    /// A slot that holds `instance`, opened with `Embedding::Bound`.
    #[must_use]
    pub fn new(instance: crate::Instance) -> Arc<Slot> {
        let router = instance.router();
        Arc::new(Slot { router: tokio::sync::RwLock::new(Some(router)), instance: tokio::sync::Mutex::new(Some(instance)) })
    }

    /// Serves the slot on `tcp` until the listener ends: each request goes to the router of the current instance, with the
    /// peer address (`ConnectInfo`) that the router reads.
    pub fn serve(self: &Arc<Self>, tcp: tokio::net::TcpListener) -> crate::tls_service::Serving {
        let outer = Router::new().fallback(forward).with_state(self.clone());
        crate::tls_service::serving(ferrobase_sync::server::listener(tcp), outer)
    }

    /// The sync sockets of the current instance that are open now; 0 after the close.
    pub async fn open_sockets(&self) -> usize {
        self.instance.lock().await.as_ref().map_or(0, crate::Instance::open_sockets)
    }

    /// Closes the current instance in order: its sync sockets close with `close_code`. A request that comes after the
    /// close gets 503 `server_stopped`.
    ///
    /// # Errors
    ///
    /// A stop that failed (`StopError`).
    pub async fn close(&self, close_code: u16) -> Result<(), crate::StopError> {
        let instance = self.instance.lock().await.take();
        let closed = match instance {
            Some(instance) => instance.close(close_code).await,
            None => Ok(()),
        };
        *self.router.write().await = None;
        closed
    }

    /// Drops the current instance with no stop in order (`Instance::drop_unclosed`), at an end that has no stop: a
    /// listener that ended, a writer that died.
    async fn drop_unclosed(&self) {
        *self.router.write().await = None;
        if let Some(instance) = self.instance.lock().await.take() {
            instance.drop_unclosed();
        }
    }
}

/// The fallback of the listener of `test-server`: the request goes to the router of the current instance.
async fn forward(State(slot): State<Arc<Slot>>, request: Request) -> Response {
    let router = slot.router.read().await.clone();
    match router {
        Some(router) => match tower::ServiceExt::oneshot(router, request).await {
            Ok(response) => response,
            Err(never) => match never {},
        },
        None => {
            let body = json!({"error": {"code": "server_stopped", "message": "the test server stops"}});
            (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
        }
    }
}

/// The temporary data directory of the test server (mode 0700).
fn data_dir() -> anyhow::Result<tempfile::TempDir> {
    crate::private_temp::private_tempdir("ferrobase-test-server-").context("cannot make the temporary data directory of the test server")
}

/// Refuses each value of `listeners.bind` whose address is not 127.0.0.1: the client of the tests connects to that host.
fn only_ipv4_loopback(binds: &[crate::listener_settings::ListenerBind]) -> anyhow::Result<()> {
    use crate::listener_settings::BindForm;
    for bind in binds {
        let on_host = matches!(bind.form, BindForm::Plain(address) if address.ip() == IpAddr::from([127, 0, 0, 1]));
        if !on_host {
            anyhow::bail!(
                "invalid_config: test-server binds a listener on 127.0.0.1 only, as <package>.<name>=127.0.0.1:<port>/plain (@ferrobase/client/testing connects to that host) (key listeners.bind, value {})",
                bind.text()
            );
        }
    }
    Ok(())
}

/// Makes `<data>/db` (0700) and its database file `data.sqlite` (empty, 0600) before the database opens: SQLite gives the
/// WAL and the shared memory file the mode of the database file, so no file of the database is readable by others, whatever
/// the umask is.
fn private_database_files(data: &Path) -> std::io::Result<()> {
    let db = data.join("db");
    std::fs::DirBuilder::new().mode(0o700).create(&db)?;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(db.join("data.sqlite"))?;
    Ok(())
}

/// Resolves at the end of stdin (the test that started the server is gone or has closed the pipe), or when a read fails.
async fn stdin_ended() {
    // Whatever arrives on stdin is dropped: the pipe is only the lifetime of the server.
    let _ = tokio::io::copy(&mut tokio::io::stdin(), &mut tokio::io::sink()).await;
}

/// The real target of the control routes. The job runner and the scheduler are weak, so that an idle server stops them (their
/// drop) before the database closes; a request that waits for them holds them until it answers.
pub(crate) struct Running {
    pub(crate) pool: Arc<Pool>,
    pub(crate) jobs: Weak<Jobs>,
    /// `None` for a backend that runs no scheduler (a seed run starts none).
    pub(crate) cron: Option<Weak<Cron>>,
    pub(crate) clock: Arc<ShiftedClock>,
    pub(crate) auth: Arc<Auth>,
}

impl Control for Running {
    fn settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.pool.settled())
    }

    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (jobs, cron) = (self.jobs.clone(), self.cron.clone());
        // A task that ended with the server ends the wait. A request holds the tasks until it answers, so a stop that comes
        // while a test still waits stops the runner at the end of that request.
        Box::pin(async move {
            let Some(jobs) = jobs.upgrade() else { return };
            let cron = match cron {
                Some(cron) => match cron.upgrade() {
                    Some(cron) => Some(cron),
                    None => return,
                },
                None => None,
            };
            let idle = |cron: &Option<Arc<Cron>>| -> Pin<Box<dyn Future<Output = ()> + Send>> {
                match cron {
                    Some(cron) => Box::pin(cron.idle()),
                    None => Box::pin(std::future::ready(())),
                }
            };
            if !until_quiet(|| idle(&cron), || jobs.idle(), IDLE_ROUNDS).await {
                tracing::warn!(
                    rounds = IDLE_ROUNDS,
                    "/_test/jobs-idle: jobs or schedules were still pending after the last round; it answers anyway"
                );
            }
        })
    }

    fn advance(&self, by_ms: i64) -> Option<i64> {
        self.clock.advance(by_ms)
    }

    fn user(&self, role: String, superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move { make_user(&auth, role, superuser).await })
    }

    fn session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move { session_of(&auth, email).await })
    }
}

/// A user and a session of it, made by the operations of 1c that `ferrobase auth create-user` and `ferrobase auth token` run,
/// as the system (the user row, its credentials and the session row are written by 1c's code, not by a raw write). The
/// password is random and never leaves this function: the token is the way in.
async fn make_user(auth: &Arc<Auth>, role: String, superuser: bool) -> Result<NewUser, UserRefusal> {
    let refuse = |error: AuthError| refusal_of(error, "/_test/user", "the user was not made");
    let id = random::ulid(auth.timer().now_ms()).map_err(refuse)?;
    let password = random::token("Pw-").map_err(refuse)?;
    let create = UserCreate {
        email: format!("{}@example.test", id.to_ascii_lowercase()),
        id: Some(id.clone()),
        name: None,
        username: None,
        role,
        superuser,
        password: Some(password.to_string()),
        password_hash: None,
        invite: None,
    };
    let actor = Actor::System;
    ops::user_create(auth, &actor, create).await.map_err(refuse)?;
    let session_auth = auth.clone();
    let answer = ferrobase_log::spawn_blocking(move || ops::session_token(&session_auth, &actor, &id, false))
        .await
        .map_err(|error| refuse(AuthError::storage(format!("the session task failed: {error}"))))?
        .map_err(refuse)?;
    Ok(NewUser { id: answer.user.id, token: answer.access_token })
}

/// The refusal that an auth error makes. A refusal of the arguments (an unknown role, an unknown user) is the caller's to
/// read; a failure of the storage is not.
fn refusal_of(error: AuthError, route: &str, failed: &str) -> UserRefusal {
    if error.status < 500 {
        UserRefusal {
            status: StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_REQUEST),
            code: error.code.to_string(),
            message: error.message,
        }
    } else {
        tracing::warn!(code = error.code, message = %error.message, "{route} failed");
        UserRefusal { status: StatusCode::INTERNAL_SERVER_ERROR, code: "server_error".to_string(), message: failed.to_string() }
    }
}

/// A session of the user that has `email`, by the operations that `ferrobase auth token` runs, as the system. The user and
/// the session are read and written by 1c's code on a blocking thread (the storage calls block).
async fn session_of(auth: &Arc<Auth>, email: String) -> Result<NewUser, UserRefusal> {
    let refuse = |error: AuthError| refusal_of(error, "/_test/session", "the session was not made");
    let auth = auth.clone();
    let answer = ferrobase_log::spawn_blocking(move || {
        // `resolve_user` also takes an id; this route takes an email only (422 `invalid_email` for another text).
        let email = ferrobase_auth::names::email(&email)?;
        let id = auth.resolve_user(&email)?;
        ops::session_token(&auth, &Actor::System, &id, false)
    })
    .await
    .map_err(|error| refuse(AuthError::storage(format!("the session task failed: {error}"))))?
    .map_err(refuse)?;
    Ok(NewUser { id: answer.user.id, token: answer.access_token })
}

/// The most rounds that `/_test/jobs-idle` waits (`until_quiet`).
const IDLE_ROUNDS: usize = 16;

/// Waits until no job and no schedule is pending. A round waits for the schedules, then for the jobs (a fire of a schedule
/// adds a job, and a job can add a job), then checks the schedules once more without waiting: a schedule that came due
/// while the jobs ran (real time moves on) makes another round. `true` when a check found them quiet, `false` after
/// `rounds` rounds that did not.
async fn until_quiet<C: Future<Output = ()>, J: Future<Output = ()>>(
    mut cron: impl FnMut() -> C,
    mut jobs: impl FnMut() -> J,
    rounds: usize,
) -> bool {
    for _ in 0..rounds {
        cron().await;
        jobs().await;
        if cron().now_or_never().is_some() {
            return true;
        }
    }
    false
}

/// The control routes, all `POST` with a JSON body: `/_test/settled` and `/_test/jobs-idle` answer `{}` when they hold,
/// `/_test/clock` `{"advanceMs": n}` (n of 0 or more) answers `{"now": ms}`, `/_test/user` `{"role": r, "superuser"?: b}`
/// answers `{"id", "token"}` (a new user and an access token of its session), `/_test/session` `{"email": e}` answers the same
/// for the user that has the email (404 `not_found` for none). Each route is behind [`control_guard`].
/// `port` is the port that the server listens on.
pub fn control_router(control: Arc<dyn Control>, port: u16) -> Router {
    Router::new()
        .route("/_test/settled", post(settled))
        .route("/_test/jobs-idle", post(jobs_idle))
        .route("/_test/clock", post(clock))
        .route("/_test/user", post(user))
        .route("/_test/session", post(session))
        .layer(middleware::from_fn_with_state(port, guard))
        .with_state(control)
}

/// The guard of each control route (ruling 26): the peer of the connection is a loopback address, `Host` is
/// `127.0.0.1:<port>` or `localhost:<port>` (no DNS rebinding: a page of another site whose name resolves to 127.0.0.1
/// sends its own name), and `Content-Type` is `application/json` (a browser sends a cross-site form post with no
/// preflight, and only as a form or `text/plain`); else 403 `forbidden`.
fn control_guard(peer: SocketAddr, headers: &HeaderMap, port: u16) -> Result<(), StatusCode> {
    if !is_loopback(peer.ip()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().map_err(|_| StatusCode::FORBIDDEN)?,
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !(is_host_of(host, "127.0.0.1", port) || is_host_of(host, "localhost", port)) {
        return Err(StatusCode::FORBIDDEN);
    }
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).ok_or(StatusCode::FORBIDDEN)?;
    let essence = content_type.split_once(';').map_or(content_type, |(essence, _)| essence).trim();
    if essence.eq_ignore_ascii_case("application/json") { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
}

fn is_host_of(host: &str, name: &str, port: u16) -> bool {
    let Some((given, given_port)) = host.rsplit_once(':') else { return false };
    given.eq_ignore_ascii_case(name) && given_port == port.to_string()
}

/// `127.0.0.0/8`, `::1`, and the IPv4-mapped form of a loopback address (a dual-stack socket reports it).
fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|mapped| mapped.is_loopback()),
    }
}

fn forbidden() -> Response {
    let body = json!({"error": {"code": "forbidden", "message": "the control routes answer only a loopback peer that sends JSON to this server's own host"}});
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}

/// The extractor reads the peer of the connection (`ConnectInfo`), never a header; a router that no server of this crate
/// made has no peer, and the extractor refuses the request.
async fn guard(State(port): State<u16>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request, next: Next) -> Response {
    if control_guard(peer, request.headers(), port).is_ok() { next.run(request).await } else { forbidden() }
}

async fn settled(State(control): State<Arc<dyn Control>>) -> Json<serde_json::Value> {
    control.settled().await;
    Json(json!({}))
}

async fn jobs_idle(State(control): State<Arc<dyn Control>>) -> Json<serde_json::Value> {
    control.jobs_idle().await;
    Json(json!({}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClockBody {
    advance_ms: i64,
}

async fn clock(State(control): State<Arc<dyn Control>>, Json(body): Json<ClockBody>) -> Response {
    if body.advance_ms < 0 {
        let error = json!({"error": {"code": "bad_request", "message": "advanceMs is 0 or more: the clock never moves back"}});
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }
    match control.advance(body.advance_ms) {
        Some(now) => Json(json!({"now": now})).into_response(),
        None => {
            let error = json!({"error": {"code": "bad_request", "message": "advanceMs would overflow the clock: it did not move"}});
            (StatusCode::BAD_REQUEST, Json(error)).into_response()
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserBody {
    role: String,
    #[serde(default)]
    superuser: bool,
}

/// `{"role": "member", "superuser": false}`: a new user and an access token of a new session of it. The route is behind
/// [`control_guard`] like the others, and it exists only in `test-server`, whose database is its own temporary one, so a
/// superuser that it makes exists only there (ruling 25).
async fn user(State(control): State<Arc<dyn Control>>, Json(body): Json<UserBody>) -> Response {
    match control.user(body.role, body.superuser).await {
        Ok(made) => Json(json!({"id": made.id, "token": made.token})).into_response(),
        Err(refusal) => (refusal.status, Json(json!({"error": {"code": refusal.code, "message": refusal.message}}))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionBody {
    email: String,
}

/// `{"email": "ann@example.test"}`: a session of the user that has the email, as `{"id", "token"}`; 404 `not_found` for no
/// such user. It is the way into a seeded user without its password (ruling 20). It is in [`control_router`] only, which
/// only `test-server` serves: no password is needed because the route mints a session for any email, so it must never be on
/// `serve` or `dev`.
async fn session(State(control): State<Arc<dyn Control>>, Json(body): Json<SessionBody>) -> Response {
    match control.session(body.email).await {
        Ok(made) => Json(json!({"id": made.id, "token": made.token})).into_response(),
        Err(refusal) => (refusal.status, Json(json!({"error": {"code": refusal.code, "message": refusal.message}}))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

    use std::{cell::Cell, future::Future, pin::Pin};

    use super::{control_guard, data_dir, until_quiet};

    #[test]
    fn the_temporary_data_directory_is_private() {
        let data = data_dir().unwrap();
        assert_eq!(crate::private_temp::mode_of(data.path()), 0o700);
    }

    const PORT: u16 = 4321;

    type Wait = Pin<Box<dyn Future<Output = ()>>>;

    /// The wait for the jobs loops: a schedule that is due again after the jobs ended (a run that took a minute) makes one
    /// more round, each round waits for the schedules and then for the jobs, and the loop ends when a check of the schedules
    /// finds them quiet, or after the bound of rounds (then it says so).
    #[tokio::test]
    async fn the_wait_for_the_jobs_loops_until_the_schedules_are_quiet_in_a_bounded_number_of_rounds() {
        // Each round calls `cron` twice: to wait, and to check at once. The check is not ready in the first `due` rounds.
        let run = |due: usize| async move {
            let calls = Cell::new(0_usize);
            let rounds = Cell::new(0_usize);
            let cron = || -> Wait {
                calls.set(calls.get() + 1);
                let checking = calls.get().is_multiple_of(2);
                if checking && calls.get() / 2 <= due { Box::pin(std::future::pending()) } else { Box::pin(async {}) }
            };
            let jobs = || -> Wait {
                rounds.set(rounds.get() + 1);
                Box::pin(async {})
            };
            let quiet = until_quiet(cron, jobs, 4).await;
            (quiet, rounds.get())
        };
        assert_eq!(run(0).await, (true, 1), "quiet at the first check");
        assert_eq!(run(2).await, (true, 3), "a schedule due after the jobs makes another round");
        assert_eq!(run(10).await, (false, 4), "the bound ends the loop and says that it was not quiet");
    }

    fn headers(host: Option<&str>, content_type: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(host) = host {
            headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        }
        if let Some(content_type) = content_type {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());
        }
        headers
    }

    fn right() -> HeaderMap {
        headers(Some("127.0.0.1:4321"), Some("application/json"))
    }

    fn peer(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    /// X5: the peer must be a loopback address (IPv4, IPv6, or an IPv4-mapped IPv6 loopback); each other address is
    /// refused, also one that looks like it.
    #[test]
    fn the_loopback_check_refuses_each_other_peer() {
        for good in ["127.0.0.1:5000", "127.9.9.9:1", "[::1]:5000", "[::ffff:127.0.0.1]:5000"] {
            assert_eq!(control_guard(peer(good), &right(), PORT), Ok(()), "{good}");
        }
        for bad in [
            "203.0.113.7:4000",
            "10.0.0.1:1",
            "192.168.1.5:1",
            "0.0.0.0:1",
            "128.0.0.1:1",
            "[::]:1",
            "[2001:db8::1]:1",
            "[::ffff:10.0.0.1]:1",
            "[::ffff:203.0.113.7]:1",
            "[fe80::1]:1",
        ] {
            assert_eq!(control_guard(peer(bad), &right(), PORT), Err(StatusCode::FORBIDDEN), "{bad}");
        }
    }

    /// The host must be this server by its two names and its port; a name that resolves to 127.0.0.1 is not enough
    /// (DNS rebinding), and a request with no host or two hosts is refused.
    #[test]
    fn only_the_two_loopback_names_with_the_port_pass_the_host_check() {
        let loopback = peer("127.0.0.1:5000");
        for good in ["127.0.0.1:4321", "localhost:4321", "LOCALHOST:4321"] {
            assert_eq!(control_guard(loopback, &headers(Some(good), Some("application/json")), PORT), Ok(()), "{good}");
        }
        for bad in [
            "evil.example:4321",
            "127.0.0.1:4322",
            "127.0.0.1",
            "localhost",
            "localhost:4321.evil.example",
            "127.0.0.1:4321 ",
            "[::1]:4321",
        ] {
            assert_eq!(control_guard(loopback, &headers(Some(bad), Some("application/json")), PORT), Err(StatusCode::FORBIDDEN), "{bad}");
        }
        assert_eq!(control_guard(loopback, &headers(None, Some("application/json")), PORT), Err(StatusCode::FORBIDDEN));
        let mut two = right();
        two.append(header::HOST, HeaderValue::from_static("localhost:4321"));
        assert_eq!(control_guard(loopback, &two, PORT), Err(StatusCode::FORBIDDEN));
    }

    /// A page of another site can send `text/plain`, a form type or no type without a preflight; only JSON passes.
    #[test]
    fn only_json_passes_the_content_type_check() {
        let loopback = peer("127.0.0.1:5000");
        for good in ["application/json", "application/json; charset=utf-8", "Application/JSON"] {
            assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), Some(good)), PORT), Ok(()), "{good}");
        }
        for bad in [
            "text/plain",
            "text/plain;charset=UTF-8",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
            "application/jsonx",
            "application/json-seq",
            "",
        ] {
            assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), Some(bad)), PORT), Err(StatusCode::FORBIDDEN), "{bad}");
        }
        assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), None), PORT), Err(StatusCode::FORBIDDEN));
    }
}
