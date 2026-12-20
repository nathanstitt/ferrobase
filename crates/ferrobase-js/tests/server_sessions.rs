//! Server sessions (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.5, 8.2, 8.4 and 8.5; Task 12D): the write
//! runtime that a record write or a transaction of a call on a shared thread takes for its guards and hooks. One queue
//! in arrival order for client sessions and server sessions; a cap of the server sessions; a wait until the end of the
//! call or `queue_wait`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on
//! `Pool::wait_for_counts`, on a gate, or on a result. The pools run on a held clock: a test about a wait limit moves
//! the clock past it. The race probes (`capped`) race a give-up with a drop on purpose: a thread of the test fires the
//! give-up (it moves the held clock and wakes the waits), and they assert only what holds for each order. `HANG_GUARD`
//! is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use ferrobase_data::{Busy, CollectionName, HookError, HookReply, HookSession, HookTimer, Op, Value, test_id};
use ferrobase_js::{Lease, Pool, PoolSettings, SessionFor};
use support::{
    MemoryTx, POOL_PRELUDE, TestTimer, before_create, bundle, far, note, notes, on_thread, pool_schema, pool_settings, within_guard,
};

/// The `before` hook of each bundle: a create of `notes/notes` waits at the gate `g`.
const GATED: &str = "hooks.before('notes/notes', 'create', async () => { await __test.wait('g') })\n";

/// A pool for the bundle `POOL_PRELUDE` + `body`, with `settings` and the clock `timer`.
fn pool_at(body: &str, settings: PoolSettings, timer: &Arc<TestTimer>) -> Arc<Pool> {
    let timer: Arc<dyn HookTimer> = timer.clone();
    match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// A pool of `GATED` with `settings`, on a held test clock: no wait ends by real time.
fn gated(settings: PoolSettings) -> (Arc<Pool>, Arc<TestTimer>) {
    let timer = TestTimer::held();
    (pool_at(GATED, settings, &timer), timer)
}

/// The settings of the tests: `write_runtimes`, `server_sessions`, a queue wait of one hour, and the queue limit.
fn settings(write_runtimes: usize, server_sessions: usize, queue_limit: usize) -> PoolSettings {
    PoolSettings { server_sessions, queue_limit, queue_wait: Duration::from_secs(3600), ..pool_settings(write_runtimes) }
}

/// A create of a note in `notes/notes`.
fn create_note() -> Vec<Op> {
    vec![Op::Insert { collection: notes(), row: note("n", "x") }]
}

/// A create in `notes/authors`, a collection with no hook.
fn create_author() -> Vec<Op> {
    let row = [("id".to_string(), Value::Text(test_id("a")))].into();
    vec![Op::Insert { collection: CollectionName::parse("notes/authors").unwrap(), row }]
}

/// A client lease that runs the gated hook: it holds its write runtime until `open`. After the end of the hook the
/// lease is dropped.
struct Held {
    open: Sender<()>,
}

impl Held {
    /// Frees the runtime: the hook ends, and its lease is dropped.
    fn open(&self) {
        let _ = self.open.send(());
    }
}

/// Takes a client lease and runs the gated hook on it, on a new thread; returns when the hook waits at its gate.
fn hold(pool: &Arc<Pool>) -> Held {
    let (seen, at_gate) = channel();
    let (tx, open) = MemoryTx::with_gate("g");
    let pool = pool.clone();
    ferrobase_log::spawn_thread(move || {
        let mut tx = tx.and_seen(seen);
        let Ok(mut lease) = pool.lease() else {
            return;
        };
        let _ = lease.call(before_create(note("held", "x")), &mut tx, far());
        drop(lease);
    });
    assert_eq!(within_guard(&at_gate, "the held hook at its gate"), "wait:g");
    Held { open }
}

/// The answer to a request for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Granted,
    NoSession,
    Busy,
}

