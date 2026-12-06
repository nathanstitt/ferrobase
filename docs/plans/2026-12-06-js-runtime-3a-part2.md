# JS Runtime Part 3a, Plan 2 of 2: After Hooks, Jobs, the Log, the Swap, the Apps and the Fault Proofs

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**This plan is the second of two.** Part 3a has 26 tasks, which is too many for one plan. Plan 1 (`docs/plans/2026-12-06-js-runtime-3a.md`) made the pool, the server bundle, the database primitive, the `guard`, `before` and `beforeCommit` hooks and protocol version 6. This plan adds all that runs after a commit or outside a write. It starts only when each task of plan 1 is merged. An executor reads plan 1's sections "Global Constraints", "Decisions of this plan" and "Names that the tasks share" first: they bind here too.

**Goal:** `after` hooks and jobs run on the pool, each call of server code has a span and a mapped stack trace, `serve` has its settings and reloads on `SIGHUP`, and two apps and a set of fault tests prove part 3a.

**Architecture:** A second listener of `Options::on_commit` puts one run in the pool's backlog for each change that has an `after` hook. Jobs are rows of the table `_jobs` in the main database; an enqueue inside a transaction is a `TxRequest`, and one runner task claims a job with a writer command. Each call message to a runtime carries a `TraceContext`, so an event of server code is inside the span of its hook, its `write` and its `connection`. `Pool::swap` loads a new generation beside the old one.

**Tech Stack:** As plan 1; in addition `tracing-subscriber` with its `json` feature, `oxc_sourcemap` =9.0.0 in `ferrobase-js` (if Task 1 of plan 1 confirmed it), `tokio::signal::unix`.

**Spec:** `docs/specs/2026-12-06-js-runtime-3-design.md` (binding), sections 6.8, 7.5 to 7.7, 9.4, 11, 12, 13 and 16.3 to 16.5. The facts: `docs/plans/2026-12-06-js-runtime-3a-facts.md`.

## Global Constraints

The section "Global Constraints" of plan 1 applies, line for line. The lines that an executor of this plan breaks most easily:

- Each Cargo command is `CARGO_HOME=$HOME/code/vendor/cargo cargo …`. No `RUSTFLAGS`. pnpm or npm, never Bun. Playwright runs with `FERROBASE_E2E_PORT=4300`.
- Test first. A failing check is fixed at its root cause: never a second run, a larger time-out, a serial run or a skip.
- No test asserts an upper bound on elapsed time, and no test polls with a deadline. A test waits on `Pool::settled()`, `Jobs::idle()`, a commit, a log event or a gate that the test opens. Time in a job test is a `TestClock`; the test moves it.
- A check that passes because a step did not run is a failed check: a test of "the run never happens" also proves that the run can happen (the same test, or its twin, sees the run when the fault is absent).
- Each fault test names, in its doc comment, the mutation of the production code that makes it fail. The implementer applies the mutation one time by hand, sees the failure, reverts it, and writes the result in the commit message body.
- SQL text is never built from a variable value. The statements of `_jobs` are constants with bound values.
- No `unwrap()`, `expect()` or `#[allow]` on a production path. A span and an event of the runtime hold names, ids, counts and codes, never a field value of a record.
- The last commands of each task: `cargo test` for the touched crates; `cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny … cargo clippy --workspace --all-targets`; for `client/`, `example/` and `e2e/` changes their `tsc`, vitest and Playwright runs.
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
| E9 | The harness of plan 1's Task 1 (`crates/ferrobase-js/examples/pool_model/`) is deleted in Task 11. Its numbers stay in the spec and in the facts file. The tests of subjects 4 and 5 move, for the chosen model, to `crates/ferrobase-js/tests/pool_model.rs` in Task 10. | Spec 7.8: throwaway. Spec 16.1: the tests of subjects 4 and 5 stay. | None. |

## Review Focus

Each line names an input that the spec implies and that no proof of spec section 16 covers. The task in brackets has its test.

1. **A second `SIGHUP` while a reload builds.** Two signals in a row: the reloads run one after the other, the last build is the one that serves, and the site and the pool always have one build id. [Task 7, test S5]
2. **A job payload that is not JSON.** A function, a `bigint`, a cycle or 300 KiB of text: `jobs.enqueue` throws before a row is written; inside a hook, the hook can catch it and the write goes on. [Task 2, test E6]
3. **`log` with an `extra` that is cyclic or very large.** The call returns, the hook's result does not change, and the event has `extra_invalid = true` or `extra_cut = true` and at most 8 KiB of text. [Task 4, test G4]
4. **An `after` hook that writes its own collection.** The chain stops at the depth limit with one `error` event that names the chain; the pool settles; no run is left. [Task 1, test A7]
5. **A `delay` that is negative, `NaN` or very large.** `jobs.enqueue` throws a `TypeError` that names `delay`; no row is written; a `delay` of 0 and of 30 days pass. [Task 2, test E7]

