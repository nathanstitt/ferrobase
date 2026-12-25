//! The limits of a hook call on a write runtime (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 8.7, 8.9,
//! 9.1 and 16.1; Task 12): time, a promise that nothing resolves, memory, a throw, nested deadlines, the guards of an
//! op, and the reads of a guard.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each pool runs on a
//! held timer: no limit comes by real time. A test about a limit has code that never ends, waits for its mark, and moves
//! the timer past the limit. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, Database, Durability, HookError, HookLimits, HookReply, HookTimer, Limit, Op, OpKind, Options, ServerCode, SessionKindValue,
    SessionValues, TimeoutKind, User, Value, WriteError, test_id,
};
use ferrobase_js::{Lease, Pool, PoolSettings};
use support::{
    CallUntil, MemoryTx, Nest, alice, before_at, before_commit_at, before_create, call_on_thread, far, guard_at, note, notes, on_thread,
    pool_schema, pool_settings, pool_timed, pool_with, seen, within_guard,
};

/// A lease for the test; a refusal fails it.
fn lease(pool: &Arc<Pool>) -> Lease {
    pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"))
}

/// The limit of a call whose code never ends: the test moves the held timer past it.
const SHORT: Duration = Duration::from_millis(30);

/// A guard (index 0) that ends at once: the call of the test that shows that the runtime serves calls.
const QUICK_GUARD: &str = "hooks.guard('notes/notes', 'create', () => {})\n";

#[test]
fn a_loop_that_never_ends_times_out_in_each_kind_of_hook() {
    let (pool, timer) = pool_timed(
        &format!(
            "{QUICK_GUARD}hooks.guard('notes/notes', 'update', () => {{ __test.mark('loop'); for (;;) {{}} }})
hooks.before('notes/notes', 'create', () => {{ __test.mark('loop'); for (;;) {{}} }})
hooks.beforeCommit('notes/notes', () => {{ __test.mark('loop'); for (;;) {{}} }})
"
        ),
        pool_settings(1),
    );
    let mut guard = guard_at(1, note("n", "x"));
    guard.operation = Some(ferrobase_data::Operation::Update);
    let calls = [guard, before_at(2, note("n", "x")), before_commit_at(3)];
    for (count, call) in calls.into_iter().enumerate() {
        let kind = call.kind;
        let running = call_on_thread(lease(&pool), call, MemoryTx::default(), timer.now() + SHORT);
        // The loop runs: the timer moves past the deadline of the call.
        pool.wait_for_requests_for_tests("mark:loop", count + 1);
        timer.advance(SHORT);
        let (result, ..) = within_guard(&running, "the end of a loop");
        assert_eq!(result, Err(HookError::Timeout(TimeoutKind::Wall)), "{kind:?}");
    }
    // The runtime thread serves its mailbox in order, so this call ends after each loop stopped. A runtime whose loop
    // never stops makes this call end at its hang guard, not with its result.
    let result = lease(&pool).call_until(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far());
    assert_eq!(result, Ok(HookReply::Done), "the runtime did not serve a call after the loops");
    assert_eq!(pool.counts().write_recreations, 3);
}

#[test]
fn a_call_that_awaits_a_promise_that_nothing_resolves_fails_at_once() {
    let pool = pool_with("hooks.before('notes/notes', 'create', async () => { await new Promise(() => {}) })\n", pool_settings(1));
    // The deadline does not come on the held timer: the result comes at once, or the call ends at its hang guard.
    let result = lease(&pool).call_until(before_create(note("n", "x")), &mut MemoryTx::default(), far());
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
    // The memory limit ends the fill; no time limit comes on the held timer.
    let result = lease(&pool).call_until(before_at(1, note("n", "x")), &mut MemoryTx::default(), far());
    assert_eq!(result, Err(HookError::OutOfMemory));
    let next = lease(&pool).call_until(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far());
    assert_eq!(next, Ok(HookReply::Done));
    assert_eq!(pool.counts().write_recreations, 1);
}

