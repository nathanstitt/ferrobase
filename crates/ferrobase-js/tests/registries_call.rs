//! The calls of function entries of registries (plan 3c-1, Tasks 3 and 4, security tasks): the order of the outcomes,
//! one failed entry and the others, the context, the places of the class and its wait, the results, the limit, the
//! span and the log lines, and the generation of a call.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer: no limit and no wait ends by real time. A
//! test holds an entry at a gate (`__test.wait`) and opens it; it waits on an answer, a count of the pool or a log line.
//! A limit is tested with a limit of zero and a twin of one hour. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, User, test_id};
use ferrobase_js::mail::{AppMail, AppMailFuture, AppMailLimits, AppMailRequest, AppMailSent};
use ferrobase_js::registries::test_registries;
use ferrobase_js::{Bundle, CallError, Class, EntryOutcome, Pool, PoolSettings, RegistryError, TimeoutOf, TopCall, TopTarget, ValueFault};
use serde_json::{Value, json};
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

const PRELUDE: &str = "import { registries, jobs, db } from 'ferrobase:server'\njobs.define('noop', () => 'ok')\n";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn settings() -> PoolSettings {
    PoolSettings { registries: test_registries::catalogue().unwrap(), route_calls: 8, registry_calls: 4, ..shared_settings(1, 16) }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, settings())
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    server_from(bundle(&format!("{PRELUDE}{code}")), settings)
}

/// A map of the bundle that maps its first 3 lines to the same lines of `server/load.ts`.
const LINE_MAP: &str = r#"{"version":3,"sources":["server/load.ts"],"names":[],"mappings":"AAAA;AACA;AACA"}"#;

fn server_from(bundle: Bundle, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, pool, runtime, events }
}

impl Server {
    /// `call_registry` of `test.greeters`, to its answer.
    fn greet(&self, input: Value, caller: Option<&User>) -> Vec<EntryOutcome> {
        let call = self.pool.call_registry("test.greeters", &input, caller);
        let answers = self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
        answers.into_iter().map(|answer| answer.outcome).collect()
    }

    /// `call_registry` of `test.greeters` on a task of the runtime.
    fn spawn_greet(&self, input: Value) -> tokio::task::JoinHandle<Vec<EntryOutcome>> {
        let pool = self.pool.clone();
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let answers = pool.call_registry("test.greeters", &input, None).await.unwrap();
            answers.into_iter().map(|answer| answer.outcome).collect()
        })
    }

    fn join(&self, task: tokio::task::JoinHandle<Vec<EntryOutcome>>) -> Vec<EntryOutcome> {
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, task).await.expect("an answer").unwrap() })
    }
}

fn answered(greeting: &str) -> EntryOutcome {
    EntryOutcome::Answered(json!({ "greeting": greeting }))
}

/// A mail service that is a consumer of `test.greeters`: its send calls the registry while the job of `mail.send` holds
/// its place.
struct ConsumerMail(Weak<Pool>);

impl AppMail for ConsumerMail {
    fn send(&self, _request: AppMailRequest) -> AppMailFuture {
        let pool = self.0.upgrade();
        Box::pin(async move {
            let answers = pool.unwrap().call_registry("test.greeters", &json!({}), None).await.unwrap();
            let recipients = u32::try_from(answers.len()).unwrap();
            Ok(AppMailSent { transport: "smtp", code: Some(250), recipients, refused: Vec::new() })
        })
    }

    fn limits(&self) -> AppMailLimits {
        AppMailLimits {
            max_recipients: 1,
            max_attachments: 0,
            max_attachment_bytes: 0,
            max_message_bytes: 2000,
            sends_per_minute: 9,
            package_sends_per_minute: 9,
        }
    }
}

