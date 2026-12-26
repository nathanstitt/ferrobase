//! The call of a `pages.frameAncestors` function on the pool (PR 2 of the client address and frames, Task 3, a security
//! task): the match of a page path (`Pool::find_frame`), the request and the context of the function (`params`, `path`,
//! `ctx.admin.db` with full authority, no module `db`), the three answers, and each failure (a throw, a bad shape, a bad
//! origin, a timeout, no place, a swap), which gives `FrameAncestors::None` and one warn line `frame_ancestors_failed`.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer (no limit comes by real time). A test
//! waits on a result, on a count of the pool, or on a request that the pool recorded. `HANG_GUARD` is a failure path.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_js::{FrameAncestors, Pool, PoolSettings, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

const PRELUDE: &str = "import { pages, routes, db, kv } from 'ferrobase:server'
";

/// One frame function that picks its answer by the token of the page path.
const FORMS: &str = r#"pages.frameAncestors('/p/forms/:token', async (request, ctx) => {
    const token = request.params.token
    if (token === 'a-b') {
        const whole = request.path === '/p/forms/a%2Db' && ctx.params.token === 'a-b' && typeof ctx.admin.db.find === 'function'
            && JSON.stringify(Object.keys(ctx).sort()) === '["admin","params"]'
        return whole ? [`https://${request.params.token}.example`] : 'none'
    }
    if (token === 'any') return 'any'
    if (token === 'none') return 'none'
    if (token === 'list') return ['HTTPS://A.example']
    if (token === 'same') return ['https://partner.test', 'https://www.app.example']
    if (token === 'plain') return ['http://partner.test']
    if (token === 'partner') return ['https://partner.test']
    if (token === 'throw') throw new Error('the secret reason')
    if (token === 'shape') return { origins: [] }
    if (token === 'undefined') return undefined
    if (token === 'bigint') return 1n
    if (token === 'wildcard') return ['https://*.a.example']
    if (token === 'crlf') return ['https://a.example\r\nX: 1']
    if (token === 'admin') return (await ctx.admin.db.find('notes/notes', {})).length === 1 ? 'any' : 'none'
    if (token === 'global') return (await db.find('notes/notes', {})).length === 1 ? 'any' : 'none'
    if (token === 'slow') { await __test.wait('never'); return 'any' }
    if (token === 'gate') { await __test.wait('frame-gate'); return 'any' }
    if (token === 'write-ctx') { ctx.x = 1; return 'any' }
    if (token === 'write-params') { ctx.params.y = 1; return 'any' }
    if (token === 'write-request') { request.params.y = 1; return 'any' }
    if (token === 'big') return ['https://a.example', 'x'.repeat(16384)]
    return (await kv.get('embed:' + token)) ?? 'none'
})
routes.post('/embed/:token', async (request, ctx) => { await kv.set('embed:' + ctx.params.token, 'any'); return new Response('ok') })
"#;

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&notes(), SCHEMA).unwrap()
}

/// The limits that `serve` gives a frame call at most: 2 s of CPU time for the call with a wall backstop of 6 s, and 1 s
/// for a place, on the held timer.
fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(2),
        call_wall: Duration::from_secs(6),
        stream_call: Duration::from_secs(2),
        wait: Duration::from_secs(1),
    }
}

fn alice() -> RouteIdentity {
    RouteIdentity { user: ferrobase_data::test_user(test_id("alice"), "member"), scopes: None, mark: None, session: None, recheck: None }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

const PUBLIC_URL: &str = "https://app.example/";

/// The settings of a pool of a server at `PUBLIC_URL`.
fn served_settings() -> PoolSettings {
    PoolSettings { public_url: Some(url::Url::parse(PUBLIC_URL).unwrap()), ..shared_settings(1, 8) }
}

fn server(code: &str) -> Server {
    server_with(code, served_settings())
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, db, pool, timer, runtime, events }
}

impl Server {
    /// The policy of the page `path`: the match, then the call with `limits`. A path with no pattern fails the test.
    fn policy_with(&self, path: &str, limits: RouteLimits) -> FrameAncestors {
        let task = self.spawn_policy(path, limits);
        self.finish(task)
    }

    fn policy(&self, path: &str) -> FrameAncestors {
        self.policy_with(path, limits())
    }