fn answer_of(result: Result<Option<Lease>, Busy>) -> (Answer, Option<Lease>) {
    match result {
        Ok(Some(lease)) => (Answer::Granted, Some(lease)),
        Ok(None) => (Answer::NoSession, None),
        Err(Busy) => (Answer::Busy, None),
    }
}

/// The kind of a session that a waiter takes.
#[derive(Clone, Copy)]
enum Kind {
    Client,
    Server,
}

/// Takes a session of `kind` on a new thread. The thread sends `(number, answer)` on `answers`, then holds its lease
/// until the returned sender gets a message or is dropped.
fn take_on_thread(pool: &Arc<Pool>, kind: Kind, number: usize, answers: &Sender<(usize, Answer)>) -> Sender<()> {
    let (pool, answers) = (pool.clone(), answers.clone());
    let (release, released) = channel::<()>();
    ferrobase_log::spawn_thread(move || {
        let (answer, lease) = match kind {
            Kind::Client => answer_of(pool.lease().map(Some)),
            Kind::Server => answer_of(pool.server_session_blocking(SessionFor::Transaction, far())),
        };
        let _ = answers.send((number, answer));
        let _ = released.recv();
        drop(lease);
    });
    release
}

/// The answer of `server_session(what, until)`, made on a new thread, so that a wait that must not come fails at the
/// hang guard.
fn server_answer(pool: &Arc<Pool>, what: &'static [Op], until: Instant) -> Receiver<Answer> {
    let pool = pool.clone();
    on_thread(move || answer_of(pool.server_session_blocking(SessionFor::Write(what), until)).0)
}

fn transaction_answer(pool: &Arc<Pool>, until: Instant) -> Receiver<Answer> {
    let pool = pool.clone();
    on_thread(move || answer_of(pool.server_session_blocking(SessionFor::Transaction, until)).0)
}

fn leaked(ops: Vec<Op>) -> &'static [Op] {
    Vec::leak(ops)
}

#[test]
fn a_write_of_a_collection_with_no_hook_takes_no_session() {
    let (pool, _timer) = gated(settings(2, 1, 10));
    let authors = leaked(create_author());
    assert_eq!(within_guard(&server_answer(&pool, authors, far()), "the session of an authors write"), Answer::NoSession);
    assert_eq!(pool.counts().free_write, 2, "a write with no hook took a runtime");
    let notes_write = leaked(create_note());
    assert_eq!(within_guard(&server_answer(&pool, notes_write, far()), "the session of a notes write"), Answer::Granted);

    let timer = TestTimer::held();
    let committed = pool_at(&format!("{GATED}hooks.beforeCommit('notes/notes', () => {{}})\n"), settings(2, 1, 10), &timer);
    assert_eq!(
        within_guard(&server_answer(&committed, authors, far()), "the session of an authors write with a beforeCommit hook"),
        Answer::Granted
    );

    let after = pool_at("hooks.after('notes/notes', 'create', () => {})\n", settings(2, 1, 10), &timer);
    assert_eq!(within_guard(&transaction_answer(&after, far()), "the session of a transaction with an after hook"), Answer::NoSession);
    assert_eq!(after.counts().free_write, 2, "a transaction with only an after hook took a runtime");

    assert_eq!(within_guard(&transaction_answer(&pool, far()), "the session of a transaction with a before hook"), Answer::Granted);
    let guarded = pool_at("hooks.guard('notes/notes', 'update', () => {})\n", settings(2, 1, 10), &timer);
    assert_eq!(within_guard(&transaction_answer(&guarded, far()), "the session of a transaction with a guard"), Answer::Granted);
    let only_commit = pool_at("hooks.beforeCommit('notes/notes', () => {})\n", settings(2, 1, 10), &timer);
    assert_eq!(
        within_guard(&transaction_answer(&only_commit, far()), "the session of a transaction with a beforeCommit hook"),
        Answer::Granted
    );
}

