# JS Runtime Part 3a, Plan 1 of 2: Pool, Bundle, Database Primitive, In-Transaction Hooks

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**This plan is the first of two.** Part 3a has 26 tasks, which is too many for one plan. The seam is the commit: plan 1 ends with a server that runs `guard`, `before` and `beforeCommit` hooks on a runtime pool, with the database primitive, the authority checks and protocol version 6. Plan 2 (`docs/plans/2026-12-06-js-runtime-3a-part2.md`) adds all that runs after a commit or outside a write: `after` hooks, jobs, the log, stack traces, the settings, the swap, the example app, the fixture app, the fault tests and the documents. Plan 2 starts only when each task of plan 1 is merged.

**Goal:** Package server code in `<app>/server/` runs in a pool of QuickJS runtimes, reads and writes the database through `db` with full authority or with the rules of a user, and changes or rejects a client's write inside its transaction.

**Architecture:** `ferrobase build` bundles `<app>/server/index.ts` into one ES module in the build output, under the build id. `ferrobase-js` gets a pool: one OS thread for each runtime, a mailbox, limits, and a `Lease` that implements the trait `HookSession` of `ferrobase-data`. JS never runs on the writer thread: the writer sends a hook call to the lease and serves the database requests of that hook on the open transaction (`TxServer`) until the result comes. The rule checks of `db.as(user)`, `can` and `authorize` are the three functions `authorize_insert`, `authorize_update` and `authorize_delete`, which `apply` calls for a client's write.

**Tech Stack:** Rust 1.100.1 (edition 2024), rquickjs =0.15.0 (features decided by Task 1), rusqlite 0.37 (bundled SQLite; `preupdate_hook`, which turns on `hooks`), rolldown =1.3.2, oxc_sourcemap =9.0.0, tokio 1, tracing 0.1, proptest; TypeScript, vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-06-js-runtime-3-design.md` (binding; an executor reads all of it). Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 6. The null rules: `docs/specs/2026-12-04-null-three-valued-logic-design.md`.

## Global Constraints

- Work in the worktree that the runner names (the plan was written in `/Users/nas/code/ferrobase-sp3`). Use absolute paths. Do not touch a different `/Users/nas/code/ferrobase*` directory or `/Users/nas/code/tinycld`. The instruction files of TinyCld do not apply. `/Users/nas/code/omnidoc` is read-only.
- **The base is the code after the merge of `null-logic`.** The first step of Task 1 checks it: `PROTOCOL_VERSION` is 5 (`crates/ferrobase-sync/src/protocol.rs`) and `FORMAT_VERSION` is 4 (`crates/ferrobase-data/src/schema.rs`). If not, STOP and report. Part 3a takes protocol version 6. It does not change the format of the compiled schema.
- Each Cargo command is `CARGO_HOME=$HOME/code/vendor/cargo cargo …`. Do not set `RUSTFLAGS`.
- Use pnpm or npm only. Never use Bun. Start no container. No Node, Bun or Deno in the build path or in the server.
- Playwright runs with `FERROBASE_E2E_PORT=4300`.
- Test first: each task writes its failing tests, sees them fail, and then writes the code.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time-out, a serial run or a skip. Do not ask if a failure is older than the task.
- No test asserts an upper bound on elapsed time. No test polls with a deadline. A test waits on an event: a frame, a `commit` of a known number, a gate that the test opens, a log event, a channel message. A time limit is tested with a small setting and with code that never ends.
- A check that passes because a step did not run is a failed check. A test that reads a fixture, a list or a set of generated cases asserts that it is not empty. A scripted hook counts its calls, and the test asserts the count.
- SQL text is never built from a variable value. Bind each value. An identifier in SQL text comes only from a validated schema name or a constant. The text of `db.sql` is the constant parts of the app's template, joined with `?` markers by Rust; a value never goes into it.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path. Workspace lints stay: `unsafe_code = "forbid"`, `missing_docs`, pedantic clippy. Each public item has a doc comment.
- Each new error variant gets its code in the `code()` function of its type (no catch-all arm).
- A span and an event of the runtime hold names, ids, counts and codes, never a field value of a record.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- The last commands of each task: `cargo test` for the crates that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`. A task that touches `client/` also runs `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`, after `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase` when a Rust file changed. Each must pass.
- Ids in tests are ULIDs: `test_id("name")` (Rust), `testId('name')` (TypeScript).
- TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Documents, comments and messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. Small commits. Do not push. An implementer dispatches no subagent.

## Decisions of this plan

