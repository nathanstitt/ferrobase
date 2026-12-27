//! `ferrobase test-server`: the harness of the tests of an app (ruling 25).
//!
//! It is `serve` on 127.0.0.1 with a free port, a temporary data directory that it makes and removes (there is no option
//! for a data directory: the control routes move the clock, so they must never reach a real database), a shifted clock,
//! and the control routes below `/_test/`. The control router is merged only when `Settings::harness` is set, and only
//! [`run`] sets it: `serve` and `dev` have none of the routes.
use std::{
    future::{Future, IntoFuture as _},
    net::{IpAddr, SocketAddr},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Weak},
};

use anyhow::Context;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use ferrobase_auth::{Actor, Auth, AuthError, mail::Mail, ops, ops::UserCreate, random, service::SessionAnswer, throttle::Throttles};
use ferrobase_data::{Authority, CollectionName, Database, Op, Origin, Row, RowId, ShiftedClock};
use ferrobase_js::{Cron, CronRefusal, CronWaits, Jobs};
use ferrobase_sync::server::Hub;
use futures_util::FutureExt;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use crate::{Settings, build_command::json_line, mail_service::MailService, push_service::PushService};

/// How many captured mails a start of `ferrobase test-server` keeps in memory for `/_test/mail` (ruling 10): a test that
/// sends more sees only the last ones.
pub const MAIL_KEPT: usize = 1_000;

/// The number of captured mails that the mail service of a start with `settings` keeps in memory: [`MAIL_KEPT`] for a
/// start of the harness (only [`run`] sets it), none for `serve` and the others (owner answer 1: the mails hold live links
/// and tokens).
pub(crate) fn mail_kept(settings: &Settings) -> Option<usize> {
    settings.harness.as_ref().map(|_| MAIL_KEPT)
}

/// The most bytes of the body of a control route (ruling 11: the body of `/_test/record`); a longer body is 413.
const BODY_MAX: usize = 1 << 20;

/// The most bytes of a filter of `/_test/mail` (`to`, `kind`).
const MAIL_FILTER_MAX: usize = 320;

/// The header of the control token (plan test-e2e, Task 5 review): each request to a control route of test-server sends the
/// token of the ready line in it, else the control guard answers 403 `forbidden`.
pub const CONTROL_HEADER: &str = "x-ferrobase-control";

/// The path of the claim route (plan test-e2e, Task 6 fix round 1): the one control route that takes a claim code in place
/// of the control token.
pub const CLAIM_PATH: &str = "/_test/claim";

/// The most time that a claim code lives, on the clock of the instance (the clock of auth): 30 s.
pub const CLAIM_LIFE_MS: i64 = 30_000;

/// The most claim codes that one instance holds at a time; a claim past it is refused with 503 `too_many_claims`.
const CLAIMS_MAX: usize = 1_000;

/// The claim codes of one instance (plan test-e2e, Task 6 fix round 1). `/_test/session` with `"cookie": true, "claim":
/// true` (a control call with the token, from the Node harness) keeps the `Set-Cookie` of the session that it made under a
/// new random code, and answers the code in place of the cookie. `/_test/claim {"code"}` answers that `Set-Cookie` one
/// time. So a browser context takes the cookie with no control token: the token is never in a request of the browser,
/// so never in a Playwright trace. A code gives only the cookie of the session of its own call, ends at its first use or
/// after [`CLAIM_LIFE_MS`], and lives in memory only: each instance (each open, so each reset) has its own empty set.
#[derive(Default)]
pub struct Claims {
    codes: std::sync::Mutex<std::collections::HashMap<String, Claim>>,
}

/// One claim code: the cookie it gives and its end on the clock of the instance.
struct Claim {
    set_cookie: HeaderValue,
    ends_ms: i64,
}

impl std::fmt::Debug for Claims {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Claims(..)")
    }
}

impl Claims {
    fn codes(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Claim>> {
        // A panic under the lock leaves a map that is still whole (each change is one insert or one remove).
        self.codes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A new code for `set_cookie`, which ends at `now_ms + CLAIM_LIFE_MS`. The ended codes go first.
    fn add(&self, set_cookie: HeaderValue, now_ms: i64) -> Result<String, UserRefusal> {
        let code = random::token("fbcl_").map_err(|error| refusal_of(error, "/_test/session", "the claim code was not made"))?;
        let mut codes = self.codes();
        codes.retain(|_, claim| claim.ends_ms > now_ms);
        if codes.len() >= CLAIMS_MAX {
            return Err(UserRefusal {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "too_many_claims".to_string(),
                message: format!("the server holds {CLAIMS_MAX} claim codes that are not used yet"),
            });
        }
        codes.insert(code.to_string(), Claim { set_cookie, ends_ms: now_ms.saturating_add(CLAIM_LIFE_MS) });
        Ok(code.to_string())
    }

    /// The cookie of `code` when the code is known and has not ended at `now_ms`; the code is gone after this call in each
    /// case, so a second use gets `None`.
    fn take(&self, code: &str, now_ms: i64) -> Option<HeaderValue> {
        let claim = self.codes().remove(code)?;
        (claim.ends_ms > now_ms).then_some(claim.set_cookie)
    }
}

/// The path of the reset route, which is on the outer router of test-server (ruling 1e), not in [`control_router`].
pub const RESET_PATH: &str = "/_test/reset";

/// The control token of one start of test-server: 32 bytes of the OS random source, made one time per process and the same
/// across resets. It is only in the ready line on stdout (`controlToken`): never in a log, a reset answer or a `Debug` text.
/// Another process of the same user that cannot read that stdout cannot use the control routes, even from a loopback peer.
#[derive(Clone)]
pub struct ControlToken(Arc<zeroize::Zeroizing<String>>);

impl ControlToken {
    /// A new random token.
    ///
    /// # Errors
    ///
    /// The OS gives no random bytes.
    pub fn generate() -> anyhow::Result<ControlToken> {
        let token = random::token("fbc_").map_err(|error| anyhow::anyhow!("cannot make the control token: {}", error.message))?;
        Ok(ControlToken(Arc::new(token)))
    }

    /// The text of the token, for the ready line (and for a test that sends it).
    #[must_use]
    pub fn text(&self) -> &str {
        self.0.as_str()
    }

    /// Whether `given` is the token, in constant time.
    fn matches(&self, given: &[u8]) -> bool {
        ferrobase_data::mac_eq(self.0.as_bytes(), given)
    }
}

impl std::fmt::Debug for ControlToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ControlToken(..)")
    }
}

/// What the control guard checks a request against: the port of the listener (the `Host`) and the control token.
#[derive(Debug, Clone)]
struct GuardState {
    port: u16,
    token: ControlToken,
}

/// What the control routes act on.
///
/// It is `pub`, not behind `test-support`: test-server of a release build serves the control routes through it
/// (`instance.rs` gives [`control_router`] the running instance), and the integration tests implement it with a stub to
/// drive [`control_router`] alone.
pub trait Control: Send + Sync {
    /// Resolves when no `after` run runs and none is due (a run that waits for a later retry does not hold it), with
    /// the counts of the failures of the after runner (ruling 18 of g88); `None` when the after runner is gone (the
    /// server stops), so no count is known.
    fn settled(&self) -> Pin<Box<dyn Future<Output = Option<Settled>> + Send>>;
    /// Resolves when no schedule is due, no job runs and no job is due. Refused with `job_end_failed` when the end of a
    /// job run since the start was not stored.
    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>>;
    /// Waits as [`Control::jobs_idle`], then moves the clock to each next waiting job that is due within `within_ms` of the
    /// time of the call, and waits again. Refused with `drain_limit` past 1,000 moves, and as `jobs_idle`.
    fn jobs_drain(&self, within_ms: i64) -> Pin<Box<dyn Future<Output = Result<Drained, UserRefusal>> + Send>>;
    /// The waiting jobs in run order: the answer of `/_test/jobs-list`.
    fn jobs_list(&self) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, UserRefusal>> + Send>>;
    /// Moves the clock forward and gives the time now, in milliseconds since the Unix epoch; `None` (and the clock does not
    /// move) when the time would overflow.
    fn advance(&self, by_ms: i64) -> Option<i64>;
    /// Fires the schedule `name` of `package` one time, at the time of the clock; its next run stays. Refused with 404
    /// `unknown_schedule`, and with 409 `already_queued` when the run adds no job. The scheduler has enqueued the job when
    /// this resolves.
    fn cron_run(&self, package: String, name: String) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>>;
    /// The time of the clock of the instance (the clock of auth), in milliseconds since the Unix epoch: the clock of the
    /// claim codes.
    fn now_ms(&self) -> i64;
    /// Makes a user of `role` (a superuser when `superuser`) and a session of it.
    fn user(&self, role: String, superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>>;
    /// Makes a session of the user that has `email` (a seeded user, whose password the test does not need).
    fn session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>>;
    /// As [`Control::session`], for a browser: the session has a refresh token, which is only in the `Set-Cookie` of the
    /// answer (rulings 20 and 21).
    fn browser_session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<BrowserSession, UserRefusal>> + Send>>;
    /// The captured mails that the server keeps (ruling 10), the oldest first, each as `/_test/mail` gives it.
    fn mails(&self) -> Vec<serde_json::Value>;
    /// The mails that auth did not send and no error reports (plan test-e2e, Task 5c: a throttle, an address of no user),
    /// the last [`MAIL_KEPT`], the oldest first, each as `{to, kind, reason}`.
    fn dropped_mails(&self) -> Vec<serde_json::Value>;
    /// The count of the mails of [`Control::dropped_mails`] since the open, also those that left the last [`MAIL_KEPT`].
    fn dropped_count(&self) -> u64;
    /// Resolves when the mail queue of auth is empty and no mail job of it runs (`Auth::mails_settled`: a signal on each
    /// change of the counts, no poll). It waits only for jobs that are queued, so it ends when the queue drains.
    fn mails_settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// The last captured pushes (`PushService::captured`), the oldest first.
    fn pushes(&self) -> Vec<serde_json::Value>;
    /// The sync sockets that are open now.
    fn open_sockets(&self) -> usize;
    /// A read or a write of one record with full authority (ruling 11): the answer of `/_test/record`.
    fn record(&self, request: RecordRequest) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, UserRefusal>> + Send>>;
}

/// The end of a drain (`/_test/jobs-drain`): the time of the clock, and the moves of the clock that it made.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Drained {
    /// In milliseconds since the Unix epoch.
    pub now: i64,
    /// The moves of the clock.
    pub rounds: u32,
}

/// A session that `/_test/session` with `cookie: true` made: the user and its access token, and the `Set-Cookie` of its
/// refresh token, which auth code wrote (`browser_session_response`).
#[derive(Debug, Clone)]
pub struct BrowserSession {
    /// The id of the user and the access token.
    pub user: NewUser,
    /// The `Set-Cookie` value of the refresh token (spec 7.2).
    pub set_cookie: HeaderValue,
}

/// What `/_test/record` does (ruling 11).
#[derive(Debug, Clone, PartialEq)]
pub enum RecordRequest {
    /// Reads one record.
    Get {
        /// The collection.
        collection: CollectionName,
        /// The id of the record.
        id: RowId,
    },
    /// Makes a record.
    Create {
        /// The collection.
        collection: CollectionName,
        /// The record; a new id when it has none.
        data: Row,
    },
    /// Changes fields of a record.
    Update {
        /// The collection.
        collection: CollectionName,
        /// The id of the record.
        id: RowId,
        /// The fields to change and their new values.
        data: Row,
    },
    /// Deletes a record.
    Delete {
        /// The collection.
        collection: CollectionName,
        /// The id of the record.
        id: RowId,
    },
}

/// What `/_test/settled` answers (ruling 18 of g88): the counts of the after runner since the start of the server or
/// the last reset (each instance has its own after runner). A test that expects no failed hook asserts that both are 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settled {
    /// The `after` runs that ended `failed` (`after_hook_failed`).
    pub after_failed: u64,
    /// The failed attempts of the `after` runs, the last attempt of a `failed` run too.
    pub after_attempts_failed: u64,
}

/// A user that `/_test/user` made: its id and an access token of a new session of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUser {
    /// The id of the user.
    pub id: String,
    /// The access token.
    pub token: String,
}

/// Why a control route (`/_test/user`, `/_test/session`, `/_test/record`) did not do its work: the status and the error of
/// the answer.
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
    /// The clock of the writer, so of the jobs, the cron and the timers, and of auth (Task 5b). The limits of the hooks and
    /// of the calls stay on real time (ruling 27).
    pub(crate) clock: Arc<ShiftedClock>,
    /// The control token of the process: each instance that a reset opens takes the same one.
    pub(crate) control: ControlToken,
    /// Whether auth counts the limits of spec 14.2 (plan test-e2e, Task 5c): held unless `--set test.throttles=on`; a reset
    /// with `"throttles"` sets it for its new instance.
    pub(crate) throttles: Throttles,
    /// `--set test.cron=held`: only a move of the clock fires a schedule. A reset keeps it.
    pub(crate) cron_held: bool,
}