## If the owner chose model (b)

Plan 1 says what changes in its Tasks 11 to 13. In this plan:

| Task | Under model (a) | Under model (b) |
|---|---|---|
| 1 | An `after` run takes a whole runtime (class `After`) | An `after` run takes one place on a runtime; many slow runs do not hold the write sessions out. Test A4 (the backlog) holds the places, not the runtimes |
| 3 | A job permit is a runtime | A job permit is a place; `--job-concurrency` counts calls. A recreation fails each job on that runtime as one attempt each: test R8 is added (`a_recreation_counts_one_attempt_for_each_job_on_the_runtime`) |
| 4 | The span is entered for the whole call | The span is entered at each turn of the call's future (`Instrument`), so two calls on one runtime never share a span. Test G6 is added: two calls that interleave log inside their own spans |
| 6 | No such flag | `--runtime-calls` (the calls for each runtime), a field of `RuntimeSettings` and of `PoolSettings` |
| 10 | The fault tests of a hook that never ends and of a hook that uses all memory assert that no other call fails | They assert the stated result for the other calls of the recreated runtime (a client write is not stored and its retry runs; an `after` run is logged as lost; a job counts one attempt), and that no runtime other than the one recreated loses a call |

Tasks 2, 5, 7, 8, 9 and 11 do not change.

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-js/src/after.rs`; `crates/ferrobase-js/tests/after.rs` | `crates/ferrobase-js/src/{pool.rs,queue.rs,server_module.js,lib.rs}`; `crates/ferrobase/src/lib.rs` (the listener); `crates/ferrobase-sync/src/test_support.rs` |
| 2 | `crates/ferrobase-data/src/jobs.rs`; `crates/ferrobase-data/tests/jobs_table.rs` | `crates/ferrobase-data/src/{database.rs,session.rs,tx.rs,raw_sql.rs,lib.rs}`; `crates/ferrobase-js/src/{primitives.rs,server_module.js}`; `crates/ferrobase-js/tests/primitives.rs` |
| 3 | `crates/ferrobase-js/src/jobs.rs`; `crates/ferrobase-js/tests/jobs.rs` | `crates/ferrobase-data/src/{database.rs,jobs.rs}` (the claim, the clock, the trim); `crates/ferrobase-sync/src/test_support.rs` (`TestClock`); `crates/ferrobase/src/lib.rs` |
| 4 | `crates/ferrobase-testlog/{Cargo.toml,src/lib.rs}`; `crates/ferrobase-js/src/trace.rs`; `crates/ferrobase-js/tests/logging.rs`; `crates/ferrobase-sync/tests/logging.rs` | `Cargo.toml` (the member); `crates/ferrobase-js/src/{runtime.rs,lease.rs,server_module.js}`; the `tests/support` collectors of plan 1 |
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
| `Clock::sleep_until`, `TestClock::advance` | Task 3 | 10 |
| `Jobs`, `Jobs::start`, `Jobs::idle()`, `JobSettings` | Task 3 | 6, 7, 8, 9, 10 |
| `ferrobase_testlog::{capture, Captured, Event}` | Task 4 | 5, 6, 7, 9, 10 |
| `TraceContext { dispatch, span }`, `TraceContext::capture()`, `run(f)` | Task 4 | 5 |
| `StackMap`, `StackMap::parse(map: &str)`, `map_stack(&self, stack: &str) -> String`, `map_position(&self, position: &str) -> String` | Task 5 | 9, 10 |
| `RuntimeSettings` (of `crates/ferrobase/src/lib.rs`), `LogFormat` | Task 6 | 7 |
| `Pool::swap(&self, bundle: Bundle) -> Result<(), PoolError>`, `Pool::generation()`, `reload::Reloader` | Task 7 | 10 |
| `tests/common/server_code.rs`: `start_built(app: &Path, settings) -> Built { server, pool, jobs, clock }` (builds a fixture app in process and starts a `TestServer` on it) | Task 5 | 9, 10 |

Names of plan 1 that this plan uses with no change: `HookSession`, `TxServer`, `TxRequest`, `TxReply`, `DbError`, `Origin`, `Operation`, `HookTable`, `HookLimits`, `Authority`, `Database::write_keyed_with`, `Database::transaction`, `Pool`, `PoolSettings`, `Lease`, `Class`, `Bundle`, `Registrations`, `start_with_pool`, `Change::by_record`, `Commit::origin`.

A task that finds an earlier interface wrong stops and reports. It does not change the interface alone.

## Where each part of the spec is

| Spec section | Task |
|---|---|
| 6.8 (`jobs.enqueue`, `log`) | 2, 4 |
| 7.5 (the `after` backlog; the job class) | 1, 3 |
| 7.6 (the swap, `SIGHUP`, `schema_changed`) | 7 |
| 7.7 (`Pool::settled`) | 1 |
| 9.4 (`after`) | 1 |
| 11.1, 11.2 (the table, enqueue) | 2 |
| 11.3, 11.4, 11.5, 11.6 (the runner, retries, the stop, `Jobs::idle`) | 3; the swap of 11.5 in 7 |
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

**Files:**
- Create: `crates/ferrobase-js/src/after.rs`; `crates/ferrobase-js/tests/after.rs`
- Modify: `crates/ferrobase-js/src/pool.rs`, `queue.rs`, `server_module.js`, `lib.rs`; `crates/ferrobase/src/lib.rs`; `crates/ferrobase-sync/src/test_support.rs` (`start_with_pool` installs the listener)

**Interfaces:**
- Consumes: `Commit { seq, changes, origin }`, `Change { collection, old, new, by_record }`, `HookTable::after`, `Pool::lease(Class::After)`, `PoolSettings::{after_backlog, call_limit}`, `CallScope::Outside` (plan 1).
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
- A set of dispatcher threads (as many as the pool size; they are OS threads that block on the queue's `Condvar`) takes a run, takes a lease of class `After`, and calls the function with the context `{ record, old, user, seq, db }` and the deadline `now + call_limit`. `db` is the global `db` (`CallScope::Outside`).
- A throw, a time-out or the memory limit: one `error` event with the collection, the operation, `seq` and `outcome`; no retry; the write stays. A rejection thrown in an `after` hook is an error like any other throw.
- `settled()` resolves when the backlog is empty and no run is in flight (a `tokio::sync::watch` of the count).
- Dropping the `Pool` ends the dispatcher threads: a queued run is lost (spec 9.4).

**Under model (b):** see the table at the top.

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
  - A4 `a_run_beyond_the_backlog_is_dropped_with_its_event` — `after_backlog: 2`, each runtime held by a gate; four commits: one `error` event `after_hook_dropped` for each run beyond the backlog, with `seq`; each of the four writes returned `Ok`; after the gate opens and `settled()`, the count of runs that ran plus the count of dropped events is the count of commits. The test asserts the dropped count is above 0.
  - A5 `a_throw_and_a_timeout_keep_the_write_and_are_logged_with_no_retry` — `call_limit: 30 ms` and `for (;;) {}`: the row is there; one `error` event with `outcome = "timeout"`; the hook's module-level call count (read by a later hook into a row) is 1.
  - A6 `a_change_by_raw_sql_only_fires_no_after_hook_and_a_cascaded_row_fires_one`.
  - A7 (Review Focus 4) `an_after_hook_that_writes_its_own_collection_stops_at_the_depth_limit`: `hooks.after('notes/notes', 'create', ({ record }) => db.create('notes/notes', { ...record, id: newId() }))`. With `depth: 3`: after `settled()`, the table has exactly 4 notes (depths 0 to 3); one `error` event `after_hook_depth` whose `chain` holds `notes/notes` 4 times. Mutation: the depth not passed from the commit to the run → the test never settles and hangs at its hang guard.
  - A8 `runs_of_one_commit_can_run_at_the_same_time_on_two_runtimes`: two changes in one commit; each run waits at its own gate; the test waits until `pool.counts()` shows 2 runs in flight (through `wait_for_counts`), then opens the gates.
  - A9 `a_dropped_pool_loses_its_queued_runs_and_the_row_stays` (the twin of the fault test of Task 10).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test after` — Expected: FAIL (`settled` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js -p ferrobase-sync -p ferrobase` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: after hooks, with a bounded backlog and Pool::settled`.

### Task 2: The jobs table and `jobs.enqueue`

**Files:**
- Create: `crates/ferrobase-data/src/jobs.rs`; `crates/ferrobase-data/tests/jobs_table.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`open_writer_connection`, a writer command for an enqueue outside a transaction, the wake), `session.rs`, `tx.rs`, `lib.rs`; `crates/ferrobase-js/src/primitives.rs`, `server_module.js`; `crates/ferrobase-js/tests/primitives.rs`

**Interfaces:**
- Consumes: `TxScope`, `begin_batch`, `finish_batch`, `new_ulid`, `Origin`, `Registrations::jobs`.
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
- Inside a transaction the insert is part of it. `finish_batch` reports "a job was added"; after the commit the writer sends the wake. A rolled-back transaction leaves no row and sends no wake.
- The raw-SQL authorizer of plan 1's Task 10 already refuses a write of `_jobs`: remove the hand-made table from that test's set-up.
- JS: `jobs.enqueue(name, payload, { delay, key })` with the checks of E4, in the order: `name` (a string, else `TypeError`; defined, else `unknown_job`), `delay`, `key`, `payload`. At load it throws `unavailable_here`. In a guard it throws `unavailable_here` (a guard reads only). It is permitted in the writer scope: it goes to the transaction.

- [ ] **Step 1: Write the failing tests.**

`crates/ferrobase-data/tests/jobs_table.rs`:
  - `an_enqueue_in_a_transaction_exists_exactly_when_it_commits`: `TxHandle::request(Enqueue)` then drop → 0 rows; then again with `Commit` → 1 row with `state = 'waiting'`, `attempts = 0`, the origin's request id, and `run_at = now + delay` (a `TestClock`).
  - `a_second_enqueue_with_one_key_returns_the_first_id_while_the_first_waits` and `…makes_a_second_row_when_the_first_runs` (set the first to `running` with `with_writer`).
  - `two_jobs_with_no_key_are_two_rows`.
  - `a_payload_of_256_kib_passes_and_one_byte_more_is_refused`.
  - `the_capture_ignores_the_jobs_table`: an enqueue alone makes a commit with no change, and no `seq` moves for an enqueue outside a record write — assert what the code does and state it: an enqueue outside a transaction does not raise `seq`.
  - `a_commit_that_added_a_job_wakes_the_runner_and_a_rollback_does_not` (`job_wake().changed()`; for the roll-back, a later commit with a job is the event that ends the wait, and the receiver's value went up by exactly 1).

`crates/ferrobase-js/tests/primitives.rs` (add):
  - E1 `enqueue_in_a_before_hook_is_part_of_the_write`: the hook enqueues and then rejects → 0 rows; without the reject → 1 row.
  - E2 `enqueue_outside_a_transaction_returns_the_id`; E3 `an_unknown_job_name_throws_unknown_job`; E4 `enqueue_at_load_and_in_a_guard_throws_unavailable_here`; E5 `enqueue_works_in_the_writer_scope`.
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
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test jobs_table && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test primitives` — Expected: compile error (`NewJob` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data -p ferrobase-js` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data, js: the jobs table and jobs.enqueue`.

### Task 3: The job runner

**Files:**
- Create: `crates/ferrobase-js/src/jobs.rs`; `crates/ferrobase-js/tests/jobs.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`WriterCommand::Jobs`, `Clock::sleep_until`, `trim`), `jobs.rs`; `crates/ferrobase-sync/src/test_support.rs` (`TestClock`); `crates/ferrobase/src/lib.rs` (`serve` starts the runner); `Cargo.toml` of `ferrobase-data` (E1)

**Interfaces:**
- Consumes: `Pool::lease(Class::Job)`, `Registrations::jobs`, `Database::job_wake`, `Options::clock`.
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
// Default: half of the pool (at least 1), 5, 10 s, 1 h, 7 days.
pub struct Jobs { /* … */ }
impl Jobs {
    /// Recovers the `running` rows, then starts the runner task on the current tokio runtime.
    pub fn start(pool: Arc<Pool>, database: Arc<Database>, settings: JobSettings) -> Result<Arc<Jobs>, WriteError>;
    /// Resolves when no job runs and no waiting job is due at the clock's time.
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static;
}
```

**Rules:**
- The loop (spec 11.3): take a job permit (a semaphore of `concurrency`); take a lease of class `Job` (on the blocking pool: it can wait); claim. With a job: spawn the run and loop. With no job: give the lease and the permit back, and wait on the first of `job_wake().changed()` and `clock.sleep_until(next_job_at)`; with no waiting job, on the wake only.
- A run: one call of the job's function with `{ payload, db, jobId, attempt }` (the names of `JobContext` in `server.d.ts`; read it) and the deadline `now + call_limit`; `CallScope::Outside`; the origin is `Origin { request_id: new_ulid(), caller: None, depth: 0 }`.
- The end: ok → `JobEnd::Done`. A throw, a time-out, the memory limit → a `warn` event `job_attempt_failed` with the job name, id, attempt and the error text (Task 5 maps the stack); then, with `limit = registration.attempts.unwrap_or(settings.attempts)`: `attempts < limit` → `Retry { run_at_ms: now + min(retry_base × 2^(attempts − 1), retry_max) }`; else `Failed` and the `error` event `job_failed`. The stored error is at most 8 KiB.
- A claimed job whose name the current bundle does not define: `Failed { error: "unknown_job" }` and an `error` event.
- `recover_jobs` runs in `Jobs::start` before the runner starts (spec 11.5).
- The writer's `trim` deletes `failed` rows whose `updated_at` is older than `failed_retention` (a bound value; `Options` gets the field `failed_job_retention`).
- `idle()` resolves when the count of running jobs is 0 and `next_job_at()` is absent or above `clock.now_ms()`. It checks again after each end of a run, each wake and each clock move.
- `TestClock::advance` resolves the waiters of `sleep_until` whose time is reached. `SystemClock::sleep_until` computes the duration from `now_ms` and uses `tokio::time::sleep`.

**Under model (b):** see the table at the top.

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
  - R7 `at_most_concurrency_jobs_run_at_one_time`: `concurrency: 1`, two jobs that wait at gates: `counts()` shows one run; open the first gate; the second starts.
  - R9 `recover_sets_running_rows_to_waiting_and_a_row_at_its_limit_to_failed`.
  - R10 `a_timeout_and_the_memory_limit_are_failed_attempts`.
  - R11 `the_trim_removes_a_failed_job_after_the_retention`.
  - R12 `a_job_step_that_enqueues_the_next_step_in_one_transaction_moves_forward_one_time`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test jobs` — Expected: compile error.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace` — Expected: all pass (each `Clock` implementation of the tests gets `sleep_until`).
- [ ] **Step 5: fmt, clippy, commit** `js, data: the job runner, with retries, recovery after a stop, and Jobs::idle`.

### Task 4: The log API, the spans of a call, the request id

**Files:**
- Create: `crates/ferrobase-testlog/Cargo.toml`, `src/lib.rs`; `crates/ferrobase-js/src/trace.rs`; `crates/ferrobase-js/tests/logging.rs`; `crates/ferrobase-sync/tests/logging.rs`
- Modify: `Cargo.toml` (the workspace member); `crates/ferrobase-js/src/runtime.rs`, `lease.rs`, `after.rs`, `jobs.rs`, `server_module.js`; the `tests/support` collectors of plan 1 (deleted; their tests use the crate)

**Interfaces:**
- Consumes: `/Users/nas/code/omnidoc/crates/testlog/src/lib.rs` and `/Users/nas/code/omnidoc/crates/render/src/trace.rs` (read them; the two new files follow them).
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
- Each call message to a runtime carries `TraceContext::capture()` of the caller. The runtime thread runs the call inside it.
- The span of a call (spec 12.2, item 2): name `ferrobase.guard`, `ferrobase.before`, `ferrobase.before_commit`, `ferrobase.after`, `ferrobase.job`; level `info` for a job and `debug` for a hook; the fields of the spec's table, each declared (empty where it is recorded late). `package` is `app`. `duration_us` and `outcome` (`ok`, `rejected`, `error`, `timeout`, `out_of_memory`) are recorded at the end. It replaces the `hook` span of the thin slice (gone since plan 1's Task 14; assert it).
- The request id: the hooks of a batch and the `after` runs of its commit have the write's id (`Origin::request_id`). A job run has its own id, and its span has `enqueued_by` (the job's `origin`).
- `log.debug/info/warn/error(context, message, extra)`: one event at that level, target `ferrobase::server_code`, fields `context`, `message`, `extra`. `extra` is the JSON text of the third argument; above 8 KiB it is cut at a character border and the event gets `extra_cut = true`; an `extra` that JSON cannot write is E5. A `context` or a `message` that is not a string is turned into one with `String()`. The call never throws.
- `console.*` keeps its event of plan 1 (`context = "console"`), now inside the span.
- Levels of the runtime's own events (spec 12.2, item 5): go through each event that plan 1 and Tasks 1 to 3 made, and set its level by the list. A rejection is `debug`.
- With `RUST_LOG=ferrobase::server_code=debug` only the events of server code are at `debug`: the target is the fixed text, not the module path.

