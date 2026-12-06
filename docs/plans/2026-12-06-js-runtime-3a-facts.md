# JS runtime 3a: the pool model, measured, and the facts of the runtime

Task 1 of `docs/plans/2026-12-06-js-runtime-3a.md`. Measured on 2026-12-06. The owner chooses the pool model. This file gives the numbers and the result of the criteria of spec 7.8; it does not choose. Fix round 1 corrected sections 3.1, 3.4, 4 to 8 (the starvation of slow calls in model (a), the forms that were not measured, the reason of the failures at the memory limit).

## 1. The machine and the method

- Apple M4 Pro, 14 cores (10 performance, 4 efficiency), 48 GiB, macOS 27.2.1, rustc 1.100.1.
- The harness: `crates/ferrobase-js/examples/pool_model/`, in the release profile.
- Command: `cargo run --release -p ferrobase-js --example pool_model -- all --runs 5 --seconds 30`. Subject 4 ran again after a fix (section 3.4).
- Each run is a new child process. Each cell is the median of 5 runs, with the range (lowest–highest) in brackets.
- `hook_compute` runs a loop of 52,000 turns. `calibrate` gave 46,000 to 48,000 turns for 0.9 ms. The loop is about 1 ms.
- Resident memory and the thread count come from `ps` (the current values). `getrusage` gives only the peak.

**The machine was busy.** The load average was 10.7 at the start, 3.6 to 12 during the runs, and 7.7 at the end. Other processes ran. Thus the 99th percentiles are noisy: one configuration gives 1.7 ms in one run and 16 ms in the next. Many values are near 16 ms and 23 ms. No model property explains these values; they are probably delays of the OS scheduler. Use the medians of the writes for each second with care too. The cancel tests (subject 5) do not depend on time.

**The configurations.**

| Name | What it is |
|---|---|
| a | Model (a): 8 runtimes, one top-level call at a time on each |
| a_share | Model (a) with 2 of the 8 runtimes for write sessions only (a quarter) |
| a_big | Model (a) with 8 + S runtimes: the pool that holds S slow calls with no `server_busy` |
| b | Model (b), candidate (ii) "handles only": 8 runtimes, up to 128 calls on each, one context for each runtime |
| b_ctx | Model (b), candidate (i): an own context for each call (a new load of the bundle for each call) |

## 2. The facts of section 21

### Risk 2: `rquickjs` 0.15 with its async runtime on one thread

| Proof | Test (`crates/ferrobase-js/tests/quickjs_facts.rs`) | Result |
|---|---|---|
| 1. An async hook awaits a Rust future | `an_async_function_awaits_a_rust_future` | Confirmed |
| 2. A nested call on the same context while the first waits | `a_nested_call_runs_while_the_first_call_waits` | Confirmed. The order is `A start`, `B`, `A end`. The future of `async_with` releases the lock of the runtime between two polls |
| 2, limit. The wake-up of a runtime | `a_dropped_poller_takes_the_wake_up_of_the_runtime_with_it` | **New fact.** The futures of a runtime have one waker: the waker of the last poll. When a future that waits is dropped, the wake-up of the others is lost. See below |
| 3. The interrupt handler with two deadlines | `the_interrupt_handler_stops_at_the_earliest_of_two_deadlines` | Confirmed. The error is `InternalError: interrupted` |
| 4. The memory limit with pending promises | `the_memory_limit_with_pending_promises_throws_and_the_runtime_still_drops` | Confirmed, with a correction: at 16 MiB the thrown value is `null`, not `InternalError: out of memory`. `Thrown::of` in `crates/ferrobase-js/src/lib.rs` reads `null` as out of memory already. After the error the runtime still runs `1 + 1` |
| 4, scope. The memory limit and the heap | `the_memory_limit_is_shared_by_the_contexts_of_a_runtime` | **New fact.** The limit and the heap belong to the whole runtime: what one context holds makes an allocation of another context fail. A context cannot have its own limit (section 3.4) |
| 5. The drop of a runtime with pending promises | the same test | Confirmed. The runtime and the context drop with no panic and no abort. Task 11 needs no special drop path |
| 7.2. A top-level `await` that never resolves | `a_module_with_a_top_level_await_that_never_resolves_is_seen_as_pending` | Confirmed. The test sees "pending with no job" as: the promise of the module is pending and `AsyncRuntime::is_job_pending()` is false. `is_job_pending()` also counts the Rust futures that `Async` functions spawned, so a primitive call in flight counts as a job |

**The lost wake-up.** `rquickjs` 0.15 keeps one waker for the spawned futures of a runtime (`Spawner::listen`, and the scheduler registers the waker of the last poll). Example: two calls wait. The second call polls last and is then cut (its future is dropped). The Rust future of the first call ends, but only the waker of the dropped future gets the wake-up. The first call waits until something else polls the runtime. The harness test of model (b), `state_6`, hung for 60 s because of this. The cure: one task that polls the runtime (`AsyncRuntime::drive()`) for as long as the runtime lives, and calls whose promises are awaited by futures that are spawned into the runtime. Model (a) has the same problem when a nested call is cut while its parent waits.