    /// The same, as a task: the test goes on while the function runs.
    fn spawn_policy(&self, path: &str, limits: RouteLimits) -> tokio::task::JoinHandle<FrameAncestors> {
        let Some(matched) = self.pool.find_frame(path) else { panic!("{path} finds no page pattern") };
        let (pool, path) = (self.pool.clone(), path.to_string());
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            pool.frame_ancestors(matched, &path, "request-1".to_string(), limits).await
        })
    }

    fn finish(&self, task: tokio::task::JoinHandle<FrameAncestors>) -> FrameAncestors {
        self.runtime.block_on(async {
            match tokio::time::timeout(HANG_GUARD, task).await {
                Ok(answer) => answer.unwrap(),
                Err(_) => panic!("the frame call did not answer in {HANG_GUARD:?}"),
            }
        })
    }

    /// The warn lines `frame_ancestors_failed` so far.
    fn failures(&self) -> Vec<ferrobase_testlog::Event> {
        self.events.named("frame_ancestors_failed")
    }

    /// The route `POST path` of alice, which must answer 200.
    fn post(&self, path: &str) {
        let matched = match self.pool.find_route("notes", "POST", path) {
            RouteLookup::Found(found) => found,
            other => panic!("POST {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "POST".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: Some(alice()),
            client: None,
            body: None,
            request_id: "request-2".to_string(),
            session_slot: None,
        };
        let pool = self.pool.clone();
        let answer = self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.route(request, limits())).await {
                Ok(answer) => answer,
                Err(_) => panic!("the route did not answer in {HANG_GUARD:?}"),
            }
        });
        match answer {
            RouteResponse::Head { status, .. } => assert_eq!(status, 200),
            RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
        }
    }

    fn insert(&self, id: &str, owner: &str) {
        let row: Row = [
            ("id".to_string(), Value::Text(test_id(id))),
            ("title".to_string(), Value::Text("a note".to_string())),
            ("owner".to_string(), Value::Text(owner.to_string())),
        ]
        .into();
        let collection = CollectionName::parse("notes/notes").unwrap();
        self.db.write_as(&Authority::Full, vec![Op::Insert { collection, row }]).unwrap();
    }
}

/// True when the event or one of its spans has the field `route` with the pattern `/p/forms/:token`.
fn names_the_pattern(event: &ferrobase_testlog::Event) -> bool {
    let pattern = "/p/forms/:token";
    event.fields.get("route").is_some_and(|route| route == pattern)
        || event.spans.iter().any(|(_, fields)| fields.get("route").is_some_and(|route| route == pattern))
}

fn origins(list: &[&str]) -> FrameAncestors {
    FrameAncestors::Origins(list.iter().map(|origin| (*origin).to_string()).collect())
}

#[test]
fn the_function_gets_the_params_and_the_path_and_admin_db() {
    let server = server(FORMS);
    assert_eq!(server.policy("/p/forms/a%2Db"), origins(&["https://a-b.example"]));
    assert!(server.failures().is_empty(), "{:?}", server.events.all());
}

#[test]
fn any_none_and_a_list_are_the_answers() {
    let server = server(FORMS);
    assert_eq!(server.policy("/p/forms/any"), FrameAncestors::Any);
    assert_eq!(server.policy("/p/forms/none"), FrameAncestors::None);
    assert_eq!(server.policy("/p/forms/list"), origins(&["https://a.example"]));
    assert!(server.failures().is_empty(), "{:?}", server.events.all());
}

#[test]
fn a_throw_a_bad_shape_and_a_bad_origin_give_none_and_a_warn() {
    let server = server(FORMS);
    for (count, token) in ["throw", "shape", "undefined", "bigint", "wildcard", "crlf"].into_iter().enumerate() {
        assert_eq!(server.policy(&format!("/p/forms/{token}")), FrameAncestors::None, "{token}");
        let failures = server.failures();
        assert_eq!(failures.len(), count + 1, "one warn line for {token}: {:?}", server.events.all());
        let last = &failures[count];
        assert_eq!(last.level, tracing::Level::WARN, "{last:?}");
        assert!(names_the_pattern(last), "the line names the pattern: {last:?}");
    }
}

/// The one line `frame_ancestors_failed` of the frame call of `token`, which gives no origin.
fn refused(server: &Server, token: &str) -> ferrobase_testlog::Event {
    assert_eq!(server.policy(&format!("/p/forms/{token}")), FrameAncestors::None, "{token}");
    let mut failures = server.failures();
    assert_eq!(failures.len(), 1, "one line for {token}: {:?}", server.events.all());
    failures.remove(0)
}

#[test]
fn a_same_site_origin_in_the_answer_gives_none() {
    let server = server(FORMS);
    let line = refused(&server, "same");
    assert_eq!(line.level, tracing::Level::WARN, "{line:?}");
    assert!(line.message.contains("frame_origin_same_site"), "{line:?}");
    assert!(names_the_pattern(&line), "{line:?}");
}

#[test]
fn an_http_origin_gives_none_on_an_https_server() {
    let server = server(FORMS);
    let line = refused(&server, "plain");
    assert!(line.message.contains("frame_origin_insecure"), "{line:?}");
}

#[test]
fn a_pool_with_no_public_url_refuses_a_listed_origin() {
    let server = server_with(FORMS, shared_settings(1, 8));
    let line = refused(&server, "partner");
    assert!(line.message.contains("frame_origin_no_public_url"), "{line:?}");
}

