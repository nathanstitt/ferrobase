# JS Runtime Part 3a, Plan 1 of 2: Pool, Bundle, Database Primitive, In-Transaction Hooks

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**This plan is the first of two.** Part 3a has 31 tasks (20 in this plan, 11 in plan 2), which is too many for one plan. The seam is the commit: plan 1 ends with a server that runs `guard`, `before` and `beforeCommit` hooks on a runtime pool, with the database primitive, the authority checks and protocol version 6. Plan 2 (`docs/plans/2026-12-06-js-runtime-3a-part2.md`) adds all that runs after a commit or outside a write: `after` hooks, jobs, the log, stack traces, the settings, the swap, the example app, the fixture app, the fault tests and the documents. Plan 2 starts only when each task of plan 1 is merged.

**Goal:** Package server code in `<app>/server/` runs in a pool of QuickJS runtimes, reads and writes the database through `db` with full authority or with the rules of a user, and changes or rejects a client's write inside its transaction.

**The state of this plan (2026-12-07).** Tasks 1 to 11 are built. The owner decided the pool model on 2026-12-07: the hybrid, with a runtime for each call on the shared threads (spec sections 7.1 to 7.8 and 18.1; the first decision of that day, a context for each call, was replaced after Task 12A and the probes of the facts file, section 13), and the rule of the writer and the disk (spec section 8.10). So the tasks that are not built were written again; Tasks 12B, 12C and 12D, and parts of 12 and 13, were written a second time for a runtime for each call. Task 12A is built. Their order is: **11W, 12A, 12B, 12, 12C, 12D, 13, 14, 15**. The section "Pre-flight scan" lists each pair of tasks that share a file or an interface, with a ruling for each conflict.

**Architecture:** `ferrobase build` bundles `<app>/server/index.ts` into one ES module in the build output, under the build id. `ferrobase-js` gets a pool of two kinds of OS thread, each with a mailbox and limits. A **write runtime** has its own thread and runs the hooks of one write at a time; a `Lease` of it implements the trait `HookSession` of `ferrobase-data`. A **shared thread** runs each other call (in this plan: a test entry; in plan 2: `after` runs and jobs), many at one time, each in a JS runtime of its own with its own memory limit; a `Place` runs one such call. A write or a transaction of a call on a shared thread takes a write runtime for its hooks (a server session). JS never runs on the writer thread: the writer sends a hook call to the lease and serves the database requests of that hook on the open transaction (`TxServer`) until the result comes. The rule checks of `db.as(user)`, `can` and `authorize` are the three functions `authorize_insert`, `authorize_update` and `authorize_delete`, which `apply` calls for a client's write.

**Tech Stack:** Rust 1.100.1 (edition 2024), rquickjs =0.15.0 (features decided by Task 1), rusqlite 0.37 (bundled SQLite; `preupdate_hook`, which turns on `hooks`), rolldown =1.3.2, oxc_sourcemap =9.0.0, tokio 1, tracing 0.1, proptest; TypeScript, vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-06-js-runtime-3-design.md` (binding; an executor reads all of it). Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 6. The null rules: `docs/specs/2026-12-04-null-three-valued-logic-design.md`.

## Global Constraints

- Work in the worktree that the runner names. Use absolute paths. Do not touch a different checkout of this repository or of a different project. The instruction files of a different project do not apply. The checkout of the omnidoc Rust port, when the runner names one, is read-only.
- **The base is the code after the merge of `null-logic`.** The first step of Task 1 checks it: `PROTOCOL_VERSION` is 5 (`crates/ferrobase-sync/src/protocol.rs`) and `FORMAT_VERSION` is 4 (`crates/ferrobase-data/src/schema.rs`). If not, STOP and report. Part 3a takes protocol version 6. It does not change the format of the compiled schema.
- Each Cargo command is `CARGO_HOME=$HOME/code/vendor/cargo cargo …`. Do not set `RUSTFLAGS`. From Task 11W on, each Cargo command of a task has the full environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. The two `CARGO_PROFILE_…` values keep the debug data of a test build small.
- Use pnpm or npm only. Never use Bun. Start no container. No Node, Bun or Deno in the build path or in the server.
- Playwright runs with `FERROBASE_E2E_PORT=4300`.
- Test first: each task writes its failing tests, sees them fail, and then writes the code.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time-out, a serial run or a skip. Do not ask if a failure is older than the task.
- No test asserts an upper bound on elapsed time. No test polls with a deadline. No test sleeps. A test waits on an event: a frame, a `commit` of a known number, a gate that the test opens, a log event, a channel message, a count of the pool (`Pool::wait_for_counts`). A time limit is tested with a small setting and with code that never ends, or with an injected timer that only the test moves (`HookTimer` through `RuntimeThread::start_with_timer`, `Pool::start_with_timer` and `Options::hook_timer`; `TestTimer`). A hang guard (a wait that fails the test after 60 s) is permitted: it is a failure path only, and no passing test reaches it.
- **Each task from 11W on states these rules again in one line ("Test rules") and its tests obey them.** A reviewer refuses a test that sleeps, that polls, or that asserts that a thing took less than a time.
- A check that passes because a step did not run is a failed check. A test that reads a fixture, a list or a set of generated cases asserts that it is not empty. A scripted hook counts its calls, and the test asserts the count.
- SQL text is never built from a variable value. Bind each value. An identifier in SQL text comes only from a validated schema name or a constant. The text of `db.sql` is the constant parts of the app's template, joined with `?` markers by Rust; a value never goes into it.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path. Workspace lints stay: `unsafe_code = "forbid"`, `missing_docs`, pedantic clippy. Each public item has a doc comment.
- Each new error variant gets its code in the `code()` function of its type (no catch-all arm).
- A span and an event of the runtime hold names, ids, counts and codes, never a field value of a record.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- The last commands of each task: `cargo test` for the crates that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets <features> -- -D warnings` (`CARGO_BUILD_WARNINGS` is not a Cargo setting: only `-D warnings` after `--` denies the warnings). A task that touches `client/` also runs `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`, after `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase` when a Rust file changed. Each must pass.
- Ids in tests are ULIDs: `test_id("name")` (Rust), `testId('name')` (TypeScript).
- TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Documents, comments and messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. Small commits. Do not push. An implementer dispatches no subagent.

## Decisions of this plan

Each decision is the owner's to overturn. "Cost" is the effect if the decision is wrong.

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| D1 | Part 3a is two plan files. Between the plans, `after` hooks and `jobs.define` register and pass the checks, an `after` hook does not run, and `jobs.enqueue` throws `unavailable_here`. No build of that state is released. | 31 tasks. The seam is the commit: plan 1 is all that runs before it. | Plan 2 cannot start early. |
| D2 | The harness of Task 1 is `crates/ferrobase-js/examples/pool_model/`. It has its own small writer thread on `rusqlite` (a dev-dependency of the example) and 16 tokio tasks in the place of 16 sockets. It measures from the send of a write to its result, with no WebSocket. The last task of plan 2 deletes it. | Spec 7.8 puts the small models in `ferrobase-js`. The write path with sessions does not exist before Task 7, and the socket cost is the same in the two models. | The numbers of subject 1 are lower than those of a real server by the same amount for the two models. The criteria compare ratios. |
| D3 | The old hook path stays until Task 14. `apply` runs the old `Hooks` call and then the new `before` hooks. `build_server_bundle` (IIFE) stays beside the new `build_server_module`. Task 14 removes `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks`, `HookRuntime`, `crates/ferrobase/src/hooks.rs`, `defineHooks` and `packages/*/server.ts`. | The tree builds and each suite is green after each task. The example's title hook works at each commit. | Seven tasks carry two hook paths. Task 14 has a test that greps for each removed name. |
| D4 | The public query functions of `Database` that only the sync server calls keep their `&User` parameter. The inner functions (`condition`, `project_row`, `Collection::check_filter`, `apply`) take `&Authority`. Server code reads through two new functions, `get_record` and `find_records`, which take `&Authority` and use the same `condition`. | Spec 10.2 wants one code path for the rule, which is `condition`. A change of each `query_*` signature touches about 75 call sites and proves nothing more. | A later reader of spec 8.3 looks for `Authority` in `query_ordered`. The doc comment of `condition` names this decision. |
| D5 | `db.find` reads exactly `limit` rows (a plain `LIMIT`), in the order of `orderBy`, then `id`. It does not extend the result through ties, as the window of a `sub` does. `limit` is 1 to 10,000. | Server code asks for a row count ("the two newest"). A window with ties is for a live view. | A caller that pages by a field with ties must add `id` to the cursor. Spec 6.3 gives the page form with `id`. |
| D6 | An argument of a primitive that has the wrong JavaScript type (a number for a collection, an `orderBy` that is not an array) throws a `TypeError` with the name of the primitive and of the argument. It is not a `FerrobaseError`. | Spec 14.1 has no code for it, and it is a defect of the code, not a state of the data. | A hook that sorts errors by `code` sees `undefined` for it. |
| D7 | The table `_writes` gets the columns `field` and `reason`. A data directory with the old shape is refused at open with `OpenError::OldDataDirectory`, as `_tombstones` is today. | A stored `rejected` must give the same answer again, with `reason` and `field` (spec 16.2). | A developer deletes a local data directory one time. |
| D8 | A record crosses the thread border as JSON text, as today. The JS half of `ferrobase:server` is one fixed script, `crates/ferrobase-js/src/server_module.js`. Each primitive is one native function that takes one JSON text and returns a Promise of one JSON text. | No value becomes script text, and the native function cannot throw on a value type. | One JSON encode and decode for each request. Task 1 measures it (risk 4). |
| D9 | Tests that need a built TypeScript bundle are in `crates/ferrobase/tests/` (that crate depends on the build crate). Tests of the pool in `crates/ferrobase-js/tests/` load an ES module that is written by hand in the test. | `ferrobase-js` and `ferrobase-sync` must not depend on Rolldown: the CI part `sync` would build it. | None. |
| D10 | New code of the data core is in new files: `session.rs` (the traits and their types), `authority.rs` (`Authority`, `authorize_*`, `check`), `tx.rs` (`TxScope`, the transaction command), `raw_sql.rs` (the authorizer, the progress handler, the raw statement), `server_read.rs` (`get_record`, `find_records`). `database.rs` keeps `apply` and the writer loop and is not split. | `database.rs` has 3,576 lines. A split of it is a different change. | None. |
| D11 | Removed on 2026-12-07. It gave `PoolSettings` a share of the runtimes for write sessions (`write_share`). Under the hybrid, the write runtimes are that share, and no such field exists. | The owner's decision for the hybrid. | None. |
| D12 | The primitives of `ferrobase:server` are not frozen against the app: server code is trusted (spec 15.1). The module object is frozen, so a wrong assignment (`db.get = …`) throws. | Spec 7.3: nothing is isolated between two calls on one write runtime. | None. |
| D13 | One call engine for the two kinds of runtime (`RuntimeKind::Write`, `RuntimeKind::Shared`), in `crates/ferrobase-js/src/engine.rs`. The runtime thread serves its mailbox one message at a time, holds the resolve function of each primitive's promise, and runs the JS of one call at a time. No future of a call is spawned into the runtime. | Spec 7.1 and 18.1 (Q9, Q11). It gives the right deadline to the interrupt handler, the span of a call at each turn, the log budget of a call, and "no JS of a cut call after the cut". It also removes the lost wake-up of facts section 7, item 9. | If `rquickjs` cannot hold a resolve function (Task 12A proves it), the owner decides the fallback before Task 12B. |
| D14 | A call names its function with `CallTarget` of `ferrobase-js` (`Hook`, `After`, `Job`). `HookKind` of the data core keeps its three kinds (`Guard`, `Before`, `BeforeCommit`): the data core never calls an `after` hook or a job. | The plans as written had no interface to call an `after` hook or a job (spec 18.1, X3). | A rename. |
| D15 | Each top-level call on a shared thread goes through `Place::run(TopCall)`. A record write or a transaction of such a call takes its write runtime through `Pool::server_session`, before its command goes to the writer. | Spec 8.2 (the lock order), 8.4, 8.5. | A deadlock class; test J17 holds the order. |
| D16 | Task 11W (the writer and the disk) comes before Task 12A. It touches only the data core, the sync client and `serve`, and no file of the pool. | It does not depend on the pool, and the pool tasks then run against the writer that the product has. | None. |
| D17 | The engine patch for the native loops is on hold (the owner, 2026-12-07). No task depends on it. A native loop ends by the watchdog and the abandonment of its thread (Tasks 12B and 12C). | Spec 7.4. | An abandoned thread holds one core until the process ends. |

## Review Focus

Each line names an input that the spec implies and that no proof of spec section 16 covers. The task in brackets has its test.

1. **A hook that starts a database call and does not await it.** `ctx.db.update(…)` with no `await`, then the hook returns. The write of the floating promise is not stored after the call ended, the batch result does not depend on thread timing, and the log has the `warn` event `floating_promise`. [Task 12, test P7]
2. **A hook in the style of the thin slice.** `return { ...record, title }` in a `before` hook: the write fails with `server_error`, no row is stored, and the `error` event names the hook and says "change `record` in place". [Task 13, test J9]
3. **A value that JSON or the schema cannot hold.** A hook sets a field to `undefined`, to `NaN`, to a `Date` object or to 2^53 + 1: the write fails with `invalid_row` and `field`. It is never stored as null. [Task 13, test J10]
4. **A hook that catches the error of a database call and goes on.** `try { await ctx.db.as(user).update(…) } catch {}` gets `rule_denied`; the transaction is still usable, the hook's later write is stored, and the batch commits. [Task 13, test J11]
5. **A read in a hook sees the batch so far.** In a batch of two inserts, the `before` hook of the second finds the first with `ctx.db.find`, and does not find its own record. [Task 13, test J12]

## The pool model is decided

The owner chose the hybrid on 2026-12-07, and on the same day, after the facts of the job queue, a runtime for each call on the shared threads in the place of a context for each call (spec 7.8 and 18.1, rows A to A9; facts file, section 13). The memory limit of such a call is 16 MiB, and a shared thread has a total (2 GiB, a ruling). This section replaces "If the owner chooses model (b)". The words of the tasks:

- A **write runtime** runs write sessions: the guards, the `before` hooks and the `beforeCommit` hooks of one batch or of one explicit transaction. One top-level call at a time, one runtime with one context for the life of its thread (until a recreation).
- A **shared thread** runs each other top-level call. Each call has its own runtime (a **call runtime**), with one context. A **place** is the right to run one call there; a thread has its total divided by the memory of one call as its places.
- A **server session** is a write runtime that the write or the transaction of a call on a shared thread holds for its guards and hooks.
- A **kept runtime** is a runtime that the engine did not drop because a JS value was left in it (spec 7.4).
- A **turn** is the JS of one call between two waits.

Tasks 2 to 10 are built and do not change: the traits `HookSession`, `TxServer` and `ServerCode`, the API of spec section 6 and the errors are the same under the hybrid. Task 11 is built; Task 12B changes its runtime thread.

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-js/examples/pool_model/{main.rs,model_a.rs,model_b.rs,writer.rs,report.rs}`; `crates/ferrobase-js/tests/quickjs_facts.rs`; `docs/plans/2026-12-06-js-runtime-3a-facts.md` | `Cargo.toml` (rquickjs features), `crates/ferrobase-js/Cargo.toml`, `crates/ferrobase-data/tests/sqlite_facts.rs`, `crates/ferrobase-build/tests/facts.rs`, the spec (sections 7.8, 18, 21) |
| 2 | `client/src/filter.ts`, `client/src/server.d.ts`, `client/tests/filter.test.ts`, `client/tests/server-types.test.ts`, `client/tests/fixtures/server/` | `client/src/schema.ts`, `client/package.json` |
| 3 | `crates/ferrobase-build/src/server_module.rs`, `server_npm.rs`; `crates/ferrobase-build/tests/server_module.rs`, `tests/fixture-server-*` | `crates/ferrobase-build/src/lib.rs`, `error.rs`, `web.rs`, `server_bundle.rs` (`is_server_code`) |
| 4 | — | `crates/ferrobase-build/src/output.rs`, `web.rs`; `crates/ferrobase/src/lib.rs` (`load_build`), `static_files.rs`, `build_command.rs`; `tests/output.rs`, `crates/ferrobase/tests/build_command.rs`, `serve.rs`, `static_files.rs`, `e2e/start-server.sh` |
| 5 | `crates/ferrobase/src/types_command.rs`, `crates/ferrobase/tests/types_command.rs` | `crates/ferrobase/src/main.rs`, `lib.rs`, `build_command.rs`; `crates/ferrobase-build/src/server_module.rs`, `error.rs` |
| 6 | `crates/ferrobase-data/src/authority.rs`, `server_read.rs`; `crates/ferrobase-data/tests/authority.rs`, `server_read.rs` | `crates/ferrobase-data/src/database.rs`, `schema.rs`, `lib.rs` |
| 7 | `crates/ferrobase-data/src/session.rs`; `crates/ferrobase-data/tests/support/scripted.rs`, `tests/hook_session.rs` | `crates/ferrobase-data/src/database.rs`, `lib.rs`, `write_key.rs`; each test that names `InvalidRow` or `HookTimeout` |
| 8 | `crates/ferrobase-data/src/tx.rs`; `crates/ferrobase-data/tests/transaction.rs` | `crates/ferrobase-data/src/database.rs`, `session.rs`, `lib.rs` |
| 9 | `crates/ferrobase-data/tests/before_commit.rs` | `crates/ferrobase-data/src/database.rs`, `capture.rs`, `tx.rs` |
| 10 | `crates/ferrobase-data/src/raw_sql.rs`; `crates/ferrobase-data/tests/raw_sql.rs` | `crates/ferrobase-data/src/tx.rs`, `capture.rs`, `stamp.rs`, `database.rs` |
| 11 | `crates/ferrobase-js/src/{runtime.rs,server_module.js,table.rs,error.rs}`; `crates/ferrobase-js/tests/load.rs` | `crates/ferrobase-js/src/lib.rs`, `Cargo.toml` |
| 11W | `crates/ferrobase-data/tests/{durability.rs,wal_ceiling.rs}` | `crates/ferrobase-data/src/{database.rs,session.rs,tx.rs,raw_sql.rs,lib.rs}`, `crates/ferrobase-data/tests/sqlite_facts.rs`, each file that names `wait_for_disk`; `crates/ferrobase-sync/src/test_support.rs`, `crates/ferrobase-sync/tests/reconnect.rs`; `crates/ferrobase/src/{lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/tests/serve.rs`; `client/src/{connection.ts,key-subscriptions.ts}`, `client/tests/{connection.test.ts,keys.test.ts,aggregate.test.ts}`; `README.md` (one sentence, if a README test needs it) |
| 12A | — | `crates/ferrobase-js/tests/quickjs_facts.rs`; `docs/plans/2026-12-06-js-runtime-3a-facts.md` (section 12); the spec (section 21, risk 9) |
| 12B | `crates/ferrobase-js/src/{engine.rs,call.rs}`; `crates/ferrobase-js/tests/engine.rs`, `tests/support/mod.rs` | `crates/ferrobase-js/src/{runtime.rs,server_module.js,error.rs,lib.rs}` |
| 12 | `crates/ferrobase-js/src/{pool.rs,lease.rs,queue.rs}`; `crates/ferrobase-js/tests/{pool.rs,limits.rs}` | `crates/ferrobase-js/src/lib.rs`, `Cargo.toml` (`ferrobase-data` as a dependency, if it is not one), `tests/support/mod.rs` |
| 12C | `crates/ferrobase-js/src/{shared.rs,watchdog.rs}`; `crates/ferrobase-js/tests/{shared_pool.rs,shared_abandon.rs,shared_kept.rs}`; `crates/ferrobase-js/examples/call_load.rs` | `crates/ferrobase-js/src/{pool.rs,queue.rs,lib.rs}`, `Cargo.toml` (the example); the facts file (section 14); the spec (section 21, risk 10) |
| 12D | `crates/ferrobase-js/tests/server_sessions.rs` | `crates/ferrobase-js/src/{pool.rs,queue.rs,lease.rs}` |
| 13 | `crates/ferrobase-js/src/primitives.rs`; `crates/ferrobase-js/tests/primitives.rs` | `crates/ferrobase-js/src/{server_module.js,engine.rs,lease.rs,shared.rs,pool.rs}`; `crates/ferrobase-js/tests/pool.rs` (test P7); `client/src/filter-core.ts`, `client/tests/filter.test.ts` |
| 14 | `crates/ferrobase-sync/tests/hooks.rs`, `example/server/index.ts`, `example/server/ferrobase-env.d.ts`, `example/server/ferrobase-fields.ts` | `crates/ferrobase-sync/src/{server.rs,protocol.rs,test_support.rs}`, `crates/ferrobase/src/lib.rs`, `client/src/protocol.ts`, `connection.ts`; each sync test that calls `start`; removes the files of D3 |
| 15 | `crates/ferrobase/tests/authority_property.rs`, `crates/ferrobase/tests/server_sql.rs`, `crates/ferrobase/tests/server_filters.rs`, `crates/ferrobase/tests/fixtures/authority/` | — |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `fieldRefs`, `Filter<A>`, `toFilterJson(filter)`, `filterAddress(filter)` (`client/src/filter.ts`) | Task 2 | 5, 13, 15 |
| `ServerModule { code: String, map: String, warnings: Vec<Diagnostic> }`, `build_server_module(app: &Path) -> Result<ServerModule, BuildError>` | Task 3 | 4, 5, 14, 15 |
| `BuildManifest::server: ServerFiles { entry, map, files }`, `FORMAT_VERSION = 2` | Task 4 | 14; plan 2 |
| `Authority`, `authorize_insert`, `authorize_update`, `authorize_delete`, `Database::check`, `get_record`, `find_records`, `MAX_FIND_ROWS` | Task 6 | 7 to 15 |
| `Origin`, `Operation`, `HookKind`, `HookTable`, `HookCall`, `HookInput`, `HookReply`, `HookError`, `Limit`, `HookLimits`, `HookSession`, `TxServer`, `TxRequest`, `TxReply`, `DbError`, `ServerCode`, `Busy`, `NoServerCode`, `Written`, `Database::write_keyed_with` | Task 7 | 8 to 15; plan 2 |
| `TxScope`, `Database::transaction`, `TxHandle` | Task 8 | 9, 10, 13 |
| `RecordChange`, `Change::by_record`, `Commit::origin` | Task 9 | 13; plan 2 |
| `SqlValue`, `forbidden_sql` | Task 10 | 13, 15 |
| `Bundle`, `LoadError`, `Registrations`, `Registration`, `RawRegistration`, `RuntimeThread`, `RuntimeSettings` (of `ferrobase-js`: the limits of one runtime), `THREAD_GRACE`, `abandoned_threads()` | Task 11 | 12B, 12, 12C; plan 2 |
| `Durability`, `Options::{durability, wal_ceiling}`, `DEFAULT_WAL_CEILING`, `QueryError::Stopped` (code `server_busy`), `Database::close`, `Database::stop_unclean_for_tests`, `Database::read_for_tests`, `TestServer::restart_unclean` | Task 11W | 13, 14; plan 2 (Tasks 6, 10) |
| `RuntimeKind`, `CallTarget`, `CallStart`, `CallEvent`, `CallEnd`, `TimeoutOf`, `ThreadGone`, `RuntimeThread::{start_kind, begin, answer, cut, running, recreations}`; `tests/support/mod.rs`: `Driver`, `TestTimer`, `Gate`, `collect_events`, `HANG_GUARD` | Task 12B | 12, 12C, 12D, 13; plan 2 |
| `Pool`, `PoolSettings`, `PoolCounts`, `PoolError`, `Lease`, `Pool::{start, start_with_timer, attach, registrations, lease, counts, wait_for_counts}` | Task 12 | 12C, 12D, 13, 14, 15; plan 2 |
| `Class`, `TopCall`, `CallError`, `Place`, `Pool::{place, run_for_tests}` | Task 12C | 13, 15; plan 2 |
| `SessionFor`, `Pool::{server_session, no_hooks_session}` | Task 12D | 13; plan 2 (Task 7) |
| `CallScope`, `Outside`, `serve_outside`, `hook_request` (all `pub(crate)`) | Task 13 | plan 2 (Tasks 1, 2, 3) |
| `ErrorBody { code, message, field, reason }`, `PROTOCOL_VERSION = 6`, `Hub::attach_server_code`, `test_support::start_with_server_code` | Task 14 | 15; plan 2 |

A task that finds an earlier interface wrong stops and reports. It does not change the interface alone.

## Where each part of the spec is

| Spec section | Task |
|---|---|
| 5.1 (the directory, the web guard) | 3; the removal of the thin slice's layout in 14 |
| 5.2, 5.3 (TypeScript, npm modules) | 3 |
| 5.4, 5.5 (the output, `serve`) | 4 |
| 6.1 (registration) | 11 |
| 6.2, 6.3 (a record, reads and record writes) | 6 (Rust), 13 (JS) |
| 6.4 (transactions) | 8 (Rust), 13 (JS) |
| 6.5 (raw SQL) | 10 (Rust), 13 (JS), 15 (proof) |
| 6.6 (authority checks) | 6 (Rust), 13 (JS), 15 (proof) |
| 6.7 (`reject`, `newId`, the globals) | 11 (globals), 13 (`reject`, `newId`) |
| 6.8 (jobs and the log) | plan 2 |
| 6.9 (types) | 2 (declarations), 5 (`ferrobase types`) |
| 6.10 (filters) | 2 (builder), 13 (the `db` call), 15 (proof) |
| 7.1 (the two kinds, one call at a time on a thread) | 12A (the engine facts), 12B (the engine, a runtime for each call), 12 (write runtimes), 12C (shared threads) |
| 7.2 (loading; the load of a call runtime) | 11; 12B |
| 7.3 (what survives; the end of a call) | 12B (the end of a call, module state), 12 and 12C (through the pool) |
| 7.4 (limits and recreation) | 12B (the interrupt handler, the turn limit, the memory limit of a call, the drop of a runtime and the kept runtimes, the log budget), 12 (a write runtime), 12C (a shared thread, its total and its places, the watchdog), 14 (the orderly stop at `kept_runtimes_full`) |
| 7.5 (the queues) | 12 (client sessions), 12C (places, the share of `after` runs), 12D (server sessions). The `after` backlog and the job permit: plan 2 |
| 7.6, 7.7 (the swap, `settled`) | plan 2 |
| 7.8 (the pool model) | 1 (the measurement); the decision is in the spec |
| 8.1, 8.3, 8.7, 8.8 (the write path, limits, depth) | 7 |
| 8.2 (the lock order) | 7 (runtime, then writer); 12D and 13 (a place, then a write runtime, then the writer; test J17) |
| 8.4 (one batch; a write of server code) | 7 (a batch); 12D and 13 (a server session) |
| 8.5 (an explicit transaction) | 8 (the writer); 13 (the session before the command; the wait for "begun") |
| 8.6 (the writer scope) | 13 |
| 8.9 (guards, back-pressure) | 12 (queue), 12D (server sessions), 14 (guards, back-pressure through the server) |
| 8.10 (the writer and the disk) | 11W |
| 9.1 (`guard`) | 7 (inside a transaction), 12 (`Pool::guard`), 14 (a client batch) |
| 9.2 (`before`) | 7, 13 |
| 9.3 (`beforeCommit`) | 9 |
| 9.4 (`after`) | plan 2 |
| 9.5 (order) | 7, 9 |
| 10 (the database primitive in Rust) | 6, 8, 9, 10 |
| 11, 12 (jobs, logging) | plan 2. The JS `log` and `console` make plain `tracing` events from Task 11 |
| 13 (settings) | `HookLimits` in 7, `PoolSettings` in 12; `--wal-ceiling-mb` in 11W; the other flags of `serve` in plan 2 |
| 14 (errors and codes) | 7 (`WriteError`), 11W (`server_busy` of a stopped read, and the client's retry), 13 (`FerrobaseError` in JS, `server_busy` in JS), 14 (the wire, the client) |
| 15 (security) | 3 (the bundle), 4 (never served), 10 and 15 (the authorizer), 15 (the proof of one rule path) |
| 16.1 | 11, 12A, 12B, 12, 12C, 12D, 13; the swap, the source map and the pool model tests in plan 2 |
| 16.2 | 7, 8, 9, 10, 14, 15; "the writer and the disk" in 11W |
| 16.3, 16.4, 16.5 | plan 2; the build fixtures of 16.3 in 3 and 5; "a stop that was not clean" of 16.4 in 11W |
| 18.1 (the decisions of 2026-12-07) | Q1, Q2, Q17, Q18: 12, 12C. Q3, Q4, Q6, Q21: 12D, 13. Q5: 12D. Q7 to Q16, Q20, Q22: 12B, 12C. Q19: 12C. Q23, Q24: no code (plan 2, Task 11 writes the table into the README). Q25: plan 2, Task 7. Q26: no code. W1 to W9: 11W. X1: plan 2, Task 2. X2: plan 2, Task 6. X3: 12B |
| 21 (risks) | 1 (risks 1 to 8), and again where the code is: 2 (risk 8), 3 (risk 7); 12A (risk 9); 12C (risks 10 and 11); 11W (risk 12) |

## Pre-flight scan

Written on 2026-12-07, for the tasks that are not built (11W to 15, and plan 2), against each other and against the code of Tasks 1 to 11 as it is in the tree. "Built" means: the signature was read in the code. Part A has each file that two tasks or more touch. Part B has each interface that one task produces and another consumes. A row with **Conflict** or **Gap** has a ruling, and the task that owns the ruling has its text. An executor who finds a row false stops and reports.

### Part A: files that two tasks or more touch

| # | File | Tasks | Result | Ruling |
|---|---|---|---|---|
| A1 | `crates/ferrobase-data/src/database.rs` | Built 6 to 10; 11W; plan 2 Tasks 2, 3 | **Conflict** (order): 11W reads the WAL size after each commit; plan 2 Task 2 changes when a transaction commits; plan 2 Task 3 adds a field to `Options` | 11W first. Plan 2 Task 2 keeps the read of the WAL size after its commit path. `Options` gets `durability` and `wal_ceiling` (11W) and `failed_job_retention` (plan 2 Task 3): different fields |
| A2 | `crates/ferrobase-data/src/session.rs` | Built 7; 11W (doc comments only); plan 2 Task 2 (`TxRequest::Enqueue`) | Agrees | — |
| A3 | `crates/ferrobase-data/src/tx.rs` | Built 8; 11W (`wait_for_disk` in its test module); plan 2 Task 2 (the commit of a transaction that enqueued) | Agrees. Task 13 does not change it: the wait for "begun" is bounded at the caller | — |
| A4 | `crates/ferrobase-data/src/raw_sql.rs` | Built 10; 11W (an interrupt of a stopped read is `server_busy`); plan 2 Task 2 (a test's hand-made `_jobs` table goes) | Agrees | — |
| A5 | `crates/ferrobase-data/tests/sqlite_facts.rs` | Built 1; 11W | Agrees (additions) | — |
| A6 | `crates/ferrobase-sync/src/test_support.rs` | Built; 11W (`restart_unclean`, `Durability::Off`); 14 (the `hooks` parameter goes; `start_with_pool`); plan 2 Tasks 1, 3 | **Conflict** (order): 14 rewrites each `start*` function | 11W first; 14 keeps `restart_unclean` |
| A7 | `crates/ferrobase/src/lib.rs` | Built 4, 5; 11W (`Settings::storage`, the orderly stop); 14 (`serve` with the pool); plan 2 Tasks 1, 3, 6 (`Settings::server_code`), 7 (the reload) | **Conflict** (order): each rewrites a part of `serve` | The orderly stop of 11W stays through 14 and plan 2 Task 7: `SIGHUP` joins the same wait as `SIGTERM` and `SIGINT`. `Settings` gets `storage` (11W) and `server_code` (plan 2 Task 6) |
| A8 | `crates/ferrobase/src/main.rs` | 11W (`--wal-ceiling-mb`); plan 2 Task 6 (25 flags, `--log-format`) | Agrees: the flag of 11W is not one of the 25 | — |
| A9 | `client/src/connection.ts` | 11W (`server_busy` of a `sub` and an `agg` goes out again); 14 (protocol 6, `field` and `reason`, the codes of a write) | Agrees: 14's rule for `server_busy` of a write is another branch of `handleError` | 14 adds `server_busy` to `ServerErrorCode` only when 11W did not |
| A10 | `crates/ferrobase-js/src/runtime.rs` | Built 11; 12B | **Conflict under the hybrid**: the built thread has one runtime with one context, no call message, a handler that stops at any past deadline, one `idle()` for each turn, a log budget that is never set back, a drop that does not stop JS, and a drop of the runtime with no guard | 12B changes each; its tests N5, N5b, N6, N9, N14, N18, K1, K5 |
| A11 | `crates/ferrobase-js/src/server_module.js` | Built 11; 12B (the bridge, `__test`); 13 (the API); plan 2 Tasks 1, 2, 4 | Agrees (in this order) | — |
| A12 | `crates/ferrobase-js/tests/support/mod.rs` | 12B (creates it); 12 (`MemoryTx`); plan 2 Task 4 (the collector moves to `ferrobase_testlog`) | **Conflict in the plan as written**: Task 12 created it, but Task 12B needs it first | 12B creates it |
| A13 | `crates/ferrobase-js/src/pool.rs`, `queue.rs` | 12 (creates); 12C; 12D; 13 (`pool.rs`); plan 2 Tasks 1, 5, 7 | Agrees (in this order) | — |
| A14 | `crates/ferrobase-js/src/lease.rs` | 12 (creates); 12D; 13 (the parser of a hook's requests); plan 2 Task 4 | Agrees | — |
| A15 | `crates/ferrobase-js/src/engine.rs`, `shared.rs` | 12B and 12C (create); 13 (the scope of a call, `serve_outside`); plan 2 Task 4 (`CallStart::trace`, the span at each turn) | Agrees | — |
| A16 | `crates/ferrobase-js/tests/pool.rs`, `tests/limits.rs` | 12 (creates); 13 (P7 and L8 use the real `db`) | Agrees | — |
| A17 | `crates/ferrobase-js/tests/primitives.rs` | 13 (creates); plan 2 Task 2 (E1 to E7) | Agrees | — |
| A18 | `crates/ferrobase-js/tests/quickjs_facts.rs` | Built 1; 12A | Agrees (additions) | — |
| A19 | `docs/plans/2026-12-06-js-runtime-3a-facts.md` | Built 1; the writer measurement (section 11, written); 12A (section 12, written); the probes of the job queue (section 13, written); 12C | **Conflict** (the drafts gave section 11 to 12A, and section 13 to 12C) | Section 11 is the writer; section 12 is 12A's; section 13 is the job queue and a runtime for each call; 12C writes section 14 |
| A23 | `crates/ferrobase-js/tests/quickjs_facts.rs` | Built 1, 12A; 12B (Step 0: the ten tests of the facts file, section 13.7) | Agrees: 12B adds tests and uses the helpers of the file; it changes no test of 12A | — |
| A20 | `client/src/filter-core.ts` | Built 2; 13 (the JSON writer under `Symbol.for('ferrobase.filter')`) | **Conflict in the plan as written**: Task 13 named `client/src/filter.ts`, which only exports since the fix of Task 2 | 13 changes `filter-core.ts` |
| A21 | `crates/ferrobase-js/Cargo.toml` | Built 11; 12C (the example `call_load`); plan 2 Tasks 5, 11 | Agrees. Plan 2 Task 11 deletes the example `pool_model` and keeps `call_load` | — |
| A22 | `crates/ferrobase-js/examples/pool_model/` | Built 1; plan 2 Task 10 (its tests move to the real pool), Task 11 (deleted) | Agrees. No task of this plan changes it | — |

### Part B: interfaces

| # | Producer | What it produces | Consumer | Result | Ruling |
|---|---|---|---|---|---|
| B1 | Built 7 | `HookSession::call(&mut self, HookCall, &mut dyn TxServer, Instant) -> Result<HookReply, HookError>` | 12 (`impl HookSession for Lease`) | Agrees | — |
| B2 | Built 7 | `HookKind { Guard, Before, BeforeCommit }`: no `after` hook, no job | Plan 2 Tasks 1, 3 ("takes a lease and calls the function") | **Conflict in the plans as written**: no interface could call an `after` hook or a job | `CallTarget` (12B) and `Place::run(TopCall)` (12C). `HookKind` does not change (D14) |
| B3 | Built 7 | `ServerCode::session(&self, &[Op])`, `guard(&self, &mut dyn HookSession, &User, &[Op], &[Option<Row>])` | 12, 13, 14 | Agrees | — |
| B4 | Built 6 (owner fixes) | `Database::stored_rows(&User, &[(CollectionName, RowId)])` | 12 (the caller of `guard`), 13, 14 | Agrees. The first text of Task 6 had no user: each consumer passes the user | — |
| B5 | Built 8 | `Database::transaction(Origin, Box<dyn HookSession>)`: the session is not optional | 13 | **Conflict under the hybrid**: `Lease::nested` is gone, and a transaction with no hook needs a session with no runtime | `Pool::server_session` and `Pool::no_hooks_session` (12D) |
| B6 | Built 8 | `started.recv()` in `Database::transaction` has no time-out | 13 | **Gap** (the ledger's note) | 13 bounds the wait at the caller, by the end of the call, and drops the handle; test J21. `tx.rs` does not change |
| B7 | Built 7 | `Database::write_keyed_with(&Authority, Origin, Option<&WriteKey>, Vec<Op>, Option<Box<dyn HookSession>>) -> Result<Written, WriteError>` | 13, 14 | Agrees | — |
| B8 | Built 7 | `Written.records` is empty for a replayed key | 14 | **Gap** (the ledger's note) | 14 has the rule and the test `a_repeat_of_a_keyed_write_answers_with_no_records_and_no_hook_call` |
| B9 | Built (owner fixes) | `WriteError::Taken { collection, fields }`, `field()` | 14 (`ErrorBody::of`) | **Gap** (the ledger's note for protocol 6) | 14 has the rule and the test `a_unique_conflict_of_one_field_names_its_field` |
| B10 | Built 11 | `RuntimeThread::start(&Bundle, &RuntimeSettings)`, `start_with_timer(…, Arc<dyn HookTimer>)` | 12B | Agrees: `start_kind` is an addition; the two mean `RuntimeKind::Write` | — |
| B11 | Built 11 | `ferrobase_js::RuntimeSettings { memory_bytes, load_limit }` | Plan 2 Task 6: a type of the same name in `crates/ferrobase/src/lib.rs` | **Conflict in the plans as written**: two public types with one name in two crates | The type of the binary is `ServerCodeSettings` (plan 2 Task 6; spec 13). The built type keeps its name: it is in the code and in its tests, and it is the limits of one runtime, as its name says |
| B12 | Built 11 | `LOG_BUDGET_BYTES` for "one run"; the count is never set back | 12B; plan 2 Task 4 | **Gap** (the ledger's note) | 12B: the budget is for each top-level call; test N9 |
| B13 | Built 11 | `Drop for RuntimeThread` sends `Stop` and does not stop JS | 12 (the drop of the pool), 12C | **Gap** (the ledger's note) | 12B: the stop flag; tests N14 and P9 |
| B14 | Built 11 | `abandoned_threads()` (a count of the process) | 12C (`PoolCounts::abandoned`, the watchdog) | Agrees: the pool has its own count | — |
| B15 | Built 11 | `RawRegistration` with `attempts: Option<f64>` (no `Hash`) | 12B (a hash of the raw table of each call runtime) | Agrees with the rule "hash a canonical text" | — |
| B16 | Built 11 | The interrupt handler stops at any past deadline, on the real clock | 12B | **Conflict under the hybrid** | 12B: the end of the call that runs, on the thread's `HookTimer`; tests N5, N6 |
| B17 | Built 8 | The writer gives a hook call its deadline on the real clock (`Deadline::real`) | 12 (`Lease::call` → `CallStart::deadline`, on the timer's clock) | **Conflict** (two clocks) | 12: the lease gives `timer.now() + (deadline − Instant::now())`. 12B: a `cut` also stops a call that runs, so the caller's real clock always ends a call |
| B18 | Built 11 | A runtime whose thread ended on a panic stays dead | 12, 12C | **Gap** (the ledger's note) | 12: the next lease starts the slot again (test P8); 12C: the same for a shared slot (test H8) |
| B19 | 12 (the first text) | `Pool::lease(class: Class)`, `Class { Write, After, Job }` | Plan 2 Tasks 1, 3 | **Conflict under the hybrid** | `Pool::lease()` (12) and `Pool::place(Class)` with `Class { After, Job }` (12C) |
| B20 | 12 (the first text) | `Lease::nested()` | 13 | **Conflict under the hybrid** | Removed; `Pool::server_session` (12D) |
| B21 | 12 (the first text) | `PoolSettings::size`, `write_share` | 14 (`size: 2`), plan 2 Tasks 1, 6, 10 | **Conflict under the hybrid** | `write_runtimes`, `shared_threads`; each consumer has the new name |
| B41 | 12 (the text for a context for each call) | `PoolSettings::{shared_runtimes, shared_calls, shared_memory_bytes, idle_contexts}`; `RuntimeKind::Shared { calls, turn_limit, idle_contexts }` | 12B, 12C, 13 (J7b, J19), 14, plan 2 Tasks 1, 3, 6, 10, 11 | **Conflict with a runtime for each call** | `shared_threads`, `shared_call_memory_bytes`, `shared_thread_memory_bytes`, `places_of_a_thread()`, `idle_runtimes`; `RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes }`. No setting of a count of calls. Each consumer has the new name |
| B42 | 12B (the text for a context for each call) | `CallEnd::Recreated("out_of_memory")` for each other call of a shared runtime | 12C (H4, H6, H8), 13 (J19), plan 2 Tasks 1, 3, 11 | **Conflict with a runtime for each call** | An out-of-memory error ends one call (`OutOfMemory`). `Recreated` has the reasons `panic`, `thread_ended`, `thread_abandoned`. The tests that needed a thread to end use `__test.panic()` |
| B43 | 12B | `kept_runtimes()`, `kept_runtimes_full()`, `MAX_KEPT_RUNTIMES`, `RuntimeThread::kept()` | 12C (the places; H12), 14 (the orderly stop of `serve`) | Agrees | — |
| B44 | 12B | The engine interface that later tasks consume: `RuntimeThread::{begin, answer, cut, running, on_turn, recreations}`, `CallStart`, `CallEvent`, `CallEnd`, `CallTarget`, `TimeoutOf`, `ThreadGone` | 12, 12C, 12D, 13 | Agrees: the names and the signatures are those of the text for a context for each call; only the fields of `RuntimeKind::Shared` and the meaning of `Recreated` changed | — |
| B22 | 12 (the first text) | `counts().recreations`; `counts()` with no field list; `wait_for_counts` named only in a test | P6, L1; plan 2 A8, R7, F1, F2 | **Conflict and gap** | `PoolCounts` has its fields in Task 12's "Produces"; `write_recreations`, `shared_recreations`; `wait_for_counts` is produced |
| B23 | 13 (the first text) | `Pool::run_for_tests(source_index)`, named only in a rule | 13, 15 | **Gap in the plan as written** | Produced by 12C: `run_for_tests(job: &str, input: &str) -> Result<String, CallError>` |
| B24 | 13 (the first text) | `CallScope::Outside { database, lease, origin }`, `serve_primitive` | Plan 2 Tasks 1, 2, 3 | **Conflict under the hybrid** | `CallScope` is a state of the call; `serve_outside` (13). The consumers need "the global `db` works in an `after` run and a job", which `Place::run` gives |
| B25 | 12B | `__test.{wait, mark, block, loads, flag}` | 12, 12C, 12D, 13; plan 2 (gates) | Agrees. The first text of Task 12 named `__test.request('update')`: it is `__test.mark('update')` now | — |
| B26 | 12B | `CallEnd`, `TimeoutOf` | 12 (the map to `HookError`), 12C (the map to `CallError`) | Agrees: each variant has its row in the two maps | — |
| B27 | 12C | `CallError`, `CallError::{outcome, reason}`, `Place::run` | Plan 2 Tasks 1, 3, 4, 10 | Agrees | — |
| B28 | 12D | `Pool::server_session` | 13; plan 2 Task 7 (a server session is of the current generation) | Agrees with spec 7.6 | — |
| B29 | 11W | `Options::wait_for_disk` is removed | Built call sites (17 uses in 9 files) | **Conflict** (a removed field) | 11W changes each to `durability: Durability::Off` |
| B30 | 11W | `QueryError::Stopped` (code `server_busy`) | 13 (`serve_outside`), 14 (`stored_rows` of a client batch) | Agrees: each has its rule | — |
| B31 | 11W | `Database::close`; a drop is an orderly stop | Plan 2 Task 10 (`Built::restart` drops the server) | Agrees: a restart of a test is clean and keeps the database id. A test of "not clean" uses `stop_unclean_for_tests` | — |
| B32 | Plan 2 Task 2 | `TxRequest::Enqueue`; "a job was added" | Built (owner fixes): a commit with no net change rolls back (`has_net_change`) | **Conflict in the plans as written** (the ledger's note): a transaction that only enqueues would lose its job | Plan 2 Task 2: an enqueue counts as a change; the transaction commits and takes a sequence number (spec 10.4) |
| B33 | Plan 2 Task 3 (the first text) | The job context `{ payload, db, jobId, attempt }` | Built 2: `JobContext { payload, job: { id, name, attempt }, db }` (`client/src/server.d.ts`) | **Conflict in the plans as written** | Plan 2 Task 3 follows the declaration; 12B builds the context object |
| B34 | Plan 2 Task 4 | `TraceContext`; "the thread runs the call inside it" | 12B (`CallStart`) | **Conflict under the hybrid** | Plan 2 Task 4 adds `CallStart::trace` and enters the span at each turn |
| B35 | Plan 2 Task 7 | `Pool::swap`; "a generation is the set of runtimes" | 12, 12C | **Conflict under the hybrid** | Plan 2 Task 7: a generation has the two kinds |
| B36 | Plan 2 Task 5 | `start_built(fixture, PoolSettings, JobSettings)` | Plan 2 Tasks 9, 10 | Agrees | — |
| B37 | Plan 2 Task 3 | `Clock::sleep_until`, `TestClock::advance` | Built `TestClock(Arc<AtomicI64>)` and `start_with_clock` (`test_support.rs`) | Agrees: Task 3 changes `TestClock` | — |
| B38 | 14 | `test_support::start(schema_json)` | Built `start(schema_json, hooks: HooksFactory)` | Agrees with Task 14: it changes each call site | — |
| B39 | 14 | `Database::store_refusal_for`, `Database::stored_answer` | Built: a private `store_refusal`; `_writes` has `seq`, `code`, `message`, `field`, `reason` | Agrees: the stored row has each part of a guard's rejection | — |
| B40 | Plan 2 Task 3 | `JobSettings::concurrency` default "4 for each shared thread" | 12 (`PoolSettings::shared_threads`) | **Gap**: a default that needs another type's value | Plan 2 Task 3: `JobSettings::for_pool(&PoolSettings)`; `Default` uses `PoolSettings::default()` |

**The count:** 23 rows of files and 44 rows of interfaces. Conflicts and gaps: A1, A6, A7, A10, A12, A19, A20; B2, B5, B6, B8, B9, B11, B12, B13, B16 to B24, B29, B32 to B35, B40, B41, B42. Rows A23 and B41 to B44 came with the decision for a runtime for each call (2026-12-07). Four of them were in the plans before the hybrid: B2 (no interface to call an `after` hook or a job), B32 (an enqueue-only transaction), B33 (the job context), B11 (two types named `RuntimeSettings`).

---

## Stage A: the facts

### Task 1: The pool model, measured, and the facts of spec section 21

**Files:**
- Create: `crates/ferrobase-js/examples/pool_model/main.rs`, `model_a.rs`, `model_b.rs`, `writer.rs`, `report.rs`
- Create: `crates/ferrobase-js/tests/quickjs_facts.rs`
- Create: `docs/plans/2026-12-06-js-runtime-3a-facts.md`
- Modify: `Cargo.toml` (the features of `rquickjs`), `crates/ferrobase-js/Cargo.toml` (dev-dependencies: `tokio`, `rusqlite`), `crates/ferrobase-data/tests/sqlite_facts.rs`, `crates/ferrobase-build/tests/facts.rs`
- Modify: `docs/specs/2026-12-06-js-runtime-3-design.md` (the numbers and the result in 7.8; the status of row 3 in 18; one line for each risk in 21)

**Interfaces:**
- Consumes: `rquickjs` 0.15.0 (`AsyncRuntime`, `AsyncContext`, `Runtime::execute_pending_job`, `Runtime::is_job_pending`, `Module::declare_def`, `Module::evaluate`, `set_interrupt_handler`, `set_memory_limit`); `rusqlite::Connection::{authorizer, progress_handler, preupdate_hook}`; `oxc_sourcemap::SourceMap::{from_json_string, generate_lookup_table, lookup_source_view_token}`; Rolldown's `BundlerOptions`.
- Produces: the facts file, which Tasks 3, 10, 11, 12 and 13 read; the features of `rquickjs` in the workspace `Cargo.toml`; the fact tests, which stay green through each later task. No production code.

No other task of the pool (Tasks 11 to 13) starts before the owner confirms the result of this task.

**Known today, from the code (confirm each in the facts file, or write the correction):**

| Risk of spec 21 | What the plan's author read | What the task must prove |
|---|---|---|
| 2 | `rquickjs` 0.15.0 has `AsyncRuntime` and `AsyncContext` behind the feature `futures`, `AsyncRuntime::idle()` and `drive()`, and `Runtime::execute_pending_job` for the sync API. The workspace uses no feature today | The five proofs of risk 2, on one thread with a current-thread tokio runtime |
| 3 | `Module::declare_def` and `Module::evaluate` exist. `Runtime::set_loader` needs the feature `loader`. **Task 1:** the feature `loader` is not necessary; `declare_def` makes the import resolve with no loader. The features are `["futures"]` only | `import { hooks } from 'ferrobase:server'` in a module that Rust evaluates, and the read of a table that the import filled |
| 3, in the build | `server_bundle.rs` resolves `ferrobase:server` to a virtual module today. `example/ferrobase-server.d.ts` declares the module, and CI runs `tsc --noEmit` in `example`: `tsc` accepts the specifier | Rolldown keeps the import in an ES module output when the plugin answers `external` for it |
| 5 | The feature `preupdate_hook` of `rusqlite` 0.37 turns on `hooks`, which has `Connection::authorizer` and `Connection::progress_handler` | The three hooks work on one connection; the cost with no raw statement |
| 6 | `quickjs.rs` of the build crate reads `exception.stack()` and takes the first frame | The file name and the line and column of a frame of an ES module |
| 7 | The CI job `build-numbers` compares the build id between the three targets | Proved in Task 3 with `node_modules` in the bundle |
| 8 | `madeOperands` and `madeExpressions` are module-level `WeakSet`s of `client/src/schema.ts` | Proved in Task 2 |

- [ ] **Step 1: Check the base.** Run: `grep -n 'pub const PROTOCOL_VERSION' crates/ferrobase-sync/src/protocol.rs` and `grep -n 'pub const FORMAT_VERSION' crates/ferrobase-data/src/schema.rs`. Expected: `5` and `4`. If not, STOP: `null-logic` is not merged.

- [ ] **Step 2: Write the fact tests of QuickJS** in `crates/ferrobase-js/tests/quickjs_facts.rs`. Set `rquickjs = { version = "=0.15.0", features = ["futures", "loader"] }` in the workspace `Cargo.toml`; remove a feature that no test needs, and write the final list in the facts file. (**Task 1:** the final list is `["futures"]`. The macro `async_with!` is deprecated in 0.15 and fails clippy with `-D warnings`: use the method `AsyncContext::async_with(async |ctx| …)`, as the example below now does.) Each test builds its runtime on the test thread with `tokio::runtime::Builder::new_current_thread().enable_time().build()`.

```rust
//! Facts about rquickjs 0.15 that the runtime pool depends on (docs/specs/2026-12-06-js-runtime-3-design.md, section 21).
//! An upgrade that changes one of them fails here.
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

