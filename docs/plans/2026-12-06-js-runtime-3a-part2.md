# JS Runtime Part 3a, Plan 2 of 2: After Hooks, Jobs, the Log, the Swap, the Apps and the Fault Proofs

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**The state of this plan (2026-12-07).** No task of this plan is built. The owner decided the pool model on 2026-12-07: the hybrid, with a runtime for each call on the shared threads (spec sections 7.1 to 7.8 and 18.1; a context for each call was the first decision of that day and was replaced). Tasks 1, 2, 3, 4, 6, 7, 10 and 11 were changed for the hybrid; Tasks 5, 8 and 9 have small changes. For a runtime for each call, the tests A10, R8, R10, G8, F10 and F12, the settings of Task 6 and the measurement of Task 8 were written again: the memory limit of a call ends only that call, and a test that needs each call of a thread to end makes the thread end with `__test.panic()`. The section "The pool model is decided" says what changed. Plan 1's section "Pre-flight scan" has each pair of tasks of the two plans that share a file or an interface.

**This plan is the second of two.** Part 3a has 31 tasks (20 in plan 1, 11 in this plan), which is too many for one plan. Plan 1 (`docs/plans/2026-12-06-js-runtime-3a.md`) made the pool, the server bundle, the database primitive, the `guard`, `before` and `beforeCommit` hooks and protocol version 6. This plan adds all that runs after a commit or outside a write. It starts only when each task of plan 1 is merged. An executor reads plan 1's sections "Global Constraints", "Decisions of this plan" and "Names that the tasks share" first: they bind here too.

**Goal:** `after` hooks and jobs run on the shared threads of the pool, each in a runtime of its own, each call of server code has a span and a mapped stack trace, `serve` has its settings and reloads on `SIGHUP`, and two apps and a set of fault tests prove part 3a.

**Architecture:** A second listener of `Options::on_commit` puts one run in the pool's backlog for each change that has an `after` hook. Jobs are rows of the table `_jobs` in the main database; an enqueue inside a transaction is a `TxRequest`, and one runner task claims a job with a writer command. An `after` run and a job are top-level calls on a shared thread: each takes a place (`Pool::place`) and runs through `Place::run`, in its own JS runtime with its own memory limit. A record write of such a call that has hooks takes a write runtime for them (a server session of plan 1, Task 12D). Each call carries a `TraceContext`, and the runtime thread enters it at each turn of the call, so an event of server code is inside the span of its hook, its `write` and its `connection`. `Pool::swap` loads a new generation, with its write runtimes and its shared threads, beside the old one.

**Tech Stack:** As plan 1; in addition `tracing-subscriber` with its `json` feature, `oxc_sourcemap` =9.0.0 in `ferrobase-js` (if Task 1 of plan 1 confirmed it), `tokio::signal::unix`.

**Spec:** `docs/specs/2026-12-06-js-runtime-3-design.md` (binding), sections 6.8, 7.5 to 7.7, 9.4, 11, 12, 13 and 16.3 to 16.5. The facts: `docs/plans/2026-12-06-js-runtime-3a-facts.md`.

## Global Constraints

The section "Global Constraints" of plan 1 applies, line for line. The lines that an executor of this plan breaks most easily:

- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. A command of this plan that shows only `CARGO_HOME=$HOME/code/vendor/cargo cargo …` is run with the two `CARGO_PROFILE_…` values too (a release build does not need them). No `RUSTFLAGS`. pnpm or npm, never Bun. Playwright runs with `FERROBASE_E2E_PORT=4300`.
- Test first. A failing check is fixed at its root cause: never a second run, a larger time-out, a serial run or a skip.
- **Test rules, for each task of this plan.** No test asserts an upper bound on elapsed time. No test polls with a deadline. No test sleeps. A test waits on an event: `Pool::settled()`, `Jobs::idle()`, `Pool::wait_for_counts`, a commit, a frame, a log event or a gate that the test opens. Time in a job test is a `TestClock`; the test moves it. A time limit is a small setting with code that never ends, or an injected timer (`HookTimer`, `Pool::start_with_timer`). A hang guard is a failure path only. No backward compatibility is needed: nothing is live.
- A check that passes because a step did not run is a failed check: a test of "the run never happens" also proves that the run can happen (the same test, or its twin, sees the run when the fault is absent).
- Each fault test names, in its doc comment, the mutation of the production code that makes it fail. The implementer applies the mutation one time by hand, sees the failure, reverts it, and writes the result in the commit message body.
- SQL text is never built from a variable value. The statements of `_jobs` are constants with bound values.
- No `unwrap()`, `expect()` or `#[allow]` on a production path. A span and an event of the runtime hold names, ids, counts and codes, never a field value of a record.
- The last commands of each task: `cargo test` for the touched crates; `cargo fmt --all --check`; `cargo clippy --workspace --all-targets <features> -- -D warnings` (`CARGO_BUILD_WARNINGS` is not a Cargo setting: only `-D warnings` after `--` denies the warnings); for `client/`, `example/` and `e2e/` changes their `tsc`, vitest and Playwright runs.
- Documents and messages in Simplified Technical English. No AI tool in a commit message. Do not push. An implementer dispatches no subagent.