impl Harness {
    /// What ends the waits of the scheduler of each instance of the test server.
    pub(crate) fn cron_waits(&self) -> CronWaits {
        if self.cron_held { CronWaits::Held(self.clock.as_ref().clone()) } else { CronWaits::Real }
    }

    /// The parts of auth of each instance of the test server (plan test-e2e, Task 5b): auth reads the shifted clock, so
    /// `/_test/clock` moves the end of a session, of an access token and of a link, and a reset sets it for auth too.
    fn auth(&self) -> crate::AuthServe {
        crate::AuthServe::product_on(self.clock.clone())
    }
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
    /// The trusted proxies (`--trusted-proxy`, CIDR ranges): each one is a flag of the key `http.trustedProxy`, and the
    /// layers check it as a value of that key.
    pub trusted_proxy: Vec<String>,
    /// The limits of routes and of `fetch` (`--route-*` and `--fetch-*`). Each setting of server code that no flag gives
    /// comes from the layers, as for `serve` (the process env; the data directory is new, so it has no `.env`): a test
    /// can raise the limit of an `after` hook that waits for the test.
    pub server_code: crate::ServerCodeFlags,
    /// The binds and the limits of the listeners (`--listen`, `--listeners-*`; plan 3c-2, ruling 4). Each key that no flag
    /// gives comes from the layers, as for `serve`. Each JS listener that no `--listen` names is bound on 127.0.0.1 with a
    /// free port (ruling 5).
    pub listeners: crate::listener_settings::ListenerFlags,
    /// A lower `max_structs` of the Yjs decode limits (`--test-yjs-max-structs`), from 1 to the limit of production.
    pub yjs_max_structs: Option<usize>,
    /// `--always-reuse-runtimes`: each shared thread keeps every runtime of a call that ended clean
    /// (`PoolSettings::always_reuse_runtimes`). No key of the layers gives it.
    pub always_reuse_runtimes: bool,
    /// Each `--set <key>=<value>` (ruling 6): any key except those that test-server owns (`OWNED_KEYS`). In the value of
    /// a link template (`ORIGIN_KEYS`) a leading `{origin}` is the origin of the test server (ruling 6a).
    pub set: Vec<(String, String)>,
}

/// The keys that test-server sets itself (ruling 6): a `--set` of one of them, or of a key below one, is refused with
/// `invalid_config`. Mail and push are captured, TLS is off, the public URL is the address of the listener, and the
/// listeners have their own flags.
const OWNED_KEYS: [&str; 5] = ["mail", "push", "tls", "http.publicUrl", "listeners"];

/// The link templates whose leading [`ORIGIN`] the test server replaces with its own origin (ruling 6a). A test cannot
/// know the port before the start, and `Template::parse` takes no relative URL. `auth.urls.oauthReturnNative` has a
/// scheme of the app, not an origin.
const ORIGIN_KEYS: [&str; 6] =
    ["auth.urls.reset", "auth.urls.verify", "auth.urls.emailChange", "auth.urls.invite", "auth.urls.setup", "auth.urls.oauthReturn"];

/// The token of the origin of the test server in a link template of `--set`.
const ORIGIN: &str = "{origin}";

/// The key of the switch of the throttles (plan test-e2e, Task 5c): `--set test.throttles=on` counts the limits of spec 14.2
/// as `serve` does, `off` (the default) holds them. A key of test-server only: it never reaches the layers, so `serve` and
/// `dev` refuse it as each unknown key.
pub const THROTTLES_KEY: &str = "test.throttles";

/// The value of [`THROTTLES_KEY`] in `set` (the last one wins, as for each `--set`), and the other pairs.
fn throttles_of(set: Vec<(String, String)>) -> anyhow::Result<(Throttles, Vec<(String, String)>)> {
    let mut throttles = Throttles::Held;
    let mut rest = Vec::with_capacity(set.len());
    for (key, value) in set {
        if key != THROTTLES_KEY {
            rest.push((key, value));
            continue;
        }
        throttles = match value.as_str() {
            "on" => Throttles::Counted,
            "off" => Throttles::Held,
            _ => anyhow::bail!("invalid_config: --set {THROTTLES_KEY} takes on or off, not {value:?}"),
        };
    }
    Ok((throttles, rest))
}

/// The key of the hold of the schedules (G146): `--set test.cron=held` fires a schedule only at a move of the clock,
/// `real` (the default) by the time of the clock. A key of test-server only, as [`THROTTLES_KEY`].
pub const CRON_KEY: &str = "test.cron";

/// True when the value of [`CRON_KEY`] in `set` is `held` (the last one wins), and the other pairs.
fn cron_of(set: Vec<(String, String)>) -> anyhow::Result<(bool, Vec<(String, String)>)> {
    let mut held = false;
    let mut rest = Vec::with_capacity(set.len());
    for (key, value) in set {
        if key != CRON_KEY {
            rest.push((key, value));
            continue;
        }
        held = match value.as_str() {
            "held" => true,
            "real" => false,
            _ => anyhow::bail!("invalid_config: --set {CRON_KEY} takes held or real, not {value:?}"),
        };
    }
    Ok((held, rest))
}

/// The `--set` pairs as the layers take them: a key that test-server owns is refused, and a leading [`ORIGIN`] in the value
/// of a link template becomes `origin`. [`THROTTLES_KEY`] and [`CRON_KEY`] are taken out before ([`throttles_of`],
/// [`cron_of`]).
fn set_flags(set: Vec<(String, String)>, origin: &str) -> anyhow::Result<Vec<(String, String)>> {
    set.into_iter()
        .map(|(key, value)| {
            let owned = OWNED_KEYS.iter().any(|owned| key.strip_prefix(owned).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')));
            if owned {
                anyhow::bail!(
                    "invalid_config: test-server sets mail.*, push.*, tls.*, http.publicUrl and listeners.* itself, so \
                     --set cannot give them (key {key}); a listener has --listen and the --listeners-* flags"
                );
            }
            let value = match value.strip_prefix(ORIGIN) {
                Some(rest) if ORIGIN_KEYS.contains(&key.as_str()) => format!("{origin}{rest}"),
                _ => value,
            };
            Ok((key, value))
        })
        .collect()
}

/// What the ready line of test-server and its reset answer take from the ready value of an instance (ruling 4): `seed`
/// (`{day, startMs, utcOffsetMinutes, env, key}`, when the app has a seed) and `setupToken` (while no superuser exists).
fn instance_fields(line: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    ["seed", "setupToken"].into_iter().filter_map(|key| line.get(key).map(|value| (key.to_string(), value.clone()))).collect()
}

/// `ferrobase test-server --app <dir> [--prebuilt <dir>] [--trusted-proxy <CIDR>]... [--set <key>=<value>]...`: `serve`
/// with a temporary data directory, the shifted clock and the control routes. It prints one ready line
/// `{"event":"ready","url":...,"buildId":...,"controlToken":...}` (the token that each request to a control route sends in
/// [`CONTROL_HEADER`]; with `"listeners": {"<package>.<name>": port}` when a listener is bound,
/// `"seed": {"day": "YYYY-MM-DD", "startMs": ms, "utcOffsetMinutes": minutes, "env": name, "key": key}` when the app has a
/// seed, and `"setupToken"` while no superuser exists) and stops at the end of its stdin or at SIGTERM or SIGINT, then
/// removes its data directory and its build directory. It binds its listener itself and serves the instance through a
/// [`Slot`]; SIGHUP is ignored (plan test-e2e, rulings 1a and 1b). `/_test/reset` opens a new instance on a new data
/// directory under the same listener (rulings 1-3, 1d, 1e), with the same settings (so the same trusted proxies); a reset
/// that fails stops it with an error.
///
/// # Errors
///
/// As `serve`, and a temporary directory that cannot be made or removed.
pub async fn run(args: TestServerArgs) -> anyhow::Result<()> {
    // Never above production: a test server has no higher decode limit than a server of an app (ruling 25).
    let most = ferrobase_yjs::PRODUCTION_READ_LIMITS.max_structs;
    if let Some(given) = args.yjs_max_structs
        && !(1..=most).contains(&given)
    {
        anyhow::bail!("invalid_config: --test-yjs-max-structs is from 1 to {most}, not {given}");
    }
    let data = data_dir()?;
    private_database_files(data.path()).context("cannot make the database files of the test server private")?;
    let first = data.path().to_path_buf();
    // A reset replaces the directory (ruling 2): the one that is current at the end is the one to remove.
    let dirs = Arc::new(DataDir::new(data));
    let signals = crate::stop_signal().context("cannot catch SIGTERM and SIGINT")?;
    let stop = async move {
        tokio::select! {
            signal = signals => signal,
            () = stdin_ended() => "the end of stdin",
        }
    };
    let control = ControlToken::generate()?;
    let ready_token = control.clone();
    let ready = move |line: &serde_json::Value| -> anyhow::Result<()> {
        use std::io::Write;
        // The control token is in this line on stdout only: never in the log, never in a reset answer.
        let mut ready = json!({"event": "ready", "url": line["url"], "buildId": line["buildId"], "controlToken": ready_token.text()});
        if let Some(listeners) = line.get("listeners") {
            ready["listeners"] = listeners.clone();
        }
        if let Some(fields) = ready.as_object_mut() {
            fields.extend(instance_fields(line));
        }
        // The setup token is in this line on stdout and in the reset answer only, never in the log (ruling 5).
        print!("{}", json_line(&ready));
        std::io::stdout().flush()?;
        Ok(())
    };
    // The one listener of the process (ruling 1a): each instance opens under it, so the URL stays. It is bound before the
    // settings are read, so that the public URL and the link templates have its port (ruling 6a).
    let tcp = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.context("cannot listen on 127.0.0.1")?;
    let origin = format!("http://127.0.0.1:{}", tcp.local_addr().context("cannot read the port of the listener")?.port());
    // The public URL is the server's own address with its port: the links of the mails reach the server. A local origin may
    // still open a socket and call `/api/auth` on any port (1c spec 24).
    let mut flags = vec![("http.publicUrl".to_string(), origin.clone())];
    // The flags of the listeners are flags of their keys: the layers check each value as the value of its key.
    flags.extend(args.listeners.flags());
    flags.extend(args.trusted_proxy.into_iter().map(|range| ("http.trustedProxy".to_string(), range)));
    crate::serve_settings::refuse_doubled(&crate::serve_settings::ServeGiven::default(), &args.server_code, &args.set)?;
    let (throttles, set) = throttles_of(args.set)?;
    let (cron_held, set) = cron_of(set)?;
    let set = set_flags(set, &origin)?;
    let auth = crate::AuthStart { flags, set, no_config: true, ..crate::AuthStart::default() };
    // The environment of the seed (ruling 20): `--env`, else `seed.env`, else `test`. The start seeds only an app that a
    // package seeds; an app with no seed writes no cache. The layers are the start's own, read one time here.
    let registry = crate::serve_settings::registry().context("cannot make the registry of the settings")?;
    let layers = crate::serve_settings::layers(&first, Some(&args.app), args.prebuilt.as_deref(), &auth)?;
    let seed_on_start = crate::seed_snapshot::on_start_of(args.env.as_deref(), &args.app, &layers, &registry, "test")?;
    let mut server_code = args.server_code;
    let filled = server_code.fill_from(&layers, &registry)?;
    let mut server_code = server_code.settings_with_sources(&filled)?;
    server_code.always_reuse_runtimes = args.always_reuse_runtimes;
    server_code.listeners = crate::listener_settings::ListenerSettings::resolve(&layers, &registry, server_code.places())?;
    // `@ferrobase/client/testing` gives each listener of the ready line the host 127.0.0.1 (the line has the ports only),
    // so a bind on another address is refused here, with its key.
    only_ipv4_loopback(&crate::listener_settings::resolve(&layers, &registry)?)?;
    let mut sync = crate::SyncSettings::default();
    if let Some(max_structs) = args.yjs_max_structs {
        sync.yjs.limits.read_limits.max_structs = max_structs;
    }
    let settings = Settings {
        sync,
        // The clock of the writer and of the JS listeners (their idle and frame limits; plan 3c-2, ruling 17, fact B4).
        harness: Some(Harness { clock: Arc::new(ShiftedClock::new()), control, throttles, cron_held }),
        js_listener_defaults: true,
        server_code,
        auth,
        layers: Some(layers),
        seed_on_start: Some(seed_on_start),
        ..Settings::default()
    };
    // Without `--prebuilt`, one build for the life of the process, outside the data directory (ruling 1c).
    let web = match &args.prebuilt {
        Some(dir) => Web::Prebuilt(dir.clone()),
        None => Web::Build(
            crate::private_temp::private_tempdir("ferrobase-test-build-").context("cannot make the build directory of the test server")?,
        ),
    };
    let served = serve_bound(Bound { app: &args.app, data: &first, dirs: &dirs, web: &web, settings }, tcp, stop, ready).await;
    // The database closed in order before `serve_bound` returned, and each reset ended before it (each end of
    // `serve_bound` waits for the slot): nothing writes in the directories now.
    let removed = match dirs.take() {
        Some(data) => data.close().context("cannot remove the temporary data directory of the test server"),
        None => Ok(()),
    };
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

/// The data directory of the current instance of the test server. A reset removes the old one and puts a new one here
/// (ruling 2); `run` removes the one that is here at the end.
struct DataDir(std::sync::Mutex<Option<tempfile::TempDir>>);

impl DataDir {
    fn new(dir: tempfile::TempDir) -> DataDir {
        DataDir(std::sync::Mutex::new(Some(dir)))
    }

    fn take(&self) -> Option<tempfile::TempDir> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    fn put(&self, dir: tempfile::TempDir) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dir);
    }
}