**The fallback of risk 2 is not necessary.** The async runtime does the five proofs.

### Risk 3: a module that Rust declares

- `a_module_that_rust_declares_is_imported_by_an_es_module`: confirmed. `Module::declare_def::<ServerModule, _>(ctx, "ferrobase:server")`, then `Module::evaluate` of a module that imports it. `hooks.before(...)` filled a table in Rust, and Rust called the function later by its index.
- **Correction:** the feature `loader` is not necessary. `declare_def` makes the module known to the context, and the import resolves without `Runtime::set_loader`.
- **The final features of `rquickjs`:** `rquickjs = { version = "=0.15.0", features = ["futures"] }`.
- **Correction:** the macro `async_with!` is deprecated in 0.15. Use `AsyncContext::async_with(async |ctx| { ... })`. With `-D warnings` the macro fails clippy.

### Risk 3, in the build (`crates/ferrobase-build/tests/facts.rs`)

- `rolldown_keeps_an_external_import_of_ferrobase_server_in_an_es_module`: confirmed. The field of Rolldown 1.3.2 is `HookResolveIdOutput { id, external: Some(rolldown_common::ResolvedExternal::Bool(true)), .. }`. With `OutputFormat::Esm` the output keeps `import { hooks } from "ferrobase:server";`.

### Risk 4: the cost of a hook call across threads

See subject 6 in section 3.6. An empty `before` hook costs about 7 µs for each record in a batch (models (a) and (b)). A batch of 500 rows uses 0.08 % of the 5 s limit.

### Risk 5: the authorizer and the progress handler (`crates/ferrobase-data/tests/sqlite_facts.rs`)

- `the_authorizer_the_progress_handler_and_the_preupdate_hook_work_on_one_connection`: confirmed. The authorizer refuses at `prepare` with `ErrorCode::AuthorizationForStatementDenied`. The progress handler stops a statement with `ErrorCode::OperationInterrupted`.
- `a_statement_that_the_progress_handler_stops_leaves_the_transaction_open_and_usable`: confirmed. After the stop, the transaction is still open (`is_autocommit()` is false) and the next statement runs in it. `ROLLBACK` works, and then a new `BEGIN IMMEDIATE` works. Thus the writer must roll back by itself after a stop.
- `sqlite3_stmt_readonly_tells_a_read_from_a_write`: confirmed. `Statement::readonly()` is true for `SELECT` and false for `UPDATE ... RETURNING`.
- `the_authorizer_names_the_table_and_the_column_of_an_update`: confirmed, with a correction: the DDL action is not always the first action of a statement. The actions, in their order:

| Statement | `AuthAction` values |
|---|---|
| `CREATE TABLE u(...)` | `Insert { table_name: "sqlite_master" }`, then `CreateTable { table_name: "u", .. }`, then updates of `sqlite_master` |
| `DROP TABLE t` | `Delete { table_name: "sqlite_master" }`, `DropTable { table_name: "t", .. }`, `Delete { table_name: "t" }`, ... |
| `ALTER TABLE t ...` | `AlterTable { database_name: "main", table_name: "t" }`, then `Function`, `Read` and `Update` on `sqlite_master` |
| `PRAGMA user_version = 3` | `Pragma { pragma_name: "user_version", pragma_value: Some("3") }` |
| `ATTACH ':memory:' AS other` | `Attach { filename: ":memory:" }` |
| `DETACH other` | `Detach { database_name: "other" }` |
| `INSERT INTO t ...` | `Insert { table_name: "t" }` |
| `UPDATE t SET _seq = 1` | `Update { table_name: "t", column_name: "_seq" }` |
| `DELETE FROM t WHERE id = ...` | `Delete { table_name: "t" }`, then `Read { table_name: "t", column_name: "id" }` |

Task 10 must examine each action of a statement, not only the first.

- The cost with no raw statement: 10,000 inserts in one transaction take 9.67 ms (9.63–9.74) with the preupdate hook only, 9.77 ms (9.72–9.83) with the progress handler (+1 %), and 9.89 ms (9.84–9.97) with the progress handler and the authorizer (+2.3 %).

### Risk 6: stack frames of an ES module

- `a_stack_frame_of_a_module_has_its_name_line_and_column`: confirmed. The frame format is `    at third (server/index.js:8:15)`: four spaces, `at`, the function name, and in brackets the module name, the line and the column. Lines and columns start at 1. The column points at the callee: `Error` of `new Error` (8:15), `third` of `third()` (5:5) and `second` of `second()` (2:5). The test asserts the three columns.
- `a_source_map_without_sources_content_maps_a_position_to_its_typescript_line` (`crates/ferrobase-build/tests/facts.rs`): confirmed. `sourcemap: Some(SourceMapType::Hidden)` and `sourcemap_exclude_sources: Some(true)` give a map with no `sourcesContent`. `oxc_sourcemap` 9.0.0 (`SourceMap::from_json_string`, `generate_lookup_table`, `lookup_source_view_token`) maps the output position 5:12 to `helper.ts` line 3. No new crate is necessary.
- **Correction:** the paths in `sources` are relative to the directory of the map (`../server/helper.ts`), not to the app. The build must set `sourcemap_path_transform` to make them relative to the app.