/// Task 13 (review, I2): a consumer whose call holds a place is not behind a waiter. A raised job (2 places of a thread
/// of 2) waits for the job that holds one place. That job then calls a registry: its entry gets the free place, and the
/// job ends. Without this, the entry waits for the raised job, and the raised job waits for the entry.
#[test]
fn the_registry_entry_of_a_consumer_with_a_place_passes_a_waiting_raised_job() {
    let server = server_with(
        "import { mail } from 'ferrobase:server'
jobs.define('consume', async () => {
    await __test.wait('t13c')
    return (await mail.send({ to: 'a@b.example', subject: 's', text: 't' })).recipients
})
registries.provide('test.greeters', async () => { await __test.wait('t13e'); return { greeting: 'x' } })",
        PoolSettings { registries: test_registries::catalogue().unwrap(), registry_calls: 1, ..shared_settings(1, 2) },
    );
    server.pool.attach_mail(Arc::new(ConsumerMail(Arc::downgrade(&server.pool))));
    let pool = server.pool.clone();
    let consumer = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("consume", "null").await });
    server.pool.wait_for_requests_for_tests("wait:t13c", 1);
    let _in = server.runtime.enter();
    let mut raised = pin!(server.pool.place_with_memory_for_tests(Class::Job, 2 * support::CALL_MEMORY));
    assert!(raised.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending(), "the consumer holds a place");
    server.pool.open_for_tests("t13c");
    wait_for(&server.pool, |counts| counts.shared_calls == 2 || counts.waiting_calls == 2);
    let counts = server.pool.counts();
    assert_eq!((counts.shared_calls, counts.waiting_calls), (2, 1), "the entry gets the free place of the consumer's thread");
    server.pool.open_for_tests("t13e");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, consumer).await.expect("an answer").unwrap() });
    assert_eq!(answer, Ok("1".to_string()));
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert!(matches!(raised.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(Some(_))), "then the raised job");
}

/// Task 13 (re-review, I3): the pass of a consumer is for its own thread only. A raised `after` run (2 places) reserves
/// thread A, which holds an earlier job. A consumer on thread B calls a registry: its entry takes the free place of B,
/// not the free place of A, so the run starts when the earlier job of A ends. Else the entries of route calls that do
/// not stop fill A again and again, and the run never starts.
#[test]
fn the_registry_entry_of_a_consumer_takes_no_place_of_a_thread_that_a_raised_run_reserves() {
    let server = server_with(
        "import { mail } from 'ferrobase:server'
jobs.define('consume', async () => {
    await __test.wait('t13c')
    return (await mail.send({ to: 'a@b.example', subject: 's', text: 't' })).recipients
})
registries.provide('test.greeters', async () => { await __test.wait('t13e'); return { greeting: 'x' } })",
        PoolSettings { registries: test_registries::catalogue().unwrap(), registry_calls: 2, ..shared_settings(2, 2) },
    );
    server.pool.attach_mail(Arc::new(ConsumerMail(Arc::downgrade(&server.pool))));
    let earlier = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let pool = server.pool.clone();
    let consumer = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("consume", "null").await });
    server.pool.wait_for_requests_for_tests("wait:t13c", 1);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 1], "the earlier job on thread A, the consumer on thread B");
    let _in = server.runtime.enter();
    let mut raised = pin!(server.pool.place_with_memory_for_tests(Class::After, 2 * support::CALL_MEMORY));
    assert!(raised.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending(), "no thread has 2 free places");
    server.pool.open_for_tests("t13c");
    wait_for(&server.pool, |counts| counts.shared_calls == 3);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2], "the entry takes the free place of the consumer's thread");
    drop(earlier);
    let Poll::Ready(Some(place)) = raised.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
        panic!("the raised run did not start when the earlier job of its thread ended")
    };
    server.pool.open_for_tests("t13e");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, consumer).await.expect("an answer").unwrap() });
    assert_eq!(answer, Ok("1".to_string()));
    drop(place);
}

/// The job `consume`, which calls `test.greeters` through `mail.send` while it holds its place, on 2 threads of 2 places.
fn two_thread_consumer() -> Server {
    let server = server_with(
        "import { mail } from 'ferrobase:server'
jobs.define('consume', async () => {
    await __test.wait('t13c')
    return (await mail.send({ to: 'a@b.example', subject: 's', text: 't' })).recipients
})
registries.provide('test.greeters', async () => { await __test.wait('t13e'); return { greeting: 'x' } })",
        PoolSettings { registries: test_registries::catalogue().unwrap(), route_calls: 2, registry_calls: 2, ..shared_settings(2, 2) },
    );
    server.pool.attach_mail(Arc::new(ConsumerMail(Arc::downgrade(&server.pool))));
    server
}

fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Task 13 (re-review 2, I4): a raised run keeps the thread that it reserved. A call on that thread adds a registry entry
/// there, so that the other thread then has fewer places taken. The run does not move: the other thread takes a later
/// call, and the run starts on its thread when the calls there end. A run that moves can get, each time, a thread that
/// took later calls, with no end.
#[test]
fn a_raised_run_does_not_move_from_the_thread_that_it_reserved() {
    let server = two_thread_consumer();
    let pool = server.pool.clone();
    let consumer = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("consume", "null").await });
    server.pool.wait_for_requests_for_tests("wait:t13c", 1);
    let second = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let spare = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let _third = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    drop(spare);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2], "the consumer on thread A, two jobs on thread B");
    let _in = server.runtime.enter();
    let mut raised = pin!(server.pool.place_with_memory_for_tests(Class::After, 2 * support::CALL_MEMORY));
    assert!(poll_once(raised.as_mut()).is_pending(), "no thread has 2 free places");
    server.pool.open_for_tests("t13c");
    wait_for(&server.pool, |counts| counts.shared_calls == 4);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [2, 2], "the entry is on the thread of its consumer");
    drop(second);
    let mut later = pin!(server.pool.place(Class::Job));
    let Poll::Ready(Some(_later)) = poll_once(later.as_mut()) else { panic!("the run moved: thread B takes no later call") };
    server.pool.open_for_tests("t13e");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, consumer).await.expect("an answer").unwrap() });
    assert_eq!(answer, Ok("1".to_string()));
    wait_for(&server.pool, |counts| counts.shared_calls == 2);
    let Poll::Ready(Some(_place)) = poll_once(raised.as_mut()) else { panic!("the raised run did not start on its thread") };
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2]);
}

/// Task 13 (re-review 2, N3): with the thread of the consumer full, its entry waits. It does not take the free place of
/// the thread that a raised run reserved; it takes the next free place of its own thread.
#[test]
fn the_registry_entry_of_a_consumer_on_a_full_thread_waits_beside_a_reserved_free_place() {
    let server = two_thread_consumer();
    let first = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let pool = server.pool.clone();
    let consumer = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("consume", "null").await });
    server.pool.wait_for_requests_for_tests("wait:t13c", 1);
    let spare = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let beside = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    drop(spare);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2], "thread B is full, thread A has a free place");
    let _in = server.runtime.enter();
    let mut raised = pin!(server.pool.place_with_memory_for_tests(Class::After, 2 * support::CALL_MEMORY));
    assert!(poll_once(raised.as_mut()).is_pending());
    server.pool.open_for_tests("t13c");
    wait_for(&server.pool, |counts| counts.shared_calls == 4 || counts.waiting_calls == 2);
    let counts = server.pool.counts();
    assert_eq!((counts.shared_calls, counts.waiting_calls), (3, 2), "the entry waits");
    drop(beside);
    wait_for(&server.pool, |counts| counts.waiting_calls == 1);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2], "the entry took the free place of thread B");
    drop(first);
    assert!(matches!(poll_once(raised.as_mut()), Poll::Ready(Some(_))), "the raised run takes thread A");
    server.pool.open_for_tests("t13e");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, consumer).await.expect("an answer").unwrap() });
    assert_eq!(answer, Ok("1".to_string()));
}