#[test]
fn at_most_server_sessions_write_runtimes_serve_calls_of_shared_threads() {
    let (pool, _timer) = gated(settings(2, 1, 10));
    let first = pool.server_session_blocking(SessionFor::Transaction, far());
    let (answer, first) = answer_of(first);
    assert_eq!(answer, Answer::Granted);
    let (answers, answered) = channel();
    let second = take_on_thread(&pool, Kind::Server, 2, &answers);
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    let counts = pool.counts();
    assert_eq!((counts.free_write, counts.server_sessions), (1, 1), "{counts:?}");
    let client = {
        let pool = pool.clone();
        on_thread(move || pool.lease())
    };
    let client = within_guard(&client, "the client lease of the free runtime").unwrap_or_else(|Busy| panic!("the client got no lease"));
    let counts = pool.counts();
    assert_eq!((counts.free_write, counts.waiting_server_sessions), (0, 1), "{counts:?}");
    drop(first);
    drop(client);
    assert_eq!(within_guard(&answered, "the grant of the second server session"), (2, Answer::Granted));
    pool.wait_for_counts(|counts| counts.server_sessions == 1 && counts.waiting_server_sessions == 0);
    drop(second);
}

#[test]
fn a_server_session_whose_end_is_past_is_busy_at_once() {
    let (pool, timer) = gated(settings(3, 2, 10));
    let held = [hold(&pool), hold(&pool), hold(&pool)];
    assert_eq!(within_guard(&transaction_answer(&pool, timer.now()), "the answer of a session whose end is past"), Answer::Busy);
    assert_eq!(pool.counts().waiting_server_sessions, 0);
    for held in &held {
        held.open();
    }

    let wait = Duration::from_millis(20);
    let short = PoolSettings { queue_wait: wait, ..settings(3, 2, 10) };
    let (pool, timer) = gated(short.clone());
    let held = [hold(&pool), hold(&pool), hold(&pool)];
    let waiting = transaction_answer(&pool, far());
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    timer.advance(wait);
    pool.wake_limits_for_tests();
    assert_eq!(within_guard(&waiting, "the answer after the queue wait"), Answer::Busy);
    assert_eq!(pool.counts().waiting_server_sessions, 0, "the session that gave up left the queue");
    for held in &held {
        held.open();
    }

    let (pool, _timer) = gated(short);
    assert_eq!(within_guard(&transaction_answer(&pool, far()), "the answer with a free runtime"), Answer::Granted);
}

#[test]
fn client_sessions_and_server_sessions_get_a_runtime_in_arrival_order() {
    let (pool, _timer) = gated(settings(2, 1, 10));
    let held = [hold(&pool), hold(&pool)];
    let (answers, answered) = channel();
    let first = take_on_thread(&pool, Kind::Client, 1, &answers);
    pool.wait_for_counts(|counts| counts.waiting_sessions == 1);
    let second = take_on_thread(&pool, Kind::Server, 2, &answers);
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    let third = take_on_thread(&pool, Kind::Client, 3, &answers);
    pool.wait_for_counts(|counts| counts.waiting_sessions == 2);
    // One runtime is free at a time: the grants come one by one, in arrival order.
    held[0].open();
    assert_eq!(within_guard(&answered, "the first grant"), (1, Answer::Granted));
    first.send(()).unwrap();
    assert_eq!(within_guard(&answered, "the second grant"), (2, Answer::Granted));
    second.send(()).unwrap();
    assert_eq!(within_guard(&answered, "the third grant"), (3, Answer::Granted));
    third.send(()).unwrap();
    held[1].open();
}

/// The pool of `one_more_client`, the receiver of the answers, the releases of the waiters, and the held runtimes.
type Queued = (Arc<Pool>, Receiver<(usize, Answer)>, Vec<Sender<()>>, [Held; 2]);

