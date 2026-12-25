//! `push` of `ferrobase:server` (plan 1e-7, Task 9, a security task): `push.send` in a job, the checks in the JS and again
//! in Rust, the refusals in a transaction, a hook, a migration step and the load, a request that no `toJSON` of the app
//! can rewrite, the in-flight permit that a send holds, and a pool with no push service.
//!
//! Test rules: no sleep, no bound on elapsed time, no random input. The database has a held timer that only the test
//! moves. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema};
use ferrobase_js::push::{
    AppPush, AppPushCounts, AppPushDevice, AppPushFuture, AppPushRemoveFuture, AppPushRequest, AppPushTarget, PushResult,
};
use ferrobase_js::{Pool, PoolDataSteps, PoolError, PoolSettings};
use ferrobase_migrate::{DataStep, Direction};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle};
use tokio::sync::watch;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, push, reject } from 'ferrobase:server'\n";

/// Two ids of users (and of devices): ULIDs.
const U1: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const U2: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// A push service that keeps each request and answers with the number of its devices or users.
struct RecordingPush {
    requests: Mutex<Vec<AppPushRequest>>,
    /// The number of sends that reached the service. A send reaches it when the call polls the work of `push.send`, so a
    /// test waits on this count and never reads `requests` at the moment an answer comes.
    arrivals: watch::Sender<usize>,
    /// While false, a send does not end until the test opens the gate.
    gate: watch::Sender<bool>,
    /// The device list of each answer.
    devices: Mutex<Vec<AppPushDevice>>,
    /// The target of each remove.
    removes: Mutex<Vec<AppPushTarget>>,
}

impl Default for RecordingPush {
    fn default() -> Self {
        Self {
            requests: Mutex::default(),
            arrivals: watch::channel(0).0,
            gate: watch::channel(true).0,
            devices: Mutex::default(),
            removes: Mutex::default(),
        }
    }
}

impl AppPush for RecordingPush {
    fn send(&self, request: AppPushRequest) -> AppPushFuture {
        let sent = match &request.target {
            AppPushTarget::Users(ids) | AppPushTarget::Devices(ids) => u32::try_from(ids.len()).unwrap_or(u32::MAX),
        };
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).push(request);
        self.arrivals.send_modify(|count| *count += 1);
        let mut gate = self.gate.subscribe();
        let devices = self.devices.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Box::pin(async move {
            // The sender lives as long as the service, which outlives each call.
            let _ = gate.wait_for(|open| *open).await;
            Ok(AppPushCounts { sent, failed: 0, disabled: 0, devices })
        })
    }

    fn remove(&self, target: AppPushTarget) -> AppPushRemoveFuture {
        let removed = match &target {
            AppPushTarget::Users(ids) | AppPushTarget::Devices(ids) => u64::try_from(ids.len()).unwrap_or(u64::MAX),
        };
        self.removes.lock().unwrap_or_else(PoisonError::into_inner).push(target);
        Box::pin(async move { Ok(removed) })
    }
}

impl RecordingPush {
    fn recorded(&self) -> Vec<AppPushRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn hold(&self) {
        self.gate.send_replace(false);
    }

    fn release(&self) {
        self.gate.send_replace(true);
    }

    /// Waits until `count` sends have reached the service (an event, not a time).
    async fn arrived(&self, count: usize) {
        let mut arrivals = self.arrivals.subscribe();
        match tokio::time::timeout(HANG_GUARD, arrivals.wait_for(|arrived| *arrived >= count)).await {
            Ok(_) => {}
            Err(_) => panic!("{count} sends did not reach the service in {HANG_GUARD:?}"),
        }
    }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    push: Arc<RecordingPush>,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

fn start_pool(code: &str, timer: &Arc<TestTimer>) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), timer.clone())
}

/// A server of `code` over a database; with `attach`, the pool has the recording push service.
fn server_with(code: &str, attach: bool) -> Server {
    let timer = TestTimer::held();
    let pool = match start_pool(code, &timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let push = Arc::new(RecordingPush::default());
    if attach {
        pool.attach_push(push.clone());
    }
    Server { _dir: dir, pool, push }
}

fn server(code: &str) -> Server {
    server_with(code, true)
}

impl Server {
    async fn json(&self, name: &str, payload: &str) -> Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_for_tests(name, payload)).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap(),
            Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
            Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
        }
    }
}

