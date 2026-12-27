//! The limit of a route call under load (plan g88, rulings 14 to 16): a route that is not a `stream` route has the CPU
//! limit `--call-limit-ms` and the wall backstop `--call-wall-limit-ms`; a `stream` route keeps its wall limit
//! `--route-stream-limit-ms`.
//!
//! The server is the route router of `ferrobase::routes_http` on a real socket, over the pool of the fixture app
//! `tests/fixtures/routes`, with the route limits of `ServerCodeSettings::routes`. A route of the fixture waits at a gate
//! of `__test` (as for the answer of a slow `fetch`, with no network) until the test opens it. The timer of the limits is
//! held: the test moves it, and the move counts as wall time and as CPU time of the runtime threads. A call that waits
//! at its gate is in no turn, so the move does not count in its CPU time.
//!
//! Test rules: no sleep, no real network, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a
//! failure path only.
use crate::server_code;

use std::future::{Future, IntoFuture};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::ServerCodeSettings;
use ferrobase::routes_http::{CallerRefusal, RouteCaller, RouteService, router};
use ferrobase_js::{JobSettings, PoolSettings, RouteIdentity};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use server_code::{Built, start_built};

/// The CPU limit of the tests.
const CALL_LIMIT: Duration = Duration::from_secs(1);

/// The wall backstop of the tests: above three CPU limits, so that a backstop of three CPU limits (the default) would
/// end the call that the test lets go on.
const CALL_WALL_LIMIT: Duration = Duration::from_secs(20);

/// The wall limit of a `stream` route in the tests: above the wall backstop.
const STREAM_LIMIT: Duration = Duration::from_secs(600);

/// Refuses each bearer: the routes of these tests are public.
struct NoCaller;

impl RouteCaller for NoCaller {
    fn caller<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async {
            Err(CallerRefusal { code: "invalid_token", status: 401, message: "the token is not valid".to_string(), retry_after: None })
        })
    }
}

/// A route router on a socket, over the pool of the fixture.
struct Served {
    built: Built,
    base: String,
    client: reqwest::Client,
}

/// Runs `test` on a tokio runtime whose threads send their events to the capture that the test gets.
fn run<Fut: Future<Output = ()>>(test: impl FnOnce(Arc<Capturing>) -> Fut) {
    let events = Arc::new(Capturing::start());
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap();
    runtime.block_on(test(Arc::clone(&events)));
    drop(runtime);
}

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The route router with the route limits of the settings of server code that have the limits of the tests.
async fn serve() -> Served {
    let code = ServerCodeSettings {
        call_limit: CALL_LIMIT,
        call_wall_limit: CALL_WALL_LIMIT,
        route_stream_limit: STREAM_LIMIT,
        ..ServerCodeSettings::default()
    };
    let pool = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 2,
        route_calls: 4,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let jobs = JobSettings::for_pool(&pool);
    let built = start_built("routes", pool, jobs).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let current = built.pool.clone();
    let service = Arc::new(RouteService::new(
        Box::new(move || Some(current.clone())),
        Arc::new(NoCaller),
        code.routes(),
        base.clone(),
        built.clock.clone(),
    ));
    let app = router(service).into_make_service_with_connect_info::<SocketAddr>();
    ferrobase_log::spawn(axum::serve(ferrobase_sync::server::listener(listener), app).into_future());
    Served { built, base, client: ferrobase_client_tls::builder().unwrap().build().unwrap() }
}

impl Served {
    /// Sends a GET of `path` on a task: the status and the body of its answer.
    fn get(&self, path: &str) -> tokio::task::JoinHandle<(u16, String)> {
        let request = self.client.get(format!("{}/api/notes{path}", self.base));
        ferrobase_log::spawn(async move {
            let response = guard("a GET", request.send()).await.unwrap();
            let status = response.status().as_u16();
            (status, guard("a body", response.text()).await.unwrap())
        })
    }

    /// Waits until a call has reached `__test.wait(name)`.
    async fn at_gate(&self, name: &str) {
        let pool = self.built.pool.clone();
        let text = format!("wait:{name}");
        let waited = guard("a call at its gate", ferrobase_log::spawn_blocking(move || pool.wait_for_requests_for_tests(&text, 1))).await;
        waited.unwrap_or_else(|error| panic!("the wait for a request failed: {error}"));
    }
}