/// Two server sessions and one client session wait for the held runtimes of a pool with `queue_limit`; then one more
/// client session asks, on a thread whose answer is number 4.
fn one_more_client(queue_limit: usize) -> Queued {
    let (pool, _timer) = gated(settings(2, 1, queue_limit));
    let held = [hold(&pool), hold(&pool)];
    let (answers, answered) = channel();
    let mut releases = Vec::new();
    for number in 1..=2 {
        releases.push(take_on_thread(&pool, Kind::Server, number, &answers));
        pool.wait_for_counts(move |counts| counts.waiting_server_sessions == number);
    }
    releases.push(take_on_thread(&pool, Kind::Client, 3, &answers));
    pool.wait_for_counts(|counts| counts.waiting_sessions == 1);
    releases.push(take_on_thread(&pool, Kind::Client, 4, &answers));
    (pool, answered, releases, held)
}

#[test]
fn waiting_server_sessions_do_not_count_in_the_queue_limit() {
    let (pool, answered, releases, held) = one_more_client(1);
    assert_eq!(within_guard(&answered, "the answer of the client beyond the limit"), (4, Answer::Busy));
    let counts = pool.counts();
    assert_eq!((counts.waiting_sessions, counts.waiting_server_sessions), (1, 2), "{counts:?}");
    drop(releases);
    for held in &held {
        held.open();
    }

    let (pool, _answered, releases, held) = one_more_client(2);
    pool.wait_for_counts(|counts| counts.waiting_sessions == 2);
    assert_eq!(pool.counts().waiting_server_sessions, 2);
    drop(releases);
    for held in &held {
        held.open();
    }
}

#[test]
fn a_server_session_runs_a_hook_by_its_index_on_its_write_runtime() {
    let timer = TestTimer::new();
    let pool = pool_at(
        "let count = 0\nhooks.before('notes/notes', 'create', async ({ record }) => { record.title = String(++count) })\n",
        settings(2, 1, 10),
        &timer,
    );
    let title_of = |lease: &mut Lease| match lease.call(before_create(note("n", "x")), &mut MemoryTx::default(), far()) {
        Ok(HookReply::Record(record)) => record.get("title").cloned(),
        other => panic!("the hook gave {other:?}"),
    };
    let mut client = pool.lease().unwrap_or_else(|Busy| panic!("no client lease"));
    assert_eq!(title_of(&mut client), Some(Value::Text("1".to_string())));
    drop(client);
    let mut server = match pool.server_session_blocking(SessionFor::Write(&create_note()), far()) {
        Ok(Some(lease)) => lease,
        Ok(None) => panic!("a create with a before hook took no session"),
        Err(Busy) => panic!("no server session"),
    };
    assert_eq!(pool.counts().server_sessions, 1);
    assert_eq!(title_of(&mut server), Some(Value::Text("2".to_string())), "the server session ran on another runtime");
    drop(server);
    let counts = pool.counts();
    assert_eq!((counts.server_sessions, counts.free_write), (0, 2), "the drop did not free the runtime: {counts:?}");
}

#[test]
fn a_server_session_that_gives_up_frees_its_place_in_the_cap() {
    let (pool, timer) = gated(settings(2, 1, 10));
    let held = [hold(&pool), hold(&pool)];
    let wait = Duration::from_millis(20);
    let first = transaction_answer(&pool, timer.now() + wait);
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    let (answers, answered) = channel();
    let second = take_on_thread(&pool, Kind::Server, 2, &answers);
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 2);
    timer.advance(wait);
    pool.wake_limits_for_tests();
    assert_eq!(within_guard(&first, "the end of the wait of the first server session"), Answer::Busy);
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    held[0].open();
    assert_eq!(within_guard(&answered, "the grant of the second server session"), (2, Answer::Granted));
    drop(second);
    held[1].open();
}