/// What each instance of the test server opens: the app, the data directory of the first one, the place of the current
/// one, the web build and the settings.
struct Bound<'a> {
    app: &'a Path,
    data: &'a Path,
    dirs: &'a Arc<DataDir>,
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
    let Bound { app, data, dirs, web, settings } = bound;
    tokio::pin!(stop);
    let port = tcp.local_addr().context("cannot read the port of the listener")?.port();
    let built;
    let prebuilt = match web {
        Web::Prebuilt(dir) => dir.as_path(),
        Web::Build(dir) => {
            let (interrupt, interrupted) = crate::build_command::Interrupt::manual();
            let loaded_memory_max = settings.server_code.pool().runtime.loaded_memory_max_bytes;
            let build = build_once(app, dir.path(), interrupted, loaded_memory_max);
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
    // One count of the kept runtimes for the whole process, so one bound for each instance that a reset opens: a kept
    // runtime is a thread that the closed instance could not take back, and it stays after the close.
    let engine_counts = ferrobase_js::EngineCounts::new();
    let kept = engine_counts.clone().full();
    tokio::pin!(kept);
    // The settings of each reset: a clone of the first, read once (ruling 2).
    let mut again = settings.clone();
    let harness = settings.harness.as_ref().context("test-server starts with a harness")?;
    let (control, auth) = (harness.control.clone(), harness.auth());
    let spec = crate::InstanceSpec {
        app_dir: app,
        data,
        prebuilt: Some(prebuilt),
        source_maps: false,
        settings,
        auth,
        engine_counts: engine_counts.clone(),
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
    // Ruling 1d: each reset binds the listeners on the ports of the ready line of the first open.
    if let Some(ports) = line.get("listeners").and_then(serde_json::Value::as_object) {
        same_listener_ports(&mut again, ports);
    }
    // A writer that dies takes no more writes: the server stops (part 1 fixes, M3). The wait follows the current instance:
    // a reset closes the old one, whose wait then ends, and the loop takes the wait of the new one.
    let mut writer_end: WriterEnd = Box::pin(instance.writer_end());
    let reopen = Reopen {
        app: app.to_path_buf(),
        prebuilt: prebuilt.to_path_buf(),
        settings: std::sync::Mutex::new(again),
        engine_counts,
        port,
        control,
        dirs: Arc::clone(dirs),
    };
    let slot = Slot::with_reset(instance, reopen);
    let mut generations = slot.state.subscribe();
    let mut seen = 0;
    let mut served = slot.serve_until_failed(tcp);
    let end = loop {
        tokio::select! {
            served = &mut served => break End::Served(served),
            signal = &mut stop => {
                tracing::info!(event = "stopping", signal, "a signal stops the server");
                break End::Stop { kept_full: false };
            }
            () = &mut kept => {
                tracing::info!(event = "stopping", "the engine kept too many runtimes; the server stops");
                break End::Stop { kept_full: true };
            }
            end = &mut writer_end => match slot.follow(&mut seen).await {
                Follow::Same => break End::WriterDied(end),
                Follow::New(next) => writer_end = next,
                // A failed reset: the listener ends once the answers in flight are written (`serve_until_failed`).
                Follow::Gone => writer_end = Box::pin(std::future::pending()),
            },
            Ok(()) = generations.changed() => {
                if let Follow::New(next) = slot.follow(&mut seen).await {
                    writer_end = next;
                }
            }
        }
    };
    match end {
        End::Served(served) => {
            slot.drop_unclosed().await;
            slot.failed()?;
            served?;
            Ok(())
        }
        End::WriterDied(end) => {
            tracing::error!(event = "stopping", writer = %end, "writer_died: the writer of the database ended; the server stops");
            slot.drop_unclosed().await;
            anyhow::bail!("writer_died: the writer of the database ended ({end}); the server stopped");
        }
        End::Stop { kept_full } => {
            // The listener accepts no connection during the close (its accept future is not polled): a new connection
            // waits in the backlog and is reset when the listener drops after the close. A connection that it accepted
            // before goes on to its end on its own task, so each open sync socket gets its close frame. A reset that runs
            // ends first: the close waits for the slot.
            slot.close(ferrobase_sync::server::CLOSE_GOING_AWAY).await?;
            drop(served);
            slot.failed()?;
            if kept_full {
                anyhow::bail!("kept_runtimes_full: the engine kept more runtimes than its bound; the server stopped in order");
            }
            Ok(())
        }
    }
}

/// The wait for the end of the writer of the current instance.
type WriterEnd = Pin<Box<dyn Future<Output = String> + Send>>;

/// Why the loop of [`serve_bound`] ended.
enum End {
    /// The listener ended: an error of it, or the end after a failed reset.
    Served(std::io::Result<()>),
    /// A signal or the end of stdin, or the kept runtimes (`kept_full`).
    Stop { kept_full: bool },
    /// The writer of the current instance ended, with no reset.
    WriterDied(String),
}

/// Ruling 1d: the binds of `listeners.bind` of each reset are the ports of the ready line of the first open, each on
/// 127.0.0.1 with no TLS (the test server binds a listener on 127.0.0.1 only, `only_ipv4_loopback`), so that a client that
/// holds a listener address reaches the new instance. They replace the binds that the flags gave: the flags rank first, so
/// they replace a bind of the environment too.
fn same_listener_ports(settings: &mut Settings, ports: &serde_json::Map<String, serde_json::Value>) {
    let Some(layers) = settings.layers.as_mut() else { return };
    layers.flags.retain(|(key, _)| key != "listeners.bind");
    for (name, port) in ports {
        if let Some(port) = port.as_u64() {
            layers.flags.push(("listeners.bind".to_string(), format!("{name}=127.0.0.1:{port}/plain")));
        }
    }
}

/// The one web build of a test server with no `--prebuilt` (ruling 1c), by the code path of `ferrobase build`, into
/// `<dir>/web` with its React Compiler cache in `<dir>/cache`. As `serve` with no `--prebuilt`, the generated types of the
/// server code are written first (a step of the build, so the interrupt stops it too); a write that fails is a warning,
/// unless the server code then needs the field module (`server_fields_stale`, with the command to run). The output has no
/// schema-version define, which the test server does not check (F9). `interrupt` stops it in order: when this returns,
/// the task of the build has ended and its staging directory is deleted. The check load runs under `loaded_memory_max`
/// bytes, the most loaded size of the server that the test server starts (G148).
async fn build_once(
    app_dir: &Path,
    dir: &Path,
    interrupt: crate::build_command::Interrupt,
    loaded_memory_max: usize,
) -> anyhow::Result<PathBuf> {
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
        loaded_memory_max: Some(loaded_memory_max),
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
///
/// It is `pub` because the integration tests (`tests/instance.rs`) serve an instance through it; the calls that only
/// they make (`Slot::new`, `Slot::serve`, `Slot::open_sockets`) are behind the feature `test-support`.
pub struct Slot {
    /// The router of the current instance; `None` after the close. A request holds it for reading until its handler ends
    /// (the body of the answer can stream after that), also when its client goes away: the read guard is owned by the task
    /// of the handler ([`forward`]). A reset holds it for writing from before the close of the old instance until the new
    /// one is in, so a request that comes then waits, and the close waits for each request that runs (ruling 3). The lock
    /// order is `router`, then `instance`.
    router: Arc<tokio::sync::RwLock<Option<Router>>>,
    /// The current instance, until the close takes it.
    instance: tokio::sync::Mutex<Option<crate::Instance>>,
    /// What a reset opens; `None`: the slot has no `/_test/reset`.
    reopen: Option<Reopen>,
    /// The count of the resets that put a new instance in, and the error of a reset that failed.
    state: tokio::sync::watch::Sender<SlotState>,
}

/// The state of a [`Slot`] that its resets change.
#[derive(Debug, Clone, Default)]
struct SlotState {
    /// The number of the instances that resets put in.
    generation: u64,
    /// The error of a reset that failed: the slot has no instance after it, and the test server stops with it.
    failure: Option<String>,
}

/// What a reset opens (rulings 1d and 2): the app and the build of the first open, a clone of its settings with the
/// listener ports of its ready line, its engine counts, the port of the listener, and the place of the data directory.
struct Reopen {
    app: PathBuf,
    prebuilt: PathBuf,
    /// A mutex for `Sync` only: each reset clones the value.
    settings: std::sync::Mutex<Settings>,
    engine_counts: Arc<ferrobase_js::EngineCounts>,
    port: u16,
    /// The control token of the process, which the guard of `/_test/reset` checks.
    control: ControlToken,
    dirs: Arc<DataDir>,
}

/// What the wait for the writer does next ([`Slot::follow`]).
enum Follow {
    /// The same instance as before: its writer ended.
    Same,
    /// A reset put a new instance in: the wait for its writer.
    New(WriterEnd),
    /// No instance: a reset failed, or the slot closed.
    Gone,
}

/// Why a reset gave no new instance.
enum ResetError {
    /// The slot had closed: the test server stops.
    Stopped,
    /// The close or the open failed: the test server stops with this error.
    Failed(String),
}

/// The most bytes of the message of a failed reset in its answer; the log has all of it.
const RESET_MESSAGE_MAX: usize = 4096;

impl Slot {
    /// A slot that holds `instance`, opened with `Embedding::Bound`, with no `/_test/reset` (feature `test-support`: only
    /// the integration tests serve a slot with no reset).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn new(instance: crate::Instance) -> Arc<Slot> {
        Slot::holding(instance, None)
    }

    /// A slot of the test server: `/_test/reset` opens a new instance from `reopen`.
    fn with_reset(instance: crate::Instance, reopen: Reopen) -> Arc<Slot> {
        Slot::holding(instance, Some(reopen))
    }

    fn holding(instance: crate::Instance, reopen: Option<Reopen>) -> Arc<Slot> {
        let router = instance.router();
        Arc::new(Slot {
            router: Arc::new(tokio::sync::RwLock::new(Some(router))),
            instance: tokio::sync::Mutex::new(Some(instance)),
            reopen,
            state: tokio::sync::watch::Sender::new(SlotState::default()),
        })
    }

    /// Serves the slot on `tcp` until the listener ends: each request goes to the router of the current instance, with the
    /// peer address (`ConnectInfo`) that the router reads (feature `test-support`; test-server serves with
    /// `serve_until_failed`).
    #[cfg(feature = "test-support")]
    pub fn serve(self: &Arc<Self>, tcp: tokio::net::TcpListener) -> crate::tls_service::Serving {
        crate::tls_service::serving(ferrobase_sync::server::listener(tcp), self.outer())
    }

    /// As `Slot::serve`, and the listener ends after a failed reset: it takes no new connection, and it ends when the
    /// answers in flight (the answer of the failed reset too) are written.
    fn serve_until_failed(self: &Arc<Self>, tcp: tokio::net::TcpListener) -> crate::tls_service::Serving {
        let mut state = self.state.subscribe();
        let failed = async move {
            if state.wait_for(|state| state.failure.is_some()).await.is_err() {
                // The slot is gone, so is the listener that serves it.
                std::future::pending::<()>().await;
            }
        };
        let router = ferrobase_tls::linger::lingering(self.outer());
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        Box::pin(axum::serve(ferrobase_sync::server::listener(tcp), service).with_graceful_shutdown(failed).into_future())
    }

    /// The router of the listener: `/_test/reset` behind the control guard when the slot has a reset (ruling 1e), and
    /// each other request to the router of the current instance.
    fn outer(self: &Arc<Self>) -> Router {
        let outer = match &self.reopen {
            Some(reopen) => {
                let state = GuardState { port: reopen.port, token: reopen.control.clone() };
                Router::new()
                    .route(RESET_PATH, post(reset))
                    .layer(DefaultBodyLimit::max(BODY_MAX))
                    .route_layer(middleware::from_fn_with_state(state, guard))
            }
            None => Router::new(),
        };
        outer.fallback(forward).with_state(self.clone())
    }

    /// The outer router of a test server whose slot holds no instance, with the guard of `port` and `control` (feature
    /// `test-support`): the guard test drives the real `/_test/reset` route in process. A reset that passes the guard
    /// answers 503 `server_stopped` (there is no instance to close), and each other request 503 too.
    #[cfg(feature = "test-support")]
    pub fn empty_outer_for_tests(port: u16, control: ControlToken) -> Router {
        let reopen = Reopen {
            app: PathBuf::new(),
            prebuilt: PathBuf::new(),
            settings: std::sync::Mutex::new(Settings::default()),
            engine_counts: ferrobase_js::EngineCounts::new(),
            port,
            control,
            dirs: Arc::new(DataDir(std::sync::Mutex::new(None))),
        };
        let slot = Arc::new(Slot {
            router: Arc::new(tokio::sync::RwLock::new(None)),
            instance: tokio::sync::Mutex::new(None),
            reopen: Some(reopen),
            state: tokio::sync::watch::Sender::new(SlotState::default()),
        });
        slot.outer()
    }

    /// The error of a reset that failed, as the error of the test server.
    fn failed(&self) -> anyhow::Result<()> {
        match &self.state.borrow().failure {
            Some(failure) => Err(anyhow::anyhow!("reset_failed: {failure}; the server stopped")),
            None => Ok(()),
        }
    }

    /// What the wait for the writer follows now; `seen` is the generation of the instance that it waited for. A reset
    /// holds the instance from before its close until the new one is in, so this waits for a reset that runs.
    async fn follow(&self, seen: &mut u64) -> Follow {
        let held = self.instance.lock().await;
        let generation = self.state.borrow().generation;
        match held.as_ref() {
            None => Follow::Gone,
            Some(_) if generation == *seen => Follow::Same,
            Some(instance) => {
                *seen = generation;
                Follow::New(Box::pin(instance.writer_end()))
            }
        }
    }

    /// The reset (rulings 1-3, 7): with the slot held, the old instance closes (its sync sockets get 1012), its data
    /// directory goes, and an instance opens on a new private data directory with the settings, the build and the
    /// listener ports of the first open; its open restores the seed snapshot (F3) and sets the clock to the seed start.
    /// A reset that fails leaves no instance, and the test server stops with its error.
    ///
    /// The wait for the write lock has no bound, by design (ruling 3a): a reset never closes an instance under a request
    /// that runs, so it waits for each such request to answer. A request that never answers holds the reset for ever.
    /// Server code that fetches the URL of its own test server while a reset waits deadlocks against it: the reset waits
    /// for the request that fetches, and the fetch waits behind the reset. This is so in test-server only.
    ///
    /// `throttles` (plan test-e2e, Task 5c): `Some` sets the throttles of the new instance; `None` gives it those of the start.
    async fn reset(self: Arc<Self>, throttles: Option<Throttles>) -> Result<serde_json::Map<String, serde_json::Value>, ResetError> {
        let Some(reopen) = &self.reopen else { return Err(ResetError::Stopped) };
        tracing::info!(event = "reset_waits", "a reset waits for the requests that run");
        let mut router = self.router.write().await;
        let mut held = self.instance.lock().await;
        let Some(old) = held.take() else { return Err(ResetError::Stopped) };
        // At once, so that a request that waits for the router never clones the router of the old instance, also when
        // the open below panics and the write guard drops: it gets 503 `server_stopped`.
        *router = None;
        tracing::info!(event = "reset_closes", "no request runs: the reset closes the old instance");
        match reopen.open_again(old, throttles).await {
            Ok((instance, line)) => {
                *router = Some(instance.router());
                *held = Some(instance);
                self.state.send_modify(|state| state.generation += 1);
                tracing::info!(event = "reset", "the test server is back at its start");
                Ok(instance_fields(&line))
            }
            Err(error) => {
                let message = format!("{error:#}");
                tracing::error!(event = "reset_failed", error = %message, "reset_failed: the reset failed; the server stops");
                self.fail(message.clone());
                Err(ResetError::Failed(message))
            }
        }
    }

    /// Records the failure of a reset: the listener ends, and the test server stops with the error.
    fn fail(&self, message: String) {
        self.state.send_modify(|state| state.failure = Some(message));
    }

    /// The sync sockets of the current instance that are open now; 0 after the close (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub async fn open_sockets(&self) -> usize {
        self.instance.lock().await.as_ref().map_or(0, crate::Instance::open_sockets)
    }

    /// Closes the current instance in order: its sync sockets close with `close_code`. A request that comes after the
    /// close gets 503 `server_stopped`. The wait for the requests that still run is bounded (ruling 3b).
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
        self.clear_router().await;
        closed
    }

    /// Takes the router away, so that a later request gets 503 `server_stopped`. Each request that runs holds the
    /// router until its instance answers, and a request that never answers would hold the stop for ever (ruling 3b):
    /// the wait is bounded by `STOP_LIMIT`, the bound of the other waits of a stop. Both callers take the instance away
    /// first (`close` closes it, `drop_unclosed` drops it), so the requests that still run are on an instance that has
    /// ended. After the bound the stop goes on with a warning, and the end of the process ends those requests.
    async fn clear_router(&self) {
        match tokio::time::timeout(crate::backend::STOP_LIMIT, self.router.write()).await {
            Ok(mut router) => *router = None,
            Err(_) => tracing::warn!(
                event = "stop_requests_running",
                "a request still ran {} s after the stop began; the stop goes on without it",
                crate::backend::STOP_LIMIT.as_secs()
            ),
        }
    }

    /// Drops the current instance with no stop in order (`Instance::drop_unclosed`), at an end that has no stop: a
    /// listener that ended, a writer that died. The instance goes first, as in `close`: each of its parts stops at its
    /// drop, so a request that runs on it can end, and the wait for the router does not wait on an instance that runs.
    /// The two locks are taken one after the other, never together, so the lock order of the slot holds.
    async fn drop_unclosed(&self) {
        let instance = self.instance.lock().await.take();
        if let Some(instance) = instance {
            instance.drop_unclosed();
        }
        self.clear_router().await;
    }
}