use rquickjs::{AsyncContext, AsyncRuntime, Function, Module, Promise, prelude::Async};

fn on_one_thread<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(work)
}

/// Risk 2, proof 1: an async function of JS awaits a Rust future, and the promise resolves with its value.
#[test]
fn an_async_function_awaits_a_rust_future() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (gate, opened) = tokio::sync::oneshot::channel::<i32>();
        let opened = Arc::new(tokio::sync::Mutex::new(Some(opened)));
        let result: i32 = context.async_with(async |ctx| {
            let wait = Function::new(ctx.clone(), Async(move || {
                let opened = opened.clone();
                async move { opened.lock().await.take().unwrap().await.unwrap() }
            })).unwrap();
            ctx.globals().set("wait", wait).unwrap();
            let promise: Promise = ctx.eval("(async () => (await wait()) + 1)()").unwrap();
            gate.send(41).unwrap();
            promise.into_future::<i32>().await.unwrap()
        }).await;
        assert_eq!(result, 42);
    });
}
```

Write the other tests in the same file, in the same form. Each has one assertion on a value, not on a time:
  - `a_nested_call_runs_while_the_first_call_waits` (risk 2, proof 2): call A awaits a Rust future that the test holds with a gate; while A waits, the test calls a second JS function B on the same context and gets its result; then the gate opens and A returns. Assert the order `["A start", "B", "A end"]` from a JS array.
  - `the_interrupt_handler_stops_at_the_earliest_of_two_deadlines` (proof 3): the handler reads a shared `Vec<Instant>`; with two entries, `for (;;) {}` stops, and the handler's flag says which entry was past (the earlier one, set to `Instant::now()`; the later one is one hour away).
  - `the_memory_limit_with_pending_promises_throws_and_the_runtime_still_drops` (proofs 4 and 5): 1,000 promises that never resolve, then an allocation loop with `set_memory_limit(16 MiB)`: the error is QuickJS's out-of-memory error (`Thrown::of` in `crates/ferrobase-js/src/lib.rs` tells how to read it); then the runtime and the context drop with no panic and no abort. If the drop aborts the process, write that in the facts file: Task 11 then needs a leak-free drop path, and the owner must see it. (**Task 1:** the thrown value is `null`, not `InternalError: out of memory`, because QuickJS has no memory left for the error object; `Thrown::of` reads `null` as out of memory. The drop does not abort. The memory limit and the heap belong to the whole runtime, not to one context: `the_memory_limit_is_shared_by_the_contexts_of_a_runtime`.)
  - `a_module_that_rust_declares_is_imported_by_an_es_module` (risk 3): declare `ferrobase:server` with one export `hooks`, whose `before(collection, operation, fn)` pushes to a `Vec` in Rust; evaluate `import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', () => {})`; assert the `Vec` has one entry and that the function can be called later by its index.
  - `a_module_with_a_top_level_await_that_never_resolves_is_seen_as_pending` (spec 7.2): `await new Promise(() => {})` at the top level; after the job queue is empty the module's promise is pending. Record how the test sees "pending with no job" (the state that spec 7.3 needs).
  - `a_stack_frame_of_a_module_has_its_name_line_and_column` (risk 6): evaluate a module named `server/index.js` that throws three calls deep; assert the text of `exception.stack()` holds `server/index.js:` with a line and a column for each of the three frames. Write the exact frame format in the facts file.
  - If proof 2 fails with the async runtime, write the same five tests against the sync API with a job loop (`Runtime::execute_pending_job`), state the result, and Tasks 11 to 13 use the fallback of spec 21.

- [ ] **Step 3: Write the fact tests of SQLite** in `crates/ferrobase-data/tests/sqlite_facts.rs` (the file exists; add to it):
  - `the_authorizer_the_progress_handler_and_the_preupdate_hook_work_on_one_connection`: install the three; a `CREATE TABLE` is refused by the authorizer at `prepare`; an `INSERT` passes and the preupdate hook records it; a recursive CTE that never ends is stopped by the progress handler when a flag is set, and the error is `SQLITE_INTERRUPT`.
  - `a_statement_that_the_progress_handler_stops_leaves_the_transaction_open_and_usable`: inside `BEGIN IMMEDIATE`, stop a statement; then `ROLLBACK` works, and a new `BEGIN IMMEDIATE` works. This is the fact behind "the writer serves the next command" (spec 8.7). (**Task 1:** the stop does not end the transaction: `is_autocommit()` is still false and the next statement runs in it. So the writer must run `ROLLBACK` by itself after a stop; see Tasks 8 and 10.)
  - `the_authorizer_names_the_table_and_the_column_of_an_update`: `UPDATE t SET _seq = 1` gives an `AuthAction::Update` with the table and the column. Record the exact `AuthAction` variants for `CREATE`, `DROP`, `ALTER`, `PRAGMA`, `ATTACH`, `DETACH`, an insert, an update and a delete: Task 10 matches on them.
  - `sqlite3_stmt_readonly_tells_a_read_from_a_write`: `Statement::readonly()` is true for a `SELECT` and false for `UPDATE … RETURNING`.

- [ ] **Step 4: Write the fact tests of the build** in `crates/ferrobase-build/tests/facts.rs` (add to it):
  - `rolldown_keeps_an_external_import_of_ferrobase_server_in_an_es_module`: a plugin whose `resolve_id` answers `HookResolveIdOutput { id: "ferrobase:server", external: … }` (use the field that Rolldown 1.3.2 has; write its name in the facts file); the output is one ES module whose text holds `from "ferrobase:server"` or `from 'ferrobase:server'`.
  - `a_source_map_without_sources_content_maps_a_position_to_its_typescript_line`: build a two-file TypeScript app with the map option that leaves `sourcesContent` out; read the map with `oxc_sourcemap`; `lookup_source_view_token` for the position of a known call gives the right file (relative to the app) and line. If the lookup is not enough, name the crate that is, with its license, and STOP for the owner (a new dependency).

- [ ] **Step 5: Run the fact tests.**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test quickjs_facts && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test sqlite_facts && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test facts`
Expected: each passes. A fact that is false is not "fixed" in the test: write it in the facts file and STOP if the table "Known today" or a later task depends on it.

- [ ] **Step 6: Write the harness** in `crates/ferrobase-js/examples/pool_model/`. It is throwaway code, but it passes clippy (`--all-targets` builds it). (**Task 1:** the harness also has `runtime.rs`, the runtime thread that the two models share, and `pool.rs`, the queue. Memory and threads come from `ps`, because `getrusage` gives only the peak RSS and no thread count; no `nix`. Model (b) needs a driver task for each runtime: `rquickjs` 0.15 keeps one waker for the futures of a runtime. `[[example]] test = true` in `crates/ferrobase-js/Cargo.toml` makes a plain `cargo test` run the 19 tests of subject 5.)
  - `writer.rs`: one OS thread that owns a `rusqlite::Connection` on a temporary file with one table `notes (id TEXT PRIMARY KEY, title TEXT NOT NULL)`. A write command carries a session handle. The thread does `BEGIN IMMEDIATE`, sends the hook call to the session, serves `get` requests of the hook on the open transaction (a bound `SELECT`), inserts the row, commits, and answers. This is the loop of spec 8.2 in small.
  - `model_a.rs`: 8 threads, each with one runtime and one context; one top-level call at a time; a queue with a wait of 5 s and the answer `server_busy`; the option `write_share` (0 or 2 runtimes that only write sessions take).
  - `model_b.rs`: 8 threads; each runtime takes many calls. Build the two candidates of subject 5 for "Rust knows the top-level call of each primitive call": (i) an own context for each call in one runtime; (ii) handles only (a call object that each primitive takes). For a global (`db`, `log`), candidate (ii) has no answer by design: record that.
  - The bundle of the two models registers one `before` hook that does `await ctx.db.get('notes', id)`, a second hook that only computes for about 1 ms (a loop with a fixed count; record the count), and a "slow call" that awaits a Rust future which a gate of the harness resolves (the harness opens the gate after 10 s of wall time for the runs of subject 1; it never asserts on that time).
  - `main.rs`: `cargo run --release --example pool_model -- <subject>` for the subjects 1 to 6 of spec 7.8, each for the two models and for S in 0, 8, 64, 512. `report.rs` prints one Markdown table for each subject: the writes for each second, the median and the 99th percentile from the send to the result, the count of `server_busy`, the resident memory (`getrusage` through the `nix` crate, as `crates/ferrobase/src/memory.rs` does) and the thread count.
  - Subject 4: the four cuts, each with 64 other calls in flight. The harness counts, for each cut, the other calls that fail by kind, records whether the open transaction of another call rolled back, and waits on the event "20 writes in a row passed" before it reads the rate.
  - Subject 5: write the cancel path of each model as a list of states in the facts file. For each state, one test function in the harness (`#[test]` in the example's modules, run with `cargo test -p ferrobase-js --example pool_model`) that proves: a cut call makes no database request, no enqueue and no log event after the cut (the harness counts requests by call id after the cut and asserts 0); a cut call in the writer scope frees the writer after one statement at most (the writer thread reports the count of statements that it ran for the call after the cut).
  - Subject 6: an empty `before` hook for each of 500 inserts in one transaction, and one `db.get` inside a hook, for each model.

- [ ] **Step 7: Run the measurement** on the developer machine, release build, three runs for each subject; keep the median run. (**Task 1:** five runs for each subject; each cell is the median and the range.)

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo run --release -p ferrobase-js --example pool_model -- all > /tmp/pool-model.md` and `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --example pool_model`
Expected: the tables for the six subjects, and each test of subject 5 passes. No test asserts a number of the tables.

- [ ] **Step 8: Write the answer.** In `docs/plans/2026-12-06-js-runtime-3a-facts.md`: the machine (CPU, cores, OS), the tables, the list of states of each cancel path, each fact of Steps 2 to 4 with "confirmed" or the correction, the final features of `rquickjs`, and the decision by the four criteria of spec 7.8, each with "true" or "false" and the numbers that decide it. Then edit the spec: the numbers and the result into section 7.8; "what the task found" as one line under each risk of section 21; the status of row 3 of section 18 as "Measured <date>; the plan's result is model (a|b); waits for the owner". If model (a) stays, state whether the share for write sessions keeps the 99th percentile below two times its value at S = 0, and the default for `PoolSettings::write_share` (D11). (**Task 1:** the model and the default of `write_share` are open: the owner's decision. The data of the share does not answer the question, because the slow calls did not run during most of the measurement; see the facts file, section 3.1.)

- [ ] **Step 9: fmt, clippy, commit, and STOP for the owner.**

```bash
CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check
CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets -- -D warnings
git add -A && git commit -m "js: the pool model harness, its numbers, and the facts of the runtime"
```

Report the decision table to the owner. The owner confirms model (a) or model (b). Record the answer in row 3 of spec section 18 in a second commit (`docs: the owner's choice of the pool model`). Tasks 2 to 10 do not depend on the answer and can run while the owner reads.

---

## Stage B: the client package and the build

### Task 2: The filter module and the declarations of `ferrobase:server`

**Files:**
- Create: `client/src/filter.ts`, `client/src/server.d.ts`
- Create: `client/tests/filter.test.ts`, `client/tests/server-types.test.ts`, `client/tests/fixtures/server/` (`schema.ts`, `ferrobase-env.d.ts`, `ferrobase-fields.ts`, `good.ts`, `bad-field.ts`, `bad-order.ts`, `bad-null.ts`, `bad-collection.ts`, `tsconfig.json`)
- Modify: `client/src/schema.ts` (the builder functions leave; it exports them again), `client/package.json` (`"./filter": "./src/filter.ts"`, `"./server": { "types": "./src/server.d.ts" }`)

**Interfaces:**
- Consumes: `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`, `isNull`, `inList`, `madeOperands`, `madeExpressions`, `operand`, `expression`, `made`, `sides`, `FieldRef`, `FieldKind`, `RuleExpr` of `client/src/schema.ts` (lines 70 to 232 after the merge of `null-logic`).
- Produces (`client/src/filter.ts`, which imports nothing):

```ts
export type FieldKind = 'ordered' | 'equality' | 'json'
export type FieldRef<K extends FieldKind = FieldKind, V = unknown, A extends string = string> = {
    readonly field: string; readonly [refKind]?: K; readonly [refValue]?: V; readonly [refAddress]?: A
}
/** The result of a builder function. `A` is the collection of its field references; a rule has `string`. */
export type Filter<A extends string = string> = RuleExpr & { readonly [filterAddress_]?: A }
export function eq<V, A extends string>(a: FieldRef<'ordered' | 'equality', V, A>, b: NonNullable<V> | FieldRef<'ordered' | 'equality', V, A>): Filter<A>
export function eq(a: Operand, b: Operand): Filter           // the form of a rule: user.id, a field of `exists`
// ne as eq; lt, lte, gt, gte with FieldRef<'ordered', V, A>; and, or, not keep A; isNull; inList
export function fieldRefs<A extends string, const N extends readonly string[]>(address: A, names: N): { readonly [K in N[number]]: FieldRef<FieldKind, unknown, A> }
/** The public filter JSON of a filter of server code. Throws when the tree holds a null literal, a user value, or an object that this module did not make. */
export function toFilterJson(filter: Filter): unknown
/** The address of the field references of `filter`; `undefined` when it has none; throws when it has two. */
export function filterAddress(filter: Filter): string | undefined
export function isFilter(value: unknown): value is Filter
```

- Produces (`client/src/server.d.ts`): `declare module 'ferrobase:server'` with `Schemas` (an empty interface that the generated file fills), `Address`, `Rec<A>`, `New<A>`, `Fields<A>`, `Where<A>`, `OrderBy<A>`, `Operation`, `User`, `ReadDb`, `UserDb`, `Tx`, `Db`, `SqlValue`, `BatchOperation`, one context type for each kind and operation (`GuardCreateContext<A>`, `GuardUpdateContext<A>`, `GuardDeleteContext<A>`, `BeforeCreateContext<A>`, `BeforeUpdateContext<A>`, `BeforeDeleteContext<A>`, `BeforeCommitContext<A>`, `AfterCreateContext<A>`, `AfterUpdateContext<A>`, `AfterDeleteContext<A>`, `JobContext<P>`, `Change<A>`), and the eight exports `hooks`, `jobs`, `db`, `can`, `authorize`, `reject`, `log`, `newId`, exactly as spec 6.9 and 6.6 write them.

**Rules:**
- One implementation: `schema.ts` has `export { and, eq, gt, gte, inList, isNull, lt, lte, ne, not, or } from './filter.ts'` and imports the brand helpers that `user`, `exists` and `rowProxy` need. `user` and `exists` stay in `schema.ts`.
- The brand sets are module-level in `filter.ts`. When the server bundle holds `@ferrobase/client/filter` and a schema file holds `@ferrobase/client/schema`, the two resolve to one module instance (risk 8). Test F3 proves it for the client package; Task 3 proves it for the bundle.
- `fieldRefs` freezes each operand, adds it to `madeOperands`, and records its address in a `WeakMap`. A filter with references of two addresses is refused by `filterAddress`.
- `toFilterJson` writes the public spelling of the 2b revised spec, section 5 (`{ "owner": { "_eq": … } }`, `_and`, `_or`, `_not`, `_in`, `_is_null`), with the function that `schema.ts` uses for a rule today (`wireRule`'s writer; move it). A null literal in `eq`, `ne`, `lt`, `lte`, `gt`, `gte` and in the list of `inList` throws an error whose message ends with `use isNull(x), or not(isNull(x))`. The builder functions themselves do not throw for it (spec 6.10: the same functions make the filter of a client's aggregate, where a null folds).
- The typed overloads must not break a rule of a schema file: `eq(user.role, 'admin')` and `eq(row.owner, user.id)` compile as today.

- [ ] **Step 1: Write the failing tests.**

`client/tests/filter.test.ts`:

```ts
import { describe, expect, it } from 'vitest'
import { and, eq, fieldRefs, filterAddress, inList, isNull, not, or, toFilterJson } from '../src/filter.ts'
import * as schema from '../src/schema.ts'

const note = fieldRefs('notes/notes', ['id', 'title', 'private', 'owner', 'author'])
const author = fieldRefs('notes/authors', ['id', 'name'])

describe('the filter module', () => {
    it('F1 writes the public filter JSON', () => {
        expect(toFilterJson(and(eq(note.owner, 'u1'), eq(note.private, false)))).toEqual({
            _and: [{ owner: { _eq: 'u1' } }, { private: { _eq: false } }],
        })
        expect(toFilterJson(or(isNull(note.author), not(inList(note.author, ['a', 'b']))))).toEqual({
            _or: [{ author: { _is_null: true } }, { _not: { author: { _in: ['a', 'b'] } } }],
        })
    })
    it('F2 refuses a null literal in each comparison and in a list, with the hint', () => {
        const hint = /use isNull\(x\), or not\(isNull\(x\)\)$/
        for (const name of ['eq', 'ne', 'lt', 'lte', 'gt', 'gte'] as const) {
            const build = schema[name] as (a: unknown, b: unknown) => never
            expect(() => toFilterJson(build(note.title, null)), name).toThrow(hint)
        }
        expect(() => toFilterJson(inList(note.title, ['a', null as never]))).toThrow(hint)
    })
    it('F3 has one brand set for the schema module and the filter module', () => {
        expect(schema.eq).toBe(eq)
        expect(() => schema.and(eq(note.owner, 'u1'))).not.toThrow()
    })
    it('F4 knows the collection of a filter and refuses two collections', () => {
        expect(filterAddress(eq(note.owner, 'u1'))).toBe('notes/notes')
        expect(() => filterAddress(and(eq(note.owner, 'u1'), eq(author.name, 'x')))).toThrow(/notes\/notes.*notes\/authors|two collections/)
    })
    it('F5 refuses an object that the module did not make', () => {
        expect(() => toFilterJson({ eq: [{ field: 'owner' }, { value: 'u1' }] } as never)).toThrow(/did not make/)
    })
    it('F6 gives a json field no accessor', () => {
        expect(Object.keys(fieldRefs('a/b', ['id']))).toEqual(['id'])
    })
})
```

`client/tests/server-types.test.ts`: runs `tsc --noEmit -p client/tests/fixtures/server/tsconfig.json` one time for each file of the fixture (with `spawnSync` of the `tsc` of `client/node_modules/.bin`, as `client/tests/schema-types.test.ts` does; read that file first and use its helper). Assert: `good.ts` has no error (it holds each call form of spec 6.3, 6.4, 6.6, 6.10 and each context type); `bad-field.ts` (a field that does not exist) fails with `TS2339`; `bad-order.ts` (`gt` on a `bool`) fails; `bad-null.ts` (a `string | null` variable as the value operand) fails; `bad-collection.ts` (a filter of `notes/authors` in `db.find('notes/notes', …)`) fails. Assert that each error is on the marked line (a comment `// error here` in the fixture), and that the list of fixture files is the five above.

- [ ] **Step 2: Run the tests; they must fail.**

Run: `cd client && pnpm exec vitest run tests/filter.test.ts tests/server-types.test.ts`
Expected: FAIL, `Cannot find module '../src/filter.ts'`.

- [ ] **Step 3: Implement**, in this order: `filter.ts` (move the code; add `fieldRefs`, `toFilterJson`, `filterAddress`, `isFilter`, the overloads); `schema.ts` (import and export again); `package.json`; `server.d.ts`; the fixture files.

- [ ] **Step 4: Run the suites of the client.**

Run: `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`
Expected: all pass, also `schema.test.ts`, `schema-types.test.ts`, `rules.test.ts` and `readme-rules.test.ts` with no change (a schema file does not change).

- [ ] **Step 5: Run the Rust tests that read the client's schema module, then commit.**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test schema` — Expected: PASS (the schema bundle now holds `filter.ts` too).

```bash
git add -A && git commit -m "client: the filter module, field references, and the declarations of ferrobase:server"
```

### Task 3: The server module of the build