#[test]
fn a_session_with_no_runtime_has_the_table_of_the_pool_and_refuses_a_call() {
    let timer = TestTimer::held();
    let pool = pool_at("hooks.after('notes/notes', 'create', () => {})\n", settings(2, 1, 10), &timer);
    let mut session = pool.no_hooks_session();
    assert_eq!(session.table(), &pool.registrations().hooks);
    assert_eq!(session.table().after.values().map(Vec::len).sum::<usize>(), 1);
    assert_eq!(
        session.call(before_create(note("n", "x")), &mut MemoryTx::default(), far()),
        Err(HookError::Failed("a session with no runtime got a hook call".to_string()))
    );
    assert_eq!(pool.counts().free_write, 2, "the session took a runtime");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "no_hooks_session")]
fn a_session_with_no_runtime_for_a_table_with_hooks_is_a_defect() {
    let (pool, _timer) = gated(settings(2, 1, 10));
    let _ = pool.no_hooks_session();
}

/// The ruling of review 7 of 3a, item 6: one write runtime always stays free of server sessions, so a pool whose
/// server sessions are not below its write runtimes is refused, with the names of the two settings. A pool with 0
/// server sessions starts, and a server session there is `Busy` at once (a hooked write of a job gets `server_busy`).
/// Red before the ruling: the pool with 0 server sessions was refused, and the one with as many as its runtimes
/// started. Mutation: `refusal` compares with `>` → the pool with 2 of 2 starts.
#[test]
fn server_sessions_not_below_the_write_runtimes_are_refused_and_0_starts() {
    for (write, sessions) in [(2, 2), (1, 1), (2, 3)] {
        match Pool::start(bundle(&format!("{POOL_PRELUDE}{GATED}")), Arc::new(pool_schema()), settings(write, sessions, 10)) {
            Err(ferrobase_js::PoolError::Settings(text)) => {
                assert!(text.contains("server_sessions") && text.contains("write_runtimes"), "{text}");
            }
            Err(other) => panic!("expected a settings error, got {other}"),
            Ok(_) => panic!("the pool started with {sessions} server sessions of {write} write runtimes"),
        }
    }
    let (pool, _timer) = gated(settings(1, 0, 10));
    assert_eq!(within_guard(&transaction_answer(&pool, far()), "a server session of a pool with none"), Answer::Busy);
    assert_eq!(pool.counts().free_write, 1);
}

/// Review 8 of 3a, item 3 (ruling): 0 server sessions is allowed, but a bundle with a job or an `after` hook needs them
/// (their hooked writes would all get `server_busy`): such a pool is refused at its start and at a swap, with a text
/// that names `--write-runtimes` and `--server-sessions`. The twin: a bundle with only a `before` hook starts with 0.
/// Red before the ruling: the pool with a job and 0 server sessions started. Mutation: the check reads only the jobs
/// → the bundle with an `after` hook starts.
#[test]
fn a_bundle_with_jobs_or_after_hooks_needs_a_server_session() {
    let job = "jobs.define('j', () => 1)\n";
    let after = "hooks.after('notes/notes', 'create', () => {})\n";
    let refused = |result: Result<(), ferrobase_js::PoolError>, what: &str| match result {
        Err(ferrobase_js::PoolError::Settings(text)) => {
            assert!(text.contains("--server-sessions") && text.contains("--write-runtimes"), "{what}: {text}");
        }
        Err(other) => panic!("{what}: expected a settings error, got {other}"),
        Ok(()) => panic!("{what}: the pool took a bundle with no server session for it"),
    };
    for body in [job, after] {
        let started = Pool::start(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings(1, 0, 10));
        refused(started.map(|_| ()), body);
    }
    let pool = Pool::start(bundle(&format!("{POOL_PRELUDE}{GATED}")), Arc::new(pool_schema()), settings(1, 0, 10)).unwrap();
    for body in [job, after] {
        refused(pool.swap(bundle(&format!("{POOL_PRELUDE}{body}"))), body);
    }
    // With one server session the same bundles are taken.
    Pool::start(bundle(&format!("{POOL_PRELUDE}{job}{after}")), Arc::new(pool_schema()), settings(2, 1, 10)).unwrap();
}