#[test]
fn another_site_still_frames_the_page() {
    let server = server(FORMS);
    assert_eq!(server.policy("/p/forms/partner"), origins(&["https://partner.test"]));
    assert_eq!(server.policy("/p/forms/any"), FrameAncestors::Any);
    assert!(server.failures().is_empty(), "{:?}", server.events.all());
}

#[test]
fn the_refusal_is_an_error_line_on_a_development_pool() {
    let server = server_with(FORMS, PoolSettings { development: true, ..served_settings() });
    let line = refused(&server, "same");
    assert_eq!(line.level, tracing::Level::ERROR, "{line:?}");
}

/// A job that gives what the three frame functions of the module answer, at load and in the call.
const NATIVES: &str = r#"import { jobs, isSameSite, isAllowedFrameOrigin, publicUrl } from 'ferrobase:server'
const atLoad = [publicUrl(), isSameSite('https://app.example'), isAllowedFrameOrigin('https://partner.test')]
const thrown = (work) => { try { work(); return 'no throw' } catch (error) { return error.name } }
jobs.define('natives', () => [
    isSameSite('https://x.app.example'),
    isSameSite('https://partner.test'),
    isAllowedFrameOrigin('http://partner.test'),
    isAllowedFrameOrigin('https://partner.test'),
    isSameSite('not an origin'),
    publicUrl(),
    atLoad,
    thrown(() => isSameSite(1)),
    thrown(() => isAllowedFrameOrigin()),
])
"#;

fn natives(settings: PoolSettings) -> serde_json::Value {
    let server = server_with(NATIVES, settings);
    let (pool, runtime) = (server.pool.clone(), &server.runtime);
    let answer = runtime.block_on(async move {
        match tokio::time::timeout(HANG_GUARD, pool.run_for_tests("natives", "null")).await {
            Ok(answer) => answer,
            Err(_) => panic!("the job did not answer in {HANG_GUARD:?}"),
        }
    });
    match answer {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(error) => panic!("the job failed: {error:?}"),
    }
}

#[test]
fn server_code_reads_the_public_url_and_the_frame_rule() {
    assert_eq!(
        natives(served_settings()),
        serde_json::json!([true, false, false, true, false, PUBLIC_URL, [PUBLIC_URL, true, true], "TypeError", "TypeError"])
    );
}

#[test]
fn with_no_public_url_each_origin_is_refused_to_server_code() {
    assert_eq!(
        natives(shared_settings(1, 8)),
        serde_json::json!([false, false, false, false, false, null, [null, false, false], "TypeError", "TypeError"])
    );
}

#[test]
fn admin_db_reads_all_rows_and_the_global_db_throws() {
    let server = server(FORMS);
    server.insert("n1", &test_id("bob"));
    assert_eq!(server.policy("/p/forms/admin"), FrameAncestors::Any);
    assert_eq!(server.policy("/p/forms/global"), FrameAncestors::None);
    let failures = server.failures();
    assert_eq!(failures.len(), 1, "{:?}", server.events.all());
    assert!(failures[0].message.contains("threw"), "{:?}", failures[0]);
    // The JS half refuses the module `db` before a request goes to Rust (`checkScope`); Rust refuses it too, with another
    // text, so the text shows which layer refused.
    let refused = failures[0].fields.get("error").is_some_and(|error| error.contains("db.find does not work here: in a route use ctx.db"));
    assert!(refused, "{:?}", failures[0]);
}

#[test]
fn kv_works_in_the_function() {
    let server = server(FORMS);
    assert_eq!(server.policy("/p/forms/k1"), FrameAncestors::None);
    server.post("/embed/k1");
    assert_eq!(server.policy("/p/forms/k1"), FrameAncestors::Any);
    assert_eq!(server.policy("/p/forms/k2"), FrameAncestors::None);
}

#[test]
fn a_slow_function_runs_out_of_time_and_gives_none() {
    let server = server(FORMS);
    let task = server.spawn_policy("/p/forms/slow", limits());
    server.pool.wait_for_requests_for_tests("wait:never", 1);
    // The function waits off the CPU, so the wall backstop of the call ends it (ruling 15 of g88): 6 s, three times the
    // CPU limit of 2 s.
    server.timer.advance(Duration::from_secs(7));
    server.pool.wake_limits_for_tests();
    assert_eq!(server.finish(task), FrameAncestors::None);
    let failures = server.failures();
    assert_eq!(failures.len(), 1, "{:?}", server.events.all());
    assert!(failures[0].message.contains("ran out of time"), "{:?}", failures[0]);
}

