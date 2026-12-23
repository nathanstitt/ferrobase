# Hook limits count on-CPU time (lane hook-limit-cpu)

Spec: `docs/specs/2026-12-06-js-runtime-3-design.md`, sections 8.7 (time limits) and 8.9 (guards).

Problem (found by lane test-e2e): each hook limit counts the wall time of a hook call, from the send to the result. On a
loaded server the time that the runtime thread waits for the OS scheduler counts. A trivial hook (its JS ran in less
than 0.1 ms) got `hook_timeout` at load 131; send-to-start was up to 12 ms at load 20. A 500-row batch at load 20 can
lose 6 s to scheduling and pass the 5 s transaction limit for hooks. A user's write fails for no fault of the hook.

Goal: the hook limits count the on-CPU time of the hook. A large wall-time limit stays as a backstop, so that a hook that
blocks or waits still ends.

## Inventory of the limits (ruling 1)

| Limit | Today | After |
|---|---|---|
| Record limit (`--hook-limit-ms`, 100 ms) | wall | CPU |
| Commit limit (`--before-commit-limit-ms`, 100 ms) | wall | CPU |
| Transaction limit for hooks (`--transaction-hook-limit-ms`, 5 s), a sum of outermost calls | wall | CPU |
| Guards of one op (`--guard-limit-ms`, 100 ms) | wall | CPU |
| Guards of one batch (`--transaction-hook-limit-ms`, 5 s), today a wall end from the first guard | wall | CPU (a sum, as for the hooks) |
| `db.transaction` (`--transaction-limit-ms`, 1 s) | wall | wall (unchanged) |
| Call limit, turn limit, load limit, migration data step, queue wait, end of the call of `db.as(user)` guards | wall | wall (unchanged) |

Why the rest stay wall: `db.transaction` bounds the hold of the single writer from "begun", with JS of the app and waits
inside; the call limit counts awaits by design; the turn limit is a fairness bound of a shared thread and drives the
watchdog; the load limit and the data step limit are large. None of them is a per-call hook limit.

## Rulings

1. Scope: the five limits marked CPU above. Cost if wrong: one more limit to move later, same mechanism.
2. What "CPU time of a hook call" counts: the CPU time of the runtime thread during the turns of the call and of its
   nested calls, plus the CPU time of the writer thread while it serves the database requests of the call (the lease
   serves them on the writer thread). Each serve is charged once, to the outermost call, when its answer goes back: a
   serve that contains nested serves charges its own time less the time that the nested serves charged. Cost if wrong:
   a hook that does many cheap requests gets a little more or less than its share; the wall limit bounds it.
3. Thread CPU clock: `nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID)` of `nix` 0.30.1 (safe API,
   Linux and macOS; it gives a `nix::sys::time::TimeSpec`, and `Duration::from(TimeSpec)` converts it). `nix` is not a
   `[workspace.dependencies]` entry: nine crates pin it `=0.30.1` each, and it is in `Cargo.lock`. Only
   `ferrobase-data` reads the clock (`SystemTimer`), so only `ferrobase-data` gets a new line, as the other crates do:
   `[target.'cfg(unix)'.dependencies] nix = { version = "=0.30.1", default-features = false, features = ["time"] }`.
   The `time` feature adds no crate (`time = []`). No new crate, no `unsafe` in our code, no vendored change. (Sent to
   the caller before Task 1.)
4. `HookTimer` gets `fn thread_cpu(&self) -> Option<Duration>`: the CPU time of the calling thread on the clock of the
   timer. `SystemTimer` reads the thread CPU clock; `None` when the read fails. `FrozenTimer` gives a constant, so no CPU
   limit ends (`--test-held-limits` keeps working). With `None` the engine counts that call on the wall clock of the
   timer, the old behavior (fail closed: the limit still ends).