**Files:**
- Create: `crates/ferrobase-build/src/server_module.rs`, `crates/ferrobase-build/src/server_npm.rs`
- Create: `crates/ferrobase-build/tests/server_module.rs`; the fixtures `tests/fixture-server-pure`, `fixture-server-builtin`, `fixture-server-addon-1` to `fixture-server-addon-5`, `fixture-server-install-script`, `fixture-server-imports-schema` (each a small app with a hand-made `node_modules`, no install)
- Modify: `crates/ferrobase-build/src/lib.rs`, `error.rs`, `web.rs` (the guard), `server_bundle.rs` (`is_server_code`, `package_roots`)

**Interfaces:**
- Consumes: the facts of Task 1 (the `external` field of Rolldown; the map option); `sources::check_script` (the read rule); `Diagnostic`; `BuildError`.
- Produces:

```rust
/// The server bundle of an app: one ES module and its source map.
pub struct ServerModule {
    /// The module text. It keeps `import … from "ferrobase:server"`.
    pub code: String,
    /// The source map (version 3, no `sourcesContent`); paths are relative to the app.
    pub map: String,
    /// `server_install_script` and other warnings.
    pub warnings: Vec<Diagnostic>,
}
/// Bundles `<app>/server/index.ts`. An app with no such file gives the bundle of an empty entry.
pub async fn build_server_module(app: &Path) -> Result<ServerModule, BuildError>;
/// Whether `canonical` is server code of the app: a file under the canonical `<app>/server/`.
pub(crate) fn is_server_code(server_root: Option<&Path>, canonical: &Path) -> bool;
// error.rs
BuildError::ServerNodeBuiltin { module: String, package: Option<String>, chain: Vec<String> }       // "server_node_builtin"
BuildError::ServerNativeAddon { package: String, check: &'static str, chain: Vec<String> }          // "server_native_addon"
BuildError::ServerImportsSchema { importer: String, import: String }                                // "server_imports_schema"
// A warning: Diagnostic code "server_install_script"
```