impl Reopen {
    /// Closes `old` and opens the new instance (ruling 2): the old data directory is removed once its instance has
    /// closed (no file of it is open then), and the new one is made and held before the open, so that `run` removes it
    /// whatever the open does. A close that fails keeps the old directory: its database could still commit, and `run`
    /// removes it at the stop. The result has the ready value of the new instance. `throttles` replaces the throttles of the
    /// start for this instance only: the next reset clones the settings of the start again.
    async fn open_again(&self, old: crate::Instance, throttles: Option<Throttles>) -> anyhow::Result<(crate::Instance, serde_json::Value)> {
        old.close(ferrobase_sync::server::CLOSE_SERVICE_RESTART).await.context("the close of the old instance failed")?;
        if let Some(dir) = self.dirs.take() {
            dir.close().context("cannot remove the data directory of the old instance")?;
        }
        let data = data_dir()?;
        private_database_files(data.path()).context("cannot make the database files of the test server private")?;
        let path = data.path().to_path_buf();
        self.dirs.put(data);
        let mut settings = self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let harness = settings.harness.as_mut().context("a reset of test-server opens with the harness")?;
        if let Some(throttles) = throttles {
            harness.throttles = throttles;
        }
        let auth = harness.auth();
        let spec = crate::InstanceSpec {
            app_dir: &self.app,
            data: &path,
            prebuilt: Some(&self.prebuilt),
            source_maps: false,
            settings,
            auth,
            engine_counts: self.engine_counts.clone(),
            embedding: crate::Embedding::Bound { port: self.port },
        };
        let crate::Opened { instance, ready } = crate::Instance::open(spec).await?;
        Ok((instance, ready))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetBody {
    /// `true`: the new instance counts the throttles; `false`: it holds them; absent: as the start (Task 5c).
    throttles: Option<bool>,
}

/// `/_test/reset` with the body `{"throttles"?: bool}`: the test server goes back to its start (the seed snapshot, or an
/// empty database) under the same URL, and answers when the new instance serves, with the `seed` and the `setupToken` of the
/// new instance as the ready line has them (ruling 4; `{}` when it has neither). `throttles` (plan test-e2e, Task 5c) sets
/// whether the new instance counts the limits of spec 14.2; with no `throttles` it is as the start (`--set test.throttles`,
/// held by default). A body that does not read is 400 `bad_request`. The reset runs on a task of its own, so a client
/// that goes away does not stop it half way. A reset that fails answers 500 `reset_failed` and stops the test server; a
/// reset after the stop answers 503 `server_stopped`.
async fn reset(State(slot): State<Arc<Slot>>, Body(body): Body<ResetBody>) -> Response {
    let throttles = body.throttles.map(|on| if on { Throttles::Counted } else { Throttles::Held });
    let outcome = ferrobase_log::spawn(slot.clone().reset(throttles)).await;
    let failed = |message: String| {
        let mut end = message.len().min(RESET_MESSAGE_MAX);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        let body = json!({"error": {"code": "reset_failed", "message": &message[..end]}});
        (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
    };
    match outcome {
        Ok(Ok(fields)) => Json(serde_json::Value::Object(fields)).into_response(),
        Ok(Err(ResetError::Failed(message))) => failed(message),
        Ok(Err(ResetError::Stopped)) => {
            let body = json!({"error": {"code": "server_stopped", "message": "the test server stops"}});
            (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
        }
        Err(error) => {
            // The task of the reset panicked: the slot may hold no instance, and its router may be the one of the closed
            // instance. The router goes, so that a request gets 503 `server_stopped`, and the test server stops.
            *slot.router.write().await = None;
            let message = format!("the reset task failed: {error}");
            tracing::error!(event = "reset_failed", error = %message, "reset_failed: the reset failed; the server stops");
            slot.fail(message.clone());
            failed(message)
        }
    }
}

/// The fallback of the listener of `test-server`: the request goes to the router of the current instance.
/// The read lock stays held until the handler of the instance ends: a reset that comes while the request runs waits for it
/// before it closes that instance, so the request never sees the close (ruling 3). The handler runs on a task of its own
/// that owns the read guard, so a client that goes away (its connection drops this future) does not end the hold while
/// the handler still runs (concern 2 of the Task 5 review). The stop does not wait for such a handler for ever: its wait
/// for the router is bounded (`Slot::clear_router`).
async fn forward(State(slot): State<Arc<Slot>>, request: Request) -> Response {
    let held = slot.router.clone().read_owned().await;
    let Some(router) = held.clone() else {
        let body = json!({"error": {"code": "server_stopped", "message": "the test server stops"}});
        return (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    };
    let handler = ferrobase_log::spawn(async move {
        let response = crate::outer_route::forward(router, request).await;
        drop(held);
        response
    });
    match handler.await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error, "a request of the test server failed in its task");
            let body = json!({"error": {"code": "server_error", "message": "the request failed"}});
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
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

/// The real target of the control routes. The job runner, the after runner and the scheduler are weak, so that an idle
/// server stops them (their drop) before the database closes; a request that waits for them holds them until it answers.
pub(crate) struct Running {
    pub(crate) jobs: Weak<Jobs>,
    pub(crate) after: Weak<Jobs>,
    /// `None` for a backend that runs no scheduler (a seed run starts none).
    pub(crate) cron: Option<Weak<Cron>>,
    pub(crate) clock: Arc<ShiftedClock>,
    pub(crate) auth: Arc<Auth>,
    /// The services below are weak, as the job runner: the routes do not hold an instance that closes.
    pub(crate) mail: Weak<MailService>,
    pub(crate) push: Weak<PushService>,
    /// Its rooms hold the `yjs.onAppend` triggers.
    pub(crate) hub: Weak<Hub>,
    pub(crate) database: Weak<Database>,
    /// The server code of the live generation with its writer generation (`rust_runtime::pinned_code`): the session and the
    /// generation of a write of `/_test/record` (ruling 11).
    pub(crate) code: ferrobase_packages::package_data::CodeSource,
}

impl Control for Running {
    fn settled(&self) -> Pin<Box<dyn Future<Output = Option<Settled>> + Send>> {
        let after = self.after.clone();
        // An after runner that ended with the server ends the wait, with no count: zero counts would say that no hook
        // failed, which nothing then knows.
        Box::pin(async move {
            let after = after.upgrade()?;
            after.idle().await;
            let (after_failed, after_attempts_failed) = after.after_failures();
            Some(Settled { after_failed, after_attempts_failed })
        })
    }

    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>> {
        Box::pin(jobs_quiet(self.jobs.clone(), self.cron.clone(), self.hub.clone()))
    }

    fn jobs_drain(&self, within_ms: i64) -> Pin<Box<dyn Future<Output = Result<Drained, UserRefusal>> + Send>> {
        let (jobs, cron, hub) = (self.jobs.clone(), self.cron.clone(), self.hub.clone());
        let (clock, database) = (self.clock.clone(), self.database.clone());
        // Fixed at the call, so a chain of retries or of new jobs cannot push it.
        let bound = ferrobase_data::Clock::now_ms(clock.as_ref()).saturating_add(within_ms);
        Box::pin(async move {
            let mut rounds = 0;
            loop {
                jobs_quiet(jobs.clone(), cron.clone(), hub.clone()).await?;
                let database = database.upgrade().ok_or_else(stopped)?;
                let next = job_read(move || database.next_job_at(ferrobase_data::JobKind::Job)).await?;
                let now = ferrobase_data::Clock::now_ms(clock.as_ref());
                let Some(next) = next.filter(|next| *next <= bound) else { return Ok(Drained { now, rounds }) };
                if rounds == DRAIN_ROUNDS {
                    let message = format!("jobs were still due after {DRAIN_ROUNDS} moves of the clock");
                    return Err(UserRefusal { status: StatusCode::CONFLICT, code: "drain_limit".to_string(), message });
                }
                // `bound` is an `i64`, so the move to a time within it does not overflow.
                clock.advance(next.saturating_sub(now).max(0));
                rounds += 1;
            }
        })
    }

    fn jobs_list(&self) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, UserRefusal>> + Send>> {
        let database = self.database.clone();
        Box::pin(async move {
            let database = database.upgrade().ok_or_else(stopped)?;
            let (rows, more) = job_read(move || database.queued_jobs(JOBS_LISTED)).await?;
            let jobs: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|job| {
                    json!({
                        "id": job.id,
                        "name": job.name,
                        "package": job.package,
                        "attempt": job.attempts.saturating_add(1),
                        "nextRunAt": job.run_at,
                        "key": job.key,
                    })
                })
                .collect();
            Ok(json!({"jobs": jobs, "more": more}))
        })
    }

    fn advance(&self, by_ms: i64) -> Option<i64> {
        self.clock.advance(by_ms)
    }

    fn cron_run(&self, package: String, name: String) -> Pin<Box<dyn Future<Output = Result<(), UserRefusal>> + Send>> {
        let cron = self.cron.clone();
        Box::pin(async move {
            // The scheduler is held until it has answered.
            let cron = cron.as_ref().and_then(Weak::upgrade).ok_or_else(stopped)?;
            cron.run_now(&package, &name).await.map_err(|refusal| match refusal {
                CronRefusal::UnknownSchedule => UserRefusal {
                    status: StatusCode::NOT_FOUND,
                    code: "unknown_schedule".to_string(),
                    message: format!("the package {package} has no schedule {name}"),
                },
                CronRefusal::AlreadyQueued => UserRefusal {
                    status: StatusCode::CONFLICT,
                    code: "already_queued".to_string(),
                    message: format!("a waiting job already has the key of this run of {package}/{name}; no job was added"),
                },
                CronRefusal::Stopped => stopped(),
                CronRefusal::Failed(error) => record_refusal(error.code, error.message),
            })
        })
    }

    fn now_ms(&self) -> i64 {
        ferrobase_data::Clock::now_ms(self.clock.as_ref())
    }

    fn user(&self, role: String, superuser: bool) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move { make_user(&auth, role, superuser).await })
    }

    fn session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<NewUser, UserRefusal>> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move {
            let answer = session_answer(&auth, email, false).await?;
            Ok(NewUser { id: answer.user.id, token: answer.access_token })
        })
    }