**Under model (b):** see the table at the top.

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
  - G5 `no_event_of_the_runtime_holds_a_field_value`: a write with the title `SECRET-TITLE-7` through a guard, a `before` hook, a `beforeCommit` hook and an `after` hook that do not log, plus a hook that throws: no event and no span field of the capture holds `SECRET-TITLE-7`. The test asserts that the capture has more than 5 events.
  - G7 `a_rejection_is_a_debug_event_and_a_throw_is_an_error_event`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-sync --test logging && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test logging` — Expected: compile error (no crate `ferrobase_testlog`).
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
- Modify: `crates/ferrobase/src/lib.rs` (`Settings::runtime`, `RuntimeSettings`), `main.rs` (the flags, `init_tracing`); `Cargo.toml` (`tracing-subscriber` gets `json`)

**Interfaces:**
- Consumes: `PoolSettings`, `HookLimits`, `JobSettings`, `Options::failed_job_retention`.
- Produces:

```rust
/// Each limit of the runtime (spec section 13).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeSettings {
    pub pool_size: usize, pub memory_mb: usize, pub load_limit: Duration, pub hook_limit: Duration, pub before_commit_limit: Duration,
    pub transaction_hook_limit: Duration, pub guard_limit: Duration, pub call_limit: Duration, pub transaction_limit: Duration, pub hook_depth: u8,
    pub queue_limit: usize, pub queue_wait: Duration, pub after_hook_backlog: usize, pub job_concurrency: usize, pub job_attempts: u32,
    pub job_retry_base: Duration, pub job_retry_max: Duration, pub failed_job_retention: Duration,
}
impl Default for RuntimeSettings                      // the defaults of the spec's table
impl RuntimeSettings { pub fn pool(&self) -> PoolSettings; pub fn hooks(&self) -> HookLimits; pub fn jobs(&self) -> JobSettings; }
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)] pub enum LogFormat { Text, Json }
```

**Rules:**
- The 18 flags of the spec's table, with its exact names. A value of 0 for a size, a limit or a count is refused by clap with a message that names the flag (`--job-retry-base-ms` and the delays can be 0 only where the spec permits: none).
- `--log-format text|json` (default `text`) is a flag of `serve`. JSON: `fmt().json().with_current_span(true).with_span_list(true)` to stderr, as `omnidoc-cli`. The ready line on stdout does not change.
- `HOOK_TIME_LIMIT` of `lib.rs` goes.

**Under model (b):** see the table at the top.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/settings.rs`:
  - `the_defaults_are_those_of_the_spec` (a table of 18 lines against `RuntimeSettings::default()`; the pool size against `std::thread::available_parallelism()` with the floor 2).
  - `each_flag_sets_its_field`: a unit test of the clap parser: one command line with the 18 flags, each with a value that differs from the default; assert each field; assert that the list of flags in the test has 18 entries and equals the list that `serve --help` prints with a `--runtime`, `--hook`, `--before-commit`, `--transaction`, `--guard`, `--call`, `--after-hook`, `--job` or `--failed-job` prefix.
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
- Consumes: `Pool::start`'s loader, `load_build`, `build_web`, `Schema` version of the running server.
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
- A generation is the set of runtimes, the table, the `StackMap` and the build id. `lease` gives a runtime of the current generation; a queued call starts on the generation that is current when it starts. A runtime of an old generation is dropped when its lease ends and is never recreated. `Pool::registrations()` gives the current table.
- `swap` holds no lock of the queue while it loads.
- A job: a running job ends on its generation; a retry and each waiting job run on the current one (no code beyond the lease rule; a test).
- `serve` listens for `SIGHUP` (`tokio::signal::unix::signal(SignalKind::hangup())`) and calls `Reloader::request`. The reload: with `--prebuilt`, read the directory again; without, build into a new staging directory under `<data>/build`; verify the manifest; compare the schema version of the build with the running one (the function that `serve` uses at start to compute it): if it differs, `schema_changed`, and nothing changes; `Pool::swap`; then replace the static site and the hub's bundle id under one lock, together with the swap's last step, so that a request never sees web files of one build id with server code of another.
- A failed build, a failed verification or a refused bundle logs `reload_failed` with the code, and the server goes on with the old build.

