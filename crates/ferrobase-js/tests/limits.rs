//! The limits of a hook call on a write runtime (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 8.7, 8.9,
//! 9.1 and 16.1; Task 12): time, a promise that nothing resolves, memory, a throw, nested deadlines, the guards of an
//! op, and the reads of a guard.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each limit is a
//! small setting with code that never ends. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrobase_data::{
    Authority, Database, Durability, HookError, HookLimits, HookReply, HookSession, Limit, Op, Options, ServerCode, Value, WriteError,
    test_id,
};
use ferrobase_js::{Lease, Pool, PoolSettings};
use support::{
    HANG_GUARD, MemoryTx, Nest, alice, before_at, before_commit_at, before_create, far, guard_at, note, notes, pool_schema, pool_settings,
    pool_with,
};

/// A lease for the test; a refusal fails it.
fn lease(pool: &Arc<Pool>) -> Lease {
    pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"))
}

/// 30 ms from now: the deadline of a call whose code never ends.
fn soon() -> Instant {
    Instant::now() + Duration::from_millis(30)
}

/// A guard (index 0) that ends at once: the call of the test that shows that the runtime serves calls.
const QUICK_GUARD: &str = "hooks.guard('notes/notes', 'create', () => {})\n";

#[test]
fn a_loop_that_never_ends_times_out_in_each_kind_of_hook() {
    let pool = pool_with(
        &format!(
            "{QUICK_GUARD}hooks.guard('notes/notes', 'update', () => {{ for (;;) {{}} }})
hooks.before('notes/notes', 'create', () => {{ for (;;) {{}} }})
hooks.beforeCommit('notes/notes', () => {{ for (;;) {{}} }})
"
        ),
        pool_settings(1),
    );
    let mut guard = guard_at(1, note("n", "x"));
    guard.operation = Some(ferrobase_data::Operation::Update);
    let calls = [guard, before_at(2, note("n", "x")), before_commit_at(3)];
    for call in calls {
        let kind = call.kind;
        let mut session = lease(&pool);
        assert_eq!(session.call(call, &mut MemoryTx::default(), soon()), Err(HookError::Timeout), "{kind:?}");
    }
    // The runtime thread serves its mailbox in order, so this call ends after each loop stopped. A runtime whose loop
    // never stops makes this call end at its deadline, not with its result.
    let result = lease(&pool).call(guard_at(0, note("n", "x")), &mut MemoryTx::default(), Instant::now() + HANG_GUARD);
    assert_eq!(result, Ok(HookReply::Done), "the runtime did not serve a call after the loops");
    assert_eq!(pool.counts().write_recreations, 3);
}