/// A promise job that QuickJS drops at the memory limit leaves the call waiting with no job and no request. The call
/// reached the memory limit, so it ends with the memory error, not as a call that never ends. The control case fills
/// the memory the same way and resolves nothing: it never ends, so the memory error comes from the dropped job.
#[test]
fn a_promise_job_dropped_at_the_memory_limit_ends_the_call_with_the_memory_error() {
    for resolve in [false, true] {
        let settings = PoolSettings {
            runtime: ferrobase_js::RuntimeSettings { memory_bytes: 16 * 1024 * 1024, ..ferrobase_js::RuntimeSettings::default() },
            ..pool_settings(1)
        };
        let fill = support::dropped_job(resolve);
        let pool = pool_with(&format!("{QUICK_GUARD}hooks.before('notes/notes', 'create', async () => {{\n{fill}}})\n"), settings);
        let result = lease(&pool).call_until(before_at(1, note("n", "x")), &mut MemoryTx::default(), far());
        if resolve {
            assert_eq!(result, Err(HookError::OutOfMemory));
        } else {
            assert!(matches!(&result, Err(HookError::Failed(message)) if message.contains("nothing resolves")), "{result:?}");
        }
        let next = lease(&pool).call_until(guard_at(0, note("n", "x")), &mut MemoryTx::default(), far());
        assert_eq!(next, Ok(HookReply::Done), "resolve: {resolve}");
    }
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
        match session.call_until(before_create(note("n", "x")), &mut MemoryTx::default(), far()) {
            Err(HookError::Threw { message, .. }) => assert!(message.contains(expected), "{message}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }
    drop(session);
    assert_eq!(pool.counts().write_recreations, 0);
}

#[test]
fn two_active_deadlines_the_earlier_one_stops_the_js() {
    let (pool, timer) = pool_timed(
        "hooks.before('notes/notes', 'create', async ({ record }) => { await __test.wait('nest'); record.title = 'outer' })
hooks.before('notes/notes', 'update', () => { __test.mark('nested'); for (;;) {} })
",
        pool_settings(1),
    );
    let mut nested = before_at(1, note("n", "x"));
    nested.operation = Some(ferrobase_data::Operation::Update);
    let tx = MemoryTx::with_nest(Nest { call: nested, deadline: timer.now() + SHORT, cpu: None });
    // The outer deadline does not come on the held timer: the outer call ends at once after the nested one, or at its
    // hang guard. The nested loop runs: the timer moves past the nested deadline only.
    let running = call_on_thread(lease(&pool), before_create(note("n", "x")), tx, far());
    seen(&pool, "mark:nested");
    timer.advance(SHORT);
    let (outer, _, tx) = within_guard(&running, "the end of the outer call");
    assert_eq!(tx.nested(), vec![Err(HookError::Timeout(TimeoutKind::Wall))], "the nested call did not end at its own deadline");
    // A nested call stopped inside its turn ends each call of its write runtime, which is made again (spec 7.3): the
    // outer call does not go on (its write fails with `hook_timeout` in the writer too).
    assert_eq!(outer, Err(HookError::Timeout(TimeoutKind::Wall)));
    assert_eq!(pool.counts().write_recreations, 1);
    let next = lease(&pool).call_until(before_create(note("n", "y")), &mut MemoryTx::default(), far());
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
        match pool.guard(&mut session, &user, &support::client_origin("limits-test", &user), &[op], &[None]) {
            Err(WriteError::ServerError(message)) => assert!(message.contains(expected), "{message}"),
            other => panic!("expected a server error with {expected:?}, got {other:?}"),
        }
    }
    let mut session = lease(&pool);
    let refused = pool.guard(
        &mut session,
        &user,
        &support::client_origin("limits-test", &user),
        &[Op::Delete { collection: notes(), id: id.into() }],
        &[None],
    );
    assert!(matches!(refused, Err(WriteError::Rejected { ref reason, .. }) if reason == "no"), "{refused:?}");
}

#[test]
fn the_guards_of_one_op_share_the_guard_limit() {
    let settings = PoolSettings { guard_limits: HookLimits { guard: SHORT, ..HookLimits::default() }, ..pool_settings(1) };
    let (pool, timer) = pool_timed(
        "hooks.guard('notes/notes', 'create', () => {})
hooks.guard('notes/notes', 'create', () => { __test.mark('loop'); for (;;) {} })
",
        settings,
    );
    let session = lease(&pool);
    let guards = pool.clone();
    let running = on_thread(move || {
        let mut session = session;
        guards.guard(
            &mut session,
            &alice(),
            &support::client_origin("limits-test", &alice()),
            &[Op::Insert { collection: notes(), row: note("n", "x") }],
            &[None],
        )
    });
    // The second guard loops: the timer moves past the one guard limit of the op.
    seen(&pool, "mark:loop");
    timer.advance(SHORT);
    assert_eq!(within_guard(&running, "the end of the guards"), Err(WriteError::HookTimeout { limit: Limit::Guard, op: OpKind::Write }));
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
    let dir = ferrobase_testlog::private_tempdir();
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', async ({ db }) => {
    const found = await db.find('notes/notes')
    throw rejectWith('seen', found.length + ' ' + typeof db.create)
})
",
        pool_settings(1),
    );
    pool.attach(database_with_two_notes(dir.path()));
    let mut session = lease(&pool);
    let result = pool.guard(
        &mut session,
        &alice(),
        &support::client_origin("limits-test", &alice()),
        &[Op::Insert { collection: notes(), row: note("n", "x") }],
        &[None],
    );
    match result {
        Err(WriteError::Rejected { reason, message, .. }) => {
            assert_eq!(reason, "seen");
            assert_eq!(message, "1 undefined", "alice reads one of the two notes, and the db of a guard has no write");
        }
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
}