    fn browser_session(&self, email: String) -> Pin<Box<dyn Future<Output = Result<BrowserSession, UserRefusal>> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move {
            let answer = session_answer(&auth, email, true).await?;
            let user = NewUser { id: answer.user.id.clone(), token: answer.access_token.clone() };
            // The cookie is the one of a browser sign-in, written by auth code (ruling 20, owner answer 3); the body of
            // that answer is not used: this route answers `{id, token}`.
            let response = ferrobase_auth::http::session_routes::browser_session_response(&auth, answer);
            match response.headers().get(header::SET_COOKIE) {
                Some(cookie) => Ok(BrowserSession { user, set_cookie: cookie.clone() }),
                None => {
                    Err(refusal_of(AuthError::storage("the session has no refresh cookie"), "/_test/session", "the session was not made"))
                }
            }
        })
    }

    fn mails(&self) -> Vec<serde_json::Value> {
        let kept = self.mail.upgrade().and_then(|mail| mail.kept()).unwrap_or_default();
        kept.into_iter().map(mail_json).collect()
    }

    fn dropped_mails(&self) -> Vec<serde_json::Value> {
        let dropped = self.mail.upgrade().and_then(|mail| mail.kept_dropped()).unwrap_or_default();
        dropped
            .into_iter()
            .filter_map(|mail| match serde_json::to_value(mail) {
                Ok(value) => Some(value),
                Err(error) => {
                    // Not silent: the log says that `/_test/mail` left a dropped mail out, and why (no field of it).
                    tracing::warn!(error = %error, "/_test/mail: a dropped mail does not serialize; it is left out of the answer");
                    None
                }
            })
            .collect()
    }

    fn dropped_count(&self) -> u64 {
        self.mail.upgrade().and_then(|mail| mail.dropped_count()).unwrap_or(0)
    }

    fn mails_settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move { auth.mails_settled().await })
    }

    fn pushes(&self) -> Vec<serde_json::Value> {
        let captured = self.push.upgrade().map_or_default(|push| push.captured());
        captured
            .iter()
            .filter_map(|push| match serde_json::to_value(push) {
                Ok(value) => Some(value),
                Err(error) => {
                    // Not silent: the log says that `/_test/push` left a push out, and why (no field of the push).
                    tracing::warn!(error = %error, "/_test/push: a captured push does not serialize; it is left out of the answer");
                    None
                }
            })
            .collect()
    }

    fn open_sockets(&self) -> usize {
        self.hub.upgrade().map_or(0, |hub| hub.open_sockets())
    }

    fn record(&self, request: RecordRequest) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, UserRefusal>> + Send>> {
        let (database, code) = (self.database.clone(), self.code.clone());
        Box::pin(async move {
            let database = database.upgrade().ok_or_else(stopped)?;
            ferrobase_log::spawn_blocking(move || record_of(&database, &code, request)).await.map_err(|error| {
                tracing::warn!(error = %error, "/_test/record: the task of the record failed");
                record_refusal("server_error", "the task of the record failed".to_string())
            })?
        })
    }
}

/// A mail as `/_test/mail` gives it: `{to, kind, subject, text, html, link, replyTo}` (`html`, `link` and `replyTo` are null
/// when the mail has none). `kind` is the name of the kind of the capture file (`invite`, `email_change`, `app`, ...). A
/// mail of server code also has the fields of its capture line that it has, in camelCase: `replyToName`, `fromName`,
/// `recipients` (`{to, cc?, bcc?}` of `{address, name?}`; a bcc recipient is only here), `headers` and `attachments`
/// (`{name, type, bytes, sha256}`, never the content).
fn mail_json(mail: Mail) -> serde_json::Value {
    let kind = serde_json::to_value(mail.kind).unwrap_or(serde_json::Value::Null);
    let mut value = json!({
        "to": mail.to,
        "kind": kind,
        "subject": mail.subject,
        "text": mail.text,
        "html": mail.html,
        "link": mail.link,
        "replyTo": mail.reply_to,
    });
    let extra = [
        ("replyToName", mail.reply_to_name.map(serde_json::Value::String)),
        ("fromName", mail.from_name.map(serde_json::Value::String)),
        ("recipients", mail.recipients.and_then(|recipients| serde_json::to_value(recipients).ok())),
        ("headers", (!mail.headers.is_empty()).then(|| json!(mail.headers))),
        ("attachments", (!mail.attachments.is_empty()).then(|| serde_json::to_value(mail.attachments).ok()).flatten()),
    ];
    for (key, field) in extra {
        if let Some(field) = field {
            value[key] = field;
        }
    }
    value
}

/// The refusal of a route whose instance has closed (a reset or the stop runs).
fn stopped() -> UserRefusal {
    UserRefusal {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "server_stopped".to_string(),
        message: "the test server stops".to_string(),
    }
}