/// P1 (spec 6.6, test 2).
#[test]
fn the_consumer_gets_one_outcome_for_each_entry_in_registration_order_and_a_throw_fails_one_entry_only() {
    let server = server(
        "registries.provide('test.greeters', () => { throw new Error('the first entry fails') })
registries.provide('test.labels', ['between'])
registries.provide('test.greeters', async (input) => ({ greeting: 'hello ' + input.name }))
registries.provide('test.greeters', (input, ctx) => ({ greeting: 'entry ' + ctx.entry + ' of ' + ctx.registry }))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    match &outcomes[0] {
        EntryOutcome::Failed(CallError::Thrown { message, .. }) => assert!(message.contains("the first entry fails"), "{message}"),
        other => panic!("the first entry must fail; it is {other:?}"),
    }
    assert_eq!(outcomes[1..], [answered("hello ann"), answered("entry 2 of test.greeters")]);
    assert_eq!(outcomes[0].code(), Some("registry_entry_failed"));
    assert_eq!(outcomes[1].code(), None);
    // No entry found no place and no result was invalid, so the log holds neither line.
    assert!(server.events.named("registry_busy").is_empty());
    assert!(server.events.named("registry_result_invalid").is_empty());
    // The twins: the same lines appear when an entry has no place and when a result is invalid.
    let invalid = server_with("registries.provide('test.greeters', () => ({ greet: 'x' }))", settings());
    assert_eq!(invalid.greet(json!({ "name": "ann" }), None).len(), 1);
    assert_eq!(invalid.events.named("registry_result_invalid").len(), 1);
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: 'x' } })";
    let busy = server_with(gated, PoolSettings { registry_calls: 1, registry_wait: Duration::ZERO, ..settings() });
    let held = busy.spawn_greet(json!({ "gate": "p1" }));
    wait_for(&busy.pool, |counts| counts.shared_calls == 1);
    assert_eq!(busy.greet(json!({ "gate": "p1b" }), None), [EntryOutcome::Busy]);
    assert_eq!(busy.events.named("registry_busy").len(), 1);
    busy.pool.open_for_tests("p1");
    assert_eq!(busy.join(held), [answered("x")]);
    // A registry with no entry gives an empty list; a consumer fault is an error (ruling 14).
    let empty = server_with("registries.provide('test.labels', ['a'])", settings());
    assert_eq!(empty.greet(json!({ "name": "ann" }), None), Vec::<EntryOutcome>::new());
    let wrong = empty.runtime.block_on(empty.pool.call_registry("test.labels", &json!({}), None));
    assert_eq!(wrong.unwrap_err(), RegistryError::Form("test.labels".to_string()));
    let unknown = empty.runtime.block_on(empty.pool.call_registry("test.nothing", &json!({}), None));
    assert_eq!(unknown.unwrap_err(), RegistryError::Unknown("test.nothing".to_string()));
}

/// P4 (ruling 11): `db` has full authority, `as` has the rules of the caller, and the caller is `ctx.user`.
#[test]
fn the_context_has_db_with_full_authority_and_as_with_the_rules_of_the_caller() {
    let server = server(
        "registries.provide('test.greeters', async (input, ctx) => {
    await ctx.db.create('notes/notes', { title: 'of bob', owner: input.owner })
    const all = (await ctx.db.find('notes/notes')).length
    const mine = ctx.as === null ? 'none' : (await ctx.as.find('notes/notes')).length
    const user = ctx.user === null ? 'nobody' : ctx.user.id + '/' + ctx.user.role
    return { greeting: user + ' all:' + all + ' mine:' + mine }
})",
    );
    let input = json!({ "name": "x", "owner": test_id("bob") });
    let alice = alice();
    assert_eq!(server.greet(input.clone(), Some(&alice)), [answered(&format!("{}/member all:1 mine:0", test_id("alice")))]);
    assert_eq!(server.greet(input, None), [answered("nobody all:2 mine:none")]);
}

/// `ctx.as.read` of a function entry (plan user-sql-read): a read with SQL as the caller, with the read rule of the
/// caller. The twin: `ctx.db` (full authority) sees both notes.
#[test]
fn ctx_as_reads_with_sql_as_the_caller() {
    let server = server(
        "registries.provide('test.greeters', async (input, ctx) => {
    await ctx.db.create('notes/notes', { title: 'mine', owner: ctx.user.id })
    await ctx.db.create('notes/notes', { title: 'theirs', owner: input.owner })
    const own = await ctx.as.read(async (read) => read.all(read.sql`SELECT title FROM ${read.table('notes/notes')} ORDER BY title`))
    return { greeting: own.map((row) => row.title).join(',') + ' all:' + (await ctx.db.find('notes/notes')).length }
})",
    );
    let input = json!({ "name": "x", "owner": test_id("bob") });
    assert_eq!(server.greet(input, Some(&alice())), [answered("mine all:2")]);
}