### Risks 7 and 8

Not part of this task: Task 3 proves risk 7, and Task 2 proves risk 8.

## 3. The measurement

### 3.1 Subject 1: a `before` hook with one `db.get`, while S slow calls wait

16 connections send writes for 30 s. Each slow call waits 10 s on a Rust future. The clock starts when the S slow calls wait.

| Configuration | writes/s | p50 ms | p99 ms | server_busy | slow calls done | RSS MiB | threads |
|---|---|---|---|---|---|---|---|
| a, S = 0 | 9456 (7417–16234) | 0.94 (0.84–0.97) | 8.26 (1.73–16.18) | 0 | 0 | 16.91 | 14 |
| a_share, S = 0 | 8910 (8400–10436) | 0.91 (0.85–0.97) | 16.22 (8.33–23.57) | 0 | 0 | 16.78 | 14 |
| b, S = 0 | 8965 (7896–11666) | 0.88 (0.87–0.92) | 16.11 (2.81–16.14) | 0 | 0 | 16.75 | 14 |
| b_ctx, S = 0 | 3430 (1668–4193) | 2.54 (2.53–3.03) | 23.45 (22.86–65.40) | 0 | 0 | 12.95 | 14 |
| a, S = 8 † | 5431 (2278–7425) | 1.05 (0.93–1.17) | 16.03 (4.31–87.69) | 23 (18–32) | 8 | 15 | 14 |
| a_share, S = 8 † | 7193 (6862–9421) | 1.10 (1.07–1.14) | 13.31 (8.25–17.12) | 0 | 6 | 15.75 | 14 |
| b, S = 8 | 7720 (5596–9301) | 1.01 (0.91–1.29) | 13.57 (8.29–22.91) | 0 | 24 | 16.31 | 14 |
| b_ctx, S = 8 | 3051 (2607–3319) | 2.84 (2.69–2.90) | 24.58 (23.47–40.60) | 0 | 24 | 13.73 | 14 |
| a_big (16), S = 8 | 11162 (7915–15986) | 0.84 (0.80–0.93) | 16.24 (2.23–23.46) | 0 | 11 | 19.86 | 22 |
| a, S = 64 † | 9969 (9009–11141) | 0.88 (0.82–0.90) | 2.73 (1.64–3.13) | 26 (16–30) | 8 | 17.22 | 14 |
| a_share, S = 64 † | 13080 (10150–14318) | 0.93 (0.88–0.94) | 2.01 (1.92–15.10) | 0 | 6 | 18.81 | 14 |
| b, S = 64 | 9797 (7531–14007) | 0.94 (0.91–1.00) | 16.34 (1.99–23.60) | 0 | 192 | 17.45 | 14 |
| b_ctx, S = 64 | 3141 (2336–3695) | 3.14 (2.86–3.36) | 23.48 (13.57–79.01) | 0 | 192 | 21.02 | 14 |
| a_big (72), S = 64 | 9264 (7463–10707) | 0.94 (0.87–1.10) | 7.85 (6.61–12.81) | 0 | 178 | 32.88 | 78 |
| a, S = 512 † | 8924 (5677–12514) | 0.84 (0.79–0.88) | 3.89 (1.34–16.13) | 22 (16–26) | 8 | 17.06 | 14 |
| a_share, S = 512 † | 13952 (8429–15718) | 0.85 (0.80–0.87) | 2.78 (1.74–19.06) | 0 | 6 | 19.48 | 14 |
| b, S = 512 | 7988 (6760–10147) | 0.94 (0.87–0.99) | 16.13 (7.31–23.59) | 0 | 1536 | 20.02 | 14 |
| b_ctx, S = 512 | 2773 (2251–3159) | 2.47 (2.37–2.69) | 56.20 (23.51–120) | 0 | 1184 | 79.95 | 14 |
| a_big (520), S = 512 | 9212 (5141–12434) | 1.01 (0.95–1.09) | 7.53 (2.04–23.34) | 0 | 1495 | 145 | 526 |

**The slow calls that ended (model (a) starves them).** "slow calls done" counts the slow calls that ended from the start of the slow loops to the end of the 30 s of writes. Each of the S loops starts a new slow call (10 s) when its last one ends, so the most that can end is about 3 × S. The rate is the count divided by 30 s.

| Configuration | S = 8: ended (range), rate | S = 64: ended (range), rate | S = 512: ended (range), rate |
|---|---|---|---|
| a | 8 (8–8), 0.27/s | 8 (8–8), 0.27/s | 8 (8–8), 0.27/s |
| a_share | 6 (6–6), 0.20/s | 6 (6–6), 0.20/s | 6 (6–6), 0.20/s |
| b | 24 (24–24), 0.80/s | 192 (136–192), 6.4/s | 1536 (1343–1536), 51.2/s |
| b_ctx | 24 (23–24), 0.80/s | 192 (152–192), 6.4/s | 1184 (1062–1536), 39.5/s |
| a_big (8 + S runtimes) | 11 (9–12), 0.37/s | 178 (121–179), 5.9/s | 1495 (1190–1525), 49.8/s |
| The most, about 3 × S | 24, 0.8/s | 192, 6.4/s | 1536, 51.2/s |