#[test]
fn with_each_route_place_taken_the_answer_is_none() {
    let server = server_with(FORMS, PoolSettings { route_calls: 1, ..shared_settings(1, 8) });
    let first = server.spawn_policy("/p/forms/gate", limits());
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let no_wait = RouteLimits { wait: Duration::ZERO, ..limits() };
    assert_eq!(server.policy_with("/p/forms/any", no_wait), FrameAncestors::None);
    let failures = server.failures();
    assert_eq!(failures.len(), 1, "{:?}", server.events.all());
    assert!(failures[0].message.contains("server_busy") && names_the_pattern(&failures[0]), "{:?}", failures[0]);
    server.pool.open_for_tests("frame-gate");
    assert_eq!(server.finish(first), FrameAncestors::Any);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(server.policy_with("/p/forms/any", no_wait), FrameAncestors::Any, "the twin: a free place runs the function");
}

/// The context and its params are frozen: a write in the function (a strict module) throws, which fails closed.
#[test]
fn a_write_to_the_context_throws_and_gives_none() {
    let server = server(FORMS);
    for (count, token) in ["write-ctx", "write-params", "write-request"].into_iter().enumerate() {
        assert_eq!(server.policy(&format!("/p/forms/{token}")), FrameAncestors::None, "{token}");
        let failures = server.failures();
        assert_eq!(failures.len(), count + 1, "one warn line for {token}: {:?}", server.events.all());
        assert!(failures[count].message.contains("threw"), "{:?}", failures[count]);
    }
}

#[test]
fn an_answer_over_the_byte_limit_gives_none_and_one_warn() {
    let server = server(FORMS);
    assert_eq!(server.policy("/p/forms/big"), FrameAncestors::None);
    let failures = server.failures();
    assert_eq!(failures.len(), 1, "{:?}", server.events.all());
    let limit = format!("more than {} bytes", ferrobase_js::pages::MAX_FRAME_ANSWER_BYTES);
    assert!(failures[0].message.contains(&limit), "{:?}", failures[0]);
}

/// A match in one generation never runs the frame function of another: the call runs on the generation that matched,
/// and a match that a caller pairs with the new generation fails closed (the entry at its index has another pattern).
#[test]
fn a_swap_between_the_match_and_the_place_never_runs_another_frame_function() {
    let old = "pages.frameAncestors('/p/forms/:token', () => ['https://old.example'])\n";
    let new = "pages.frameAncestors('/p/other/:token', () => 'any')\n";
    let server = server(old);
    let held = server.pool.find_frame("/p/forms/x").expect("a match");
    let mut forged = server.pool.find_frame("/p/forms/x").expect("a match");
    server.pool.swap(ferrobase_js::Bundle::single(notes(), format!("{PRELUDE}{new}"), None, "b2")).unwrap();
    let run = |matched| {
        let pool = server.pool.clone();
        server.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.frame_ancestors(matched, "/p/forms/x", "request-1".to_string(), limits())).await {
                Ok(answer) => answer,
                Err(_) => panic!("the frame call did not answer in {HANG_GUARD:?}"),
            }
        })
    };
    assert_eq!(run(held), origins(&["https://old.example"]), "only the function that matched may run");
    assert!(server.failures().is_empty(), "the old function ran and gave its list: {:?}", server.events.all());
    forged.generation += 1;
    assert_eq!(run(forged), FrameAncestors::None, "the function of the new generation must not run");
    assert_eq!(server.failures().len(), 1, "{:?}", server.events.all());
    assert_eq!(
        server.pool.find_frame("/p/other/x").map(|found| found.entry.pattern.text().to_string()).as_deref(),
        Some("/p/other/:token")
    );
}

#[test]
fn a_path_with_no_pattern_finds_none() {
    let server = server(FORMS);
    assert!(server.pool.find_frame("/p/other").is_none());
    assert!(server.pool.find_frame("/p/forms/a%2Fb").is_none(), "a decoded `/` is not a segment");
    assert!(server.pool.find_frame("/p/forms/x/y").is_none(), "a sub-path does not match");
    assert!(server.pool.find_frame("/p/forms/x").is_some(), "the twin: the pattern matches");
}

/// Ruling C12: the client router compares raw paths, so a literal segment matches only its own bytes. A percent form of
/// a literal is another screen of the client (a sign-in, say), and it keeps `'none'`; a parameter is still decoded.
#[test]
fn a_percent_form_of_a_literal_segment_finds_none() {
    let server = server(FORMS);
    assert!(server.pool.find_frame("/p/%66orms/x").is_none(), "an encoded literal of the second segment");
    assert!(server.pool.find_frame("/%70/forms/x").is_none(), "an encoded literal of the first segment");
    let Some(found) = server.pool.find_frame("/p/forms/%78") else { panic!("a percent form of a parameter matches") };
    assert_eq!(found.params.get("token").map(String::as_str), Some("x"), "the parameter is decoded");
    assert!(server.pool.find_frame("/p/forms/x/").is_some(), "the twin: a trailing `/` is dropped, as before");
}