Each decision is the owner's to overturn. "Cost" is the effect if the decision is wrong.

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| D1 | Part 3a is two plan files. Between the plans, `after` hooks and `jobs.define` register and pass the checks, an `after` hook does not run, and `jobs.enqueue` throws `unavailable_here`. No build of that state is released. | 26 tasks. The seam is the commit: plan 1 is all that runs before it. | Plan 2 cannot start early. |
| D2 | The harness of Task 1 is `crates/ferrobase-js/examples/pool_model/`. It has its own small writer thread on `rusqlite` (a dev-dependency of the example) and 16 tokio tasks in the place of 16 sockets. It measures from the send of a write to its result, with no WebSocket. The last task of plan 2 deletes it. | Spec 7.8 puts the small models in `ferrobase-js`. The write path with sessions does not exist before Task 7, and the socket cost is the same in the two models. | The numbers of subject 1 are lower than those of a real server by the same amount for the two models. The criteria compare ratios. |
| D3 | The old hook path stays until Task 14. `apply` runs the old `Hooks` call and then the new `before` hooks. `build_server_bundle` (IIFE) stays beside the new `build_server_module`. Task 14 removes `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks`, `HookRuntime`, `crates/ferrobase/src/hooks.rs`, `defineHooks` and `packages/*/server.ts`. | The tree builds and each suite is green after each task. The example's title hook works at each commit. | Seven tasks carry two hook paths. Task 14 has a test that greps for each removed name. |
| D4 | The public query functions of `Database` that only the sync server calls keep their `&User` parameter. The inner functions (`condition`, `project_row`, `Collection::check_filter`, `apply`) take `&Authority`. Server code reads through two new functions, `get_record` and `find_records`, which take `&Authority` and use the same `condition`. | Spec 10.2 wants one code path for the rule, which is `condition`. A change of each `query_*` signature touches about 75 call sites and proves nothing more. | A later reader of spec 8.3 looks for `Authority` in `query_ordered`. The doc comment of `condition` names this decision. |
| D5 | `db.find` reads exactly `limit` rows (a plain `LIMIT`), in the order of `orderBy`, then `id`. It does not extend the result through ties, as the window of a `sub` does. `limit` is 1 to 10,000. | Server code asks for a row count ("the two newest"). A window with ties is for a live view. | A caller that pages by a field with ties must add `id` to the cursor. Spec 6.3 gives the page form with `id`. |
| D6 | An argument of a primitive that has the wrong JavaScript type (a number for a collection, an `orderBy` that is not an array) throws a `TypeError` with the name of the primitive and of the argument. It is not a `FerrobaseError`. | Spec 14.1 has no code for it, and it is a defect of the code, not a state of the data. | A hook that sorts errors by `code` sees `undefined` for it. |
| D7 | The table `_writes` gets the columns `field` and `reason`. A data directory with the old shape is refused at open with `OpenError::OldDataDirectory`, as `_tombstones` is today. | A stored `rejected` must give the same answer again, with `reason` and `field` (spec 16.2). | A developer deletes a local data directory one time. |
| D8 | A record crosses the thread border as JSON text, as today. The JS half of `ferrobase:server` is one fixed script, `crates/ferrobase-js/src/server_module.js`. Each primitive is one native function that takes one JSON text and returns a Promise of one JSON text. | No value becomes script text, and the native function cannot throw on a value type. | One JSON encode and decode for each request. Task 1 measures it (risk 4). |
| D9 | Tests that need a built TypeScript bundle are in `crates/ferrobase/tests/` (that crate depends on the build crate). Tests of the pool in `crates/ferrobase-js/tests/` load an ES module that is written by hand in the test. | `ferrobase-js` and `ferrobase-sync` must not depend on Rolldown: the CI part `sync` would build it. | None. |
| D10 | New code of the data core is in new files: `session.rs` (the traits and their types), `authority.rs` (`Authority`, `authorize_*`, `check`), `tx.rs` (`TxScope`, the transaction command), `raw_sql.rs` (the authorizer, the progress handler, the raw statement), `server_read.rs` (`get_record`, `find_records`). `database.rs` keeps `apply` and the writer loop and is not split. | `database.rs` has 3,576 lines. A split of it is a different change. | None. |
| D11 | The share of the runtimes that only write sessions can take (spec 7.8) is a field of `PoolSettings` from Task 12, with the default 0. The default after Task 1 is open: the owner's decision. Task 1 found that the write share keeps write sessions free of `server_busy`, but under constant write load the queue of spec 7.5 starves the other calls (the facts file, section 3.1). | The task list is then valid for the two results of model (a). | None. |
| D12 | The primitives of `ferrobase:server` are not frozen against the app: server code is trusted (spec 15.1). The module object is frozen, so a wrong assignment (`db.get = …`) throws. | Spec 7.3: nothing is isolated between two calls on one runtime. | None. |

## Review Focus

Each line names an input that the spec implies and that no proof of spec section 16 covers. The task in brackets has its test.

1. **A hook that starts a database call and does not await it.** `ctx.db.update(…)` with no `await`, then the hook returns. The write of the floating promise is not stored after the call ended, the batch result does not depend on thread timing, and the log has the `warn` event `floating_promise`. [Task 12, test P7]
2. **A hook in the style of the thin slice.** `return { ...record, title }` in a `before` hook: the write fails with `server_error`, no row is stored, and the `error` event names the hook and says "change `record` in place". [Task 13, test J9]
3. **A value that JSON or the schema cannot hold.** A hook sets a field to `undefined`, to `NaN`, to a `Date` object or to 2^53 + 1: the write fails with `invalid_row` and `field`. It is never stored as null. [Task 13, test J10]
4. **A hook that catches the error of a database call and goes on.** `try { await ctx.db.as(user).update(…) } catch {}` gets `rule_denied`; the transaction is still usable, the hook's later write is stored, and the batch commits. [Task 13, test J11]
5. **A read in a hook sees the batch so far.** In a batch of two inserts, the `before` hook of the second finds the first with `ctx.db.find`, and does not find its own record. [Task 13, test J12]

## If the owner chooses model (b)

The working assumption is model (a). Task 1 ends with the owner's choice. The task list is valid for the two models. Under model (b), these tasks change, and no other:

| Task | Under model (a) | Under model (b) |
|---|---|---|
| 11 | One context for each runtime. The runtime thread knows its one top-level call | The mechanism that Task 1 proved for criterion 1 (an own context for each call, or handles only). `RuntimeThread` holds a map from the call id to its state |
| 12 | A lease is a whole runtime. The queue gives a free runtime. A cut call recreates the runtime, and no other call fails | A lease is one place on a runtime (`PoolSettings::runtime_calls`). The queue gives the runtime with the fewest calls. A recreation ends each call of the runtime: tests P4 and P5 also assert the stated result for the other calls (a client write is not stored; its retry runs). A write session shares a runtime with other calls only if criterion 2 passed |
| 13 | The writer scope is a state of the runtime | The writer scope is a state of the call. Test J7 runs two calls at one time on one runtime, one in the scope and one not |
| Plan 2, Tasks 1, 3, 4, 6, 10 | See plan 2 | See plan 2 |