## Decisions of this plan

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| E1 | `Clock` gets `fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>>`. `ferrobase-data` gets `tokio` (the feature `sync` and `time` only) as a dependency. `SystemClock` uses `tokio::time::sleep`; `TestClock` resolves each waiter whose time is reached when the test calls `advance`. | Spec 11.3: the runner waits through the clock of `Options`. | A new dependency edge of the data core. It is already in the build of each crate that uses the data core. |
| E2 | The job runner is `ferrobase_js::Jobs` (it needs the pool). The table, the enqueue, the claim and the end of a run are in `ferrobase-data` (`jobs.rs`), as writer commands. | Spec 10.1: `ferrobase-js` has no SQLite dependency. | None. |
| E3 | The test support for log events is a new crate, `crates/ferrobase-testlog`, with the API of `omnidoc-testlog` (`capture`, `Captured { events }`, an event with its fields and its span list). The small collectors that plan 1 put in `tests/support` are replaced. | Four crates need it; a `tests/support` file cannot be shared between crates without `#[path]` chains. | One more crate in the workspace. |
| E4 | `jobs.enqueue` checks at the call: `name` is a defined job (`unknown_job`); `payload` passes the strict JSON writer of plan 1's Task 13 and is at most 256 KiB (`invalid_row`, with the message `the payload of a job must be JSON`, no `field`); `delay` is a finite number from 0 to 30 days in ms and `key` is a string of 1 to 255 bytes, else a `TypeError` (plan 1, D6). | Spec 11.2 says "must be JSON" and gives no code. Review Focus 2 and 5. | An app that passes a `Date` as `delay` gets a `TypeError`. |
| E5 | `extra` of a log call that JSON cannot write (a cycle, a `bigint`) is logged as the text `"[not JSON: <reason>]"`, and the event gets `extra_invalid = true`. The log call does not throw. | Spec 12.2: a log call never changes the result of the call that makes it. | None. |
| E6 | A second `SIGHUP` that arrives while a reload runs is kept as one pending reload: when the running reload ends, one more reload runs. More signals in that time join it. Reloads never run at the same time. | Review Focus 1. A build takes seconds. | A burst of signals costs two builds, not one. |
| E7 | An `after` hook starts a new hook chain: its writes are at `origin.depth + 1` of the commit that fired it, and a commit at a depth above the limit fires no `after` hook and logs the `error` event `after_hook_depth` with the chain. | Spec 8.8 gives one depth for a chain; without it an `after` hook that writes its own collection runs for ever. Review Focus 4. | A legal chain of 9 `after` hooks stops. The setting `--hook-depth` raises it. |
| E8 | The boards fixture is at `crates/ferrobase-js/tests/fixtures/boards` (spec 16.3). Its tests are in `crates/ferrobase/tests/boards.rs`, which builds it (plan 1, D9). | The spec names the path; the crate that can build TypeScript is `ferrobase`. | None. |
| E9 | The harness of plan 1's Task 1 (`crates/ferrobase-js/examples/pool_model/`) is deleted in Task 11. Its numbers stay in the spec and in the facts file. The tests of subjects 4 and 5 move, for the hybrid, to `crates/ferrobase-js/tests/pool_model.rs` in Task 10. The example `call_load` of plan 1's Task 12C stays: it is the tool for the cost of a runtime for a call. | Spec 7.8: throwaway. Spec 16.1: the tests of subjects 4 and 5 stay. | None. |
| E10 | An enqueue counts as a change of its transaction. A transaction that enqueued a job commits, takes a sequence number and publishes a `Commit`, also when it changed no record (spec 10.4; spec 18.1, X1). An enqueue outside a transaction is its own small transaction on `_jobs` only, with no sequence number. | The built rule "no net change, no commit" (`has_net_change`) reads only the change capture, which ignores `_jobs`: a transaction that only enqueues would roll back and lose the job (the ledger's note). | One sequence number and one `commit` frame with no change for each such transaction. The other choice (a commit with no number) needs a second commit path, and it is wrong when record changes that cancel out are in the same transaction. |
| E11 | The settings type of the binary is `ServerCodeSettings` (the field `Settings::server_code`). It is not named `RuntimeSettings`. | `ferrobase_js::RuntimeSettings` (the limits of one runtime) is built and public (spec 13; spec 18.1, X2). | A rename. |
| E12 | A job permit and an `after` run each hold a place on a shared thread, not a thread. `JobSettings::concurrency` is 4 for each shared thread by default (`JobSettings::for_pool`). A run that reaches the memory limit of its own runtime fails alone. A run that the end of its thread ends (a panic in a primitive, a thread that ended or was abandoned) is a failed attempt of a job, and a lost run of an `after` hook. | The owner's decisions of 2026-12-07 (spec 18.1: A, A2, Q2, Q12, Q18). | A job can reach `failed` after 5 ends of its thread that it did not cause; the memory of another job is no such cause. |

## Review Focus

Each line names an input that the spec implies and that no proof of spec section 16 covers. The task in brackets has its test.

1. **A second `SIGHUP` while a reload builds.** Two signals in a row: the reloads run one after the other, the last build is the one that serves, and the site and the pool always have one build id. [Task 7, test S5]
2. **A job payload that is not JSON.** A function, a `bigint`, a cycle or 300 KiB of text: `jobs.enqueue` throws before a row is written; inside a hook, the hook can catch it and the write goes on. [Task 2, test E6]
3. **`log` with an `extra` that is cyclic or very large.** The call returns, the hook's result does not change, and the event has `extra_invalid = true` or `extra_cut = true` and at most 8 KiB of text. [Task 4, test G4]
4. **An `after` hook that writes its own collection.** The chain stops at the depth limit with one `error` event that names the chain; the pool settles; no run is left. [Task 1, test A7]
5. **A `delay` that is negative, `NaN` or very large.** `jobs.enqueue` throws a `TypeError` that names `delay`; no row is written; a `delay` of 0 and of 30 days pass. [Task 2, test E7]

## The pool model is decided

The owner chose the hybrid with a runtime for each call on the shared threads on 2026-12-07 (spec 7.8 and 18.1). Plan 1's section of the same name has the words (a write runtime, a shared thread, a call runtime, a place, a server session, a turn, a kept runtime). What it means for each task of this plan:

| Task | What the hybrid changes |
|---|---|
| 1 | An `after` run takes a place of the class `After` and runs through `Place::run`. No OS thread blocks for a run. A run whose thread ends is lost, with the `error` event `after_hook_lost`; a run that reaches the memory limit of its runtime fails alone, as one that throws |
| 2 | Not from the hybrid: an enqueue counts as a change (E10) |
| 3 | A job permit is a place. The job context is `{ payload, job: { id, name, attempt }, db }`. The end of a shared thread is a failed attempt of each started job of the thread (test R8); the memory limit is a failed attempt of the one job that reached it (test R10). The turn limit is a time-out of a job |
| 4 | `CallStart` gets `trace`; the span of a call is entered at each turn. The outcomes `recreated` and `abandoned`, and `reason` (test G6) |
| 5 | The map belongs to a generation, not to a kind of runtime: no change of its rules. `start_built` takes the `PoolSettings` of plan 1's Task 12 |
| 6 | 25 flags; the type is `ServerCodeSettings` (E11) |
| 7 | A generation has the two kinds of runtime. A server session of a call of an old generation takes a write runtime of the current generation |
| 8, 9 | They use the API of spec section 6 only. Task 8 runs the measurement of plan 1's Task 12C again with the real example bundle |
| 10 | Five new faults (F9, F10, F10b, F11, F12); the memory limit of a call ends only that call, and the end of a thread has its own fault (F10b); the pool model tests are those of the hybrid with a runtime for each call; 15 mutation results |
| 11 | The README names the two kinds of runtime, the 25 flags and `--wal-ceiling-mb`; the overall design gets rows 17 and 18 of spec section 17 |

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-js/src/after.rs`; `crates/ferrobase-js/tests/after.rs` | `crates/ferrobase-js/src/{pool.rs,queue.rs,shared.rs,server_module.js,lib.rs}`; `crates/ferrobase/src/lib.rs` (the listener); `crates/ferrobase-sync/src/test_support.rs` |
| 2 | `crates/ferrobase-data/src/jobs.rs`; `crates/ferrobase-data/tests/jobs_table.rs` | `crates/ferrobase-data/src/{database.rs,session.rs,tx.rs,raw_sql.rs,lib.rs}`; `crates/ferrobase-data/tests/{transaction.rs,raw_sql.rs}`; `crates/ferrobase-js/src/{primitives.rs,lease.rs,server_module.js}`; `crates/ferrobase-js/tests/primitives.rs` |
| 2B | `crates/ferrobase-js/tests/job_keys.rs` | `crates/ferrobase-data/src/{database.rs,tx.rs,write_key.rs,session.rs}`; `crates/ferrobase-js/src/{primitives.rs,shared.rs,pool.rs,server_module.js}`; `client/src/server.d.ts`; the spec (10.4, 11.4) |
| 3 | `crates/ferrobase-js/src/jobs.rs`; `crates/ferrobase-js/tests/jobs.rs` | `crates/ferrobase-data/src/{database.rs,jobs.rs}` (the claim, the clock, the trim); `crates/ferrobase-sync/src/test_support.rs` (`TestClock`); `crates/ferrobase/src/lib.rs` |
| 4 | `crates/ferrobase-testlog/{Cargo.toml,src/lib.rs}`; `crates/ferrobase-js/src/trace.rs`; `crates/ferrobase-js/tests/logging.rs`; `crates/ferrobase-sync/tests/logging.rs` | `Cargo.toml` (the member); `crates/ferrobase-js/src/{call.rs,engine.rs,lease.rs,shared.rs,after.rs,jobs.rs,server_module.js}`; the `tests/support` collectors of plan 1 |
| 5 | `crates/ferrobase-js/src/stack.rs`; `crates/ferrobase/tests/stack_traces.rs`, `crates/ferrobase/tests/fixtures/stack/` | `crates/ferrobase-js/{Cargo.toml,src/pool.rs,src/table.rs,src/jobs.rs,src/error.rs}` |
| 6 | `crates/ferrobase/tests/settings.rs` | `crates/ferrobase/src/{lib.rs,main.rs}`; `Cargo.toml` (`tracing-subscriber` `json`) |
| 7 | `crates/ferrobase-js/tests/swap.rs`; `crates/ferrobase/src/reload.rs`; `crates/ferrobase/tests/reload.rs` | `crates/ferrobase-js/src/pool.rs`; `crates/ferrobase/src/{lib.rs,static_files.rs}`; `crates/ferrobase-sync/src/server.rs` (the bundle id of the hub) |
| 8 | `e2e/server-code.spec.ts` | `example/server/index.ts`, `example/packages/notes/schema.ts` (a `noteCount` field), `example/app/**` (the field error), `example/migrations/` |
| 9 | `crates/ferrobase-js/tests/fixtures/boards/**`; `crates/ferrobase/tests/boards.rs` | — |
| 10 | `crates/ferrobase/tests/faults.rs`, `crates/ferrobase/tests/jobs_property.rs`, `crates/ferrobase-js/tests/pool_model.rs` | — |
| 11 | — | `.github/workflows/ci.yml`, `README.md`, `client/README.md`, `docs/specs/2026-11-30-ferrobase-design.md` (the changes of spec section 17), `crates/ferrobase/tests/readme.rs`; deletes `crates/ferrobase-js/examples/pool_model/` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `Pool::after_listener(self: &Arc<Self>) -> impl Fn(Arc<Commit>) + Send`, `Pool::settled()`, `AfterRun` | Task 1 | 3, 4, 7, 8, 9, 10 |
| `NewJob`, `ClaimedJob`, `JobEnd`, `TxRequest::Enqueue`, `TxReply::Enqueued(String)`, `Database::{enqueue_job, claim_job, end_job, recover_jobs, next_job_at}`, `MAX_JOB_PAYLOAD` | Task 2 (enqueue), Task 3 (the rest) | 3, 5, 10 |
| `JobWriteKey`, `Database::write_job_unless_gone`, `TopCall::job`, `Pool::run_job_for_tests` | Task 2B | 3, 10 |
| `Clock::sleep_until`, `TestClock::advance` | Task 3 | 10 |
| `Jobs`, `Jobs::start`, `Jobs::idle()`, `JobSettings` | Task 3 | 6, 7, 8, 9, 10 |
| `ferrobase_testlog::{capture, Captured, Event}` | Task 4 | 5, 6, 7, 9, 10 |
| `TraceContext { dispatch, span }`, `TraceContext::capture()`, `run(f)` | Task 4 | 5 |
| `StackMap`, `StackMap::parse(map: &str)`, `map_stack(&self, stack: &str) -> String`, `map_position(&self, position: &str) -> String` | Task 5 | 9, 10 |
| `ServerCodeSettings` (of `crates/ferrobase/src/lib.rs`; the field `Settings::server_code`), `LogFormat` | Task 6 | 7 |
| `CallStart::trace` (a new field of plan 1's type), `JobSettings::for_pool` | Task 4; Task 3 | 5, 10 |
| `Pool::swap(&self, bundle: Bundle) -> Result<(), PoolError>`, `Pool::generation()`, `reload::Reloader` | Task 7 | 10 |
| `tests/common/server_code.rs`: `start_built(app: &Path, settings) -> Built { server, pool, jobs, clock }` (builds a fixture app in process and starts a `TestServer` on it) | Task 5 | 9, 10 |

Names of plan 1 that this plan uses with no change: `HookSession`, `TxServer`, `TxRequest`, `TxReply`, `DbError`, `Origin`, `Operation`, `HookTable`, `HookLimits`, `Authority`, `Database::write_keyed_with`, `Database::transaction`, `Bundle`, `Registrations`, `start_with_pool`, `Change::by_record`, `Commit::origin`; of plan 1's Task 11W: `Durability`, `Database::close`; of Task 12B: `CallTarget`, `CallStart`, `RuntimeKind`; of Task 12: `Pool`, `PoolSettings` (`write_runtimes`, `shared_threads`, `shared_call_memory_bytes`, `shared_thread_memory_bytes`, `places_of_a_thread()`, `turn_limit`, `idle_runtimes`, `call_limit`, `queue_limit`, `queue_wait`, `server_sessions`, `after_backlog`, `after_calls`, `guard_limits`, `runtime`), `PoolCounts` (`free_write`, `waiting_sessions`, `server_sessions`, `waiting_server_sessions`, `shared_calls`, `waiting_calls`, `after_running`, `after_queued`, `write_recreations`, `shared_recreations`, `abandoned`), `Pool::wait_for_counts`, `Lease`; of Task 12C: `Class { After, Job }`, `Pool::place(class) -> Option<Place>`, `Place::run(TopCall) -> Result<String, CallError>`, `TopCall { target, input, origin, limit }`, `CallError`, `CallError::{outcome, reason}`, `Pool::run_for_tests`; of Task 12D: `Pool::server_session`; of Task 13: `serve_outside`, `CallScope`. `Pool::lease(Class)`, `Lease::nested`, `PoolSettings::size`, `PoolSettings::{shared_runtimes, shared_calls, shared_memory_bytes, idle_contexts}`, `CallError::Recreated("out_of_memory")` and `counts().recreations` do not exist. Of Task 12B also: `kept_runtimes()`, and the test native `__test.panic()` (feature `test-support`), which ends the shared thread of its call.

A task that finds an earlier interface wrong stops and reports. It does not change the interface alone.

## Where each part of the spec is

| Spec section | Task |
|---|---|
| 6.8 (`jobs.enqueue`, `log`) | 2, 4 |
| 7.4 (the memory limit ends one call; the end of a shared thread ends an `after` run and a job; the outcomes) | 1 (`after_hook_lost`), 3 (a failed attempt), 4 (the outcomes of the span), 10 (the faults) |
| 7.5 (the `after` backlog and its share of the places; the job permit and its place) | 1, 3 |
| 10.4 (an enqueue is a change) | 2 |
| 7.6 (the swap, `SIGHUP`, `schema_changed`) | 7 |
| 7.7 (`Pool::settled`) | 1 |
| 9.4 (`after`) | 1 |
| 11.1, 11.2 (the table, enqueue) | 2 |
| 11.3, 11.4, 11.5, 11.6 (the runner, retries, the stop, `Jobs::idle`) | 3; the swap of 11.5 in 7 |
| 8.9, 11.4 (a job is at-least-once; the write keys of a job run) | 2B |
| 12.2 items 1 to 6, 8 (the log API, spans, the request id, threads, levels, tests) | 4 |
| 12.2 item 7 (JSON output) | 6 |
| 12.3 (stack traces) | 5 |
| 13 (limits and settings) | 6 |
| 16.1 (the swap; the source map; the `after` backlog; the pool model tests) | 7; 5; 1; 10 |
| 16.3 (the example, the boards fixture) | 8, 9 (the build fixtures are in plan 1, Tasks 3 and 5) |
| 16.4 (fault tests) | 10 |
| 16.5 (logging) | 4 |
| 17 (changes to the overall design) | 11 |

---

### Task 1: `after` hooks

**The base** (plan 1, "After the last task", item 2; checked on 2026-12-10 at the end of plan 1 by
`crates/ferrobase-js/tests/primitives.rs::the_base_of_plan_2_an_after_hook_loads_and_does_not_run_and_enqueue_is_unavailable`):
1. A bundle with an `after` hook and a job loads.
2. The `after` hook does not run: a client write and a write of a job each commit, and the row that the hook would
   write is absent.
3. `jobs.enqueue` in a job throws `unavailable_here`.

Change that test in this task (fact 2 becomes false) and in Task 2 (fact 3 becomes false).

**Files:**
- Create: `crates/ferrobase-js/src/after.rs`; `crates/ferrobase-js/tests/after.rs`
- Modify: `crates/ferrobase-js/src/pool.rs`, `queue.rs`, `shared.rs` (the counts `after_running` and `after_queued`), `server_module.js`, `lib.rs`; `crates/ferrobase/src/lib.rs`; `crates/ferrobase-sync/src/test_support.rs` (`start_with_pool` installs the listener)

**Interfaces:**
- Consumes: `Commit { seq, changes, origin }`, `Change { collection, old, new, by_record }`, `HookTable::after` (plan 1, Tasks 7 and 9); `Pool::place(self: &Arc<Self>, class: Class) -> Option<Place>` with `Class::After`, `Place::run(self, call: TopCall) -> Result<String, CallError>`, `TopCall { target, input, origin, limit }`, `CallTarget::After { index }`, `CallError`, `CallError::{outcome, reason}` (plan 1, Tasks 12B and 12C); `PoolSettings::{after_backlog, after_calls, call_limit}`, `PoolCounts::{after_running, after_queued}`, `Pool::wait_for_counts` (plan 1, Task 12); `serve_outside` (plan 1, Task 13: it serves the global `db` of the run; a hooked write of the run takes a server session). `Pool::lease` is not used: an `after` run never holds a write runtime, except as a server session of its own write.
- Produces:

```rust
/// One `after` hook call that waits or runs.
pub(crate) struct AfterRun { pub index: usize, pub collection: CollectionName, pub operation: Operation, pub record: Row, pub old: Option<Row>, pub seq: u64, pub origin: Origin }
impl Pool {
    /// The listener for `Options::on_commit`. It puts the runs of a commit in the backlog and returns; it never waits.
    pub fn after_listener(self: &Arc<Self>) -> impl Fn(Arc<Commit>) + Send + 'static;
    /// Resolves when no `after` run is queued or running.
    pub fn settled(&self) -> impl Future<Output = ()> + Send + 'static;
}
```

**Rules:**
- The base (plan 1, "After the last task", item 2): an `after` registration loads and does not run. This task makes it run.
- `serve` and `start_with_pool` compose the two listeners in one closure: the hub's first, then the pool's. `Options::on_commit` keeps its type.
- For each change of the commit with `by_record` true, and each hook index of `after[(collection, operation)]`, one `AfterRun`. The operation of a change: `old` absent → create; `new` absent → delete; else update. `record` is the new row, or for a delete the old row.
- A commit whose `origin.depth` is at or above `HookLimits::depth` makes no run and logs `after_hook_depth` (E7). Else the run's origin is the commit's origin with `depth + 1`, the same `request_id` and the same `caller`.
- The backlog is a bounded `VecDeque` under the pool's queue lock. A run beyond `after_backlog` is dropped with the `error` event `after_hook_dropped` (fields `collection`, `operation`, `seq`).
- One dispatcher task of the pool (on the small tokio runtime of the pool's own thread, which plan 1's Task 12C made for the watchdog) takes a run from the backlog, awaits `pool.place(Class::After)`, and spawns `place.run(TopCall { target: CallTarget::After { index }, input, origin, limit: call_limit })`. `input` is the JSON text of `{ record, old, user, seq }`; the engine adds `db`, the global `db` (plan 1, Task 12B). No OS thread blocks for a run. At most `after_calls` runs hold a place at one time (the cap of the class `After`); the rest wait in the backlog.
- A throw, a time-out (`call`, `turn` or `load`) or the memory limit: one `error` event with the collection, the operation, `seq`, `outcome` and `reason`; no retry; the write stays. A rejection thrown in an `after` hook is an error like any other throw.
- **A run that the end of its thread ends is lost (spec 7.4, 9.4).** A run whose result is `CallError::OutOfMemory` is a run that failed by itself: one `error` event with `outcome = "out_of_memory"`, as for a throw, and no `after_hook_lost`. A run whose result is `CallError::Recreated(reason)` or `CallError::Abandoned` gets one `error` event `after_hook_lost` with the collection, the operation, `seq` and the reason (`abandoned` for `Abandoned`). No retry. `settled()` counts such a run as ended.
- `settled()` resolves when the backlog is empty and no run is in flight (a `tokio::sync::watch` of the count). `PoolCounts::after_queued` is the length of the backlog; `after_running` is the number of runs that hold a place.
- Dropping the `Pool` ends the dispatcher task: a queued run is lost (spec 9.4).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/after.rs` (the helper `server(schema, bundle)` of plan 1's `tests/primitives.rs`, which now installs `pool.after_listener()`):

```rust
const BUNDLE: &str = r"
import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record, user, seq }) => {
    await db.create('notes/authors', { name: `${record.title}:${user.id}:${seq}`, user: user.id })
})
hooks.after('notes/notes', 'delete', async ({ record }) => {
    await db.create('notes/authors', { name: `deleted:${record.title}`, user: record.owner })
})
";

#[tokio::test]
async fn an_after_hook_runs_after_the_commit_with_record_user_and_seq() {
    let server = server(SCHEMA, BUNDLE);
    let written = server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    server.pool.settled().await;
    let authors = server.db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap();
    assert_eq!(authors.len(), 1);
    assert_eq!(authors[0]["name"], format!("first:{}:{}", test_id("alice"), written.seq));
}
```

  - A2 `the_write_result_does_not_wait_for_the_after_hook`: the hook waits at a gate (`__test.wait('hold')`); `server.write` returns `Ok` while the gate is closed (the test then opens it and awaits `settled()`; the order of the two events is the proof).
  - A3 `a_delete_gets_the_deleted_record_and_an_update_gets_old`.
  - A4 `a_run_beyond_the_backlog_is_dropped_with_its_event` — `after_backlog: 2`, `after_calls: 1`; four commits, each seen in `counts()` before the next (`after_running == 1`, then `after_queued == 1`, then `after_queued == 2`): the run of the first takes the one place and waits at a gate, the runs of the next two stay in the backlog, and the run of the fourth is beyond the backlog: one `error` event `after_hook_dropped` for each run beyond the backlog, with `seq`; each of the four writes returned `Ok`; after the gate opens and `settled()`, the count of runs that ran plus the count of dropped events is the count of commits. The test asserts the dropped count is above 0.
  - A5 `a_throw_and_a_timeout_keep_the_write_and_are_logged_with_no_retry` — `turn_limit: 30 ms` and `for (;;) {}`: the row is there; one `error` event with `outcome = "timeout"` and `reason = "turn"`. A second hook waits at a gate that the test never opens, with `call_limit: 30 ms`: `outcome = "timeout"`, `reason = "call"`. A third hook throws: `outcome = "error"`. Each hook writes one row at its start through `db.create` (module state does not last between two calls on a shared runtime): the table has exactly one such row for each hook, so no run was made again.
  - A6 `a_change_by_raw_sql_only_fires_no_after_hook_and_a_cascaded_row_fires_one`.
  - A7 (Review Focus 4) `an_after_hook_that_writes_its_own_collection_stops_at_the_depth_limit`: `hooks.after('notes/notes', 'create', ({ record }) => db.create('notes/notes', { ...record, id: newId() }))`. With `depth: 3`: after `settled()`, the table has exactly 4 notes (depths 0 to 3); one `error` event `after_hook_depth` whose `chain` holds `notes/notes` 4 times. Mutation: the depth not passed from the commit to the run → the test never settles and hangs at its hang guard.
  - A8 `runs_of_one_commit_can_run_at_the_same_time_on_one_shared_thread`: `shared_threads: 1`; two changes in one commit; each run waits at its own gate; `wait_for_counts(|c| c.after_running == 2)`; then the test opens the gates and awaits `settled()`.
  - A9 `a_dropped_pool_loses_its_queued_runs_and_the_row_stays` (the twin of the fault test of Task 10).
  - A10 `an_after_run_whose_thread_ends_is_lost_with_its_event_and_the_pool_settles`: `shared_threads: 1`; the `after` run of note 1 waits at a gate (`wait_for_counts(|c| c.after_running == 1)`); the `after` run of note 2 calls `__test.panic()`; `settled()` resolves with the gate still closed; the log has two `error` events `after_hook_lost` with `reason = "panic"`, one with the `seq` of note 1 and one with the `seq` of note 2; the two note rows are stored; `counts().shared_recreations == 1`. Mutation: a lost run is put back in the backlog → the run of note 1 runs again and waits at the gate, and `settled()` never resolves (hang guard).
  - A10b `an_after_run_that_fills_its_memory_fails_alone`: `shared_threads: 1`, `shared_call_memory_bytes: 16 MiB`; the `after` run of note 1 waits at a gate; the `after` run of note 2 fills memory: one `error` event of note 2 with `outcome = "out_of_memory"`; no `after_hook_lost` event; `counts().shared_recreations == 0`. The test opens the gate: the run of note 1 ends and writes its row (a `notes/authors` row through `db.create`), and `settled()` resolves. Mutation: the dispatcher reads `OutOfMemory` as a lost run → the log has `after_hook_lost`.
  - A11 `a_hooked_write_of_an_after_hook_takes_a_server_session`: the `after` hook of `notes/notes` creates a `notes/authors` row; `notes/authors` has a `before` hook that waits at a gate; `wait_for_counts(|c| c.server_sessions == 1)`; the test opens the gate; after `settled()` the author row is stored with the change of its hook.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test after` — Expected: a compile error (`settled` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js -p ferrobase-sync -p ferrobase --features ferrobase-js/test-support` — Expected: all pass. Apply the mutations of A7 and A10 one time each; see each test fail; revert.
- [ ] **Step 5: fmt, clippy, commit** `js: after hooks, with a bounded backlog and Pool::settled`.

### Task 2: The jobs table and `jobs.enqueue`

**Files:**
- Create: `crates/ferrobase-data/src/jobs.rs`; `crates/ferrobase-data/tests/jobs_table.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`open_writer_connection`, a writer command for an enqueue outside a transaction, the wake), `session.rs`, `tx.rs`, `lib.rs`; `crates/ferrobase-js/src/primitives.rs`, `server_module.js`; `crates/ferrobase-js/tests/primitives.rs`

**Interfaces:**
- Consumes: `TxScope`, `begin_batch`, `finish_batch`, `Batch` (`pub(crate) struct Batch { seq, deleted, clock, fatal }` and `Batch::new(seq)` in `database.rs`), `capture::has_net_change(feed: &Feed<'_>) -> bool` and its three uses for the commit decision (`write_batch` in `database.rs`: the check before `finish_batch`; `serve_transaction` in `tx.rs`: the arm `(Stop::Commit(reply), None) if !has_net_change(feed)`; `raw_sql.rs`: a raw statement, which cannot enqueue), `new_ulid`, `Origin`, `Registrations::jobs`; `hook_request` and `serve_outside` (plan 1, Task 13: the routes of a request of a hook and of a call on a shared runtime).
- **Test rules:** the rules of "Global Constraints"; a test of "no row" has its twin that makes the row.
- Produces:

```rust
pub const MAX_JOB_PAYLOAD: usize = 256 * 1024;
/// A job to enqueue. `payload` is JSON text.
#[derive(Debug, Clone, PartialEq)]
pub struct NewJob { pub name: String, pub payload: String, pub key: Option<String>, pub delay_ms: i64 }
// TxRequest::Enqueue(NewJob); TxReply::Enqueued(String)   — the id of the job, or of the waiting job with the same name and key
pub(crate) fn enqueue_on(conn: &Connection, job: &NewJob, origin: &Origin, now_ms: i64, id: &str) -> Result<String, DbError>;
impl Database {
    /// Enqueues a job in its own small write transaction.
    pub fn enqueue_job(&self, origin: &Origin, job: NewJob) -> Result<String, DbError>;
    /// A receiver that changes after each commit that added a job (for the runner).
    pub fn job_wake(&self) -> tokio::sync::watch::Receiver<u64>;
}
```

**Rules:**
- `open_writer_connection` runs the DDL of spec 11.1, copied exactly (the table, the index `_jobs_due`, the unique index `_jobs_key`).
- `enqueue_on`: `INSERT OR IGNORE INTO _jobs (id, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'waiting', 0, ?5, ?6, ?7, ?7)`; when no row was added (`changes() == 0`), `SELECT id FROM _jobs WHERE name = ?1 AND key = ?2 AND state = 'waiting'` gives the id to return. `run_at = now + delay`.
- The payload above `MAX_JOB_PAYLOAD` bytes is `DbError { code: "invalid_row", … }`.
- Inside a transaction the insert is part of it. `Batch` gets the field `jobs_added: usize`, which `TxRequest::Enqueue` raises when a row was added. After the commit the writer sends the wake when `jobs_added` is above 0. A rolled-back transaction leaves no row and sends no wake.
- **An enqueue counts as a change (E10; spec 10.4; the ledger's note).** `has_net_change` reads only the change capture, and the capture ignores `_jobs` (its name starts with `_`). So today a transaction that only enqueues has "no net change": it rolls back at its commit, and the job is lost. One new function, `commits(feed: &Feed<'_>, batch: &Batch) -> bool`, is `has_net_change(feed) || batch.jobs_added > 0`. It replaces `has_net_change` at the commit decision of `write_batch` and of `serve_transaction`. The condition that runs the `beforeCommit` hooks stays `has_net_change(feed)`: an enqueue changes no collection. A transaction that commits for its enqueue alone goes through `finish_batch` as each commit: it takes a sequence number, stamps what the capture holds, stores its write key when it has one, and publishes a `Commit` (with no change when the capture has none).
- An enqueue outside a transaction is a small write with no hook: it takes no server session, no sequence number, and it publishes no `Commit`.
- **An enqueue outside a transaction of a call has the claim of its request** (`Outside.claim`, `WriteClaim`; spec 8.9, "No write commits after the end of its call"). `Database::enqueue_job` takes `claim: Option<Arc<WriteClaim>>`: the writer takes it with `begin` before the insert and with `commit` before the commit of its small transaction. Test E9 `an_enqueue_of_a_call_that_ended_before_the_writer_reached_it_adds_no_row` (held limits, the writer held by a gated hook, the twin with no end adds the row) and E10 `an_enqueue_of_a_dropped_call_adds_no_row`. Inside a transaction the enqueue is part of the transaction and has no claim of its own.
- Inside a hook, `jobs.enqueue` goes to the lease loop (`hook_request` gives `TxRequest::Enqueue`). In a call on a shared thread it goes through `serve_outside`: to the `TxHandle` inside `db.transaction`, else to `Database::enqueue_job`.
- The raw-SQL authorizer of plan 1's Task 10 already refuses a write of `_jobs`: remove the hand-made table from that test's set-up, and from the set-up of `crates/ferrobase/tests/server_sql.rs` (`seeded`, plan 1's Task 15), which makes `_jobs` by hand for the same reason.
- JS: `jobs.enqueue(name, payload, { delay, key })` with the checks of E4, in the order: `name` (a string, else `TypeError`; defined, else `unknown_job`), `delay`, `key`, `payload`. At load it throws `unavailable_here`. In a guard it throws `unavailable_here` (a guard reads only). It is permitted in the writer scope: it goes to the transaction.

- [ ] **Step 1: Write the failing tests.**

`crates/ferrobase-data/tests/jobs_table.rs`:
  - `an_enqueue_in_a_transaction_exists_exactly_when_it_commits`: `TxHandle::request(Enqueue)` then drop → 0 rows; then again with `Commit` → 1 row with `state = 'waiting'`, `attempts = 0`, the origin's request id, and `run_at = now + delay` (a `TestClock`).
  - `a_second_enqueue_with_one_key_returns_the_first_id_while_the_first_waits` and `…makes_a_second_row_when_the_first_runs` (set the first to `running` with `with_writer`).
  - `two_jobs_with_no_key_are_two_rows`.
  - `a_payload_of_256_kib_passes_and_one_byte_more_is_refused`.
  - `a_transaction_that_only_enqueues_commits_its_job`: `TxHandle::request(Enqueue)` then `Commit`: the answer is `Committed(seq)` with the sequence number of before plus 1; `_jobs` has one row; `on_commit` got one `Commit` with that `seq` and no change; the wake came. Mutation: the commit decision asks only `has_net_change` → `_jobs` has 0 rows. Expected failure before the change of the commit decision (with `Enqueue` in place): 0 rows.
  - `a_batch_whose_hook_only_enqueues_and_whose_ops_cancel_out_commits_its_job` (`tests/hook_session.rs` form, with a scripted session): a batch that inserts a row and deletes it, with a `before` hook that sends `Enqueue`: `_jobs` has one row, and the write's answer has a new `seq`.
  - `an_enqueue_outside_a_transaction_does_not_raise_seq`: `Database::enqueue_job`: one row; `seq()` is the same; `on_commit` was not called.
  - `a_rolled_back_transaction_with_an_enqueue_leaves_no_row` (the twin): `Enqueue` then `Rollback`: 0 rows, the same `seq`, no `Commit`.
  - `a_commit_that_added_a_job_wakes_the_runner_and_a_rollback_does_not` (`job_wake().changed()`; for the roll-back, a later commit with a job is the event that ends the wait, and the receiver's value went up by exactly 1).

`crates/ferrobase-js/tests/primitives.rs` (add):
  - E1 `enqueue_in_a_before_hook_is_part_of_the_write`: the hook enqueues and then rejects → 0 rows; without the reject → 1 row.
  - E2 `enqueue_outside_a_transaction_returns_the_id` (a job through `Pool::run_for_tests`); E8 `a_job_step_that_only_enqueues_in_db_transaction_keeps_its_job` (a job whose `db.transaction` callback only calls `jobs.enqueue`: one `_jobs` row after the job ends); E3 `an_unknown_job_name_throws_unknown_job`; E4 `enqueue_at_load_and_in_a_guard_throws_unavailable_here`; E5 `enqueue_works_in_the_writer_scope`.
  - E6 (Review Focus 2) `a_payload_that_is_not_json_throws_before_a_row_is_written`:

```rust
#[test]
fn a_payload_that_is_not_json_throws_before_a_row_is_written() {
    let server = server(SCHEMA, r"
        import { hooks, jobs } from 'ferrobase:server'
        jobs.define('j', () => {})
        const cyclic = {}; cyclic.self = cyclic
        const bad = [() => {}, 10n, cyclic, 'x'.repeat(300 * 1024), new Date(0)]
        hooks.before('notes/notes', 'create', async ({ record }) => {
            const codes = []
            for (const payload of bad) {
                try { await jobs.enqueue('j', payload); codes.push('ok') } catch (error) { codes.push(error.code ?? error.name) }
            }
            record.title = codes.join(',')
        })
    ");
    let written = server.write(&alice(), vec![insert_note("n1", "x", "alice")]).unwrap();
    assert_eq!(written.records[0]["title"], "invalid_row,invalid_row,invalid_row,invalid_row,invalid_row");
    assert_eq!(server.job_rows().len(), 0);
}
```

  - E7 (Review Focus 5) `a_delay_that_is_negative_nan_or_too_large_is_a_type_error`: `-1`, `NaN`, `Infinity`, `31 * 86_400_000`, `'5'` → each `TypeError` whose message holds `delay`; `0` and `30 * 86_400_000` pass; the table has exactly 2 rows.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data --test jobs_table && CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test primitives` — Expected: a compile error (`NewJob` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data -p ferrobase-js --features ferrobase-js/test-support` — Expected: all pass. Apply the mutation of `a_transaction_that_only_enqueues_commits_its_job` one time; see the test fail; revert.
- [ ] **Step 5: fmt, clippy, commit** `data, js: the jobs table and jobs.enqueue`.

### Task 2B: Job write keys

**Owner decision, 2026-12-10.** A job is at-least-once (spec 8.9, 11.4): a step that ends at its limit after a write committed runs again. A write key for each write of a job run makes a run again get the stored answer of each write that already committed, so that write does nothing.

**Files:**
- Create: `crates/ferrobase-js/tests/job_keys.rs`
- Modify: `crates/ferrobase-data/src/{database.rs,tx.rs,write_key.rs,session.rs}`; `crates/ferrobase-js/src/{primitives.rs,shared.rs,pool.rs,server_module.js}`; `client/src/server.d.ts` (the `key` option); `docs/specs/2026-12-06-js-runtime-3-design.md` (sections 10.4 and 11.4)

**Interfaces:**
- Consumes: `Database::write_unless_gone` and `WriteClaim` (plan 1, the Task 14 fixes); `Database::transaction`, `TxRequest::Commit`; `begin_batch` (the key lookup), `store_refusal_for`, the `_writes` table and its trim; `WriteKey::parse`; `Place::attempt`, `Outside`, `CallScope` (plan 1, Tasks 12C and 13); the job id of Task 2 (`_jobs.id`).
- Produces:

```rust
// ferrobase-data
/// The key of one write of a job run: the job id and the write's order number in the run, or a key that the job gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobWriteKey { Order { job: String, number: u32 }, Own { job: String, key: WriteKey } }
impl JobWriteKey {
    /// The key that `_writes.key` stores: a fixed-length hash of the text `j<job id>-<number>` or `j<job id>-k-<key>`,
    /// written as a `WriteKey` (the SHA-256 of the text, the first 32 bytes in base64url with no padding: 43 characters
    /// of `[A-Za-z0-9_-]`, which `WriteKey::parse` takes). The user column is the empty text, which no user id can be.
    pub fn stored(&self) -> WriteKey;
}
impl Database {
    /// `write_unless_gone` with the key of a job write: the stored answer of the key, or the write and its key.
    pub fn write_job_unless_gone(&self, authority: &Authority, origin: Origin, key: JobWriteKey, ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>, claim: Arc<WriteClaim>) -> Result<Written, WriteError>;
}
// TxRequest::Commit gets the field `key: Option<JobWriteKey>`: the lookup is at the commit (the ops of a transaction
// are known only then); a stored key rolls the transaction back and answers `Committed(stored seq)`.
// ferrobase-js
// TopCall gets `job: Option<String>` (the job id; Task 3's runner sets it). The attempt keeps the order number of the run.
impl Pool { #[cfg(feature = "test-support")] pub async fn run_job_for_tests(self: &Arc<Self>, job: &str, name: &str, input: &str) -> Result<String, CallError>; }
```

**Rules:**
- **What is one write.** A record write outside a transaction (`db.create`, `db.update`, `db.delete`, `db.batch`, and the same of `db.as(user)`) is one write. A `db.transaction` is one write: its key is looked up at its commit. A write that a hook makes is part of the write of its hook, and has no key of its own. A raw write of `db.sql` outside a transaction has no key: the spec says that the job must make it safe to run again. A write of a job's own `after` hook is not part of the run.
- **The stored key is a hash** (a decision of plan 1's "Write claim" round, 2026-12-10). The text `j<job id>-k-<key>` is up to 94 bytes, above the 64 bytes of a `WriteKey`. A hash keeps one key type and one path for client keys and job keys: `begin_batch`, `store_refusal_for`, `stored_answer` and the trim take a `WriteKey` as they are, the `_writes` table and its checks do not change, and no second rule for a longer text is needed. The hash is SHA-256 (the crate already has `sha2` for the payload hash). A collision of two job keys is as likely as one of SHA-256; a job key cannot be a client key, because its user column is the empty text.
- **The order number.** The attempt of a call with a job id counts its writes from 0, in the order in which their requests come. A write with its own key does not take a number, so a write that only some runs make does not move the numbers of the others. A new attempt of the same call (a thread that ended before the call started, plan 1's `Attempt::NotStarted`) counts from 0 again.
- **A stored answer.** A key with a stored sequence number gives `Written { records: [] }` from the writer (as a client replay, plan 1 Task 14). The primitive then reads the records of the ops again with full authority (a delete gives `null`), so `db.create` returns the stored record. No guard, no hook and no commit runs for it. A key whose stored refusal is `rejected` throws the same rejection.
- **Another payload.** The key with another payload hash is `key_reused`, thrown in the job, with the message "this run of the job made another write at this place: a run must make its writes in the same order; give a write whose values depend on the time or on chance its own key". The job fails and retries by its rule (spec 11.4).
- **The job's own key.** `{ key }` in the last argument of a write (`db.create(address, record, { key })`, `db.update(address, id, set, { key })`, `db.delete(address, id, { key })`, `db.batch(ops, { key })`, `db.transaction(fn, { key })`). The text passes `WriteKey::parse`, else a `TypeError` that names `key`. Outside a job (a hook, an `after` run), `key` is a `TypeError`: only a job run has keys.
- **The retention.** `_writes` keeps a key for `DEFAULT_WRITE_KEY_RETENTION`. A job retries after 1 h at most (spec 11.4), so the retention covers a run again of each attempt. The trim is the trim of client keys.
- **The spec.** Section 11.4 gets the rule: each write of a job run has a key from the job id and its order number; a run must make its writes in the same order; a write whose meaning depends on the time or on chance needs its own key. Section 10.4 ("Server code has no write key") gets the exception of a job run.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/job_keys.rs` (the helpers of `tests/primitives.rs`: `server_with`, `tokio_runtime`, `seen`, `within_guard`; the job runs through `Pool::run_job_for_tests` with a fixed job id):
  - K1 `a_run_again_gets_the_stored_answers_and_writes_nothing`: a job writes notes n1 and n2 (two `db.create`), then throws when the payload says so. Run 1 with `fail: true` throws after the two writes; the table has n1 and n2 and `seq` is S + 2. Run 2 of the same job id with `fail: false`: its two `db.create` return the stored records (their titles), `seq` is still S + 2, and the `before` hook of notes (it counts its calls in a `notes/authors` row of each call) ran 2 times in all, not 4. Mutation: the order number starts at 1 in the second run → `key_reused` in run 2.
  - K2 `the_order_number_counts_only_writes`: a job that reads, writes, reads, writes: the stored keys are `j<id>-0` and `j<id>-1` (read with `with_writer` from `_writes`, user column empty).
  - K3 `another_write_at_a_place_is_key_reused`: run 1 creates n1 with title `a`; run 2 creates n1 with title `b` at the same place → the job throws `key_reused` with the message of the rule; the row keeps `a`.
  - K4 `an_own_key_takes_no_number`: run 1 makes an own-key write `{ key: 'chance-write-0001' }` and then a write of n3; run 2 skips the own-key write and makes the write of n3: run 2 gets the stored answer of n3 (no `key_reused`), and `seq` did not change.
  - K5 `a_transaction_is_one_write_keyed_at_its_commit`: a job whose `db.transaction` writes n4 and enqueues a job; run 2 of the same id: the callback runs, the commit answers the stored `seq`, the table has one n4 and `_jobs` has one row from the enqueue.
  - K6 `a_key_outside_a_job_is_a_type_error`: `{ key }` in a `before` hook and in a plain `Pool::run_for_tests` call (no job id) → `TypeError` that names `key`; a key of 15 bytes and one with `:` → `TypeError`.
  - K7 `a_write_that_the_writer_did_not_begin_takes_its_number_and_stores_no_key`: with the gate of plan 1's `the_write_of_a_call_that_ended_while_it_waited_is_not_stored`: the call ends before the writer reaches write 0; `_writes` has no key of the job; run 2 makes write 0 and commits it one time.
  - K8 `a_rejected_write_of_a_job_gives_the_same_rejection_in_a_run_again`: a guard of `db.as(user)` rejects write 0 in run 1; the job catches it and returns; run 2: the same rejection, and the guard did not run again (its marks).
- [ ] **Step 2: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test job_keys` — Expected: a compile error (`run_job_for_tests` does not exist).
- [ ] **Step 3: Implement.** `JobWriteKey` and `write_job_unless_gone` (the key lookup of `begin_batch` with the empty user); the `key` field of `TxRequest::Commit` and its lookup in `serve_transaction` before `finish_batch`; `TopCall::job`; the order number in `Place::attempt`, passed to `Outside`; the `key` option in `server_module.js` and its checks; the read again of a stored answer in `primitives.rs`; the spec text.
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data -p ferrobase-js --features ferrobase-js/test-support`, and in `client/` `pnpm exec tsc --noEmit` — Expected: all pass. Apply the mutation of K1 one time; see the test fail; revert.
- [ ] **Step 5: fmt, clippy, commit** `data, js: each write of a job run has a write key`.

Task 3's runner sets `TopCall::job` to the id of the claimed job; its test R-series uses the real runner where K1 to K8 use `run_job_for_tests`.

### Task 3: The job runner

**Files:**
- Create: `crates/ferrobase-js/src/jobs.rs`; `crates/ferrobase-js/tests/jobs.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`WriterCommand::Jobs`, `Clock::sleep_until`, `trim`), `jobs.rs`; `crates/ferrobase-sync/src/test_support.rs` (`TestClock`); `crates/ferrobase/src/lib.rs` (`serve` starts the runner); `Cargo.toml` of `ferrobase-data` (E1)

**Interfaces:**
- Consumes: `Pool::place(self: &Arc<Self>, class: Class) -> Option<Place>` with `Class::Job`, `Place::run(self, call: TopCall) -> Result<String, CallError>`, `TopCall { target, input, origin, limit }`, `CallTarget::Job { index }`, `CallError` with `outcome()` and `reason()` (plan 1, Tasks 12B and 12C); `PoolSettings::{shared_threads, call_limit}`, `PoolCounts::shared_calls`, `Pool::wait_for_counts`, `Pool::registrations() -> Arc<Registrations>`, `Registrations::jobs: BTreeMap<String, usize>` (plan 1, Tasks 11 and 12); `Database::job_wake` (Task 2); `Options::clock`; the declared `JobContext<P> { payload: P; job: { id: string; name: string; attempt: number }; db: Db }` of `client/src/server.d.ts`. `Pool::lease` is not used.
- **Test rules:** the rules of "Global Constraints"; each test has a `TestClock` and waits on `Jobs::idle()`, on a gate or on `wait_for_counts`.
- Produces:

```rust
// ferrobase-data
pub trait Clock: Send + Sync { fn now_ms(&self) -> i64; fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>>; }
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedJob { pub id: String, pub name: String, pub payload: String, pub attempts: u32, pub origin: Option<String> }
#[derive(Debug, Clone, PartialEq)]
pub enum JobEnd { /** Delete the row. */ Done, /** Back to `waiting` at `run_at_ms`. */ Retry { run_at_ms: i64, error: String }, /** Set to `failed`. */ Failed { error: String } }
impl Database {
    pub fn claim_job(&self) -> Result<Option<ClaimedJob>, WriteError>;                 // the UPDATE … RETURNING of spec 11.3, a constant
    pub fn end_job(&self, id: &str, end: JobEnd) -> Result<(), WriteError>;
    /// Sets each `running` row to `waiting` with `run_at = now`, or to `failed` when its attempts are at `limit_of(name)`. Returns the count.
    pub fn recover_jobs(&self, limit_of: &dyn Fn(&str) -> u32) -> Result<usize, WriteError>;
    /// The `run_at` of the next waiting job, if one waits.
    pub fn next_job_at(&self) -> Result<Option<i64>, QueryError>;
}
// ferrobase-js
#[derive(Debug, Clone, Copy)]
pub struct JobSettings { pub concurrency: usize, pub attempts: u32, pub retry_base: Duration, pub retry_max: Duration, pub failed_retention: Duration }
impl JobSettings {
    /// The defaults for a pool: `concurrency` is 4 for each shared thread of `pool`, at least 1; 5 attempts; 10 s; 1 h; 7 days.
    pub fn for_pool(pool: &PoolSettings) -> JobSettings;
}
impl Default for JobSettings   // `JobSettings::for_pool(&PoolSettings::default())`
pub struct Jobs { /* … */ }
impl Jobs {
    /// Recovers the `running` rows, then starts the runner task on the current tokio runtime.
    pub fn start(pool: Arc<Pool>, database: Arc<Database>, settings: JobSettings) -> Result<Arc<Jobs>, WriteError>;
    /// Resolves when no job runs and no waiting job is due at the clock's time.
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static;
}
```

**Rules:**
- The loop (spec 11.3): take a job permit (a semaphore of `concurrency`); await `pool.place(Class::Job)`; claim (on the blocking pool). With a job: spawn the run and loop. With no job: drop the place and the permit, and wait on the first of `job_wake().changed()` and `clock.sleep_until(next_job_at)`; with no waiting job, on the wake only.
- A run: `place.run(TopCall { target: CallTarget::Job { index }, input, origin, limit: call_limit })`. `input` is the JSON text of `{ payload, job: { id, name, attempt } }`: `payload` is the stored payload, `id` and `name` are those of the row, and `attempt` is the row's `attempts` after the claim (1 for the first run). The engine adds `db`, the global `db` (plan 1, Task 12B), so the function gets the declared `JobContext`: `{ payload, job: { id, name, attempt }, db }`. The first text of this plan had `{ payload, db, jobId, attempt }`: that was wrong, and no code has it. The origin is `Origin { request_id: new_ulid(), caller: None, depth: 0 }`.
- The end: ok → `JobEnd::Done`. A failure is each `CallError`: a throw, a time-out (`call`, `turn` or `load`), the memory limit of its own runtime, a call that can never end, a failed load of its runtime, `Recreated(reason)` and `Abandoned`. `Recreated` and `Abandoned` are failed attempts also when the job is not the cause (spec 7.4; E12); the memory limit is a failed attempt of the one job that reached it. The stored error of a throw is its message and stack; of the memory limit it is `out_of_memory`; of `Recreated(reason)` it is `runtime_recreated: <reason>`; of `Abandoned` it is `runtime_thread_abandoned`; of the others it is the `outcome` and the `reason`. Each failure → a `warn` event `job_attempt_failed` with the job name, id, attempt, `outcome`, `reason` and the error text (Task 5 maps the stack); then, with `limit = registration.attempts.unwrap_or(settings.attempts)`: `attempts < limit` → `Retry { run_at_ms: now + min(retry_base × 2^(attempts − 1), retry_max) }`; else `Failed` and the `error` event `job_failed`. The stored error is at most 8 KiB.
- A claimed job whose name the current bundle does not define: `Failed { error: "unknown_job" }` and an `error` event.
- `recover_jobs` runs in `Jobs::start` before the runner starts (spec 11.5).
- The swap rule of spec 11.5 ("a running job ends on its generation; a retry and each waiting job run on the generation that is current then") is not in Task 3: Task 3 has one generation. Task 7 adds it with the generations, and its test S6 `a_waiting_job_runs_on_the_new_generation_and_a_retry_too` proves it.
- The writer's `trim` deletes `failed` rows whose `updated_at` is older than `failed_retention` (a bound value; `Options` gets the field `failed_job_retention`).
- `idle()` resolves when the count of running jobs is 0 and `next_job_at()` is absent or above `clock.now_ms()`. It checks again after each end of a run, each wake and each clock move.
- `TestClock::advance` resolves the waiters of `sleep_until` whose time is reached. `SystemClock::sleep_until` computes the duration from `now_ms` and uses `tokio::time::sleep`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/jobs.rs` (each with a `TestClock`; a job records its runs as rows through `db.create`, so a test reads what ran):
  - R1 `a_job_runs_one_time_and_its_row_is_deleted`: enqueue; `jobs.idle().await`; one result row; 0 job rows.
  - R2 `a_delayed_job_runs_only_after_the_clock_reaches_its_time`: `delay: 60_000`; `idle().await` returns with 0 runs (nothing is due); `clock.advance(59_999)`, `idle()`, 0 runs; `clock.advance(1)`, `idle()`, 1 run.
  - R3 `a_job_that_fails_5_times_runs_at_the_stated_delays_and_then_fails`:

```rust
#[tokio::test]
async fn a_job_that_fails_5_times_runs_at_the_stated_delays_and_then_fails() {
    let server = server_with_jobs(SCHEMA, FAILS_ALWAYS);          // the job counts its runs in a row, then throws
    let (logs, ()) = ferrobase_testlog::capture(async {
        server.enqueue("always-fails", "{}");
        server.jobs.idle().await;
        assert_eq!(server.runs(), 1);
        for (attempt, delay_ms) in [(2, 10_000), (3, 20_000), (4, 40_000), (5, 80_000)] {
            server.clock.advance(delay_ms - 1);
            server.jobs.idle().await;
            assert_eq!(server.runs(), attempt - 1, "no run before the delay of attempt {attempt}");
            server.clock.advance(1);
            server.jobs.idle().await;
            assert_eq!(server.runs(), attempt);
        }
        server.clock.advance(3_600_000);
        server.jobs.idle().await;
        assert_eq!(server.runs(), 5, "no sixth run");
    }).await;
    let row = &server.job_rows()[0];
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 5));
    assert_eq!(logs.events_named("job_failed").len(), 1);
    assert_eq!(logs.events_named("job_attempt_failed").len(), 5);
}
```

  (Plan 1's collector is used if Task 4 is not merged yet; the order of Tasks 3 and 4 can be swapped. In the plan's order, this test uses the `tests/support` collector, and Task 4 moves it to `ferrobase_testlog`.) Mutation: the retry delay not doubled → the assertion "no run before the delay" of attempt 3 fails.
  - R4 `the_attempts_of_jobs_define_replace_the_default` (`{ attempts: 2 }`).
  - R5 `the_retry_delay_stops_at_the_largest` (`retry_max: 15 s`: the third delay is 15 s).
  - R6 `a_claimed_job_of_an_unknown_name_fails_with_unknown_job` (a row put in with `with_writer`).
  - R7 `at_most_concurrency_jobs_run_at_one_time`: `concurrency: 1`, two jobs that wait at gates: `wait_for_counts(|c| c.shared_calls == 1)`, and the row of the second job is still `waiting` with `attempts` 0; the test opens the first gate; the second starts (its gate's request comes), and the test opens its gate.
  - R8 `the_end_of_a_thread_counts_one_attempt_for_each_started_job_of_the_thread`: `shared_threads: 1`, `concurrency: 2`. Job A waits at the gate `a`. Job B reads `job.attempt`; at attempt 1 it waits at the gate `b` and then calls `__test.panic()`. The test waits for the gate requests of A and of B (the two jobs have started), and opens `b`. After `idle()`: the two rows are `waiting` with `attempts` 1; the error of each row is `runtime_recreated: panic`. The test opens A's gate, moves the clock by 10 s, and awaits `idle()`: A's result row has `attempt` 2, B's result row has `attempt` 2, and the two job rows are gone. Mutation: the end of a thread does not count for a job that is not the cause → A's result row has `attempt` 1.
  - R8b `the_memory_limit_of_one_job_counts_no_attempt_for_another_job`: `shared_threads: 1`, `shared_call_memory_bytes: 16 MiB`, `concurrency: 2`. Job A waits at the gate `a`. Job B reads `job.attempt`; at attempt 1 it waits at the gate `b` and then fills memory. The test waits for the two gate requests and opens `b`. B's row goes to `waiting` with `attempts` 1 and the error `out_of_memory` (the test waits on the `job_attempt_failed` event of B). A's row is still `running` with `attempts` 1. The test opens A's gate and awaits `idle()`; it moves the clock by 10 s and awaits `idle()`: A's result row has `attempt` 1, B's result row has `attempt` 2. Mutation: the memory limit ends each started call of the thread (the rule of the first plan) → A's result row has `attempt` 2.
  - R9 `recover_sets_running_rows_to_waiting_and_a_row_at_its_limit_to_failed`.
  - R10 `a_timeout_of_a_turn_of_a_call_and_the_memory_limit_are_failed_attempts`: three jobs with `{ attempts: 1 }`: `for (;;) {}` with `turn_limit: 30 ms`; a wait at a gate that the test never opens with `call_limit: 30 ms`; a job that fills memory with `shared_call_memory_bytes: 16 MiB`. Each row is `failed`; the three `job_attempt_failed` events have `outcome` and `reason`: `timeout` and `turn`, `timeout` and `call`, `out_of_memory` and none.
  - R13 `the_job_context_is_the_declared_one`: a job writes `JSON.stringify(Object.keys(ctx).sort())`, `ctx.job.name`, `ctx.job.attempt` and `typeof ctx.job.id` into a row: `["db","job","payload"]`, the job's name, 1, `string`.
  - R11 `the_trim_removes_a_failed_job_after_the_retention`.
  - R12 `a_job_step_that_enqueues_the_next_step_in_one_transaction_moves_forward_one_time`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test jobs` — Expected: a compile error (`Jobs` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace` — Expected: all pass (each `Clock` implementation of the tests gets `sleep_until`).
- [ ] **Step 5: fmt, clippy, commit** `js, data: the job runner, with retries, recovery after a stop, and Jobs::idle`.

### Task 4: The log API, the spans of a call, the request id

**Files:**
- Create: `crates/ferrobase-testlog/Cargo.toml`, `src/lib.rs`; `crates/ferrobase-js/src/trace.rs`; `crates/ferrobase-js/tests/logging.rs`; `crates/ferrobase-sync/tests/logging.rs`
- Modify: `Cargo.toml` (the workspace member); `crates/ferrobase-js/src/call.rs` (`CallStart::trace`), `engine.rs` (the span at each turn), `lease.rs`, `shared.rs`, `after.rs`, `jobs.rs`, `server_module.js`; `crates/ferrobase-js/tests/support/mod.rs` (the `Driver` gives each `CallStart` a `trace`; the collectors of plan 1 are deleted, and their tests use the crate)

**Interfaces:**
- Consumes: `crates/testlog/src/lib.rs` and `crates/render/src/trace.rs` of the omnidoc Rust port (the runner names its checkout, which is read-only; read the two files: the two new files follow them); `CallStart` (the fields `id`, `parent`, `target`, `input`, `origin`, `deadline`, `events`), `CallTarget`, the turn of the engine (plan 1, Task 12B: the thread sets the running call, runs its JS, and clears it); `Lease::call` (plan 1, Task 12), `Place::run`, `CallError::{outcome, reason}` (plan 1, Task 12C); `HookError` (the outcome of a hook call).
- **Test rules:** the rules of "Global Constraints"; a test that asserts "no event holds a value" also asserts that the capture is not empty.
- Produces:

```rust
// ferrobase-testlog
#[derive(Debug, Clone, PartialEq)]
pub struct Event { pub level: tracing::Level, pub target: String, pub message: String, pub fields: BTreeMap<String, String>, /** The spans of the event, the outermost first, each with its fields. */ pub spans: Vec<(String, BTreeMap<String, String>)> }
pub struct Captured { pub events: Vec<Event> }
impl Captured { pub fn events_named(&self, message: &str) -> Vec<&Event>; pub fn span<'a>(&self, event: &'a Event, name: &str) -> Option<&'a BTreeMap<String, String>>; }
/// Runs `work` and returns the events of each thread that it reached.
pub fn capture<T>(work: impl FnOnce() -> T) -> (Captured, T);
pub async fn capture_async<T>(work: impl Future<Output = T>) -> (Captured, T);
// ferrobase-js::trace
#[derive(Clone)]
pub struct TraceContext { dispatch: tracing::Dispatch, span: tracing::Span }
impl TraceContext { pub fn capture() -> TraceContext; pub fn run<T>(&self, work: impl FnOnce() -> T) -> T; }
```

**Rules:**
- The collector uses the mechanism of `omnidoc-testlog`, with its second dispatcher (spec 12.2, item 8). A span's fields that are recorded late (`duration_us`, `outcome`) are in the event's span list when the event is read after the span closed: the collector keeps the fields by span id and reads them at the end of `capture`.
- `CallStart` (plan 1, Task 12B) gets the field `trace: TraceContext`: `TraceContext::capture()` of the caller, with the span of the call as its span. The caller makes the span: `Lease::call` for a hook, the `after` dispatcher and the job runner for their calls. The engine enters the `TraceContext` of a call at each turn of that call (`TraceContext::run` around the turn) and leaves it at the end of the turn. So two calls that take turns on one shared thread never log in the span of the other (spec 12.2, item 4).
- The span of a call (spec 12.2, item 2): name `ferrobase.guard`, `ferrobase.before`, `ferrobase.before_commit`, `ferrobase.after`, `ferrobase.job`; level `info` for a job and `debug` for a hook; the fields of the spec's table, each declared (empty where it is recorded late). `package` is `app`. `duration_us`, `outcome` (`ok`, `rejected`, `error`, `timeout`, `out_of_memory`, `recreated`, `abandoned`) and `reason` (for `timeout`: `call`, `turn` or `load`; for `recreated`: `thread_abandoned`, `thread_ended` or `panic`) are recorded at the end, by the caller, from `HookError` or from `CallError::{outcome, reason}`.
- The log budget for each call is built (plan 1, Task 12B); the event `log_budget_spent` is inside the span of its call. It replaces the `hook` span of the thin slice (gone since plan 1's Task 14; assert it).
- The request id: the hooks of a batch and the `after` runs of its commit have the write's id (`Origin::request_id`). A job run has its own id, and its span has `enqueued_by` (the job's `origin`).
- `log.debug/info/warn/error(context, message, extra)`: one event at that level, target `ferrobase::server_code`, fields `context`, `message`, `extra`. `extra` is the JSON text of the third argument; above 8 KiB it is cut at a character border and the event gets `extra_cut = true`; an `extra` that JSON cannot write is E5. A `context` or a `message` that is not a string is turned into one with `String()`. The call never throws.
- `console.*` keeps its event of plan 1 (`context = "console"`), now inside the span.
- Levels of the runtime's own events (spec 12.2, item 5): go through each event that plan 1 and Tasks 1 to 3 made, and set its level by the list. A rejection is `debug`.
- With `RUST_LOG=ferrobase::server_code=debug` only the events of server code are at `debug`: the target is the fixed text, not the module path.

- [ ] **Step 1: Write the failing tests.**

`crates/ferrobase-sync/tests/logging.rs` (spec 16.5):

```rust
#[tokio::test]
async fn a_log_call_in_a_before_hook_is_inside_its_hook_its_write_and_its_connection() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _pool) = start_with_pool(SCHEMA, r"
            import { hooks, log } from 'ferrobase:server'
            hooks.before('notes/notes', 'create', ({ record }) => { log.info('notes.create', 'a note', { id: record.id }) })
        ", PoolSettings::default()).await;
        let mut alice = Client::connect(server.port, "alice").await;
        let result = alice.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": note("n1", "t", "alice")}])).await;
        assert_eq!(result["ok"], true);
    }).await;
    let events = logs.events_named("a note");
    assert_eq!(events.len(), 1);
    let event = events[0];
    assert_eq!(event.target, "ferrobase::server_code");
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.fields["context"], "notes.create");
    assert_eq!(event.fields["extra"], format!(r#"{{"id":"{}"}}"#, test_id("n1")));
    let names: Vec<&str> = event.spans.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["connection", "write", "ferrobase.before"]);
    let hook = logs.span(event, "ferrobase.before").unwrap();
    for (field, value) in [("package", "app"), ("kind", "before"), ("collection", "notes/notes"), ("operation", "create"), ("depth", "0"), ("outcome", "ok")] {
        assert_eq!(hook[field], value, "{field}");
    }
    assert_eq!(hook["user.id"], test_id("alice"));
    assert_eq!(hook["request_id"], logs.span(event, "write").unwrap()["request_id"]);
    assert!(hook["duration_us"].parse::<u64>().is_ok());
    assert!(!hook["build_id"].is_empty());
}
```

`crates/ferrobase-js/tests/logging.rs`:
  - G1 `each_kind_of_call_has_its_span_and_its_outcome`: a guard that rejects (`rejected`), a `before` hook that throws (`error`), a `beforeCommit` hook that never ends (`timeout`), an `after` hook that fills memory (`out_of_memory`), a job that ends well (`ok`, level `info`, with `job`, `job.id`, `attempt`).
  - G2 `an_after_hook_has_the_request_id_of_its_write_and_seq`; G3 `a_job_run_has_its_own_request_id_and_enqueued_by`.
  - G4 (Review Focus 3) `an_extra_that_is_cyclic_or_very_large_does_not_change_the_hook`: a `before` hook logs a cyclic object, then 1 MiB of text, then sets `record.title = 'done'`. The write passes with the title `done`; the first event has `extra_invalid = "true"`; the second has `extra_cut = "true"` and `extra` of at most 8,192 bytes.
  - G6 `two_calls_that_take_turns_on_one_shared_thread_log_inside_their_own_spans`: `shared_threads: 1`; jobs A and B each call `log.info` with their name, wait at their gate, and call `log.info` again; the test waits for the two gate requests and opens B's gate first, then A's; each of the four events has, in its `ferrobase.job` span, the `job.id` of its own job. Mutation: the span is entered one time at the start of a call → the second event of A is in no span, or in the span of B.
  - G8 `a_job_whose_thread_ended_has_the_outcome_recreated`: the set-up of test R8 of Task 3: the `ferrobase.job` span of the first attempt of job A has `outcome = "recreated"` and `reason = "panic"`, and so has the span of job B. With the set-up of test R8b: the span of job B has `outcome = "out_of_memory"` and no `reason`, and the span of job A has `outcome = "ok"`.
  - G5 `no_event_of_the_runtime_holds_a_field_value`: a write with the title `SECRET-TITLE-7` through a guard, a `before` hook, a `beforeCommit` hook and an `after` hook that do not log, plus a hook that throws: no event and no span field of the capture holds `SECRET-TITLE-7`. The test asserts that the capture has more than 5 events.
  - G7 `a_rejection_is_a_debug_event_and_a_throw_is_an_error_event`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-sync --features test-support --test logging && CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test logging` — Expected: a compile error (no crate `ferrobase_testlog`).
- [ ] **Step 3: Implement**, the test crate first, with one test of its own (`an_event_of_a_spawned_thread_with_a_trace_context_is_captured`).
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: the log API, a span for each call, the request id, and a test crate for log events`.

### Task 5: Stack traces through the source map

**Files:**
- Create: `crates/ferrobase-js/src/stack.rs`; `crates/ferrobase/tests/stack_traces.rs`; `crates/ferrobase/tests/fixtures/stack/` (an app: `server/index.ts`, `server/lib/a.ts`, `server/lib/b.ts`, a schema); `crates/ferrobase/tests/common/server_code.rs`
- Modify: `crates/ferrobase-js/Cargo.toml` (`oxc_sourcemap`), `src/pool.rs` (the map of a generation), `table.rs` (the positions of registrations), `jobs.rs` (the stored error), `error.rs`

**Interfaces:**
- Consumes: the frame format and the lookup that plan 1's Task 1 recorded in the facts file; `Bundle::map`; `build_server_module`.
- Produces:

```rust
/// The source map of one generation.
pub struct StackMap { /* the lookup table */ }
impl StackMap {
    pub fn parse(map: &str) -> Result<StackMap, LoadError>;
    /// Maps each frame of a QuickJS stack. A frame with no mapping stays as it is.
    #[must_use] pub fn map_stack(&self, stack: &str) -> String;
    /// Maps one `file:line:column` position.
    #[must_use] pub fn map_position(&self, position: &str) -> String;
}
// tests/common/server_code.rs
pub struct Built { pub server: TestServer, pub pool: Arc<Pool>, pub jobs: Arc<Jobs>, pub clock: Arc<TestClock>, pub app: tempfile::TempDir }
/// Builds the fixture app in process (`build_server_module`, the schema of the app) and starts a `TestServer` with its pool, its `after` listener and its job runner.
pub async fn start_built(fixture: &str, pool: PoolSettings, jobs: JobSettings) -> Built;
```

**Rules:**
- The pool parses the map one time for each generation. A bundle with no map (a test) maps nothing.
- Each `error` and `warn` event that carries a JS stack carries the mapped stack in the field `stack`. The registration errors of `Registrations::check` and the stored `error` of a job use `map_position` and `map_stack`.
- A frame is rewritten only when the lookup gives a token with a source. The function name of the frame stays.
- If the facts file says that `oxc_sourcemap` is not enough, this task uses the crate that the owner approved in plan 1's Task 1.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/stack_traces.rs`. The fixture: `index.ts` registers a `before` hook that calls `first()` of `lib/a.ts` (line 3), which calls `second()` of `lib/b.ts` (line 7), which throws on line 4 of `b.ts`. The files have type annotations and blank lines, so that a TypeScript line differs from its line in the bundle.
  - `a_throw_three_calls_deep_is_logged_with_the_typescript_files_and_lines`: one client write; the `error` event's `stack` holds `server/lib/b.ts:4:`, `server/lib/a.ts:3:` and `server/index.ts:` with the hook's line, in this order; it does not hold `index.js`. The test first asserts that the unmapped line of the throw in `server/index.js` is not 4 (else the fixture proves nothing).
  - `a_registration_for_an_unknown_collection_names_its_typescript_line` (`ferrobase build` on a copy of the fixture with a bad registration on a known line: the error text holds `server/index.ts:<line>`).
  - `the_stored_error_of_a_failed_job_is_mapped` (`_jobs.error` holds `server/lib/b.ts:4:`).
  - A unit test in `stack.rs`: `a_frame_with_no_mapping_stays_as_it_is` (a native frame and a frame of a file that the map does not have).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test stack_traces` — Expected: FAIL (the stack holds `server/index.js`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase -p ferrobase-js` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: stack traces of server code map to the TypeScript source`.

### Task 6: The settings of `serve`, and the JSON log format

**Files:**
- Create: `crates/ferrobase/tests/settings.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`Settings::server_code`, `ServerCodeSettings`), `main.rs` (the flags, `init_tracing`); `Cargo.toml` (`tracing-subscriber` gets `json`)