**Rules:**
- Rolldown: input `<app>/server/index.ts` (or a virtual empty entry), `Platform::Neutral`, `OutputFormat::Esm`, no code splitting, no minify, extensions `.ts .tsx .mjs .js .json`, conditions `import`, `default`, main fields `module`, `main`, `only_remove_type_imports: true`, the define `process.env.NODE_ENV` = `"production"`, a source map with no `sourcesContent` and with paths relative to the app (`map_path_transform` of `web.rs`). `bundler.generate()`: this function writes no file.
- `ferrobase:server` is external (Task 1's fact). No other specifier is external.
- The read rule of part 5a applies to each file that the plugin loads.
- `UNRESOLVED_IMPORT` and `MISSING_EXPORT` are errors, in app code and in `node_modules`. No shim.
- A Node built-in: the fixed list is one constant, `NODE_BUILTINS` (the names of `require('node:module').builtinModules` of Node 22, written out; a test asserts that the list has `fs`, `path`, `crypto`, `child_process` and `node:test`'s bare forms where they exist). A specifier that starts with `node:` is always a built-in. A bare name of the list is a built-in only when no file of `node_modules` has that name.
- The five checks for a native addon, in the order of spec 5.3. The error names the check as `import`, `file`, `binding.gyp`, `gypfile` or `dependency:<name>`. The list of loaders is one constant, `NATIVE_ADDON_LOADERS`, with the ten names of the spec.
- An install script (`preinstall`, `install`, `postinstall`) on a package that passes the five checks is the warning `server_install_script` with the package, the script name, the script text and the sentence of the spec. A package with an install script and a native addon gets only the error.
- Each error names the npm package and the first import chain from a file of the app.
- `server_imports_schema`: a module of the bundle imports a value from `@ferrobase/client/schema` or from `packages/<package>/schema.ts`. An `import type` is removed before the check sees it.
- The web guard: a web module must not import a file under the canonical `<app>/server/` or `ferrobase:server`. `BuildError::ServerCodeImported` and its code stay. `package_roots` is no longer used by `web.rs`; `server_bundle.rs` keeps it until Task 14.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-build/tests/server_module.rs`. The helper `app(files: &[(&str, &str)]) -> tempfile::TempDir` writes the files of an app. Tests:

```rust
#[tokio::test]
async fn the_server_module_is_one_es_module_that_keeps_the_import_of_ferrobase_server() {
    let dir = app(&[
        ("server/index.ts", "import { hooks } from 'ferrobase:server'\nimport { tag } from './lib/tag'\nhooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => { record.title = tag(record.title) })\n"),
        ("server/lib/tag.ts", "export const tag = (text: string): string => `[${text}]`\n"),
    ]);
    let module = ferrobase_build::build_server_module(dir.path()).await.unwrap();
    assert!(module.code.contains("from \"ferrobase:server\"") || module.code.contains("from 'ferrobase:server'"), "{}", module.code);
    assert!(!module.code.contains(": string"), "the types are removed");
    let map: serde_json::Value = serde_json::from_str(&module.map).unwrap();
    let sources: Vec<&str> = map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    assert_eq!(sources, ["server/lib/tag.ts", "server/index.ts"]);
    assert!(map.get("sourcesContent").is_none());
}
```

  - `an_app_with_no_server_directory_gives_an_empty_module`: the code has no `import` and no call.
  - `the_module_has_the_same_bytes_in_two_directories` (risk 7): the fixture `fixture-server-pure` (it imports a pure npm module with an `exports` map and a CommonJS module) copied to two temporary directories → equal `code` and equal `map`.
  - `a_node_builtin_fails_and_names_the_module_and_the_chain`: `fixture-server-builtin` (`node_modules/reads-fs/index.js` has `import fs from 'node:fs'`) → `ServerNodeBuiltin { module: "node:fs", package: Some("reads-fs"), chain }` and `chain[0] == "server/index.ts"`. A second case: a bare `fs` with no such package. A third case: a bare `events` with a package `node_modules/events` → no error.
  - `each_of_the_five_addon_checks_fails_with_its_name`: a loop over `[("fixture-server-addon-1", "import"), ("fixture-server-addon-2", "file"), ("fixture-server-addon-3", "binding.gyp"), ("fixture-server-addon-4", "gypfile"), ("fixture-server-addon-5", "dependency:node-gyp-build")]`; assert the count of fixtures is 5 and each error's `check`.
  - `an_install_script_alone_is_a_warning_with_the_script_text`: `fixture-server-install-script` builds; one warning with the code `server_install_script` that holds the package name, `postinstall`, the script text and `Ferrobase did not run this script`. The fixture's script writes a marker file; assert that the marker file does not exist after the build.
  - `a_value_import_of_a_schema_fails_and_a_type_import_passes`.
  - `a_missing_export_in_node_modules_is_an_error`.
  - `the_filter_module_and_no_schema_module_are_in_the_bundle`: an app that imports `eq` from `@ferrobase/client/filter` (linked from `client/`, as `tests/schema.rs` links it) → the map's sources hold `filter.ts` and not `schema.ts`.
  - In `tests/build.rs` or `tests/output.rs` (the web build): `a_web_module_that_imports_a_file_of_the_server_directory_is_refused` and `…_through_a_symlink_is_refused` (the canonical path).

- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test server_module` — Expected: compile error (`build_server_module` does not exist).
- [ ] **Step 3: Implement:** `error.rs` variants and codes; `server_npm.rs` (the list of packages of the bundle from the module ids, the checks); `server_module.rs`; the guard in `web.rs`.
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build` — Expected: all pass, also each part 5a and 5b test.
- [ ] **Step 5: fmt, clippy, commit** `build: the server module, with the rules for npm packages`.

### Task 4: The server bundle in the build output

**Files:**
- Modify: `crates/ferrobase-build/src/output.rs` (`FORMAT_VERSION`, `BuildManifest`, `build_id`, `write_manifest`, `read_manifest`, `known_manifest`, `OutputKind::listed_files`), `web.rs` (`build_web_in_span`)
- Modify: `crates/ferrobase/src/lib.rs` (`load_web` becomes `load_build`; `<data>/web` becomes `<data>/build`), `static_files.rs`, `build_command.rs`
- Test: `crates/ferrobase-build/tests/output.rs`, `crates/ferrobase/tests/build_command.rs`, `serve.rs`, `static_files.rs`; `crates/ferrobase-build/tests/fixture-routes-build-id.txt` (the id changes; write the new one)

**Interfaces:**
- Consumes: `build_server_module` (Task 3).
- Produces:

```rust
pub const FORMAT_VERSION: u32 = 2;
/// The server bundle of an output directory.
pub struct ServerFiles { pub entry: String, pub files: BTreeMap<String, FileEntry>, pub map: String }   // "server/index.js", its two files, "server/index.js.map"
pub struct BuildManifest { pub build_id, pub entry, pub files, pub format_version, pub routes, pub server: ServerFiles, pub styles }   // the order of the names
// crates/ferrobase/src/lib.rs
pub(crate) struct LoadedBuild { pub site: Arc<StaticSite>, pub build_id: String, pub server: ferrobase_js::Bundle /* from Task 11; until then a private struct `ServerText { code, map }` */ }
async fn load_build(dir: &Path) -> anyhow::Result<LoadedBuild>;
```

**Rules:**
- `build_web_in_span` calls `build_server_module` and writes `server/index.js` and `server/index.js.map` into the staging directory before `write_manifest`. The warnings of the server module join the warnings of the build.
- `write_manifest` digests the tree, moves the entries under `server/` from `files` into `server.files`, and hashes the path and the SHA-256 of each file of `files`, then the text `server`, then each file of `server.files`.
- `read_manifest` checks `server.entry` and `server.map` as listed files of `server.files`, verifies size and hash of each, and counts the server files as expected files of the directory. A version 1 manifest is `ManifestError::UnsupportedVersion`.
- `StaticSite::load` loads only `files`. A request for `/server/index.js` gets the answer of an unknown path.
- `serve` without `--prebuilt` builds into `<data>/build`. In this task, `serve` loads the server text and does not run it (the old hook path runs until Task 14). `ferrobase build` loads the module one time in Task 11's loader from Task 14 on; until then it only builds it.

- [ ] **Step 1: Write the failing tests.**
  - `tests/output.rs`: `the_manifest_has_format_version_2_and_lists_the_server_files_apart` (assert `files` has no key that starts with `server/`, and `server.files` has exactly `server/index.js` and `server/index.js.map`); `the_build_id_changes_when_only_server_code_changes` (two builds of one app that differ in one line of `server/index.ts`: different ids, equal web chunk names); `a_changed_server_file_fails_the_verification` (append a byte to `server/index.js` → `ManifestError` that names the file); `a_version_1_manifest_is_refused`.
  - `crates/ferrobase/tests/static_files.rs`: `the_server_bundle_and_its_map_are_never_served`: `GET /server/index.js` and `GET /server/index.js.map` give the same status and body as `GET /no/such/file.js`; the test first asserts that the two files exist in the directory.
  - `crates/ferrobase/tests/serve.rs`: `serve_builds_into_the_build_directory_of_the_data_directory`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build --test output && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test static_files --test serve` — Expected: FAIL (`FORMAT_VERSION` is 1; no field `server`).
- [ ] **Step 3: Implement.** Update `e2e/start-server.sh` only if it names `<data>/web` (it does not today; check).
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-build -p ferrobase` and the prebuilt Playwright config: `cd e2e && FERROBASE_E2E_PORT=4300 pnpm exec playwright test -c playwright.prebuilt.config.ts` (after a release build). Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `build: the server bundle is part of the output, under the build id`.

### Task 5: `ferrobase types`, and the stale checks

**Files:**
- Create: `crates/ferrobase/src/types_command.rs`, `crates/ferrobase/tests/types_command.rs`
- Modify: `crates/ferrobase/src/main.rs` (`Command::Types { app }`), `lib.rs` (`serve` writes the files), `build_command.rs` (the warning and the error); `crates/ferrobase-build/src/error.rs`, `server_module.rs`

**Interfaces:**
- Consumes: `App::load` (`app.schema`, `app.packages`), `Schema::collections`, `Collection::fields`, `FieldType`.
- Produces:

```rust
/// The text of `<app>/server/ferrobase-env.d.ts` and of `<app>/server/ferrobase-fields.ts` for the app.
pub fn generated_types(app: &App) -> GeneratedTypes;
pub struct GeneratedTypes { pub env: String, pub fields: String }
/// Writes each file whose content differs. Returns the paths that it wrote.
pub fn write_types(app: &App) -> anyhow::Result<Vec<PathBuf>>;
// ferrobase-build
BuildError::ServerFieldsStale { reason: &'static str }   // "server_fields_stale"; reason "absent" | "differs"; the message names `ferrobase types --app <dir>`
// A warning: Diagnostic code "server_types_stale"
pub struct ServerModuleInputs<'a> { pub fields_module: Option<&'a str> }   // the expected text of ferrobase-fields.ts; None = no check (a test)
pub async fn build_server_module_with(app: &Path, inputs: ServerModuleInputs<'_>) -> Result<ServerModule, BuildError>;
```

**Rules:**
- The two files have the exact form of spec 6.9 and 6.10. Collections are in address order, with the core collections; fields are `id` first, then the fields in schema order; a `json` field has no accessor. The declaration file imports each package's schema with `import type` and a path relative to `server/`.
- `ferrobase types --app <dir>` writes the two files and prints each path that changed. An app with no `server/` directory gets the directory.
- `serve` without `--prebuilt` writes them at start, before it builds, when their content differs. `ferrobase build` writes nothing in the app directory: it warns with `server_types_stale` for the declaration file, and fails with `server_fields_stale` when a module of the server bundle imports `./ferrobase-fields` and the file is absent or differs.
- The files end with one newline and have LF line ends on each platform.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/types_command.rs` (they run the binary, as `tests/migrate.rs` does, with `common::ferrobase` and `common::example_copy`):
  - `types_writes_the_two_files_of_the_spec`: after the command, `server/ferrobase-fields.ts` equals this text exactly:

```ts
// Generated by ferrobase. Do not edit.
import { fieldRefs } from '@ferrobase/client/filter'
import type { Address, Fields } from 'ferrobase:server'

export const fields = {
    'notes/authors': fieldRefs('notes/authors', ['id', 'name', 'user']),
    'notes/notes': fieldRefs('notes/notes', ['id', 'title', 'private', 'owner', 'author']),
    users: fieldRefs('users', ['id', 'role']),
} as unknown as { readonly [A in Address]: Fields<A> }
```

  (read `example/packages/notes/schema.ts` first; if its collections or fields differ from the spec's example, the expected text follows the schema, in the order of the rule above.)
  - `types_run_twice_writes_nothing_the_second_time` (the second run prints no path, and the files' modification is checked by content, not by time).
  - `build_warns_for_a_stale_declaration_file_and_fails_for_a_stale_fields_module`: the two cases `absent` and `differs`; the error text holds `ferrobase types`.
  - `build_passes_with_a_stale_fields_module_that_no_server_code_imports`.
  - `tsc_accepts_the_generated_files`: `pnpm exec tsc --noEmit` in the example copy, with a `server/index.ts` that uses `fields['notes/notes'].owner` in `db.find`. The test fails with a message that names `pnpm install` when `example/node_modules` is absent; it does not skip.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test types_command` — Expected: FAIL (no subcommand `types`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase -p ferrobase-build` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `cli: ferrobase types writes the declaration file and the field references`.

---

## Stage C: the data core

### Task 6: `Authority`, one rule path, and the reads of server code

**Files:**
- Create: `crates/ferrobase-data/src/authority.rs`, `server_read.rs`; `crates/ferrobase-data/tests/authority.rs`, `tests/server_read.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`apply`, `condition`, `checked_condition`, `project_row`, `projected`), `schema.rs` (`check_filter`, `query_sql`, `project`), `lib.rs`

**Interfaces:**
- Consumes: `allow`, `check_field_writes`, `insert_changes`, `update_changes`, `rule_passes`, `Database::condition`, `select_rows`, `with_reader`, `Collection::check_filter`, `Collection::checked_order` (all in the crate today).
- Produces:

```rust
// authority.rs
/// Who a read or a write acts for.
#[derive(Debug, Clone, PartialEq)]
pub enum Authority { /** Server code: no rule applies, no field is hidden. */ Full, /** The rules of this user apply. */ User(User) }
impl Authority { #[must_use] pub fn user(&self) -> Option<&User>; }
/// The operation of a check (`can`, `authorize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOperation { Read, Create, Update, Delete }
pub(crate) fn authorize_insert(conn: &Connection, schema: &Schema, collection: &CollectionName, spec: &Collection, authority: &Authority, sent: &BTreeSet<String>, row: &Row) -> Result<(), WriteError>;
pub(crate) fn authorize_update(conn: &Connection, schema: &Schema, collection: &CollectionName, spec: &Collection, authority: &Authority, id: &RowId, old: &Row, set: &Row, new: &Row) -> Result<(), WriteError>;
pub(crate) fn authorize_delete(conn: &Connection, schema: &Schema, collection: &CollectionName, spec: &Collection, authority: &Authority, old: &Row) -> Result<(), WriteError>;
/// The answer of `can`: runs `authorize_*` (or the read rule) on `conn` and maps `rule_denied` to `false`.
pub(crate) fn check_on(conn: &Connection, schema: &Schema, user: &User, operation: CheckOperation, collection: &CollectionName, record: &Row, set: Option<&Row>) -> Result<bool, WriteError>;
impl Database { pub fn check(&self, user: &User, operation: CheckOperation, collection: &CollectionName, record: &Row, set: Option<&Row>) -> Result<bool, WriteError>; }
// server_read.rs
pub const MAX_FIND_ROWS: usize = 10_000;
pub(crate) fn get_on(conn: &Connection, db: &Database, authority: &Authority, collection: &CollectionName, id: &RowId) -> Result<Option<Row>, QueryError>;
pub(crate) fn find_on(conn: &Connection, db: &Database, authority: &Authority, collection: &CollectionName, filter: Option<&Expr>, order: &[OrderTerm], limit: Option<usize>) -> Result<Vec<Row>, QueryError>;
impl Database {
    pub fn get_record(&self, authority: &Authority, collection: &CollectionName, id: &RowId) -> Result<Option<Row>, QueryError>;
    pub fn find_records(&self, authority: &Authority, collection: &CollectionName, filter: Option<&Expr>, order: &[OrderTerm], limit: Option<usize>) -> Result<Vec<Row>, QueryError>;
    /// The stored rows of `ids`, with full authority, from one read transaction; `None` for an id with no row. For `old` of a guard.
    pub fn stored_rows(&self, user: &User, ids: &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError>; // None for a row that `user` cannot read (changed 2026-12-07)
}
```

**Rules:**
- `authorize_insert` holds the calls that `apply` has today for an insert, in the same order: `allow(…, "create", …)`, then `check_field_writes(…, insert_changes(…), …)`. `authorize_update`: `allow` on the stored row, `allow` on the merged row, then `check_field_writes(…, update_changes(…), …)`. `authorize_delete`: `allow(…, "delete", …)`. With `Authority::Full` each returns `Ok(())` at its first line. `apply` calls the three functions and has no `allow` or `check_field_writes` call of its own. `apply` takes `authority: &Authority` in the place of `user: &User`. The check of `set.contains_key("id")`, `normalize` and the type checks stay in `apply`, in their order, for the two authorities.
- `check_on` for `Update` with `set`: builds the merged row as `apply` does (the function that makes it is shared: extract `merged_row(old, set)`), and calls `authorize_update`. Without `set`: `allow` on the record only. For `Read`: `rule_passes` on the read rule (a missing rule is `false`). It runs no other rule code.
- `Database::condition` takes `&Authority`. With `Full`, the rule SQL is `(1)` with no values, `query_sql` masks no field, `check_filter` refuses no field as hidden, and `project_row` hides none. The public `query*` functions pass `Authority::User(user.clone())` (D4).
- `find_on`: `check_filter`; `checked_order(order, &Extent::All, …)` (1 to 3 terms; no term is the empty order: then the order is `id`); `limit` must be 1 to `MAX_FIND_ROWS`, else `QueryError::InvalidOrder` with a new `OrderError::LimitOutOfRange { max }`; reads `limit.unwrap_or(MAX_FIND_ROWS) + 1` rows with `select_rows` and the condition's order; with no `limit`, more than `MAX_FIND_ROWS` rows is `QueryError::TooManyRows`. Rows are projected for the authority. The null rules need no code here: `condition` uses the engine of a `sub`.
- A filter of server code cannot hold `_user` or `_exists`: `find_on` refuses an `Expr` that holds `Expr::User` with `ExprError::UserNotAllowed` (the variant exists).

- [ ] **Step 1: Write the failing tests.**

`tests/authority.rs` (use the helpers of `tests/support/mod.rs`; read `tests/field_write.rs` first for the schema and the open helper):

```rust
/// `can` gives the answer that the write then proves, for each op of a fixed table.
#[test]
fn check_agrees_with_the_write_for_each_operation() {
    let db = open(SCHEMA);                              // notes: owner-only rules; a write rule on `pinned` for admins
    let (alice, bob) = (member("alice"), member("bob"));
    seed(&db, &alice, "n1");
    let mut seen = 0;
    for (user, operation, record, set) in cases(&alice, &bob) {
        let answer = db.check(&user, operation, &notes(), &record, set.as_ref()).unwrap();
        let written = db.write(&user, vec![op_of(operation, &record, set.as_ref())]);
        match written {
            Ok(_) => assert!(answer, "{operation:?} passed but can said no"),
            Err(error) if error.code() == "rule_denied" => assert!(!answer, "{operation:?} was denied but can said yes"),
            Err(other) => panic!("{other}"),
        }
        seen += 1;
    }
    assert_eq!(seen, 8, "each case ran");
}
```

  - `full_authority_skips_the_row_rule_and_the_field_write_rules_and_keeps_validation`: a `Full` insert of a row that the create rule refuses is stored; a `Full` insert with a wrong type is `invalid_row`; a `Full` update of `id` is `invalid_row`.
  - `apply_has_no_rule_call_of_its_own` (a source test): read `src/database.rs`, take the text of `fn apply`, and assert that it holds `authorize_insert(`, `authorize_update(` and `authorize_delete(` and holds neither `allow(` nor `check_field_writes(`. Mutation that makes it fail: a copy of a rule check put back into `apply`.

`tests/server_read.rs`: `find_with_full_authority_returns_hidden_rows_and_hidden_fields`; `find_as_a_user_equals_query_for_that_user` (the same rows as `Database::query`, for three filters); `find_reads_exactly_limit_rows_in_the_order_then_id` (four rows with one title: `limit: 2` gives two rows, the two lowest ids); `find_with_no_limit_and_10_001_rows_is_too_many_rows`; `a_limit_of_0_or_10_001_is_invalid_order`; `a_filter_with_a_user_value_is_refused`; `get_as_a_user_who_cannot_read_the_row_is_none`; `stored_rows_gives_none_for_a_missing_id_and_keeps_the_order`.

- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test authority --test server_read` — Expected: compile error (`Authority` does not exist).
- [ ] **Step 3: Implement.** Move the rule calls first, with no other change, and run the whole suite of the crate: it must pass before the next step. Then `Authority` in `condition`. Then the new functions.
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data -p ferrobase-sync` — Expected: all pass with no change to an existing test (spec 16.2, first line).
- [ ] **Step 5: fmt, clippy, commit** `data: Authority, the three authorize functions, and reads for server code`.

### Task 7: Hook sessions in the write path

**Files:**
- Create: `crates/ferrobase-data/src/session.rs`; `crates/ferrobase-data/tests/support/scripted.rs`, `tests/hook_session.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`WriterCommand::Write`, `write_batch` split, `apply`, `WriteError`, `STORED_CODES`, `store_refusal`, `lookup_key`, `replay`, `open_writer_connection`, `Options`), `lib.rs`; each test that builds `WriteError::InvalidRow` or matches `HookTimeout`

**Interfaces:**
- Consumes: `Authority`, `authorize_*` (Task 6).
- Produces (`session.rs`; each item is public and exported from `lib.rs`):

```rust
#[derive(Debug, Clone, PartialEq)]
pub struct Origin { pub request_id: String, pub caller: Option<User>, pub depth: u8 }
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation { Create, Update, Delete }            // as_str(): "create" | "update" | "delete"
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind { Guard, Before, BeforeCommit }        // as_str(): "guard" | "before" | "before_commit"
/// The registrations of a bundle that the write path needs: the index of each function, in registration order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookTable {
    pub guard: BTreeMap<(CollectionName, Operation), Vec<usize>>,
    pub before: BTreeMap<(CollectionName, Operation), Vec<usize>>,
    pub before_commit: Vec<(usize, CollectionName)>,
    pub after: BTreeMap<(CollectionName, Operation), Vec<usize>>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct RecordChange { pub operation: Operation, pub id: RowId, pub record: Option<Row>, pub old: Option<Row> }
#[derive(Debug, Clone, PartialEq)]
pub enum HookInput {
    Guard { user: User, values: Option<Row>, old: Option<Row> },
    Before { record: Row, old: Option<Row> },
    BeforeCommit { changes: Vec<RecordChange> },
}
#[derive(Debug, Clone, PartialEq)]
pub struct HookCall { pub kind: HookKind, pub index: usize, pub collection: CollectionName, pub operation: Option<Operation>, pub input: HookInput, pub origin: Origin }
#[derive(Debug, Clone, PartialEq)]
pub enum HookReply { /** A guard, a delete hook, a beforeCommit hook. */ Done, /** The record as a create or update hook left it. */ Record(Row) }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit { Record, Commit, Transaction, DbTransaction, Guard, GuardBatch }   // as_str(): record | commit | transaction | db_transaction | guard | guard_batch
#[derive(Debug, Clone, PartialEq)]
pub enum HookError {
    Rejected { reason: String, message: String, field: Option<String> },
    /// An uncaught forbidden error.
    Denied,
    /// Any other throw, or a wrong return value. The text is for the log only.
    Failed(String),
    /// The runtime reached its memory limit.
    OutOfMemory,
    /// The deadline of the call passed.
    Timeout,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookLimits { pub record: Duration, pub commit: Duration, pub transaction: Duration, pub db_transaction: Duration, pub guard: Duration, pub depth: u8 }
// Default: 100 ms, 100 ms, 5 s, 1 s, 100 ms, 8.
/// The error of a database call of server code, as JS gets it.
#[derive(Debug, Clone, PartialEq)]
pub struct DbError { pub code: &'static str, pub message: String, pub field: Option<String>, pub reason: Option<String> }
impl From<&WriteError> for DbError; impl From<&QueryError> for DbError;
#[derive(Debug, Clone, PartialEq)]
pub enum TxRequest {
    Get { authority: Authority, collection: CollectionName, id: RowId },
    Find { authority: Authority, collection: CollectionName, filter: Option<Expr>, order: Vec<OrderTerm>, limit: Option<usize> },
    Write { authority: Authority, ops: Vec<Op> },
    Check { user: User, operation: CheckOperation, collection: CollectionName, record: Row, set: Option<Row> },
    // Task 8 adds Commit and Rollback; Task 10 adds Sql; plan 2 adds Enqueue.
}
#[derive(Debug, Clone, PartialEq)]
pub enum TxReply { Record(Option<Row>), Records(Vec<Row>), /** The stored record of each insert and update, in op order. */ Written(Vec<Row>), Allowed(bool), Done, Failed(DbError) }
pub trait TxServer { fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply; }
pub trait HookSession: Send {
    fn table(&self) -> &HookTable;
    /// Runs one hook and returns its result. While the hook runs, each database request of it goes to `tx.serve(request, self)`.
    /// At `deadline` the call returns `HookError::Timeout`; it does not wait for the hook to stop.
    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;
pub trait ServerCode: Send + Sync {
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy>;
    fn guard(&self, session: &mut dyn HookSession, user: &User, ops: &[Op], old: &[Option<Row>]) -> Result<(), WriteError>;
}
/// No server code: no session, no guard.
pub struct NoServerCode;
#[derive(Debug, Clone, PartialEq)]
pub struct Written { pub seq: u64, pub records: Vec<Row> }
impl Database {
    pub fn write_keyed_with(&self, authority: &Authority, origin: Origin, key: Option<&WriteKey>, ops: Vec<Op>, session: Option<Box<dyn HookSession>>) -> Result<Written, WriteError>;
}
```

- `WriteError` after this task: `InvalidRow { collection, message, field: Option<String> }`; `Rejected { reason: String, message: String, field: Option<String> }` (code `rejected`; the message is the app's); `ServerError(String)` (code `server_error`; `Display` is the fixed text `the server could not do this write`; the `String` is the detail for the log); `HookTimeout { limit: Limit }` (code `hook_timeout`; `Display` is `the server could not do this write in time`); `Busy` (code `server_busy`; `Display` is `the server is busy; send the write again`); `HookRejected` and `HookPanicked` stay until Task 14 for the old path. New: `fn field(&self) -> Option<&str>` and `fn reason(&self) -> Option<&str>`. `is_decided` is false for `ServerError`, `HookTimeout` and `Busy`. `STORED_CODES` gets `rejected`.

**Rules:**
- `write_batch` becomes `begin_batch` (the transaction, the key lookup, the sequence number, the `Batch`), `apply` for each op, and `finish_batch` (`stamp`, the stored sequence number, the write key, the commit). `Batch` gets `HookClock` (the hook time of the transaction so far, the count of hook calls, the set of collections) and the nesting depth.
- `apply` returns `Result<Option<Row>, WriteError>`: the stored record of an insert or an update, read as `read_row` reads it.
- `run_before_hooks(scope, session, collection, operation, record, old, origin)` replaces nothing yet (D3): `apply` calls `run_hook` (old) and then `run_before_hooks` at the same place, between the first `check_types` and the second `normalize`. For a delete, `run_before_hooks` runs after `authorize_delete` and before `delete_row`.
- For each hook index of `session.table().before[(collection, operation)]`, in order: `session.call(HookCall { … }, &mut scope, deadline)`. A `Record(row)` reply replaces the record for the next hook. `HookReply::Done` for a create or update hook, and `Record` for a delete hook, are `ServerError`. The first error stops the rest.
- Deadlines (spec 8.7): for the outermost op (nesting 0), `deadline = min(now + limits.record, transaction_start_of_hooks + limits.transaction − used)`, where `used` is the hook time of the transaction so far. The record limit covers the hooks of one op together. A nested write (nesting above 0) passes the deadline of its outer hook on: it gets no limit of its own. When `session.call` returns `Timeout`, the error is `HookTimeout { limit }` with the limit that ended first.
- Depth (spec 8.8): `origin.depth` of a nested write is the hook's depth plus 1. A write at a depth above `limits.depth` is `ServerError` whose detail names the chain of collections. The transaction rolls back.
- A guard inside a transaction (spec 9.1, for `tx.as(user)`): `apply` gets a flag `guards_in_tx` from its caller. With the flag and `Authority::User`, the guards of `session.table().guard[(collection, operation)]` run before the row is read for the rule, with `HookInput::Guard`, and their time counts in the record limit. Task 8 sets the flag; a client batch never sets it (its guards ran before the transaction).
- `hooks_slow`: when the hook time of the transaction goes above one fifth of `limits.transaction`, `finish_batch` and the error path log one `warn` event `hooks_slow` with `collections`, `calls` and `duration_ms`.
- The map from `HookError` to `WriteError`: `Rejected` → `Rejected`; `Denied` → a new variant `WriteError::Forbidden` (code `rule_denied`, `Display` `this write is not permitted`, decided and stored); `Failed(text)` → `ServerError(text)`; `OutOfMemory` → `ServerError("out of memory")`; `Timeout` → `HookTimeout { limit }`.
- A Rust panic inside `session.call` fails only its batch (`catch_unwind`, as `run_hook` today) with `ServerError`.
- `_writes` gets `field TEXT` and `reason TEXT` (D7): `open_writer_connection` checks `("_writes", "reason")` as it checks `("_tombstones", "version")`; `store_refusal` writes them; `replay` returns `WriteError::Stored { code, message, field, reason }`.
- `WriterCommand::Write` carries `authority`, `origin`, `session`. `Database::write` and `write_keyed` stay as thin callers with `Authority::User`, an `Origin` with an empty request id and no session.

**Under model (b):** no change (the lock order is a fact of the caller).

- [ ] **Step 1: Write the scripted session** in `tests/support/scripted.rs`:

```rust
//! A `HookSession` with no JS: each hook is a closure. It records each call with its deadline.
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ferrobase_data::{HookCall, HookError, HookReply, HookSession, HookTable, TxServer};

pub type Script = Box<dyn FnMut(&HookCall, &mut dyn TxServer, &mut dyn HookSession, Instant) -> Result<HookReply, HookError> + Send>;

#[derive(Clone, Default)]
pub struct Seen(pub Arc<Mutex<Vec<(HookCall, Instant)>>>);

pub struct Scripted { pub table: HookTable, pub scripts: Vec<Option<Script>>, pub seen: Seen }

impl HookSession for Scripted {
    fn table(&self) -> &HookTable { &self.table }
    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError> {
        self.seen.0.lock().unwrap().push((call.clone(), deadline));
        // The script is taken out while it runs, so that it can pass `self` to `tx.serve` for a nested write.
        let mut script = self.scripts[call.index].take().expect("a hook does not call itself in a test");
        let result = script(&call, tx, self, deadline);
        self.scripts[call.index] = Some(script);
        result
    }
}

/// A hook that never ends: it waits for its deadline and reports a time-out, as a lease does.
pub fn never_ends() -> Script {
    Box::new(|_, _, _, deadline| { std::thread::sleep(deadline.saturating_duration_since(Instant::now())); Err(HookError::Timeout) })
}
```

- [ ] **Step 2: Write the failing tests** in `tests/hook_session.rs`. Each test asserts the number of hook calls from `Seen`.
  - `the_order_is_rule_then_type_check_then_hook_then_statement`: a hook on create. (a) A row that the create rule refuses: `rule_denied`, 0 hook calls. (b) A row with a wrong type: `invalid_row`, 0 calls. (c) A good row: 1 call, and inside the hook `tx.serve(Get)` for the row's id gives `Record(None)` (the statement did not run yet).
  - `two_hooks_run_in_registration_order_and_the_second_sees_the_first` (titles `a` → `a1` → `a12`).
  - `a_rejection_stops_the_rest_and_stores_nothing`.
  - `a_reject_in_the_middle_of_a_batch` (spec 16.2 and 16.4): five inserts; the hook rejects the fourth with `reason: "no"`, `field: Some("title")`. Assert: no row of the batch is in the table; `on_commit` got no commit (a counter in `Options::on_commit`); the same key again gives `WriteError::Stored` with the code `rejected`, the same `reason` and `field`, and `Seen` has still exactly 4 calls. Mutation that makes it fail: `is_decided` false for `Rejected`.
  - `the_record_limit_ends_a_hook_that_never_ends` — `HookLimits { record: 20 ms, transaction: 10 s, .. }` and `never_ends()`: `HookTimeout { limit: Limit::Record }`; the row is not stored; a second write with no hook then commits (the writer serves the next command). Mutation: the deadline computed from `limits.transaction` only.
  - `the_transaction_limit_ends_first_when_the_record_limit_is_larger` — `record: 10 s`, `transaction: 20 ms`: `Limit::Transaction`.
  - `a_batch_of_500_inserts_passes_and_each_record_gets_a_new_record_limit`: default limits; the hook returns at once. Assert 500 calls, and for each pair of calls in a row `deadline[i + 1] > deadline[i]`, and `deadline[i] <= call_time[i] + 100 ms` (the scripted session records `Instant::now()` at the call; this compares two recorded instants, it does not time the test).
  - `a_nested_write_runs_its_hooks_one_level_deeper_with_the_outer_deadline`: the hook of `notes` writes an `authors` row through `tx.serve(Write, session)`; the hook of `authors` sees `origin.depth == 1` and the same deadline.
  - `depth_9_fails_with_the_chain`: a hook that writes its own collection; the error is `ServerError` whose detail holds the collection name 9 times; nothing is stored.
  - `a_hook_that_returns_done_for_a_create_is_a_server_error`.
  - `a_panic_in_the_session_fails_only_its_batch`.
  - `hooks_slow_is_logged_once` — `transaction: 100 ms`; a hook that sleeps 30 ms: one `warn` event `hooks_slow` (collect events with the helper that `tests/support/mod.rs` has for `tracing`; if it has none, add a minimal collector there; plan 2 replaces it with `ferrobase-testlog`).
  - `an_old_writes_table_is_refused_at_open`.
- [ ] **Step 3: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test hook_session` — Expected: compile error (`HookSession` does not exist).
- [ ] **Step 4: Implement**, in this order: `session.rs`; the `WriteError` variants; the split of `write_batch` with no session (run the crate's suite: green); `run_before_hooks` and the deadlines; depth; `_writes`.
- [ ] **Step 5: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data -p ferrobase-js -p ferrobase-sync -p ferrobase` — Expected: all pass.
- [ ] **Step 6: fmt, clippy, commit** `data: hook sessions in the write path, with the three limits and the depth`.

### Task 8: `TxScope` and the explicit transaction

**Files:**
- Create: `crates/ferrobase-data/src/tx.rs`; `crates/ferrobase-data/tests/transaction.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`WriterCommand::Transaction`, the writer loop), `session.rs` (`TxRequest::Commit`, `Rollback`; `TxReply::Committed(u64)`), `lib.rs`

**Interfaces:**
- Consumes: `begin_batch`, `apply`, `finish_batch`, `get_on`, `find_on`, `check_on`, the types of Task 7.
- Produces:

```rust
// tx.rs
/// What the writer does for a request of server code on the open transaction. `apply` makes one for each hook call.
pub(crate) struct TxScope<'a> { /* conn, schema, feed, batch, limits, origin, guards_in_tx */ }
impl TxServer for TxScope<'_>
/// An open explicit transaction. Dropping it without a commit rolls it back.
pub struct TxHandle { /* a sender of (TxRequest, Sender<TxReply>) */ }
impl TxHandle {
    /// Sends one request and waits for its reply. After the transaction ended: `DbError { code: "transaction_closed", .. }`.
    pub fn request(&self, request: TxRequest) -> TxReply;
}
impl Database {
    /// Opens a write transaction for server code. It returns when the writer has begun it. `session` runs the hooks of its record writes.
    pub fn transaction(&self, origin: Origin, session: Box<dyn HookSession>) -> Result<TxHandle, WriteError>;
}
```

**Rules:**
- `TxScope::serve`: `Get` → `get_on`; `Find` → `find_on`; `Write` → `apply` for each op, in order, at nesting + 1, with `guards_in_tx` set; the reply holds the stored records; the first error is `Failed` and ends the ops of that request (the statements of the earlier ops of the request stay in the transaction: the caller decides if it throws). `Check` → `check_on`.
- `WriterCommand::Transaction { origin, session, requests, begun, span }`: the writer runs `begin_batch`, sends "begun", and serves `requests` with `recv_timeout` until the deadline `begun + limits.db_transaction`. `Commit` runs `finish_batch` and replies `Committed(seq)`; the writer then sends the `Commit` to `on_commit`, as for a batch. `Rollback`, a closed channel or the deadline rolls back. At the deadline the next request gets `Failed(hook_timeout…)`: use `DbError { code: "hook_timeout", message, reason: Some("db_transaction") }`, and the event has `limit = db_transaction`. A statement that the progress handler stopped does not end the transaction (Task 1): each roll-back path runs `ROLLBACK` itself, and a test asserts `is_autocommit()` before the next command.
- The hook limits apply inside: the deadline of a hook call in an explicit transaction is the earliest of the record limit, the transaction limit for hooks and the limit of `db.transaction`.
- While the transaction is open the writer serves no other command (they wait in the channel, as today).
- A request after the end gets `transaction_closed`.

- [ ] **Step 1: Write the failing tests** in `tests/transaction.rs`:
  - `a_transaction_reads_its_own_writes_and_commits_one_commit`: write two rows through `Write`, `Find` sees both, a reader (`db.find_records`) sees none before `Commit`; after it, one `Commit` reached `on_commit` with two changes and one `seq`.
  - `a_dropped_handle_rolls_back_and_the_writer_serves_the_next_write`.
  - `a_failed_write_request_leaves_the_transaction_usable`: a `Write` that fails with `not_found`, then a good `Write`, then `Commit`: the good row is stored.
  - `the_limit_of_db_transaction_ends_an_idle_transaction` — `db_transaction: 20 ms`: the test opens the transaction and waits on the event "a second writer command got its answer" (a plain `db.write` from another thread, which can only be served after the roll-back); then `request(Commit)` gives `transaction_closed`. The log has one `error` event with `limit = db_transaction`. Mutation: no deadline on `recv_timeout`: the second write never returns and the test hangs at its `HANG_GUARD` (use the hang guard of `ferrobase_sync::test_support` as the suites do; a hang is a failure, not an elapsed-time assertion).
  - `a_hook_in_a_transaction_gets_the_earliest_of_the_three_limits` — `record: 10 s`, `transaction: 10 s`, `db_transaction: 30 ms`, a hook that `never_ends()`: `HookTimeout { limit: Limit::DbTransaction }`.
  - `a_guard_runs_before_its_op_inside_a_transaction_for_a_user_write`: `Write { authority: User(bob), .. }` with a guard in the table: the guard call comes before the `before` call in `Seen`; a `Full` write has no guard call.
  - `check_reads_the_transaction`: after a `Write` that makes bob a member, `Check` for bob is `Allowed(true)`; a reader-side `db.check` is `false`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test transaction` — Expected: compile error.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data: explicit transactions for server code`.

### Task 9: `beforeCommit`, the origin of a commit, and the mark of a record change

**Files:**
- Create: `crates/ferrobase-data/tests/before_commit.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`finish_batch`, `Change`, `Commit`), `capture.rs` (`RawChange::by_record`, `to_changes`), `tx.rs`

**Interfaces:**
- Consumes: `to_changes` (`capture.rs`), `HookTable::before_commit`, `HookInput::BeforeCommit`, `RecordChange`.
- Produces: `Commit { seq, changes, origin: Origin }`; `Change { collection, old, new, by_record: bool }` (true when a record write or a foreign-key action of one touched the row; Task 10 makes it false for a row that only raw SQL changed); `pub(crate) fn record_changes(feed, schema, collection) -> Vec<RecordChange>` (the capture's view so far, one entry for each record, `by_record` only).

**Rules:**
- `finish_batch`, before `stamp`: walk `session.table().before_commit` one time, in order. At a hook's turn, compute `record_changes` for its collection; when the list is not empty, call the hook with all of them. A hook never runs twice.
- The deadline: the hooks of one collection together have `limits.commit`; their time counts in the transaction limit for hooks; in an explicit transaction also `db_transaction`. A write of the hook and the `before` hooks of that write count inside the commit limit (nesting above 0).
- A late change: after the walk, for each hook that had its turn, compare the count of `by_record` raw changes of its collection at its turn with the count now. If a later hook changed it, fail with `ServerError` whose detail names both hooks in the form `register the hook of <A> after the hook of <B>`. A hook's writes to its own collection during its own run are not late.
- A reject rolls the whole transaction back with `Rejected`; it is stored with the write key.
- A row that a foreign-key action changed is in `changes`. A cascaded row fires no `before` hook (no code: SQLite does it inside the statement).
- With no session, or an empty `before_commit`, `finish_batch` runs no extra query.

- [ ] **Step 1: Write the failing tests** in `tests/before_commit.rs` (scripted session):
  - `the_hook_runs_once_with_one_entry_for_each_record` — a batch that inserts `l1`, updates `l1`, inserts `l2`, deletes an old `l0`: one call; three entries: `l1` create (`old` none, the last record), `l2` create, `l0` delete (`record` none).
  - `a_cascaded_row_is_in_the_changes_and_fires_no_before_hook`.
  - `a_hook_can_write_and_the_write_is_in_the_commit`.
  - `a_reject_rolls_the_whole_transaction_back`.
  - `hooks_run_in_registration_order_and_a_hook_with_no_changes_does_not_run`.
  - `a_late_change_fails_and_names_both_hooks`: hook 0 on `entries`, hook 1 on `lines`; hook 1 updates an entry → `ServerError` with `register the hook of app/entries after the hook of app/lines`. Mutation: the walk runs hook 0 again → the test's call count (exactly 2) fails.
  - `the_commit_limit_ends_a_hook_that_never_ends` → `Limit::Commit`; and the event has `limit = commit`.
  - `a_commit_carries_its_origin`.
  - `a_batch_with_no_before_commit_hook_runs_the_same_statements_as_before` (count statements with the `trace` feature, as `tests/database.rs` does today).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test before_commit` — Expected: FAIL (0 calls).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data -p ferrobase-sync` — Expected: all pass (the sync server reads `Commit` and `Change`; the new fields need a mechanical change in `matching.rs` test builders).
- [ ] **Step 5: fmt, clippy, commit** `data: beforeCommit hooks, and the origin of a commit`.

### Task 10: Raw SQL under the authorizer

**Files:**
- Create: `crates/ferrobase-data/src/raw_sql.rs`; `crates/ferrobase-data/tests/raw_sql.rs`
- Modify: `crates/ferrobase-data/src/tx.rs` (`TxRequest::Sql`), `session.rs`, `capture.rs` (the raw mark), `stamp.rs` (`_version` of a raw change), `database.rs` (`Database::sql`), `lib.rs`

**Interfaces:**
- Consumes: the `AuthAction` variants that Task 1 recorded; `Capture`; `stamp`.
- Produces:

```rust
/// A bound value of a raw statement. An array or an object of JS arrives as `Text` with its JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue { Null, Bool(bool), Int(i64), Real(f64), Text(String) }
pub type SqlRow = serde_json::Map<String, serde_json::Value>;
// TxRequest::Sql { text: String, params: Vec<SqlValue> }; TxReply::SqlRows(Vec<SqlRow>)
impl Database {
    /// One raw statement of server code, outside a transaction: a read-only statement on a reader; another statement as its own write transaction, with the session of the caller for nothing (raw SQL runs no hook).
    pub fn sql(&self, origin: Origin, text: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, DbError>;
}
pub(crate) fn run_raw(conn: &Connection, text: &str, params: &[SqlValue], deadline: Instant, capture: Option<&Capture>) -> Result<Vec<SqlRow>, DbError>;
```

**Rules:**
- `run_raw` installs the authorizer, prepares the statement, removes the authorizer, and runs it. The authorizer is on only while a raw statement of server code is prepared, so the server's own statements pay nothing.
- The authorizer denies: each `CREATE`, `DROP` and `ALTER` action; `PRAGMA`; `ATTACH`; `DETACH`; an insert, update or delete on a table whose name starts with `_`; an update of the column `_seq` or `_version` of any table; a read of `sqlite_schema` is permitted. A denied statement is `DbError { code: "forbidden_sql", message }`; the message names the action and the table, never a value.
- One statement for each call: text that holds a second statement after the first is `forbidden_sql` ("one statement for each call"). Use the tail check of `rusqlite` (`Batch` gives the count; or prepare and compare the consumed length); do not parse SQL by hand.
- The progress handler is on while the statement runs, and stops it at `deadline` (`SQLITE_INTERRUPT` → `DbError { code: "hook_timeout", reason: Some(limit) }`). Outside a transaction the deadline is `now + limits.db_transaction`. After a stop the transaction is still open (Task 1: `is_autocommit()` is false, and the next statement runs in it), so the writer runs `ROLLBACK` itself before it serves the next command. The authorizer sees more than one action for a statement, and the DDL action is not always the first (`CREATE TABLE` first gives `Insert { sqlite_master }`): match on each action, not on the first. The facts file lists the actions.
- A result row is an object keyed by column name. Integer → number (an integer outside ±2^53 − 1 is the error `invalid_row` that names the column); real → number; text → string; null → null; a blob → the error `invalid_row` ("a blob column cannot be returned"). At most `MAX_FIND_ROWS` rows (`too_many_rows`).
- The raw mark: while a raw statement runs, `Capture` records each change with `by_record = false`. `to_changes` gives a `Change` `by_record = false` only when each raw change of the row has the mark false.
- The commit step (`stamp`): each row that a raw statement changed gets the commit's `_seq`, a delete gets its tombstone (as today), and `_version` goes up by one where the statement did not raise it (compare the captured old and new `_version`).
- A raw write runs no validation and no hook, and `record_changes` (Task 9) leaves the row out.
- `Database::sql` outside a transaction: `Statement::readonly()` decides. A read runs on a reader (`with_reader`). A write runs as a writer command with `begin_batch`, `run_raw`, `finish_batch`, so it gets a `seq` and one `Commit`.

- [ ] **Step 1: Write the failing tests** in `tests/raw_sql.rs`:

```rust
/// Each statement that spec 6.5 forbids is refused before it runs, and the database is unchanged.
#[test]
fn the_authorizer_refuses_each_forbidden_statement() {
    let db = open(SCHEMA);
    let forbidden = [
        "CREATE TABLE x (a)", "CREATE INDEX i ON app_notes (title)", "CREATE TRIGGER t AFTER INSERT ON app_notes BEGIN SELECT 1; END",
        "CREATE VIEW v AS SELECT 1", "DROP TABLE app_notes", "ALTER TABLE app_notes ADD COLUMN x", "ALTER TABLE app_notes RENAME TO y",
        "PRAGMA foreign_keys = OFF", "PRAGMA journal_mode = DELETE", "ATTACH DATABASE ':memory:' AS other", "DETACH DATABASE main",
        "INSERT INTO _meta (key, value) VALUES ('seq', 0)", "UPDATE _meta SET value = 0", "DELETE FROM _writes", "DELETE FROM _tombstones",
        "INSERT INTO _jobs (id) VALUES ('x')", "DELETE FROM _migrations",
        "UPDATE app_notes SET _seq = 0", "UPDATE app_notes SET _version = 1", "UPDATE app_notes SET title = 'x', _seq = 0",
        "VACUUM", "REINDEX",
    ];
    let before = dump(&db);                              // every table of sqlite_schema with its rows, through with_writer
    for text in forbidden {
        let error = db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(dump(&db), before);
    assert_eq!(forbidden.len(), 22);
}
```

  (`_jobs` exists from plan 2; until then the authorizer refuses it by the name rule, with no table: SQLite reports "no such table" before the authorizer for a missing table. Create the table by hand in the test's set-up with `with_writer`, so that the authorizer is what refuses.)
  - `the_same_statements_are_refused_inside_a_transaction` (through `TxHandle::request(Sql)`), and the transaction is still usable after each.
  - `two_statements_in_one_text_are_refused`: `"SELECT 1; DROP TABLE app_notes"`; the table still exists.
  - `a_raw_write_feeds_the_commit_and_runs_no_hook`: an `UPDATE` through `db.sql` with a scripted session that has `before` and `beforeCommit` hooks: 0 hook calls; one `Commit` with one change, `by_record == false`; the row's `_seq` is the commit's number and `_version` went up by one. A `DELETE` leaves a tombstone.
  - `a_row_that_a_record_write_and_raw_sql_both_changed_is_a_record_change`.
  - `the_version_goes_up_by_exactly_one_for_two_raw_updates_of_one_row_in_one_transaction`.
  - `a_read_only_statement_runs_on_a_reader_and_makes_no_commit` (the `seq` does not move).
  - `a_statement_that_never_ends_is_stopped_at_the_limit_and_the_writer_serves_the_next_write` — `db_transaction: 20 ms`; `WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) UPDATE app_notes SET title = (SELECT count(*) FROM c)`. Mutation: no progress handler → the test hangs at the hang guard.
  - `values_bind_and_never_become_text`: the parameter `"x'); DROP TABLE app_notes; --"` is stored as that title.
  - `the_authorizer_is_off_for_the_servers_own_statements`: after a refused statement, a migration-style `with_writer(|c| c.execute_batch("CREATE TABLE ok (a)"))` passes.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test raw_sql` — Expected: compile error (`Database::sql` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data: raw SQL for server code, under an authorizer and a progress handler`.

---

## Stage D: the pool

Task 11 is built (for one runtime with one context). Task 11W is the writer; it is here because it must come before the pool tasks, and it touches no file of the pool. Tasks 12B to 13 are written for the hybrid with a runtime for each call on the shared threads (the section "The pool model is decided"). Their order is 12A, 12B, 12, 12C, 12D, 13. Task 12A is built: it was written for a context for each call, two of its facts were false, and the owner then chose a runtime for each call (facts file, sections 12 and 13). Its text below is the record of what was built.

### Task 11: One runtime: the load, the module `ferrobase:server`, the registration table

**Files:**
- Create: `crates/ferrobase-js/src/runtime.rs`, `server_module.js`, `table.rs`, `error.rs`; `crates/ferrobase-js/tests/load.rs`
- Modify: `crates/ferrobase-js/src/lib.rs` (the new modules; `HookRuntime` stays until Task 14), `Cargo.toml` (`tokio`, with the features that the runtime thread needs: `rt`, `sync`, `time`)

**Interfaces:**
- Consumes: the facts of Task 1 (the async runtime or the fallback; the module API; the frame format); `Thrown::of`, `limited_runtime`, `CONSOLE` of `lib.rs` (move them to `runtime.rs` and `error.rs`); `ferrobase_data::{Schema, CollectionName, HookTable, Operation}`.
- Produces:

```rust
/// The server bundle that a pool loads.
#[derive(Debug, Clone)]
pub struct Bundle { pub code: String, pub map: Option<String>, pub build_id: String }
impl Bundle { /** The bundle of an app with no server code. */ pub fn empty() -> Bundle; }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationKind { Guard, Before, BeforeCommit, After, Job }
/// One registration call of the entry module.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration { pub kind: RegistrationKind, pub collection: Option<CollectionName>, pub operation: Option<Operation>, pub job: Option<String>, pub attempts: Option<u32>, pub index: usize, pub position: String /* "server/index.js:12:7", as QuickJS gives it; plan 2 maps it */ }
#[derive(Debug, Clone, PartialEq)]
pub struct Registrations { pub all: Vec<Registration>, pub hooks: HookTable, pub jobs: BTreeMap<String, usize> }
impl Registrations { pub fn check(raw: Vec<RawRegistration>, schema: &Schema) -> Result<Registrations, LoadError>; }
// error.rs: LoadError gets Registration { message: String, position: String } and RegistrationDiffers; `LoadError::code()`.
/// One runtime on its own thread. Dropping it ends the thread.
pub(crate) struct RuntimeThread { /* mailbox sender, join handle, the shared deadline list */ }
impl RuntimeThread {
    pub(crate) fn start(bundle: &Bundle, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError>;
}
pub struct RuntimeSettings { pub memory_bytes: usize, pub load_limit: Duration }   // 128 MiB, 5 s
```

**Rules:**
- The thread owns one runtime and one context, and (with the async runtime) a current-thread tokio runtime. `set_memory_limit(settings.memory_bytes)`. The interrupt handler reads a shared list of active deadlines and stops JS at the earliest one.
- The globals of spec 6.7: the base objects with `Date`, `Math.random`, typed arrays, `Promise`, `eval`; `console` (each call is one `info` event with the target `ferrobase::server_code` and `context = "console"`; the `CONSOLE` glue stays, so a log call never changes a result); `crypto.getRandomValues` and `crypto.randomUUID` (from `getrandom`, the version of `Cargo.lock`); `TextEncoder`, `TextDecoder`, `queueMicrotask`. `fetch`, `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval` exist and throw `unavailable_here`. `process`, `require`, `Buffer` and `fs` are `undefined`.
- `ferrobase:server` is declared by Rust (Task 1's fact). Its JS half is `server_module.js` (`include_str!`). It exports `hooks`, `jobs`, `db`, `can`, `authorize`, `reject`, `log`, `newId`. In this task: `hooks.guard/before/beforeCommit/after` and `jobs.define` push to the table; `log.debug/info/warn/error(context, message, extra)` make a `tracing` event at that level with the target `ferrobase::server_code` and the fields `context`, `message`, `extra` (plan 2 adds the span, the cut of `extra` at 8 KiB and the tests of the fields); `db`, `can`, `authorize`, `jobs.enqueue` throw `unavailable_here` (Task 13 fills them); `reject` and `newId` come in Task 13.
- A `FerrobaseError` is a class of the module: an `Error` with `name = 'FerrobaseError'`, `code`, `message`, and `field` and `reason` when they apply.
- The load: evaluate the bundle as one ES module named `server/index.js` under the deadline `load_limit`. A top-level `await` is permitted. A module promise that is pending when the runtime has no job fails with `LoadError::Bundle("the entry module awaits a promise that nothing resolves")`. After the load, the table is closed: a registration call throws `unavailable_here`.
- A registration call records the position of its caller (the second frame of `new Error().stack`, read in JS in `server_module.js`).
- `Registrations::check`: an address that does not parse or that the schema does not have, an operation that is not `create`, `update` or `delete`, a function that is not a function, a job name twice, an empty job name → `LoadError::Registration` with a message that names the collection or the job, and the position. Several hooks for one collection and operation are permitted, in order.
- The functions stay in the runtime, in an array of the module; a call names its function by `index`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/load.rs`. The helper `schema()` gives the notes schema of `ferrobase_sync::test_support` (copy the JSON text into the test file; `ferrobase-js` does not depend on `ferrobase-sync`).

```rust
const GOOD: &str = r"
import { hooks, jobs } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => {})
hooks.beforeCommit('notes/notes', () => {})
hooks.after('notes/notes', 'update', () => {})
jobs.define('send-notice', () => {}, { attempts: 3 })
";

#[test]
fn a_good_bundle_gives_its_table_in_registration_order() {
    let (_runtime, raw) = start(GOOD).unwrap();
    let table = Registrations::check(raw, &schema()).unwrap();
    assert_eq!(table.all.len(), 6);
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.before[&(notes.clone(), Operation::Create)], vec![1, 2]);
    assert_eq!(table.hooks.guard[&(notes.clone(), Operation::Create)], vec![0]);
    assert_eq!(table.hooks.before_commit, vec![(3, notes.clone())]);
    assert_eq!(table.hooks.after[&(notes, Operation::Update)], vec![4]);
    assert_eq!(table.jobs["send-notice"], 5);
    assert_eq!(table.all[5].attempts, Some(3));
    assert!(table.all[1].position.starts_with("server/index.js:4:"), "{}", table.all[1].position);
}
```

  - `a_throw_at_load_fails_with_its_message`; `a_load_that_never_ends_fails_at_the_load_limit` (`load_limit: 50 ms`, `for (;;) {}` → `LoadError::Timeout`); `a_top_level_await_passes_and_a_pending_one_fails_at_once` (the second with `load_limit: 1 h`: the test returns, so the failure did not wait for the limit).
  - `a_registration_for_a_collection_that_does_not_exist_names_it_and_its_line`; `an_operation_that_does_not_exist`; `a_hook_that_is_not_a_function`; `a_job_name_twice`.
  - `a_registration_after_the_load_throws_unavailable_here`: the bundle stores `hooks` in `globalThis.late`; after the load the test evaluates `late.before('notes/notes', 'create', () => {})` through a test-only `RuntimeThread::eval_for_tests` and reads `error.code`.
  - `each_primitive_throws_unavailable_here_at_load`: `db.get`, `db.find`, `can`, `authorize`, `jobs.enqueue`, each in a `try` at the top level; the bundle registers one job named after the codes that it caught; assert the name is `unavailable_here,unavailable_here,unavailable_here,unavailable_here,unavailable_here`.
  - `the_globals_of_3a`: a table of `typeof` results; `fetch()` and `setTimeout(() => {})` throw `unavailable_here`; `typeof process`, `require`, `Buffer` are `undefined`; `crypto.randomUUID()` matches the UUID v4 pattern; `new TextDecoder().decode(new TextEncoder().encode('é'))` is `é`.
  - `a_bundle_with_no_registration_gives_an_empty_table` (`Bundle::empty()`).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test load` — Expected: compile error.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js` — Expected: all pass (the old `tests/hooks.rs` and `hook_rows.rs` too).
- [ ] **Step 5: fmt, clippy, commit** `js: one runtime thread, the module ferrobase:server and the registration table`.

### Task 11W: The writer and the disk

Spec section 8.10; the measurement is in the facts file, section 11. This task does not depend on the pool.

**Files:**
- Create: `crates/ferrobase-data/tests/durability.rs`, `crates/ferrobase-data/tests/wal_ceiling.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`Options`, `open_writer_connection`, `writer_loop`, `with_reader`, `QueryError`, `replace_database_id`, `Database::open`, `Drop for Database`), `session.rs` (the doc comments of `TxRequest::Commit` and `TxReply::Committed`: they say "durable"), `tx.rs`, `raw_sql.rs`, `lib.rs`; `crates/ferrobase-data/tests/sqlite_facts.rs`
- Modify (each names `wait_for_disk`; 17 uses in 9 files): `crates/ferrobase-data/src/{database.rs,raw_sql.rs,tx.rs}`, `crates/ferrobase-data/tests/{before_commit.rs,check.rs,raw_sql.rs,server_read.rs,transaction.rs}`, `crates/ferrobase-sync/src/test_support.rs`
- Modify: `crates/ferrobase-sync/src/test_support.rs` (`restart_unclean`), `crates/ferrobase-sync/tests/reconnect.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`Settings`, `serve`), `main.rs` (the flag), `crates/ferrobase/Cargo.toml` (the `nix` feature `signal`, as a dev-dependency for Unix), `crates/ferrobase/tests/serve.rs`
- Modify: `client/src/connection.ts`, `client/src/key-subscriptions.ts`; `client/tests/connection.test.ts`, `client/tests/keys.test.ts`, `client/tests/aggregate.test.ts`

**Interfaces:**
- Consumes (each one read in the code):
  - `pub fn replace_database_id(conn: &mut Connection) -> Result<(u64, u64), DatabaseIdError>` (`database.rs`; it opens its own transaction).
  - `fn open_writer_connection(dir: &Path) -> Result<Connection, OpenError>` and `fn writer_loop(conn, schema, columns, commands, options)` (`database.rs`); `WriterCommand::Shutdown`; `impl Drop for Database` (it sends `Shutdown` and joins the writer thread).
  - `pub(crate) fn with_reader<T>(&self, work: impl FnOnce(&Connection) -> Result<T, QueryError>) -> Result<T, QueryError>` (`database.rs`): each read on a reader connection goes through it, inside `BEGIN DEFERRED` … `ROLLBACK`.
  - `Options::wait_for_disk: bool` (`database.rs`); the test `a_commit_waits_for_the_disk_unless_the_options_say_otherwise` in the same file.
  - `QueryError::code()` and `impl From<&QueryError> for DbError` (`database.rs`, `session.rs`); `WriterError`.
  - `rusqlite::Connection::get_interrupt_handle() -> InterruptHandle`, `InterruptHandle::interrupt()`, `Connection::progress_handler` (rusqlite 0.37).
  - `ferrobase_sync::server::session_fingerprint(database_id: u64, schema_version: &str, user: &User) -> String`; `TestServer::restart(self, schema_version: &str, restore: Option<PathBuf>) -> TestServer` (`test_support.rs`).
  - `pub async fn serve(app_dir, data, port, dev_users, source_maps, prebuilt, settings: Settings) -> anyhow::Result<()>` and `pub struct Settings { pub retention: Retention, pub sync: SyncSettings }` (`crates/ferrobase/src/lib.rs`); the signal code of `build_command::Interrupt::listen` (`tokio::signal::unix`, `SignalKind::interrupt()` and `terminate()`).
  - Client: `RATE_RETRY_MS`, `afterRateRetry(then, retries)`, `handleError` (`client/src/connection.ts`); `STORAGE_RETRY_ATTEMPTS`, `TRANSIENT_KEY_CODES` (`client/src/key-subscriptions.ts`).
- Produces:

```rust
// crates/ferrobase-data
/// How a commit of the writer waits for the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// `synchronous = NORMAL`: the server. A crash of the process loses no commit; a power loss can lose the last commits.
    #[default]
    Normal,
    /// `synchronous = OFF`: for tests only, whose commit rate must not depend on the disk.
    Off,
}
/// The default ceiling of the WAL file: 256 MiB.
pub const DEFAULT_WAL_CEILING: u64 = 256 * 1024 * 1024;
pub struct Options {
    // … the fields of today, without `wait_for_disk` …
    /// How a commit waits for the disk.
    pub durability: Durability,
    /// The size of the WAL file above which the writer stops the reads that run (spec section 8.10).
    pub wal_ceiling: u64,
}
pub enum QueryError {
    // … the variants of today …
    /// The writer stopped this read to free the WAL. `code()` is `server_busy`.
    Stopped,
}
impl Database {
    /// Stops the writer in order: it ends the command that runs, removes the mark of an open database, and ends its
    /// thread. Each later command of the writer fails with "the writer thread has stopped". A drop does the same.
    pub fn close(&self) -> Result<(), WriterError>;
    /// Ends the writer thread and leaves the mark, as a kill of the process does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop_unclean_for_tests(self);
    /// Runs `work` as a read on a reader connection, as each read of the database runs.
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_for_tests<T>(&self, work: impl FnOnce(&rusqlite::Connection) -> Result<T, QueryError>) -> Result<T, QueryError>;
}
// crates/ferrobase-sync, test_support
impl TestServer {
    /// As `restart` with no restore, but the database ends with `stop_unclean_for_tests`.
    pub async fn restart_unclean(self, schema_version: &str) -> TestServer;
}
// crates/ferrobase
pub struct Settings { pub retention: Retention, pub sync: SyncSettings, pub storage: StorageSettings }
/// The settings of the writer and the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageSettings { /** `Options::wal_ceiling`; the default is `DEFAULT_WAL_CEILING`. */ pub wal_ceiling: u64 }
```

- Client: `sub`, `keys` and `agg` frames that get the error code `server_busy` go out again (below). No new export.

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on an event (a channel message, a join, a frame, a log event); vitest tests use fake timers; a check that passes because a step did not run is a failed check, so each "is stopped" test has a twin that is not stopped.

**Rules:**
- **The setting.** `open_writer_connection` leaves `journal_mode = WAL` and `wal_autocheckpoint` as they are (1,000 pages). After the open mark (below), the writer thread sets `synchronous = NORMAL` for `Durability::Normal` and `synchronous = OFF` for `Durability::Off`, and `journal_size_limit` to `wal_ceiling` (a bound value in a `PRAGMA` is not possible: the text is made from the `u64`, which is not a value of a user; say so in a comment). No checkpoint thread. No `PRAGMA wal_checkpoint` of the writer. No `fullfsync`.
- **The open mark** (spec 8.10, "How the server knows"). A new function `mark_open(conn: &mut Connection, durability: Durability) -> Result<Option<(u64, u64)>, OpenError>` runs on the writer thread, after `open_writer_connection` and before `load_columns`:
  1. `PRAGMA synchronous = FULL` (for `Durability::Off`: skip this step and step 4; the mark works in the same way).
  2. One transaction: `SELECT 1 FROM _meta WHERE key = 'open'`; when the row is there, replace the database id; then `INSERT OR REPLACE INTO _meta (key, value) VALUES ('open', 1)`; commit.
  3. The result is the old id and the new id when the id was replaced. The writer thread then logs the `warn` event `unclean_stop` with `old_id` and `new_id` (they are no values of a record).
  4. `PRAGMA synchronous = NORMAL`.
  - `replace_database_id` keeps its signature. Its body moves to `fn replace_id_in(tx: &rusqlite::Transaction<'_>) -> Result<(u64, u64), DatabaseIdError>`, which `mark_open` calls inside its transaction.
- **The orderly stop.** When `writer_loop` ends by `WriterCommand::Shutdown`, the writer runs `mark_closed(conn)`: `PRAGMA synchronous = FULL`; `DELETE FROM _meta WHERE key = 'open'`; then the connection is dropped. When the loop ends in any other way (the `break` after a transaction that stays open, a panic), the mark stays. `Database::close` sends `Shutdown` with a reply channel and waits for it; `Drop` does the same when the thread still runs. `stop_unclean_for_tests` sends a second, test-only command that ends the loop with no `mark_closed`, and joins the thread.
- **The words "durable".** The doc comments of `TxRequest::Commit`, `TxReply::Committed`, `TxHandle::request` and `Options::durability` say: a commit survives a crash of the process; a power loss can lose it (spec 8.10).
- **The WAL ceiling.**
  - `Database` and the writer share a registry of the reads that run: for each read, the `InterruptHandle` of its connection and a flag `stopped`. `with_reader` adds the entry before `BEGIN DEFERRED` and removes it, under the lock of the registry, before the connection goes back to the pool. When `work` gave an error and the flag is set, the result is `QueryError::Stopped`.
  - After each commit of a write batch, of an explicit transaction and of a raw statement, the writer reads the size of `<db>-wal` with `std::fs::metadata`. A file that is absent has the size 0. When the size is above `wal_ceiling` and above the mark of the last round, the writer runs a **stop round**: under the lock of the registry it sets `stopped` and calls `interrupt()` for each entry; it logs the `warn` event `reads_stopped` with `reads` (the count) and `wal_bytes`; it sets the mark of the last round to the size plus one quarter of `wal_ceiling`. A size at or below `wal_ceiling` sets the mark back to 0.
  - `QueryError::Stopped`: `code()` is `server_busy`; the message is `the server stopped this read; send it again`. `DbError::from(&QueryError::Stopped)` has the code `server_busy`.
  - A raw read of server code (`Database::sql`) sets its own progress handler on the reader (`raw_sql.rs`). An interrupt ends it with `OperationInterrupted`, which `raw_sql.rs` reads as its own time-out today: when the flag `stopped` of the read is set, the result is `server_busy`, not `hook_timeout`.
- **`serve`.** `Options` gets `durability: Durability::Normal` (the default) and `wal_ceiling: settings.storage.wal_ceiling`. `serve` keeps an `Arc<Database>` and waits on the first of: the end of `axum::serve`, `SIGTERM`, `SIGINT`. On a signal it logs the `info` event `stopping`, calls `database.close()`, and returns `Ok(())`. It does not wait for a connection or for a call of server code.
- **The flag** `--wal-ceiling-mb <n>` of `serve` (default 256; 0 is refused by clap with a message that names the flag).
- **The client.** In `handleError`: a `sub` and an `agg` that get `server_busy` go out again through `afterRateRetry`, as for `rate_limited`, with a count for each subscription or aggregate; the count goes back to 0 at its next answer that is not `server_busy`; at the sixth `server_busy` in a row the error goes to the app (`endSubscription`, `endAggregate`). `TRANSIENT_KEY_CODES` gets `server_busy`, with the bound of `storage` (`STORAGE_RETRY_ATTEMPTS`). The protocol number does not change in this task (Task 14 changes it; nothing is live).
- **A fact that is false is an OWNER STOP.** Step 1 proves the facts of SQLite that the rules use. When one fails, the task stops and reports; it does not choose another design. The known other design for fact 3: a WAL hook of the writer that records the number of pages and runs the same PASSIVE checkpoint at 1,000 pages (`rusqlite::Connection::wal_hook`).

- [ ] **Step 1: Prove the facts of SQLite** in `crates/ferrobase-data/tests/sqlite_facts.rs` (plain `rusqlite` connections on a temporary file, in WAL mode; no `Database`):
  - `normal_is_1_and_the_default_automatic_checkpoint_is_1000_pages`: after `PRAGMA synchronous = NORMAL`, `PRAGMA synchronous` gives 1; `PRAGMA wal_autocheckpoint` gives 1000.
  - `a_read_that_holds_its_view_keeps_the_wal_file_growing`: a second connection runs `BEGIN` and one `SELECT` (it holds its view). The first connection commits 3,000 rows of 4 KiB, one commit for each row. Assert: the size of the `-wal` file is above 8 MiB (two times the 1,000 pages at which a checkpoint would start it again). The twin in the same test: with no held read, the same commits leave a `-wal` file below 8 MiB.
  - `journal_size_limit_cuts_the_wal_file_back_when_the_wal_starts_again`: as above with the held read and `PRAGMA journal_size_limit = 1048576` on the writer; then the reader runs `ROLLBACK`; the writer commits 10 more rows. Assert: the size of the `-wal` file is at most 1 MiB. Mutation of the test (apply one time, revert): no `journal_size_limit` → the file stays above 8 MiB.
  - `an_interrupt_stops_a_statement_that_runs_and_the_connection_reads_again`: a reader on a thread runs `BEGIN`, then `WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c`. Its progress handler sends one message at its first call. The test waits for that message, calls `interrupt()` on the handle, and joins the thread. Assert: the statement ended with `ErrorCode::OperationInterrupted`; after it, `ROLLBACK` and `SELECT 1` work on the same connection.
  - `an_interrupt_with_no_statement_running_stops_no_later_statement`: `interrupt()` on an idle connection; then `SELECT 1` gives 1.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data --test sqlite_facts` — Expected: PASS (the tests prove facts of SQLite, not code of this task). A failure is a fact that is false: STOP and report (Rules).
- [ ] **Step 3: Write the failing tests of the data core.**

`crates/ferrobase-data/tests/durability.rs` (the helper `open(dir, options)` gives a `Database` with an empty schema; `events` is the collector of `tests/support/events.rs`):
  - U1 `the_writer_runs_with_normal_and_the_default_automatic_checkpoint`: with `Options::default()`, `with_writer` reads `PRAGMA synchronous` = 1, `PRAGMA wal_autocheckpoint` = 1000 and `PRAGMA journal_size_limit` = `DEFAULT_WAL_CEILING`; with `Durability::Off`, `PRAGMA synchronous` = 0. Expected failure before the change: a compile error (`Durability` does not exist). This test replaces `a_commit_waits_for_the_disk_unless_the_options_say_otherwise` of `database.rs`; delete that test.
  - U2 `a_database_that_was_closed_in_order_keeps_its_id`: open; `database_id()` gives A; `with_writer` finds the row `open` in `_meta`; drop; a plain `rusqlite` connection finds no row `open`; open again: the id is A, and the log has no event `unclean_stop`.
  - U3 `a_database_that_was_not_closed_in_order_gets_a_new_id_at_the_next_open`: open; the id is A; `stop_unclean_for_tests()`; open again inside the collector: the id is B, B differs from A, and the log has one `warn` event `unclean_stop`. Drop; open again: the id is B. Mutation: `mark_open` does not read the row → B equals A.
  - U4 `a_commit_survives_a_stop_of_the_process_that_was_not_clean`: open; one insert through `write_as(&Authority::Full, …)` into a collection of the test schema; `stop_unclean_for_tests()`; open again: `get_record` gives the row.
  - U5 `close_ends_the_writer_and_a_later_write_fails`: `close()` gives `Ok`; a later `write_as` gives `WriteError::Storage`; a plain connection finds no row `open`.
  - In `database.rs` (`#[cfg(test)]`, it needs the private function): `the_open_mark_commits_with_full_before_the_connection_changes_to_normal`: a connection with the statement trace of `rusqlite` (the dev-dependency has the feature `trace`) runs `mark_open(&mut conn, Durability::Normal)`. Assert the order of these traced statements: `PRAGMA synchronous = FULL`, the `INSERT OR REPLACE` of the mark, `COMMIT`, `PRAGMA synchronous = NORMAL`. Mutation: NORMAL is set before the transaction → the order differs.

`crates/ferrobase-data/tests/wal_ceiling.rs` (each `Database` has `durability: Durability::Off`, `wal_ceiling: 1 MiB`, and `hook_limits.db_transaction: 1 h`; `row()` is a note with a text field of 64 KiB):
  - C1 `a_read_that_holds_the_wal_above_the_ceiling_is_stopped_with_server_busy`: a thread runs `read_for_tests`: its closure runs `SELECT count(*) FROM notes_notes` (it takes its view), sends "began" on a channel, and then runs the recursive statement of Step 1 that never ends. The test waits for "began", then commits 64 rows, one commit for each (4 MiB: the first round at 1 MiB, and one more round for each 256 KiB after it). It joins the thread: the result is `Err(QueryError::Stopped)`, and `code()` is `server_busy`. The log has at least one `warn` event `reads_stopped` whose `reads` is 1. Then the test commits 10 more rows and asserts that the `-wal` file is at most 1 MiB. Mutation: no stop round → the join never ends, and the hang guard (a `recv_timeout` of 60 s on the thread's result channel) fails the test.
  - C2 (the twin of C1) `a_read_below_the_ceiling_is_not_stopped`: the same test with `wal_ceiling: DEFAULT_WAL_CEILING` and a closure whose second statement is `SELECT count(*) FROM notes_notes`, which the closure runs after a gate that the test opens after its 64 commits: the result is `Ok`, and the log has no event `reads_stopped`.
  - C3 `a_stopped_raw_read_of_server_code_is_server_busy_and_not_a_time_out`: `Options::hook_timer` is a test timer that sends one message on a channel for each call of `now()`. `Database::sql` runs on a thread with the recursive statement (a read-only statement, so it runs on a reader). The progress handler of a raw statement reads the timer at each of its steps, so messages keep coming while the statement runs: the test receives 8 messages (each `recv` has the hang guard), and then commits 64 rows. The result of `sql` is a `DbError` with the code `server_busy`. Mutation: `raw_sql.rs` reads each interrupt as its time-out → the code is `hook_timeout`.
  - C4 `stopped_has_the_code_server_busy`: `QueryError::Stopped.code()` and `DbError::from(&QueryError::Stopped).code`.
- [ ] **Step 4: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data --test durability --test wal_ceiling` — Expected: a compile error (`Durability`, `wal_ceiling`, `QueryError::Stopped`, `read_for_tests` do not exist).
- [ ] **Step 5: Implement the data core.** Replace each `wait_for_disk: false` with `durability: Durability::Off`.
- [ ] **Step 6: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data` — Expected: all pass. Apply the mutations of U3, of the trace test and of C1 one time each; see each test fail; revert.
- [ ] **Step 7: Write the failing tests of the sync server, of `serve` and of the client.**
  - `crates/ferrobase-sync/tests/reconnect.rs`: `a_client_of_a_server_that_did_not_stop_in_order_is_not_resumed_and_takes_snapshots`: a client connects, subscribes to `notes/notes`, gets its snapshot and keeps `ready.session` and the `seq`; the test drops the client and calls `restart_unclean`; a new `hello` with `resume: session` gets `ready` with `resumed: false` and another `session`; a `sub` with `since` gets a `snapshot` frame. The twin in the same test, on a second server: `restart` (clean) gives `resumed: true`, and the same `sub` gets a `delta` frame. Expected failure before the change: a compile error (`restart_unclean` does not exist).
  - `crates/ferrobase/tests/serve.rs` (Unix only): `serve_keeps_the_database_id_over_sigterm_and_changes_it_over_a_kill`: start the binary on a copy of the example and wait for the ready line; send `SIGTERM` (`nix::sys::signal::kill`); wait for the exit of the process (its status is success); read the id A and the absence of the row `open` from `<data>/db/data.sqlite` with a plain `rusqlite` connection. Start again; wait for the ready line; `SIGTERM`; wait: the id is A. Start again; wait for the ready line; kill the process (`Child::kill`, which is `SIGKILL`); wait: the row `open` is there. Start again; wait for the ready line; `SIGTERM`; wait: the id differs from A. Expected failure before the change: the first `SIGTERM` ends the process with the status of the signal, not success.
  - `crates/ferrobase/src/main.rs` (the parser's unit tests): `the_wal_ceiling_flag_sets_the_storage_setting` (`--wal-ceiling-mb 64` gives `64 * 1024 * 1024`; the default is `DEFAULT_WAL_CEILING`) and `a_wal_ceiling_of_zero_is_refused`.
  - `client/tests/connection.test.ts` (the fake socket of `client/tests/fake-socket.ts`, vitest fake timers): `a sub that the server stopped goes out again and its load ends well`: the server answers the `sub` with an `error` frame `server_busy`; no error reaches the app; after the timers run for `RATE_RETRY_MS`, a second `sub` frame is on the wire with a new id; the server answers it with a snapshot; the load resolves with the rows. `after six server_busy answers in a row the app gets the error`: five frames go out again (the waits double), and the sixth answer rejects the load with the code `server_busy`. `client/tests/aggregate.test.ts`: the same two tests for an `agg`. `client/tests/keys.test.ts`: `a keys frame that the server stopped goes out again`, with the bound of `storage`. Expected failure before the change: the first `server_busy` rejects the load.
- [ ] **Step 8: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-sync --test reconnect` and `cd client && pnpm exec vitest run tests/connection.test.ts tests/aggregate.test.ts tests/keys.test.ts` — Expected: FAIL as each test says.
- [ ] **Step 9: Implement** the sync test support, `serve`, the flag and the client.
- [ ] **Step 10: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-data -p ferrobase-sync -p ferrobase`; `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo build --release -p ferrobase`; `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit` — Expected: all pass. If a test of `crates/ferrobase/tests/readme.rs` fails for a sentence of the README about the wait for the disk, correct that sentence.
- [ ] **Step 11: fmt, clippy, commit** `data: the writer does not wait for the disk at each commit; a new database id after a stop that was not clean; a ceiling for the WAL`. The commit message body has the three mutation results of Step 6.

### Task 12A: The facts of a context for each call

Spec section 21, risk 9. The call engine of Task 12B needs three facts of the engine that no test proves today. This task proves them with `rquickjs` alone, before any code of the pool. It writes no production code.

**Files:**
- Modify: `crates/ferrobase-js/tests/quickjs_facts.rs` (five tests); `docs/plans/2026-12-06-js-runtime-3a-facts.md` (a new section 12, "The facts of a context for each call"); the spec (section 21, risk 9: one line "What the task found")

**Interfaces:**
- Consumes: `rquickjs` =0.15.0 with the feature `futures` (facts file, section 7, item 2): `AsyncRuntime`, `AsyncContext::full`, `Module::declare`, `Module::eval`, `Persistent`, `Promise`, `Function`, `AsyncRuntime::idle`, `AsyncRuntime::memory_usage`, `AsyncRuntime::run_gc`, `AsyncRuntime::set_interrupt_handler`; the helpers `fn on_one_thread<T>(work: impl Future<Output = T>) -> T` and `fn caught(ctx: &Ctx<'_>) -> (Option<String>, Option<String>, Option<String>)` of `tests/quickjs_facts.rs`. Read the built tests `a_nested_call_runs_while_the_first_call_waits` and `the_memory_limit_is_shared_by_the_contexts_of_a_runtime` in that file first: the new tests follow their form.
- Produces: no production code. The facts file gets section 12 with one row for each fact: confirmed, or false with what happens.

**Test rules:** no assertion on an upper bound of elapsed time; no poll; no sleep; each test ends by the return of `idle()` or of an evaluation; a check that passes because a step did not run is a failed check, so each test has a mutation that makes it fail (Step 3).

**Rules:**
- Each proof is a test that fails when the fact is false.
- **A fact that is false is an OWNER STOP.** The task reports which fact is false and what the engine does, and Task 12B does not start. The known fallback for fact 2 is the way of the harness of Task 1 (spawned futures, a driver task, refused primitives of a cut call) with the turn limit; then "a cut call runs no JS after the cut" becomes "a cut call makes no primitive call after the cut", and the owner decides (spec 18.1, Q9).
- The three facts: (1) an ES module loads in a second context of one runtime, with its own module state (tests 1); (2) Rust can hold the resolve function of a promise, resolve it later, and so choose which call goes on, and the JS that follows one resolve belongs to one context (tests 2 and 3); (3) a dropped context with a promise that nothing resolves runs no JS later and frees its memory (test 4). Test 5 proves a fact that the turn limit needs: an interrupt in one context leaves the other contexts of the runtime usable.

- [ ] **Step 1: Write the five tests** in `crates/ferrobase-js/tests/quickjs_facts.rs`.
  - `an_es_module_loads_in_a_second_context_with_its_own_module_state`: one `AsyncRuntime`, two `AsyncContext::full`. In each context: declare a module `m` with the text `let count = 0; export const next = () => ++count`, and an entry module that imports it and sets `globalThis.next = next`. Call `next()` two times in the first context and one time in the second. Assert the results 1, 2 and 1.
  - `rust_resolves_a_promise_that_it_holds_and_the_js_goes_on`: a native function `wait()` makes a promise, keeps its resolve function as a `Persistent`, and returns the promise. JS: `globalThis.out = 'before'; wait().then((v) => { globalThis.out = v })`. After the evaluation and `runtime.idle()`: `out` is `before`. Then Rust restores the function, calls it with `'after'`, and runs `runtime.idle()`: `out` is `after`.
  - `the_jobs_of_one_resolve_run_before_the_next_resolve`: two contexts, each with a held promise as above and a native `mark(n)` that pushes to one Rust list. Context A: `wait().then(() => { mark(1); return 0 }).then(() => mark(2))`. Context B: the same with 3 and 4. Resolve A, `idle()`: the list is `[1, 2]`. Resolve B, `idle()`: the list is `[1, 2, 3, 4]`.
  - `a_dropped_context_with_a_promise_that_nothing_resolves_runs_no_js_and_frees_its_memory`: context A holds 8 MiB in a global array and awaits a held promise whose `then` calls `mark(9)`. Record `runtime.memory_usage().malloc_size` as `held`. Drop the `Persistent` values of A and the context A; run `runtime.run_gc()` and `runtime.idle()`. Assert: the list of marks is empty; `malloc_size` is below `held` less 4 MiB; context B of the same runtime evaluates `1 + 1` to 2.
  - `an_interrupt_in_one_context_leaves_the_other_context_usable`: the interrupt handler returns true while a flag is set. The handler sets the flag at its third call. Context A runs `for (;;) {}`: it throws. The test clears the flag. Context B evaluates `1 + 1` to 2, and context A evaluates `2 + 2` to 4.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --test quickjs_facts` — Expected: the five tests pass with the nine tests that are there. A test that does not pass is a fact that is false: STOP (Rules).
- [ ] **Step 3: Prove that each test can fail.** One mutation of the test for each, applied one time by hand and reverted: (1) the two contexts get the same `next` function (declare the module one time): the third result is 3; (2) Rust resolves before the first `idle()`: `out` is `after` too early; (3) Rust resolves B together with A, before the first `idle()`: the list after the first `idle()` is not `[1, 2]`; (4) the test does not drop context A: `malloc_size` is not below the bound; (5) the test does not clear the flag: B throws. Write the five results in the commit message body.
- [ ] **Step 4: Write section 12 of the facts file** (one row for each fact, with the name of its test and "confirmed"), and the line "What the task found" under risk 9 of spec section 21.
- [ ] **Step 5: fmt, clippy, commit** `js: the facts of a context for each call`.
- [ ] **Step 6: OWNER STOP when a fact is false.** With each fact confirmed, Task 12B starts with no stop.

### Task 12B: The call engine: one runtime thread, many calls, one at a time; a runtime for each call on a shared thread

Spec sections 7.1 to 7.4 and 18.1 (rows A to A8, Q7, Q9, Q12, Q14). The built runtime thread has no call message and one runtime with one context (`enum Message` and `struct Engine` in `crates/ferrobase-js/src/runtime.rs`). This task gives it calls. On a write thread the one runtime of the thread serves each call. On a shared thread each call gets a runtime of its own (the owner's decision of 2026-12-07; facts file, section 13).

**Files:**
- Create: `crates/ferrobase-js/src/engine.rs` (the calls of a thread, their runtimes, the resume rule, the drop of a runtime), `call.rs` (the types of a call); `crates/ferrobase-js/tests/engine.rs`, `tests/engine_kept.rs` (the tests that keep a runtime aside; each case runs in a child process), `tests/support/mod.rs` (`Driver`, `TestTimer`, `Gate`, `collect_events`, `HANG_GUARD`)
- Modify: `crates/ferrobase-js/tests/quickjs_facts.rs` (the ten facts tests of the facts file, section 13.7); `crates/ferrobase-js/src/runtime.rs` (the mailbox messages, the kind of the thread, the turn clock, the stop flag, the count of kept runtimes; `struct Engine` moves to `engine.rs`), `server_module.js` (the bridge of a primitive: one native `request(text)` that returns a promise; the test-only object `__test`), `error.rs`, `lib.rs`

**Interfaces:**
- Consumes (each one read in the code):
  - `pub fn RuntimeThread::start(bundle: &Bundle, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError>` and `pub fn start_with_timer(bundle, settings, timer: Arc<dyn HookTimer>) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError>` (`runtime.rs`).
  - `pub struct RuntimeSettings { pub memory_bytes: usize, pub load_limit: Duration }`, `LOG_BUDGET_BYTES`, `THREAD_GRACE`, `pub fn abandoned_threads() -> usize`, `RuntimeThread::{eval_for_tests, panic_in_host_for_tests, ended_for_tests}` (feature `test-support`) (`runtime.rs`).
  - In `runtime.rs`, private: `enum Message { Stop, Eval, PanicInHost }`; `struct Deadlines` and `fn interrupt(deadlines: &Mutex<Deadlines>) -> bool` (it stops JS when any active deadline is past, on the real clock); `struct State` with `logged` and `spent` (the log budget, never set back); `Engine::{load, start_modules, settle}` (`settle` calls `runtime.idle()` one time); `fn set_natives`; `impl Drop for RuntimeThread` (it sends `Stop` and does not stop JS that runs); `RuntimeThread::abandon`.
  - `RawRegistration` (`table.rs`; its field `attempts` is an `Option<f64>`, so the type has no `Hash`); `LoadError` and `LoadError::code()` (`error.rs`); `Thrown::of` (`error.rs`: it reads `null` and `InternalError: out of memory` as out of memory).
  - `ferrobase_data::{HookTimer, SystemTimer, HookKind, Origin}` (`database.rs`, `session.rs`). `HookKind` is `Guard`, `Before`, `BeforeCommit`.
  - Of `rquickjs` =0.15.0, the safe API only (the workspace forbids `unsafe`): `AsyncRuntime::{new, set_memory_limit, set_max_stack_size, set_interrupt_handler, set_host_promise_rejection_tracker, idle, is_job_pending, run_gc, memory_usage}`, `AsyncContext::full`, `Persistent`, `Module::declare`, `Module::eval`.
  - The facts of Task 12A and of the facts file, section 13 (J9, J15, J16, J17; sections 13.5 and 13.6).
- Produces:

```rust
// call.rs
/// How a runtime thread gives runtimes to its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    /// One runtime for the life of the thread (until a recreation). One top-level call at a time, with its nested
    /// calls. Its memory limit is `RuntimeSettings::memory_bytes`.
    Write,
    /// A runtime for each call. At most `calls` runtimes of the thread exist at one time (calls that started, idle
    /// runtimes and runtimes that the thread kept aside); a call beyond that number waits in the thread. Each call
    /// runtime has the memory limit `call_memory_bytes`. JS of one call runs at most `turn_limit` with no wait. Up to
    /// `idle_runtimes` runtimes of calls that ended clean are kept for the next call.
    Shared { calls: usize, call_memory_bytes: usize, turn_limit: Duration, idle_runtimes: usize },
}
/// The function of a call, by its index in the registrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallTarget {
    /// A guard, a `before` hook or a `beforeCommit` hook.
    Hook { kind: HookKind, index: usize },
    /// An `after` hook.
    After { index: usize },
    /// A job function.
    Job { index: usize },
}
/// One call for a runtime thread.
#[derive(Debug)]
pub struct CallStart {
    /// The id of the call: the caller makes it; it is not used again on this thread.
    pub id: u64,
    /// On a write runtime: the call that waits on the write whose hook this is. `None` for a top-level call.
    pub parent: Option<u64>,
    pub target: CallTarget,
    /// The context object of the function, as JSON text.
    pub input: String,
    pub origin: Origin,
    /// The end of the call, on the clock of the thread's `HookTimer`.
    pub deadline: Instant,
    pub events: std::sync::mpsc::Sender<CallEvent>,
}
/// What a call sends to its caller.
#[derive(Debug, Clone, PartialEq)]
pub enum CallEvent {
    /// The thread is about to run the first JS of the call (on a shared thread: the load of its runtime).
    Started,
    /// A primitive call of the JS: the caller answers with `RuntimeThread::answer`.
    Request { request: u64, text: String },
    /// The last event of the call.
    Ended(CallEnd),
}
/// How a call ended.
#[derive(Debug, Clone, PartialEq)]
pub enum CallEnd {
    /// The JSON text of the result (`undefined` is the text `null`), and for a create or update `before` hook the
    /// record after the call.
    Done { result: String, record: Option<String> },
    /// A thrown value. `code`, `reason` and `field` are those of a `FerrobaseError`.
    Thrown { code: Option<String>, reason: Option<String>, field: Option<String>, message: String, stack: String },
    /// The call reached the memory limit of its runtime.
    OutOfMemory,
    Timeout(TimeoutOf),
    /// The promise of the call is pending, and no job and no request of the call is left.
    NeverEnds,
    /// The call ended and left work behind. The result of the call is inside.
    Floating(Box<CallEnd>),
    /// The load of the runtime of the call failed; the text is the reason (`registration_differs` for a table that differs).
    LoadFailed(String),
    /// The thread of the call ended for another cause, and the runtime of the call with it; the text is the reason.
    /// The engine gives `panic`. The pool gives `thread_ended` and `thread_abandoned` (Task 12C).
    Recreated(&'static str),
}
/// Which limit ended a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutOf { Call, Turn, Load }
/// The runtime thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadGone;
// runtime.rs
/// The most runtimes that one process keeps aside at their drop (spec 7.4).
pub const MAX_KEPT_RUNTIMES: usize = 8;
/// The runtimes that this process kept aside at their drop: a runtime with a JS value left is never dropped.
pub fn kept_runtimes() -> usize;
/// Resolves when a runtime was kept beyond `MAX_KEPT_RUNTIMES`; at once when that is so already. `serve` then makes
/// an orderly stop with a failure status (Task 14).
pub async fn kept_runtimes_full();
impl RuntimeThread {
    /// As `start_with_timer`, for a kind. `start` and `start_with_timer` stay and mean `RuntimeKind::Write`.
    /// A shared thread loads the bundle one time in a runtime that it then drops: the load gives the raw table.
    pub fn start_kind(bundle: &Bundle, settings: &RuntimeSettings, kind: RuntimeKind, timer: Arc<dyn HookTimer>) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError>;
    /// Starts a call. The events of the call come on `call.events`.
    pub fn begin(&self, call: CallStart) -> Result<(), ThreadGone>;
    /// The answer to a `CallEvent::Request`. An answer for a call that ended or was cut is dropped.
    pub fn answer(&self, call: u64, request: u64, text: String) -> Result<(), ThreadGone>;
    /// Ends a call. When it waits: no JS of it runs after this. When it runs: the interrupt handler stops its JS.
    /// The call sends `Ended(Timeout(TimeoutOf::Call))`. A cut of a call that ended does nothing.
    pub fn cut(&self, call: u64) -> Result<(), ThreadGone>;
    /// The call and the end of the turn that runs now; `None` when the thread runs no JS. For the watchdog.
    pub fn running(&self) -> Option<(u64, Instant)>;
    /// Wakes `waker` at each start of a turn of this thread. For the watchdog.
    pub fn on_turn(&self, waker: Arc<tokio::sync::Notify>);
    /// How many times the thread made its runtime again (a write thread only; a shared thread gives 0).
    pub fn recreations(&self) -> u64;
    /// The runtimes of this thread that it kept aside. On a shared thread each one holds one of `calls`.
    pub fn kept(&self) -> usize;
}
```

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on the events of a call (`Driver::next`), on a gate, or on the lines of a child process; time is a `TestTimer` that only the test moves, or a small limit with code that never ends; `HANG_GUARD` (60 s) and the watchdog of a child are failure paths only; a check that passes because a step did not run is a failed check. A case that can abort the process or that changes `kept_runtimes()` runs in a child process of the test binary (the pattern of `assert_aborts` in `tests/quickjs_facts.rs` and of `tests/native_loops.rs`): the count is one for the process, and the tests of one binary share a process.

**Rules:**
- **One engine, two kinds (spec 18.1, Q11).** `Write`: the runtime and the context of the load serve each call. `Shared`: the thread loads the bundle one time at its start, keeps the raw table of that load, and drops that runtime through the rule of the drop (below). Each call gets a new `AsyncRuntime` with `set_memory_limit(call_memory_bytes)`, `set_max_stack_size`, its own interrupt handler and its own rejection tracker, one `AsyncContext::full`, its own natives (`set_natives`), and a load of the bundle (as `Engine::start_modules` and `Engine::settle` do today), inside the call's time and under `settings.load_limit`. One runtime has one context, so each has `DOMException` (facts file, section 12, fact 1b); no runtime of the engine gets a second context. The number of registrations and a hash of the raw table of the call runtime must equal those of the first load; else the call ends `LoadFailed("registration_differs")` with the `error` event `registration_differs`. The hash is over a canonical text of each `RawRegistration` (its `Debug` text is not canonical for NaN: write the fields by hand, with `attempts` as its bit pattern). A load that throws or that runs past the load limit ends its call `LoadFailed(reason)` or `Timeout(TimeoutOf::Load)`, with the `warn` event `call_load_failed`. Each of them ends only its call (spec 7.2).
- **One call runs at a time, and the thread knows it (spec 7.1; Q9).** A primitive of `server_module.js` calls the native `request(text)`. The native makes a promise, keeps its resolve and reject functions in a map that the engine owns, under `(call, request)`, sends `CallEvent::Request`, and returns the promise. The native closure holds the id of its call and a channel to the engine, and no JS value (facts file, section 12, the drop order). The thread serves its mailbox one message at a time. For `begin`: it sends `Started`, sets the running call, runs the load (shared) and the function of the target with its input, runs the turn (next rule), and clears the running call. For `answer`: when the call lives, it sets the running call, resolves that promise in the runtime of the call, runs the turn, and clears the running call. After each turn it reads the state of the call's promise (the rule after next). No future of a call is spawned into a runtime, and no call polls a runtime.
- **A turn runs the queue to its end (facts file, section 13.1, J9).** `idle()` returns at the first job that throws and leaves the later jobs. So the thread calls `idle()` of the runtime of the call again until it returns `Ok`, or until the interrupt of the turn fired. The first job error is kept: when the queue is empty, a call whose promise is still pending ends `Thrown` with that value (a throw in a `queueMicrotask` callback is an error of the call).
- **The state of a call after each turn.** Settled, and no request of it is open: `Ended(Done)` or `Ended(Thrown)`. Settled with a request open: `Ended(Floating(…))`, and the `warn` event `floating_promise`. Pending with no request open: `Ended(NeverEnds)`. Pending with a request open: the call waits.
- **After the end of a call or a cut:** the open requests of the call are removed from the map and dropped, so no JS of it runs again. `Shared`: the runtime of the call is dropped through the rule of the drop; when the call ended `Done` with no request open and no job pending, and `idle_runtimes` permits, the runtime with its context goes to the idle list, and the next call takes it with no load (Q7). `Write`: after `Timeout`, `OutOfMemory`, `NeverEnds`, `Floating` and a panic in a native, the thread makes its runtime again with a new load (spec 7.4), counts it, and logs `runtime_recreated` with `kind = "write"`, the reason and `calls`; the old runtime goes through the rule of the drop.
- **The drop of a runtime (spec 7.4; facts file, section 13.6).** One function drops each runtime of the engine: the runtime of a call, the runtime of a recreation, the first load of a shared thread, and each runtime at `Stop`. Its steps, in this order: (1) remove the entries of the runtime from the map of resolve and reject functions and drop them; drop each other `Persistent` of the runtime (the promise of the call, the two module promises, the function table handle); (2) drop the `AsyncContext`; (3) when `is_job_pending()` is false: `run_gc()`, then read `memory_usage().obj_count`; (4) the count is 0, or a job is pending: drop the `AsyncRuntime` (a runtime drops with its jobs and runs none: J15); (5) the count is above 0 and no job is pending: do **not** drop it. `std::mem::forget` the runtime, add 1 to `kept_runtimes()` and to the thread's `kept()`, and log the `error` event `runtime_kept` with `kind`, `obj_count` and `kept`. When `kept_runtimes()` is then above `MAX_KEPT_RUNTIMES`: log the `error` event `kept_runtimes_full` one time and wake `kept_runtimes_full()`. The engine never drops a kept runtime, also at the end of the process. On a shared thread a kept runtime holds one of `calls` for the life of the thread.
- **The places of a shared thread (spec 7.4, 7.5; row A3).** At most `calls` runtimes of the thread exist at one time: the calls that sent `Started`, the idle runtimes, and the kept runtimes. A `begin` beyond that number sends no `Started`: the call waits in the thread, in arrival order, until a runtime of the thread is dropped; an idle runtime is dropped for it when no other is free. A `cut` of a call that waits there ends it `Timeout(TimeoutOf::Call)` with no `Started`. The pool gives places first (Task 12C), so in the product this wait is a second guard.
- **The interrupt handler reads one end (Q14).** Each runtime has its own handler. `Write`: the earliest deadline of the running call and of its parents. `Shared`: the handler of a call runtime reads the end of the turn of its call: the earlier of the call's deadline and the start of the turn plus `turn_limit`. It reads the time from the thread's `HookTimer` (today `interrupt` reads the real clock). When it fires, it sets the engine's flag "the interrupt fired" for the turn; the engine reads that flag and never the kind of the thrown value (server code can throw an `InternalError` that it cannot catch: J8). The call ends `Timeout(Turn)` when the turn limit ended first, else `Timeout(Call)`, and for a load `Timeout(Load)`. A stop flag (set by `Drop`) makes each handler fire too, and so does a `cut` of the call that runs (a flag that `cut` sets from the caller's thread; the mailbox message of the cut comes after the turn). So the caller's side, which reads the real clock, can always end a call, also when the thread's timer is a test timer that did not move.
- **Memory on a shared thread (Q12; facts file, section 13.5).** An out-of-memory error in a call, at a load or at a turn: that call ends `OutOfMemory`, and its runtime is dropped. No other call is touched, nothing is recreated, and there is no `runtime_recreated` event. The engine reads the thrown value with `Thrown::of`: `InternalError: out of memory` and `null` are out of memory. Server code cannot catch the first form; a call that throws `null` itself ends `OutOfMemory` too (the engine cannot tell the two).
- **A panic in a native.** `Write`: as a recreation. `Shared` (row A7): the Rust state of the thread is not trusted. Each call that sent `Started` ends `Recreated("panic")` when the thread can still send; then the thread ends (the rule "A thread that ended"), and the pool starts the slot again (Task 12C). The runtimes of the thread are not dropped on this path: the thread forgets them (a drop after a panic can abort).
- **The log budget is for each top-level call (Q16; the ledger's note).** `State::logged` and `State::spent` move into the state of a call and start at 0. A nested call uses the budget of its top-level call. The load at the start of a thread keeps its own budget.
- **The stop before the join (the ledger's note).** `Drop` sets the stop flag before it sends `Stop`, so that a call that runs is stopped before the join. At `Stop` the thread ends each call that has started (their senders drop), and drops each runtime through the rule of the drop. Today `Drop` does not stop JS that runs.
- **A thread that ended (the ledger's note).** A thread that ended on a panic drops each `events` sender. The caller reads the disconnect of its receiver as "the thread ended"; `begin`, `answer` and `cut` give `ThreadGone`. The pool starts the slot again (Task 12).
- **A native loop; the engine patch is on hold (D17).** A native loop of the engine does not poll the interrupt handler, so the stop flag and the turn limit do not end it. `running()` then shows a turn whose end is past; the watchdog of Task 12C acts on it, and `Drop` abandons the thread after `THREAD_GRACE` as today. On a shared thread each call runtime lives on that thread: the thread is the only one that can touch them, so all of them are lost with it. The events of each call of the thread disconnect at the drop of the `RuntimeThread`; the pool answers the call that ran with `Abandoned` and each other started call with `Recreated("thread_abandoned")` (Task 12C). The abandoned thread holds its runtimes until the process ends.
- `server_module.js` in this task: the bridge, and the test-only object `__test` (feature `test-support`): `__test.wait(name)` is a request that the test answers; `__test.mark(name)` is a request whose answer the JS does not await; `__test.block(name)` sends the event `Request { text: "block:<name>" }` and then blocks the thread on a `std::sync::mpsc` channel until the test opens the gate `name`; `__test.loads()` is the number of loads of the thread; `__test.flag(name)` is a boolean that the test sets and clears (`TestFlags` of `tests/support/mod.rs`); `__test.panic()` panics in the native; `__test.leak()` saves a `Persistent` of a new JS object in a cell of the thread that the rule of the drop does not clear (it makes the leftover of spec 7.4). The functions of `__test` work at a load too.
- **The context object of a call.** `server_module.js` parses `input` and adds `db`: for a guard the reader view, for a `before` and a `beforeCommit` hook the view of the transaction, for an `after` hook and a job the global `db`. In this task each `db` call still throws `unavailable_here` (Task 13 fills them). For `CallTarget::Job` the input is `{ payload, job: { id, name, attempt } }`, so the function gets `{ payload, job: { id, name, attempt }, db }`: the declared `JobContext` of `client/src/server.d.ts`.

- [ ] **Step 0: Add the facts tests of the facts file, section 13.7,** to `crates/ferrobase-js/tests/quickjs_facts.rs`, with `rquickjs` alone and the helpers that the file has (`Held`, `set_wait`, `Marks`, `set_mark`, `on_one_thread`, `collected`, `set_server_natives`, `load_server_module`). These facts are true today, so each test must pass at once; for each one apply the mutation of the list one time, see the failure, and revert:
  - `a_new_context_polls_the_interrupt_handler_at_its_first_entry`: a handler that returns true; `ctx.eval::<(), _>("mark(1)")` in a new context is an error and the marks are empty. Mutation: the handler returns false → the marks are `[1]`.
  - `no_js_catches_the_interrupt`: seven sources, each in a new runtime whose context ran `0` first (a new context polls at its first entry): `try { for (;;) {} } catch (e) { mark(1) } finally { mark(2) }; mark(3)`; a promise `then` that loops, with `catch` and `finally` handlers that mark; an async function that loops after `await null` inside `try`/`catch`/`finally`; an async function that loops before its first `await`; an outer async function that awaits the looping one inside `try`/`catch`; a generator whose `finally` marks, in a `for…of`; a `queueMicrotask` callback that loops inside `try`/`catch`/`finally`. The handler is on during the evaluation or during the first `idle()`; after it, the handler is off and `idle()` runs until `Ok`. No mark; the promise `p`, where the source sets one, is pending. Mutation: each loop is `for (let i = 0; i < 1000; i++) {}` → the `finally` blocks mark.
  - `server_code_can_throw_an_error_that_it_cannot_catch`: `try { throw new InternalError('mine') } catch (e) { mark(1) } finally { mark(2) }; mark(3)`: the evaluation fails and the marks are empty. Mutation: `new Error` → the marks are `[1, 2, 3]`.
  - `idle_returns_at_a_job_that_throws_and_leaves_the_next_jobs`: `queueMicrotask(() => { throw new Error('x') }); Promise.resolve().then(() => mark(1))`; the first `idle()` is an error, `is_job_pending()` is true and the marks are empty; a loop of `idle()` until `Ok` gives the marks `[1]`. Mutation: no throw → the first `idle()` is `Ok`.
  - `a_job_error_keeps_the_context_of_its_call_in_the_runtime`: two contexts; the second holds 8 MiB and has a microtask that throws; `idle()`; drop the second; `collected()`: `obj_count` is above its value before the second context. Mutation: no throw → the two counts are equal.
  - `a_runtime_drops_with_jobs_in_its_queue_and_runs_none`: one runtime; a handler that is on; the source `Promise.resolve().then(() => mark(1)); (async () => { for (;;) await null })(); async function f() { for (;;) { await null; f(); f() } }; f(); for (;;) {}` fails; `is_job_pending()` is true; the test drops the context, reads `collected().obj_count` (above 0), and drops the runtime: the test goes on, and the marks are empty. Mutation: the source has no last loop and the test runs one `idle()` with the handler off before the drop → the marks have `1`.
  - `a_clean_call_leaves_no_object_after_the_drop_of_its_context`: an empty runtime has `obj_count` 0; a runtime whose context made a `FinalizationRegistry`, a `WeakRef`, cyclic garbage and an async function that awaits a held promise, after `idle()`, the drop of the resolve function and of the context, and `collected()`: 0. Mutation: the resolve function is not dropped → the count is above 0 (the mutation forgets the runtime, so that it does not abort).
  - `a_leftover_resolve_function_is_seen_in_obj_count_and_a_kept_runtime_does_not_abort`: the same call with the resolve function held: the count is above 0; the test forgets the cell and the runtime and ends. Mutation: the resolve function is dropped first → the count is 0 and the assertion fails.
  - `the_memory_limit_of_one_runtime_does_not_touch_another_runtime_of_the_thread`: two runtimes with a limit of 16 MiB; B holds 8 MiB; A fills its heap inside a `try`/`catch`: the evaluation fails, the thrown value is out of memory by the reader of `the_memory_limit_is_shared_by_the_contexts_of_a_runtime`, and `malloc_size` of A is at most the limit; `malloc_size` of B did not change; B allocates 4 MiB. Mutation: A has no limit and a loop that ends at 12 MiB → the evaluation succeeds.
  - `the_first_context_of_each_runtime_has_dom_exception_and_loads_the_server_module`: two runtimes on one thread, one `AsyncContext::full` each: `typeof DOMException` is `function` in each, and `load_server_module` succeeds in each with its own table. Mutation: the second context is made in the first runtime → its load fails.

  Run on Linux: `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --test quickjs_facts`, and on macOS: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --test quickjs_facts`. Expected: all pass on the two systems. Write the form of the out-of-memory value that each system gave into the commit message body. Commit `test: the facts of the job queue and of a runtime for each call`.
- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/engine.rs`. `Driver` (in `tests/support/mod.rs`) owns the `events` receiver of each call and one list of all events in the order in which it read them: `driver.next(call)` gives the next event of a call with `recv_timeout(HANG_GUARD)`; a time-out there is a panic that names the call. `TestTimer` implements `HookTimer` with a time that only `advance` moves (the form of `crates/ferrobase-data/tests/support/timer.rs`). `far()` is one hour ahead of the timer. `shared()` is `RuntimeKind::Shared { calls: 8, call_memory_bytes: 16 MiB, turn_limit: 1 h, idle_runtimes: 0 }`; a test names the fields that it changes.
  - N1 `a_write_runtime_keeps_module_state_and_a_shared_thread_gives_each_call_a_new_runtime`: the bundle has `let count = 0` and a job that returns `++count`. `Write`: two calls give 1 and 2. `Shared`: two calls give 1 and 1, and `__test.loads()` read by a third call is 4 (the start and three calls).
  - N2 `two_calls_on_a_shared_thread_take_turns_at_a_wait`: call A does `await __test.wait('a')`; the test sees A's `Started` and then A's `Request`; it begins B, which returns `'b'`; the test sees B's `Ended(Done)` before it answers A; then it answers A and sees A's `Ended(Done)`.
  - N3 `a_cut_call_runs_no_js_and_makes_no_request_after_the_cut`: A does `await __test.wait('a'); __test.mark('late')`. The test sees the request, calls `cut(A)`, sees `Ended(Timeout(Call))`, and then calls `answer(A, request, …)`. It begins B, which returns, and sees B end. Then `driver.next(A)` is a disconnect: A sent no `Request` for `late`. Mutation: `answer` does not check that the call lives → the event `Request` with the text of `late` comes, or the answer finds no runtime and the thread ends (B's events disconnect).
  - N4 `work_left_behind_ends_the_call_as_floating_and_is_never_served`: the job calls `__test.wait('x')` with no `await` and returns `'done'`: `Ended(Floating(Done { result: "\"done\"", .. }))`; one `warn` event `floating_promise`. `Shared`: `recreations()` is 0. `Write`: `recreations()` is 1. A later `answer` for `x` gives no event (the next event of a new call B is B's own `Started`).
  - N5 `a_loop_ends_at_the_turn_limit_and_fails_only_its_call`: `Shared { turn_limit: 30 ms }` with the real clock; A waits at `__test.wait`; B runs `for (;;) {}` with a deadline one hour ahead: `Ended(Timeout(Turn))` for B. The test answers A; A then runs `for (let i = 0; i < 1e6; i++) {}` and returns: `Ended(Done)` (the interrupt of B's turn does not stop A). `recreations()` is 0. Mutation: the handler reads no turn end → B never ends, and the hang guard fails the test.
  - N5b `a_job_that_a_stopped_call_left_never_runs` (the reason for a runtime for each call): `Shared { turn_limit: 30 ms }` with the real clock. A runs `Promise.resolve().then(() => __test.mark('late')); (async () => { for (;;) await null })(); for (;;) {}`: `Ended(Timeout(Turn))`. B, with a deadline one hour ahead, runs `await null; await null; return 'b'`: `Ended(Done)` with `"b"` (B's turn did not run A's async loop: else B ends `Timeout(Turn)`). `driver.next(A)` is a disconnect: no `Request` for `late`. `kept()` is 0. Mutation: the shared thread makes one runtime and gives each call a context of it → B ends `LoadFailed` (no `DOMException`), or, with a context of `custom::<All>`, the `late` request comes and B ends `Timeout(Turn)`.
  - N6 `a_deadline_that_passes_while_another_call_runs_does_not_stop_that_call`: a `TestTimer`; A has a deadline 1 s ahead and waits at `__test.wait`; B has a deadline 1 h ahead, a turn limit of 1 h, and runs `__test.block('g'); for (let i = 0; i < 1e6; i++) {}; return 'ran'`. The test sees B's event `block:g`, advances the timer by 2 s, and opens the gate. B ends `Done` with `ran`. Mutation: one list of deadlines for all runtimes of the thread (the rule of today) → B ends `Timeout`.
  - N7 `the_memory_limit_ends_only_its_call` (run on Linux and on macOS; the two forms of the thrown value): `Shared { call_memory_bytes: 16 MiB }`. A sets `globalThis.held = 'a'.repeat(8 << 20)` and waits at `__test.wait('a')`. B runs `try { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) } catch (e) { return 'caught' }`: B ends `OutOfMemory` (not `Done`). C runs `throw null`: `OutOfMemory`. The test answers A; A runs `return held.length + 'b'.repeat(4 << 20).length` and ends `Done` with `12582912`. `recreations()` is 0; the capture has no `runtime_recreated` event; `kept()` is 0. Mutation: the limit is set on no call runtime → B never ends (hang guard). Second mutation: an out-of-memory error ends each started call (the rule of the first plan) → A ends `Recreated`.
  - N8 `a_call_that_can_never_end_fails_at_once_while_another_call_waits`: A waits at `__test.wait`; B does `await new Promise(() => {})` with a deadline 1 h ahead: B ends `NeverEnds`; A still waits (the test then answers A and sees `Done`).
  - N9 `the_log_budget_is_for_each_call`: on a `Write` runtime, call A logs 17 times a text of 64 KiB: one `warn` event `log_budget_spent`. Call B logs one line: the capture has B's line. Mutation: the budget is not set back → B's line is absent.
  - N10 `a_load_of_a_call_runtime_that_throws_fails_only_its_call`: the bundle's top level has `if (__test.loads() === 3) throw new Error('third load')`. The start is load 1. Call A (load 2) ends `Done`; call B (load 3) ends `LoadFailed`, with the `warn` event `call_load_failed`; call C (load 4) ends `Done`; `recreations()` is 0 and `kept()` is 0.
  - N11 `a_call_runtime_whose_table_differs_fails_its_call`: the bundle has `jobs.define('j' + __test.loads(), () => {})`. A call ends `LoadFailed("registration_differs")`, with the `error` event `registration_differs`.
  - N12 `an_idle_runtime_is_used_again_only_after_a_clean_end` (Q7): `idle_runtimes: 1`; the job returns `++count`. Call 1 gives 1; call 2 gives 2 (the same runtime); call 3 is cut while it waits; call 4 gives 1 (a new runtime). `__test.loads()` read by call 4 is 3 (the start, call 1, call 4): call 2 and call 3 took the idle runtime with no load.
  - N13 `a_nested_call_on_a_write_runtime_runs_while_its_parent_waits`: a `before` hook A does `await __test.wait('w')`; the test begins B with `parent: Some(A)`; B ends; the test answers A; A ends `Done`. Then the same with a cut of B while A waits: A ends `Done` after its answer (the lost wake-up of facts section 7, item 9, cannot occur).
  - N14 `a_drop_stops_a_running_call_before_the_join`: a call runs `for (;;) {}` with a deadline and a turn limit of 1 h. The test takes `ended_for_tests()`, drops the `RuntimeThread`, and waits on the receiver: it disconnects. `abandoned_threads()` is the value of before the test. Mutation: no stop flag → the thread loops, the drop abandons it after the grace, and the receiver never disconnects (hang guard).
  - N15 `a_thread_that_ended_on_a_panic_disconnects_each_call`: `Shared`; A waits; B runs `__test.panic()`: `driver.next(A)` is `Ended(Recreated("panic"))` and then a disconnect; `begin` gives `ThreadGone`. The same on `Write` with `panic_in_host_for_tests()` while a call waits: its next event is `Ended(Recreated("panic"))` or a disconnect.
  - N16 `a_call_above_the_places_of_its_thread_waits`: `Shared { calls: 2 }`. A and B wait at `__test.wait` (the test saw each `Request`). The test begins C, which returns `'c'`, and then answers A. In the list of the driver, `Ended` of A comes before `Started` of C, and C ends `Done`. Then, with A ended and B waiting: D begins and gets `Started` (the test reads it before it answers B). The twin for the cut: with two calls waiting, E begins and the test cuts E: `Ended(Timeout(Call))` with no `Started`. Mutation: no count → `Started` of C comes before `Ended` of A.
  - N18 `a_job_that_throws_does_not_end_the_turn`: on `Write` and on `Shared`: the job runs `queueMicrotask(() => { throw new Error('micro') }); await null; __test.mark('second'); await __test.wait('w')`. The test sees the `Request` of `second` and the `Request` of `w`, answers `w`, and sees `Ended(Thrown { message, .. })` whose message has `micro`. On `Write`, a next call B returns `'b'`: `Ended(Done)`, and no event of A comes after B's `Started`. Mutation: one `idle()` for each turn → the `Request` of `second` does not come in A's first turn (on `Write` it comes inside B's turn).
  - N19 `a_native_loop_on_a_shared_thread_loses_each_runtime_of_the_thread` (a child process, as `tests/native_loops.rs`; the row is the first of that file's table whose class is `abandoned`, and the test asserts that the table has one): `Shared { turn_limit: 30 ms }` with the real clock. A waits at `__test.wait`. B runs the native loop. The child waits on the `Notify` of `on_turn` until `running()` names B (an event wait, not a poll), and drops the `RuntimeThread`. It prints one line for each fact: `running()` named B; `abandoned_threads()` went up by 1; `driver.next(A)` is a disconnect with no `Ended`; `driver.next(B)` is a disconnect. The parent asserts the four lines and that the child ended with status 0. This is the engine's part; the answers `Abandoned` and `Recreated("thread_abandoned")` are test H10 of Task 12C.

  `crates/ferrobase-js/tests/engine_kept.rs` (each case in a child process: `std::env::current_exe()` with the variable `FERROBASE_ENGINE_KEPT_CASE`; the child prints one line for each fact, and the parent asserts the lines and the way the child ended):
  - K1 `a_call_that_leaves_a_value_keeps_its_runtime_and_the_process_goes_on`: `Shared { calls: 2 }`. Call A runs `__test.leak(); return 'a'`: `Ended(Done)`. The child prints: `kept_runtimes()` is 1; `kept()` is 1; the capture has one `error` event `runtime_kept` with `kind = "shared"` and an `obj_count` above 0; a call B ends `Done`; then, with a call C waiting at `__test.wait`, a call D gets no `Started` until C ends (the kept runtime holds one of the 2 places; the order comes from the list of the driver). The parent asserts the lines and status 0. Mutation: the guard does not read `obj_count` → the child ends by `SIGABRT`, and its standard error names `list_empty(&rt->gc_obj_list)`.
  - K2 `a_recreation_of_a_write_runtime_keeps_a_runtime_that_has_a_value_left`: `Write`. A hook runs `__test.leak(); for (;;) {}` with a deadline 30 ms ahead: `Ended(Timeout(Call))`; `recreations()` is 1; `kept_runtimes()` is 1; a next call ends `Done`; the event `runtime_kept` has `kind = "write"`. Status 0.
  - K3 `a_stopped_call_with_jobs_left_drops_its_runtime`: `Shared { turn_limit: 30 ms }`. The call A of N5b: after it, `kept_runtimes()` is 0 (the queue had jobs, so the engine dropped the runtime with no read of the count), and a next call ends `Done`. Status 0. This holds that a stopped call of the engine leaves no `Persistent`: a leftover there aborts the child.
  - K4 `beyond_the_bound_the_engine_wakes_kept_runtimes_full_and_keeps_the_runtime`: `Shared { calls: 16 }`. Nine calls run `__test.leak()` one after the other. Before the first, a task of the child awaits `kept_runtimes_full()`; the child prints `full` when it resolves. After the eighth call the child prints that the task is not ready (it reads a flag that the task sets). After the ninth: `kept_runtimes()` is 9, the capture has one `error` event `kept_runtimes_full`, and the child printed `full`. A future of `kept_runtimes_full()` that is made after that resolves at once. Status 0 (no abort; the engine stops nothing by itself).
  - K5 `the_drop_of_a_thread_keeps_a_runtime_with_a_value_left`: `Write`; a call runs `__test.leak()` and ends; the child drops the `RuntimeThread` and waits on `ended_for_tests()`: `kept_runtimes()` is 1. Status 0. Mutation: `Stop` drops the runtime with no guard → `SIGABRT`.
- [ ] **Step 2: Run:** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support --test engine --test engine_kept` — Expected: a compile error (`CallStart` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support` (Linux), and on macOS `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test engine --test engine_kept --test quickjs_facts` — Expected: all pass on the two systems, also `tests/load.rs`, `tests/native_loops.rs` and the examples on Linux. N7 and K1 to K5 run on the two systems: the form of the out-of-memory value can differ by system. Apply the mutations of N3, N5, N5b, N6, N7 (the two), N9, N14, N16, N18, K1 and K5 one time each; see each test fail; revert. Write the results in the commit message body.
- [ ] **Step 5: fmt, clippy, commit** `js: the call engine of a runtime thread, with a runtime for each call on a shared thread`.

### Task 12: The write runtimes: leases, the queue, limits and recreation

Spec sections 7.1, 7.4, 7.5 (client sessions), 8.3 and 9.1. Only write sessions run on a write runtime. The shared threads come in Task 12C.

**Files:**
- Create: `crates/ferrobase-js/src/pool.rs`, `lease.rs`, `queue.rs`; `crates/ferrobase-js/tests/pool.rs`, `tests/limits.rs`
- Modify: `crates/ferrobase-js/src/lib.rs`; `tests/support/mod.rs` (`MemoryTx`: a `TxServer` over a `BTreeMap` of rows, which records each request)

**Interfaces:**
- Consumes (each one read in the code, or produced by Task 12B):
  - `RuntimeThread::{start_kind, begin, answer, cut, recreations}`, `CallStart`, `CallEvent`, `CallEnd`, `CallTarget`, `RuntimeKind`, `ThreadGone` (Task 12B); `Registrations::check(raw: Vec<RawRegistration>, schema: &Schema) -> Result<Registrations, LoadError>`, `Registrations { all, hooks: HookTable, jobs }`, `Bundle`, `LoadError::RegistrationDiffers`, `RuntimeSettings` (Task 11).
  - Of `crates/ferrobase-data/src/session.rs` (Task 7): `trait HookSession: Send { fn table(&self) -> &HookTable; fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError>; }`; `trait TxServer { fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply; }`; `trait ServerCode: Send + Sync { fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy>; fn guard(&self, session: &mut dyn HookSession, user: &User, ops: &[Op], old: &[Option<Row>]) -> Result<(), WriteError>; }`; `HookCall { kind, index, collection, operation, input, origin }`; `HookInput`; `HookReply { Done, Record(Row) }`; `HookError { Rejected { reason, message, field }, Denied, Failed(String), OutOfMemory, Timeout }`; `HookLimits`; `Limit::{Guard, GuardBatch}`; `Busy`; `TxRequest`; `TxReply`.
  - `Database::get_record(&Authority, &CollectionName, &RowId) -> Result<Option<Row>, QueryError>`, `Database::find_records(&Authority, &CollectionName, Option<&Expr>, &[OrderTerm], Option<usize>) -> Result<Vec<Row>, QueryError>` (Task 6). `Database::stored_rows(&User, &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError>` takes the user (the owner-fixes round): the caller of `guard` uses it for `old`.
  - `ferrobase_data::{HookTimer, SystemTimer}`.
- Produces:

```rust
#[derive(Debug, Clone)]
pub struct PoolSettings {
    pub write_runtimes: usize,         // CPU cores less `shared_threads`, at least 2
    pub shared_threads: usize,         // a quarter of the CPU cores, at least 1
    pub runtime: RuntimeSettings,      // a write runtime: 128 MiB; the load limit of each runtime, also of a call runtime: 5 s
    pub shared_call_memory_bytes: usize,   // the runtime of one call on a shared thread: 16 MiB
    pub shared_thread_memory_bytes: usize, // the total of the call runtimes of one shared thread: 2 GiB
    pub turn_limit: Duration,          // 1 s
    pub idle_runtimes: usize,          // 0
    pub call_limit: Duration,          // 10 s: after hook, job step
    pub queue_limit: usize,            // 1,000 waiting client sessions
    pub queue_wait: Duration,          // 5 s
    pub server_sessions: usize,        // half of `write_runtimes`, at least 1
    pub after_backlog: usize,          // 10,000
    pub after_calls: usize,            // half of the places (`shared_threads * places_of_a_thread() / 2`), at least 1
    pub guard_limits: HookLimits,      // `guard` for one op, `transaction` for the guards of one batch
}
impl Default for PoolSettings
impl PoolSettings {
    /// The calls at one time on one shared thread: `shared_thread_memory_bytes / shared_call_memory_bytes`
    /// (128 with the defaults). 0 when the total is below the memory of one call: `Pool::start` refuses that.
    pub fn places_of_a_thread(&self) -> usize;
}
#[derive(Debug, thiserror::Error)] pub enum PoolError { Load(#[from] LoadError), Spawn(std::io::Error), /** Settings that cannot work; the text names them. */ Settings(String) }
pub struct Pool { /* … */ }
impl Pool {
    /// Loads `bundle` into the write runtimes (Task 12C adds the shared threads) and checks the table against
    /// `schema`. Each load must give the same table. `PoolError::Settings` when `shared_threads` is above 0 and
    /// `places_of_a_thread()` is 0.
    pub fn start(bundle: Bundle, schema: Arc<Schema>, settings: PoolSettings) -> Result<Arc<Pool>, PoolError>;
    /// As `start`, with the clock of the deadlines and of the turns.
    pub fn start_with_timer(bundle: Bundle, schema: Arc<Schema>, settings: PoolSettings, timer: Arc<dyn HookTimer>) -> Result<Arc<Pool>, PoolError>;
    /// Gives the pool the database that its primitives use outside a transaction, and that `guard` reads.
    pub fn attach(&self, database: Arc<Database>);
    pub fn registrations(&self) -> Arc<Registrations>;
    /// Takes a write runtime for the session of a client batch. It waits at most `queue_wait`; `Busy` beyond the
    /// queue limit or the wait.
    pub fn lease(self: &Arc<Self>) -> Result<Lease, Busy>;
    pub fn counts(&self) -> PoolCounts;
    /// Blocks until `done` is true for the counts. It waits on the condition variable of the pool. For tests.
    pub fn wait_for_counts(&self, done: impl Fn(&PoolCounts) -> bool);
    /// Makes the thread of the write runtime `slot` end by a panic in a native function.
    #[cfg(feature = "test-support")]
    pub fn panic_runtime_for_tests(&self, slot: usize);
}
/// The state of the pool, for tests and for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolCounts {
    pub free_write: usize,              // write runtimes that no session holds
    pub waiting_sessions: usize,        // client sessions in the queue
    pub server_sessions: usize,         // write runtimes that server sessions hold (Task 12D)
    pub waiting_server_sessions: usize, // (Task 12D)
    pub shared_calls: usize,            // calls that hold a place (Task 12C)
    pub waiting_calls: usize,           // calls that wait for a place (Task 12C)
    pub after_running: usize,           // (plan 2, Task 1)
    pub after_queued: usize,            // (plan 2, Task 1)
    pub write_recreations: u64,
    pub shared_recreations: u64,        // shared threads that were started again (Task 12C)
    pub abandoned: usize,               // threads that this pool abandoned (Task 12C)
}
impl ServerCode for Pool
/// One write runtime, held for one transaction. Dropping it frees the runtime.
pub struct Lease { /* … */ }
impl HookSession for Lease
```

`Class` is produced by Task 12C. `Lease::nested`, `PoolSettings::size`, `PoolSettings::write_share`, `PoolSettings::shared_runtimes`, `PoolSettings::shared_calls`, `PoolSettings::shared_memory_bytes` and `PoolSettings::idle_contexts` do not exist. The process-wide count of the runtimes that were kept aside is `kept_runtimes()` of Task 12B, not a field of `PoolCounts`. The fields of `PoolCounts` that a later task fills are 0 until then.

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on `wait_for_counts`, on a gate, or on the result of a call; a time limit is a small setting with code that never ends, or a `TestTimer`; `HANG_GUARD` is a failure path only; a check that passes because a step did not run is a failed check.

**Rules:**
- **Only sessions run on a write runtime.** `Pool::start` starts `write_runtimes` threads with `RuntimeThread::start_kind(…, RuntimeKind::Write, timer)`; a load failure or a refused table fails the start. Two runtimes with different raw tables: `LoadError::RegistrationDiffers`.
- `Lease::call` (spec 8.3): `begin` a `CallStart` with `target: CallTarget::Hook { kind, index }`, the input as JSON text, the origin, the deadline, and `parent` set for a nested call (the lease keeps the id of the hook call that waits on the write). Loop on the events of the call with `recv_timeout(deadline − now)`: `Request` → parse the text into a `TxRequest` → `tx.serve(request, self)` → `answer` with the reply as text (in this task the only requests are those of `__test`; Task 13 gives the parser, `hook_request`); `Ended` ends the loop; a time-out of the wait ends it with `HookError::Timeout`, and the lease calls `cut`. The loop does not wait for the JS to stop. **The clock of the deadline.** `HookSession::call` gets its deadline on the real clock (the writer gives `Deadline::real`: Task 8). `CallStart::deadline` is on the clock of the thread's `HookTimer`. So the lease gives `timer.now() + (deadline − Instant::now())`; with the system timer the two are the same instant.
- **The map from `CallEnd` to the result of `call`:** `Done` → `HookReply::Record` for a create or update `before` hook (the record after the call), else `HookReply::Done`; `Thrown` with the code `rejected` → `HookError::Rejected`; with the code `rule_denied` → `HookError::Denied`; each other `Thrown` → `HookError::Failed` with the message and the stack; `OutOfMemory` → `HookError::OutOfMemory`; `Timeout(_)` → `HookError::Timeout`; `NeverEnds` → `Failed("the call awaits a promise that nothing resolves")`; `Floating(inner)` → the result of `inner`; `LoadFailed`, `Recreated` and a disconnect of the events → `Failed`. A `before` hook whose `result` is not `null` is `Failed("a before hook must change record in place and return nothing")`. A guard that returns a value, or throws something other than `reject(…)`, is `Failed`: a guard fails closed.
- **The end of a call and the recreation (spec 7.3, 7.4)** are the engine's (Task 12B): a write runtime makes its runtime again after a time-out, an out-of-memory error, a call that could never end, work left behind and a panic in a native. The pool reads `RuntimeThread::recreations()` into `PoolCounts::write_recreations` when a lease ends.
- **A slot whose thread ended (the ledger's note).** When a lease finds `ThreadGone` or a disconnect, the pool marks the slot dead. The next lease of that slot starts a new thread first. A start that fails leaves the slot dead; the next lease tries again. With no live write runtime: `Busy`. A recreation of the engine that fails to load ends the thread, so it takes the same path.
- **The queue (spec 7.5).** One queue for the write runtimes, in arrival order. At most `queue_limit` client sessions wait; a session waits at most `queue_wait`; beyond either: `Busy`, at once for the queue limit. The wait is a `Condvar::wait_timeout` on the queue's state: an event with a limit, not a poll. `queue_wait` is wall time: it counts the time that the sessions before it hold their runtimes while they wait for the writer and for the disk (spec 7.5, 8.10). There are no classes on this queue and no `write_share`.
- **The drop of the pool (the ledger's note).** `Pool` drops each `RuntimeThread`; the stop flag of Task 12B ends a call that runs before the join. A lease that still exists holds its runtime until its own drop.
- `ServerCode::session(ops)`: `Ok(None)` when no collection of `ops` has a guard or a `before` hook and the table has no `beforeCommit` hook; else `lease()`. One function, `needs_session(table: &HookTable, ops: &[Op]) -> bool`, holds the rule; Task 12D uses it too.
- `ServerCode::guard(session, user, ops, old)`: for each op with guards, in order, `session.call(HookCall { kind: Guard, … }, &mut reader_server, deadline)`. The deadline of the guards of one op is `guard_limits.guard`; of the batch, `guard_limits.transaction`, with its own count. `reader_server` is a `TxServer` that serves only `Get` and `Find` with `Authority::User(user)` on the attached database (`get_record`, `find_records`) and answers `unavailable_here` for each other request. Errors map as in Task 7; a time-out is `WriteError::HookTimeout { limit: Limit::Guard }` or `GuardBatch`.

- [ ] **Step 1: Write the failing tests.** `tests/support/mod.rs` (Task 12B) gets `MemoryTx`: a `TxServer` over a `BTreeMap` of rows, which records each request. A hook waits at a gate with `await __test.wait(name)`: the lease loop of this task gives a `__test` request to a test server of `tests/support/mod.rs`, which answers it when the test opens the gate `name` (`Gate::open`). In each test, the pool has `shared_threads: 0` until Task 12C.

`tests/pool.rs`:
  - P1 `module_level_state_stays_on_one_write_runtime`: the bundle has `let count = 0` and a guard that rejects with `String(++count)`; with `write_runtimes: 2`, hold one lease, call on the two leases: the two runtimes count apart.
  - P2 `two_runtimes_with_different_tables_refuse_the_bundle`: the bundle has `jobs.define(crypto.randomUUID(), () => {})`, so each runtime registers a different job name → `LoadError::RegistrationDiffers`.
  - P3 `a_write_session_beyond_the_queue_limit_is_busy_at_once`: `write_runtimes: 2`, `queue_limit: 1`, `queue_wait: 1 h`; two gates hold the two runtimes; a third `lease()` on a thread waits (the test waits on `wait_for_counts(|c| c.waiting_sessions == 1)`); a fourth is `Busy` at once. Open a gate: the third gets its lease. Mutation: the queue limit not checked → the fourth call blocks and the test hangs at its hang guard.
  - P4 `waiting_sessions_get_a_runtime_in_arrival_order`: the two runtimes held by gates; three `lease()` calls on three threads, each seen in `counts()` (`waiting_sessions` is 1, then 2, then 3) before the next starts; the test opens one gate at a time; each granted lease sends its number on a channel: the numbers come as 1, 2, 3.
  - P5 `a_session_that_waits_longer_than_the_queue_wait_is_busy`: `queue_wait: 20 ms`; the runtimes held by gates that the test opens only after the result: `lease()` returns `Busy`. The twin: with a free runtime, `lease()` returns a lease with the same setting.
  - P6 `a_recreated_runtime_has_fresh_state_and_the_next_call_works` (after test L1's time-out, the counter of P1 starts again at 1; `counts().write_recreations == 1`).
  - P8 `a_runtime_whose_thread_ended_is_started_again_at_the_next_lease`: `write_runtimes: 2`; a lease on slot 0; `panic_runtime_for_tests(0)`; the call on the lease fails with `HookError::Failed`; the test drops the lease; two more leases at one time both work, and a guard call on each ends (the slot lives again). Mutation: no restart → the second lease waits for ever (hang guard).
  - P9 `dropping_the_pool_stops_a_call_that_runs`: a lease whose hook loops with a deadline 1 h ahead, called on a thread; the test drops its `Arc<Pool>` handles; the thread's call returns `HookError::Timeout` or `HookError::Failed`, and the join of the thread ends. Mutation: no stop flag → the join never ends (hang guard).
  - P7 (Review Focus 1) `a_floating_promise_makes_no_write_after_the_call_ended`:

```rust
#[test]
fn a_floating_promise_makes_no_write_after_the_call_ended() {
    let pool = pool(r"
        import { hooks } from 'ferrobase:server'
        hooks.before('notes/notes', 'create', ({ record, db }) => {
            db.update('notes/notes', record.id, { title: 'late' })      // no await
        })
    ");
    let (logs, result) = collect_events(|| {
        let mut lease = pool.lease().unwrap();
        let mut tx = MemoryTx::default();
        let reply = lease.call(before_create(note("n1", "first")), &mut tx, far());
        (reply, tx.requests())
    });
    let (reply, requests) = result;
    assert!(reply.is_ok(), "{reply:?}");
    // The update was sent before the hook returned, or never: it is not served after the call ended.
    assert!(requests.len() <= 1, "{requests:?}");
    assert_eq!(logs.iter().filter(|e| e.message == "floating_promise").count(), 1);
    assert_eq!(pool.counts().write_recreations, 1);
    // A late request finds no server: the lease is gone, and the transaction (here the map) does not change.
    let mut tx = MemoryTx::default();
    pool.lease().unwrap().call(before_create(note("n2", "second")), &mut tx, far()).unwrap();
    assert!(tx.requests().is_empty(), "the second call saw a request of the first: {:?}", tx.requests());
}
```

  (Task 13 gives `db.update`; in this task the hook calls the test-only primitive `__test.mark('update')`, a request whose answer the JS does not await; the test server of the lease loop records it in `tx`. Task 13 changes the test to the real `db.update`.)

`tests/limits.rs` (spec 16.1; each with a small setting and code that never ends):
  - L1 `a_loop_that_never_ends_times_out_in_each_kind_of_hook`: `for (;;) {}` in a guard, a `before` hook and a `beforeCommit` hook; each `lease.call(…, deadline = now + 30 ms)` gives `HookError::Timeout`; the runtime is recreated each time (assert that `write_recreations` is 3). Mutation: the interrupt handler reads no end → the call's JS never stops; the next lease of that slot never gets its runtime (hang guard). The same loop in a job on a shared thread is test H5 of Task 12C.
  - L2 `a_call_that_awaits_a_promise_that_nothing_resolves_fails_at_once` — the deadline is one hour away; the test returns with `Failed`, so the failure did not wait.
  - L3 `a_hook_that_fills_memory_gives_the_memory_error_and_a_recreated_runtime` — `memory_bytes: 16 MiB`; `const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length)` → `HookError::OutOfMemory`; the next call on the pool works. Mutation: no `set_memory_limit` → the process grows until the deadline, and the result is `Timeout`, not `OutOfMemory`.
  - L4 `a_throw_does_not_recreate_the_runtime`.
  - L5 `two_active_deadlines_the_earlier_one_stops_the_js`: a `before` hook that makes a nested call (through `MemoryTx`, which calls the session again with an earlier deadline) and loops in the nested call.
  - L6 `a_guard_that_returns_a_value_or_throws_a_plain_error_fails_closed`.
  - L7 `the_guards_of_one_op_share_the_guard_limit` (`guard: 30 ms`, two guards, the second never ends → `HookTimeout { limit: Limit::Guard }`).
  - L8 `a_guard_reads_as_the_user_and_cannot_write`: a guard does `await ctx.db.find('notes/notes')` through the `reader_server` on an attached database with two notes, of which the user can read one: the guard sees one record (it rejects with the count as its message). A `TxRequest::Write` from a guard gets `unavailable_here`. (In this task the guard sends the two requests through `__test`; Task 13 changes the test to `ctx.db`.)
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test pool --test limits` — Expected: a compile error (`Pool` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support` — Expected: all pass. Apply the mutations of P3, P8, P9, L1 and L3 one time each; see each test fail; revert. Write the results in the commit message body.
- [ ] **Step 5: fmt, clippy, commit** `js: the write runtimes of the pool, with leases, a queue, limits and recreation`.

### Task 12C: The shared threads: places, the route of a call, the watchdog, and the cost of a runtime for a call

Spec sections 7.1, 7.4 (a shared thread, the total of a thread, the watchdog), 7.5 (places) and 21 (risks 10 and 11).

**Files:**
- Create: `crates/ferrobase-js/src/shared.rs` (the places and the run of a call), `watchdog.rs`; `crates/ferrobase-js/tests/shared_pool.rs`, `tests/shared_abandon.rs`, `tests/shared_kept.rs`; `crates/ferrobase-js/examples/call_load.rs` (the measurement)
- Modify: `crates/ferrobase-js/src/pool.rs`, `queue.rs`, `lib.rs`; `crates/ferrobase-js/Cargo.toml` (the `[[example]]` entry `call_load`); `docs/plans/2026-12-06-js-runtime-3a-facts.md` (a new section 14); the spec (section 21, risk 10: "What the task found"; section 13, the two provisional defaults, only on the owner's word)

**Interfaces:**
- Consumes: `RuntimeThread::{start_kind, begin, answer, cut, running, on_turn, recreations, kept}`, `RuntimeKind::Shared { calls, call_memory_bytes, turn_limit, idle_runtimes }`, `CallStart`, `CallEvent`, `CallEnd`, `CallTarget`, `TimeoutOf`, `ThreadGone`, `kept_runtimes()`, the test natives `__test.block`, `__test.panic`, `__test.leak` and `__test.flag` (Task 12B); `Pool`, `PoolSettings::{shared_threads, shared_call_memory_bytes, shared_thread_memory_bytes, places_of_a_thread, turn_limit, idle_runtimes, call_limit, after_calls}`, `PoolError::Settings`, `PoolCounts`, `Pool::wait_for_counts` (Task 12); `THREAD_GRACE`, `abandoned_threads()`, the abandonment of a thread at its drop (`RuntimeThread::abandon`, private in `runtime.rs`; `Drop` reaches it after `THREAD_GRACE`) (Task 11); `ferrobase_data::Origin`; the tests of the harness as the pattern (`crates/ferrobase-js/examples/pool_model/hybrid.rs`: `a_write_session_gets_its_runtime_while_the_shared_runtimes_are_full`, `a_loop_on_a_shared_runtime_stops_the_calls_of_that_runtime_and_no_write_session`; the harness has one runtime for many calls, so its memory test is not a pattern); the child-process form of `crates/ferrobase-js/tests/native_loops.rs` (`in_child`, the environment variable `FERROBASE_CHILD`, the watchdog of a child).
- Produces:

```rust
/// The class of a call on the shared threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class { After, Job }
/// One top-level call for a shared thread.
#[derive(Debug, Clone)]
pub struct TopCall { pub target: CallTarget, pub input: String, pub origin: Origin, pub limit: Duration }
/// Why a top-level call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    Thrown { code: Option<String>, message: String, stack: String },
    Timeout(TimeoutOf),
    /// The call reached the memory limit of its own runtime.
    OutOfMemory,
    NeverEnds,
    LoadFailed(String),
    /// The thread of the call ended, and the runtime of the call with it; the text is the reason: `panic`,
    /// `thread_ended` or `thread_abandoned`.
    Recreated(&'static str),
    /// The call ran in a thread that was abandoned.
    Abandoned,
}
impl CallError {
    /// The `outcome` of the span: `error`, `timeout`, `out_of_memory`, `recreated` or `abandoned`.
    pub fn outcome(&self) -> &'static str;
    /// The `reason` of the span: `call`, `turn` or `load` for a time-out; the text of `Recreated`; else `None`.
    pub fn reason(&self) -> Option<&'static str>;
}
/// One place on a shared thread: the right to one call runtime there. Dropping it frees the place.
pub struct Place { /* … */ }
impl Place {
    /// Runs one call and gives its result as JSON text. A call that left work behind gives its own result.
    pub async fn run(self, call: TopCall) -> Result<String, CallError>;
}
impl Pool {
    /// Waits for a place of `class`. `None` when the pool ends.
    pub async fn place(self: &Arc<Self>, class: Class) -> Option<Place>;
    /// Runs the registered job `job` as a top-level call on a shared thread, with the limit `settings.call_limit`.
    /// The function gets `{ payload: <input>, job: { id: "test", name: <job>, attempt: 1 }, db }`; `input` is JSON text.
    /// A name that is not a registered job gives `CallError::Thrown` with the code `unknown_job`.
    #[cfg(feature = "test-support")]
    pub async fn run_for_tests(self: &Arc<Self>, job: &str, input: &str) -> Result<String, CallError>;
    /// The number of calls on each shared thread.
    #[cfg(feature = "test-support")]
    pub fn calls_of_shared_for_tests(&self) -> Vec<usize>;
}
```

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on `wait_for_counts`, on a gate, on the result of a call, or on the lines of a child process; a time limit is a small setting with code that never ends; `HANG_GUARD` and the watchdog of a child are failure paths only; a check that passes because a step did not run is a failed check; a case that changes `kept_runtimes()` runs in a child process; the measurement of Step 5 is not a test, and no test asserts it.

**Rules:**
- `Pool::start` also starts `shared_threads` threads with `RuntimeKind::Shared { calls: settings.places_of_a_thread(), call_memory_bytes: shared_call_memory_bytes, turn_limit, idle_runtimes }` and `RuntimeSettings { memory_bytes: shared_call_memory_bytes, load_limit: runtime.load_limit }` (the first load of the thread runs under the limit of a call). Their raw tables must equal those of the write runtimes (`LoadError::RegistrationDiffers`). `shared_threads: 0` is permitted for a test of the write runtimes: `place` then waits until the pool ends.
- **A place (spec 7.4, 7.5; rows A3 and A4).** A shared thread has `places_of_a_thread()` places: `shared_thread_memory_bytes / shared_call_memory_bytes`. A place is one call runtime. The free places of a thread are its places less its calls and less `RuntimeThread::kept()`; an idle runtime of the engine holds no place of the pool, because the engine drops it for a call that needs its place (Task 12B). A call takes the shared thread with the fewest calls that has a free place. A class has a largest number of places at one time: `After`: `after_calls`; `Job`: no cap here (the job runner has its permit: plan 2, Task 3). A call that finds no place, or whose class is at its cap, waits on a `tokio::sync::Notify` of the pool: an event, not a poll. In this plan no caller gets `server_busy` for a place: a job waits as a row and an `after` run in its backlog (plan 2). There is no order between the classes.
- **`Place::run`.** It makes a `CallStart` (`parent: None`, `deadline: timer.now() + limit`, `target`, `input`, `origin`) and awaits the events of the call without blocking a thread of the server: a small bridge thread of the pool for each shared thread reads the `std::sync::mpsc` events of its calls and sends them to a `tokio::sync::mpsc` channel of each call. When `limit` has passed with no `Ended` (a `tokio::time::sleep(limit)` beside the events; a test uses a small `limit` with a call that never ends), it calls `cut` and returns `Timeout(TimeoutOf::Call)`. A `Request` event goes to the primitive server of the call: in this task a test server that answers `__test` requests; Task 13 gives the real one (`serve_outside`). The map from `CallEnd`: `Done` → `Ok(result)`; `Floating(inner)` → the result of `inner`; `Thrown` → `CallError::Thrown`; `OutOfMemory`, `Timeout`, `NeverEnds`, `LoadFailed`, `Recreated` → the same name; a disconnect of the events → `Recreated("thread_ended")`.
- **A call whose caller is gone (the review of Task 12B, finding 3).** The engine reads the deadline of a call only while JS of the call runs, and it does not see a receiver of the events that was dropped (`Control::send` and `Control::end` ignore it). So a call that waits at a request holds its runtime and its place for good when nobody answers or cuts it: with `calls: 1`, a second call then waits also hours after the deadline of the first. `Place::run` therefore calls `cut` (1) at the deadline of a call that waits (the `sleep(limit)` above, also while no JS of the call runs) and (2) when its future is dropped before `Ended` (a drop guard that cuts). The engine needs no new primitive: `cut` ends a call that waits. Required tests: H13 `a_call_that_waits_is_cut_at_its_limit_and_frees_its_place` (`calls: 1` place, a job that awaits `__test.wait`, `limit: 30 ms`: `Timeout(TimeoutOf::Call)`, then a second job gets the place and ends `Ok`; mutation: no cut at the limit → the second job waits, hang guard); H14 `a_dropped_place_run_cuts_its_call` (the future of `Place::run` of a waiting job is dropped; `wait_for_counts(|c| c.shared_calls == 0)`, then a second job ends `Ok`; mutation: no drop guard → the count stays 1, hang guard).
- **Memory (spec 7.4; Q12).** `CallEnd::OutOfMemory` ends one call. The pool does nothing more for it: no restart, no count in `shared_recreations`, no other call is answered.
- **A thread that ends, and the calls (Q20).** A shared thread ends by a panic in a native, by the end of its thread, or by the watchdog. A call that has a place and for which the thread has not sent `CallEvent::Started` is put back at the head of the waiting calls; it is not failed, and it starts on a thread that lives. A call that has sent `Started` ends `Recreated(reason)` (from the engine for `panic`; from the disconnect for `thread_ended`; from the watchdog for `thread_abandoned`). `PoolCounts::shared_recreations` counts each new thread of a shared slot, and the log gets `runtime_recreated` with `kind = "shared"`, the reason and `calls`.
- **The watchdog (Q19; D17).** One task of the pool, on its own small tokio runtime thread, for the shared threads and the write runtimes. It reads `RuntimeThread::running()` of each thread. A turn whose end is past by `THREAD_GRACE` makes the thread stuck: the pool takes the thread out of its slot and drops it on a helper thread (the drop abandons it after `THREAD_GRACE`, logs `runtime_thread_abandoned` and counts it in `abandoned_threads()`), answers the call that ran with `CallError::Abandoned` (for a hook call of a lease: `HookError::Timeout`, which the lease returned already at its deadline), answers each other started call of a shared thread with `Recreated("thread_abandoned")` (each call runtime of the thread is lost with the thread: Task 12B), raises `PoolCounts::abandoned`, and starts a new thread in the slot. The watchdog waits on a `tokio::time::sleep_until` of the earliest "end plus grace" of the turns that run, and on the `Notify` of `on_turn`: an event with a limit, not a poll. It reads the time from the pool's `HookTimer`.
- A slot whose restart fails is empty; the next call tries again. With no live shared thread, `place` waits.
- **The cost of a runtime for a call (spec 21, risk 10; the owner's decision Q7).** Step 5 measures it with the real engine and real bundles. The numbers go into the facts file, and the owner decides the defaults of `idle_runtimes` and `shared_thread_memory_bytes` from them. Until the owner's word, the defaults stay 0 and 2 GiB. The limit of a call (16 MiB) is the owner's decision.

- [ ] **Step 1: Write the failing tests.**

`tests/shared_pool.rs` (each bundle has jobs that the tests name; a job waits at a gate with `await __test.wait(name)`; "2 places" is `shared_call_memory_bytes: 16 MiB` with `shared_thread_memory_bytes: 32 MiB`):
  - H1 `a_call_takes_the_shared_thread_with_the_fewest_calls`: `shared_threads: 2`; two calls wait at gates; `wait_for_counts(|c| c.shared_calls == 2)`; `calls_of_shared_for_tests()` is `[1, 1]`.
  - H2 `a_write_session_gets_its_runtime_while_each_place_is_taken`: `shared_threads: 1`, 2 places; two calls hold the places; a third `place(Class::Job)` waits (`wait_for_counts(|c| c.waiting_calls == 1)`); `pool.lease()` returns a lease, and a guard call on it ends `Ok`. The test opens one gate: the third call gets its place and ends `Ok`.
  - H2b `the_places_of_a_thread_come_from_the_two_memory_settings`: `PoolSettings { shared_call_memory_bytes: 16 MiB, shared_thread_memory_bytes: 64 MiB, .. }.places_of_a_thread()` is 4; with the defaults it is 128. `Pool::start` with a total below the memory of one call is `Err(PoolError::Settings(_))`, and its text names the two settings. With 64 MiB and `shared_threads: 1`: four calls wait at gates (`shared_calls == 4`), and a fifth waits for a place (`waiting_calls == 1`). Mutation: the pool reads no total → the fifth call starts (`shared_calls == 5`).
  - H3 `a_loop_on_a_shared_thread_holds_only_the_calls_of_that_thread_until_the_turn_limit`: `write_runtimes: 2`, `shared_threads: 1`, `turn_limit: 30 ms`; call A waits at a gate; call B loops; a hook call on a lease ends `Ok` (the test reads the hook's result first, and then B's result `Timeout(TimeoutOf::Turn)`); the test opens A's gate and A ends `Ok`; `counts().shared_recreations == 0`.
  - H3b `a_job_that_a_stopped_call_left_does_not_run_in_the_next_call`: `shared_threads: 1`, `turn_limit: 30 ms`. Job A runs `Promise.resolve().then(() => __test.mark('late')); (async () => { for (;;) await null })(); for (;;) {}`: `Timeout(TimeoutOf::Turn)`. Job B (`await null; return 'b'`) ends `Ok` with `"b"`. The test server of the pool recorded no `late` request.
  - H4 `the_memory_limit_of_a_call_ends_only_that_call` (run on Linux and on macOS): `shared_threads: 1`, `shared_call_memory_bytes: 16 MiB`; a hook on a lease waits at a gate with a `MemoryTx`; call A sets `globalThis.held = 'a'.repeat(8 << 20)` and waits at a gate; call B fills memory: B is `OutOfMemory`; the test opens A's gate and A ends `Ok`; the test opens the hook's gate and the hook ends `Ok`; `shared_recreations == 0`, `write_recreations == 0`; the capture has no `runtime_recreated` event. Mutation: the pool treats `OutOfMemory` as the end of the thread → A is `Recreated`.
  - H5 `a_job_that_never_ends_times_out_and_frees_its_place`: three jobs, one after the other: `for (;;) {}` with `turn_limit: 30 ms` (`Timeout(TimeoutOf::Turn)`), a wait at a gate that the test never opens with `limit: 30 ms` (`Timeout(TimeoutOf::Call)`), and `await new Promise(() => {})` with `limit: 1 h` (`NeverEnds`). After each, `wait_for_counts(|c| c.shared_calls == 0)`, and `shared_recreations == 0`. Then a job that returns `'ok'` ends `Ok`.
  - H6 `a_call_that_did_not_start_is_not_failed_when_its_thread_ends`: `shared_threads: 1`, 2 places. Call A blocks the thread at `__test.block('g')` and then calls `__test.panic()`. The test sees A's block event, and then starts call B, which takes the second place while the thread is blocked (`wait_for_counts(|c| c.shared_calls == 2)`; its JS cannot start). The test opens the gate: A is `Recreated("panic")`; B ends `Ok` on the new thread; `shared_recreations == 1`. Mutation: the end of a thread fails each call with a place → B is `Recreated`.
  - H7 `after_runs_take_at_most_their_share_of_the_places`: 4 places (a total of 64 MiB), `after_calls: 2`; three `place(Class::After)`: two get a place and one waits (`wait_for_counts(|c| c.shared_calls == 2 && c.waiting_calls == 1)`); a `place(Class::Job)` gets a place at once (`shared_calls == 3`). The test drops one `After` place: the third gets its place.
  - H8 `a_slot_whose_restart_fails_is_empty_and_the_next_call_tries_again`: `shared_threads: 1`; the bundle throws at its load when `__test.flag('fail-load')` is true. Call A blocks at `__test.block('g')` and then calls `__test.panic()`. The test sees A's block event, sets the flag and opens the gate: A is `Recreated("panic")`, and the restart of the slot fails. Call B starts and waits, because no shared thread lives (`wait_for_counts(|c| c.waiting_calls == 1)`). The test clears the flag and starts call C: the pool tries the slot again, and B and C end `Ok`. Mutation: an empty slot is never tried again → B and C wait for ever (hang guard).
  - H9 `two_calls_at_one_time_do_not_see_the_globals_of_the_other`: A sets `globalThis.x = 'a'` and `Array.prototype.leak = 1`, and waits at a gate; B returns `typeof globalThis.x + ' ' + typeof [].leak`: `"undefined undefined"`. The test opens A's gate.
  - H11 `run_for_tests_of_an_unknown_job_is_an_error`: `CallError::Thrown` with the code `unknown_job`; `run_for_tests` of a job that returns its payload gives the payload.

`tests/shared_abandon.rs` (the case runs in a child process of the test binary, as `tests/native_loops.rs` does; the child has the watchdog of that file):
  - H10 `a_native_loop_on_a_shared_thread_abandons_the_thread_and_answers_each_call`: `turn_limit: 30 ms`, `shared_threads: 1`; call A waits at a gate; call B runs a native loop of the table of `native_loops.rs` whose class is `abandoned` (the test takes the first such row from the table and asserts that the table has one). The child prints one line for each fact: B is `Abandoned`; A is `Recreated("thread_abandoned")`; a call C ends `Ok`; `counts().abandoned == 1`; the capture has one `error` event `runtime_thread_abandoned`. The parent asserts the five lines. Mutation: no watchdog → the child never prints, and its watchdog ends it with status 3.

`tests/shared_kept.rs` (a child process, as `tests/engine_kept.rs` of Task 12B):
  - H12 `a_kept_runtime_holds_a_place_of_its_thread`: `shared_threads: 1`, 2 places. A job runs `__test.leak()` and returns: `Ok`. Then one job waits at a gate (`shared_calls == 1`), and a second job waits for a place (`waiting_calls == 1`): the kept runtime holds the other place. The test opens the gate; the two jobs end `Ok`. The child prints the three facts and `kept_runtimes() == 1`; the parent asserts them and status 0. Mutation: the pool does not read `RuntimeThread::kept()` → `waiting_calls` stays 0 in the pool (the second job waits inside the engine), and the child's wait on `waiting_calls == 1` ends at its watchdog.
- [ ] **Step 2: Run:** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support --test shared_pool --test shared_abandon --test shared_kept` — Expected: a compile error (`Place` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support` (Linux), and on macOS `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test shared_pool --test shared_kept` (H4 reads the out-of-memory value, whose form can differ by system) — Expected: all pass. Apply the mutations of H2b, H4, H6, H10 and H12 one time each; see each test fail; revert.
- [ ] **Step 5: Measure the cost of a runtime for a call, with real bundles.** Write `crates/ferrobase-js/examples/call_load.rs`: `call_load <module file> <count>` starts one `RuntimeThread` with `RuntimeKind::Shared { calls: 1, call_memory_bytes: 16 MiB, turn_limit: 1 h, idle_runtimes: 0 }` on the module file, registers nothing more, and runs `count` calls of the first job of the bundle, one after the other. A bundle with no job gets one: the example appends `jobs.define('call-load', () => {})` to a copy of the module text. It prints: the load average of the machine at its start and at its end; the median and the 99th percentile of the microseconds from `begin` to `Ended`, for `idle_runtimes: 0` and for `idle_runtimes: 1`; the `malloc_size` of one loaded call runtime, beside the 16 MiB of its limit; and the resident memory of the process with 0, 128 and 512 calls that wait at a gate (`calls: 512` for that part; three numbers, for the memory of one waiting call). Build the bundles with the release binary: `ferrobase build --app example --out <dir>` (the example app), and `ferrobase build` on a copy of `crates/ferrobase-build/tests/fixture-server-pure` (the fixture with a pure npm module). Run the example in a release build, 3 times for each bundle, `count` 10,000, on Linux (the production system) and on macOS:

  `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo run --release -p ferrobase-js --features test-support --example call_load -- <dir>/server/index.js 10000`

  `CARGO_HOME=$HOME/code/vendor/cargo cargo run --release -p ferrobase-js --features test-support --example call_load -- <dir>/server/index.js 10000`

  Write section 14 of the facts file: the two machines, their load, the two bundles with their sizes in bytes, and for each bundle and each system the median of the 3 runs of each number, with the lowest and the highest; beside them the numbers of the made bundles of sections 13.3 and 13.4. State the limit: the example app's server code is small until plan 2, Task 8; that task runs the example again and adds its numbers. Write the line "What the task found" under risk 10 of spec section 21.
- [ ] **Step 6: fmt, clippy, commit** `js: the shared threads of the pool, with places for calls and a watchdog; the cost of a runtime for a call`. The commit message body has the mutation results of Step 4.
- [ ] **Step 7: OWNER STOP with the numbers of Step 5.** The owner decides the defaults of `idle_runtimes` (`--shared-idle-runtimes`) and of `shared_thread_memory_bytes` (`--shared-thread-memory-mb`: the places of a thread), and can change the 16 MiB of a call (`--shared-call-memory-mb`) when the measured `malloc_size` of a loaded call runtime is near it. The task after this one starts when the owner answered; a change of a default is one edit of `PoolSettings::default()` and of spec section 13.

### Task 12D: Server sessions: a write runtime for the write of a call on a shared thread

Spec sections 7.5 (server sessions), 8.2, 8.4 and 8.5. A call on a shared thread has its own runtime (Task 12B); the hooks of its writes never run there. This task does not depend on how a shared thread gives runtimes to its calls: it uses only the write runtimes and their queue.

**Files:**
- Create: `crates/ferrobase-js/tests/server_sessions.rs`
- Modify: `crates/ferrobase-js/src/pool.rs`, `queue.rs`, `lease.rs`

**Interfaces:**
- Consumes: `Pool`, `Lease`, `PoolSettings::{server_sessions, queue_wait, queue_limit}`, `PoolCounts::{free_write, waiting_sessions, server_sessions, waiting_server_sessions}`, `needs_session` (Task 12); `ferrobase_data::{Op, HookTable, HookSession, HookCall, HookReply, HookError, TxServer, Busy, HookTimer}` (Task 7; `HookTable { guard, before, before_commit, after }`).
- Produces:

```rust
/// What a write of server code needs a session for.
#[derive(Debug, Clone, Copy)]
pub enum SessionFor<'a> {
    /// One record write: a session only when a client batch of these ops gets one.
    Write(&'a [Op]),
    /// An explicit transaction: a session when the bundle has a guard, a `before` hook or a `beforeCommit` hook.
    Transaction,
}
impl Pool {
    /// A write runtime for the guards and hooks of a write or a transaction that a call on a shared thread makes.
    /// `Ok(None)`: no hook can run, so no runtime is taken. It blocks until `until` at most (on the clock of the
    /// pool's timer), and `queue_wait` at most.
    pub fn server_session(self: &Arc<Self>, what: SessionFor<'_>, until: Instant) -> Result<Option<Lease>, Busy>;
    /// A session with the table of the pool and no runtime, for a transaction when `server_session` gave `None`.
    pub fn no_hooks_session(&self) -> Box<dyn HookSession>;
}
```

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on `wait_for_counts`, on a gate or on a result; a wait limit is a small setting with a runtime that a gate holds; a check that passes because a step did not run is a failed check.

**Rules (spec 18.1: Q4, Q5, Q6):**
- `SessionFor::Write(ops)` uses `needs_session` (the rule of `ServerCode::session`: one function for the two). `SessionFor::Transaction` needs a session when `HookTable::guard`, `before` or `before_commit` is not empty.
- At most `server_sessions` leases of this kind are held at one time. One beyond that number waits, also when a write runtime is free.
- One queue for client sessions and server sessions, in arrival order. A server session that waits for the cap has no position in the arrival order: it joins the order at the moment when one of its kind ends.
- A waiting server session does not count in `queue_limit`.
- The wait ends at the earlier of `until` and `queue_wait`: `Busy`. An `until` that is past gives `Busy` at once.
- A lease of a server session is a `Lease` as each other: it runs a hook by its index, with nested calls. Its drop frees the runtime and one server session of the cap.
- `no_hooks_session`: its `table()` is the pool's `HookTable`; its `call` returns `HookError::Failed("a session with no runtime got a hook call")`. It is used only when the table has no guard, no `before` hook and no `beforeCommit` hook, so `call` is never reached; a `debug_assert!` says so.
- The caller blocks: Task 13 calls `server_session` on tokio's blocking pool.
- **The lock order (spec 8.2):** a caller takes its server session before it sends a command to the writer, and never while its command holds the writer. This task gives the function; Task 13 holds the order, with test J17.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/server_sessions.rs` (each bundle has one `before` hook on `notes/notes` that waits at a gate; `far()` is one hour ahead; "held" means that a client lease runs a hook that waits at a gate):
  - V1 `a_write_of_a_collection_with_no_hook_takes_no_session`: ops on `notes/authors`: `Ok(None)`; the same ops with a bundle that has a `beforeCommit` hook: `Ok(Some(_))`; `SessionFor::Transaction` with a bundle of only an `after` hook: `Ok(None)`; `SessionFor::Transaction` with the `before` hook: `Ok(Some(_))`.
  - V2 `at_most_server_sessions_write_runtimes_serve_calls_of_shared_threads`: `write_runtimes: 2`, `server_sessions: 1`. One server session is held. A second `server_session` on a thread waits (`wait_for_counts(|c| c.waiting_server_sessions == 1)`), while `counts().free_write == 1`. `pool.lease()` gets the free runtime at once. The test drops the first server session: the second gets its lease when the test drops the client lease (the test reads the grant on a channel after that drop).
  - V3 `a_server_session_whose_end_is_past_is_busy_at_once`: the two runtimes held; `server_session(.., until = timer.now())` is `Busy`. The same with `queue_wait: 20 ms` and `until = far()`: `Busy`. The twin: with a free runtime and the same settings, `Ok(Some(_))`.
  - V4 `client_sessions_and_server_sessions_get_a_runtime_in_arrival_order`: `write_runtimes: 1`, `server_sessions: 1`; the runtime is held; in this order, each seen in `counts()` before the next: a client `lease()`, a `server_session`, a client `lease()`. The grants come in that order as the test frees the runtime three times (each grant sends its number on a channel).
  - V5 `waiting_server_sessions_do_not_count_in_the_queue_limit`: `queue_limit: 1`; the runtimes held; two server sessions wait; one client session waits; the next client session is `Busy` at once (the limit counts 1 client session, not 3). The twin: with `queue_limit: 2`, that client session waits (`waiting_sessions == 2`).
  - V6 `a_server_session_runs_a_hook_by_its_index_on_its_write_runtime`: the bundle has `let count = 0` and a `before` hook that sets `record.title = String(++count)`. With `write_runtimes: 1`: a client lease runs the hook (the title is `1`), then a server session runs it (the title is `2`): the two kinds use the same runtime and the same function.
- [ ] **Step 2: Run:** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support --test server_sessions` — Expected: a compile error (`SessionFor` does not exist).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `/Users/nas/code/vendor/bin/buri-run <worktree> -- cargo test -p ferrobase-js --features test-support` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: a write or a transaction of a call on a shared thread takes a write runtime for its hooks`.

### Task 13: The database primitive in JS, and the writer scope

**Files:**
- Create: `crates/ferrobase-js/src/primitives.rs`; `crates/ferrobase-js/tests/primitives.rs`
- Modify: `crates/ferrobase-js/src/server_module.js`, `engine.rs`, `lease.rs` (the lease loop parses the requests of a hook), `shared.rs` (the primitive server of `Place::run`), `pool.rs`; `crates/ferrobase-js/tests/pool.rs` (test P7 uses `db.update`), `tests/limits.rs` (test L8 uses `ctx.db`); `client/src/filter-core.ts` and `client/tests/filter.test.ts` (the JSON writer of a filter object, below)

**Interfaces:**
- Consumes (each one read in the code, or produced by an earlier task of this stage):
  - `Database::get_record(&Authority, &CollectionName, &RowId) -> Result<Option<Row>, QueryError>`; `Database::find_records(&Authority, &CollectionName, Option<&Expr>, &[OrderTerm], Option<usize>) -> Result<Vec<Row>, QueryError>`; `Database::check(&User, CheckOperation, &CollectionName, record: &Row, set: Option<&Row>) -> Result<bool, WriteError>`; `Database::stored_rows(&User, &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError>` (it takes the user; a row that the user cannot read is `None`); `Database::sql(&self, origin: Origin, text: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, DbError>`; `Database::write_keyed_with(&self, authority: &Authority, origin: Origin, key: Option<&WriteKey>, ops: Vec<Op>, session: Option<Box<dyn HookSession>>) -> Result<Written, WriteError>`; `Database::transaction(&self, origin: Origin, session: Box<dyn HookSession>) -> Result<TxHandle, WriteError>` (the session is not optional; the function waits for "begun" with `started.recv()`, which has no time-out: the ledger's note); `TxHandle::request(&self, request: TxRequest) -> TxReply` (a dropped handle rolls the transaction back on the writer thread; a caller that went away before "begun" does too) (Tasks 6 to 10).
  - `TxRequest::{Get, Find, Write, Check, Sql, Commit, Rollback}`, `TxReply`, `DbError { code, message, field, reason }`, `SqlValue`; `ferrobase_data::condition_from_str(text: &str) -> Result<Expr, String>` and `OrderTerm` (the reader of a `sub`).
  - `QueryError::Stopped` with the code `server_busy` (Task 11W): a read outside a transaction can get it.
  - `Pool::server_session(what: SessionFor<'_>, until: Instant) -> Result<Option<Lease>, Busy>`, `SessionFor`, `Pool::no_hooks_session() -> Box<dyn HookSession>` (Task 12D); `Place::run`, `Pool::run_for_tests`, `CallError` (Task 12C); the lease loop of `Lease::call` and `ServerCode::guard` (Task 12); `CallEvent::Request`, `RuntimeThread::answer`, `CallEnd`, the context object of a call (Task 12B). `Lease::nested` does not exist. This task reads nothing of how a shared thread gives runtimes to its calls: a call is its id, its events and its answers.
  - `toFilterJson`, `filterAddress`, `isFilter` of the filter module of the client (Task 2: the implementation is in `client/src/filter-core.ts`; `client/src/filter.ts` exports the public names). The bundle brings the module; `server_module.js` cannot import it, so a filter object carries its JSON writer (the first rule below).
- Produces: the JS API of spec 6.3 to 6.7 in `server_module.js`; in Rust:

```rust
/// Where a call is, for the route of its requests and for the writer scope (spec 8.6). It is a state of one call.
pub(crate) enum CallScope {
    /// A guard: `ctx.db` reads as the caller, through the lease loop.
    Guard,
    /// A `before` or `beforeCommit` hook: `ctx.db` goes to the lease loop, which serves it on the write's transaction.
    Hook,
    /// A call on a shared thread, outside a transaction.
    Outside,
    /// The same call inside its `db.transaction`: a request on `tx` goes to the handle.
    InTransaction { tx: TxHandle },
}
/// What the primitives of a call on a shared thread use.
pub(crate) struct Outside { pub database: Arc<Database>, pub pool: Arc<Pool>, pub origin: Origin, /** The end of the call, on the clock of the pool's timer. */ pub ends: Instant }
/// Serves one request of a call on a shared thread, and changes `scope` at the begin and the end of a transaction.
/// The answer is the JSON text for the JS half.
pub(crate) async fn serve_outside(scope: &mut CallScope, outside: &Outside, request: &str) -> String;
/// Turns one request of a guard or a hook into a `TxRequest`, or gives the refusal as the answer text.
pub(crate) fn hook_request(scope: &CallScope, request: &str) -> Result<TxRequest, String>;
```

**Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on a result, on a gate, or on `wait_for_counts`; a wait limit is a small setting with a runtime or a writer that a gate holds; `HANG_GUARD` is a failure path only; a check that passes because a step did not run is a failed check.

**Rules:**
- **How the filter builder meets the module.** `server_module.js` cannot import `@ferrobase/client/filter`. A filter object carries its JSON writer: Task 2's `made()` gives each expression a non-enumerable, frozen method under the registered symbol `Symbol.for('ferrobase.filter')` that returns `{ json, address }` (it calls `toFilterJson` and `filterAddress`). `db.find` calls that method when `where` has it; else `where` must be a plain object and is sent as it is. Add this to `client/src/filter-core.ts` in this task, with a vitest test (`F7 a filter carries its JSON writer under Symbol.for('ferrobase.filter')`). A `where` whose address differs from the collection of the call is `invalid_expression`, thrown before any request.
- A request is one JSON text: `{ op, authority, collection, … }`. Rust parses `where` with `condition_from_str` (the reader of a `sub`: each value is a bound parameter, and a null literal and `_user` are refused with `invalid_expression`), `orderBy` with the deserializer of `OrderTerm`, and the collection with `CollectionName::parse`.
- `db.get/find/create/update/delete/batch`, `db.as(user)` (the same six, with `Authority::User`; no `sql`, no `transaction`), `db.transaction(run)`, `db.sql` (a tagged template only: `strings` must be a frozen array with a `raw` property, else a `TypeError`; the text is `strings.join` with `?1`, `?2`, … markers; a value is `null`, a boolean, a number, a string, or an array or plain object, which is sent as its JSON text), `can`, `authorize`, `reject(code, message, { field })` (returns a `FerrobaseError` with `code: 'rejected'`, `reason: code`; a `code` that is not `snake_case` is a `TypeError`), `newId()` (Rust makes the ULID: add `ferrobase_data::names::new_ulid(now_ms, random)` with the encoding of `client/src/id.ts`, and a test that `is_ulid` accepts it and that two ids of one millisecond go up).
- `db.create` fills `id` with `newId()` when the record has none. `db.update` of a missing record is `not_found`. `db.batch` maps `{ create, record }`, `{ update, id, set }`, `{ delete, id }` to `Op` values, in order, in one `Write` request, and returns nothing.
- `user` must be an object with a string `id` and a string `role`, else a `TypeError` (D6).
- **Routing in a guard and a hook (a write runtime).** In a `before` or `beforeCommit` hook, `ctx.db` sends each request to the lease loop (`hook_request`), which serves it on the write's transaction. In a guard, `ctx.db` has `get` and `find` only, as the user; the lease loop gives them to the `reader_server` of Task 12. **The host does not trust the view that a request names (the review of Task 12B, finding 5).** A request is filed under the call whose turn runs: on a write runtime, a `db` view that an earlier call saved in a global (or a callback of a registry) runs as the call of the current turn. So the lease loop decides what a request may do from the call that it serves (its kind: a guard reads as its user; a hook writes in its transaction), never from a view name or an authority in the text of the request; a test holds it (a guard that calls a hook's `db` view saved in a global gets `unavailable_here` for a write).
- **Routing outside a transaction (a call on a shared thread: an `after` hook and a job of plan 2; in this plan `Pool::run_for_tests`).** `serve_outside` serves each request:
  - A read (`get`, `find`, a read-only `sql`, `can`, `authorize`) calls the attached `Database` on tokio's blocking pool. A `QueryError::Stopped` gives the JS a `FerrobaseError` with the code `server_busy`.
  - A record write: on the blocking pool, `pool.server_session(SessionFor::Write(&ops), outside.ends)`. `Busy` → the JS gets a `FerrobaseError` with the code `server_busy` and the message `no write runtime was free in time for the hooks of this write`. With a session and `db.as(user)`: the guards run first through `ServerCode::guard(&mut session, user, &ops, &old)`, with `old` from `Database::stored_rows(user, ids)` (pass the user of `db.as(user)`: a row that the user cannot read is `None`). Then `Database::write_keyed_with(&authority, origin, None, ops, session)`, where `session` is `Some(Box::new(lease))` or `None`.
- **`db.transaction(run)` (spec 8.5; the lock order of spec 8.2).** In this order: (1) on the blocking pool, `pool.server_session(SessionFor::Transaction, outside.ends)`; for `Ok(None)`, `pool.no_hooks_session()`; `Busy` → `server_busy` in JS. (2) `Database::transaction(origin, session)` in a `spawn_blocking` closure whose result is the `TxHandle`. The call awaits the closure until `outside.ends` at most. When the end of the call comes first, the call ends as a time-out and does not wait longer; the closure still gets its `TxHandle` when the writer reaches the command, and it drops the handle at once (the closure sees a flag "the call ended"), so the writer rolls the transaction back. This bounds the wait for "begun", which `tx.rs` does not bound (the ledger's note for Task 12). (3) The scope becomes `InTransaction { tx }`. (4) `run(tx)`: each `tx` call sends a `TxRequest` to the handle on the blocking pool. (5) The callback's result → `Commit`; a throw → `Rollback`, and the throw is thrown again. The scope becomes `Outside`. A `tx` call after the end throws `transaction_closed`. The session is never taken after step 2: a session that is taken while the command holds the writer can deadlock the pool (spec 8.2).
- **A call that ends** (any `CallEnd`, also `OutOfMemory` and `Recreated`) drops its `CallScope`: an open `TxHandle` is dropped, and the writer rolls the transaction back.
- **The writer scope (spec 8.6) is a state of the call**, not of the runtime. With the scope `Hook` or `InTransaction`, a request of the global `db`, of `fetch` or of a timer is refused in Rust with `unavailable_here` before anything runs. Another call on the same shared thread has its own scope. While a transaction of the call is open, the global `db`, `fetch` and the timers throw `unavailable_here` before they do anything, with a message that names the primitive and the reason (`db is not available while a transaction is open: use ctx.db or tx; the call holds the single writer`). `can`, `authorize`, `log`, `reject`, `newId` and the filter functions work; `can` and `authorize` read the transaction (`TxRequest::Check`). `jobs.enqueue` throws `unavailable_here` in this plan (D1).
- **The record across the border.** A record goes to JS with `JSON.parse` and comes back with a strict writer in `server_module.js`: a value that is `undefined`, a function, a symbol, a `bigint`, a number that is not finite, or an object that is not a plain object or an array (a `Date`, a `Map`) throws a `FerrobaseError` `invalid_row` with `field`. The data core then runs `check_types` as for a client's row; an integer outside ±(2^53 − 1) is `invalid_row` with `field` there.
- `authorize` throws a `FerrobaseError` with the code `rule_denied` and the message `this write is not permitted`.
- Each error of a database call is a `FerrobaseError` with the code of `DbError`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/primitives.rs`. The helper `server(schema, bundle)` opens a real `Database` in a temporary directory with the DDL of `ferrobase-migrate` (a dev-dependency; `ferrobase_sync::test_support::start_with_options` shows the steps), starts a `Pool`, attaches it, and gives `write(user, ops) -> Result<Written, WriteError>`, which does what the sync server will do in Task 14: `pool.session(&ops)`, `pool.guard(…)`, `db.write_keyed_with(…)`.
  - J1 `each_read_and_write_of_db_works_in_a_before_hook` — one hook that runs `get`, `find` (with the JSON form), `create`, `update`, `delete`, `batch` on `ctx.db` and writes what it saw into `record.title`.
  - J2 `db_as_user_obeys_the_rules_in_a_hook` — `ctx.db.as(ctx.user).find(…)` gives only bob's rows; `ctx.db.as(ctx.user).update(alices note)` throws `rule_denied`; the hook's uncaught error gives the client `rule_denied` with the fixed message.
  - J3 `can_and_authorize_agree_with_db_as_user` (a fixed table of 6 cases; the property test is Task 15).
  - J4 `sql_takes_only_a_template_and_binds_each_value` — `db.sql('SELECT 1')` and `db.sql(['SELECT ', ''], 1)` throw a `TypeError`; a template with the value `"'; DROP TABLE notes_notes; --"` returns it as a value; an array value works with `json_each`; `db.as(user).sql` is `undefined`, and a call of it throws.
  - J5 `a_transaction_commits_its_result_and_rolls_back_on_a_throw` (a job through `Pool::run_for_tests`: it runs on a shared thread, and its `db.transaction` takes a server session); `a_tx_call_after_the_end_throws_transaction_closed`; `a_transaction_of_a_bundle_with_no_hook_takes_no_write_runtime` (each write runtime held by a gate; the job's `db.transaction` commits).
  - J6 `reject_gives_the_client_code_reason_message_and_field`.
  - J7 `the_writer_scope_refuses_the_global_db_fetch_and_the_timers` — in a `before` hook, in a `beforeCommit` hook and in a `db.transaction` callback (the third in a job through `Pool::run_for_tests`): each of `db.get`, `fetch`, `setTimeout` throws `unavailable_here` with the primitive's name in the message; `can`, `authorize`, `newId`, `log.info` and `eq(…)` work. The test asserts 3 × 3 refusals from a list that the hook returns.
  - J8 `a_filter_of_another_collection_and_a_null_literal_are_refused_with_invalid_expression` — the two forms (the builder, bundled by hand in the test as a small module with the `Symbol.for` method; and the JSON form `{ author: { _eq: null } }`), with full authority and with `db.as(user)`; the message has the hint `use isNull(x), or not(isNull(x))`.
  - J9 (Review Focus 2) `a_before_hook_that_returns_the_record_is_a_server_error`: `hooks.before('notes/notes', 'create', ({ record }) => ({ ...record, title: 'x' }))` → the write fails with the code `server_error` and the fixed message; no row is stored; one `error` event whose text holds `change record in place`.
  - J10 (Review Focus 3) `a_value_that_cannot_be_stored_is_invalid_row_with_its_field`: four hooks that set `record.title` to `undefined`, `NaN`, `new Date()`, and `record.count = 2 ** 53 + 1`; each write fails with `invalid_row` and `field` (`title`, `title`, `title`, `count`); after each, `db.get_record` gives no row. Mutation: `JSON.stringify` in the place of the strict writer → `undefined` drops the key and the row is stored with the old title.
  - J11 (Review Focus 4) `a_hook_that_catches_a_database_error_goes_on`: the hook does `try { await ctx.db.as(ctx.user).update('notes/notes', aliceNote, { title: 'x' }) } catch (e) { record.title = e.code }` and then `await ctx.db.create('notes/authors', …)`; the write commits; the note's title is `rule_denied`; the author row exists.
  - J12 (Review Focus 5) `a_read_in_a_hook_sees_the_batch_so_far_and_not_its_own_record`: a batch of two inserts; the hook stores `(await ctx.db.find('notes/notes')).length` in `record.count`; the stored counts are 0 and 1.
  - J13 `new_id_is_a_ulid` and `db_create_fills_the_id`.
  - J14 `a_wrong_argument_type_is_a_type_error_that_names_the_primitive` (D6).

  The tests of the hybrid (each job runs through `Pool::run_for_tests`, on a thread of the test's tokio runtime, so that the test can open gates while the job runs):
  - J7b `two_calls_on_one_shared_thread_have_each_their_own_writer_scope`: `shared_threads: 1`. Job A opens `db.transaction`, writes a note and waits at a gate inside the callback. Job B does `await db.get('notes/notes', id)` with the global `db` and returns `'read'`. B's result comes while A's gate is closed. The test opens the gate; A commits. Inside its callback, A also calls the global `db.get` in a `try` and returns the code: `unavailable_here`. Mutation: the scope is a state of the thread → B gets `unavailable_here`.
  - J15 `a_hooked_write_of_a_job_runs_its_hooks_on_a_write_runtime`: the bundle has `let seen = 'fresh'`, a `before` hook on `notes/notes` that waits at a gate and sets `record.title = seen`, and a job that sets `seen = 'job'` and then creates a note. The test waits on `wait_for_counts(|c| c.server_sessions == 1)`, and opens the gate. The stored title is `fresh`. Mutation: the hook runs in the runtime of the job → the title is `job`.
  - J16 `a_write_with_no_hooked_collection_takes_no_write_runtime`: each write runtime is held by a gate (a client lease in a hook); a job creates a `notes/authors` row (no hook on it, and no `beforeCommit` hook in the bundle): the job ends `Ok` and the row is stored, while `counts().free_write == 0`.
  - J17 `a_transaction_of_a_job_takes_its_write_runtime_before_the_writer` (the lock order, spec 8.2): `write_runtimes: 2`, `server_sessions: 1`. Job T opens `db.transaction` and waits at a gate inside it: it holds the writer and one write runtime. Two client writes of `notes/notes` are sent, each on its own thread: `wait_for_counts(|c| c.free_write == 0 && c.waiting_sessions == 1)` (one holds the second runtime and waits for the writer; one waits in the queue). The test opens the gate; T creates a note in its transaction (the hook runs on T's write runtime) and commits; then the two client writes commit. Assert the three results and that the `seq` of T is below the two others. Mutation: the session of the transaction is taken at its first hook call → the two client writes hold the two runtimes, T waits for a runtime while it holds the writer, and T ends with `server_busy` or `hook_timeout`.
  - J18 `no_write_runtime_in_time_throws_server_busy_in_the_job`: each write runtime is held by a gate that the test opens only after the result; `queue_wait: 20 ms`; the job does `try { await db.create('notes/notes', …) } catch (e) { return e.code }`: `server_busy`. No row is stored. The twin: with a free write runtime and the same setting, the job returns the id of the stored note.
  - J19 `the_end_of_a_call_rolls_back_its_open_transaction_and_the_writer_goes_on`, in two cases, each with `shared_threads: 1`. (a) The memory limit: job A opens `db.transaction`, creates note `n1` and then fills memory inside the callback: A is `OutOfMemory`. (b) The end of the thread: job A opens `db.transaction`, creates note `n1` and waits at a gate; job B calls `__test.panic()`: B and A are `Recreated("panic")`. In each case a client write of note `n2` commits (its result is the event), and `n1` is absent. A third case holds that the memory of another call ends no transaction: job A opens `db.transaction`, creates `n3` and waits at a gate; job B fills memory and is `OutOfMemory`; the test opens the gate, and A commits `n3`. Mutation: the `TxHandle` outlives its call → the client write waits for the 1 s of `db.transaction`, and the log has the `hook_timeout` event of the transaction; the test asserts that this event is absent.
  - J20 `the_guards_of_a_db_as_user_write_of_a_job_run_before_its_transaction`: a guard on `notes/notes` rejects a title `no`, and for an update it rejects with `old === null ? 'none' : 'some'` as its reason. A job does `db.as(user).create(…)` with the title `no`: the code is `rejected`; no row. A job updates a note that the user can read: the reason is `some`; one that the user cannot read: `none`.
  - J21 `a_transaction_that_waits_for_the_writer_ends_with_its_call`: a client write holds the writer in a hook at a gate; a job with `call_limit: 30 ms` calls `db.transaction`: the job ends `Timeout(TimeoutOf::Call)`. The test opens the gate; the client write commits; a second client write commits, and its `seq` is the first `seq` plus 1 (the transaction that the job left made no commit). `counts().server_sessions` goes back to 0 (`wait_for_counts`).
  - J22 `a_read_that_the_writer_stopped_throws_server_busy_in_the_job`: the database has `wal_ceiling: 1 MiB`; a job runs a read-only `db.sql` with the recursive statement of Task 11W's Step 1 in a `try` and returns the code; the test commits rows as in test C3 of Task 11W: the code is `server_busy`.
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js --features test-support --test primitives` — Expected: FAIL (`db.get` throws `unavailable_here`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-js -p ferrobase-data --features ferrobase-js/test-support` and `cd client && pnpm exec vitest run tests/filter.test.ts` — Expected: all pass. Apply the mutations of J7b, J10, J15, J17 and J19 one time each; see each test fail; revert. Write the results in the commit message body.
- [ ] **Step 5: fmt, clippy, commit** `js: the database primitive, the authority checks and the writer scope of a call`.

---

## Stage E: the switch and the proof

### Task 14: The sync server runs server code; protocol 6; the thin slice's hook path goes

**Files:**
- Create: `crates/ferrobase-sync/tests/hooks.rs`; `example/server/index.ts`, `example/server/ferrobase-env.d.ts`, `example/server/ferrobase-fields.ts`
- Modify: `crates/ferrobase-sync/src/server.rs` (`Hub`, `Connection::write`), `protocol.rs` (`ErrorBody`, the versions), `test_support.rs` (the `hooks` parameter of each `start*` goes; `start_with_server_code`); each sync test that calls `start` (75 call sites: remove the argument) and `tests/write_keys.rs` (its `Counting` hook becomes a scripted `ServerCode`)
- Modify: `crates/ferrobase/src/lib.rs` (`serve`, the wait for its end with the future of the kept runtimes, `build_server` goes), `crates/ferrobase/tests/serve.rs` (the stop at kept runtimes), `build_command.rs`, `Cargo.toml`s; `client/src/protocol.ts`, `connection.ts`, `collection.ts`; `client/tests/protocol.test.ts`, `write-retry.test.ts`; `e2e/notes.spec.ts` only if it reads the old message text
- Delete: `crates/ferrobase/src/hooks.rs`, `crates/ferrobase-build/src/server_bundle.rs` (its `package_dirs` moves to where `schema_bundle.rs` needs it), `crates/ferrobase-build/tests/build.rs`'s tests of `defineHooks`, `crates/ferrobase-js/tests/hooks.rs`, `hook_rows.rs`, `example/packages/notes/server.ts`, `example/ferrobase-server.d.ts`; in the data core `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks`, `run_hook`, `WriteError::HookRejected`, `HookPanicked`; in `ferrobase-js` `HookRuntime`, `GLUE`, `HOOK_KEYS`

**Interfaces:**
- Consumes: `Pool::{start, attach, registrations}`, `PoolSettings::{write_runtimes, shared_threads, queue_limit}`, `PoolCounts` (Task 12; the shared threads of Task 12C start with the pool); `ferrobase_js::kept_runtimes_full()` (Task 12B); `ServerCode::{session, guard}`, `NoServerCode`, `Busy`; `Database::write_keyed_with(&Authority, Origin, Option<&WriteKey>, Vec<Op>, Option<Box<dyn HookSession>>) -> Result<Written, WriteError>`; `Database::stored_rows(&User, &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError>` (it takes the user); `Written { seq, records }` (`records` is empty for a replayed key); `WriteError::{field(), reason()}` and `WriteError::Taken { collection, fields }` (`field()` gives the field of a one-field index); `QueryError::Stopped`, `Database::close`, `Options::{durability, wal_ceiling}` (Task 11W); `Origin`; `build_server_module`, `load_build`. The sync server reaches a write runtime only through `ServerCode::session`: it names no kind of runtime, no `Lease` and no `Place`.
- **Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on a frame, on a gate, or on `wait_for_counts`; a check that passes because a step did not run is a failed check.
- Produces:

```rust
pub const PROTOCOL_VERSION: u32 = 6;  pub const MIN_PROTOCOL_VERSION: u32 = 6;
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody { pub code: String, pub message: String, #[serde(skip_serializing_if = "Option::is_none")] pub field: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub reason: Option<String> }
impl ErrorBody { pub fn new(code: &str, message: String) -> ErrorBody; pub fn of(error: &WriteError) -> ErrorBody; }
impl Hub { /** The server code of this hub. With none, a write runs no JS. */ pub fn attach_server_code(&self, code: Arc<dyn ServerCode>); }
// test_support
pub async fn start(schema_json: &str) -> TestServer;
pub async fn start_with_server_code(schema_json: &str, code: Arc<dyn ServerCode>) -> TestServer;
pub async fn start_with_pool(schema_json: &str, bundle: &str, settings: PoolSettings) -> (TestServer, Arc<Pool>);   // behind the feature `test-support`, which gets `dep:ferrobase-js`
```

- Client: `PROTOCOL_VERSION = 6`; `FerrobaseError` gets `readonly field?: string` and `readonly reason?: string`; `ServerErrorCode` loses `hook_rejected` and gets `rejected`, `server_error`, `server_busy` (`server_busy` is in the type already when Task 11W added it for a stopped read: then this task adds only the two others).

**Rules:**
- `Connection::write` (spec 8.4): make the request id (a ULID, `new_ulid`) and record it on the `write` span as `request_id`; `code.session(&ops)` inside `blocking` (it can wait); `Busy` → `server_busy`, not stored. With a session: read `old` with `Database::stored_rows(user, ids)` (pass the connection's user: a row that the user cannot read is `None`) for the update and delete ops (an id that an earlier op of the batch inserts gives `None`); `code.guard(…)`; a rejection ends the batch here and is stored with the write key (run `write_keyed_with` with the stored refusal: add `Database::store_refusal_for(user, key, ops, &error)` that stores a decided refusal under the key with the payload hash, so that the same key gives the same answer with no guard call; and before the guards, look the key up with `Database::stored_answer(user, key, &ops)`, which gives the stored answer of a repeat). Then `write_keyed_with(Authority::User(user), origin, Some(&key), ops, session)`.
- The lock order is a write runtime, then the writer: the session is taken before `write_keyed_with` sends the command.
- **A stopped read (Task 11W).** When `Database::stored_rows` gives `QueryError::Stopped`, the write fails with `server_busy`, which is not stored with the key.
- **A repeat of a keyed write (the ledger's note).** A replayed key gives `Written { records: [] }`: the key stores only the number. `Connection::write` must not read a record from a replay, and it runs no guard and no hook for a key whose answer is stored. A repeat that comes while the first attempt of the key is in the writer runs its guards again (it finds no stored answer yet); the writer commits the key one time, and the repeat runs no `before` hook (spec 9.1, a ruling of 2026-12-10).
- **`field` of a unique conflict (the ledger's note for protocol 6).** `ErrorBody::of` puts `field` for `WriteError::Taken` when `WriteError::field()` gives one (an index on one field); for an index on several fields it puts none.
- The wire (spec 14.2): the table of the spec, row by row. `ErrorBody::of`: `server_error` and `hook_timeout` and `server_busy` have their fixed messages; `rejected` has the app's message, `reason` and `field`; `invalid_row` has `field` when one field is at fault; an uncaught forbidden error is `rule_denied` with `this write is not permitted`. The full error of a server error is one `error` event in the `write` span, with `request_id`.
- `serve`: `load_build` gives the `Bundle`; `Pool::start(bundle, schema, PoolSettings::default())` before the database opens and before a migration runs (a bundle that fails stops the start, as today); `Options` has no `hooks`; `pool.attach(database)`; `hub.attach_server_code(pool)`. `Pool::start` starts the two kinds of thread. The orderly stop of Task 11W stays: on a signal, `serve` closes the database; it does not wait for a call of the pool. **The stop at kept runtimes (spec 7.4, row A6):** `serve` awaits `ferrobase_js::kept_runtimes_full()` beside its signals; when it resolves, `serve` makes the same orderly stop and then ends with a failure status (exit code 1), and the log has the `error` event `kept_runtimes_full` of the engine. `ferrobase build` loads the built module one time with `Pool::start` and `PoolSettings { write_runtimes: 1, shared_threads: 1, ..PoolSettings::default() }` (two loads, so the check of `registration_differs` has two tables) to check it, and drops the pool.
- `example/server/index.ts` is the smallest port of the old hook, so that the e2e suite is green at this commit; plan 2 gives the example its real server code:

```ts
import { hooks, reject } from 'ferrobase:server'

hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
})
```

- The two generated files of the example are written by `ferrobase types --app example` and committed.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/hooks.rs` (through real client frames; `start_with_pool`):

```rust
const BUNDLE: &str = r"
import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ user, values }) => {
    if (values.owner !== user.id) throw reject('forged_owner', 'The owner must be the caller', { field: 'owner' })
})
hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
    if (record.title === 'boom') throw new Error('secret detail')
})
";

#[tokio::test]
async fn a_rejection_has_the_shape_of_a_validation_error_and_a_throw_has_no_detail() {
    let (server, _pool) = start_with_pool(SCHEMA, BUNDLE, PoolSettings::default()).await;
    let mut alice = Client::connect(server.port, "alice").await;
    let rejected = alice.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": note("n1", "   ", "alice")}])).await;
    assert_eq!(rejected["error"], json!({"code": "rejected", "reason": "title_required", "message": "A note needs a title", "field": "title"}));
    let thrown = alice.write("w2", json!([{"op": "insert", "collection": "notes/notes", "row": note("n2", "boom", "alice")}])).await;
    assert_eq!(thrown["error"], json!({"code": "server_error", "message": "the server could not do this write"}));
    let forged = alice.write("w3", json!([{"op": "insert", "collection": "notes/notes", "row": note("n3", "x", "bob")}])).await;
    assert_eq!(forged["error"]["reason"], "forged_owner");
    let good = alice.write("w4", json!([{"op": "insert", "collection": "notes/notes", "row": note("n4", "  hi  ", "alice")}])).await;
    assert_eq!(good["ok"], true);
    assert_eq!(server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap()[&test_id("n4")]["title"], "hi");
}
```

  - `a_stored_rejection_answers_a_repeat_with_no_hook_call` (`write_runtimes: 1`, so that each hook call is on one runtime; the bundle counts its calls in a module variable and puts the count in the message: the repeat has the same message; then a write with a new key is rejected with the next count, which proves that a second run changes the message); the same for a guard's rejection.
  - `a_server_error_a_timeout_and_busy_are_not_stored` — the hook logs one event `ran` at its start (`log.info`), and the test counts these events in its capture: a time-out recreates the runtime, so a module variable cannot count the runs. After each of the three refusals, the same key again gives the same code, and the count of `ran` events went up by 1 for the server error and for the time-out (for `server_busy` no hook runs: the test asserts that the write got a session at its repeat, with the runtimes free again, and committed).
  - `a_guard_runs_before_the_row_rule` — bob updates alice's note: the guard's rejection comes, not `rule_denied`.
  - `a_guard_gets_old_and_null_for_a_row_that_the_batch_makes`.
  - `a_batch_with_no_hooked_collection_takes_no_runtime` — with each write runtime held by a gate, a write to `notes/authors` (no hook, and the bundle has no `beforeCommit` hook) commits.
  - `back_pressure` (spec 16.2): `write_runtimes: 2`, `queue_limit: 1`; a gate holds one transaction in a `before` hook; 2 write sessions hold the 2 write runtimes (one in the hook, one waits for the writer); the third waits in the queue (`wait_for_counts(|c| c.waiting_sessions == 1)`); the fourth gets `server_busy` at once; a write with no hook commits after the gate opens; `_writes` holds no row with the code `server_busy` (read with `with_writer`).
  - `a_repeat_of_a_keyed_write_answers_with_no_records_and_no_hook_call`: `write_runtimes: 1`; a keyed insert whose hook counts its calls in a module variable and writes the count into the title; the same frame again: `ok` with the same `seq`; the stored title is still `1`; a third write with a new key gets the title `2` (the hook did not run for the repeat).
  - `a_unique_conflict_of_one_field_names_its_field`: a schema with a unique index on one field and one on two fields; a second insert with a taken value of the first gets `conflict` with `field`; of the second, `conflict` with no `field`, and a message that lists the two fields.
  - `an_older_client_gets_unsupported_protocol` (`Client::connect_with_protocol(port, "alice", 5)`).
  - `invalid_row_names_its_field`.
  - `serve_stops_in_order_with_a_failure_status_when_the_kept_runtimes_are_full` (`crates/ferrobase/tests/serve.rs`; spec 7.4, row A6): the wait of `serve` for its end is one function of `crates/ferrobase/src/lib.rs` that takes the future of the signals and the future of the kept runtimes (`serve` gives it `ferrobase_js::kept_runtimes_full()`). The test starts a server in the process with a future of its own in that place (a `tokio::sync::Notify` that the test wakes), writes one row, and wakes it: the server ends with the result that `main` maps to exit code 1; the database closed clean (the row `open` of `_meta` is absent, as in the test of Task 11W for a signal), and a new start on the same directory keeps the database id. Before the change: the function takes no second future, and the test does not compile. Mutation: the future is not awaited → the server does not end, and the test's wait on the end fails at its hang guard.
  - A source test, `the_thin_slices_hook_path_is_gone`: none of `HooksFactory`, `NoHooks`, `HookRuntime`, `defineHooks`, `__ferrobaseHooks`, `hook_rejected`, `HookPanicked` is in a `.rs`, `.ts` or `.js` file under `crates/`, `client/src`, `example/` (walk the tree; assert that the walk saw more than 100 files; `docs/` is not walked).
  - Client (`client/tests/protocol.test.ts`): a `writeResult` with `field` and `reason` gives a `FerrobaseError` with them; `write-retry.test.ts`: `server_busy`, `hook_timeout` and `server_error` are sent again with the same key, and `rejected` is not (read the file first: follow the list of codes that it retries today).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase-sync --features test-support --test hooks` — Expected: a compile error (`start_with_pool` does not exist).
- [ ] **Step 3: Implement**, in this order: `protocol.rs` and the client; `Hub::attach_server_code` and `Connection::write`; `test_support`; `serve` and `build_command`; the example; then the deletions, with the mechanical change of each `start(…)` call.
- [ ] **Step 4: Run all suites.**

Run: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`; `cd example && pnpm exec tsc --noEmit`; `cd e2e && FERROBASE_E2E_PORT=4300 pnpm exec playwright test`
Expected: all pass. The e2e test of the empty title reads the new message `A note needs a title`.
- [ ] **Step 5: fmt, clippy, commit** `sync: client writes run guards and hooks on the pool; protocol 6; the thin slice's hook runtime is removed`.

### Task 15: The proof of one rule path, of the authorizer, and of the filters

**Files:**
- Create: `crates/ferrobase/tests/authority_property.rs`, `crates/ferrobase/tests/server_sql.rs`, `crates/ferrobase/tests/server_filters.rs`, `crates/ferrobase/tests/fixtures/authority/server/index.ts` (and its two generated files)
- Modify: `crates/ferrobase/Cargo.toml` (dev-dependencies: `proptest`, `ferrobase-js` with `test-support`)

**Interfaces:**
- Consumes: `start_with_pool`, `Client`, `build_server_module`, the generators of `crates/ferrobase-sync/tests/support/notes_strategies.rs` and of `crates/ferrobase-data/tests/expr_differential.rs` (read them; the rule and row generators that exist are used again by `#[path]` include, as `tests/support` files are used today).
- Produces: no production code. If a test of this task fails, the fix is in the task that owns the code, at the root cause; this task does not weaken a test.

**The property (the owner's emphasis):** for random rules, rows, users and operations, `db.as(user)` gives exactly what a client of that user gets through sync, and `can` agrees with both.

**Rules of the test:**
- One compiled schema for each case: a collection `items` with three scalar fields, one nullable relation to `users`, a `secret` field with a field read rule and a field write rule, and row rules (`read`, `create`, `update`, `delete`) that the generator draws from: owner equals the user, a role test, a comparison of two fields, `isNull`, `not`, `and`/`or` of these, a missing rule, and one `exists` on a `members` collection. The generator of `expr_differential.rs` makes the trees; the schema JSON is made from the tree with `write_condition`.
- Users: three, with the roles `member`, `member`, `admin`. Rows: 0 to 6, seeded with full authority.
- **Test rules:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep; a test waits on a frame or on the result of `Pool::run_for_tests`; a check that passes because a step did not run is a failed check (the tally below).
- The server bundle is one fixed module for all cases (the schema changes, the code does not). It defines one job, `check`, which the test runs with `Pool::run_for_tests("check", input) -> Result<String, CallError>` (Task 12C). The job runs on a shared thread; its `db.transaction` takes a server session when the bundle has a hook (Tasks 12D and 13; the owner permits `db.transaction` there: spec 18.1, Q3). The bundle also has one guard on `app/items` that rejects a `create` whose `note` field is the text `guarded`, so that the guards of a `db.as(user)` write outside a transaction are in the comparison. The job's function takes its payload `{ user, operation, id, record, set, filter }` and returns `{ find, get, write, can }`: `find` is the ids and the full records of `db.as(user).find('app/items', { where: filter })`; `get` is `db.as(user).get`; `can` is `await can(user, operation, 'app/items', record, set)`; `write` is `'ok'` or the error code of `db.as(user).create/update/delete`, run inside `db.transaction` that the function then rolls back by a throw, so that the state is the same for the client's turn.
- For each case and each user: (1) the client subscribes with the same `where` and gets a snapshot: its rows equal `find` (the same ids, the same fields, the same values: a hidden field is absent in both); (2) the client sends the same op as a `write` frame: `ok` or its error code equals `write`; (3) `can` is true exactly when the two writes passed, for the ops whose only possible refusal is a rule (the generator makes type-valid rows with existing relation targets; a case that fails with a code other than `rule_denied` on the two sides is counted and must agree on the code); (4) `can(user, 'read', …)` is true exactly when the row is in the client's snapshot with an empty filter.
- 256 cases in CI (`PROPTEST_CASES` is not read: the count is in the test). The test counts, over all cases, the ops that passed and the ops that were denied, for each of the three operations, and asserts that each of the six counts is above 0: a generator that only denies proves nothing.
- A failure prints the schema JSON, the rows, the user, the op and the two results. A regression file is committed.
- Mutation that must make it fail (name it in the test's doc comment; the implementer applies each one time by hand, sees the failure, and reverts): (a) `authorize_update` skips the check on the merged row; (b) `find_on` passes `Authority::Full` for a user; (c) `check_on` returns `true` for a missing rule; (d) `project_row` hides no field for `Authority::User`; (e) `serve_outside` does not call `ServerCode::guard` for a `db.as(user)` write outside a transaction → the server side passes a write that the client side gets `rejected`. For (e) the job has a second mode: with `outside: true` in its payload it runs the write with no `db.transaction` (the test then removes the row with a full-authority write), and the generator makes that mode and the `guarded` text in some cases; the tally counts the cases where the guard rejected, and asserts that the count is above 0.

- [ ] **Step 1: Write `authority_property.rs`.** The core of the comparison:

```rust
/// What one side saw for one op of one user.
#[derive(Debug, PartialEq)]
struct Seen { rows: BTreeMap<String, serde_json::Value>, write: String, }

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]
    #[test]
    fn db_as_user_gives_exactly_what_a_client_of_that_user_gets(case in case_strategy()) {
        let outcome = RUNTIME.block_on(async {
            let (server, pool) = start_with_pool(&case.schema_json, bundle(), PoolSettings::default()).await;
            seed(&server, &case.rows);
            let mut tally = Tally::default();
            for user in &case.users {
                let from_server = server_side(&pool, user, &case).await;          // Pool::run_for_tests
                let mut client = Client::connect(server.port, &user.name).await;
                let from_client = client_side(&mut client, &case).await;          // sub + write frames
                prop_assert_eq!(&from_server.seen, &from_client, "user {} op {:?}\nschema {}", user.name, case.op, case.schema_json);
                let passed = from_client.write == "ok";
                if from_client.write == "ok" || from_client.write == "rule_denied" {
                    prop_assert_eq!(from_server.can, passed, "can disagrees with the write");
                }
                prop_assert_eq!(from_server.can_read, from_client.rows.contains_key(&case.op.id()) , "can(read) disagrees with the snapshot");
                tally.count(case.op.operation(), passed);
            }
            Ok(tally)
        })?;
        TALLY.lock().unwrap().add(outcome);
    }
}

/// Runs after the property: each operation was allowed in some case and denied in some case.
#[test]
fn zz_the_generator_made_allowed_and_denied_writes_of_each_operation() {
    let tally = TALLY.lock().unwrap();
    for (operation, (allowed, denied)) in tally.by_operation() {
        assert!(allowed > 0 && denied > 0, "{operation}: {allowed} allowed, {denied} denied");
    }
}
```

  The second test must not depend on the test order of the harness: put the two in one `#[test]` function (run the `TestRunner` by hand with `proptest::test_runner::TestRunner::new(config).run(&case_strategy(), |case| …)`, then assert the tally). Write it in that form; the block above shows the comparison.

- [ ] **Step 2: Write `server_sql.rs`** (the authorizer through the JS API and a real bundle, spec 15.2): the fixture's `server/index.ts` has a test entry that runs `db.sql` with a template chosen by a number (the forbidden statements of Task 10 are constants of the fixture file: a template cannot come from a variable, which is the point). Tests: `full_authority_raw_sql_cannot_touch_a_server_table_ddl_or_a_pragma` (each of the 22 statements gives `forbidden_sql`; the dump of the database is equal before and after; assert the count 22); `the_same_inside_db_transaction_and_inside_a_before_hook`; `a_raw_write_reaches_a_subscription` (a client with a `sub` gets the `change` frame of a raw `UPDATE`) and `fires_no_hook`; `db_sql_with_a_string_throws`; `db_as_user_has_no_sql`.

- [ ] **Step 3: Write `server_filters.rs`** (spec 16.2, "Filters"): for 128 generated filters (the generator of `expr_differential.rs`, without `_user`): the builder form and the JSON form give the same records through `db.find`, and the same records as a client's `sub` with that `where` for the same user. Each row of the table in section 2 of the null logic spec gives no match through `db.find`, with full authority and with `db.as(user)` (read the vectors of `crates/ferrobase-data/tests/fixtures/null_vectors.json`; assert that the file has vectors whose `truth` is `null`, and use those). A null literal in each of the six comparisons and in a list is refused with `invalid_expression` and the hint, in the two forms. The builder form reaches the server as the fixture's code: the fixture has one entry that builds the filter from a small description (`{ op, field, value }` trees) with the real functions of `@ferrobase/client/filter`.

- [ ] **Step 4: Run.**

Run: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p ferrobase --test authority_property --test server_sql --test server_filters`
Expected: PASS. Then apply each of the five mutations of the property one time: each must fail the property. Write the five results in the commit message body. Revert each.

- [ ] **Step 5: fmt, clippy, commit** `tests: db.as(user) equals a client of that user; raw SQL stays out of the server's tables`.

---

## After the last task

1. Run the whole proof one time, in this order, and keep the output: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets <features> -- -D warnings`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; in `client/`: `pnpm exec vitest run` and `pnpm exec tsc --noEmit`; in `example/`: `pnpm exec tsc --noEmit`; in `e2e/`: `FERROBASE_E2E_PORT=4300 pnpm exec playwright test` and the prebuilt config.
2. Check the state that D1 names: a bundle with an `after` hook and a job loads; the `after` hook does not run; `jobs.enqueue` throws `unavailable_here`. Write these three facts at the top of plan 2's first task as "the base".
3. Do not edit `README.md` in this plan: plan 2's last task writes the documents for all of part 3a. The exception is a sentence of the README that a test of `crates/ferrobase/tests/readme.rs` checks and that Task 14 made false: fix that sentence in Task 14.
4. Report to the owner: the commits, the numbers of Task 1 and the chosen model, the facts of Task 12A, the facts and the numbers of the facts file, section 13, the numbers of Task 12C (the cost of a runtime for a call) with the owner's answer for the two provisional defaults, the count of `kept_runtimes()` in each test run (it must be 0 outside the tests that make a leftover), each decision of this plan that an implementer had to change, each ruling of spec section 18.1 that the build showed to be wrong, and each fact of Task 1 that was false.
5. Start plan 2.

## Self-review record

- **Spec coverage:** the table "Where each part of the spec is" has each section of the spec from 5 to 16 and section 21. The sections that plan 2 owns are named there.
- **Placeholders:** none. Each test is named with its inputs and its expected result; the tests that carry a decision are written out.
- **Types:** `HookSession::call(&mut self, HookCall, &mut dyn TxServer, Instant)` and `TxServer::serve(&mut self, TxRequest, &mut dyn HookSession)` are the same in Tasks 7, 8, 9, 12 and 13. `Database::write_keyed_with` has one signature in Tasks 7, 13 and 14. `Limit` has six values in Tasks 7, 8, 9 and 12. `ErrorBody` has four fields in Task 14 and in the client.
- **Review Focus:** each of the five lines has a test: P7 (Task 12), J9, J10, J11, J12 (Task 13).

### Self-review of 2026-12-07 (the hybrid, and the writer)

Made after Tasks 11W to 15 were written again. What the review checked, and what it found and corrected:

- **Each requirement of the changed spec has a task.** The table "Where each part of the spec is" has rows for 7.1 to 7.5, 8.2, 8.4, 8.5, 8.10 and 18.1. Each row of spec 18.1 (A, Q1 to Q26, W1 to W9, X1 to X3) names its task there, or says "no code". Each new line of spec 16.1 has a test: the engine facts (12A), module state on the two kinds (N1, P1, H9), the loop of a job (N5, H5), the memory limit of a job (N7, H4), a deadline that passes while another call runs (N6), the queues (P3, P4, V2, V4, V5, H7), server sessions (J15, J16, J17, J18, J7b), the watchdog (H10). Each line of "the writer and the disk" of spec 16.2 has a test in Task 11W. The four new rows of spec 16.4 are tests F9 to F12 of plan 2, Task 10; the row "a stop that was not clean" is U3 and the `serve` test of Task 11W.
- **Each name of a later task equals the name that an earlier task produces.** Checked by the section "Pre-flight scan", part B. Found and corrected: (1) Task 12's first text created `tests/support/mod.rs`, which Task 12B needs first (A12); (2) the drafts gave section 11 of the facts file to Task 12A, but the writer measurement has it (A19); (3) Task 13 named `client/src/filter.ts`, which only exports names since the fix of Task 2 (A20); (4) the deadline of `HookSession::call` is on the real clock and `CallStart::deadline` is on the timer's clock (B17); (5) `__test.request('update')` of test P7 did not exist in the engine's test object (B25); (6) test N12 of the draft counted the loads of an idle context wrong (the count is 3; the text says why); (7) test H8 of the draft counted loads across a thread that ends: it uses a flag of the test now; (8) `JobSettings` had a default that needs `PoolSettings` (B40); (9) the draft's Task 12A measured the load of a context with `rquickjs` alone: the owner asked for the measurement in the task that builds the shared threads, with the real engine, so it is Step 5 of Task 12C (now the cost of a runtime for a call); (10) three tests of Task 14 counted hook runs in a module variable with more than one write runtime, or over a recreation: the count could stay the same though the hook ran again, so the check could pass for the wrong reason. They now use one write runtime, or count log events.
- **The four conflicts that were in the plans before the hybrid** have their rulings: B2 (`CallTarget`, `Place::run`), B32 (an enqueue is a change), B33 (the job context), B11 (`ServerCodeSettings`).
- **The notes of the ledger** are in the tasks that own them: the log budget for each call (12B, N9); a runtime whose thread ended is started again (12, P8; 12C, H8); a call that runs is stopped before the join (12B, N14; 12, P9); `started.recv()` with no time-out (13, J21); `abandoned_threads()` (12C); `stored_rows` takes the user (12, 13, 14); a replay gives empty `Written.records` (14); the `field` key of a `writeResult` error (14).
- **Placeholders:** none in Tasks 11W to 15. Each test has its name, its inputs, its expected result, and for a test that carries a decision its mutation. Each step that runs a command has the command with the Cargo environment of the project. A search of the text of those tasks for "TBD", "similar to" and "edge case" finds nothing.
- **The engine patch** (on hold): no task consumes it. The behaviour without it is in Task 12B (the stop flag and the turn limit do not end a native loop) and Task 12C (the watchdog abandons the thread).
- **What the review could not prove from the documents:** that `rquickjs` can do what Task 12A tests (that task is the proof); the facts of SQLite of Task 11W, Step 1 (that step is the proof); that a small bridge thread for the events of each shared runtime adds no lost wake-up (test N13 covers the engine side; H2 to H6 cover the pool side).
- **Written again on 2026-12-07 for a runtime for each call (Tasks 12B, 12C, 12D; parts of 12, 13 and 14).** Checked: the engine interface of Task 12B has the names that Tasks 12, 12C, 12D and 13 consume (B44); each setting has one name in the spec (section 13), in `PoolSettings` and in the tests (B41); no test expects `Recreated("out_of_memory")` (B42); each test that makes a kept runtime runs in a child process, because `kept_runtimes()` is one count for a process; Task 14 has the stop at `kept_runtimes_full`, and its test. Not proved from the documents: that the drop of a runtime after a panic in a native is safe (the plan forgets the runtimes of that thread); that a guard by `obj_count` sees each kind of leftover (the facts file proves it for a resolve function that Rust holds; K1 to K5 prove it for the leftover of `__test.leak()`).