/// The refusal of `/_test/record` for the error code `code` of a read or a write; the message is the whole error, for the
/// test that reads it (only test-server has the route).
fn record_refusal(code: &str, message: String) -> UserRefusal {
    let status = match code {
        "unknown_collection" | "invalid_row" | "rejected" | "row_too_large" | "answer_too_large" => StatusCode::BAD_REQUEST,
        "rule_denied" | "package_scope" => StatusCode::FORBIDDEN,
        "not_found" => StatusCode::NOT_FOUND,
        "conflict" | "stale" | "key_reused" => StatusCode::CONFLICT,
        "server_busy" | "hook_timeout" | "read_only" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    UserRefusal { status, code: code.to_string(), message }
}

/// The writes of `/_test/record` to the auth tables that it refuses before the write (item D of the Task 5 review), with 403
/// `forbidden`: a create in `users` (auth makes users: `/_test/user`, a seed), and an update of `users` that sets a guarded
/// column (`AUTH_GUARD.users_columns`: `superuser`, `disabled`, `email`, `username`). The auth guard of the database stays
/// behind this check. A private table (`_credentials`, ...) cannot be named: its name does not parse (400 `bad_request`).
fn auth_table_refusal(op: &Op) -> Option<UserRefusal> {
    let is_users = |collection: &CollectionName| collection.package().is_none() && collection.short() == ferrobase_data::guard::USERS_TABLE;
    let message = match op {
        Op::Insert { collection, .. } if is_users(collection) => {
            "/_test/record makes no user: auth makes users (/_test/user, a seed)".to_string()
        }
        Op::Update { collection, set, .. } if is_users(collection) => {
            let guarded: Vec<&str> =
                ferrobase_auth::schema::AUTH_GUARD.users_columns.iter().copied().filter(|column| set.contains_key(*column)).collect();
            if guarded.is_empty() {
                return None;
            }
            format!("/_test/record sets no {} of a user: only auth sets them", guarded.join(", "))
        }
        _ => return None,
    };
    Some(UserRefusal { status: StatusCode::FORBIDDEN, code: "forbidden".to_string(), message })
}

/// The work of `/_test/record` on a blocking thread (ruling 11). A get reads with full authority. A write acts with full
/// authority through a session of the live server code, as a write of server code: validation, the constraints of the
/// tables, the `before` and `beforeCommit` hooks and the `after` hooks (from the commit) apply, and the rules do not. There
/// are no guards (they are hooks of a client batch, for a user). The code is read one time, pinned as a write of a package
/// data handle pins it (`PackageDb`): the session runs on that code, and the write names its writer generation, so the
/// writer refuses it (`server_busy`) when another generation is live when it runs. The auth tables are refused as
/// [`auth_table_refusal`] says.
fn record_of(
    database: &Database,
    code: &ferrobase_packages::package_data::CodeSource,
    request: RecordRequest,
) -> Result<serde_json::Value, UserRefusal> {
    let (ops, answers_record) = match request {
        RecordRequest::Get { collection, id } => {
            return match database.get_record(&Authority::Full, &collection, &id) {
                Ok(Some(row)) => Ok(json!({ "record": row })),
                Ok(None) => Err(record_refusal("not_found", format!("{collection} has no record {id}"))),
                Err(error) => Err(record_refusal(error.code(), error.to_string())),
            };
        }
        RecordRequest::Create { collection, mut data } => {
            if !data.contains_key("id") {
                let id = random::ulid(database.clock().now_ms()).map_err(|error| record_refusal("server_error", error.message))?;
                data.insert("id".to_string(), ferrobase_data::Value::Text(id));
            }
            (vec![Op::Insert { collection, row: data }], true)
        }
        RecordRequest::Update { collection, id, data } => (vec![Op::Update { collection, id, set: data }], true),
        RecordRequest::Delete { collection, id } => (vec![Op::Delete { collection, id }], false),
    };
    if let Some(refusal) = ops.iter().find_map(auth_table_refusal) {
        return Err(refusal);
    }
    let current = code().ok_or_else(stopped)?;
    let pinned = current.pinned();
    let (code, decided): (&dyn ferrobase_data::ServerCode, Option<u64>) = match &pinned {
        Some((pinned, generation)) => (pinned.as_ref(), Some(*generation)),
        None => (current.as_ref(), None),
    };
    let session = code.session(&ops).map_err(|_| record_refusal("server_busy", "no runtime of the server code was free".to_string()))?;
    // A write of the harness acts for no user: its audit rows record the actor kind `system`.
    let origin = Origin::new("_test/record".to_string(), None);
    let written = database
        .write_keyed_marked_stamped(&Authority::Full, origin, None, ops, session, None, ferrobase_data::Decided::generation(decided))
        .map_err(|error| record_refusal(error.code(), error.to_string()))?;
    match written.records.into_iter().next() {
        Some(row) if answers_record => Ok(json!({ "record": row })),
        _ => Ok(json!({})),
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

/// A session of the user that has `email`, by the operations that `ferrobase auth token` runs, as the system, with a
/// refresh token only when `refresh`. The user and the session are read and written by 1c's code on a blocking thread
/// (the storage calls block).
async fn session_answer(auth: &Arc<Auth>, email: String, refresh: bool) -> Result<SessionAnswer, UserRefusal> {
    let refuse = |error: AuthError| refusal_of(error, "/_test/session", "the session was not made");
    let auth = auth.clone();
    ferrobase_log::spawn_blocking(move || {
        // `resolve_user` also takes an id; this route takes an email only (422 `invalid_email` for another text).
        let email = ferrobase_auth::names::email(&email)?;
        let id = auth.resolve_user(&email)?;
        ops::session_token(&auth, &Actor::System, &id, refresh)
    })
    .await
    .map_err(|error| refuse(AuthError::storage(format!("the session task failed: {error}"))))?
    .map_err(refuse)
}

/// The wait of `/_test/jobs-idle`: until no schedule is due, no job runs and no job is due; then [`job_ends`].
///
/// A task that ended with the server ends the wait. A request holds the tasks until it answers, so a stop that comes while
/// a test still waits stops the runner at the end of that request. The stop waits for that request at most `STOP_LIMIT`
/// (ruling 3b, `Slot::clear_router`); a reset waits for it with no bound (ruling 3a).
async fn jobs_quiet(jobs: Weak<Jobs>, cron: Option<Weak<Cron>>, hub: Weak<Hub>) -> Result<(), UserRefusal> {
    let Some(jobs) = jobs.upgrade() else { return Ok(()) };
    let cron = match cron {
        Some(cron) => match cron.upgrade() {
            Some(cron) => Some(cron),
            None => return Ok(()),
        },
        None => None,
    };
    let Some(hub) = hub.upgrade() else { return Ok(()) };
    // The schedules and the due triggers of `yjs.onAppend`: each of them can add a job.
    let idle = |cron: &Option<Arc<Cron>>| -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (cron, hub) = (cron.as_ref().map(|cron| cron.idle()), hub.clone());
        Box::pin(async move {
            if let Some(cron) = cron {
                cron.await;
            }
            hub.rooms().triggers_idle().await;
        })
    };
    if !until_quiet(|| idle(&cron), || jobs.idle(), IDLE_ROUNDS).await {
        tracing::warn!(
            rounds = IDLE_ROUNDS,
            "/_test/jobs-idle: jobs or schedules were still pending after the last round; it answers anyway"
        );
    }
    job_ends(&jobs)
}

/// A read of the job table on a blocking thread.
async fn job_read<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, ferrobase_data::QueryError> + Send + 'static,
) -> Result<T, UserRefusal> {
    let failed = |error: String| UserRefusal {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "server_error".to_string(),
        message: format!("the jobs were not read: {error}"),
    };
    ferrobase_log::spawn_blocking(read).await.map_err(|error| failed(error.to_string()))?.map_err(|error| failed(error.to_string()))
}

/// `job_end_failed` when the end of a run since the start was not stored: the state of the jobs is then not what the
/// test made.
fn job_ends(jobs: &Jobs) -> Result<(), UserRefusal> {
    let Some(last) = jobs.unended().pop() else { return Ok(()) };
    let message =
        format!("the end of {} job run(s) was not stored; the last: {}/{} ({})", jobs.unended_total(), last.package, last.name, last.error);
    Err(UserRefusal { status: StatusCode::INTERNAL_SERVER_ERROR, code: "job_end_failed".to_string(), message })
}

/// The most rounds that `/_test/jobs-idle` waits (`until_quiet`).
const IDLE_ROUNDS: usize = 16;

/// The largest `withinMs` of `/_test/jobs-drain`: 30 days.
const DRAIN_WITHIN_MAX_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// The most moves of the clock of one `/_test/jobs-drain`.
const DRAIN_ROUNDS: u32 = 1_000;

/// The most jobs that `/_test/jobs-list` answers.
const JOBS_LISTED: usize = 1_000;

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

/// The control routes, all `POST` with a JSON body: `/_test/settled` answers `{"afterFailed": n, "afterAttemptsFailed": m}`
/// when it holds (ruling 18 of g88), `/_test/jobs-idle` answers `{}` when it holds, `/_test/jobs-drain` `{"withinMs": n}`
/// (n of 0 to 30 days) answers `{"now", "rounds"}` (409 `drain_limit` past 1,000 moves of the clock), `/_test/jobs-list`
/// `{}` answers `{"jobs": [...], "more"}`. `jobs-idle` and `jobs-drain` answer 500 `job_end_failed` when the end of a job
/// run since the start was not stored.
/// `/_test/clock` `{"advanceMs": n}` (n of 0 or more) answers `{"now": ms}`, `/_test/cron-run` `{"package": p, "name": n}`
/// fires that schedule one time and answers `{}` (404 `unknown_schedule`, 409 `already_queued`), `/_test/user` `{"role": r, "superuser"?: b}`
/// answers `{"id", "token"}` (a new user and an access token of its session), `/_test/session` `{"email": e}` answers the same
/// for the user that has the email (404 `not_found` for none; with `"cookie": true` the refresh cookie too). Plan test-e2e,
/// Task 5: `/_test/mail` `{"to"?, "kind"?}` answers `{"mails": [...], "dropped": [...]}`, `/_test/push` `{}` answers
/// `{"pushes": [...]}`, `/_test/stats` `{}` answers `{"openSockets": n, "droppedMails": n}`, and `/_test/record`
/// `{"op", "collection", "id"?, "data"?}` reads or writes one record with full authority. A body of these four that does
/// not read is 400 `bad_request`. A body over 1 MiB is 413. Each route is behind `control_guard`. `port` is the port
/// that the server listens on, and `token` the control token of the process, which each request sends in
/// [`CONTROL_HEADER`].
///
/// [`CLAIM_PATH`] is the one route with another guard (`claim_guard`): the checks of `control_guard` but the control
/// token, since a claim code stands in its place (see [`Claims`]). The claim codes of the router are its own, so each
/// instance (each reset) starts with none.
pub fn control_router(control: Arc<dyn Control>, port: u16, token: ControlToken) -> Router {
    let claims = Arc::new(Claims::default());
    let routes = control_routes().into_iter().fold(Router::new(), |router, (path, route)| router.route(path, route));
    let guarded = routes.layer(middleware::from_fn_with_state(GuardState { port, token }, guard));
    let claim = Router::new().route(CLAIM_PATH, post(claim)).layer(middleware::from_fn_with_state(port, claim_guard_layer));
    guarded.merge(claim).layer(axum::Extension(claims)).layer(DefaultBodyLimit::max(BODY_MAX)).with_state(control)
}

/// The paths of [`control_router`], in its order, with [`CLAIM_PATH`] last. With [`RESET_PATH`] they are the control routes
/// of test-server (product build): the guard test and the test of the absence on `serve` and `dev` read them here, so a new
/// route cannot be missed. A build with the feature `test-support` also merges other unguarded `/_test` routes into each
/// instance (`/_test/convert*`, `/_test/log/*`, `/_test/live`, in `instance.rs`); they are not control routes, are in no
/// product build, and these tests leave them out.
#[must_use]
pub fn control_paths() -> Vec<&'static str> {
    control_routes().into_iter().map(|(path, _)| path).chain([CLAIM_PATH]).collect()
}

