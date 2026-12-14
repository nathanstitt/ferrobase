//! The calls of function entries of registries (plan 3c-1, Tasks 3 and 4, security tasks): the order of the outcomes,
//! one failed entry and the others, the context, the places of the class and its wait, the results, the limit, the
//! span and the log lines, and the generation of a call.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer: no limit and no wait ends by real time. A
//! test holds an entry at a gate (`__test.wait`) and opens it; it waits on an answer, a count of the pool or a log line.
//! A limit is tested with a limit of zero and a twin of one hour. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, User, test_id};
use ferrobase_js::registries::test_registries;
// Task 4 adds `TimeoutOf` and `ValueFault` to this line with its tests (an unused import fails clippy).
use ferrobase_js::{CallError, Class, EntryOutcome, Pool, PoolSettings, RegistryError};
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
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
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
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, pool, runtime, events }
}

impl Server {
    /// `call_registry` of `test.greeters`, to its answer.
    fn greet(&self, input: Value, caller: Option<&User>) -> Vec<EntryOutcome> {
        let call = self.pool.call_registry("test.greeters", &input, caller);
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() })
    }

    /// `call_registry` of `test.greeters` on a task of the runtime.
    fn spawn_greet(&self, input: Value) -> tokio::task::JoinHandle<Vec<EntryOutcome>> {
        let pool = self.pool.clone();
        self.runtime.spawn(async move { pool.call_registry("test.greeters", &input, None).await.unwrap() })
    }

    fn join(&self, task: tokio::task::JoinHandle<Vec<EntryOutcome>>) -> Vec<EntryOutcome> {
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, task).await.expect("an answer").unwrap() })
    }
}

fn answered(greeting: &str) -> EntryOutcome {
    EntryOutcome::Answered(json!({ "greeting": greeting }))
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