- **The cause.** The slow calls start before the writes and take their runtimes: 8 in `a`, 6 in `a_share` (2 runtimes are for writes only). After 10 s they end. From then on the 16 connections keep the write queue full, and `release` (`examples/pool_model/pool.rs`, lines 64 to 83) gives each free runtime to a waiting write first, as spec 7.5 says ("write sessions, `after` hooks, jobs"). No slow call starts again. So in each run of `a` and `a_share`, at each S ≥ 8, exactly the first batch ended: 8 and 6. In `a_big (16)` the 16 runtimes are shared by 16 writers and 8 slow loops, and only 11 of 24 ended.
- **Jobs and `after` hooks.** In the harness a job has the class `Other`, as a slow call has. Subject 1 sent no job, so this is not measured. By the code, a job or an `after` run waits in the same way while the write queue is full. Under constant write load, model (a) with the queue of spec 7.5 starves each call that is not a write session.
- **What the hook numbers of `a` and `a_share` at S ≥ 8 are.** They are not "the hook time while S slow calls wait". The slow calls held runtimes only for the first 10 s of the 30 s. For the other 20 s, no slow call ran, and the writes had all runtimes. The `server_busy` of `a` (22 to 26) come from the first 10 s. The p50 and p99 of `a` and `a_share` at S = 8, 64 and 512 are marked "†" below for this reason.
- The 99th percentiles are noisy (section 1). The medians of p50 are stable: about 0.9 ms for a, a_share, b and a_big, and about 2.5 ms for b_ctx.

† The rows `a, S ≥ 8` and `a_share, S ≥ 8`: measured while slow calls held runtimes for the first 10 s only (see above).

### 3.2 Subject 2: a hook that only computes (about 1 ms), S = 0

| Configuration | writes/s | p50 ms | p99 ms | server_busy | RSS MiB |
|---|---|---|---|---|---|
| a | 816 (765–833) | 19.46 (19.11–19.48) | 21.22 (20.58–58.92) | 0 | 9.22 |
| b | 644 (505–817) | 19.53 (19.31–19.77) | 116 (20.47–303) | 0 | 8.92 |
| b_ctx | 742 (685–756) | 21.15 (20.97–21.73) | 26.64 (26.18–55.15) | 0 | 10.06 |

The writer runs one hook at a time, so the limit is about 1,000 writes/s for the three. Model (b) has the 16 connections on fewer threads and a large p99 in 2 of 5 runs.

### 3.3 Subject 3: memory at rest and with S slow calls that wait

| Configuration | rest RSS MiB | rest threads | rest JS MiB | slow calls that wait | RSS MiB | threads | RSS KiB per waiting call | JS KiB per waiting call |
|---|---|---|---|---|---|---|---|---|
| a, S = 0 | 7.27 | 14 | 0.88 | 0 | 7.30 | 14 | – | – |
| b, S = 0 | 7.34 | 14 | 0.88 | 0 | 7.39 | 14 | – | – |
| b_ctx, S = 0 | 7.81 | 14 | 1.34 | 0 | 7.86 | 14 | – | – |
| a, S = 8 | 7.25 | 14 | 0.88 | 8 | 7.39 | 14 | 18 | – |
| a_big (16), S = 8 | 9.38 | 22 | 1.75 | 8 | 9.55 | 22 | 20 | – |
| b, S = 8 | 7.39 | 14 | 0.88 | 8 | 7.50 | 14 | 14 | 3.68 |
| b_ctx, S = 8 | 7.84 | 14 | 1.34 | 8 | 8.52 | 14 | 90 | 63.38 |
| a, S = 64 | 7.27 | 14 | 0.88 | 8 | 7.45 | 14 | 26 | – |
| a_big (72), S = 64 | 23.38 | 78 | 7.88 | 64 | 23.62 | 78 | 4 | – |
| b, S = 64 | 7.42 | 14 | 0.88 | 64 | 7.92 | 14 | 8 | 3.27 |
| b_ctx, S = 64 | 7.86 | 14 | 1.34 | 64 | 11.95 | 14 | 66 | 55.29 |
| a, S = 512 | 7.27 | 14 | 0.88 | 8 | 7.73 | 14 | 62 | – |
| a_big (520), S = 512 | 135 | 526 | 56.88 | 512 | 136 | 526 | 2 | – |
| b, S = 512 | 7.39 | 14 | 0.88 | 512 | 11.14 | 14 | 7.44 | 3.22 |
| b_ctx, S = 512 | 7.86 | 14 | 1.34 | 512 | 44.73 | 14 | 73.69 | 61.95 |

Model (a) with 8 runtimes holds only 8 slow calls. To hold 512, model (a) needs 520 runtimes: 136 MiB and 526 threads, against 11.14 MiB and 14 threads for model (b). That is 12 times the memory. A runtime of model (a) costs about 0.25 MiB of RSS and one thread.

### 3.4 Subject 4: what a cut call takes down (64 other calls in flight)