- [ ] **Step 1: Write the failing tests.**

`crates/ferrobase-js/tests/swap.rs`:
  - S1 `a_held_call_ends_on_the_old_generation_while_a_new_call_runs_the_new_code`: bundle 1's hook waits at a gate and then sets the title `one`; `swap(bundle 2)` (title `two`); a new call gives `two` while the first is held; open the gate: the first gives `one`. `generation()` is `(1, "b2")`.
  - S2 `a_refused_bundle_changes_nothing` (a throw at load; a registration for an unknown collection): `swap` is `Err`; `generation()` is `(0, "b1")`; a call gives `one`.
  - S3 `a_queued_call_starts_on_the_current_generation`.
  - S4 `an_old_runtime_is_dropped_when_its_call_ends` (`counts()` has the live runtimes of each generation).
  - S6 `a_waiting_job_runs_on_the_new_generation_and_a_retry_too`.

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
- Produces: the fault table of spec 16.4, each row with its event and its mutation.

Each test ends by an event, never by a time. Each can fail: the column "Mutation" names a change of the production code that makes it fail.

| # | Fault | The test | Ends by | Mutation that makes it fail |
|---|---|---|---|---|
| F1 | A hook that never ends | `--hook-limit-ms`-equivalent `record: 30 ms`; the title `loop` makes `for (;;) {}` in a `before` hook. The client gets `hook_timeout`; the row is absent; a second client write commits; `pool.counts().recreations == 1`; the same key again runs the hook again (not stored) | the `writeResult` frames | The lease loop waits for the JS to stop: the first `writeResult` never comes (hang guard) |
| F2 | A hook that uses all memory | `memory_bytes: 16 MiB`; the client gets `server_error` with the fixed message; the row is absent; the next write commits; one recreation; the `error` event has `outcome = out_of_memory` | the `writeResult` frames | `set_memory_limit` not called: the result is `hook_timeout`, not `server_error` |
| F3 | A reject in the middle of a batch | Five inserts in one frame; the hook rejects the fourth. No row; a second client with a `sub` gets no `change` frame before its next frame, which is the result of its own later write; the same key again gives the same `rejected` with `reason` and `field`, and the hook's count (in the message) did not go up | the frames | `finish_batch` runs for the first three ops before the fourth: the subscriber sees a `change` |
| F4 | A stop between the commit and an `after` hook | The `after` hook waits at a gate and would write a `ran` row; a `before` hook of the same write enqueues a job that writes a `job-ran` row. Commit; `built.restart()` with the gate still closed; then `jobs.idle()` and `pool.settled()`: the note row is there; no `ran` row; exactly one `job-ran` row. The twin, with no restart and the gate open, has the `ran` row | `settled()`, `idle()` | The backlog written to disk and replayed: a `ran` row appears. The enqueue made outside the transaction: 0 or 2 `job-ran` rows in the twin with a rejected write |
| F5 | A stop while a job runs | The job waits at a gate inside `db.get` (the gate is in a test-only hook of the Rust database call, `Database::hold_for_tests`), and writes its `attempt` to a row after it. `restart()`; `idle()`: one row with `attempt` 2; the job row is gone | `idle()` | `recover_jobs` not called: `idle()` resolves with no run, and the row count is 0 |
| F6 | A job that fails 5 times | Test R3 of Task 3, through `start_built` and a TypeScript job | `idle()` after each clock move | The attempt limit compared with `<=`: a sixth run |
| F7 | Two enqueues with one key | A hook enqueues with one key in two writes: one row while the first waits. Then the job waits at a gate (it runs); a third write enqueues: a second row; after the gate, `idle()`: the job ran 2 times | `idle()`, the gate | The unique index without `state = 'waiting'`: the third enqueue returns the first id, and the job runs 1 time |
| F8 | A pool swap with calls in flight | A `before` hook of bundle 1 holds a client write at a gate; `pool.swap(bundle 2)`; a second client's write runs bundle 2's hook and commits after the first (the writer is held): so the test opens the gate, and the two results come: the first row has bundle 1's title, the second has bundle 2's. An `after` run of bundle 1 that was queued before the swap runs bundle 2's `after` hook (it starts on the current generation) | the frames, `settled()` | `swap` drops the old generation at once: the first write gets `server_error` |