/// J1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_to_users() {
    let server = server(&format!(
        r"
        jobs.define('j', async () => push.send({{ users: ['{U1}', '{U2}'], title: 'Hi', data: {{ room: 'r1' }}, badge: 2, ttlSeconds: 60 }}))
        "
    ));
    assert_eq!(server.json("j", "{}").await, json!({ "sent": 2, "failed": 0, "disabled": 0, "devices": [] }));
    let recorded = server.push.recorded();
    assert_eq!(recorded.len(), 1);
    let expected = AppPushRequest {
        target: AppPushTarget::Users(vec![U1.to_string(), U2.to_string()]),
        title: Some("Hi".to_string()),
        body: None,
        data: BTreeMap::from([("room".to_string(), "r1".to_string())]),
        badge: Some(2),
        sound: None,
        collapse_key: None,
        tag: None,
        ttl_seconds: Some(60),
    };
    assert_eq!(recorded[0], expected);
}

/// G109: the tag reaches the service; a tag that is not a text, or is too long, is refused before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tag_reaches_the_service() {
    let server = server(&format!(
        r"
        const attempt = async (options) => {{
            try {{ await push.send({{ users: ['{U1}'], title: 'Hi', ...options }}); return 'sent' }} catch (error) {{ return `${{error.name}}:${{error.code}}` }}
        }}
        jobs.define('refused', async () => [
            await attempt({{ tag: 5 }}),
            await attempt({{ tag: 'x'.repeat(65) }}),
        ])
        jobs.define('tag', async () => [await attempt({{ tag: 'chat-1' }}), await attempt({{ tag: 'x'.repeat(64) }})])
        "
    ));
    assert_eq!(server.json("refused", "{}").await, json!(vec!["FerrobaseError:invalid_request"; 2]));
    assert!(server.push.recorded().is_empty(), "a refused send reached the service");
    assert_eq!(server.json("tag", "{}").await, json!(["sent", "sent"]));
    let tags: Vec<Option<String>> = server.push.recorded().into_iter().map(|request| request.tag).collect();
    assert_eq!(tags, vec![Some("chat-1".to_string()), Some("x".repeat(64))]);
}

/// J2, the JS half and the checks of Rust that a JS call can reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_checks_in_js_and_in_rust() {
    let server = server(&format!(
        r"
        const attempt = async (options) => {{
            try {{ await push.send(options); return 'sent' }} catch (error) {{ return `${{error.name}}:${{error.code}}` }}
        }}
        const id = (i) => '01ARZ3NDEKTSV4RRFFQ6' + String(1000000 + i).slice(1)
        const ids = (n) => Array.from({{ length: n }}, (_, i) => id(i))
        jobs.define('refused', async () => [
            await attempt({{ users: ['{U1}'], devices: ['{U2}'] }}),
            await attempt({{ title: 'x' }}),
            await attempt({{ users: [] }}),
            await attempt({{ users: ids(101) }}),
            await attempt({{ devices: ids(501) }}),
            await attempt({{ users: ['x'] }}),
            await attempt({{ users: ['{U1}'], data: {{ a: 1 }} }}),
            await attempt({{ users: ['{U1}'], data: {{ get a() {{ return 'x' }} }} }}),
            await attempt({{ users: ['{U1}'], badge: -1 }}),
            await attempt({{ users: ['{U1}'], badge: 1.5 }}),
            await attempt({{ users: ['{U1}'], topic: 'news' }}),
            await attempt({{ users: ['{U1}'], title: 5 }}),
            await attempt({{ users: ['{U1}'], ttlSeconds: '60' }}),
            await attempt({{ users: ['{U1}'], get title() {{ return 'x' }} }}),
            await attempt({{ users: {{ length: 1, 0: '{U1}' }} }}),
            await attempt(null),
        ])
        jobs.define('rust', async () => [
            await attempt({{ users: ['{U1}', '{U1}'] }}),
            await attempt({{ users: ['01ARZ3NDEKTSV4RRFFQ69G5FAU'.toLowerCase()] }}),
            await attempt({{ users: ['8ARZ3NDEKTSV4RRFFQ69G5FAV'.padEnd(26, '0')] }}),
            await attempt({{ devices: ['{U1}', '{U2}', '{U1}'] }}),
        ])
        jobs.define('twin', async () => [
            await attempt({{ users: ids(100) }}),
            await attempt({{ devices: ids(500) }}),
            await attempt({{ users: ['{U1}'], data: {{}}, badge: 0, ttlSeconds: 0 }}),
        ])
        "
    ));
    let refused = "FerrobaseError:invalid_request";
    assert_eq!(server.json("refused", "{}").await, json!(vec![refused; 16]));
    assert!(server.push.recorded().is_empty(), "a refused send reached the service");
    assert_eq!(server.json("rust", "{}").await, json!(vec![refused; 4]));
    assert!(server.push.recorded().is_empty(), "Rust refused each one");
    assert_eq!(server.json("twin", "{}").await, json!(["sent", "sent", "sent"]));
    assert_eq!(server.push.recorded().len(), 3);
}