The 64 other calls: 16 write sessions, 32 slow calls of 2 s, 16 jobs. The cut has a limit of 2 s. `a_big` has 73 runtimes, so that each call has its own runtime. The values come from the second run of subject 4 (section 5, correction 9).

| Configuration | cut ms | failed writes | failed slow calls | failed jobs | rollbacks | recreations | ms to 20 writes in a row |
|---|---|---|---|---|---|---|---|
| a_big, loop | 2000 (2000–2000) | 0 | 0 | 0 | 0 | 1 | 1.55 (1.44–1.81) |
| b, loop | 2000 (100–2000) | 18 (0–19) | 0 | 0 | 18 (0–19) | 0 | 2.30 (2.19–3.16) |
| b_ctx, loop | 2000 (100–2000) | 18 (0–19) | 0 | 0 | 18 (0–19) | 0 | 7.93 (5.25–9.03) |
| a_big, wait | 2002 (2001–2006) | 0 | 0 | 0 | 0 | 1 | 2.07 (1.47–762) |
| b, wait | 2002 (2001–2005) | 0 | 0 | 0 | 0 | 0 | 1.81 (1.33–2122) |
| b_ctx, wait | 2002 (2001–2006) | 0 | 0 | 0 | 0 | 0 | 5.02 (3.61–389) |
| a_big, memory | 236 (235–247) | 0 | 0 | 0 | 0 | 1 | 1.54 (1.42–26.28) |
| b, memory | 235 (233–242) | 2 | 3 (3–5) | 2 (1–2) | 2 | 1 | 3.33 (2.77–4.85) |
| b_ctx, memory | 237 (233–238) | 2 | 4 (2–5) | 2 (0–3) | 2 | 1 | 9.71 (7.30–11.75) |
| a_big, never ends | 0.03 (0.03–0.08) | 0 | 0 | 0 | 0 | 1 | 2.46 (1.80–112) |
| b, never ends | 2001 (2000–2003) | 0 | 0 | 0 | 0 | 0 | 2.92 (1.82–64.44) |
| b_ctx, never ends | 2001 (2000–2002) | 0 | 0 | 0 (0–1) | 0 | 0 | 60.45 (4.75–717) |

What fails, and why:
- **Loop, model (b): a property of the model.** Synchronous JS holds the one thread of its runtime. No other call of that runtime runs until the interrupt stops the loop. Each write whose hook goes to that runtime fails at the record limit of 100 ms with `HookTimeout`, and its transaction rolls back. The writer waits for each of them, so the writes on the other 7 runtimes wait too. No policy of the pool can change this while write sessions share a runtime with other calls. In 1 or 2 of 5 runs the loop stopped at 100 ms: the deadline of a waiting hook started the interrupt, and the interrupt stopped the loop of the cut call (see "the interrupt" below).
- **Memory, model (b): a policy of the harness on a fact of QuickJS.** The other calls fail because the harness recreates the runtime after an out-of-memory error (`examples/pool_model/runtime.rs`, line 804), as spec 7.4 says. The recreation ends each call of the runtime: the write sessions on it fail and roll back; the slow calls and the jobs on it fail. The error itself does not make the runtime unusable: `the_memory_limit_with_pending_promises_throws_and_the_runtime_still_drops` runs `1 + 1` after it. With no recreation, the other calls would go on, but they share the heap: the memory limit and the heap belong to the whole runtime, not to one context. The test `the_memory_limit_is_shared_by_the_contexts_of_a_runtime` proves it: 10 MiB that one context holds make an allocation of 8 MiB in another context of the same runtime fail at a limit of 16 MiB. In the QuickJS source of `rquickjs-sys` 0.15.0, `JS_SetMemoryLimit(JSRuntime *rt, size_t limit)` sets `rt->malloc_state.malloc_limit` (`quickjs/quickjs.c`, lines 2513 to 2516), and each allocation compares the runtime's `malloc_size` with it (lines 2021, 2044 and 2091); there is no count for each context. So with no recreation, the call that allocates next can fail while the full heap belongs to another call, and a call that is not the cause can be the one that fails.
- **`a_big`.** Each call has its own runtime, so the recreation after a cut ends no other call. The column "model (a)" of the spec is this configuration (73 runtimes), not `a` with 8.
- **Never ends.** Model (a) sees the state "pending with no job" and ends the call at once. Model (b) cannot see this state for one call, so the call waits for its deadline (2 s).
- **The interrupt, model (b).** When the deadline of any call has passed, the interrupt handler stops each JS that runs on the runtime, until the task of that call removes its deadline. The first full run had 6 panics of the harness in `b_ctx` (the load of the bundle of a new context was interrupted). The harness now gives this as a failure of the call.

### 3.5 Subject 5: the cancel path of each model

The tests: `cargo test -p ferrobase-js --example pool_model` (19 tests, all pass).

**Model (a)** (`model_a.rs`):