**Interfaces:**
- Consumes: `PoolSettings` with each of its fields (plan 1, Task 12), `ferrobase_js::RuntimeSettings { memory_bytes, load_limit }` (plan 1, Task 11: the limits of one runtime, the field `PoolSettings::runtime`), `HookLimits { record, commit, transaction, db_transaction, guard, depth }`, `JobSettings`, `Options::failed_job_retention`; `Settings { retention, sync, storage }` and the flag `--wal-ceiling-mb` (plan 1, Task 11W: they stay as they are).
- **Test rules:** the rules of "Global Constraints"; a test of the binary waits on a frame or on a line of its output.
- Produces:

```rust
/// Each limit and setting of server code (spec section 13). It is not named `RuntimeSettings`: `ferrobase_js::RuntimeSettings`
/// (the limits of one runtime) has that name (E11).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerCodeSettings {
    pub write_runtimes: usize, pub shared_threads: usize,
    pub runtime_memory_mb: usize, pub shared_call_memory_mb: usize, pub shared_thread_memory_mb: usize, pub shared_turn_limit: Duration, pub shared_idle_runtimes: usize,
    pub server_sessions: usize, pub after_hook_concurrency: usize, pub runtime_load_limit: Duration,
    pub hook_limit: Duration, pub before_commit_limit: Duration, pub transaction_hook_limit: Duration, pub guard_limit: Duration,
    pub call_limit: Duration, pub transaction_limit: Duration, pub hook_depth: u8,
    pub runtime_queue_limit: usize, pub runtime_queue_wait: Duration, pub after_hook_backlog: usize,
    pub job_concurrency: usize, pub job_attempts: u32, pub job_retry_base: Duration, pub job_retry_max: Duration, pub failed_job_retention: Duration,
}
impl Default for ServerCodeSettings                   // the defaults of the spec's table
impl ServerCodeSettings { pub fn pool(&self) -> PoolSettings; pub fn hooks(&self) -> HookLimits; pub fn jobs(&self) -> JobSettings; }
pub struct Settings { pub retention: Retention, pub sync: SyncSettings, pub storage: StorageSettings, pub server_code: ServerCodeSettings }
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)] pub enum LogFormat { Text, Json }
```