/// A caller of the kind `kind`, with `mfa`: alice with the session values of the rules (1c spec section 22a).
fn alice_in(kind: SessionKindValue, mfa: bool) -> User {
    User { session: SessionValues::of(kind, mfa), ..alice() }
}

/// The JSON of alice that server code must see: the id, the role and the session values, and no other key (no
/// credential, token or secret of the session).
fn alice_json(kind: &str, mfa: bool) -> String {
    format!(r#"{{"id":"{}","role":"member","session":{{"kind":"{kind}","mfa":{mfa},"package":null,"reason":null}}}}"#, test_id("alice"))
}

/// Ruling 4 of the merge of 3a into 1c: a guard and a `before` hook see their user with the same `session.kind` and
/// `session.mfa` that a rule reads.
#[test]
fn a_hook_sees_the_session_values_of_its_user_and_no_other_key() {
    let pool = pool_with(
        "hooks.guard('notes/notes', 'create', ({ user }) => { throw rejectWith('input', JSON.stringify(user)) })
hooks.before('notes/notes', 'create', ({ user }) => { throw rejectWith('input', JSON.stringify(user)) })
",
        pool_settings(1),
    );
    let mut session = lease(&pool);
    let op = Op::Insert { collection: notes(), row: note("n", "t") };
    let user = alice_in(SessionKindValue::ApiToken, false);
    match pool.guard(&mut session, &user, &support::client_origin("limits-test", &user), &[op], &[None]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, alice_json("api_token", false)),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
    let mut call = before_at(1, note("n", "t"));
    call.origin.caller = Some(alice_in(SessionKindValue::User, true));
    match session.call_until(call, &mut MemoryTx::default(), far()) {
        Err(HookError::Rejected { message, .. }) => assert_eq!(message, alice_json("user", true)),
        other => panic!("expected the rejection of the before hook, got {other:?}"),
    }
    // A package session: its package and its reason (the package-sessions design, R4).
    let package =
        SessionValues { package: Some("demo".into()), reason: Some("r".into()), ..SessionValues::of(SessionKindValue::Package, false) };
    let op = Op::Insert { collection: notes(), row: note("n", "t") };
    let user = User { session: package, ..alice() };
    match pool.guard(&mut session, &user, &support::client_origin("limits-test", &user), &[op], &[None]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(
            message,
            format!(
                r#"{{"id":"{}","role":"member","session":{{"kind":"package","mfa":false,"package":"demo","reason":"r"}}}}"#,
                test_id("alice")
            )
        ),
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
    match pool.guard(&mut session, &alice(), &support::client_origin("limits-test", &alice()), &[op], &[old]) {
        Err(WriteError::Rejected { message, .. }) => assert_eq!(message, format!("{} new stored", test_id("alice"))),
        other => panic!("expected the rejection of the guard, got {other:?}"),
    }
}