Tasks 2 to 10, 14 and 15 do not change: the traits `HookSession`, `TxServer` and `ServerCode`, the API of section 6 and the errors are the same in the two models (spec 7.8).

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
| 12 | `crates/ferrobase-js/src/{pool.rs,lease.rs,queue.rs}`; `crates/ferrobase-js/tests/{pool.rs,limits.rs}`, `tests/support/mod.rs` | `crates/ferrobase-js/src/runtime.rs`, `lib.rs` |
| 13 | `crates/ferrobase-js/src/primitives.rs`; `crates/ferrobase-js/tests/primitives.rs` | `crates/ferrobase-js/src/server_module.js`, `runtime.rs`, `lease.rs`, `pool.rs` |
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
| `Bundle`, `LoadError`, `Registrations`, `Registration`, `RuntimeThread` | Task 11 | 12, 13; plan 2 |
| `Pool`, `PoolSettings`, `PoolError`, `Lease`, `Class`, `Pool::attach` | Task 12 | 13, 14, 15; plan 2 |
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
| 7.1 to 7.5 (the pool) | 11, 12. The `after` class and the job class of the queue: the order of the three classes is in 12; their callers are in plan 2 |
| 7.6, 7.7 (the swap, `settled`) | plan 2 |
| 7.8 (the pool model) | 1 |
| 8.1 to 8.4, 8.7, 8.8 (the write path, limits, depth) | 7 |
| 8.5 (an explicit transaction) | 8 |
| 8.6 (the writer scope) | 13 |
| 8.9 (guards, back-pressure) | 12 (queue), 14 (guards, back-pressure through the server) |
| 9.1 (`guard`) | 7 (inside a transaction), 12 (`Pool::guard`), 14 (a client batch) |
| 9.2 (`before`) | 7, 13 |
| 9.3 (`beforeCommit`) | 9 |
| 9.4 (`after`) | plan 2 |
| 9.5 (order) | 7, 9 |
| 10 (the database primitive in Rust) | 6, 8, 9, 10 |
| 11, 12 (jobs, logging) | plan 2. The JS `log` and `console` make plain `tracing` events from Task 11 |
| 13 (settings) | `HookLimits` in 7, `PoolSettings` in 12; the flags of `serve` in plan 2 |
| 14 (errors and codes) | 7 (`WriteError`), 13 (`FerrobaseError` in JS), 14 (the wire, the client) |
| 15 (security) | 3 (the bundle), 4 (never served), 10 and 15 (the authorizer), 15 (the proof of one rule path) |
| 16.1 | 11, 12; the swap and the source map in plan 2 |
| 16.2 | 7, 8, 9, 10, 14, 15 |
| 16.3, 16.4, 16.5 | plan 2; the build fixtures of 16.3 in 3 and 5 |
| 21 (risks) | 1 (all), and again where the code is: 2 (risk 8), 3 (risk 7) |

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
CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets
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

Tasks 11 to 13 start after the owner's answer to Task 1. They are written for model (a); the section "If the owner chooses model (b)" says what changes.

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

**Under model (b):** see the table at the top.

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

### Task 12: The pool: leases, the queue, limits and recreation

**Files:**
- Create: `crates/ferrobase-js/src/pool.rs`, `lease.rs`, `queue.rs`; `crates/ferrobase-js/tests/pool.rs`, `tests/limits.rs`, `tests/support/mod.rs` (a scripted `TxServer`, gates)
- Modify: `crates/ferrobase-js/src/runtime.rs` (the call message, the idle check), `lib.rs`

**Interfaces:**
- Consumes: `RuntimeThread`, `Registrations`, `Bundle` (Task 11); `HookSession`, `HookCall`, `HookReply`, `HookError`, `TxServer`, `TxRequest`, `TxReply`, `ServerCode`, `Busy`, `HookLimits` (Task 7).
- Produces:

```rust
#[derive(Debug, Clone)]
pub struct PoolSettings {
    pub size: usize,                 // CPU cores, at least 2
    pub runtime: RuntimeSettings,
    pub call_limit: Duration,        // 10 s: after hook, job step
    pub queue_limit: usize,          // 1,000 waiting write sessions
    pub queue_wait: Duration,        // 5 s
    pub after_backlog: usize,        // 10,000
    pub write_share: usize,          // runtimes that only write sessions take (D11)
    pub guard_limits: HookLimits,    // `guard` for one op, `transaction` for the guards of one batch
}
impl Default for PoolSettings
#[derive(Debug, thiserror::Error)] pub enum PoolError { Load(#[from] LoadError), Spawn(std::io::Error) }
/// The class of a call in the queue, served in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class { Write, After, Job }
pub struct Pool { /* … */ }
impl Pool {
    /// Loads `bundle` into `settings.size` runtimes and checks the table against `schema`. Each runtime must give the same table.
    pub fn start(bundle: Bundle, schema: Arc<Schema>, settings: PoolSettings) -> Result<Arc<Pool>, PoolError>;
    /// Gives the pool the database that its primitives use outside a transaction, and that `guard` reads.
    pub fn attach(&self, database: Arc<Database>);
    pub fn registrations(&self) -> Arc<Registrations>;
    /// Takes a runtime for a call of `class`. A write session waits at most `queue_wait`; `Busy` beyond the queue limit or the wait.
    pub fn lease(self: &Arc<Self>, class: Class) -> Result<Lease, Busy>;
    /// For tests and for the log: free runtimes, waiting sessions, recreations so far.
    pub fn counts(&self) -> PoolCounts;
}
impl ServerCode for Pool
/// One runtime, held for one top-level call or one transaction. Dropping it frees the runtime.
pub struct Lease { /* … */ }
impl HookSession for Lease
impl Lease { /** A second handle to the same runtime, for the hooks of a write that the call on this runtime makes (spec 8.4). */ pub fn nested(&self) -> Lease; }
```