/// The `outcome` and the `reason` of the span of the one route call of `pattern`.
fn end_of(events: &Capturing, pattern: &str) -> (Option<String>, Option<String>) {
    let captured = events.captured();
    let spans: Vec<_> = captured
        .spans_named("ferrobase.route")
        .into_iter()
        .filter(|span| span.fields.get("route").map(String::as_str) == Some(pattern))
        .collect();
    assert_eq!(spans.len(), 1, "{spans:?}");
    (spans[0].fields.get("outcome").cloned(), spans[0].fields.get("reason").cloned())
}

/// Ruling 14 of g88: the CPU limit of a route call counts the CPU time of its own turns. A route that waits off the CPU
/// at its gate (a stub of a slow `fetch` that the test holds) while the timer moves past five CPU limits, below the wall
/// backstop, answers 200 when the test opens the gate. Its next turn checks the ends, so the result is known with no
/// wake of the limits. Mutation: the backstop is three CPU limits and not `--call-wall-limit-ms` → the turn ends
/// `call`, 500.
#[test]
fn a_route_that_waits_on_a_slow_fetch_stub_past_the_cpu_limit_answers_200() {
    run(|_events| async move {
        let served = serve().await;
        let answer = served.get("/slow/s1");
        served.at_gate("s1").await;
        served.built.timer.advance(CALL_LIMIT * 5);
        served.built.pool.open_for_tests("s1");
        // The span of a call that answered records its end after the answer, so the test reads the answer only.
        assert_eq!(guard("the answer", answer).await.unwrap(), (200, "slow".to_string()));
    });
}

/// Ruling 16 of g88: past the wall backstop, a route call that waits at its gate ends `timeout` with the reason `call`
/// (not `cpu`): the client gets 500 `server_error`. The gate is never opened.
#[test]
fn a_route_that_waits_past_the_wall_backstop_times_out_with_reason_call() {
    run(|events| async move {
        let served = serve().await;
        let answer = served.get("/slow/s2");
        served.at_gate("s2").await;
        served.built.timer.advance(CALL_WALL_LIMIT);
        served.built.pool.wake_limits_for_tests();
        let (status, body) = guard("the answer", answer).await.unwrap();
        assert_eq!(status, 500, "{body}");
        assert!(body.contains("server_error"), "{body}");
        assert_eq!(end_of(&events, "/slow/:name"), (Some("timeout".to_string()), Some("call".to_string())));
    });
}

/// Ruling 15 of g88: a `stream` route keeps its wall limit `--route-stream-limit-ms`, not the wall backstop of the call
/// limit: past the backstop it goes on and answers 200 when the test opens its gate; past its own limit it ends
/// `timeout` with the reason `call`. The test opens the first gate only after the limit of the call read the wake and
/// stayed (`LIMIT_HELD_AFTER_WAKE`). Mutation: a `stream` route takes the wall backstop of the call limit → the wake ends
/// the first call, the note never comes, and the wait fails at `HANG_GUARD`.
#[test]
fn a_stream_route_keeps_its_wall_limit() {
    run(|events| async move {
        let served = serve().await;
        let answer = served.get("/slow-stream/k1");
        served.at_gate("k1").await;
        served.built.timer.advance(CALL_WALL_LIMIT * 2);
        served.built.pool.wake_limits_for_tests();
        let pool = served.built.pool.clone();
        let held = ferrobase_log::spawn_blocking(move || pool.wait_for_requests_for_tests(ferrobase_js::LIMIT_HELD_AFTER_WAKE, 1));
        guard("the limit of the stream call stays after the wake", held).await.unwrap();
        served.built.pool.open_for_tests("k1");
        assert_eq!(guard("the answer", answer).await.unwrap(), (200, "slow-stream".to_string()));
        // The answer comes at the head; the call of `k1` can still run after it. A move of the timer before its end would
        // end it at the stream limit too, so the first call must be over before the second starts.
        let pool = served.built.pool.clone();
        let ended = ferrobase_log::spawn_blocking(move || pool.wait_for_counts(|counts| counts.shared_calls == 0));
        guard("the end of the first call", ended).await.unwrap();

        let answer = served.get("/slow-stream/k2");
        served.at_gate("k2").await;
        served.built.timer.advance(STREAM_LIMIT);
        served.built.pool.wake_limits_for_tests();
        let (status, body) = guard("the answer", answer).await.unwrap();
        assert_eq!(status, 500, "{body}");
        // The span of the first call records its end after its answer: the test reads the one call that timed out.
        let captured = events.captured();
        let ends: Vec<_> = captured
            .spans_named("ferrobase.route")
            .into_iter()
            .filter(|span| span.fields.get("outcome").map(String::as_str) == Some("timeout"))
            .map(|span| span.fields.get("reason").cloned())
            .collect();
        assert_eq!(ends, [Some("call".to_string())]);
    });
}