5. The backstop: a new setting, the wall limit for hooks, `--hook-wall-limit-ms` / `serverCode.hookWallLimitMs`,
   default equal to the transaction limit for hooks (5 s with defaults; it follows a given
   `--transaction-hook-limit-ms` when the wall limit is not given; owner decision 2026-12-22: the worst writer hold
   must not grow). It counts the wall time of all outermost hook calls of one
   transaction together, and with its own count the guards of one batch together. The deadline of a hook call is the
   earliest of its CPU budget and its wall end (the rest of the wall limit for hooks, the end of `db.transaction`, the
   end of the call for `db.as(user)` guards). A start with a given `hookWallLimitMs` below the transaction limit for hooks is
   refused (fail closed, the message names both). Worst writer hold of a batch stays 5 s wall. Cost if wrong: one number.
6. Error: the CPU limits keep `hook_timeout` with their limit names. The wall limit is also `hook_timeout`; the log
   `limit` field is the new `hook_wall` (`Limit::HookWall`). The client sees `hook_timeout` as today; its retry rules do
   not change. Server code that catches the error of a database call in a hook sees `reason: "hook_wall"`, as it
   sees the other limit names today. Cost if wrong: a name.
7. API (`ferrobase-data`, shared types): `HookSession::call(call, tx, deadline: HookDeadline) -> HookOutcome`, where
   `HookDeadline { cpu: Option<Duration>, wall: Instant }` (`wall` on the real clock, or on the timer's clock when held)
   and `HookOutcome { reply: Result<HookReply, HookError>, cpu: Duration }` (the CPU time the call used, as in ruling
   2). `HookError::Timeout` becomes `HookError::Timeout(TimeoutKind)` with `Cpu` and `Wall`. The writer maps `Cpu` to the
   CPU limit of the deadline and `Wall` to the wall limit of the deadline. `HookLimits` gets `wall`.
8. Cheap check in the QuickJS interrupt handler: the engine holds, for the outermost call of the chain, an absolute end
   on the runtime thread's CPU clock (`cpu_end = thread_cpu at begin + budget`, less each charge of ruling 2). At the
   start of a turn it reads the thread CPU clock once (`turn_cpu`) and the wall clock (`turn_wall`). CPU time cannot pass
   wall time on one thread, so the handler reads the CPU clock only when `wall now - turn_wall >= cpu_end - turn_cpu`;
   after a read that is not past, it moves `turn_cpu`/`turn_wall` to the read. So a short hook reads the CPU clock only
   at the turn edges. The engine also checks both ends at the start of each turn (before any JS) and at the end of each
   turn (before it sends the turn's requests); a past end ends the call `Timeout`.
9. Raw SQL in a hook: the progress handler stops the statement at the wall end of the hook scope (not the CPU budget).
   Its writer CPU is charged when the serve answers, so the next turn ends the hook. `TxScope::past_end` uses the wall
   end. Cost if wrong: one long statement can run past the CPU budget, within the wall limit.
10. `hooks_slow` reads the CPU sum.
11. Test clocks: each workspace `HookTimer` implements `thread_cpu`. The test timers of `ferrobase-js` and
    `ferrobase-data` get separate wall and CPU offsets: `advance` moves both, `advance_wall` moves only the wall clock,
    and `advance` moves the CPU clock of the `ferrobase-js` threads only (not of the serving threads), so a test that
    moves the timer past a limit counts the move once. `advance_cpu_of(prefix, by)` moves the CPU clock of the threads whose name starts with `prefix` only (so a test
    can tell the writer's CPU from the runtime's). Thread names: the writer is `ferrobase-writer`
    (`ferrobase_spawn::thread`, `database.rs`); each runtime thread, write and shared, is `ferrobase-js`
    (`ferrobase_log::thread`, `runtime.rs`). The prefix `ferrobase-` matches both: use the full names. In the
    `ferrobase-js` tests there is no writer: the thread that serves a request is the thread that calls `Lease::call`
    (the test thread, or an unnamed `support::on_thread` thread), so such a test calls it on a thread with a name of its
    own. Use `advance_cpu_of` only for serving threads: the cheap check of ruling 8 assumes that the runtime thread's
    CPU clock does not pass its wall clock.
12. A recreated write runtime reloads the bundle before the call (`start_write`): the engine reads the start CPU of the
    call after that reload, so a reload does not use the hook's budget.
13. The guards inside a transaction (`run_guards`) share the op's record CPU budget, as they share its deadline today.
    The CPU budget of an op is the record limit less the CPU that the earlier hooks and guards of the op used.
14. The load limit (`--runtime-load-limit-ms`, 5 s). The owner added it to the scope through the coordinator on
    2026-12-22. It has the same flaw: the test `native_loops::a_load_in_a_native_loop_past_the_limit_abandons_the_thread`
    failed in a loaded full run. The cause: the limit is armed before `start_runtime`, so the runtime start and the
    OS scheduler count against it. Ruling: do both fixes.
    (a) Arm the load limit when the entry module of the first package starts, after `start_runtime` settled. The
    `ferrobase:runtime` glue is our code, not the app's.
    (b) The load limit counts the CPU time of the runtime thread: in the interrupt handler, and in the `past()` checks
    after each evaluation and each job drain. A wall backstop of 2 x the load limit counts from the same point.
    The backstop is also the end that `RuntimeThread::running` gives the watchdog. So a native loop that never polls
    is abandoned at the backstop plus `THREAD_GRACE`. A load on the real clock (a thread start, a recreation,
    `eval_for_tests`) reads the real thread CPU clock (`SystemTimer`), not the clock of the timer. A load inside the
    time of a call keeps the call's wall deadline as a further end. The error does not change: `LoadError::Timeout`,
    code `timeout`. Cost if wrong: one more wall backstop number. Loads do not hold the writer.

## Global constraints

- `unsafe` is forbidden. No new process-wide state. No unwrap/expect/unreachable on production paths. Never build SQL
  text from a variable. Start tasks with the `ferrobase_spawn` helpers.
- Tests: red on an assertion first. No sleeps and no time bounds except `HANG_GUARD`. Deterministic: a CPU-bound hook
  test uses a real `SystemTimer` and a small record limit (its outcome does not depend on load); an off-CPU test uses a
  test timer. Tests that list keys or files compare sets.
- Implementers edit with Edit/Write only, stage named paths only, each commit compiles. Never `git stash`.
- Mac build, every cargo command in one line with:
  `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-hook-limit-cpu/target CARGO_BUILD_JOBS=6`.
  Foreground, Bash timeout 600000. Locally run only the task's new/changed tests (red then green), `cargo fmt --all
  --check`, and clippy on the changed crates; CI runs the rest. Linux-only behavior is proved in CI.
- Mutation check: after green, the implementer breaks the production line each new test covers, confirms the test goes
  red, and restores it (report the mutations).

## Security checklist (every brief carries it; every review checks it)

- Threads and races: the CPU clock is per thread; a charge reaches the engine with the answer, on the runtime thread;
  no read of another thread's clock. Nested calls charge once (ruling 2). A cut or a recreation of the runtime thread
  ends the call; the lease's wait still ends at the wall end.
- Fail closed: a failed CPU read counts wall time; a zero budget or a past wall end refuses the call before it starts;
  an overflow of an `Instant` or `Duration` saturates to "far" only for the wall end, never to "no limit" for the CPU
  budget when a budget was given.
- Limits: the writer hold of hooks is bounded by the wall limit for hooks (5 s by default) and `db.transaction` (1 s); the guards
  of a batch by the wall limit and the end of the call. No limit becomes unbounded.
- Scope and authority: no change to what a hook may do; only when it ends.
- Held timers: `FrozenTimer` and held test timers end no CPU limit and no wall limit by real time.
- Durability, descriptors, temp files: none touched.

## Task 1: the thread CPU clock of `HookTimer`

Files: `crates/ferrobase-data/{Cargo.toml,src/database.rs,src/lib.rs,tests/support/timer.rs}`, each other workspace
`impl HookTimer` (list them with `grep -rn "HookTimer for" crates`), the test timer of `crates/ferrobase-js/tests/support/mod.rs`.
On main the other impls are: `ferrobase-data/tests/{wal_ceiling.rs (Ticking),raw_sql.rs (SteppingTimer)}`,
`ferrobase-sync/tests/hooks.rs (HeldTimer)`, `ferrobase/tests/{settings.rs (MovedTimer),common/server_code.rs
(LimitTimer)}`, `ferrobase-js/tests/load.rs (ScriptedTimer)`.

- `HookTimer::thread_cpu(&self) -> Option<Duration>` (required method, doc says "of the calling thread").
- `SystemTimer`: `nix` 0.30.1 `time` feature, `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`, `None` on error.
- `FrozenTimer`: `Some(Duration::ZERO)`.
- Test timers: ruling 11. Others (scripted test timers): a CPU clock that moves with their wall clock.
- Test (red first: the `SystemTimer` body first returns `None`): a thread reads its CPU clock, then blocks on a channel;
  the test thread does a fixed amount of work (for example 2,000,000 rounds of a hash) and measures its own CPU delta,
  then wakes the thread; the blocked thread's delta is less than a tenth of the worker's delta, and the worker's delta is
  above zero. Also a test of the test timer: `advance_wall` does not move `thread_cpu`; `advance_cpu_of` moves only the
  named threads.

## Task 2: the writer counts CPU time and the wall limit for hooks

Files: `crates/ferrobase-data/src/{session.rs,database.rs,tx.rs,raw_sql.rs,stamp.rs}`, each `impl HookSession` in the
workspace (`grep -rn "HookSession for" crates`), `crates/ferrobase-js/src/{lease.rs,pool.rs,migration_step.rs}`
(transitional only; `migration_step.rs` matches `HookError::Timeout`). Also the callers of the old API in tests: the
`ferrobase-js` tests that call `Lease::call` or use `support::far()` as a deadline (`limits.rs`, `pool.rs`,
`shared_pool.rs`, `shared_abandon.rs`, `server_sessions.rs`, `seed_runtime.rs`, `packages_table.rs`, `engine.rs`,
`support/mod.rs`), each test that matches `HookError::Timeout` (`ferrobase-data/tests/{before_commit,database,
write_keys}.rs`, `support/scripted.rs`), and each test `HookLimits` with a full struct literal (`long_limits` of
`ferrobase-data/tests/{transaction,raw_sql,before_commit}.rs`): it sets `wall` too, at least its `transaction`.

- Ruling 7 API. `Limit::HookWall` (`hook_wall`). `HookLimits::wall` (default 5 s, the default transaction limit for hooks).
- `Deadline` gets the CPU budget and its limit, and the wall end (timer clock and real clock) and its limit.
  `op_deadline`: CPU = earliest of the record limit and the rest of the transaction CPU limit; wall = earliest of the rest
  of the wall limit for hooks and the end of `db.transaction`. `commit_deadline` the same with the commit limit.
  Nested writes share the outer deadline, as today.
- Today `run_before_hooks` and `run_guards` make the deadline of an op one time (`get_or_insert_with(op_deadline)`) and
  give the same absolute end to each hook of the op. A CPU budget is a duration, so the op keeps the CPU that its
  earlier outermost calls used: each call gets the record limit less that, and the rest of the transaction CPU limit
  read again before the call. Else each hook of an op gets the full record limit.
- `run_before_commit` keeps `used` per collection as wall time (`spent`, from `w.timer`). It becomes the CPU of each
  call, so `call_hook` gives the call's CPU to its caller (for example `Result<(HookReply, Duration), WriteError>`).
- `write_error(error, limit, collection)` (`session.rs`, also used by `pool.rs`) takes one limit. With
  `Timeout(TimeoutKind)` it takes the CPU limit and the wall limit, and picks one by the kind.
- `call_hook`: refuses before the call when the CPU budget is zero or the wall end is past; adds `HookOutcome::cpu` of
  an outermost call to `HookClock::used`, and the call's wall time (timer clock) to a new `HookClock::wall`; maps
  `Timeout(Cpu)` and `Timeout(Wall)` (ruling 7). `TxScope` ends and raw SQL use the wall end (ruling 9).
- Transitional lease (this task only; Task 3 replaces it): `Lease::call` waits to `deadline.wall` capped by the CPU
  budget as a wall time (the old behavior), and reports `cpu` as the wall time of the call on the pool's timer (so the
  tests that move the timer keep their outcome). `Lease::call_target` (migration data step) keeps a wall deadline
  only (`cpu: None`). Guards in `pool.rs` adapt
  to the new API with the old behavior. So each commit compiles and the old tests pass.
- Tests in `crates/ferrobase-data/tests` with a scripted session that reports a chosen `cpu` and moves the test timer:
  a hook whose wall time passes the record limit but whose CPU does not passes; a hook whose reported CPU passes the
  record limit fails `hook_timeout` with `record` (the session gets a budget equal to the record limit); the CPU sum of
  a batch passes the transaction limit (`transaction`); the wall sum passes the wall limit (`hook_wall`); the commit
  limit counts CPU; the deadline a session gets has `cpu` = the earliest CPU limit and `wall` = the earliest wall end.
  Existing tests that moved the timer inside a session to use up a limit now report CPU; keep each test's intent and
  name the changed tests in the report.

## Task 3: the engine and the lease count CPU; the guards count CPU

Files: `crates/ferrobase-js/src/{engine.rs,runtime.rs,lease.rs,pool.rs,call.rs,lib.rs,shared.rs}` and their tests
(`shared.rs` matches `TimeoutOf` exhaustively at its `CallError::Timeout` reasons; `CallStart` literals are also in
`shared.rs`, `runtime.rs`, `examples/call_load.rs` and `tests/support/mod.rs`; a shared call gives `cpu: None`).

- `CallStart` gets `cpu: Option<Duration>` (the budget). The engine keeps `cpu_end` for the outermost call of a chain
  (ruling 8), `Fired::Cpu` and `TimeoutOf::Cpu`. A `None` read of the CPU clock counts wall time for that call.
- Charge (ruling 2): the lease measures the writer thread's CPU around each serve with the pool's timer, takes off the
  charges of nested serves, and sends the charge with the answer; the engine takes it off `cpu_end` of the chain's top.
- The end of a call carries the CPU it used (runtime turns plus charges); `Lease::call` returns it in `HookOutcome`.
  The lease's wait ends at `deadline.wall` only (`Waited::Deadline` = `Timeout(Wall)`); `TimeoutOf::Cpu` =
  `Timeout(Cpu)`; a wall end in the engine (`Fired::Call`) = `Timeout(Wall)`.
- Turn-edge checks (ruling 8), so a call that only makes requests still ends.
- Guards (`Pool::guard_ending`): per op a CPU budget of `guard_limits.guard`, less what the guards of the op used; per
  batch a CPU sum of `guard_limits.transaction` and a wall sum of `guard_limits.wall`, capped by the call end of
  `guard_until`. Limits `guard`, `guard_batch`, `hook_wall`.
- A test counter (feature `test-support`) of the CPU reads of the interrupt handler.
- Tests (`crates/ferrobase-js/tests`): a CPU-bound hook (`for(;;){}`) with `SystemTimer` and a record limit of 20 ms
  ends `Timeout(Cpu)`; a hook that waits at a `__test` gate while the test timer moves the wall clock past the record
  limit (not past the wall limit) ends OK; the same past the wall limit ends `Timeout(Wall)`; a hook that waits at a gate
  while the test moves the CPU clock of the serving thread (`advance_cpu_of` with the name of the thread that calls
  `Lease::call`; the gate `wait:<name>` blocks inside `Lease::serve`, on that thread) past the budget ends `Timeout(Cpu)`
  (the charge); a nested write charges once (a test that would fail with a double charge); a short hook makes zero CPU
  reads in the interrupt handler; a CPU-bound guard ends `guard`; a guard that waits off-CPU past the guard limit ends
  OK. Update each existing test that relied on the old wall behavior; keep its intent.

## Task 4: the setting `hookWallLimitMs`

Files: `crates/ferrobase/src/{server_code_settings.rs,config_command.rs,lib.rs}`, `crates/ferrobase/tests/settings.rs`,
README limits table.

- `--hook-wall-limit-ms` / `serverCode.hookWallLimitMs`, default: the transaction limit for hooks (5,000 with defaults), at least 1, the same layer rules as
  `--transaction-hook-limit-ms`. Into `HookLimits::wall` and the guard limits. Refuse a start where it is below
  `transactionHookLimitMs` (ruling 5). The startup log line of the limits names it.
- Tests: the default, the flag, the config key, the refusal.

## Task 5: the spec and the README

- Spec 8.7: what the limits count (ruling 2), the wall limit for hooks, the error, the held clock, the worst-case table
  (5 s wall of hook time, unchanged). Spec 8.9: guards. Close the open item about wall time near the record-limit bullet if it is
  on main; else note the change in the section. Section 13: the settings table (near the `--hook-limit-ms` row) gets
  the new row and says CPU time. Section 14 codes if it lists limits. Section 18, decision 5 says "Each is wall time":
  change it, with the date. Add the rulings to section 18.1 if that is where rulings go.
- README: the limits table rows say "CPU time" and the new row; the paragraph "When a hook passes its limit".
- The load limit (ruling 14): spec section 7 (where the load limit is), section 13 row, README row of
  `--runtime-load-limit-ms`. Task 5 runs after Task 6.

## Task 6: the load limit counts CPU time from the entry module

Files: `crates/ferrobase-js/src/engine.rs` (`Unit::load`, the reload of `start_write`, `arm`, the `running` end),
`crates/ferrobase-js/tests/native_loops.rs`, the load tests (`crates/ferrobase-js/tests/load.rs`).

- Ruling 14. Use the CPU end and the cheap check of Task 3 (ruling 8) for the load end too.
- Tests: a load whose `start_runtime` part is slow on the wall clock still loads (a test timer moves the wall clock
  past the load limit during the glue step, or an equal seam). A CPU-bound load (`for(;;){}` in the entry module) with
  `SystemTimer` ends `timeout`. A load that waits off-CPU past the load limit but under the backstop loads (test timer).
- `a_load_in_a_native_loop_past_the_limit_abandons_the_thread`: make it independent of the machine load. The part
  before the native loop uses microseconds of CPU, so the CPU limit cannot end it. Give it a load limit whose backstop
  is large against a scheduling delay (for example 500 ms, so the backstop is 1 s). Keep the assertion
  `RESULT timeout 1`. A comment says why the result does not depend on the load. Correct the note on the cost of one
  row of the table test.

## SDD ledger

| # | Date | Entry |
|---|---|---|
| 1 | 2026-12-22 | Rulings 1-11 above, by the lane controller. |
| 4 | 2026-12-22 | Owner (via coordinator): add the load limit to the scope (ruling 14, Task 6). Order: 1, 2, 3, 4, 6, 5. |
| 3 | 2026-12-22 | Owner (via coordinator): accepted 1-2, 4-5 of the sent items; the wall limit default equals the transaction hook limit (5 s), so the worst writer hold stays 5 s. Record in the spec. |
| 2 | 2026-12-22 | Fact-check pass: facts corrected; rulings 5 (default follows the transaction limit), 6 (JS reason), 11 (advance moves runtime CPU only), 12, 13 added. Small differences of the CPU and monotonic clocks (µs) accepted. |