| State | What happens | Test |
|---|---|---|
| 1. In the queue | The call is removed from the queue. It never runs | `state_1_a_queued_call_that_is_cut_never_runs` |
| 2. JS runs past its deadline | The interrupt stops it. The runtime is recreated | `state_2_js_past_its_deadline_is_stopped_and_the_runtime_recreated` |
| 3. The call waits in Rust past its deadline | The driver ends the call. The runtime is recreated. No database request, no log event and no enqueue after the cut | `state_3_a_call_that_waits_past_its_deadline_makes_no_request_after_the_cut` |
| 4. The call is in the writer scope | The writer stops waiting at the deadline, rolls back, and serves the next command. The cut call makes at most one statement after the cut | `state_4_a_cut_call_in_the_writer_scope_frees_the_writer_after_one_statement_at_most` |
| 5. The call left work behind (a promise that it did not await) | The runtime is recreated, so the work makes no request | `state_5_work_that_a_call_left_behind_makes_no_request` |
| 6. The call can never end | Seen at once as "pending with no job". The runtime is recreated | `state_6_a_call_that_can_never_end_fails_at_once` |

Also: `writer_scope_a_global_db_of_another_call_is_not_in_the_hooks_transaction`.

**Model (b)** (`model_b.rs`). Candidate (ii) "handles only" has one context for each runtime: a global (`db`, `log`) reads the "current call" of the context. Candidate (i) has an own context for each call.

| State | What happens | Test |
|---|---|---|
| 1. In the queue | As model (a) | `state_1_a_queued_call_that_is_cut_never_runs` |
| 2. JS runs past its deadline | The interrupt stops it. The other calls go on; no recreation | `state_2_js_past_its_deadline_is_stopped_and_the_other_calls_go_on` |
| 3. The call waits past its deadline | Its future is dropped. Its handles (`ctx.db`, `tx`) refuse each later call. (ii): a global of the cut call is **not** refused: it runs as the call that is current at that time. (i): the globals of the cut call are refused | `state_3_a_call_that_waits_past_its_deadline_is_refused_by_its_handles`, `state_3_a_global_of_a_cut_call_is_not_refused_with_handles_only`, `state_3_a_global_of_a_cut_call_is_refused_with_a_context_for_each_call` |
| 4. The call is in the writer scope | As model (a) | `state_4_a_cut_call_in_the_writer_scope_frees_the_writer_after_one_statement_at_most` |
| 5. Work left behind | (ii): it makes a database request and a log event after the call ended. (i): refused | `state_5_work_left_behind_is_not_refused_with_handles_only`, `state_5_work_left_behind_is_refused_with_a_context_for_each_call` |
| 6. The call can never end | It waits for its deadline, then as state 3 | `state_6_a_call_that_can_never_end_ends_at_its_deadline` |
| 7. The memory limit | The recreation ends each call of the runtime. A write session on it gets the failure of its hook and rolls back | `state_7_the_memory_limit_ends_each_call_of_the_runtime_and_rolls_back_a_write_session` |

The writer scope: with (ii), a global `db.put` of another call joins the transaction of a hook that waits, and rolls back with it (`writer_scope_a_global_db_of_another_call_joins_the_hooks_transaction_with_handles_only`). With (i) it stays its own write (`writer_scope_a_global_db_of_another_call_is_its_own_with_a_context_for_each_call`).

How Rust knows the top-level call of a primitive call: for a handle, from the handle (both candidates). For a global, only with (i): each context belongs to one call. With (ii), Rust knows only the call that was current when the JS turn started; after an `await` another call can be current.

Model (b) also needs a driver task for each runtime (section 2, risk 2).

### 3.6 Subject 6: the cost of one hook call (risk 4)

| Configuration | 500 inserts, no hook, ms | 500 inserts, empty hook, ms | µs for each hook call | % of the 5 s limit for 500 rows | 1 insert, no hook, µs | 1 insert, empty hook, µs | 1 insert, hook with db.get, µs |
|---|---|---|---|---|---|---|---|
| a | 0.38 | 3.82 (3.79–3.90) | 6.84 (6.78–7.04) | 0.08 | 69.75 (61.71–80.17) | 77.58 (70.54–94.71) | 65.58 (61.62–94.29) |
| b | 0.36 | 3.95 (3.91–4.02) | 7.19 (7.09–7.31) | 0.08 | 62.17 (53.67–69.12) | 69.67 (61.04–74.25) | 54.17 (51.92–70) |
| b_ctx | 0.36 | 49.28 (48.64–50.80) | 97.85 (96.59–101) | 0.99 | 63.21 (57.29–75.71) | 160 (153–168) | 148 (145–150) |

The commit of one insert costs about 60 µs; the hook adds less than the noise. Candidate (i) adds about 90 µs for each call: the new context and the load of the bundle.

## 4. The decision by the criteria of spec 7.8