**The property test** (`jobs_property.rs`, spec 16.4, last row): a random script of 1 to 40 steps over the alphabet `Enqueue { key: Option<0..3>, delay: 0..120 s, in_rejected_write: bool }`, `FailNext(n)` (the next `n` runs of any job throw; the job reads a counter row), `Stop` (`restart()`), `Advance(ms)`. After the script: advance the clock by 2 hours 6 times, with `idle()` after each. Then assert, from the rows that the job wrote for each run (`job id`, `attempt`): (1) each enqueue of a committed write whose `enqueue` returned a new id has ended: its row is gone and it has a run that ended well, or its row is `failed`; (2) no job id of a rejected write has a run; (3) no job id has more runs than its attempt limit (5); (4) a job id's attempts are 1, 2, 3, … with no repeat. 64 cases; the count is in the test. Across the cases the test counts the jobs that ended done and the jobs that ended `failed`, and asserts that each count is above 0. Mutations: (a) the `Stop` path does not count the cut run → property 3 fails for a job that waits at a gate at each stop (the script generator makes "stop while running" by a `Hold` step that keeps the next run at a gate until the next `Stop`); (b) an enqueue of a rolled-back transaction keeps its row → property 2.

**The pool model tests** (`crates/ferrobase-js/tests/pool_model.rs`, spec 16.1, last line): the tests of subject 4 (the four cuts with other calls in flight) and of subject 5 (no database request, no enqueue and no log event of a cut call after the cut; a cut call in the writer scope frees the writer after one statement at most) from the harness of plan 1's Task 1, for the chosen model, against the real `Pool`. Under model (a), "the other calls" are on other runtimes, and each ends well.

