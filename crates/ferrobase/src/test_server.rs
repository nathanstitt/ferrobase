//! `ferrobase test-server`: the harness of the tests of an app (ruling 25).
//!
//! It is `serve` on 127.0.0.1 with a free port, a temporary data directory that it makes and removes (there is no option
//! for a data directory: the control routes move the clock, so they must never reach a real database), a shifted clock,
//! and the control routes below `/_test/`. The control router is merged only when `Settings::harness` is set, and only
//! [`run`] sets it: `serve` and `dev` have none of the routes.
use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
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
use ferrobase_data::ShiftedClock;
use ferrobase_js::{Cron, Jobs, Pool};
use ferrobase_sync::head_timeout::Peer;
use serde::Deserialize;
use serde_json::json;

use crate::{Ends, Serve, Settings, build_command::json_line};

/// What the control routes act on.
pub trait Control: Send + Sync {
    /// Resolves when no `after` hook runs or waits.
    fn settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Resolves when no schedule is due, no job runs and no job is due.
    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Moves the clock forward and gives the time now, in milliseconds since the Unix epoch.
    fn advance(&self, by_ms: i64) -> i64;
}

/// What `serve` takes of the harness.
#[derive(Debug, Clone)]
pub struct Harness {
    /// The clock of the writer, so of the jobs, the cron and the timers. The limits of the hooks and of the calls stay on
    /// real time (ruling 27).
    pub clock: Arc<ShiftedClock>,
}

/// The arguments of `ferrobase test-server`.
#[derive(Debug, Clone)]
pub struct TestServerArgs {
    /// The app directory.
    pub app: PathBuf,
    /// A directory of `ferrobase build` to serve in place of a build.
    pub prebuilt: Option<PathBuf>,
}

/// `ferrobase test-server --app <dir> [--prebuilt <dir>]`: `serve` with a temporary data directory, the shifted clock and
/// the control routes. It prints one ready line `{"event":"ready","url":...,"buildId":...}` and stops at the end of its
/// stdin or at SIGTERM or SIGINT, then removes its data directory.
///
/// # Errors
///
/// As `serve`, and a temporary directory that cannot be made or removed.
pub async fn run(args: TestServerArgs) -> anyhow::Result<()> {
    let data = tempfile::Builder::new()
        .prefix("ferrobase-test-server-")
        .tempdir()
        .context("cannot make the temporary data directory of the test server")?;
    let signals = crate::stop_signal().context("cannot catch SIGTERM and SIGINT")?;
    let stop = async move {
        tokio::select! {
            signal = signals => signal,
            () = stdin_ended() => "the end of stdin",
        }
    };
    let ready = |line: &serde_json::Value| -> anyhow::Result<()> {
        use std::io::Write;
        print!("{}", json_line(&json!({"event": "ready", "url": line["url"], "buildId": line["buildId"]})));
        std::io::stdout().flush()?;
        Ok(())
    };
    let settings = Settings { harness: Some(Harness { clock: Arc::new(ShiftedClock::new()) }), ..Settings::default() };
    let serve = Serve {
        app_dir: &args.app,
        data: data.path(),
        port: 0,
        dev_users: &[],
        source_maps: false,
        prebuilt: args.prebuilt.as_deref(),
        settings,
    };
    let served = crate::serve_until(serve, Ends { stop, kept: ferrobase_js::kept_runtimes_full(), ready: Box::new(ready) }).await;
    // The database closed in order before `serve_until` returned: nothing writes in the directory now.
    let removed = data.close().context("cannot remove the temporary data directory of the test server");
    match (served, removed) {
        (Err(error), removed) => {
            if let Err(removal) = removed {
                tracing::warn!(error = %removal, "the temporary data directory was not removed");
            }
            Err(error)
        }
        (Ok(()), removed) => removed,
    }
}

/// Resolves at the end of stdin (the test that started the server is gone or has closed the pipe), or when a read fails.
async fn stdin_ended() {
    // Whatever arrives on stdin is dropped: the pipe is only the lifetime of the server.
    let _ = tokio::io::copy(&mut tokio::io::stdin(), &mut tokio::io::sink()).await;
}

/// The real target of the control routes. The job runner and the scheduler are weak: their drop stops them, before the
/// database closes, and a request that waits must not keep them.
pub(crate) struct Running {
    pub(crate) pool: Arc<Pool>,
    pub(crate) jobs: Weak<Jobs>,
    pub(crate) cron: Weak<Cron>,
    pub(crate) clock: Arc<ShiftedClock>,
}

impl Control for Running {
    fn settled(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.pool.settled())
    }

    fn jobs_idle(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (jobs, cron) = (self.jobs.clone(), self.cron.clone());
        // A fire of a schedule adds a job, and a job can add a job: the schedules first, then the jobs. A task that ended
        // with the server ends the wait. A request holds its task until it answers, so a stop that comes while a test
        // still waits stops the runner at the end of that request.
        Box::pin(async move {
            let cron = cron.upgrade();
            if let Some(cron) = &cron {
                cron.idle().await;
            }
            let jobs = jobs.upgrade();
            if let Some(jobs) = &jobs {
                jobs.idle().await;
            }
        })
    }

    fn advance(&self, by_ms: i64) -> i64 {
        self.clock.advance(by_ms)
    }
}

/// The control routes, all `POST` with a JSON body: `/_test/settled` and `/_test/jobs-idle` answer `{}` when they hold,
/// `/_test/clock` `{"advanceMs": n}` (n of 0 or more) answers `{"now": ms}`. Each route is behind [`control_guard`].
/// `port` is the port that the server listens on.
pub fn control_router(control: Arc<dyn Control>, port: u16) -> Router {
    Router::new()
        .route("/_test/settled", post(settled))
        .route("/_test/jobs-idle", post(jobs_idle))
        .route("/_test/clock", post(clock))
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
async fn guard(State(port): State<u16>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, request: Request, next: Next) -> Response {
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
    Json(json!({"now": control.advance(body.advance_ms)})).into_response()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

    use super::control_guard;

    const PORT: u16 = 4321;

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