| Criterion | (b) candidate (ii), handles only | (b) candidate (i), a context for each call |
|---|---|---|
| 1. Rust knows the top-level call of each primitive call, also of a global | **False.** A global of a cut call runs after the cut (`state_3`, `state_5`), and a global of one call joins the transaction of another call (`writer_scope`) | **True.** The tests of states 3 and 5 and of the writer scope pass |
| 2. A cut call ends no write transaction of another call | **False.** A loop: 18 (0–19) writes of other calls roll back. The memory limit: 2 writes roll back, and 3 slow calls and 2 jobs fail. Model (a): 0 | **False.** The same: 18 (0–19) and 2 |
| 3. At S = 512, p99 ≤ 2 × its value at S = 0, no `server_busy`; and (a) cannot do the same, or needs > 2 × the memory | **True.** p99 16.13 ms against 16.11 ms (1.0 ×), no `server_busy`, and 1536 slow calls ended (51.2/s). Model (a) with 8 runtimes or with the share does not do the same: the slow calls starve (8 and 6 ended, 0.27/s and 0.20/s; section 3.1). Model (a) that does the same needs 520 runtimes: 136 MiB against 11.14 MiB (12 ×, subject 3), or 145 MiB against 20 MiB under load (7.2 ×, subject 1) | **False for this form.** p99 56.20 ms against 23.45 ms (2.4 ×) |
| 4. At S = 0, (b) does ≥ 90 % of the writes/s of (a) | **True.** 8965 against 9456 (95 %). With the hook that computes (subject 2): 644 against 816 (79 %), but that is not the hook of the criterion | **False for this form.** 3430 against 9456 (36 %) |

**What the verdicts on candidate (i) mean.** The harness loads the bundle again in a new context for each call (`examples/pool_model/runtime.rs`, lines 761 to 771). The 36 % of criterion 4 and the 2.4 × of criterion 3 measure the cost of that load (about 90 µs for each call, subject 6). They are not verdicts on the cheapest sound form of candidate (i), which was **not measured**: a pool of contexts on each runtime, with one call on a context at a time, and a context discarded only after a cut. That form loads the bundle once for each context. What the data lets one expect for it: about the cost of (ii) for each call while contexts are reused; for 512 waiting calls, 512 contexts, so the memory of `b_ctx` (44.73 MiB, 62 KiB of JS for each waiting call); criterion 1 true, as for (i). Criterion 2 stays false for it: its contexts share the runtime's one thread and one heap (section 3.4).

**How much each model is better, by criterion:**
1. Model (a) is better: it knows the call of each global with no cost, because one call has the runtime. Candidate (i) does the same at about 90 µs and 62 KiB of JS for each call (a pool of contexts: not measured).
2. Model (a) (`a_big`) is better: a cut call took down 0 other calls, against 18 rolled-back writes (loop) or 2 writes, 3 slow calls and 2 jobs (memory) in model (b).
3. Model (b) is better when slow calls must run while writes go on: 51.2 slow calls/s against 0.27/s for `a` and 0.20/s for `a_share` at S = 512. `a_big` gets 49.8/s, with 12 × the memory and 37 × the threads of (b).
4. Equal within the noise for (ii): 95 %. Candidate (i) as measured is worse: 36 %.

## 5. The result of the criteria (the owner decides)

**By the criteria of spec 7.8, model (b) is not chosen:** each criterion must be true, and criterion 2 is false for each measured form of (b). Model (b) with handles only also fails criterion 1. This is a reading of the criteria, not a choice: the owner decides.

**What the criteria do not show: the cost of model (a) under write load.** With the queue of spec 7.5 (write sessions first), model (a) starves the slow calls while 16 connections write: 8 slow calls in 30 s for `a` and 6 for `a_share`, at each S ≥ 8 (section 3.1). A job and an `after` run take the same path in the queue, so they starve the same way (not measured). Spec 7.5 says that no call is lost without an `error` event, but it does not say that a call that is not a write session runs at all under constant write load.

**The share for write sessions.** It keeps the writes free of `server_busy` (0 against 22 to 26 for `a`). The data does not show whether it keeps the hook p99 below 2 × its value at S = 0 while S slow calls wait: the slow calls held runtimes only for the first 10 s of 30 s (the rows marked † in section 3.1). The default of `PoolSettings::write_share` (D11) is open: the owner's decision.

**A hybrid was not measured.** The hybrid: write sessions on runtimes that take one call at a time (model (a)), and slow calls (and possibly jobs and `after` runs) on shared runtimes (model (b)). What the data lets one expect:
- For writes, the isolation of `a_big`: a loop or the memory limit of a call on a shared runtime does not reach a write session, so no write rolls back (subject 4). The writer waits only on hooks of write runtimes.
- For slow calls, about the rate and the memory of `b`: 51.2/s and about 11 MiB at S = 512 (subjects 1 and 3), with no starvation by the writes, because the two kinds do not share a queue.
- For hooks, about the numbers of `a` and `b` at S = 0 (about 0.9 ms p50), if the runtimes of the two kinds do not compete for the CPU cores.

What the data does not show:
- The hook p99 when the shared runtimes run JS on the same cores.
- Criterion 1 on the shared runtimes: with handles only, a global of a slow call still has no known call.
- Where a slow call that writes runs its write session, and where jobs and `after` runs go.
- The split of the runtimes between the two kinds, and how a cut on a shared runtime is seen by the other calls on it (subject 4 for `b` applies to them).

**What this leaves for 3b:** a route that waits 10 s on `fetch` holds a runtime in model (a). The 3b spec must say how slow routes run: a larger pool (about 0.25 MiB and one thread for each runtime), a limit for routes, a share of the queue for calls that are not write sessions, or a hybrid.