#[test]
fn a_call_that_awaits_a_promise_that_nothing_resolves_fails_at_once() {
    let pool = pool_with("hooks.before('notes/notes', 'create', async () => { await new Promise(() => {}) })\n", pool_settings(1));
    // The deadline is one hour away: the result comes at once, or the test waits for the hour.
    let result = lease(&pool).call(before_create(note("n", "x")), &mut MemoryTx::default(), far());
    match result {
        Err(HookError::Failed(message)) => assert!(message.contains("nothing resolves"), "{message}"),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_hook_that_fills_memory_gives_the_memory_error_and_a_recreated_runtime() {
    let settings = PoolSettings {
        runtime: ferrobase_js::RuntimeSettings { memory_bytes: 16 * 1024 * 1024, ..ferrobase_js::RuntimeSettings::default() },
        ..pool_settings(1)
    };
    let pool = pool_with(
        &format!(
            "{QUICK_GUARD}hooks.before('notes/notes', 'create', () => {{ const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) }})\n"
        ),
        settings,
    );
    // A short deadline: with no memory limit the fill would take the memory of the machine.
    let result = lease(&pool).call(before_at(1, note("n", "x")), &mut MemoryTx::default(), Instant::now() + Duration::from_secs(2));
    assert_eq!(result, Err(HookError::OutOfMemory));
    let next = lease(&pool).call(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far());
    assert_eq!(next, Ok(HookReply::Done));
    assert_eq!(pool.counts().write_recreations, 1);
}

#[test]
fn a_throw_does_not_recreate_the_runtime() {
    let pool = pool_with(
        "let count = 0
hooks.before('notes/notes', 'create', ({ record }) => { count++; throw new Error('plain ' + count) })
",
        pool_settings(1),
    );
    let mut session = lease(&pool);
    for expected in ["plain 1", "plain 2"] {
        match session.call(before_create(note("n", "x")), &mut MemoryTx::default(), far()) {
            Err(HookError::Failed(message)) => assert!(message.contains(expected), "{message}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }
    drop(session);
    assert_eq!(pool.counts().write_recreations, 0);
}

#[test]
fn two_active_deadlines_the_earlier_one_stops_the_js() {
    let pool = pool_with(
        "hooks.before('notes/notes', 'create', async ({ record }) => { await __test.wait('nest'); record.title = 'outer' })
hooks.before('notes/notes', 'update', () => { for (;;) {} })
",
        pool_settings(1),
    );
    let mut nested = before_at(1, note("n", "x"));
    nested.operation = Some(ferrobase_data::Operation::Update);
    let mut tx = MemoryTx::with_nest(Nest { call: nested, within: Duration::from_millis(30) });
    // The outer deadline is one hour away: the outer call ends at once, or the test waits for the hour.
    let outer = lease(&pool).call(before_create(note("n", "x")), &mut tx, far());
    assert_eq!(tx.nested(), vec![Err(HookError::Timeout)], "the nested call did not end at its own deadline");
    // A nested call stopped inside its turn ends each call of its write runtime, which is made again (spec 7.3): the
    // outer call does not go on (its write fails with `hook_timeout` in the writer too).
    assert_eq!(outer, Err(HookError::Timeout));
    assert_eq!(pool.counts().write_recreations, 1);
    let next = lease(&pool).call(before_create(note("n", "y")), &mut MemoryTx::default(), Instant::now() + HANG_GUARD);
    match next {
        Ok(HookReply::Record(record)) => assert_eq!(record.get("title"), Some(&Value::Text("outer".to_string()))),
        other => panic!("the call on the runtime made again gave {other:?}"),
    }
}

#[test]
fn a_guard_that_returns_a_value_or_throws_a_plain_error_fails_closed() {
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', () => 'yes')
hooks.guard('notes/notes', 'update', () => { throw new Error('plain') })
hooks.guard('notes/notes', 'delete', () => { throw rejectWith('no', 'refused') })
",
        pool_settings(1),
    );
    let user = alice();
    let id = test_id("n");
    let cases: [(Op, &str); 2] = [
        (Op::Insert { collection: notes(), row: note("n", "x") }, "returned a value"),
        (Op::Update { collection: notes(), id: id.clone().into(), set: note("n", "y") }, "plain"),
    ];
    for (op, expected) in cases {
        let mut session = lease(&pool);
        match pool.guard(&mut session, &user, &[op], &[None]) {
            Err(WriteError::ServerError(message)) => assert!(message.contains(expected), "{message}"),
            other => panic!("expected a server error with {expected:?}, got {other:?}"),
        }
    }
    let mut session = lease(&pool);
    let refused = pool.guard(&mut session, &user, &[Op::Delete { collection: notes(), id: id.into() }], &[None]);
    assert!(matches!(refused, Err(WriteError::Rejected { ref reason, .. }) if reason == "no"), "{refused:?}");
}

#[test]
fn the_guards_of_one_op_share_the_guard_limit() {
    let settings =
        PoolSettings { guard_limits: HookLimits { guard: Duration::from_millis(30), ..HookLimits::default() }, ..pool_settings(1) };
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', () => {})
hooks.guard('notes/notes', 'create', () => { for (;;) {} })
",
        settings,
    );
    let mut session = lease(&pool);
    let result = pool.guard(&mut session, &alice(), &[Op::Insert { collection: notes(), row: note("n", "x") }], &[None]);
    assert_eq!(result, Err(WriteError::HookTimeout { limit: Limit::Guard }));
}

/// A database of the pool schema with two notes of bob: one that is not private and one that is.
fn database_with_two_notes(dir: &std::path::Path) -> Arc<Database> {
    let db = Database::open(&dir.join("data"), pool_schema(), Options { durability: Durability::Off, ..Options::default() }).unwrap();
    let sql = data_support::ddl(&pool_schema());
    db.with_writer(move |conn| conn.execute_batch(&sql)).unwrap().unwrap();
    let of_bob = |id: &str, private: bool| {
        let mut row = note(id, id);
        row.insert("owner".to_string(), Value::Text(test_id("bob")));
        row.insert("private".to_string(), Value::Bool(private));
        Op::Insert { collection: notes(), row }
    };
    db.write_as(&Authority::Full, vec![of_bob("open", false), of_bob("closed", true)]).unwrap();
    Arc::new(db)
}

#[test]
fn a_guard_reads_as_the_user_and_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', async () => {
    const found = JSON.parse(await __test.wait('find:notes/notes'))
    const written = JSON.parse(await __test.wait('write:notes/notes'))
    throw rejectWith('seen', found.records.length + ' ' + written.error.code)
})
",
        pool_settings(1),
    );
    pool.attach(database_with_two_notes(dir.path()));
    let mut session = lease(&pool);
    let result = pool.guard(&mut session, &alice(), &[Op::Insert { collection: notes(), row: note("n", "x") }], &[None]);
    match result {
        Err(WriteError::Rejected { reason, message, .. }) => {
            assert_eq!(reason, "seen");
            assert_eq!(message, "1 unavailable_here", "alice reads one of the two notes, and the write is refused");
        }
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
}

#[test]
fn a_guard_gets_the_user_the_values_and_the_old_record() {
    let pool = pool_with(
        "hooks.guard('notes/notes', 'update', ({ user, values, old }) => {
    throw rejectWith('input', [user.id, values.title, old === null ? 'null' : old.title].join(' '))
})
",
        pool_settings(1),
    );
    let mut session = lease(&pool);
    let op = Op::Update { collection: notes(), id: test_id("n").into(), set: [("title".to_string(), Value::Text("new".into()))].into() };
    let old = Some(note("n", "stored"));
    match pool.guard(&mut session, &alice(), &[op], &[old]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, format!("{} new stored", test_id("alice"))),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
}