#[test]
fn a_remade_write_runtime_of_a_server_session_ends_each_call_on_it() {
    // Hook 0 waits for its nested call; hook 1 never ends: its limit remakes the runtime (spec 7.3).
    let timer = TestTimer::held();
    let pool = pool_at(
        "hooks.before('notes/notes', 'create', async () => { await __test.wait('nest') })
hooks.before('notes/notes', 'create', () => { __test.mark('inner'); for (;;) {} })
",
        settings(2, 1, 10),
        &timer,
    );
    let session = match pool.server_session_blocking(SessionFor::Transaction, far()) {
        Ok(Some(lease)) => lease,
        other => panic!("no server session: {:?}", other.map(|lease| lease.is_some())),
    };
    let limit = Duration::from_millis(30);
    let nest = support::Nest { call: support::before_at(1, note("inner", "x")), deadline: timer.now() + limit };
    let running = support::call_on_thread(session, before_create(note("outer", "x")), MemoryTx::with_nest(nest), far());
    // The inner hook loops: the timer moves past its deadline only.
    support::seen(&pool, "mark:inner");
    timer.advance(limit);
    let (outer, session, tx) = within_guard(&running, "the end of the outer call");
    assert_eq!(tx.nested(), vec![Err(HookError::Timeout)], "the nested call");
    assert!(outer.is_err(), "the outer call went on after the remake: {outer:?}");
    assert_eq!(pool.counts().write_recreations, 1);
    drop(session);
    let counts = pool.counts();
    assert_eq!((counts.server_sessions, counts.free_write), (0, 2), "{counts:?}");
}

/// A pool of `write` runtimes with a cap of `cap` server sessions, on a test clock (the reviewer's probes of Task 12D).
fn capped(write: usize, cap: usize) -> (Arc<Pool>, Arc<TestTimer>) {
    let timer = TestTimer::held();
    let settings = PoolSettings { server_sessions: cap, queue_limit: 100, queue_wait: Duration::from_secs(3600), ..pool_settings(write) };
    (pool_at(GATED, settings, &timer), timer)
}

/// The orders of a give-up and a drop of the held server session, each forced (the reviewer's probe 1 had them race,
/// and the give-up never came first): the give-up first (the waiter gets `Busy`, then the drop frees the cap); the
/// drop first (the waiter gets the session before its end); and both at one wake of the waiter (the timer is past the
/// end and the cap is free: the session goes to the waiter, which was in the line). After each order the cap and the
/// counts are whole.
#[test]
fn a_drop_of_a_server_session_that_races_a_give_up_keeps_the_cap_and_the_counts() {
    let (pool, timer) = capped(2, 1);
    let wait = Duration::from_millis(1);
    let mut answers = Vec::new();
    for order in ["give-up first", "drop first", "one wake"] {
        let held = pool.server_session_blocking(SessionFor::Transaction, far()).unwrap().unwrap();
        let waiter = pool.clone();
        let until = timer.now() + wait;
        let answer = on_thread(move || waiter.server_session_blocking(SessionFor::Transaction, until).map(|lease| lease.is_some()));
        pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
        match order {
            "give-up first" => {
                timer.advance(wait);
                pool.wake_limits_for_tests();
                pool.wait_for_counts(|counts| counts.waiting_server_sessions == 0);
                assert_eq!(pool.counts().server_sessions, 1, "{order}: the held session keeps the cap");
                drop(held);
            }
            "drop first" => drop(held),
            // The timer moves with no wake: the waiter reads it only at the wake that the drop sends.
            _ => {
                timer.advance(wait);
                drop(held);
            }
        }
        let answer = within_guard(&answer, "the answer of the racing server session");
        answers.push((order, answer.is_ok_and(|got| got)));
        let counts = pool.counts();
        assert_eq!(
            (counts.server_sessions, counts.waiting_server_sessions, counts.waiting_sessions, counts.free_write),
            (0, 0, 0, 2),
            "{order}: {counts:?}"
        );
    }
    assert_eq!(answers, [("give-up first", false), ("drop first", true), ("one wake", true)], "each order happened");
}