- [ ] **Step 1: Write the eight fault tests, the property test and the pool model tests.** F1 in full, as the pattern:

```rust
/// Fault F1 (spec 16.4): a hook that never ends.
/// Ends by: the two `writeResult` frames.
/// Mutation that makes it fail: `Lease::call` waits for the runtime's answer after the deadline (no `recv_timeout`):
/// the first `writeResult` never comes, and the hang guard ends the test.
#[tokio::test]
async fn f1_a_hook_that_never_ends() {
    let built = start_built("faults", PoolSettings { size: 2, ..PoolSettings::default() }, JobSettings::default()).with_hook_limits(HookLimits { record: Duration::from_millis(30), ..HookLimits::default() }).await;
    let mut alice = Client::connect(built.server.port, "alice").await;
    let looped = alice.write_keyed("w1", "k1", json!([insert("notes/notes", note("n1", "loop", "alice"))])).await;
    assert_eq!(looped["error"], json!({"code": "hook_timeout", "message": "the server could not do this write in time"}));
    let next = alice.write_keyed("w2", "k2", json!([insert("notes/notes", note("n2", "fine", "alice"))])).await;
    assert_eq!(next["ok"], true, "the writer serves the next write");
    let rows = built.server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap();
    assert_eq!(rows.keys().collect::<Vec<_>>(), [&test_id("n2")], "the transaction of the first write was rolled back");
    assert_eq!(built.pool.counts().recreations, 1);
    // Not stored: the same key runs the hook again.
    let again = alice.write_keyed("w3", "k1", json!([insert("notes/notes", note("n1", "loop", "alice"))])).await;
    assert_eq!(again["error"]["code"], "hook_timeout");
    assert_eq!(built.pool.counts().recreations, 2);
}
```

  The fixture `crates/ferrobase/tests/fixtures/faults/` has one `server/index.ts` whose hooks act on the title (`loop`, `fill`, `reject`, `hold`) and the jobs of F4 to F7.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test faults --test jobs_property && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test pool_model`
Expected: PASS, since the product code exists. That is why this task has Step 3.
- [ ] **Step 3: Prove that each test can fail.** For each row of the table and for the two mutations of the property test: apply the mutation, run the one test, see it fail (or hang at the hang guard, which is a failure), revert. A test that passes under its mutation is wrong: fix the test. Write the ten results in the commit message body, one line each.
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
- `README.md` gets a section "Server code" with: the directory and the entry; the eight exports with one example each (the example app's file is the source: the README test reads `example/server/index.ts` and asserts that each code block of the section is a part of it or compiles in the fixture of `client/tests/fixtures/server`); the four hook kinds and their order; the limits with their flags; jobs ("at least one run": a job must be safe to run again); the log and `--log-format json`; `SIGHUP`; the rule that `db` has full authority and `db.as(user)` has the user's; that raw SQL has no rule and no validation; the list of what 3a does not have (spec section 3).
- `client/README.md`: `@ferrobase/client/filter`, `@ferrobase/client/server`, `FerrobaseError.field` and `.reason`, the codes `rejected`, `server_error`, `server_busy`.
- The overall design: each change of spec section 17, in the words of that section.
- Each document passes the STE check of the repository, if `tests/readme.rs` or CI has one (read them).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/readme.rs`: `the_readme_names_each_flag_of_the_runtime_settings` (the 18 flag names of Task 6 and `--log-format`); `the_readme_names_each_export_of_ferrobase_server` (8 names); `the_readme_names_each_error_code_of_server_code` (`rejected`, `server_error`, `hook_timeout`, `server_busy`, `unavailable_here`, `forbidden_sql`, `unknown_job`, `transaction_closed`); `the_code_blocks_of_the_server_code_section_compile` (write them to a copy of the server types fixture and run `tsc`; assert the count of blocks is above 5); `no_document_names_the_thin_slices_hooks` (`defineHooks`, `packages/<name>/server.ts`, `hook_rejected` are in no `.md` file outside `docs/plans` and `docs/specs`).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test readme` — Expected: FAIL (the README has no section "Server code").
- [ ] **Step 3: Write the documents, change CI, delete the harness.**
- [ ] **Step 4: Run** the whole proof of "After the last task", item 1.
- [ ] **Step 5: fmt, clippy, commit** `docs: server code in the README and the overall design; CI for the fixtures; the pool model harness is removed`.

---

## After the last task

1. Run the whole proof one time and keep the output: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; in `client/`: `pnpm exec vitest run` and `pnpm exec tsc --noEmit`; in `example/`: `pnpm exec tsc --noEmit`; `target/release/ferrobase migrate check --app example`; in `e2e/`: `FERROBASE_E2E_PORT=4300 pnpm exec playwright test`, and the prebuilt config.
2. Read spec section 16 line by line against the tests. Each line has a test that an executor can name. A line with no test is a gap: add the test in the crate that owns the code, in a new commit.
3. Read spec section 3 ("Not in part 3a"). Nothing of that list is in the code: `fetch` throws, there is no route, no timer, no secret store.
4. Update spec section 18: each decision whose status is "open" or "waits for the owner" has its final status.
5. Report to the owner: the commits of the two plans; the chosen pool model and its numbers; each decision of the two plans that an implementer changed; the ten mutation results of Task 10 and the four of plan 1's Task 15; each fact of the facts file that was false.

## Self-review record

- **Spec coverage:** the table "Where each part of the spec is" has each section that plan 1 gave to this plan: 6.8, 7.5 to 7.7, 9.4, 11, 12, 13, 16.1 (the swap, the source map, the backlog, the pool model), 16.3, 16.4, 16.5 and 17.
- **Placeholders:** none. Each test is named with its inputs and its expected result; the tests that carry a decision or a fault are written out.
- **Types:** `Pool::settled`, `Jobs::idle`, `Clock::sleep_until`, `NewJob`, `ClaimedJob`, `JobEnd`, `StackMap`, `start_built` and `Built` have one form in each task that names them. The names of plan 1 are used with the signatures of plan 1's table.
- **Review Focus:** each of the five lines has a test: S5 (Task 7), E6 and E7 (Task 2), G4 (Task 4), A7 (Task 1).
- **Fault tests:** each of the eight rows of Task 10 names its event and its mutation; the property test names two.