## 6. What each fact changes in the plan

| Fact | Result | Task that it changes |
|---|---|---|
| Risk 1, the pool model | Open: the owner's decision. Criterion 2 is false for each measured form of (b); model (a) with the queue of spec 7.5 starves the calls that are not write sessions | Task 12: the model, the default of `write_share` and the service of the queue are open: the owner's decision |
| Risk 1, the memory limit | The limit and the heap belong to the whole runtime | Task 12 (only if calls share a runtime): a recreation ends each call on it |
| Risk 2, the async runtime | Confirmed; the fallback is not necessary | Tasks 11 to 13 use `AsyncRuntime` |
| Risk 2, the lost wake-up | New fact | Task 12: a cut nested call, and the end of a call, must not leave the runtime with no poller. Use a driver task (`AsyncRuntime::drive`) or poll the runtime from the call of its pool thread |
| Risk 2, the memory limit | The thrown value is `null` | None: `Thrown::of` reads it. Task 12 tests it |
| Risk 2, the drop | No abort | Task 11 needs no special drop path |
| Spec 7.2, "pending with no job" | Promise pending and `!is_job_pending()` | Task 11 (the load) and Task 12 (a call that can never end) |
| Spec 7.3, work left behind | QuickJS cannot cancel it. Model (a) must recreate the runtime when `is_job_pending()` is true after a call | Task 12 adds "work left behind" to the causes of a recreation (spec 7.4) |
| Risk 3, the module | Confirmed; no `loader` feature | Task 11: features `["futures"]` only; `async_with!` is deprecated |
| Risk 3, the build | `external: Some(ResolvedExternal::Bool(true))` | Task 3 |
| Risk 4, the hook cost | About 7 µs for each hook call; 0.08 % of 5 s for 500 rows | None: the limits of decision 5 stay |
| Risk 5, the authorizer | The DDL action is not first; the actions in section 2 | Task 10 examines each action of a statement |
| Risk 5, the progress handler | The transaction stays open after a stop | Tasks 8 and 10: the writer rolls back by itself after a stop |
| Risk 5, the cost | +2.3 % for 10,000 inserts | None |
| Risk 6, the frames | `    at name (server/index.js:L:C)`, 1-based | Part 2, Task 5 |
| Risk 6, the source map | `sources` are relative to the map | Task 4 (or 3): set `sourcemap_path_transform`; part 2, Task 5 |

## 7. Corrections to the plan

1. `async_with!` is deprecated in `rquickjs` 0.15; the tests use `AsyncContext::async_with(async |ctx| ...)`.
2. The feature `loader` is not necessary. The final list is `["futures"]`.
3. The out-of-memory error at 16 MiB is `null`, not `InternalError: out of memory`. The test asserts `null`.
4. The authorizer: the DDL action is not always the first action. The test asserts the first actions of each statement in their order.
5. The source map: `sources` are relative to the directory of the map, not to the app. The test asserts `../server/helper.ts`.
6. The harness has two more files than the brief lists: `runtime.rs` (the runtime thread of the two models) and `pool.rs` (the queue). The two models share them.
7. Memory and threads come from `ps`, not from `getrusage` through `nix`. `getrusage` gives only the peak RSS, and no thread count. No new dependency.
8. Model (a) recreates the runtime when a call leaves work behind. Without that, a global of the work runs as part of the next call.
9. Model (b) needs a driver task for each runtime (the lost wake-up). The first full run of subject 4 had 6 panics of the harness in `b_ctx` (an interrupted load of a context); the harness now gives them as failures of the call, and subject 4 ran again.
10. Subject 4: `a_big` has 73 runtimes (64 + 8 + 1), so that the cut and each other call have a runtime. The cut takes a place as a write session, with a limit of 2 s.
11. Each subject ran 5 times.
12. `[[example]] test = true` in `crates/ferrobase-js/Cargo.toml`: a plain `cargo test` (the CI part `rest`) runs the 19 tests of subject 5, which hold the evidence for criteria 1 and 2. Part 2, Task 11 removes the entry with the harness.
13. A race in the harness: the runtime and the writer saw the same hook deadline, and the result was `Rejected("Timeout")` or `HookTimeout` by chance. The runtime now sends `TxRequest::TimedOut`, and the writer answers it as its own time-out.

## 8. What the owner must decide

1. **The pool model.** Criterion 2 is false for each measured form of (b). Model (a) with the queue of spec 7.5 starves the slow calls (and, by the code, jobs and `after` runs) under constant write load. A hybrid was not measured (section 5).
2. **The queue.** Whether calls that are not write sessions get a share of the service in model (a), so that they run under write load.
3. **The default of `write_share`.** The data does not answer whether the share keeps the hook p99 below 2 × while slow calls wait (section 5).
4. **More measurement.** A hybrid, a pool of contexts for candidate (i), or model (a) with a queue that does not starve: only on the owner's word.
5. **The noise.** The machine was busy (load 3.6 to 12). A run on a quiet machine can change the 99th percentiles. It cannot change criteria 1 and 2, or the counts of the slow calls.
6. **For 3b:** how slow routes run (section 5).