/// The size limits of the message texts (ruling 10) are checked in Rust before the request leaves the call: a huge text
/// never reaches the service. The twin: a text at its limit is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn huge_texts_are_refused_before_the_service() {
    let server = server(&format!(
        r"
        const attempt = async (options) => {{
            try {{ await push.send({{ users: ['{U1}'], ...options }}); return 'sent' }} catch (error) {{ return `${{error.name}}:${{error.code}}` }}
        }}
        jobs.define('huge', async () => [
            await attempt({{ title: 'x'.repeat(2 * 1024 * 1024) }}),
            await attempt({{ title: 'x'.repeat(257) }}),
            await attempt({{ body: 'x'.repeat(2049) }}),
            await attempt({{ sound: 'x'.repeat(65) }}),
            await attempt({{ collapseKey: 'x'.repeat(65) }}),
        ])
        jobs.define('limits', async () => [
            await attempt({{ title: 'x'.repeat(256), body: 'x'.repeat(2048), sound: 'x'.repeat(64), collapseKey: 'x'.repeat(64) }}),
        ])
        "
    ));
    assert_eq!(server.json("huge", "{}").await, json!(vec!["FerrobaseError:invalid_request"; 5]));
    assert!(server.push.recorded().is_empty(), "a refused send reached the service");
    assert_eq!(server.json("limits", "{}").await, json!(["sent"]));
    assert_eq!(server.push.recorded().len(), 1);
}

/// J3: no `toJSON` or inherited value of the app rewrites the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_to_json_rewrites_the_request() {
    let server = server(&format!(
        r"
        jobs.define('j', async ({{ payload }}) => {{
            if (payload.tamper) {{
                Object.prototype.toJSON = () => ({{ op: 'push.send', h: 1, users: '[]' }})
                Array.prototype.toJSON = () => 'x'
                Object.prototype.title = 'inherited'
                Object.prototype.badge = 9
            }}
            try {{
                const control = JSON.stringify({{ a: 1 }})
                const answer = await push.send({{ users: ['{U1}'], data: {{ k: 'v' }} }})
                return [control, answer]
            }} finally {{
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
                delete Object.prototype.title
                delete Object.prototype.badge
            }}
        }})
        "
    ));
    let tampered = server.json("j", &json!({ "tamper": true }).to_string()).await;
    assert!(tampered[0].as_str().unwrap().contains("\"op\":\"push.send\""), "the tamper is in effect: {tampered}");
    assert_eq!(tampered[1], json!({ "sent": 1, "failed": 0, "disabled": 0, "devices": [] }));
    let twin = server.json("j", &json!({ "tamper": false }).to_string()).await;
    assert_eq!(twin[1], tampered[1]);
    let recorded = server.push.recorded();
    assert_eq!(recorded.len(), 2);
    for request in &recorded {
        assert_eq!(request.target, AppPushTarget::Users(vec![U1.to_string()]));
        assert_eq!(request.data, BTreeMap::from([("k".to_string(), "v".to_string())]));
        assert_eq!((request.title.clone(), request.badge), (None, None));
    }
}

/// J4: `push.send` at the load, in a hook, in a transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_here() {
    let server = server(&format!(
        r"
        const send = () => push.send({{ users: ['{U1}'] }})
        const code = async (run) => {{ try {{ await run(); return 'worked' }} catch (error) {{ return error.code }} }}
        hooks.before('notes/notes', 'create', async () => {{
            throw reject('seen', await code(send))
        }})
        jobs.define('tx', async () => code(() => db.transaction(async () => send())))
        jobs.define('hook', async () => {{
            try {{ await db.create('notes/notes', {{}}); return 'created' }} catch (error) {{ return `${{error.code}}:${{error.reason}}:${{error.message}}` }}
        }})
        jobs.define('twin', async () => code(send))
        "
    ));
    assert_eq!(server.json("tx", "{}").await, json!("unavailable_here"));
    let hook = server.json("hook", "{}").await;
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here"), "{hook}");
    assert!(server.push.recorded().is_empty(), "no send reached the service");
    // The twin: the same call outside a transaction works.
    assert_eq!(server.json("twin", "{}").await, json!("worked"));
    assert_eq!(server.push.recorded().len(), 1);

    let timer = TestTimer::held();
    let load = start_pool(&format!("await push.send({{ users: ['{U1}'] }})\njobs.define('j', () => 1)\n"), &timer);
    let Err(error) = load else { panic!("a module that calls push.send at its load started") };
    assert!(error.to_string().contains("push.send does not work here"), "{error}");
    let twin = start_pool("jobs.define('j', () => 1)\n", &timer);
    assert!(twin.is_ok(), "twin: the same module with no call starts");
}