/// The one list of the control routes, which [`control_router`] and [`control_paths`] both read.
fn control_routes() -> [(&'static str, axum::routing::MethodRouter<Arc<dyn Control>>); 12] {
    [
        ("/_test/settled", post(settled)),
        ("/_test/jobs-idle", post(jobs_idle)),
        ("/_test/jobs-drain", post(jobs_drain)),
        ("/_test/jobs-list", post(jobs_list)),
        ("/_test/clock", post(clock)),
        ("/_test/cron-run", post(cron_run)),
        ("/_test/user", post(user)),
        ("/_test/session", post(session)),
        ("/_test/mail", post(mail)),
        ("/_test/push", post(push)),
        ("/_test/stats", post(stats)),
        ("/_test/record", post(record)),
    ]
}

/// The guard of each control route (ruling 26): the peer of the connection is a loopback address, `Host` is
/// `127.0.0.1:<port>` or `localhost:<port>` (no DNS rebinding: a page of another site whose name resolves to 127.0.0.1
/// sends its own name), `Content-Type` is `application/json` (a browser sends a cross-site form post with no preflight,
/// and only as a form or `text/plain`), and [`CONTROL_HEADER`] is the control token of the process, compared in constant
/// time (another local process cannot read the ready line); else 403 `forbidden`.
fn control_guard(peer: SocketAddr, headers: &HeaderMap, state: &GuardState) -> Result<(), StatusCode> {
    claim_guard(peer, headers, state.port)?;
    let mut tokens = headers.get_all(CONTROL_HEADER).iter();
    match (tokens.next(), tokens.next()) {
        (Some(given), None) if state.token.matches(given.as_bytes()) => Ok(()),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

/// The guard of [`CLAIM_PATH`]: the loopback peer, the one `Host` of this server and the JSON type of [`control_guard`],
/// with no control token. The route needs no token because the code of its body is a secret of the same strength
/// (32 bytes of the OS random source) that only a control call with the token made, for one session, for one use and for
/// at most [`CLAIM_LIFE_MS`]; the browser that sends it then never holds the control token.
fn claim_guard(peer: SocketAddr, headers: &HeaderMap, port: u16) -> Result<(), StatusCode> {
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
    if !essence.eq_ignore_ascii_case("application/json") {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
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
    let message = "the control routes answer only a loopback peer that sends JSON and the control token to this server's own host";
    let body = json!({"error": {"code": "forbidden", "message": message}});
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}

/// The extractor reads the peer of the connection (`ConnectInfo`), never a header; a router that no server of this crate
/// made has no peer, and the extractor refuses the request.
async fn guard(State(state): State<GuardState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request, next: Next) -> Response {
    if control_guard(peer, request.headers(), &state).is_ok() { next.run(request).await } else { forbidden() }
}

/// The layer of [`claim_guard`]; it reads the peer as [`guard`] does.
async fn claim_guard_layer(State(port): State<u16>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request, next: Next) -> Response {
    if claim_guard(peer, request.headers(), port).is_ok() { next.run(request).await } else { forbidden() }
}

async fn settled(State(control): State<Arc<dyn Control>>) -> Response {
    match control.settled().await {
        Some(settled) => {
            Json(json!({"afterFailed": settled.after_failed, "afterAttemptsFailed": settled.after_attempts_failed})).into_response()
        }
        None => {
            let error = json!({"error": {"code": "server_stopping", "message": "the after runner has stopped: the counts are not known"}});
            (StatusCode::SERVICE_UNAVAILABLE, Json(error)).into_response()
        }
    }
}

async fn jobs_idle(State(control): State<Arc<dyn Control>>) -> Response {
    match control.jobs_idle().await {
        Ok(()) => Json(json!({})).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DrainBody {
    within_ms: i64,
}

async fn jobs_drain(State(control): State<Arc<dyn Control>>, Body(body): Body<DrainBody>) -> Response {
    if !(0..=DRAIN_WITHIN_MAX_MS).contains(&body.within_ms) {
        let message = format!("withinMs is a whole number from 0 to {DRAIN_WITHIN_MAX_MS}");
        return refused(UserRefusal { status: StatusCode::BAD_REQUEST, code: "bad_request".to_string(), message });
    }
    match control.jobs_drain(body.within_ms).await {
        Ok(drained) => Json(drained).into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn jobs_list(State(control): State<Arc<dyn Control>>, Body(EmptyBody {}): Body<EmptyBody>) -> Response {
    match control.jobs_list().await {
        Ok(answer) => Json(answer).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClockBody {
    advance_ms: i64,
}

async fn clock(State(control): State<Arc<dyn Control>>, JsonOf(body): JsonOf<ClockBody>) -> Response {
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
struct CronRunBody {
    package: String,
    name: String,
}

/// `{"package": "notes", "name": "nightly"}`: one run of that schedule now ([`Control::cron_run`]).
async fn cron_run(State(control): State<Arc<dyn Control>>, Body(body): Body<CronRunBody>) -> Response {
    match control.cron_run(body.package, body.name).await {
        Ok(()) => Json(json!({})).into_response(),
        Err(refusal) => refused(refusal),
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
async fn user(State(control): State<Arc<dyn Control>>, JsonOf(body): JsonOf<UserBody>) -> Response {
    match control.user(body.role, body.superuser).await {
        Ok(made) => Json(json!({"id": made.id, "token": made.token})).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionBody {
    email: String,
    #[serde(default)]
    cookie: bool,
    /// With `cookie`: the answer has a claim code in place of the `Set-Cookie` (see [`Claims`]).
    #[serde(default)]
    claim: bool,
}

/// The answer of a refusal.
fn refused(refusal: UserRefusal) -> Response {
    (refusal.status, Json(json!({"error": {"code": refusal.code, "message": refusal.message}}))).into_response()
}

/// `{"email": "ann@example.test"}`: a session of the user that has the email, as `{"id", "token"}`; 404 `not_found` for no
/// such user. It is the way into a seeded user without its password (ruling 20). It is in [`control_router`] only, which
/// only `test-server` serves: no password is needed because the route mints a session for any email, so it must never be on
/// `serve` or `dev`. With `"cookie": true` the session has a refresh token too, only in the `Set-Cookie` of the answer
/// (spec 7.2, the cookie of a browser sign-in), so that a test browser takes the session with no password (rulings 20, 21).
///
/// With `"cookie": true, "claim": true` the answer is `{"id", "token", "claim"}` and has no `Set-Cookie`: `claim` is a code
/// that [`CLAIM_PATH`] takes one time, within [`CLAIM_LIFE_MS`], for the `Set-Cookie` of this session ([`Claims`]). A
/// `claim` with no `cookie` is 400 `bad_request`.
async fn session(
    State(control): State<Arc<dyn Control>>,
    axum::Extension(claims): axum::Extension<Arc<Claims>>,
    JsonOf(body): JsonOf<SessionBody>,
) -> Response {
    if body.claim && !body.cookie {
        return bad_request("claim needs cookie: true");
    }
    if body.cookie {
        return match control.browser_session(body.email).await {
            Ok(made) if body.claim => match claims.add(made.set_cookie, control.now_ms()) {
                Ok(code) => Json(json!({"id": made.user.id, "token": made.user.token, "claim": code})).into_response(),
                Err(refusal) => refused(refusal),
            },
            Ok(made) => {
                let mut response = Json(json!({"id": made.user.id, "token": made.user.token})).into_response();
                response.headers_mut().insert(header::SET_COOKIE, made.set_cookie);
                response
            }
            Err(refusal) => refused(refusal),
        };
    }
    match control.session(body.email).await {
        Ok(made) => Json(json!({"id": made.id, "token": made.token})).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimBody {
    code: String,
}

/// [`CLAIM_PATH`] `{"code": c}`: the `Set-Cookie` of the session of the code, which auth code wrote at the call of
/// `/_test/session` (`browser_session_response`, ruling 20), with the body `{}`. The code ends here. A code that is used,
/// unknown or ended gets 403 `forbidden`, the answer of the guard, so the answer tells nothing about the code. A body that
/// does not read is 400 `bad_request`.
async fn claim(
    State(control): State<Arc<dyn Control>>,
    axum::Extension(claims): axum::Extension<Arc<Claims>>,
    Body(body): Body<ClaimBody>,
) -> Response {
    match claims.take(&body.code, control.now_ms()) {
        Some(set_cookie) => {
            let mut response = Json(json!({})).into_response();
            response.headers_mut().insert(header::SET_COOKIE, set_cookie);
            response
        }
        None => forbidden(),
    }
}

/// The answer 400 `bad_request` with `message`.
fn bad_request(message: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "bad_request", "message": message.into()}}))).into_response()
}

/// The JSON body of the routes of Task 5: a body that does not read as `T` (not JSON, a missing field, a field of another
/// type, an unknown field, a token key of serde_json) is 400 `bad_request`, and a body over [`BODY_MAX`] is 413
/// `too_large`.
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match JsonOf::<T>::from_request(request, state).await {
            Ok(JsonOf(body)) => Ok(Body(body)),
            Err(refusal) if refusal.status == StatusCode::PAYLOAD_TOO_LARGE => {
                let body = json!({"error": {"code": "too_large", "message": format!("the body is over {BODY_MAX} bytes")}});
                Err((StatusCode::PAYLOAD_TOO_LARGE, Json(body)).into_response())
            }
            Err(refusal) => Err(bad_request(refusal.text)),
        }
    }
}

/// A JSON body with the answers of axum's `Json` (415 for a type that is not JSON, 400 for text that is not JSON, 422 for
/// JSON of a wrong shape, the answer of a body that does not read, such as 413), parsed through ferrobase_json: a token
/// key of serde_json is a wrong shape (422), never JSON that parses again.
struct JsonOf<T>(T);

/// The refusal of [`JsonOf`]: the status and the text of the answer.
struct JsonRefusal {
    status: StatusCode,
    text: String,
}

impl IntoResponse for JsonRefusal {
    fn into_response(self) -> Response {
        (self.status, self.text).into_response()
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonOf<T> {
    type Rejection = JsonRefusal;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !is_json_type(request.headers()) {
            let text = "Expected request with `Content-Type: application/json`".to_string();
            return Err(JsonRefusal { status: StatusCode::UNSUPPORTED_MEDIA_TYPE, text });
        }
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|rejection| JsonRefusal { status: rejection.status(), text: rejection.body_text() })?;
        ferrobase_json::from_slice(&bytes).map(JsonOf).map_err(|error| {
            let (status, what) = match error.classify() {
                serde_json::error::Category::Data => {
                    (StatusCode::UNPROCESSABLE_ENTITY, "Failed to deserialize the JSON body into the target type")
                }
                _ => (StatusCode::BAD_REQUEST, "Failed to parse the request body as JSON"),
            };
            JsonRefusal { status, text: format!("{what}: {error}") }
        })
    }
}

/// The rule of axum's `Json` for the `Content-Type`: `application/json` or `application/<name>+json`, with parameters or
/// none.
fn is_json_type(headers: &HeaderMap) -> bool {
    let Some(content_type) = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()) else { return false };
    let essence = content_type.split_once(';').map_or(content_type, |(essence, _)| essence).trim().to_ascii_lowercase();
    essence.split_once('/').is_some_and(|(kind, subtype)| kind == "application" && (subtype == "json" || subtype.ends_with("+json")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailBody {
    to: Option<String>,
    kind: Option<String>,
    #[serde(default)]
    settle: bool,
}

/// `{"to"?: address, "kind"?: kind, "settle"?: bool}`: the captured mails that the test server keeps (ruling 10, the last
/// [`MAIL_KEPT`]), the oldest first, as `{"mails": [{to, kind, subject, text, html, link, replyTo}]}`, only those to `to`
/// (the address as the mail has it) and of `kind` when they are given. With `"settle": true` it first waits until the mail
/// queue of auth is empty and no mail of it is in progress ([`Control::mails_settled`]; the queue drains, so the wait ends):
/// a mail of auth that a request queued is then there. It does not wait for a mail that no request queued. A reset empties
/// the mails.
///
/// `"dropped": [{to, kind, reason}]` (plan test-e2e, Task 5c) are the mails that auth did not send and that no error
/// reports, the last [`MAIL_KEPT`], the oldest first, with the same filters. `reason` is `throttled` (a limit of class M,
/// only when the throttles count: `--set test.throttles=on` or a reset with `"throttles": true`), `unknown_target` (R13
/// or R22 for an address that no user can take, a request that named no valid address, or R15, R41 or R45 of a user with
/// no address: the route sends no mail and its answer does not show it), `queue_full`, `lookup_bound` (R22 got no task),
/// `render_failed` or `failed` (the lookup of R13 or R22 after the answer failed) ([`ferrobase_auth::mail::DropReason`]).
/// `to` is the normal form of the address, or null when there is none. A reset empties them too.
async fn mail(State(control): State<Arc<dyn Control>>, Body(body): Body<MailBody>) -> Response {
    let MailBody { to, kind, settle } = body;
    if [&to, &kind].into_iter().flatten().any(|filter| filter.len() > MAIL_FILTER_MAX) {
        return bad_request(format!("to and kind are at most {MAIL_FILTER_MAX} bytes"));
    }
    if settle {
        control.mails_settled().await;
    }
    let matches = |mail: &serde_json::Value, key: &str, filter: &Option<String>| {
        filter.as_deref().is_none_or(|filter| mail.get(key).and_then(serde_json::Value::as_str) == Some(filter))
    };
    let mails: Vec<serde_json::Value> =
        control.mails().into_iter().filter(|mail| matches(mail, "to", &to) && matches(mail, "kind", &kind)).collect();
    let dropped: Vec<serde_json::Value> =
        control.dropped_mails().into_iter().filter(|mail| matches(mail, "to", &to) && matches(mail, "kind", &kind)).collect();
    Json(json!({ "mails": mails, "dropped": dropped })).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}

/// `{}`: the last captured pushes (`PushService::captured`, the last 100), as `{"pushes": [...]}`.
async fn push(State(control): State<Arc<dyn Control>>, Body(EmptyBody {}): Body<EmptyBody>) -> Response {
    Json(json!({ "pushes": control.pushes() })).into_response()
}

/// `{}`: `{"openSockets": n, "droppedMails": n}`, the sync sockets that are open now (ruling 12) and the mails that auth
/// dropped since the open (Task 5c; also those that left the last [`MAIL_KEPT`] of `/_test/mail`).
async fn stats(State(control): State<Arc<dyn Control>>, Body(EmptyBody {}): Body<EmptyBody>) -> Response {
    Json(json!({ "openSockets": control.open_sockets(), "droppedMails": control.dropped_count() })).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordBody {
    op: String,
    collection: String,
    id: Option<String>,
    data: Option<serde_json::Map<String, serde_json::Value>>,
}

impl RecordBody {
    /// The request of the body, or why it is not one.
    fn request(self) -> Result<RecordRequest, String> {
        let collection = CollectionName::parse(&self.collection).map_err(|error| format!("collection: {error}"))?;
        let id = self.id.map(RowId::from);
        let data = self.data.map(|fields| fields.into_iter().map(|(key, value)| (key, ferrobase_data::Value::from_json(value))).collect());
        match (self.op.as_str(), id, data) {
            ("get", Some(id), None) => Ok(RecordRequest::Get { collection, id }),
            ("create", None, Some(data)) => Ok(RecordRequest::Create { collection, data }),
            ("update", Some(id), Some(data)) => Ok(RecordRequest::Update { collection, id, data }),
            ("delete", Some(id), None) => Ok(RecordRequest::Delete { collection, id }),
            ("get" | "delete", ..) => Err("a get and a delete take an id and no data".to_string()),
            ("create", ..) => Err("a create takes data (with its id, or none for a new id) and no id".to_string()),
            ("update", ..) => Err("an update takes an id and data".to_string()),
            (op, ..) => Err(format!("op is get, create, update or delete, not {op:?}")),
        }
    }
}

/// `{"op": "get"|"create"|"update"|"delete", "collection": "<package>/<name>", "id"?, "data"?}`: one record with full
/// authority, as server code reads and writes it (ruling 11). A get and a delete take an `id`, an update an `id` and
/// `data` (the fields to change), and a create `data` (the whole record; a new id when it has none). A get, a create and
/// an update answer `{"record": {...}}` (the stored record), and a delete `{}`. A refusal of the read or the write is its
/// code (400 `invalid_row`, `rejected` or `unknown_collection`, 404 `not_found`, 409 `conflict`, 503 `hook_timeout`, ...).
/// A create in `users` and an update of a guarded column of `users` are 403 `forbidden`, and a private `_` table is 400
/// `bad_request` ([`auth_table_refusal`]).
/// It is in [`control_router`] only, which only `test-server` serves: it writes with no rule, so it must never be on
/// `serve` or `dev`.
async fn record(State(control): State<Arc<dyn Control>>, Body(body): Body<RecordBody>) -> Response {
    let request = match body.request() {
        Ok(request) => request,
        Err(message) => return bad_request(message),
    };
    match control.record(request).await {
        Ok(answer) => Json(answer).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

    use std::{cell::Cell, future::Future, pin::Pin};

    use super::{control_guard, data_dir, set_flags, until_quiet};

    fn pair(key: &str, value: &str) -> (String, String) {
        (key.to_string(), value.to_string())
    }

    /// `JsonOf` answers 415 for a body with no `Content-Type` or a type that is not JSON, as axum's `Json` did, and takes
    /// `application/json` with parameters and `application/<name>+json`. The guard of the control routes refuses a type
    /// that is not `application/json` first (403), so only this test reaches the 415.
    #[tokio::test]
    async fn json_of_answers_415_for_a_type_that_is_not_json() {
        use axum::extract::FromRequest as _;
        let read = |content_type: Option<&'static str>| async move {
            let mut request = axum::http::Request::builder().method("POST").uri("/");
            if let Some(value) = content_type {
                request = request.header(header::CONTENT_TYPE, value);
            }
            let request = request.body(axum::body::Body::from("{\"advanceMs\":1}")).unwrap();
            super::JsonOf::<super::ClockBody>::from_request(request, &()).await.err().map(|refusal| refusal.status)
        };
        for content_type in [None, Some("text/plain"), Some("application/jsonx"), Some("text/json")] {
            assert_eq!(read(content_type).await, Some(StatusCode::UNSUPPORTED_MEDIA_TYPE), "{content_type:?}");
        }
        for content_type in ["application/json", "Application/JSON; charset=utf-8", "application/merge-patch+json"] {
            assert_eq!(read(Some(content_type)).await, None, "{content_type}");
        }
    }

    /// Ruling 6a: a leading `{origin}` in the value of a link template becomes the origin of the test server; anywhere else,
    /// and in any other key (`oauthReturnNative` too), it stays as it is.
    #[test]
    fn origin_is_replaced_only_at_the_start_of_a_link_template() {
        let origin = "http://127.0.0.1:4321";
        let given = vec![
            pair("auth.urls.invite", "{origin}/invite#token={token}"),
            pair("auth.urls.oauthReturn", "{origin}/back#code={token}"),
            pair("auth.urls.reset", "https://app.example/{origin}#token={token}"),
            pair("auth.urls.oauthReturnNative", "{origin}x"),
            pair("auth.otp.enabled", "{origin}"),
        ];
        let want = vec![
            pair("auth.urls.invite", "http://127.0.0.1:4321/invite#token={token}"),
            pair("auth.urls.oauthReturn", "http://127.0.0.1:4321/back#code={token}"),
            pair("auth.urls.reset", "https://app.example/{origin}#token={token}"),
            pair("auth.urls.oauthReturnNative", "{origin}x"),
            pair("auth.otp.enabled", "{origin}"),
        ];
        assert_eq!(set_flags(given, origin).unwrap(), want);
    }

    /// Ruling 6: a key that test-server owns, or a key below one, is refused with `invalid_config` and the key; a key that
    /// only starts with the same letters is not.
    #[test]
    fn the_keys_that_test_server_owns_are_refused() {
        for key in ["mail", "mail.transport", "push.apns.keyId", "tls.mode", "http.publicUrl", "listeners.bind", "listeners"] {
            let refused = set_flags(vec![pair(key, "x")], "http://127.0.0.1:1").unwrap_err().to_string();
            assert!(refused.starts_with("invalid_config:") && refused.contains(&format!("(key {key})")), "{key}: {refused}");
        }
        for key in ["http.port", "http.publicUrlX", "mailbox.size", "seed.clock"] {
            assert!(set_flags(vec![pair(key, "x")], "http://127.0.0.1:1").is_ok(), "{key}");
        }
    }

    /// G146: `test.cron` is taken out of the `--set` pairs: absent or `real` runs the schedules by the time of the clock,
    /// `held` holds them, the last pair wins, and another value is `invalid_config`.
    #[test]
    fn an_unknown_test_cron_value_refuses_the_start() {
        let (held, rest) = super::cron_of(vec![pair("seed.clock", "fixed")]).unwrap();
        assert_eq!((held, rest), (false, vec![pair("seed.clock", "fixed")]));
        let (held, rest) = super::cron_of(vec![pair("test.cron", "held"), pair("seed.clock", "fixed")]).unwrap();
        assert_eq!((held, rest), (true, vec![pair("seed.clock", "fixed")]));
        let (held, _) = super::cron_of(vec![pair("test.cron", "held"), pair("test.cron", "real")]).unwrap();
        assert!(!held);
        let refused = super::cron_of(vec![pair("test.cron", "off")]).unwrap_err().to_string();
        assert!(refused.starts_with("invalid_config:") && refused.contains("test.cron"), "{refused}");
    }

    /// Task 5c of plan test-e2e: `test.throttles` is taken out of the `--set` pairs: absent or `off` holds the throttles,
    /// `on` counts them, the last pair wins, and another value is `invalid_config`. The other pairs stay in their order.
    #[test]
    fn the_throttle_switch_is_taken_out_of_the_set_pairs() {
        use ferrobase_auth::throttle::Throttles;
        let (throttles, rest) = super::throttles_of(vec![pair("seed.clock", "fixed"), pair("auth.otp.enabled", "true")]).unwrap();
        assert_eq!((throttles, rest), (Throttles::Held, vec![pair("seed.clock", "fixed"), pair("auth.otp.enabled", "true")]));
        let (throttles, rest) = super::throttles_of(vec![pair("test.throttles", "on"), pair("seed.clock", "fixed")]).unwrap();
        assert_eq!((throttles, rest), (Throttles::Counted, vec![pair("seed.clock", "fixed")]));
        let (throttles, _) = super::throttles_of(vec![pair("test.throttles", "on"), pair("test.throttles", "off")]).unwrap();
        assert_eq!(throttles, Throttles::Held);
        let refused = super::throttles_of(vec![pair("test.throttles", "yes")]).unwrap_err().to_string();
        assert!(refused.starts_with("invalid_config:") && refused.contains("test.throttles"), "{refused}");
    }

    /// Owner answer 1 of plan test-e2e: only a start of the harness keeps captured mails in memory; a start of `serve` or
    /// `dev` (no harness: each calls `mail_kept`, `dev` in `backend::start_backend_with`) keeps none.
    #[test]
    fn only_the_harness_keeps_mails_in_memory() {
        let serve = crate::Settings::default();
        assert_eq!(super::mail_kept(&serve), None);
        let harness = crate::Settings {
            harness: Some(super::Harness {
                clock: std::sync::Arc::new(ferrobase_data::ShiftedClock::new()),
                control: super::ControlToken::generate().unwrap(),
                throttles: ferrobase_auth::throttle::Throttles::Held,
                cron_held: false,
            }),
            ..crate::Settings::default()
        };
        assert_eq!(super::mail_kept(&harness), Some(super::MAIL_KEPT));
    }

    /// Item F of the Task 5 review: a write of `/_test/record` names the writer generation of the code that it read, as a
    /// write of a package data handle does (`PackageDb`). A code whose generation is not the live one of the writer is
    /// refused with 503 `server_busy` and writes nothing; the twin, the live generation, writes. A write that passed no
    /// generation would not be refused.
    #[test]
    fn a_record_write_names_the_writer_generation_of_its_code() {
        use std::sync::Arc;
        let dir = ferrobase_testlog::private_tempdir();
        let schema = ferrobase_data::Schema::from_compiled(
            &ferrobase_data::PackageName::parse("demo").unwrap(),
            concat!(
                r#"{"formatVersion":7,"collections":{"items":{"fields":{"title":{"type":"text","required":false}},"#,
                r#""indexes":[],"rules":{"read":{}}}}}"#,
            ),
        )
        .unwrap();
        // The tables in the DDL of the migration generator, as the tests of `ferrobase-data` make them.
        let ddl = ferrobase_migrate::create_statements(&schema, "demo_items").unwrap().join("\n");
        let database = ferrobase_data::Database::open(dir.path(), schema, ferrobase_data::Options::default()).unwrap();
        database.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        let live = database.write_generation();
        let code_of = |generation: u64| {
            crate::rust_runtime::pinned_code(move || {
                Some((Arc::new(ferrobase_data::NoServerCode) as Arc<dyn ferrobase_data::ServerCode>, generation))
            })
        };
        let collection = ferrobase_data::CollectionName::parse("demo/items").unwrap();
        let create = |id: &str| super::RecordRequest::Create {
            collection: collection.clone(),
            data: [
                ("id".to_string(), ferrobase_data::Value::Text(ferrobase_data::test_id(id))),
                ("title".to_string(), ferrobase_data::Value::Text(id.to_string())),
            ]
            .into_iter()
            .collect(),
        };
        let refused = super::record_of(&database, &code_of(live + 1), create("stale"));
        let refusal = refused.as_ref().err().map(|refusal| (refusal.status, refusal.code.as_str()));
        assert_eq!(refusal, Some((StatusCode::SERVICE_UNAVAILABLE, "server_busy")), "{refused:?}");
        let get = |id: &str| super::RecordRequest::Get {
            collection: collection.clone(),
            id: ferrobase_data::RowId::from(ferrobase_data::test_id(id)),
        };
        assert_eq!(
            super::record_of(&database, &code_of(live), get("stale")).unwrap_err().code,
            "not_found",
            "the refused write wrote nothing"
        );
        let written = super::record_of(&database, &code_of(live), create("live")).unwrap();
        assert_eq!(written["record"]["title"], "live", "{written}");
    }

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

    const TOKEN: &str = "fbc_unit-test-token";

    /// The guard state of these tests: the port [`PORT`] and the token [`TOKEN`].
    fn state() -> super::GuardState {
        super::GuardState { port: PORT, token: super::ControlToken(std::sync::Arc::new(zeroize::Zeroizing::new(TOKEN.to_string()))) }
    }

    /// The headers of a request with the right token, and `host` and `content_type` when given.
    fn headers(host: Option<&str>, content_type: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(super::CONTROL_HEADER, HeaderValue::from_static(TOKEN));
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
            assert_eq!(control_guard(peer(good), &right(), &state()), Ok(()), "{good}");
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
            assert_eq!(control_guard(peer(bad), &right(), &state()), Err(StatusCode::FORBIDDEN), "{bad}");
        }
    }

    /// The host must be this server by its two names and its port; a name that resolves to 127.0.0.1 is not enough
    /// (DNS rebinding), and a request with no host or two hosts is refused.
    #[test]
    fn only_the_two_loopback_names_with_the_port_pass_the_host_check() {
        let loopback = peer("127.0.0.1:5000");
        for good in ["127.0.0.1:4321", "localhost:4321", "LOCALHOST:4321"] {
            assert_eq!(control_guard(loopback, &headers(Some(good), Some("application/json")), &state()), Ok(()), "{good}");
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
            assert_eq!(
                control_guard(loopback, &headers(Some(bad), Some("application/json")), &state()),
                Err(StatusCode::FORBIDDEN),
                "{bad}"
            );
        }
        assert_eq!(control_guard(loopback, &headers(None, Some("application/json")), &state()), Err(StatusCode::FORBIDDEN));
        let mut two = right();
        two.append(header::HOST, HeaderValue::from_static("localhost:4321"));
        assert_eq!(control_guard(loopback, &two, &state()), Err(StatusCode::FORBIDDEN));
    }

    /// A page of another site can send `text/plain`, a form type or no type without a preflight; only JSON passes.
    #[test]
    fn only_json_passes_the_content_type_check() {
        let loopback = peer("127.0.0.1:5000");
        for good in ["application/json", "application/json; charset=utf-8", "Application/JSON"] {
            assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), Some(good)), &state()), Ok(()), "{good}");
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
            assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), Some(bad)), &state()), Err(StatusCode::FORBIDDEN), "{bad}");
        }
        assert_eq!(control_guard(loopback, &headers(Some("127.0.0.1:4321"), None), &state()), Err(StatusCode::FORBIDDEN));
    }

    /// The control token of the Task 5 review: only the one token of the process passes; no token, another token, a part
    /// or a longer text of it, and two token headers are refused.
    #[test]
    fn only_the_control_token_of_the_process_passes() {
        let loopback = peer("127.0.0.1:5000");
        assert_eq!(control_guard(loopback, &right(), &state()), Ok(()));
        let mut none = right();
        none.remove(super::CONTROL_HEADER);
        assert_eq!(control_guard(loopback, &none, &state()), Err(StatusCode::FORBIDDEN), "no token");
        for bad in ["", "fbc_other-token", "fbc_unit-test-toke", "fbc_unit-test-token2", "FBC_UNIT-TEST-TOKEN"] {
            let mut given = right();
            given.insert(super::CONTROL_HEADER, HeaderValue::from_str(bad).unwrap());
            assert_eq!(control_guard(loopback, &given, &state()), Err(StatusCode::FORBIDDEN), "{bad:?}");
        }
        let mut two = right();
        two.append(super::CONTROL_HEADER, HeaderValue::from_static(TOKEN));
        assert_eq!(control_guard(loopback, &two, &state()), Err(StatusCode::FORBIDDEN), "two token headers");
    }

    /// The token is 32 random bytes as base64url after its prefix, new at each call, and its `Debug` text holds none of it.
    #[test]
    fn a_control_token_is_random_and_its_debug_text_hides_it() {
        let (first, second) = (super::ControlToken::generate().unwrap(), super::ControlToken::generate().unwrap());
        assert_ne!(first.text(), second.text());
        assert_eq!(first.text().len(), "fbc_".len() + 43, "{}", first.text().len());
        assert_eq!(format!("{first:?}"), "ControlToken(..)");
    }
}