**Rules:**
- `ServerCodeSettings` has 25 fields, one for each flag of the table of spec section 13, in the order of that table. The defaults that depend on the machine: `shared_threads` is a quarter of the CPU cores (`std::thread::available_parallelism`), at least 1; `write_runtimes` is the CPU cores less `shared_threads`, at least 2; `server_sessions` is half of `write_runtimes`, at least 1; `after_hook_concurrency` is half of the places (`shared_threads × (shared_thread_memory_mb / shared_call_memory_mb)`), at least 1; `job_concurrency` is 4 for each shared thread. `shared_call_memory_mb` is 16 and `shared_thread_memory_mb` is 2,048 (128 places for each thread). A flag that the command line does not give keeps its default, which follows the values of the flags that the line does give (`--shared-threads 4` with no `--job-concurrency` gives 16). A `--shared-thread-memory-mb` below `--shared-call-memory-mb` is refused at the start with a message that names the two flags.
- `pool()` maps to `PoolSettings`: `write_runtimes`, `shared_threads`, `runtime: RuntimeSettings { memory_bytes: runtime_memory_mb × 1 MiB, load_limit: runtime_load_limit }`, `shared_call_memory_bytes`, `shared_thread_memory_bytes`, `turn_limit`, `idle_runtimes`, `call_limit`, `queue_limit`, `queue_wait`, `server_sessions`, `after_backlog`, `after_calls` (from `after_hook_concurrency`), `guard_limits` (the guard limit, and the transaction limit for hooks for the guards of one batch).
- The 25 flags of the spec's table, with its exact names. `--runtime-pool-size` does not exist. A value of 0 for a size, a limit or a count is refused by clap with a message that names the flag (`--job-retry-base-ms` and the delays can be 0 only where the spec permits: none).
- `--log-format text|json` (default `text`) is a flag of `serve`. JSON: `fmt().json().with_current_span(true).with_span_list(true)` to stderr, as `omnidoc-cli`. The ready line on stdout does not change.
- `HOOK_TIME_LIMIT` of `lib.rs` goes.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/settings.rs`:
  - `the_defaults_are_those_of_the_spec` (a table of 25 lines against `ServerCodeSettings::default()`; with `n = std::thread::available_parallelism()`: `shared_threads == max(1, n / 4)`, `write_runtimes == max(2, n − shared_threads)`, `job_concurrency == 4 × shared_threads`, `server_sessions == max(1, write_runtimes / 2)`, `shared_call_memory_mb == 16`, `shared_thread_memory_mb == 2048`, `pool().places_of_a_thread() == 128`; the sum of the two kinds is at least 3).
  - `a_default_follows_the_flags_that_are_given`: `--shared-threads 4` alone gives `job_concurrency == 16` and `after_hook_concurrency == 4 × 128 / 2`; with `--job-concurrency 3` too, 3; `--shared-threads 4 --shared-thread-memory-mb 64` gives `after_hook_concurrency == 4 × 4 / 2`.
  - `a_thread_total_below_the_memory_of_a_call_is_refused`: `--shared-call-memory-mb 16 --shared-thread-memory-mb 8`: the parse of the settings is an error whose text has the two flag names. The twin: 16 and 16 is accepted, with 1 place.
  - `each_flag_sets_its_field`: a unit test of the clap parser: one command line with the 25 flags, each with a value that differs from the default; assert each field; assert that the list of flags in the test has 25 entries and equals the list that `serve --help` prints with a `--write`, `--shared`, `--server`, `--runtime`, `--hook`, `--before-commit`, `--transaction`, `--guard`, `--call`, `--after-hook`, `--job` or `--failed-job` prefix.
  - `the_pool_settings_come_from_the_server_code_settings`: `ServerCodeSettings { write_runtimes: 3, shared_threads: 2, shared_call_memory_mb: 9, shared_thread_memory_mb: 63, .. }.pool()` has `write_runtimes: 3`, `shared_threads: 2`, `shared_call_memory_bytes: 9 × 1024 × 1024`, `shared_thread_memory_bytes: 63 × 1024 × 1024`, and `places_of_a_thread()` is 7; each other field of `PoolSettings` is asserted in the same way (14 fields; the test names them all, so a new field of `PoolSettings` without a source fails to compile through a full struct pattern).
  - `a_small_hook_limit_from_the_flag_ends_a_hook_that_never_ends` — the binary with `--hook-limit-ms 20` on a copy of the example whose hook loops for the title `loop`; a client write of that title (the helper of `tests/serve.rs` that sends a frame) gets `hook_timeout`; a second write passes.
  - `log_format_json_writes_one_object_for_each_event_with_its_spans`: start the binary with `--log-format json` and `RUST_LOG=ferrobase::server_code=info`, do one write whose hook calls `log.info`; read stderr lines until the line whose `fields.message` is the hook's message (the read ends by that event; the helper reads lines from the pipe and the process is stopped after); that line parses as JSON, has `fields.context`, and its `spans` list has the names `connection`, `write`, `ferrobase.before`.
  - `zero_is_refused_for_a_limit`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test settings` — Expected: compile error.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `cli: the runtime settings of serve, and --log-format json`.