**Rules:**
- `Pool::start` loads each runtime; a load failure or a refused table fails the start. Two runtimes with different raw tables: `LoadError::RegistrationDiffers`.
- `Lease::call` (spec 8.3): send the call (kind, index, the input as JSON text, the origin, the deadline) to the runtime's mailbox; loop on the reply channel with `recv_timeout(deadline − now)`: a `TxRequest` of the hook → `tx.serve(request, self)` → send the reply back; the hook's result ends the loop; a time-out ends it with `HookError::Timeout`. The loop does not wait for the JS to stop.
- On the runtime thread, a call: push the deadline to the shared list, call the function by index with the context object, drive the job queue until the call's promise settles, pop the deadline. **The wake-up (Task 1).** `rquickjs` 0.15 keeps one waker for the spawned futures of a runtime: the waker of the last poll. When a future that polled the runtime is dropped (a nested call that is cut while its parent waits, or a call of model (b)), the wake-up of the others is lost (`a_dropped_poller_takes_the_wake_up_of_the_runtime_with_it`). So one task polls the runtime for its whole life (`AsyncRuntime::drive`, restarted after each recreation), and a call awaits its promise through a future that is spawned into the runtime; or the runtime thread polls the runtime after each cut. A test cuts a nested call while its parent waits and asserts that the parent ends. The reply to a create or update `before` hook is the record after the call, as JSON text. A return value other than `undefined` from a `before` hook is `HookError::Failed("a before hook must change record in place and return nothing")`. A guard that returns a value, or throws something other than `reject(…)`, is `Failed`: a guard fails closed. A thrown `FerrobaseError` with the code `rejected` → `HookError::Rejected`; with the code `rule_denied` → `HookError::Denied`; QuickJS's out-of-memory error (`Thrown::of` reads it; Task 1: at the limit QuickJS throws `null`) → `OutOfMemory`; any other throw → `Failed` with the message and the stack.
- **The end of a call (spec 7.3).** When the call's promise settled, the runtime must be idle: no pending job and no primitive call in flight. If not: cancel the primitive calls (their requests get no answer; a late `TxRequest` is dropped by the lease, which no longer loops), log the `warn` event `floating_promise`, and recreate the runtime. A call whose promise is pending while the runtime has no job and no primitive call in flight fails at once with `Failed("the call awaits a promise that nothing resolves")`, and the runtime is recreated.
- **Recreation (spec 7.4)** after: a time-out, an out-of-memory error, a call that could never end, a floating promise, a panic in a primitive. The thread is dropped (it ends when its interrupt fires) and a new `RuntimeThread::start` loads the bundle. A `warn` event `runtime_recreated` has `reason`. A recreation that fails to load leaves the slot empty; the next lease of that slot tries again. A pool with no live runtime answers `Busy`. A call that ends with a throw or a rejection does not recreate.
- **The queue (spec 7.5).** One queue with three classes, served in the order `Write`, `After`, `Job`. `write_share` runtimes are taken only by `Write`. At most `queue_limit` write sessions wait; a session waits at most `queue_wait`; beyond either: `Busy`, at once for the queue limit. The wait is a `Condvar::wait_timeout` on the queue's state: an event with a limit, not a poll. **Open: the owner's decision (Task 1).** With strict "write sessions first", 16 connections that write all the time kept the write queue full, and no slow call started again after the first ones ended (the facts file, section 3.1). The owner decides whether `After` and `Job` get a share of the service (for example, a runtime that a free `Job` or `After` call takes before a waiting write), and the default of `write_share`.
- `ServerCode::session(ops)`: `Ok(None)` when no collection of `ops` has a guard or a `before` hook and the table has no `beforeCommit` hook; else `lease(Class::Write)`.
- `ServerCode::guard(session, user, ops, old)`: for each op with guards, in order, `session.call(HookCall { kind: Guard, … }, &mut reader_server, deadline)`. The deadline of the guards of one op is `guard_limits.guard`; of the batch, `guard_limits.transaction`, with its own count. `reader_server` is a `TxServer` that serves only `Get` and `Find` with `Authority::User(user)` on the attached database (`get_record`, `find_records`) and answers `unavailable_here` for each other request. Errors map as in Task 7; a time-out is `WriteError::HookTimeout { limit: Limit::Guard }` or `GuardBatch`.

**Under model (b):** see the table at the top.

- [ ] **Step 1: Write the failing tests.** `tests/support/mod.rs` has `MemoryTx` (a `TxServer` over a `BTreeMap` of rows, which records each request) and `Gate` (a pair of `std::sync::mpsc` channels: the JS side calls a test-only native function `__test.wait(name)` that blocks its Rust future until the test opens the gate; the function exists only with the crate feature `test-support`).

