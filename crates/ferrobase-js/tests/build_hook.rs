//! `hooks.build` (G67) in the table of a load, and its done-mark request: a package has one build hook, and only the
//! call of a build hook can write its mark.
//!
//! Test rules: no sleep, no bound on elapsed time. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{Database, Durability, HookLimits, Options, PackageName, Schema};
use ferrobase_js::{LoadError, Pool, PoolSettings, Registrations, RuntimeSettings, RuntimeThread};
use support::{HANG_GUARD, TestTimer, bundle, seen};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

#[test]
fn a_second_hooks_build_in_one_package_is_a_load_error() {
    let bundle = bundle("import { hooks } from 'ferrobase:server'\nhooks.build(() => {})\nhooks.build(() => {})\n");
    let (_runtime, raw) = RuntimeThread::start(&bundle, &RuntimeSettings::default()).unwrap();
    match Registrations::check(raw, &schema(), &bundle.access) {
        Err(LoadError::Registration { code, message, position }) => {
            assert_eq!(code, "build_twice", "{message}");
            assert!(message.contains("calls hooks.build twice"), "{message}");
            assert!(position.starts_with("server/notes.js:3:"), "the second call: {position}");
        }
        other => panic!("a second hooks.build must be refused: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_done_from_another_call_kind_is_refused() {
    let code = r#"
        import { db, jobs } from 'ferrobase:server'
        const done = JSON.stringify({ op: 'build.done', name: 'build.done', view: 'tx', as: null })
        const global = JSON.stringify({ op: 'build.done', name: 'build.done', view: 'ctx', as: null })
        jobs.define('raw', async () => {
            const outside = JSON.parse(await __test.request(global)).error.code
            let inside
            await db.transaction(async () => { inside = JSON.parse(await __test.request(done)).error.code })
            return [outside, inside]
        })
        "#;
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    };
    let pool = Pool::start_with_timer(bundle(code), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());

    let result = tokio::time::timeout(HANG_GUARD, pool.run_for_tests("raw", "{}")).await.unwrap().unwrap();
    assert_eq!(result, r#"["unavailable_here","unavailable_here"]"#);
    let marks: i64 = db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _package_builds", [], |row| row.get(0))).unwrap();
    assert_eq!(marks, 0);
}

/// The transaction of the hook passes its limit while the hook waits, and the hook itself throws nothing: the data
/// layer refuses what comes after the limit, so the row and the mark are both absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_past_the_transaction_limit_leaves_no_row_and_no_mark() {
    let code = r#"
        import { hooks } from 'ferrobase:server'
        hooks.build(async ({ db }) => {
            await db.create('notes/notes', { title: 'late' })
            await __test.wait('hold')
        })
        "#;
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    };
    let pool = Pool::start_with_timer(bundle(code), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    pool.gate_hooks_for_tests("hold");

    let running = pool.clone();
    let run = ferrobase_log::spawn(async move { running.run_build_hooks().await });
    seen(&pool, "wait:hold");
    timer.advance_wall(HookLimits::default().transaction_wall());
    pool.open_for_tests("hold");
    tokio::time::timeout(HANG_GUARD, run).await.unwrap().unwrap();

    let counts: (i64, i64) = db
        .read_for_tests(|conn| {
            let sql = "SELECT (SELECT count(*) FROM notes_notes), (SELECT count(*) FROM _package_builds)";
            conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .unwrap();
    assert_eq!(counts, (0, 0), "(rows, marks)");
}