### Task 7: The swap, and the reload on `SIGHUP`

**Files:**
- Create: `crates/ferrobase-js/tests/swap.rs`; `crates/ferrobase/src/reload.rs`; `crates/ferrobase/tests/reload.rs`
- Modify: `crates/ferrobase-js/src/pool.rs` (generations); `crates/ferrobase/src/lib.rs` (`serve`), `static_files.rs` (a site that can be replaced); `crates/ferrobase-sync/src/server.rs` (the bundle id that the hub tells a client)

**Interfaces:**
- Consumes: `Pool::start`'s loader (the two kinds of runtime: plan 1, Tasks 12 and 12C), `Pool::{lease, place, server_session}`, `PoolCounts`, `Pool::wait_for_counts`; `load_build`, `build_web`, `Schema` version of the running server; the orderly stop of `serve` on `SIGTERM` and `SIGINT` (plan 1, Task 11W): `SIGHUP` joins the same wait, and the reload does not change the stop.
- Produces:

```rust
impl Pool {
    /// Loads `bundle` into a new generation, checks its table, and makes it the current one. A refused bundle changes nothing.
    pub fn swap(&self, bundle: Bundle) -> Result<(), PoolError>;
    /// The number of the current generation (0 at start) and its build id.
    pub fn generation(&self) -> (u64, String);
}
// crates/ferrobase/src/reload.rs
/// What a reload needs: how to get the next build, and what to replace.
pub(crate) struct Reloader { /* app, data, prebuilt, pool, site, hub, schema_version, a mutex for "one at a time", a flag for "one pending" */ }
impl Reloader {
    /// Runs one reload: build or read, verify, load, replace. Logs `reloaded` (info), `reload_failed` (error) or `schema_changed` (error).
    pub(crate) async fn reload(&self) -> ReloadOutcome;
    /// Asks for a reload. While one runs, at most one more is kept (E6).
    pub(crate) fn request(self: &Arc<Self>);
}
#[derive(Debug, PartialEq)] pub(crate) enum ReloadOutcome { Reloaded { build_id: String }, Refused { code: &'static str }, }
```

**Rules:**
- **Test rules:** the rules of "Global Constraints"; a test of the binary waits on a log event of its stderr or on a frame.
- A generation is the write runtimes, the shared threads, the table, the `StackMap` and the build id. `lease`, `server_session` and `place` give a runtime or a place of the current generation; a queued call starts on the generation that is current when it starts. A write runtime of an old generation is dropped when its lease ends and is never recreated. An old shared thread ends when its last call ends; when it ends before that (a panic in a primitive, the watchdog), its started calls end as on a current thread, and it is not started again. Each drop of a runtime of an old generation goes through the rule of the drop of plan 1's Task 12B (a runtime with a value left is kept, not dropped). `Pool::registrations()` gives the current table.
- **A server session of a call of an old generation is a write runtime of the current generation (spec 7.6; spec 18.1, Q25).** `Pool::server_session` has no generation argument. So a job of the old code that writes after the swap runs the hooks of the new code, as a client write that arrives at that time does.
- `PoolCounts` gets `old_write: usize` and `old_shared: usize`: the live write runtimes and the live shared threads of old generations.
- The watchdog of plan 1's Task 12C covers the threads of each generation.
- `swap` holds no lock of the queue while it loads.
- A job: a running job ends on its generation; a retry and each waiting job run on the current one (no code beyond the lease rule; a test).
- `serve` listens for `SIGHUP` (`tokio::signal::unix::signal(SignalKind::hangup())`) and calls `Reloader::request`. The reload: with `--prebuilt`, read the directory again; without, build into a new staging directory under `<data>/build`; verify the manifest; compare the schema version of the build with the running one (the function that `serve` uses at start to compute it): if it differs, `schema_changed`, and nothing changes; `Pool::swap`; then replace the static site and the hub's bundle id under one lock, together with the swap's last step, so that a request never sees web files of one build id with server code of another.
- A failed build, a failed verification or a refused bundle logs `reload_failed` with the code, and the server goes on with the old build.

- [ ] **Step 1: Write the failing tests.**

`crates/ferrobase-js/tests/swap.rs`:
  - S1 `a_held_call_ends_on_the_old_generation_while_a_new_call_runs_the_new_code`: bundle 1's hook waits at a gate and then sets the title `one`; `swap(bundle 2)` (title `two`); a new call gives `two` while the first is held; open the gate: the first gives `one`. `generation()` is `(1, "b2")`.
  - S2 `a_refused_bundle_changes_nothing` (a throw at load; a registration for an unknown collection): `swap` is `Err`; `generation()` is `(0, "b1")`; a call gives `one`.
  - S3 `a_queued_call_starts_on_the_current_generation`.
  - S4 `an_old_thread_of_each_kind_ends_when_its_calls_end`: a hook at a gate on a lease, and a job at a gate on a place; `swap`; `counts()` has `old_write: 1` and `old_shared: 1` (with `write_runtimes: 1`, `shared_threads: 1`); the test opens the hook's gate: `wait_for_counts(|c| c.old_write == 0)`; it opens the job's gate: `wait_for_counts(|c| c.old_shared == 0)`.
  - S6 `a_waiting_job_runs_on_the_new_generation_and_a_retry_too`.
  - S7 `a_job_of_the_old_generation_runs_the_hooks_of_the_current_generation`: bundle 1's job waits at a gate and then creates a note; bundle 1 has no hook on `notes/notes`; bundle 2's `before` hook sets the title `two`; `swap(bundle 2)`; the test opens the gate; after `Jobs::idle()` the stored title is `two`.

`crates/ferrobase/tests/reload.rs` (the binary; `nix::sys::signal::kill(pid, SIGHUP)`; the tests wait on the log event `reloaded` or `reload_failed` on stderr with `--log-format json`):
  - `sighup_builds_again_and_serves_the_new_web_files_and_the_new_server_code`: change `server/index.ts` and one web file of the app copy; signal; wait for `reloaded`; the ready line's `buildId` and the event's `build_id` differ; a client write runs the new hook; `GET /` has the new entry name.
  - `sighup_with_prebuilt_reads_the_directory_again`.
  - `a_build_that_fails_keeps_the_old_build` (a syntax error in `server/index.ts`: `reload_failed`; a write runs the old hook).
  - `a_changed_schema_is_refused_with_schema_changed`.
  - S5 (Review Focus 1) `two_signals_in_a_row_run_two_reloads_one_after_the_other_and_the_last_build_serves`: change the hook to `A`, signal, change it to `B`, signal at once; wait for two `reloaded` events (or for one, when the first reload read `B` already: then its build id is the id of `B`); the hook that runs after the last event is `B`; no event `reloaded` has a start before the end of the event before it (each event has `started_seq` and `ended_seq` from one counter of the `Reloader`; the test compares them). A unit test in `reload.rs` proves E6 without a build: a `Reloader` with a gate in its build step gets five `request()` calls while the first is held; after the gate opens, exactly two reloads ran.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test swap && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test reload` — Expected: compile error (`swap` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js -p ferrobase-sync -p ferrobase` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `serve: reload on SIGHUP through Pool::swap`.

### Task 8: The example app gets real server code