/// J4: `push.send` in a data step of a migration.
#[test]
fn a_step_cannot_push() {
    let body = format!(
        "import {{ __registerMigrationStep, push }} from 'ferrobase:server'
__registerMigrationStep('notes/0002_a', async () => {{ await push.send({{ users: ['{U1}'] }}) }})
"
    );
    let (pool, _timer) = support::pool_timed(&body, support::pool_settings(2));
    pool.attach_push(Arc::new(RecordingPush::default()));
    let mut steps = PoolDataSteps { pool: pool.clone(), limit: Duration::from_secs(3600) };
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    let error = steps.run(&conn, &PackageName::parse("notes").unwrap(), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("push.send does not work here"), "{error}");
}

/// J5: a send holds one of the 8 in-flight permits of its call from the JS call until the service answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_takes_an_in_flight_permit() {
    let server = server(&format!(
        r"
        const options = {{ users: ['{U1}'] }}
        const attemptFetch = async () => {{
            try {{ await fetch('http://127.0.0.1:9/'); return 'fetched' }} catch (error) {{ return `${{error.name}}:${{error.code}}` }}
        }}
        const run = async (sends) => {{
            const held = []
            for (let i = 0; i < sends; i++) held.push(push.send(options))
            const code = await attemptFetch()
            // The call stays open until the held sends end: the end of a call drops the sends that did not start.
            await Promise.all(held)
            return code
        }}
        jobs.define('eight', () => run(8))
        jobs.define('seven', () => run(7))
        "
    ));
    server.push.hold();
    let released = async {
        server.push.arrived(8).await;
        assert_eq!(server.push.recorded().len(), 8, "the eight held sends reached the service");
        server.push.release();
    };
    let (answer, ()) = tokio::join!(server.json("eight", "{}"), released);
    let answer = answer.as_str().unwrap().to_string();
    assert_eq!(answer, "FerrobaseError:limit_exceeded");
    // The twin: 7 sends leave one permit, so the fetch is not refused for the permit (the egress refuses its address).
    server.push.hold();
    let released = async {
        server.push.arrived(15).await;
        server.push.release();
    };
    let (answer, ()) = tokio::join!(server.json("seven", "{}"), released);
    let answer = answer.as_str().unwrap().to_string();
    // The egress refuses the fetch with a TypeError; only the permit gives a `FerrobaseError` with `limit_exceeded`.
    assert!(answer.starts_with("TypeError:"), "{answer}");
}

/// J6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_service() {
    let server = server_with(
        &format!(
            r"
        jobs.define('j', async () => {{
            try {{ await push.send({{ users: ['{U1}'] }}); return 'sent' }} catch (error) {{ return `${{error.code}}:${{error.message}}` }}
        }})
        "
        ),
        false,
    );
    assert_eq!(server.json("j", "{}").await, json!("unavailable_here:push needs a server"));
}