#[test]
fn the_cap_holds_while_many_server_sessions_come_and_go() {
    let (pool, timer) = capped(4, 2);
    let most = Arc::new(std::sync::Mutex::new(0_usize));
    let give_ups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // The odd threads give their wait up when the held timer passes its end. Each odd thread fires the end of its own
    // wait: before it waits, it moves the timer past the end of the wait of the odd thread before it and wakes the
    // waits, so the give-ups race the grants and the drops of the other threads (an event of each round, not a loop).
    let ends: Vec<Receiver<()>> = (0..16)
        .map(|thread| {
            let (pool, timer, most, give_ups) = (pool.clone(), timer.clone(), most.clone(), give_ups.clone());
            on_thread(move || {
                for _ in 0..200 {
                    let until = if thread % 2 == 0 {
                        far()
                    } else {
                        timer.advance(Duration::from_micros(50));
                        pool.wake_limits_for_tests();
                        timer.now() + Duration::from_micros(50)
                    };
                    match pool.server_session_blocking(SessionFor::Transaction, until) {
                        Ok(Some(lease)) => {
                            let held = pool.counts().server_sessions;
                            let mut most = most.lock().unwrap();
                            *most = (*most).max(held);
                            drop(most);
                            drop(lease);
                        }
                        Ok(None) => panic!("the bundle has hooks: a transaction needs a server session"),
                        Err(_) => {
                            give_ups.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                }
            })
        })
        .collect();
    for end in &ends {
        within_guard(end, "the end of a thread of server sessions");
    }
    assert!(*most.lock().unwrap() <= 2, "most {}", most.lock().unwrap());
    assert!(*most.lock().unwrap() >= 1, "no server session was held");
    // The churn can give a wait up or not, as the threads race (`give_ups` counts it, for a failure message only). The
    // give-up path is forced here, with a held step (review 4 of 3a, item 6): the cap is full, a third session waits for
    // it, and the test moves the timer past the end of that wait.
    let churn_give_ups = give_ups.load(std::sync::atomic::Ordering::SeqCst);
    let full = [pool.server_session_blocking(SessionFor::Transaction, far()), pool.server_session_blocking(SessionFor::Transaction, far())];
    assert!(full.iter().all(|session| matches!(session, Ok(Some(_)))), "the cap of 2 is free after the churn");
    let until = timer.now() + Duration::from_millis(1);
    let waiter = pool.clone();
    let third = on_thread(move || waiter.server_session_blocking(SessionFor::Transaction, until).is_err());
    pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    timer.advance(Duration::from_millis(1));
    pool.wake_limits_for_tests();
    assert!(within_guard(&third, "the answer of the third server session"), "the wait was not given up ({churn_give_ups} in the churn)");
    drop(full);
    let counts = pool.counts();
    assert_eq!((counts.server_sessions, counts.waiting_server_sessions, counts.free_write), (0, 0, 4), "{counts:?}");
}

#[test]
fn a_caller_that_panics_with_a_server_session_frees_it() {
    let (pool, _timer) = capped(2, 1);
    let caller = pool.clone();
    let ended = ferrobase_log::spawn_thread(move || {
        let _lease = caller.server_session_blocking(SessionFor::Transaction, far()).unwrap().unwrap();
        panic!("the caller panics while it holds its server session");
    })
    .join();
    assert!(ended.is_err());
    let counts = pool.counts();
    assert_eq!((counts.server_sessions, counts.free_write), (0, 2), "{counts:?}");
    assert!(pool.server_session_blocking(SessionFor::Transaction, far()).unwrap().is_some());
}