**Files:**
- Create: `e2e/server-code.spec.ts`
- Modify: `example/server/index.ts`; `example/packages/notes/schema.ts` (`noteCount: integer`, default 0, on `authors`; a write rule that no user passes, so that only server code sets it); `example/migrations/` (the migration that `ferrobase migrate` writes for the field; run the command, do not write it by hand); the generated files of `example/server/`; the note form of `example/app/` (it shows `error.field`'s message under the title input)

**Interfaces:**
- Consumes: the whole API of `ferrobase:server`; `FerrobaseError.field` and `.reason` of the client (plan 1, Task 14).
- Produces: the example of spec 16.3.

**Rules:**
- `example/server/index.ts` (the full file):

```ts
import { hooks, jobs, log, reject } from 'ferrobase:server'
import { and, eq } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'

const author = fields['notes/authors']

// A guard: a note's author must be the author row of the caller.
hooks.guard('notes/notes', 'create', async ({ user, values, db }) => {
    if (values.author == null) return
    const mine = await db.find('notes/authors', { where: and(eq(author.id, values.author), eq(author.user, user.id)) })
    if (mine.length === 0) throw reject('not_your_author', 'Choose your own author name', { field: 'author' })
})

hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
})

// The count of an author's notes, kept in the same transaction as the notes.
hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    const authors = new Set<string>()
    for (const change of changes) {
        if (change.record?.author) authors.add(change.record.author)
        if (change.old?.author) authors.add(change.old.author)
    }
    for (const id of authors) {
        const notes = await db.find('notes/notes', { where: eq(fields['notes/notes'].author, id) })
        await db.update('notes/authors', id, { noteCount: notes.length })
    }
})

hooks.after('notes/notes', 'create', ({ record, seq }) => {
    log.info('notes.created', 'a note was created', { id: record.id, seq })
})

jobs.define('note-digest', async ({ payload, db }: { payload: { author: string }; db: typeof import('ferrobase:server').db }) => {
    const notes = await db.find('notes/notes', { where: eq(fields['notes/notes'].author, payload.author) })
    log.info('notes.digest', 'the digest of an author', { author: payload.author, notes: notes.length })
})

hooks.before('notes/authors', 'create', async ({ record }) => {
    await jobs.enqueue('note-digest', { author: record.id }, { key: `digest:${record.id}`, delay: 1000 })
})
```

  Read `example/packages/notes/schema.ts` and `client/src/server.d.ts` first. If a name above differs from the schema or from the declared context types (the type of the job context), the file follows them; `pnpm exec tsc --noEmit` in `example/` is the judge. The find in the `beforeCommit` hook is bounded by 10,000 notes for each author: say so in a comment of the file.
- The web app catches the `FerrobaseError` of the insert and shows `error.message` beside the input that `error.field` names. Read the form component first; use its state and its style.

- [ ] **Step 1: Write the failing Playwright test** `e2e/server-code.spec.ts`:

```ts
import { expect, test } from '@playwright/test'
import { signIn } from './helpers'

test('an empty title shows the field error of the server on the form', async ({ page }) => {
    await signIn(page, 'alice')
    await page.getByLabel('Title').fill('   ')
    await page.getByRole('button', { name: 'Add note' }).click()
    await expect(page.getByRole('alert')).toHaveText('A note needs a title')
    await expect(page.getByLabel('Title')).toHaveAttribute('aria-invalid', 'true')
    await expect(page.getByRole('listitem')).toHaveCount(0)
})

test('a title is stored trimmed and the author count follows the notes', async ({ page }) => {
    await signIn(page, 'alice')
    await page.getByLabel('Title').fill('  hello  ')
    await page.getByRole('button', { name: 'Add note' }).click()
    await expect(page.getByRole('listitem').first()).toContainText('hello')
    await expect(page.getByTestId('author-note-count')).toHaveText('1')
})
```

  Read `e2e/notes.spec.ts` and its helpers first: use its sign-in helper, its labels and its roles (the names above are the intent; the real ones are in that file). The web app has no client-side check for an empty title in this path (if it has one, the test cannot reach the server: remove the client check, since the server's is the rule).
  - Rust, `crates/ferrobase/tests/serve.rs`: `the_example_guard_refuses_another_users_author` and `the_example_job_runs` (with `--job-retry-base-ms` left alone; the job's `delay` is 1 s of real time: the test waits on the stderr event `the digest of an author`, not on a time).
  - `crates/ferrobase-build/tests/server_module.rs`: `the_server_bundle_of_the_example_holds_no_code_of_the_schema_module` (the map's sources; spec 16.3).
- [ ] **Step 2: Run:** `cd e2e && FERROBASE_E2E_PORT=4300 pnpm exec playwright test server-code.spec.ts` (after a release build) — Expected: FAIL (no alert).
- [ ] **Step 3: Implement.** Run `ferrobase migrate` and `ferrobase types --app example` with the release binary; commit their output.
- [ ] **Step 3b: Measure the cost of a runtime for a call again, with the real server code of the example.** Build the example (`ferrobase build --app example --out <dir>`) and run the tool of plan 1's Task 12C three times on Linux and three times on macOS: `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo run --release -p ferrobase-js --features test-support --example call_load -- <dir>/server/index.js 10000`, and `CARGO_HOME=$HOME/code/vendor/cargo cargo run --release -p ferrobase-js --features test-support --example call_load -- <dir>/server/index.js 10000`. Add the numbers (for each system the median of the 3 runs, with the lowest and the highest, and the load of the machine) to section 14 of the facts file, under "The example app with its real server code". No test asserts them. Report them to the owner with the task: they can change the provisional defaults of `--shared-idle-runtimes` and `--shared-thread-memory-mb`, and the 16 MiB of `--shared-call-memory-mb` when the `malloc_size` of a loaded call runtime is near it (spec 21, risk 10).
- [ ] **Step 4: Run** the whole e2e suite with `FERROBASE_E2E_PORT=4300`, the prebuilt config, `pnpm exec tsc --noEmit` in `example/`, `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase -p ferrobase-build`, and the CI command `ferrobase migrate check --app example` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `example: real server code for the notes app, and the field error on the form`.

### Task 9: The boards fixture

**Files:**
- Create: `crates/ferrobase-js/tests/fixtures/boards/` (`packages/boards/schema.ts`, `server/index.ts`, `server/ferrobase-env.d.ts`, `server/ferrobase-fields.ts`, `package.json`, `tsconfig.json`); `crates/ferrobase/tests/boards.rs`
- Modify: —

**Interfaces:**
- Consumes: `start_built` (Task 5), `Client`, `Pool::settled`, `Jobs::idle`.
- Produces: the eight cases of spec 16.3, each with a test through a real client frame.

**Rules:**
- The schema: `projects` (`name`, `nextCardNumber`), `members` (`project`, `user`, `role`), `folders` (`project`, `parent` nullable), `cards` (`project`, `title`, `number`, `slug`, `secret`), `entries` (`project`, `posted` bool, `total`), `lines` (`entry`, `amount`). Rules: a member of the project can read and write; `secret` has a field read rule for owners.
- The eight cases, each a hook of `server/index.ts`:

| # | Case | Hook | Test asserts |
|---|---|---|---|
| 1 | Fill a secret on create | `before cards create`: `record.secret = crypto.randomUUID()` | the stored secret is a UUID; a client's sent secret is replaced; a member who is not an owner does not get the field |
| 2 | Compute a field from another | `before cards create` and `update`: `record.slug` from `record.title` | the slug of `"Hello World"` is `hello-world`, after create and after an update of the title |
| 3 | Refuse to remove the last owner | `before members delete` and `update`: `ctx.db.find` of the other owners | the delete of the only owner is `rejected` with `last_owner`; with two owners it passes |
| 4 | Reject a folder move that makes a cycle | `before folders update`: `ctx.db.sql` with a recursive CTE over `parent` | moving a folder under its own grandchild is `rejected` with `folder_cycle` and `field: 'parent'`; a legal move passes |
| 5 | A card number for each project | `before cards create`: read the project, `record.number = project.nextCardNumber`, `ctx.db.update` the project | 20 cards from 4 clients at one time (4 tasks, 5 writes each, all awaited): the numbers are 1 to 20 with no gap and no repeat |
| 6 | Refuse to delete a posted entry | `before entries delete` | `rejected` with `entry_posted`; an entry that is not posted is deleted |
| 7 | Restate an entry in `beforeCommit` | `beforeCommit lines`: sum the lines of each changed entry into `entries.total` (the hook of `lines` is registered after the hook of `entries`, if one exists) | a batch that inserts three lines gives the total in the same commit: the client's `change` frames of one `commit` hold the entry with the new total |
| 8 | Enqueue a job in a `before` hook | `before cards create`: `jobs.enqueue('card-notice', { card: record.id })`; the job writes a `notices` row | after `jobs.idle()` one notice; a rejected create (an empty title) leaves no job row |

- The SQL of case 4 is a template of the fixture with the folder id as a bound value.
- The generated files of the fixture are written by `ferrobase types` and committed; `tsc --noEmit` on the fixture passes (a test).

- [ ] **Step 1: Write the fixture's schema and the failing tests** in `crates/ferrobase/tests/boards.rs`: one `#[tokio::test]` for each case, named `case_1_…` to `case_8_…`, and `the_fixture_passes_tsc`. Each test starts `start_built("boards", …)`, connects real clients, and asserts the column "Test asserts". A final test, `each_case_has_its_hook`, reads `pool.registrations()` and asserts the count of registrations for each collection of the table, so that a test cannot pass with a hook that is not registered.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test boards` — Expected: FAIL (the fixture has no `server/index.ts`).
- [ ] **Step 3: Write `server/index.ts`** of the fixture.
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test boards` — Expected: PASS. A failure whose root cause is in the product (not in the fixture) is fixed in the product, with a test in the crate that owns the code.
- [ ] **Step 5: fmt, clippy, commit** `tests: the boards fixture, eight cases of real server code through the sync server`.

### Task 10: The fault tests

**Files:**
- Create: `crates/ferrobase/tests/faults.rs`, `crates/ferrobase/tests/jobs_property.rs`, `crates/ferrobase-js/tests/pool_model.rs`
- Modify: — (a failing fault test is fixed in the task's commit, in the crate that owns the code, at the root cause)

**Interfaces:**
- Consumes: `start_built`, `Built::{server, pool, jobs, clock}`, `TestServer::restart` (read it in `crates/ferrobase-sync/src/test_support.rs`; this task adds `Built::restart(self) -> Built`, which drops the server, the pool and the runner and opens the same data directory again with the same bundle), gates, `ferrobase_testlog`.
- Consumes also: `PoolCounts::{write_recreations, shared_recreations, waiting_calls, abandoned}`, `Pool::wait_for_counts`, `CallError` (plan 1, Tasks 12 and 12C); the events `after_hook_lost`, `job_attempt_failed` (with `outcome` and `reason`), `runtime_thread_abandoned`; the child-process form of `crates/ferrobase-js/tests/native_loops.rs`; `Database::close` (plan 1, Task 11W): `Built::restart` is an orderly stop, so the database keeps its id.
- **Test rules:** the rules of "Global Constraints". Each fault test ends by an event. A job that must fail one time reads `job.attempt` (module state does not last on a shared thread: each call has a new runtime).
- Produces: the fault table of spec 16.4, each row with its event and its mutation.

Each test ends by an event, never by a time. Each can fail: the column "Mutation" names a change of the production code that makes it fail.

| # | Fault | The test | Ends by | Mutation that makes it fail |
|---|---|---|---|---|
| F1 | A hook that never ends | `--hook-limit-ms`-equivalent `record: 30 ms`; the title `loop` makes `for (;;) {}` in a `before` hook. The client gets `hook_timeout`; the row is absent; a second client write commits; `pool.counts().write_recreations == 1` and `shared_recreations == 0`; the same key again runs the hook again (not stored) | the `writeResult` frames | The lease loop waits for the JS to stop: the first `writeResult` never comes (hang guard) |
| F2 | A hook that uses all memory | `memory_bytes: 16 MiB`; the client gets `server_error` with the fixed message; the row is absent; the next write commits; one recreation of a write runtime (`write_recreations == 1`); the `error` event has `outcome = out_of_memory` | the `writeResult` frames | `set_memory_limit` not called: the result is `hook_timeout`, not `server_error` |
| F3 | A reject in the middle of a batch | Five inserts in one frame; the hook rejects the fourth. No row; a second client with a `sub` gets no `change` frame before its next frame, which is the result of its own later write; the same key again gives the same `rejected` with `reason` and `field`, and the hook's count (in the message) did not go up | the frames | `finish_batch` runs for the first three ops before the fourth: the subscriber sees a `change` |
| F4 | A stop between the commit and an `after` hook | The `after` hook waits at a gate and would write a `ran` row; a `before` hook of the same write enqueues a job that writes a `job-ran` row. Commit; `built.restart()` with the gate still closed; then `jobs.idle()` and `pool.settled()`: the note row is there; no `ran` row; exactly one `job-ran` row. The twin, with no restart and the gate open, has the `ran` row | `settled()`, `idle()` | The backlog written to disk and replayed: a `ran` row appears. The enqueue made outside the transaction: 0 or 2 `job-ran` rows in the twin with a rejected write |
| F5 | A stop while a job runs | The job waits at a gate inside `db.get` (the gate is in a test-only hook of the Rust database call, `Database::hold_for_tests`), and writes its `attempt` to a row after it. `restart()`; `idle()`: one row with `attempt` 2; the job row is gone | `idle()` | `recover_jobs` not called: `idle()` resolves with no run, and the row count is 0 |
| F6 | A job that fails 5 times | Test R3 of Task 3, through `start_built` and a TypeScript job | `idle()` after each clock move | The attempt limit compared with `<=`: a sixth run |
| F7 | Two enqueues with one key | A hook enqueues with one key in two writes: one row while the first waits. Then the job waits at a gate (it runs); a third write enqueues: a second row; after the gate, `idle()`: the job ran 2 times | `idle()`, the gate | The unique index without `state = 'waiting'`: the third enqueue returns the first id, and the job runs 1 time |
| F8 | A pool swap with calls in flight | A `before` hook of bundle 1 holds a client write at a gate; `pool.swap(bundle 2)`; a second client's write runs bundle 2's hook and commits after the first (the writer is held): so the test opens the gate, and the two results come: the first row has bundle 1's title, the second has bundle 2's. An `after` run of bundle 1 that was queued before the swap runs bundle 2's `after` hook (it starts on the current generation) | the frames, `settled()` | `swap` drops the old generation at once: the first write gets `server_error` |
| F9 | A loop in a job | `turn_limit: 30 ms`, `shared_threads: 1`, `concurrency: 2`. Job A waits at a gate; job B waits at its gate and then loops. The test waits for the two gate requests and opens B's gate. A client write with a `before` hook commits. B: one `job_attempt_failed` with `outcome = timeout` and `reason = turn`. The test opens A's gate: A ends well with `attempt` 1. `shared_recreations == 0` | the `writeResult`, `idle()` | The interrupt handler reads no turn end: B never ends, and `idle()` hangs at the hang guard |
| F10 | A job that uses all memory of its runtime (run on Linux and on macOS) | `shared_call_memory_bytes: 16 MiB`, `shared_thread_memory_bytes: 48 MiB` (3 places), `shared_threads: 1`, `concurrency: 3`. Job A and an `after` run wait at gates; job B reads `job.attempt`, and at attempt 1 it waits at its gate and then fills memory; they hold the 3 places (the test waits for the three gate requests). Job C waits for a place (`wait_for_counts(|c| c.waiting_calls == 1)`); a client write with a hook is held at its own gate. The test opens B's gate. B: one `job_attempt_failed` with `outcome = out_of_memory`; C takes B's place and runs one time with `attempt` 1. The test opens the hook's gate: the client write commits. The test opens the gates of A and of the `after` run: `settled()` resolves with no `after_hook_lost` event, and A's result row has `attempt` 1. The test moves the clock by 10 s and awaits `idle()`: B's result row has `attempt` 2. `shared_recreations == 0` | `idle()`, `settled()`, the frame | The memory limit ends each started call of the thread (the rule of the first plan): A has `attempt` 2, and the log has `after_hook_lost` |
| F10b | A panic in a primitive of a job | The same set-up, and B calls `__test.panic()` in the place of the fill. B and A: one `job_attempt_failed` each with `outcome = recreated` and `reason = panic`; one `after_hook_lost` with `reason = panic`; C, which waited for a place and did not start, runs one time with `attempt` 1 on the new thread; the client write commits; after 10 s of the clock and `idle()`, A's and B's result rows have `attempt` 2. `shared_recreations == 1` | `idle()`, `settled()`, the frame | The end of a thread fails each call that has a place or waits for one: C has `attempt` 2 |
| F11 | A native loop in a job (a child process, as `crates/ferrobase-js/tests/native_loops.rs`) | `turn_limit: 30 ms`. The job runs a row of that file's table whose class is `abandoned` (the test asserts that the table has one), with `{ attempts: 1 }`. The child prints: one `error` event `runtime_thread_abandoned`; the job row is `failed` with `attempts` 1 and the error `runtime_thread_abandoned`; a client write commits; a second job runs on the new thread and ends well. A third job that waited at a gate on the same thread when the loop started has one `job_attempt_failed` with `outcome = recreated` and `reason = thread_abandoned` (each call runtime of an abandoned thread is lost with it). The parent asserts the five lines | the child's lines | No watchdog: the child never prints, and its watchdog ends it with status 3 |
| F12 | The end of a thread while a job has a transaction open | The set-up of case (b) of test J19 of plan 1's Task 13, through `start_built` and real client frames: job A opens `db.transaction`, creates note `n1` and waits at a gate; job B calls `__test.panic()`. A client write of note `n2` commits; `n1` is absent; the log has no `hook_timeout` event with `limit = db_transaction`. Then the test opens A's gate, moves the clock by 10 s, and awaits `idle()`: A ran again and `n1` is stored | the frames, `idle()` | The `TxHandle` outlives its call: the client write waits for the limit of `db.transaction`, and the `hook_timeout` event is there |

**The property test** (`jobs_property.rs`, spec 16.4, last row): a random script of 1 to 40 steps over the alphabet `Enqueue { key: Option<0..3>, delay: 0..120 s, in_rejected_write: bool }`, `FailNext(n)` (the next `n` runs of any job throw; the job reads a counter row), `Stop` (`restart()`), `Advance(ms)`. After the script: advance the clock by 2 hours 6 times, with `idle()` after each. Then assert, from the rows that the job wrote for each run (`job id`, `attempt`): (1) each enqueue of a committed write whose `enqueue` returned a new id has ended: its row is gone and it has a run that ended well, or its row is `failed`; (2) no job id of a rejected write has a run; (3) no job id has more runs than its attempt limit (5); (4) a job id's attempts are 1, 2, 3, … with no repeat. 64 cases; the count is in the test. Across the cases the test counts the jobs that ended done and the jobs that ended `failed`, and asserts that each count is above 0. Mutations: (a) the `Stop` path does not count the cut run → property 3 fails for a job that waits at a gate at each stop (the script generator makes "stop while running" by a `Hold` step that keeps the next run at a gate until the next `Stop`); (b) an enqueue of a rolled-back transaction keeps its row → property 2.

**The pool model tests** (`crates/ferrobase-js/tests/pool_model.rs`, spec 16.1, last line): the tests of the hybrid from the harness of plan 1's Task 1, against the real `Pool`. Each test is written again for the real API (`Pool::lease`, `Pool::place`, `Place::run`, gates); the name stays:
  - From `examples/pool_model/hybrid.rs`: `a_write_session_gets_its_runtime_while_the_shared_runtimes_are_full`; `a_loop_on_a_shared_runtime_stops_the_calls_of_that_runtime_and_no_write_session` (here `a_loop_on_a_shared_thread_holds_the_calls_of_that_thread_and_no_write_session`, with the turn limit: the other call of that thread runs after the turn limit ends the loop); `the_memory_limit_on_a_shared_runtime_ends_its_calls_and_no_write_session` (here `the_memory_limit_of_a_call_ends_only_that_call_and_no_write_session`: the other calls of the thread end well; the harness had one runtime for all calls, so its result differs); `criterion_1_a_global_of_a_cut_shared_call_is_refused_with_a_context_for_each_call` (here `criterion_1_a_cut_call_runs_no_js`: with the real engine the runtime of a cut call is dropped; the test cuts a call that has a pending job and an async loop, and asserts that no request and no log event of the call comes after the cut, in this call and in the next call of the thread); `criterion_1_work_left_behind_on_a_shared_runtime` (the work makes no database request after the end of its call).
  - The four cuts of subject 4, each with 8 other calls in flight (4 client writes with a hook at gates on write runtimes, 2 jobs and 2 `after` runs at gates on one shared thread): a job that loops; a job that waits beyond its limit; a job that reaches the memory limit; a job that can never end. For each cut the test asserts the result of each of the 8 other calls: for each of the four cuts, each of the 8 ends well after its gate opens (the memory limit of a call ends only that call). A fifth cut, a job that calls `__test.panic()`: the 4 client writes commit, the 2 jobs have one failed attempt (`runtime_recreated: panic`), and the 2 `after` runs are lost with their events. The same four cuts in a hook on a write runtime: each of the 8 other calls ends well.
  - Subject 5 for a write runtime (the six states of `examples/pool_model/model_a.rs`, each with its test): a cut hook makes no database request, no enqueue and no log event after the cut; a cut hook in the writer scope frees the writer after one statement at most.
  - Subject 5 for a `db.transaction` of a job: a job that is cut inside its callback frees the writer after one statement at most (the next client write commits; the test reads its frame), and makes no request after the cut.
  - The lock order: test J17 of plan 1's Task 13, here with 16 client writes and 4 jobs with transactions at one time, all awaited: each ends with `ok`, `server_busy` or a commit, and none ends with `hook_timeout`; the test asserts that at least one job transaction and one client write committed.

- [ ] **Step 1: Write the thirteen fault tests, the property test and the pool model tests.** F1 in full, as the pattern:

```rust
/// Fault F1 (spec 16.4): a hook that never ends.
/// Ends by: the two `writeResult` frames.
/// Mutation that makes it fail: `Lease::call` waits for the runtime's answer after the deadline (no `recv_timeout`):
/// the first `writeResult` never comes, and the hang guard ends the test.
#[tokio::test]
async fn f1_a_hook_that_never_ends() {
    let built = start_built("faults", PoolSettings { write_runtimes: 2, ..PoolSettings::default() }, JobSettings::default()).with_hook_limits(HookLimits { record: Duration::from_millis(30), ..HookLimits::default() }).await;
    let mut alice = Client::connect(built.server.port, "alice").await;
    let looped = alice.write_keyed("w1", "k1", json!([insert("notes/notes", note("n1", "loop", "alice"))])).await;
    assert_eq!(looped["error"], json!({"code": "hook_timeout", "message": "the server could not do this write in time"}));
    let next = alice.write_keyed("w2", "k2", json!([insert("notes/notes", note("n2", "fine", "alice"))])).await;
    assert_eq!(next["ok"], true, "the writer serves the next write");
    let rows = built.server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap();
    assert_eq!(rows.keys().collect::<Vec<_>>(), [&test_id("n2")], "the transaction of the first write was rolled back");
    assert_eq!(built.pool.counts().write_recreations, 1);
    // Not stored: the same key runs the hook again.
    let again = alice.write_keyed("w3", "k1", json!([insert("notes/notes", note("n1", "loop", "alice"))])).await;
    assert_eq!(again["error"]["code"], "hook_timeout");
    assert_eq!(built.pool.counts().write_recreations, 2);
    assert_eq!(built.pool.counts().shared_recreations, 0);
}
```

  The fixture `crates/ferrobase/tests/fixtures/faults/` has one `server/index.ts` whose hooks act on the title (`loop`, `fill`, `reject`, `hold`) and the jobs of F4 to F7.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test faults --test jobs_property && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test pool_model`
Expected: PASS, since the product code exists. That is why this task has Step 3.
- [ ] **Step 3: Prove that each test can fail.** For each row of the table and for the two mutations of the property test: apply the mutation, run the one test, see it fail (or hang at the hang guard, which is a failure), revert. A test that passes under its mutation is wrong: fix the test. Write the 15 results (13 faults and the 2 mutations of the property test) in the commit message body, one line each.
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace` and `git diff --stat` (no production file differs from before Step 3, except a root-cause fix that a fault test found) — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `tests: the fault tests of the JS runtime, each with the mutation that fails it`.

### Task 11: CI, the documents, and the removal of the harness

**Files:**
- Modify: `.github/workflows/ci.yml`; `README.md`; `client/README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (the changes that spec section 17 lists); `crates/ferrobase/tests/readme.rs`
- Delete: `crates/ferrobase-js/examples/pool_model/`; its `[[example]]` entry in `crates/ferrobase-js/Cargo.toml` (plan 1, Task 1 added it so that `cargo test` runs the tests of subject 5); the dev-dependencies of `ferrobase-js` that only the harness used

**Interfaces:**
- Consumes: all of part 3a.
- Produces: no code.

**Rules:**
- CI: the job `rust` installs the packages of `crates/ferrobase-js/tests/fixtures/boards` and of the new fixtures of `crates/ferrobase/tests/fixtures/` that have a `package.json` (as it does for `example` today); the job `client` runs `tsc --noEmit` on the boards fixture and `ferrobase types --app example` followed by `git diff --exit-code example/server` (the generated files are current); the job `e2e` runs the new spec with the others. No job gets a retry or a larger time-out.
- `README.md` gets a paragraph "Where code runs" in its section "Server code": the two kinds of runtime, and the table "What an app author can see differently on the two kinds" of spec 7.3, row for row; and a paragraph "The writer and the disk": a commit does not wait for the disk, a power loss can lose the last commits, and after a stop that was not clean each client takes new snapshots (spec 8.10), with the flag `--wal-ceiling-mb`.
- The example `crates/ferrobase-js/examples/call_load.rs` stays (E9); only `examples/pool_model/` is deleted.
- `README.md` gets a section "Server code" with: the directory and the entry; the eight exports with one example each (the example app's file is the source: the README test reads `example/server/index.ts` and asserts that each code block of the section is a part of it or compiles in the fixture of `client/tests/fixtures/server`); the four hook kinds and their order; the limits with their flags; jobs ("at least one run": a job must be safe to run again); the log and `--log-format json`; `SIGHUP`; the rule that `db` has full authority and `db.as(user)` has the user's; that raw SQL has no rule and no validation; the list of what 3a does not have (spec section 3).
- `client/README.md`: `@ferrobase/client/filter`, `@ferrobase/client/server`, `FerrobaseError.field` and `.reason`, the codes `rejected`, `server_error`, `server_busy`.
- The overall design: each change of spec section 17, in the words of that section, also rows 17 (the two kinds of runtime) and 18 (the writer and the disk) of 2026-12-07.
- Each document passes the STE check of the repository, if `tests/readme.rs` or CI has one (read them).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/readme.rs`: `the_readme_names_each_flag_of_the_server_code_settings` (the 25 flag names of Task 6, `--log-format` and `--wal-ceiling-mb`); `the_readme_has_the_table_of_the_two_kinds_of_runtime` (the 9 subjects of the table of spec 7.3, each as a row of the README's table); `the_readme_names_each_export_of_ferrobase_server` (8 names); `the_readme_names_each_error_code_of_server_code` (`rejected`, `server_error`, `hook_timeout`, `server_busy`, `unavailable_here`, `forbidden_sql`, `unknown_job`, `transaction_closed`); `the_code_blocks_of_the_server_code_section_compile` (write them to a copy of the server types fixture and run `tsc`; assert the count of blocks is above 5); `no_document_names_the_thin_slices_hooks` (`defineHooks`, `packages/<name>/server.ts`, `hook_rejected` are in no `.md` file outside `docs/plans` and `docs/specs`).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test readme` — Expected: FAIL (the README has no section "Server code").
- [ ] **Step 3: Write the documents, change CI, delete the harness.**
- [ ] **Step 4: Run** the whole proof of "After the last task", item 1.
- [ ] **Step 5: fmt, clippy, commit** `docs: server code in the README and the overall design; CI for the fixtures; the pool model harness is removed`.

---

## Corrections

Changes to this plan that the build or a ruling made. Each one binds the merge or the task that it names.

- **The merge with part 1c (the settings).** Task 6 made the 25 flags of server code with no other source. At the merge with 1c, the settings resolver of 1c fills the same values from its other sources with these names: the key section `serverCode.*` (for example `serverCode.writeRuntimes`) and the environment variables `FERROBASE_SERVER_CODE_*` (for example `FERROBASE_SERVER_CODE_WRITE_RUNTIMES`). The resolver fills the `Option` values of `ServerCodeFlags` before `ServerCodeFlags::settings()` makes the derived defaults and the checks (the ruling after review 5 of 3a, 2026-12-11).

## After the last task

1. Run the whole proof one time and keep the output: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets <features> -- -D warnings`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; in `client/`: `pnpm exec vitest run` and `pnpm exec tsc --noEmit`; in `example/`: `pnpm exec tsc --noEmit`; `target/release/ferrobase migrate check --app example`; in `e2e/`: `FERROBASE_E2E_PORT=4300 pnpm exec playwright test`, and the prebuilt config.
2. Read spec section 16 line by line against the tests. Each line has a test that an executor can name. A line with no test is a gap: add the test in the crate that owns the code, in a new commit.
3. Read spec section 3 ("Not in part 3a"). Nothing of that list is in the code: `fetch` throws, there is no route, no timer, no secret store.
4. Update spec section 18: each decision whose status is "open" or "waits for the owner" has its final status.
5. Report to the owner: the commits of the two plans; the chosen pool model and its numbers; the cost of a runtime for a call for the real example bundle (Task 8, Step 3b), the value of `kept_runtimes()` at the end of each e2e and fault run (it must be 0) and the owner's answer for the two provisional defaults; each decision of the two plans that an implementer changed; each ruling of spec section 18.1 that the build showed to be wrong; the 15 mutation results of Task 10 and the five of plan 1's Task 15; each fact of the facts file that was false.

## Self-review record

- **Spec coverage:** the table "Where each part of the spec is" has each section that plan 1 gave to this plan: 6.8, 7.5 to 7.7, 9.4, 11, 12, 13, 16.1 (the swap, the source map, the backlog, the pool model), 16.3, 16.4, 16.5 and 17.
- **Placeholders:** none. Each test is named with its inputs and its expected result; the tests that carry a decision or a fault are written out.
- **Types:** `Pool::settled`, `Jobs::idle`, `Clock::sleep_until`, `NewJob`, `ClaimedJob`, `JobEnd`, `StackMap`, `start_built` and `Built` have one form in each task that names them. The names of plan 1 are used with the signatures of plan 1's table.
- **Review Focus:** each of the five lines has a test: S5 (Task 7), E6 and E7 (Task 2), G4 (Task 4), A7 (Task 1).
- **Fault tests:** each of the thirteen rows of Task 10 names its event and its mutation; the property test names two.

### Self-review of 2026-12-07 (the hybrid)

Made after the tasks of this plan were changed. Plan 1's "Pre-flight scan" (rows B19 to B40) is the check of each name that this plan uses.

- **Spec coverage:** spec 7.4 (a lost `after` run: A10; an `after` run that fills its memory: A10b; a failed attempt of a job: R8, R8b, R10; the outcomes: G6, G8; the memory limit of a call and the end of a thread: F10, F10b, F12), 7.5 (the share of `after` runs: A4; a place for a job: R7), 7.6 (the two kinds in a generation: S4; a server session of the current generation: S7), 10.4 (an enqueue is a change: the three tests of Task 2), 11.3 and 11.4 (the permit is a place; the end of a thread is a failure of each started job: R8; the memory limit is a failure of one job: R8b), 12.2 (the span at each turn: G6; `reason`: G8, R10), 13 (25 flags and `ServerCodeSettings`: Task 6), 16.4 (the five new faults: F9, F10, F10b, F11, F12), 17 (rows 17 and 18: Task 11).
- **Names:** each consumer of plan 1's pool has the names of plan 1's Tasks 12B to 13 (the list under "Names that the tasks share"). Found and corrected: `Pool::lease(Class::After)` and `Pool::lease(Class::Job)` (Tasks 1, 3) are `Pool::place(Class::…)` with `Place::run`; `PoolSettings { size: 2 }` and `counts().recreations` (Task 10) are `write_runtimes` and `write_recreations`; the job context (Task 3) is the declared `JobContext`; `RuntimeSettings` of the binary (Tasks 6, 7, 11) is `ServerCodeSettings`; `CallScope::Outside` as a consumed type (Tasks 1, 3) is `serve_outside` behind `Place::run`. With the decision for a runtime for each call (2026-12-07): `shared_runtimes`, `shared_calls`, `shared_memory_bytes` and `idle_contexts` are `shared_threads`, `shared_call_memory_bytes`, `shared_thread_memory_bytes` and `idle_runtimes` (Tasks 1, 3, 4, 6, 7, 10); the tests that needed each call of a thread to end (A10, R8, G8, F10b, F12) use `__test.panic()`, and the memory limit has its own tests (A10b, R8b, F10); the example `context_load` is `call_load` (Tasks 8, 11).
- **Module state in tests:** test A5 of the first text read a module-level call count of an `after` hook. On a shared thread module state does not last, so the count is always 1, and the check would pass also when a run was made again. A5 now writes a row for each run. The new tests R8 and F10 read `job.attempt`, and no test of this plan reads module state of an `after` hook or a job.
- **Placeholders:** none in the changed text. "Under model (b)" lines are removed.
- **Paths:** the two paths of the omnidoc checkout in Task 4 are relative to that checkout now.