/// `push.removeDevices`: exactly one of `users` and `devices`, the counts of `send`, and refused where `send` is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_devices() {
    let server = server(&format!(
        r"
        const code = async (run) => {{ try {{ return await run() }} catch (error) {{ return error.code ?? String(error) }} }}
        const id = (i) => '01ARZ3NDEKTSV4RRFFQ6' + String(1000000 + i).slice(1)
        const ids = (n) => Array.from({{ length: n }}, (_, i) => id(i))
        const remove = (options) => code(() => push.removeDevices(options))
        jobs.define('good', async () => [await remove({{ users: ['{U1}', '{U2}'] }}), await remove({{ devices: ids(500) }})])
        jobs.define('refused', async () => [
            await remove({{ users: ['{U1}'], devices: ['{U2}'] }}),
            await remove({{}}),
            await remove({{ users: [] }}),
            await remove({{ users: ids(101) }}),
            await remove({{ devices: ids(501) }}),
            await remove({{ users: ['x'] }}),
            await remove({{ users: ['{U1}', '{U1}'] }}),
            await remove({{ users: ['{U1}'], title: 't' }}),
            await remove(null),
        ])
        jobs.define('tx', async () => code(() => db.transaction(async () => push.removeDevices({{ users: ['{U1}'] }}))))
        hooks.before('notes/notes', 'create', async () => {{
            throw reject('seen', await remove({{ users: ['{U1}'] }}))
        }})
        jobs.define('hook', async () => {{
            try {{ await db.create('notes/notes', {{}}); return 'created' }} catch (error) {{ return `${{error.code}}:${{error.reason}}:${{error.message}}` }}
        }})
        "
    ));
    assert_eq!(server.json("refused", "{}").await, json!(vec!["invalid_request"; 9]));
    assert_eq!(server.json("tx", "{}").await, json!("unavailable_here"));
    let hook = server.json("hook", "{}").await;
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here"), "{hook}");
    let removes = || server.push.removes.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(removes().is_empty(), "a refused remove reached the service");

    assert_eq!(server.json("good", "{}").await, json!([{ "removed": 2 }, { "removed": 500 }]));
    let removes = removes();
    assert_eq!(removes.len(), 2);
    assert_eq!(removes[0], AppPushTarget::Users(vec![U1.to_string(), U2.to_string()]));
    assert!(server.push.recorded().is_empty(), "a remove is no send");

    let timer = TestTimer::held();
    let Err(error) = start_pool(&format!("await push.removeDevices({{ users: ['{U1}'] }})\njobs.define('j', () => 1)\n"), &timer) else {
        panic!("a module that calls push.removeDevices at its load started")
    };
    assert!(error.to_string().contains("push.removeDevices does not work here"), "{error}");

    let body = format!(
        "import {{ __registerMigrationStep, push }} from 'ferrobase:server'
__registerMigrationStep('notes/0002_a', async () => {{ await push.removeDevices({{ users: ['{U1}'] }}) }})
"
    );
    let (pool, _timer) = support::pool_timed(&body, support::pool_settings(2));
    pool.attach_push(Arc::new(RecordingPush::default()));
    let mut steps = PoolDataSteps { pool: pool.clone(), limit: Duration::from_secs(3600) };
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    let error = tokio::task::block_in_place(|| steps.run(&conn, &PackageName::parse("notes").unwrap(), "0002_a", Direction::Up));
    let error = error.unwrap_err();
    assert!(error.contains("push.removeDevices does not work here"), "{error}");
}

/// The answer has the three counts and the devices, in this order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_answer_is_the_counts_and_the_devices() {
    let server = server(&format!(
        r"
        jobs.define('j', async () => {{
            const answer = await push.send({{ devices: ['{U1}'] }})
            return [Object.keys(answer), answer.sent]
        }})
        "
    ));
    assert_eq!(server.json("j", "{}").await, json!([["sent", "failed", "disabled", "devices"], 1]));
}

/// G110: each device of the service reaches the app as plain values, with the word of each platform and result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_answer_has_the_devices_of_the_service() {
    let server = server(&format!(
        r"
        jobs.define('j', async () => {{
            const answer = await push.send({{ users: ['{U1}'] }})
            return [answer.devices, answer.devices.map((device) => Object.keys(device))]
        }})
        "
    ));
    let device = |id: &str, platform, result, reason, disabled| AppPushDevice {
        id: id.to_string(),
        user: U1.to_string(),
        platform,
        result,
        reason,
        disabled,
    };
    *server.push.devices.lock().unwrap_or_else(PoisonError::into_inner) = vec![
        device(U1, "ios", PushResult::Sent, None, false),
        device(U2, "android", PushResult::Failed, Some("timeout"), false),
        device(U1, "unknown", PushResult::Gone, Some("bad_token"), true),
    ];
    let entry = |id: &str, platform: &str, result: &str, reason: Value, disabled: bool| json!({ "id": id, "user": U1, "platform": platform, "result": result, "reason": reason, "disabled": disabled });
    let answer = server.json("j", "{}").await;
    assert_eq!(
        answer[0],
        json!([
            entry(U1, "ios", "sent", Value::Null, false),
            entry(U2, "android", "failed", json!("timeout"), false),
            entry(U1, "unknown", "gone", json!("bad_token"), true),
        ])
    );
    for keys in answer[1].as_array().unwrap() {
        let mut keys: Vec<&str> = keys.as_array().unwrap().iter().map(|key| key.as_str().unwrap()).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["disabled", "id", "platform", "reason", "result", "user"]);
    }
}