`tests/pool.rs`:
  - P1 `module_level_state_stays_on_one_runtime`: the bundle has `let count = 0` and a guard that rejects with `String(++count)`; with `size: 2`, hold one lease, call on the two leases: the two runtimes count apart.
  - P2 `two_runtimes_with_different_tables_refuse_the_bundle`: the bundle has `jobs.define(crypto.randomUUID(), () => {})`, so each runtime registers a different job name → `LoadError::RegistrationDiffers`.
  - P3 `a_write_session_beyond_the_queue_limit_is_busy_at_once`: `size: 2`, `queue_limit: 1`, `queue_wait: 1 h`; two gates hold the two runtimes; a third `lease(Write)` on a thread waits (the test waits on the event `counts().waiting == 1` through a `Condvar` that `Pool` exposes for tests as `wait_for_counts(|c| …)`); a fourth is `Busy` at once. Open a gate: the third gets its lease. Mutation: the queue limit not checked → the fourth call blocks and the test hangs at its hang guard.
  - P4 `the_three_classes_are_served_in_order`: all runtimes held; queue a `Job`, an `After` and a `Write` lease in that order (each on its own thread, each seen in `counts()` before the next); free one runtime at a time; the order of the grants is `Write`, `After`, `Job`.
  - P5 `the_write_share_is_not_taken_by_a_job` (`write_share: 1`, `size: 2`).
  - P6 `a_recreated_runtime_has_fresh_state_and_the_next_call_works` (after test L1's time-out, the counter of P1 starts again at 1; `counts().recreations == 1`).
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
        let mut lease = pool.lease(Class::Write).unwrap();
        let mut tx = MemoryTx::default();
        let reply = lease.call(before_create(note("n1", "first")), &mut tx, far());
        (reply, tx.requests())
    });
    let (reply, requests) = result;
    assert!(reply.is_ok(), "{reply:?}");
    // The update was sent before the hook returned, or never: it is not served after the call ended.
    assert!(requests.len() <= 1, "{requests:?}");
    assert_eq!(logs.iter().filter(|e| e.message == "floating_promise").count(), 1);
    assert_eq!(pool.counts().recreations, 1);
    // A late request finds no server: the lease is gone, and the transaction (here the map) does not change.
    let mut tx = MemoryTx::default();
    pool.lease(Class::Write).unwrap().call(before_create(note("n2", "second")), &mut tx, far()).unwrap();
}
```

  (Task 13 gives `db.update`; in this task the hook calls a test-only primitive `__test.request('update')` that sends one `TxRequest::Write`. Task 13 changes the test to the real `db.update`.)

`tests/limits.rs` (spec 16.1; each with a small setting and code that never ends):
  - L1 `a_loop_that_never_ends_times_out_in_each_kind_of_call`: `for (;;) {}` in a guard, a `before` hook and a `beforeCommit` hook; each `lease.call(…, deadline = now + 30 ms)` gives `HookError::Timeout`; the runtime is recreated each time (assert the count is 3). Mutation: the interrupt handler reads no deadline → the old thread never ends; the test's `Pool` drop then hangs at the hang guard.
  - L2 `a_call_that_awaits_a_promise_that_nothing_resolves_fails_at_once` — the deadline is one hour away; the test returns with `Failed`, so the failure did not wait.
  - L3 `a_hook_that_fills_memory_gives_the_memory_error_and_a_recreated_runtime` — `memory_bytes: 16 MiB`; `const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length)` → `HookError::OutOfMemory`; the next call on the pool works. Mutation: no `set_memory_limit` → the process grows until the deadline, and the result is `Timeout`, not `OutOfMemory`.
  - L4 `a_throw_does_not_recreate_the_runtime`.
  - L5 `two_active_deadlines_the_earlier_one_stops_the_js`: a `before` hook that makes a nested call (through `MemoryTx`, which calls the session again with an earlier deadline) and loops in the nested call.
  - L6 `a_guard_that_returns_a_value_or_throws_a_plain_error_fails_closed`.
  - L7 `the_guards_of_one_op_share_the_guard_limit` (`guard: 30 ms`, two guards, the second never ends → `HookTimeout { limit: Limit::Guard }`).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test pool --test limits` — Expected: compile error.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: the runtime pool with leases, a queue of three classes, limits and recreation`.

### Task 13: The database primitive in JS, and the writer scope

**Files:**
- Create: `crates/ferrobase-js/src/primitives.rs`; `crates/ferrobase-js/tests/primitives.rs`
- Modify: `crates/ferrobase-js/src/server_module.js`, `runtime.rs`, `lease.rs`, `pool.rs`; `crates/ferrobase-js/tests/pool.rs` (test P7 uses `db.update`)

**Interfaces:**
- Consumes: `Database::{get_record, find_records, check, sql, transaction, write_keyed_with}`, `TxHandle`, `TxRequest`, `TxReply`, `DbError`, `SqlValue` (Tasks 6 to 10); `ferrobase_data::condition_from_str` and `OrderTerm` (the reader of a `sub`); `Lease::nested`; `toFilterJson`, `filterAddress`, `isFilter` of `@ferrobase/client/filter` (the bundle brings them; `server_module.js` gets them through one registration hook: the filter module is not in `ferrobase-js`, so `db.find` accepts a filter object that has the brand method… see the rule below).
- Produces: the JS API of spec 6.3 to 6.7 in `server_module.js`; in Rust:

```rust
/// One request of a primitive, as the JS half sends it (JSON text), and its answer.
pub(crate) fn serve_primitive(scope: &CallScope, request: &str) -> impl Future<Output = String>;
/// Where a call is, for the writer scope (spec 8.6).
pub(crate) enum CallScope { Load, InTransaction { requests: /* to the lease loop or to a TxHandle */ }, Outside { database: Arc<Database>, lease: Lease, origin: Origin } }
```

**Rules:**
- **How the filter builder meets the module.** `server_module.js` cannot import `@ferrobase/client/filter`. A filter object carries its JSON writer: Task 2's `made()` gives each expression a non-enumerable, frozen method under the registered symbol `Symbol.for('ferrobase.filter')` that returns `{ json, address }` (it calls `toFilterJson` and `filterAddress`). `db.find` calls that method when `where` has it; else `where` must be a plain object and is sent as it is. Add this to `client/src/filter.ts` in this task, with a vitest test (`F7 a filter carries its JSON writer under Symbol.for('ferrobase.filter')`). A `where` whose address differs from the collection of the call is `invalid_expression`, thrown before any request.
- A request is one JSON text: `{ op, authority, collection, … }`. Rust parses `where` with `condition_from_str` (the reader of a `sub`: each value is a bound parameter, and a null literal and `_user` are refused with `invalid_expression`), `orderBy` with the deserializer of `OrderTerm`, and the collection with `CollectionName::parse`.
- `db.get/find/create/update/delete/batch`, `db.as(user)` (the same six, with `Authority::User`; no `sql`, no `transaction`), `db.transaction(run)`, `db.sql` (a tagged template only: `strings` must be a frozen array with a `raw` property, else a `TypeError`; the text is `strings.join` with `?1`, `?2`, … markers; a value is `null`, a boolean, a number, a string, or an array or plain object, which is sent as its JSON text), `can`, `authorize`, `reject(code, message, { field })` (returns a `FerrobaseError` with `code: 'rejected'`, `reason: code`; a `code` that is not `snake_case` is a `TypeError`), `newId()` (Rust makes the ULID: add `ferrobase_data::names::new_ulid(now_ms, random)` with the encoding of `client/src/id.ts`, and a test that `is_ulid` accepts it and that two ids of one millisecond go up).
- `db.create` fills `id` with `newId()` when the record has none. `db.update` of a missing record is `not_found`. `db.batch` maps `{ create, record }`, `{ update, id, set }`, `{ delete, id }` to `Op` values, in order, in one `Write` request, and returns nothing.
- `user` must be an object with a string `id` and a string `role`, else a `TypeError` (D6).
- **Routing.** In a `before` or `beforeCommit` hook, `ctx.db` sends each request to the lease loop, which serves it on the write's transaction. In a guard, `ctx.db` has `get` and `find` only, as the user. Outside a transaction (an `after` hook and a job of plan 2; in this plan a test-only top-level call `Pool::run_for_tests(source_index)`), `db` calls the attached `Database` on tokio's blocking pool; a record write there is `Database::write_keyed_with(authority, origin, None, ops, Some(Box::new(lease.nested())))`, and for `db.as(user)` the guards run first through `Pool::guard` with `Database::stored_rows(user, ids)` for `old` (pass the user of `db.as(user)`: a row that the user cannot read is `None`). `db.transaction(run)` is `Database::transaction(origin, Box::new(lease.nested()))`; `tx` sends to the `TxHandle`; the callback's result is the result; a throw sends `Rollback` and is thrown again; a `tx` call after the end throws `transaction_closed`.
- **The writer scope (spec 8.6).** While a transaction of the call is open, the global `db`, `fetch` and the timers throw `unavailable_here` before they do anything, with a message that names the primitive and the reason (`db is not available while a transaction is open: use ctx.db or tx; the call holds the single writer`). `can`, `authorize`, `log`, `reject`, `newId` and the filter functions work; `can` and `authorize` read the transaction (`TxRequest::Check`). `jobs.enqueue` throws `unavailable_here` in this plan (D1).
- **The record across the border.** A record goes to JS with `JSON.parse` and comes back with a strict writer in `server_module.js`: a value that is `undefined`, a function, a symbol, a `bigint`, a number that is not finite, or an object that is not a plain object or an array (a `Date`, a `Map`) throws a `FerrobaseError` `invalid_row` with `field`. The data core then runs `check_types` as for a client's row; an integer outside ±(2^53 − 1) is `invalid_row` with `field` there.
- `authorize` throws a `FerrobaseError` with the code `rule_denied` and the message `this write is not permitted`.
- Each error of a database call is a `FerrobaseError` with the code of `DbError`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/primitives.rs`. The helper `server(schema, bundle)` opens a real `Database` in a temporary directory with the DDL of `ferrobase-migrate` (a dev-dependency; `ferrobase_sync::test_support::start_with_options` shows the steps), starts a `Pool`, attaches it, and gives `write(user, ops) -> Result<Written, WriteError>`, which does what the sync server will do in Task 14: `pool.session(&ops)`, `pool.guard(…)`, `db.write_keyed_with(…)`.
  - J1 `each_read_and_write_of_db_works_in_a_before_hook` — one hook that runs `get`, `find` (with the JSON form), `create`, `update`, `delete`, `batch` on `ctx.db` and writes what it saw into `record.title`.
  - J2 `db_as_user_obeys_the_rules_in_a_hook` — `ctx.db.as(ctx.user).find(…)` gives only bob's rows; `ctx.db.as(ctx.user).update(alices note)` throws `rule_denied`; the hook's uncaught error gives the client `rule_denied` with the fixed message.
  - J3 `can_and_authorize_agree_with_db_as_user` (a fixed table of 6 cases; the property test is Task 15).
  - J4 `sql_takes_only_a_template_and_binds_each_value` — `db.sql('SELECT 1')` and `db.sql(['SELECT ', ''], 1)` throw a `TypeError`; a template with the value `"'; DROP TABLE notes_notes; --"` returns it as a value; an array value works with `json_each`; `db.as(user).sql` is `undefined`, and a call of it throws.
  - J5 `a_transaction_commits_its_result_and_rolls_back_on_a_throw` (through `Pool::run_for_tests`); `a_tx_call_after_the_end_throws_transaction_closed`.
  - J6 `reject_gives_the_client_code_reason_message_and_field`.
  - J7 `the_writer_scope_refuses_the_global_db_fetch_and_the_timers` — in a `before` hook, in a `beforeCommit` hook and in a `db.transaction` callback: each of `db.get`, `fetch`, `setTimeout` throws `unavailable_here` with the primitive's name in the message; `can`, `authorize`, `newId`, `log.info` and `eq(…)` work. The test asserts 3 × 3 refusals from a list that the hook returns.
  - J8 `a_filter_of_another_collection_and_a_null_literal_are_refused_with_invalid_expression` — the two forms (the builder, bundled by hand in the test as a small module with the `Symbol.for` method; and the JSON form `{ author: { _eq: null } }`), with full authority and with `db.as(user)`; the message has the hint `use isNull(x), or not(isNull(x))`.
  - J9 (Review Focus 2) `a_before_hook_that_returns_the_record_is_a_server_error`: `hooks.before('notes/notes', 'create', ({ record }) => ({ ...record, title: 'x' }))` → the write fails with the code `server_error` and the fixed message; no row is stored; one `error` event whose text holds `change record in place`.
  - J10 (Review Focus 3) `a_value_that_cannot_be_stored_is_invalid_row_with_its_field`: four hooks that set `record.title` to `undefined`, `NaN`, `new Date()`, and `record.count = 2 ** 53 + 1`; each write fails with `invalid_row` and `field` (`title`, `title`, `title`, `count`); after each, `db.get_record` gives no row. Mutation: `JSON.stringify` in the place of the strict writer → `undefined` drops the key and the row is stored with the old title.
  - J11 (Review Focus 4) `a_hook_that_catches_a_database_error_goes_on`: the hook does `try { await ctx.db.as(ctx.user).update('notes/notes', aliceNote, { title: 'x' }) } catch (e) { record.title = e.code }` and then `await ctx.db.create('notes/authors', …)`; the write commits; the note's title is `rule_denied`; the author row exists.
  - J12 (Review Focus 5) `a_read_in_a_hook_sees_the_batch_so_far_and_not_its_own_record`: a batch of two inserts; the hook stores `(await ctx.db.find('notes/notes')).length` in `record.count`; the stored counts are 0 and 1.
  - J13 `new_id_is_a_ulid` and `db_create_fills_the_id`.
  - J14 `a_wrong_argument_type_is_a_type_error_that_names_the_primitive` (D6).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js --test primitives` — Expected: FAIL (`db.get` throws `unavailable_here`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-js -p ferrobase-data` and `cd client && pnpm exec vitest run tests/filter.test.ts` — Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: the database primitive, the authority checks and the writer scope`.

---

## Stage E: the switch and the proof

### Task 14: The sync server runs server code; protocol 6; the thin slice's hook path goes

**Files:**
- Create: `crates/ferrobase-sync/tests/hooks.rs`; `example/server/index.ts`, `example/server/ferrobase-env.d.ts`, `example/server/ferrobase-fields.ts`
- Modify: `crates/ferrobase-sync/src/server.rs` (`Hub`, `Connection::write`), `protocol.rs` (`ErrorBody`, the versions), `test_support.rs` (the `hooks` parameter of each `start*` goes; `start_with_server_code`); each sync test that calls `start` (75 call sites: remove the argument) and `tests/write_keys.rs` (its `Counting` hook becomes a scripted `ServerCode`)
- Modify: `crates/ferrobase/src/lib.rs` (`serve`, `build_server` goes), `build_command.rs`, `Cargo.toml`s; `client/src/protocol.ts`, `connection.ts`, `collection.ts`; `client/tests/protocol.test.ts`, `write-retry.test.ts`; `e2e/notes.spec.ts` only if it reads the old message text
- Delete: `crates/ferrobase/src/hooks.rs`, `crates/ferrobase-build/src/server_bundle.rs` (its `package_dirs` moves to where `schema_bundle.rs` needs it), `crates/ferrobase-build/tests/build.rs`'s tests of `defineHooks`, `crates/ferrobase-js/tests/hooks.rs`, `hook_rows.rs`, `example/packages/notes/server.ts`, `example/ferrobase-server.d.ts`; in the data core `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks`, `run_hook`, `WriteError::HookRejected`, `HookPanicked`; in `ferrobase-js` `HookRuntime`, `GLUE`, `HOOK_KEYS`

**Interfaces:**
- Consumes: `Pool`, `ServerCode`, `NoServerCode`, `Database::write_keyed_with`, `Database::stored_rows`, `Origin`, `WriteError::{field, reason}`, `build_server_module`, `load_build`.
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

- Client: `PROTOCOL_VERSION = 6`; `FerrobaseError` gets `readonly field?: string` and `readonly reason?: string`; `ServerErrorCode` loses `hook_rejected` and gets `rejected`, `server_error`, `server_busy`.

**Rules:**
- `Connection::write` (spec 8.4): make the request id (a ULID, `new_ulid`) and record it on the `write` span as `request_id`; `code.session(&ops)` inside `blocking` (it can wait); `Busy` → `server_busy`, not stored. With a session: read `old` with `Database::stored_rows(user, ids)` (pass the connection's user: a row that the user cannot read is `None`) for the update and delete ops (an id that an earlier op of the batch inserts gives `None`); `code.guard(…)`; a rejection ends the batch here and is stored with the write key (run `write_keyed_with` with the stored refusal: add `Database::store_refusal_for(user, key, ops, &error)` that stores a decided refusal under the key with the payload hash, so that the same key gives the same answer with no guard call; and before the guards, look the key up with `Database::stored_answer(user, key, &ops)`, which gives the stored answer of a repeat). Then `write_keyed_with(Authority::User(user), origin, Some(&key), ops, session)`.
- The lock order is runtime, then writer: the session is taken before `write_keyed_with` sends the command.
- The wire (spec 14.2): the table of the spec, row by row. `ErrorBody::of`: `server_error` and `hook_timeout` and `server_busy` have their fixed messages; `rejected` has the app's message, `reason` and `field`; `invalid_row` has `field` when one field is at fault; an uncaught forbidden error is `rule_denied` with `this write is not permitted`. The full error of a server error is one `error` event in the `write` span, with `request_id`.
- `serve`: `load_build` gives the `Bundle`; `Pool::start(bundle, schema, PoolSettings::default())` before the database opens and before a migration runs (a bundle that fails stops the start, as today); `Options` has no `hooks`; `pool.attach(database)`; `hub.attach_server_code(pool)`. `ferrobase build` loads the built module one time with `Pool::start` and a pool of size 2 (the check of `registration_differs` needs two) to check it, and drops the pool.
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

  - `a_stored_rejection_answers_a_repeat_with_no_hook_call` (the bundle counts its calls in a module variable and puts the count in the message: the repeat has the same message, so the hook did not run); the same for a guard's rejection.
  - `a_server_error_a_timeout_and_busy_are_not_stored` — the same key after each runs again (the count in the message goes up).
  - `a_guard_runs_before_the_row_rule` — bob updates alice's note: the guard's rejection comes, not `rule_denied`.
  - `a_guard_gets_old_and_null_for_a_row_that_the_batch_makes`.
  - `a_batch_with_no_hooked_collection_takes_no_runtime` — with each runtime held by a gate, a write to `notes/authors` (no hook, and the bundle has no `beforeCommit` hook) commits.
  - `back_pressure` (spec 16.2): `size: 2`, `queue_limit: 1`; a gate holds one transaction in a `before` hook; 2 write sessions hold the 2 runtimes (one in the hook, one waits for the writer); the third waits in the queue; the fourth gets `server_busy` at once; a write with no hook commits after the gate opens; `_writes` holds no row with the code `server_busy` (read with `with_writer`).
  - `an_older_client_gets_unsupported_protocol` (`Client::connect_with_protocol(port, "alice", 5)`).
  - `invalid_row_names_its_field`.
  - A source test, `the_thin_slices_hook_path_is_gone`: none of `HooksFactory`, `NoHooks`, `HookRuntime`, `defineHooks`, `__ferrobaseHooks`, `hook_rejected`, `HookPanicked` is in a `.rs`, `.ts` or `.js` file under `crates/`, `client/src`, `example/` (walk the tree; assert that the walk saw more than 100 files; `docs/` is not walked).
  - Client (`client/tests/protocol.test.ts`): a `writeResult` with `field` and `reason` gives a `FerrobaseError` with them; `write-retry.test.ts`: `server_busy`, `hook_timeout` and `server_error` are sent again with the same key, and `rejected` is not (read the file first: follow the list of codes that it retries today).
- [ ] **Step 2: Run:** `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-sync --test hooks` — Expected: compile error (`start_with_pool` does not exist).
- [ ] **Step 3: Implement**, in this order: `protocol.rs` and the client; `Hub::attach_server_code` and `Connection::write`; `test_support`; `serve` and `build_command`; the example; then the deletions, with the mechanical change of each `start(…)` call.
- [ ] **Step 4: Run all suites.**

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`; `cd example && pnpm exec tsc --noEmit`; `cd e2e && FERROBASE_E2E_PORT=4300 pnpm exec playwright test`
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
- The server bundle is one fixed module for all cases (the schema changes, the code does not). It registers one job-like test entry through `Pool::run_for_tests`: a function that takes `{ user, operation, id, record, set, filter }` and returns `{ find, get, write, can }`: `find` is the ids and the full records of `db.as(user).find('app/items', { where: filter })`; `get` is `db.as(user).get`; `can` is `await can(user, operation, 'app/items', record, set)`; `write` is `'ok'` or the error code of `db.as(user).create/update/delete`, run inside `db.transaction` that the function then rolls back by a throw, so that the state is the same for the client's turn.
- For each case and each user: (1) the client subscribes with the same `where` and gets a snapshot: its rows equal `find` (the same ids, the same fields, the same values: a hidden field is absent in both); (2) the client sends the same op as a `write` frame: `ok` or its error code equals `write`; (3) `can` is true exactly when the two writes passed, for the ops whose only possible refusal is a rule (the generator makes type-valid rows with existing relation targets; a case that fails with a code other than `rule_denied` on the two sides is counted and must agree on the code); (4) `can(user, 'read', …)` is true exactly when the row is in the client's snapshot with an empty filter.
- 256 cases in CI (`PROPTEST_CASES` is not read: the count is in the test). The test counts, over all cases, the ops that passed and the ops that were denied, for each of the three operations, and asserts that each of the six counts is above 0: a generator that only denies proves nothing.
- A failure prints the schema JSON, the rows, the user, the op and the two results. A regression file is committed.
- Mutation that must make it fail (name it in the test's doc comment; the implementer applies each one time by hand, sees the failure, and reverts): (a) `authorize_update` skips the check on the merged row; (b) `find_on` passes `Authority::Full` for a user; (c) `check_on` returns `true` for a missing rule; (d) `project_row` hides no field for `Authority::User`.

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

Run: `CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test authority_property --test server_sql --test server_filters`
Expected: PASS. Then apply each of the four mutations of the property one time: each must fail the property. Write the four results in the commit message body. Revert each.

- [ ] **Step 5: fmt, clippy, commit** `tests: db.as(user) equals a client of that user; raw SQL stays out of the server's tables`.

---

## After the last task

1. Run the whole proof one time, in this order, and keep the output: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; in `client/`: `pnpm exec vitest run` and `pnpm exec tsc --noEmit`; in `example/`: `pnpm exec tsc --noEmit`; in `e2e/`: `FERROBASE_E2E_PORT=4300 pnpm exec playwright test` and the prebuilt config.
2. Check the state that D1 names: a bundle with an `after` hook and a job loads; the `after` hook does not run; `jobs.enqueue` throws `unavailable_here`. Write these three facts at the top of plan 2's first task as "the base".
3. Do not edit `README.md` in this plan: plan 2's last task writes the documents for all of part 3a. The exception is a sentence of the README that a test of `crates/ferrobase/tests/readme.rs` checks and that Task 14 made false: fix that sentence in Task 14.
4. Report to the owner: the commits, the numbers of Task 1 and the chosen model, each decision of this plan that an implementer had to change, and each fact of Task 1 that was false.
5. Start plan 2.

## Self-review record

- **Spec coverage:** the table "Where each part of the spec is" has each section of the spec from 5 to 16 and section 21. The sections that plan 2 owns are named there.
- **Placeholders:** none. Each test is named with its inputs and its expected result; the tests that carry a decision are written out.
- **Types:** `HookSession::call(&mut self, HookCall, &mut dyn TxServer, Instant)` and `TxServer::serve(&mut self, TxRequest, &mut dyn HookSession)` are the same in Tasks 7, 8, 9, 12 and 13. `Database::write_keyed_with` has one signature in Tasks 7, 13 and 14. `Limit` has six values in Tasks 7, 8, 9 and 12. `ErrorBody` has four fields in Task 14 and in the client.
- **Review Focus:** each of the five lines has a test: P7 (Task 12), J9, J10, J11, J12 (Task 13).