/// P2 (spec 6.6, test 5).
#[test]
fn with_the_places_of_the_class_held_the_next_entry_waits_and_with_a_wait_of_zero_it_is_busy() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    // The held timer is the wait with no bound: the second call waits until the gate opens.
    let server = server_with(gated, PoolSettings { registry_calls: 1, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p2a" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let second = server.spawn_greet(json!({ "gate": "p2b" }));
    wait_for(&server.pool, |counts| counts.waiting_calls == 1);
    server.pool.open_for_tests("p2a");
    server.pool.open_for_tests("p2b");
    assert_eq!(server.join(first), [answered("p2a")]);
    assert_eq!(server.join(second), [answered("p2b")]);
    // A wait of zero: the entry finds no place and is busy; the place is free again after the gate opens.
    let server = server_with(gated, PoolSettings { registry_calls: 1, registry_wait: Duration::ZERO, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p2c" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    assert_eq!(server.greet(json!({ "gate": "p2d" }), None), [EntryOutcome::Busy]);
    assert_eq!(EntryOutcome::Busy.code(), Some("server_busy"));
    server.pool.open_for_tests("p2c");
    assert_eq!(server.join(first), [answered("p2c")]);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    server.pool.open_for_tests("p2e");
    assert_eq!(server.greet(json!({ "gate": "p2e" }), None), [answered("p2e")]);
}

/// P3 (ruling 5): route calls and registry calls together hold at most `route_calls` places; `after` runs keep theirs.
#[test]
fn registry_calls_and_route_calls_share_one_half_and_after_runs_keep_the_other() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    let server = server_with(gated, PoolSettings { route_calls: 2, registry_calls: 2, after_calls: 2, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p3a" }));
    let second = server.spawn_greet(json!({ "gate": "p3b" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 2);
    let pool = server.pool.clone();
    let (route, after) = server.runtime.block_on(async move {
        let route = tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten();
        let after = tokio::time::timeout(HANG_GUARD, pool.place(Class::After)).await.ok().flatten();
        (route.is_some(), after.is_some())
    });
    assert!(!route, "a route call must find no place while registry calls hold the half");
    assert!(after, "an after run must find a place");
    server.pool.open_for_tests("p3a");
    server.pool.open_for_tests("p3b");
    assert_eq!(server.join(first), [answered("p3a")]);
    assert_eq!(server.join(second), [answered("p3b")]);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    // The twin: with the half free, a route call finds a place.
    let pool = server.pool.clone();
    let route = server.runtime.block_on(async move { tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten() });
    assert!(route.is_some());
}

/// P5: the default cap is a quarter of the places, at least 1.
#[test]
fn the_default_registry_calls_are_a_quarter_of_the_places() {
    let settings = PoolSettings { shared_threads: 2, ..shared_settings(2, 8) };
    assert_eq!(settings.quarter_of_the_places(), 4);
    assert_eq!(PoolSettings { shared_threads: 1, ..shared_settings(1, 2) }.quarter_of_the_places(), 1);
    assert_eq!(PoolSettings::default().registry_wait, Duration::from_secs(5));
}

/// E1 (spec 6.6, test 2, the log): a failed entry writes one error line with the stack of its throw, mapped through the
/// source map of the bundle.
#[test]
fn a_failed_entry_writes_registry_entry_failed_with_its_mapped_stack() {
    let code = format!(
        "{PRELUDE}registries.provide('test.greeters', function greetBadly() {{ throw new Error('the first entry fails') }})
registries.provide('test.greeters', () => ({{ greeting: 'still here' }}))"
    );
    let server = server_from(
        Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), code, Some(LINE_MAP.to_string()), "t4"),
        settings(),
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes[1], answered("still here"));
    let EntryOutcome::Failed(CallError::Thrown { stack, .. }) = &outcomes[0] else { panic!("{outcomes:?}") };
    assert!(stack.contains("greetBadly"), "{stack}");
    assert!(stack.contains("server/load.ts:3:"), "the stack is not mapped: {stack}");
    let captured = server.events.captured();
    let failed = captured.events_named("registry_entry_failed");
    assert_eq!(failed.len(), 1, "{:?}", captured.events);
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert_eq!(failed[0].field("registry"), Some("test.greeters"));
    assert_eq!(failed[0].field("entry"), Some("0"));
    assert_eq!(failed[0].field("stack"), Some(stack.as_str()));
    assert!(failed[0].field("detail").is_some_and(|detail| detail.contains("the first entry fails")));
    // The twin: the good entry writes no line of a registry.
    assert_eq!(captured.events.iter().filter(|event| event.message.starts_with("registry_")).count(), 1);
}

/// E2 (spec 6.6, test 3; Review Focus 2): a result of the wrong shape, an accessor, a function or a text over 1 MiB is
/// an invalid entry with one warn line and a span that says so; a change of a prototype has no effect on the copy.
#[test]
fn a_result_of_the_wrong_shape_is_registry_result_invalid() {
    let server = server(
        "Object.prototype.toJSON = () => ({ greeting: 'forged' })
Array.prototype.toJSON = () => ['forged']
registries.provide('test.greeters', () => ({ greet: 'x' }))
registries.provide('test.greeters', () => ({ get greeting() { return 'from a getter' } }))
registries.provide('test.greeters', () => () => 1)
registries.provide('test.greeters', () => ({ greeting: 'x'.repeat(1100000) }))
registries.provide('test.greeters', () => undefined)
registries.provide('test.greeters', () => ({ greeting: 'real' }))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(
        outcomes,
        [
            EntryOutcome::Invalid(ValueFault::new("$.greet", "is not a member of a greeting")),
            EntryOutcome::Invalid(ValueFault::new("$.greeting", "is an accessor")),
            EntryOutcome::Invalid(ValueFault::new("$", "is a function")),
            EntryOutcome::Invalid(ValueFault::new("$", "is longer than 1048576 bytes of JSON")),
            EntryOutcome::Invalid(ValueFault::new("$", "is not an object")),
            answered("real"),
        ]
    );
    let captured = server.events.captured();
    let invalid = captured.events_named("registry_result_invalid");
    assert_eq!(invalid.len(), 5, "{:?}", captured.events);
    assert_eq!(invalid[0].level, tracing::Level::WARN);
    assert_eq!(invalid[0].field("path"), Some("$.greet"));
    assert_eq!(invalid[1].field("entry"), Some("1"));
    let spans = captured.spans_named("ferrobase.registry");
    assert_eq!(spans.len(), 6);
    for span in &spans[..5] {
        assert_eq!(span.fields.get("outcome").map(String::as_str), Some("invalid"), "{span:?}");
        assert_eq!(span.fields.get("reason").map(String::as_str), Some("registry_result_invalid"), "{span:?}");
    }
    assert_eq!(spans[5].fields.get("outcome").map(String::as_str), Some("ok"));
}

/// The fault of a result that the JS half finds keeps its path short (the path can hold a key of app code), as the fault
/// of a load does; the log line is short too. The twin: a short path stays whole.
#[test]
fn the_path_of_a_fault_in_a_result_is_cut() {
    let server = server(
        "const accessor = (key) => { const result = {}; Object.defineProperty(result, key, { get() { return 1 }, enumerable: true }); return result }
registries.provide('test.greeters', () => accessor('k'.repeat(5000)))
registries.provide('test.greeters', () => accessor('short'))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    let EntryOutcome::Invalid(long) = &outcomes[0] else { panic!("{outcomes:?}") };
    assert_eq!(long.why, "is an accessor");
    assert!(long.path.starts_with("$.kkk"), "{}", long.path);
    assert!(long.path.len() <= 256, "{}", long.path.len());
    assert_eq!(outcomes[1], EntryOutcome::Invalid(ValueFault::new("$.short", "is an accessor")));
    let captured = server.events.captured();
    let invalid = captured.events_named("registry_result_invalid");
    assert_eq!(invalid.len(), 2);
    assert!(invalid[0].field("path").is_some_and(|path| path.len() <= 512));
}

/// E3 (spec 6.6, test 4): an entry that loops is cut at the limit of its registry (zero); the thread serves the next call;
/// the twin of one hour ends clean.
#[test]
fn an_entry_that_loops_is_cut_at_its_limit_and_the_twin_of_one_hour_ends_clean() {
    let server = server("registries.provide('test.greeters', (input) => { if (input.loop) { for (;;) {} } return { greeting: 'done' } })");
    server.pool.set_registry_limit_for_tests("test.greeters", Duration::ZERO);
    assert_eq!(server.greet(json!({ "loop": true }), None), [EntryOutcome::Failed(CallError::Timeout(TimeoutOf::Call))]);
    let job = server
        .runtime
        .block_on(async { tokio::time::timeout(HANG_GUARD, server.pool.run_for_tests("noop", "null")).await.expect("an answer") });
    assert_eq!(job.unwrap(), "\"ok\"", "the thread serves the next call");
    let twin = server_with(
        "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: 'done' } })",
        settings(),
    );
    twin.pool.set_registry_limit_for_tests("test.greeters", Duration::from_secs(3600));
    let held = twin.spawn_greet(json!({ "gate": "e3" }));
    wait_for(&twin.pool, |counts| counts.shared_calls == 1);
    twin.pool.open_for_tests("e3");
    assert_eq!(twin.join(held), [answered("done")]);
}

/// E4: the span of an entry.
#[test]
fn each_entry_has_a_span_ferrobase_registry() {
    let server = server(
        "registries.provide('test.greeters', () => ({ greeting: 'hi' }))\nregistries.provide('test.greeters', () => { throw new Error('no') })",
    );
    let alice = alice();
    server.greet(json!({ "name": "ann" }), Some(&alice));
    let captured = server.events.captured();
    let spans = captured.spans_named("ferrobase.registry");
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].level, tracing::Level::DEBUG);
    assert_eq!(spans[0].fields.get("registry").map(String::as_str), Some("test.greeters"));
    assert_eq!(spans[0].fields.get("entry").map(String::as_str), Some("0"));
    assert_eq!(spans[0].fields.get("outcome").map(String::as_str), Some("ok"));
    assert_eq!(spans[0].fields.get("user.id").map(String::as_str), Some(test_id("alice").as_str()));
    assert_eq!(spans[1].fields.get("outcome").map(String::as_str), Some("error"));
}

/// E5: an entry with no place writes one warn line `registry_busy`.
#[test]
fn a_busy_entry_writes_registry_busy() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    let server = server_with(gated, PoolSettings { registry_calls: 1, registry_wait: Duration::ZERO, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "e5" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    assert_eq!(server.greet(json!({ "gate": "e5b" }), None), [EntryOutcome::Busy]);
    server.pool.open_for_tests("e5");
    assert_eq!(server.join(first), [answered("e5")]);
    let captured = server.events.captured();
    let busy = captured.events_named("registry_busy");
    assert_eq!(busy.len(), 1, "{:?}", captured.events);
    assert_eq!(busy[0].level, tracing::Level::WARN);
    // The entry that found no place has a span too, which ends busy, with the time of its wait.
    let spans = captured.spans_named("ferrobase.registry");
    assert_eq!(spans.len(), 2, "{spans:?}");
    assert_eq!(spans[0].fields.get("outcome").map(String::as_str), Some("ok"));
    assert_eq!(spans[1].fields.get("outcome").map(String::as_str), Some("busy"), "{:?}", spans[1]);
    assert_eq!(spans[1].fields.get("reason").map(String::as_str), Some("server_busy"));
    assert!(spans[1].fields.contains_key("duration_us"), "{:?}", spans[1]);
}

/// A call that runs on the same thread when another call is cut by its limit still answers.
#[test]
fn a_call_in_flight_survives_the_cut_of_another_call_on_its_thread() {
    let server = server(
        "registries.provide('test.greeters', async (input) => {
    if (input.loop) { for (;;) {} }
    await __test.wait(input.gate)
    return { greeting: 'held' }
})",
    );
    server.pool.set_registry_limit_for_tests("test.greeters", Duration::from_secs(3600));
    let held = server.spawn_greet(json!({ "gate": "e7" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    server.pool.set_registry_limit_for_tests("test.greeters", Duration::ZERO);
    assert_eq!(server.greet(json!({ "loop": true }), None), [EntryOutcome::Failed(CallError::Timeout(TimeoutOf::Call))]);
    server.pool.open_for_tests("e7");
    assert_eq!(server.join(held), [answered("held")]);
}

/// The path of a fault is a raw text in the log field: the text formatter escapes it one time, so a line feed of a key
/// is not escaped twice. The twin: a key with no control character stays as it is.
#[test]
fn the_path_in_the_log_is_cut_only_and_not_escaped_before_the_formatter() {
    let server = server(
        "const accessor = (key) => { const result = {}; Object.defineProperty(result, key, { get() { return 1 }, enumerable: true }); return result }
registries.provide('test.greeters', () => accessor('a\\nb'))
registries.provide('test.greeters', () => accessor('plain'))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes[0], EntryOutcome::Invalid(ValueFault::new("$.a\nb", "is an accessor")));
    let captured = server.events.captured();
    let invalid = captured.events_named("registry_result_invalid");
    assert_eq!(invalid.len(), 2);
    assert_eq!(invalid[0].field("path"), Some("$.a\nb"));
    assert_eq!(invalid[1].field("path"), Some("$.plain"));
}

/// E6 (Review Focus 1; ruling 7): a call keeps the generation of its start; the next call runs the new code.
#[test]
fn a_swap_during_a_call_does_not_move_the_call_to_the_new_table() {
    let server = server(
        "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: 'old a' } })
registries.provide('test.greeters', () => ({ greeting: 'old b' }))",
    );
    let held = server.spawn_greet(json!({ "gate": "e6" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let new = format!("{PRELUDE}registries.provide('test.greeters', () => ({{ greeting: 'new' }}))\n");
    server.pool.swap(bundle(&new)).unwrap();
    server.pool.open_for_tests("e6");
    assert_eq!(server.join(held), [answered("old a"), answered("old b")]);
    assert_eq!(server.greet(json!({ "name": "x" }), None), [answered("new")]);
}

/// P3, the other half (ruling 5): route calls that hold the half leave no place to a registry entry, which is busy; the
/// twin: with the places free, the entry answers.
#[test]
fn route_calls_that_hold_the_half_leave_no_place_to_a_registry_entry() {
    let server = server_with(
        "registries.provide('test.greeters', () => ({ greeting: 'ok' }))",
        PoolSettings { route_calls: 2, registry_calls: 2, registry_wait: Duration::ZERO, ..settings() },
    );
    let pool = server.pool.clone();
    let held = server.runtime.block_on(async move {
        let first = pool.place(Class::Route).await;
        let second = pool.place(Class::Route).await;
        (first, second)
    });
    assert!(held.0.is_some() && held.1.is_some(), "the route calls must get their places");
    assert_eq!(server.greet(json!({ "name": "ann" }), None), [EntryOutcome::Busy]);
    assert_eq!(server.events.named("registry_busy").len(), 1);
    drop(held);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(server.greet(json!({ "name": "ann" }), None), [answered("ok")]);
}

/// The fail-closed arm of a registry call: a place whose table has no function entry at the target runs no function. The
/// twin: the function entry at its own index runs.
#[test]
fn a_registry_call_whose_target_is_not_a_function_entry_of_the_table_fails_closed() {
    let server = server("registries.provide('test.labels', ['a'])\nregistries.provide('test.greeters', () => ({ greeting: 'ok' }))");
    let run = |index: usize| {
        let pool = server.pool.clone();
        server.runtime.block_on(async move {
            let place = tokio::time::timeout(HANG_GUARD, pool.place(Class::Registry)).await.expect("a place").expect("a place");
            let origin = ferrobase_data::Origin::new(String::new(), None);
            let call = TopCall {
                target: TopTarget::Registry { name: "test.greeters".to_string(), index },
                input: json!({ "input": { "name": "x" }, "registry": "test.greeters", "entry": 0, "user": null }).to_string(),
                origin,
                limit: Duration::from_secs(3600),
                wall_limit: ferrobase_js::call_backstop(Duration::from_secs(3600)),
                job: None,
                route: None,
                seq: None,
                listener: None,
            };
            place.run(call).await
        })
    };
    // The index 0 is the job of the prelude, 1 the data entry, 2 the function entry.
    assert_eq!(run(2).unwrap(), "{\"value\":{\"greeting\":\"ok\"}}");
    for index in [0, 1, 99] {
        let error = run(index).unwrap_err();
        assert_eq!(error, CallError::UnknownRegistryEntry { registry: "test.greeters".to_string(), index }, "index {index}");
        assert_eq!(error.reason(), Some("unknown_registry_entry"));
    }
}
