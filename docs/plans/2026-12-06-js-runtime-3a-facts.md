# JS runtime 3a: the pool model, measured, and the facts of the runtime

Task 1 of `docs/plans/2026-12-06-js-runtime-3a.md`. Measured on 2026-12-06. The owner chooses the pool model. This file gives the numbers and the result of the criteria of spec 7.8; it does not choose. Fix round 1 corrected sections 3.1, 3.4, 4 to 8 (the starvation of slow calls in model (a), the forms that were not measured, the reason of the failures at the memory limit). Section 9 (measured on 2026-12-07, on the owner's word) adds the hybrid and model (a) with a queue that does not starve.

## 1. The machine and the method

- Apple M4 Pro, 14 cores (10 performance, 4 efficiency), 48 GiB, macOS 27.2.1, rustc 1.100.1.
- The harness: `crates/ferrobase-js/examples/pool_model/`, in the release profile.
- Command: `cargo run --release -p ferrobase-js --example pool_model -- all --runs 5 --seconds 30`. Subject 4 ran again after a fix (section 3.4).
- Each run is a new child process. Each cell is the median of 5 runs, with the range (lowest–highest) in brackets.
- `hook_compute` runs a loop of 52,000 turns. `calibrate` gave 46,000 to 48,000 turns for 0.9 ms. The loop is about 1 ms.
- Resident memory and the thread count come from `ps` (the current values). `getrusage` gives only the peak.

**The machine was busy.** The load average was 10.7 at the start, 3.6 to 12 during the runs, and 7.7 at the end. Other processes ran. Thus the 99th percentiles are noisy: one configuration gives 1.7 ms in one run and 16 ms in the next. Many values are near 16 ms and 23 ms. No model property explains these values. The cause found later (section 10): the harness writer waited for the disk (`synchronous = FULL`), and the WAL checkpoints inside a commit took up to hundreds of ms when other processes used the disk; it was not the OS scheduler. So the writes/s and the p99 of sections 3.1, 3.2, 3.4 and 3.6 are "disk-in" figures. Use the medians of the writes for each second with care too. The cancel tests (subject 5) do not depend on time.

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

**Note (2026-12-07).** The failures in this table were counted until 20 writes in a row committed after the cut. Section 9.4 counts in a longer window (until each loop has run a call that started after the cut), so a failure that comes after the 20 writes is in section 9.4 but not here. The loop rows here have a race: a hook deadline on the same runtime stopped the loop at 100 ms in some runs (section 9.4). The writer of this table waited for the disk (section 10).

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

**What the verdicts on candidate (i) mean.** The harness loads the bundle again in a new context for each call (`examples/pool_model/runtime.rs`, lines 761 to 771). The 36 % of criterion 4 and the 2.4 × of criterion 3 measure the cost of that load (about 90 µs for each call, subject 6). They are also disk-in figures (section 1 and section 10): the writer of Task 1 waited for the disk, and the second session of section 9 (no disk) did not run `b_ctx`. They are not verdicts on the cheapest sound form of candidate (i), which was **not measured**: a pool of contexts on each runtime, with one call on a context at a time, and a context discarded only after a cut. That form loads the bundle once for each context. What the data lets one expect for it: about the cost of (ii) for each call while contexts are reused; for 512 waiting calls, 512 contexts, so the memory of `b_ctx` (44.73 MiB, 62 KiB of JS for each waiting call); criterion 1 true, as for (i). Criterion 2 stays false for it: its contexts share the runtime's one thread and one heap (section 3.4).

**How much each model is better, by criterion:**
1. Model (a) is better: it knows the call of each global with no cost, because one call has the runtime. Candidate (i) does the same at about 90 µs and 62 KiB of JS for each call (a pool of contexts: not measured).
2. Model (a) (`a_big`) is better: a cut call took down 0 other calls, against 18 rolled-back writes (loop) or 2 writes, 3 slow calls and 2 jobs (memory) in model (b).
3. Model (b) is better when slow calls must run while writes go on: 51.2 slow calls/s against 0.27/s for `a` and 0.20/s for `a_share` at S = 512. `a_big` gets 49.8/s, with 12 × the memory and 37 × the threads of (b).
4. Equal within the noise for (ii): 95 %. Candidate (i) as measured is worse: 36 %.

## 5. The result of the criteria (the owner decides)

**Model (b) against the criteria of spec 7.8:** spec 7.8 asks that each criterion be true, and criterion 2 is false for each measured form of (b). Model (b) with handles only also fails criterion 1. This is a reading of the criteria, not a choice: the owner decides, and section 9.6 keeps model (b) as option E.

**What the criteria do not show: the cost of model (a) under write load.** With the queue of spec 7.5 (write sessions first), model (a) starves the slow calls while 16 connections write: 8 slow calls in 30 s for `a` and 6 for `a_share`, at each S ≥ 8 (section 3.1). A job and an `after` run take the same path in the queue, so they starve the same way (not measured). Spec 7.5 says that no call is lost without an `error` event, but it does not say that a call that is not a write session runs at all under constant write load.

**The share for write sessions.** It keeps the writes free of `server_busy` (0 against 22 to 26 for `a`). The data does not show whether it keeps the hook p99 below 2 × its value at S = 0 while S slow calls wait: the slow calls held runtimes only for the first 10 s of 30 s (the rows marked † in section 3.1). The default of `PoolSettings::write_share` (D11) is open: the owner's decision.

**The hybrid.** Write sessions on runtimes that take one call at a time (model (a)), and slow calls (and possibly jobs and `after` runs) on shared runtimes (model (b)). Task 1 did not measure it. On the owner's word of 2026-12-07 it was measured: section 9 has the numbers and the criteria. Section 9 confirms the first two expectations below, and it answers the four open points. Before that measurement, this is what the data let one expect:
- For writes, the isolation of `a_big`: a loop or the memory limit of a call on a shared runtime does not reach a write session, so no write rolls back (subject 4). The writer waits only on hooks of write runtimes.
- For slow calls, about the rate and the memory of `b`: 51.2/s and about 11 MiB at S = 512 (subjects 1 and 3), with no starvation by the writes, because the two kinds do not share a queue.
- For hooks, about the numbers of `a` and `b` at S = 0 (about 0.9 ms p50), if the runtimes of the two kinds do not compete for the CPU cores.

What the data does not show:
- The hook p99 when the shared runtimes run JS on the same cores.
- Criterion 1 on the shared runtimes: with handles only, a global of a slow call still has no known call.
- Where a slow call that writes runs its write session, and where jobs and `after` runs go.
- The split of the runtimes between the two kinds, and how a cut on a shared runtime is seen by the other calls on it (subject 4 for `b` applies to them).

**What this leaves for 3b:** a route that waits 10 s on `fetch` holds a runtime in model (a). The 3b spec must say how slow routes run: a larger pool (about 0.25 MiB and one thread for each runtime), a limit for routes, a share of the queue for calls that are not write sessions, or a hybrid (section 9).

## 6. What each fact changes in the plan

| Fact | Result | Task that it changes |
|---|---|---|
| Risk 1, the pool model | Open: the owner's decision. Criterion 2 is false for each measured form of (b); model (a) with the queue of spec 7.5 starves the calls that are not write sessions. The hybrid and `a_fair`: section 9 | Task 12: the model, the default of `write_share` and the service of the queue are open: the owner's decision. Section 9.6 says what each option changes |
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

**Status 2026-12-07:** the owner decided items 1 to 3: the hybrid with a context for each call (option D of section 9.6), arrival order on the write runtimes, and no `write_share`. The list below is the record of the questions.

1. **The pool model.** Criterion 2 is false for each measured form of (b). Model (a) with the queue of spec 7.5 starves the slow calls (and, by the code, jobs and `after` runs) under constant write load. The hybrid and model (a) with a queue that does not starve (`a_fair`) were measured on 2026-12-07: section 9 has the options and their costs.
2. **The queue.** Whether calls that are not write sessions get a share of the service in model (a), so that they run under write load. Section 9.2 has the measured share (`a_fair`) and what it does not solve.
3. **The default of `write_share`.** The data does not answer whether the share keeps the hook p99 below 2 × while slow calls wait (section 5). Under the hybrid, the write runtimes are the share, and `write_share` is not necessary (section 9.6).
4. **More measurement.** A pool of contexts for candidate (i): only on the owner's word. The hybrid and `a_fair` are measured (section 9).
5. **The noise.** The machine was busy (load 3.6 to 12). A run on a quiet machine can change the 99th percentiles. It cannot change criteria 1 and 2, or the counts of the slow calls.
6. **For 3b:** how slow routes run (section 5).

## 9. The hybrid, measured (2026-12-07)

The owner's decision of 2026-12-07: "measure hybrid" before the choice of the model. This section gives the numbers and the criteria of spec 7.8 for the hybrid. It does not choose the model. Each statement has a mark: **(measured)** for a number or a test of this harness, **(by reading)** for a result of the code or of the spec that no run shows.

### 9.1 What was measured, and how

**The subjects.**

| Name | What it is |
|---|---|
| `hW+N` | The hybrid. W write runtimes of model (a), one call at a time, for write sessions only. N shared runtimes of model (b), candidate (ii) "handles only", for each other call (slow calls and jobs). The shared runtimes hold 512 calls in all (512 / N each), so that no slow call waits in the queue at S = 512 |
| `h6+2` | The hybrid with the 8 runtime threads of `a` and `b`: 6 write runtimes and 2 shared runtimes |
| `h8+2`, `h8+1` | The 8 write runtimes of `a`, and 2 or 1 shared runtimes in addition |
| `hctx6+2` | `h6+2` with candidate (i) on the shared runtimes: an own context for each call |
| `a_fair` | Model (a) with a queue that does not starve: 8 runtimes; 2 take only write sessions (as `a_share`), and 2 others serve a waiting call that is not a write session first when they become free |

**The form of (b) for the shared runtimes: candidate (ii), handles only.** It is the best measured form of (b). In Task 1 it did 95 % of the writes of `a` at S = 0, against 36 % for candidate (i), and it held 512 waiting slow calls in 11.14 MiB, against 44.73 MiB for (i). Its known fault is criterion 1 for a global (section 4). `hctx6+2` measures (i) on the shared part, because the hybrid moves the cost of (i) off the write path.

**The harness.** `crates/ferrobase-js/examples/pool_model/hybrid.rs`: the two pools, and the route of a call by its class (a write session to a write runtime, each other call to a shared runtime). The runtime code is the code of Task 1 for each model. `a_fair` is one rule in `pool.rs`: a runtime of the last quarter serves a waiting call that is not a write session first.

**The first session is withdrawn.** A first session (commit 33031bb) mixed two states of the machine. In the slow state, the p99 was about 16 ms at about 9,000 writes/s; in the fast state, about 1.5 ms at about 17,000 writes/s. Most rows at S = 0 and each hybrid row came from the slow state, but `a`, `a_share` and `a_fair` at S = 512 came from the fast state. So its criteria 3 and 4 compared two noise values. The cause is the writer of the harness: SQLite's default `synchronous = FULL`, with WAL checkpoints that run inside a commit and wait for the disk. Other disk work of the machine stretched them (section 10). The CPU gate of that session did not see disk work. All figures below come from a second session; none comes from the first.

**The method of the second session.**

- **The writer does not wait for the disk.** The writer of the harness runs with `synchronous = OFF` for every subject, and the default automatic checkpoint (1,000 pages). Why this and not a calibration gate: the cause is one place (the fsync of the shared writer), and it is the same for each subject. With `OFF`, no disk state can enter any figure, and no run must be thrown away for a rule that depends on the subject's own load. A gate on a calibration load would also have to choose a threshold between the two states, and the subject itself changes the checkpoint rate. A direct probe (section 10) gave 0 commits over 5 ms in 20 s with `OFF`, against 14 over 100 ms with `FULL`. The subject is the pool, not the disk. Section 10 says what the disk means for the product.
- **Interleaved runs.** Run 1 of each configuration, then run 2 of each, and so on, so that a change of the machine's state hits each configuration alike.
- **A quiet machine.** As in the first session: each run waits until other processes use less than 4 cores, and a run after which they used 4 cores or more is thrown away and made again.
- **A fixed window for the slow calls.** The count of slow calls that ended is read by a timer at 25 s after the start of the window, before any other work. 25 s is not a multiple of the 10 s of a slow call, so no round of slow calls ends near the edge. The most is 2 × S.
- **Short calls for the cost of each call.** 512 calls of 10 ms that start again at once, on `b`, `h6+2` and `hctx6+2`. Their count in 25 s shows the cost of each call on the runtimes that run them.
- **A defined loop.** A cut that loops now starts its loop when no call of its runtime has an earlier deadline, so it runs to its own limit (section 9.4).
- As section 1 for the rest. Release build. Each cell is the median of 5 runs, each run a new child process, with the lowest and the highest value in brackets ("(low–high)"; one value: the 5 runs were equal). The load of subject 1: 16 connections send writes with the `before` hook with one `db.get` for 30 s. A slow call waits 10 s. S is 0 and 512 for each configuration, and 8 and 64 also for `h6+2` and `h8+2`.

**The machine in the second session.** Load average 8.1 at the start and 9.2 at the end; it includes the threads of the harness. In the kept runs, the other processes used 0.9 to 3.9 cores. 4 runs were thrown away (`a_fair` S = 512, `h8+2` S = 64, and "never ends" of `b` and of `h6+2`). The spread is small: writes/s at S = 0 27,866 to 29,956 for all eight configurations, and p99 0.70 to 1.10 ms. One kept run of `h8+2` at S = 64 is an outlier (17,261 writes/s, p99 6.88 ms); the median is not changed by it.

### 9.2 Subject 1: the hook while S slow calls wait

**(measured)** Medians of 5 interleaved runs, (low–high).

| Configuration | writes/s | p50 ms | p99 ms | server_busy | slow calls ended in 25 s | RSS MiB | threads |
|---|---|---|---|---|---|---|---|
| a, S = 0 | 29345 (29198–29486) | 0.53 (0.53–0.54) | 0.74 (0.70–0.87) | 0 | 0 | 26.25 (26.00–26.30) | 14 |
| a_share, S = 0 | 29236 (27866–29396) | 0.53 (0.53–0.54) | 0.74 (0.70–1.10) | 0 | 0 | 26.05 (25.45–26.06) | 14 |
| a_fair, S = 0 | 29280 (28744–29514) | 0.53 (0.53–0.54) | 0.75 (0.70–0.93) | 0 | 0 | 26.06 (25.88–26.27) | 14 |
| b, S = 0 | 28867 (28134–29269) | 0.54 (0.53–0.55) | 0.74 (0.71–1.02) | 0 | 0 | 25.92 (25.50–26.03) | 14 |
| h6+2, S = 0 | 29476 (28668–29956) | 0.53 (0.52–0.54) | 0.72 (0.70–0.94) | 0 | 0 | 26.12 (25.67–26.48) | 14 |
| h8+2, S = 0 | 29198 (28433–29613) | 0.54 (0.53–0.55) | 0.75 (0.71–0.97) | 0 | 0 | 26.62 (26.48–26.73) | 16 |
| h8+1, S = 0 | 29120 (27890–29316) | 0.54 (0.53–0.55) | 0.75 (0.72–1.08) | 0 | 0 | 26.25 (25.62–26.42) | 15 |
| hctx6+2, S = 0 | 29166 (28735–29363) | 0.54 (0.53–0.55) | 0.75 (0.72–0.96) | 0 | 0 | 26.16 (25.89–26.23) | 14 |
| h6+2, S = 8 | 29309 (28260–29706) | 0.53 (0.53–0.55) | 0.74 (0.70–0.82) | 0 | 16 | 26.22 (25.73–26.62) | 14 |
| h8+2, S = 8 | 29230 (28502–29424) | 0.53 (0.53–0.55) | 0.76 (0.71–0.79) | 0 | 16 | 26.72 (26.31–26.89) | 16 |
| h6+2, S = 64 | 29307 (28077–29638) | 0.53 (0.53–0.56) | 0.73 (0.71–0.84) | 0 | 128 | 26.52 (25.98–26.66) | 14 |
| h8+2, S = 64 | 29181 (17261–29435) | 0.53 (0.53–0.54) | 0.74 (0.71–6.88) | 0 | 128 | 27.12 (21.48–27.23) | 16 |
| a, S = 512 † | 18803 (18435–19368) | 0.56 (0.54–0.57) | 0.83 (0.73–0.84) | 23 (16–30) | 8 | 21.73 (21.47–21.88) | 14 |
| a_share, S = 512 † | 27940 (27492–28656) | 0.56 (0.56–0.57) | 0.80 (0.74–0.87) | 0 | 6 | 26.05 (25.91–26.38) | 14 |
| a_fair, S = 512 † | 29747 (27298–30058) | 0.53 (0.52–0.57) | 0.74 (0.71–0.80) | 0 | 8 | 26.89 (25.62–27.14) | 14 |
| b, S = 512 | 28549 (28236–28818) | 0.55 (0.54–0.55) | 0.79 (0.72–0.80) | 0 | 1024 | 29.73 (29.61–29.81) | 14 |
| h6+2, S = 512 | 29286 (29192–29426) | 0.53 (0.53–0.54) | 0.73 (0.71–0.75) | 0 | 1024 | 30.09 (30.02–30.19) | 14 |
| h8+2, S = 512 | 29324 (28887–29617) | 0.53 (0.53–0.54) | 0.72 (0.71–0.83) | 0 | 1024 | 30.72 (30.53–30.78) | 16 |
| h8+1, S = 512 | 29267 (28417–29625) | 0.54 (0.53–0.55) | 0.74 (0.70–0.78) | 0 | 1024 | 30.36 (30.02–30.56) | 15 |
| hctx6+2, S = 512 | 29283 (28755–29320) | 0.53 (0.53–0.54) | 0.77 (0.73–0.81) | 0 | 1024 | 75.02 (73.05–76.72) | 14 |

† The slow calls take runtimes before the writes start. In `a` they hold all 8 runtimes for the first 10 s, so the writes wait 5 s and get `server_busy`, and then no slow call starts again (section 3.1). In `a_share`, 6 runtimes; no slow call starts again. In `a_fair`, 6 runtimes for the first 10 s, then (by reading the rule of `release`) the 2 runtimes of the share take new slow calls each time theirs end, at about 10 s and 20 s. These rows are not "the hook while 512 slow calls wait".

**The starvation figure: slow calls that ended in the 25 s window at S = 512 (measured).** The window ends before any slow call of the third round can end, so the most is 2 × S = 1024, with no edge.

| Configuration | Ended in 25 s | What limits it |
|---|---|---|
| a | 8 (8–8) | The write queue is served first; only the 8 calls that started before the writes end |
| a_share | 6 (6–6) | As `a`, with 6 runtimes for slow calls |
| a_fair | 8 (8–8) | 6 calls that started before the writes, then at most 2 at one time (the share of the queue for the other calls), each 10 s long |
| b, h6+2, h8+2, h8+1, hctx6+2 | 1024 (1024–1024) | The length of a slow call: 512 places, no queue. This is 2 × S by construction; it shows that no write starves them, not their cost |

Task 1's figure "slow calls ended in 30 s" (section 3.1) had the same edge as the first session: the third round of 10 s ended near the end of the 30 s, and the counter was read after other work. The counts of `a` (8) and `a_share` (6) do not depend on the edge.

**The rule of `a_fair` (measured for 2 runtimes, by reading for the general rule).** Under constant write load, at most "the share" (here 2) other calls run at one time. So the rate of other calls is the share divided by the length of one call: 2 for each 10 s here, 2 for each 100 ms for calls of 100 ms. The 6 calls that started before any write are not part of that rate.

**The cost of each call on the shared runtimes: 512 short calls (measured).** Each call waits 10 ms, and its loop starts a new one at once. The count in 25 s is limited by the thread time of each call when the runtimes that run them are full.

| Configuration | short calls ended in 25 s | short calls/s | writes/s | p99 ms | RSS MiB |
|---|---|---|---|---|---|
| b, S = 512 of 10 ms | 1162741 (1162342–1163000) | 46,510 | 24284 (23849–24622) | 1.08 (1.00–1.15) | 28.28 (28.06–28.39) |
| h6+2, S = 512 of 10 ms | 924672 (921088–925952) | 36,987 | 28834 (28046–28952) | 0.80 (0.73–0.82) | 30.42 (30.05–30.45) |
| hctx6+2, S = 512 of 10 ms | 281060 (279415–281351) | 11,242 | 27258 (26433–27435) | 0.84 (0.82–0.87) | 80.84 (80.47–82.28) |

- **(measured)** On 2 shared runtimes, a context for each call runs 3.3 times fewer short calls than handles only (11,242/s against 36,987/s).
- **(by reading, from the measured rates)** In `h6+2` and `hctx6+2`, each of the 512 loops took 13.8 ms and 45.5 ms for a call of 10 ms, so the 2 shared threads were full. Then the thread time of one call is 2 / rate: about 54 µs with handles only and about 178 µs with a context for each call. The difference, about 124 µs, is the cost of a new context and a load of the bundle (Task 1, subject 6: about 90 µs on a free thread).
- **What this cost is, and what it is not (by reading).** For each call, `hctx6+2` runs `AsyncContext::full` and `ctx.eval` of the harness's script (`BUNDLE` in `examples/pool_model/runtime.rs`, about 50 lines of JS, compiled from source each time). It is not the load of an app's server module. The product's cost can be higher (a real bundle is larger, and a module has an evaluation step) or lower (bytecode compiled once and reused, fewer built-in objects in each context). So the 54 µs, 178 µs and 281,060 figures compare the two candidates in this harness only. The product figure needs its own measurement in the task that builds the shared pool.
- **(measured)** The short calls cost the writes little in the hybrid (98 % and 93 % of `a` at S = 0; p99 0.80 and 0.84 ms). In `b` the same calls share the threads of the hooks: 83 % of the writes, and p99 1.08 ms (1.46 × its value at S = 0).
- **The 93 % of `hctx6+2` is not explained (by reading).** The short calls make no database request, so they do not use the writer. They run on the 2 shared threads, not on the write runtimes. What remains: the 2 full shared threads take CPU, the memory allocator, and memory bandwidth (81 MiB RSS against 30 MiB for `h6+2`) from the threads of the writes. No run separates these causes.

**The baseline: Task 1, the first session, and this session (measured).** This session's writer does not wait for the disk, so its writes/s and p99 cannot be compared with the two others. The counts can.

| Number | Task 1 | First session | This session |
|---|---|---|---|
| a, S = 0: writes/s, p99 ms | 9456, 8.26 | 9655, 16.28 | 29345, 0.74 |
| a, S = 512: server_busy, slow calls ended | 22, 8 | 27, 8 | 23, 8 |
| a_share, S = 512: server_busy, slow calls ended | 0, 6 | 0, 6 | 0, 6 |
| b, S = 0: writes/s, p99 ms | 8965, 16.11 | 8915, 16.34 | 28867, 0.74 |
| b, S = 512: p99 ms, server_busy | 16.13, 0 | 13.53, 0 | 0.79, 0 |
| b, 512 waiting: RSS MiB, threads (subject 3) | 11.14, 14 | 11.31, 14 | 11.34, 14 |
| a, S = 512 (8 wait): RSS MiB, threads (subject 3) | 7.73, 14 | 7.88, 14 | 7.77, 14 |

### 9.3 Subject 3: memory and threads with 512 slow calls that wait

**(measured)** Medians of 5 interleaved runs, (low–high). No write load.

| Configuration | rest RSS MiB | rest threads | slow calls that wait | RSS MiB | threads | RSS KiB per waiting call | JS KiB per waiting call |
|---|---|---|---|---|---|---|---|
| a, S = 512 | 7.28 (7.20–7.38) | 14 | 8 | 7.77 (7.72–7.89) | 14 | 64 (60–66) | – |
| b, S = 512 | 7.41 (7.39–7.44) | 14 | 512 | 11.34 (11.25–11.38) | 14 | 7.81 (7.69–7.94) | 3.48 |
| h6+2, S = 512 | 7.44 (7.38–7.48) | 14 | 512 | 11.48 (11.44–11.56) | 14 | 8.22 (7.91–8.22) | 3.48 |
| h8+2, S = 512 | 7.94 (7.92–8.14) | 16 | 512 | 11.97 (11.92–12.23) | 16 | 8.06 (8.00–8.25) | 3.48 |
| hctx6+2, S = 512 | 7.55 (7.52–7.59) | 14 | 512 | 46.11 (45.98–46.17) | 14 | 77.12 (76.78–77.19) | 64.70 |
| a_big (520 runtimes), S = 512 (Task 1) | 135 | 526 | 512 | 136 | 526 | 2 | – |

The hybrid with 8 runtime threads (`h6+2`) has the memory and the threads of `b`. Each added runtime costs about 0.25 MiB and one thread (`h8+2` against `h6+2`).

### 9.4 Subject 4: what a cut call takes down in the hybrid

**(measured)** `h6+2`, and `b` as the baseline, interleaved. 64 other calls in flight: 16 write connections (on the 6 write runtimes of `h6+2`), 32 slow calls of 2 s and 16 jobs (on the 2 shared runtimes of `h6+2`). The cut has a limit of 2 s. The failures are counted until each of the 64 loops has run a call that started after the end of the cut, so that each call that was in flight during the cut has given its result. Section 3.4 (Task 1) counted only until 20 writes in a row had committed, a shorter window. "Longest job" is the longest job in the window; with no loop on its runtime it was 22 to 50 ms.

| Configuration | cut ms | longest job ms | failed writes | failed slow calls | failed jobs | rollbacks | recreations | ms to 20 writes in a row |
|---|---|---|---|---|---|---|---|---|
| b, loop | 2001 (2000–2001) | 2008 (2008–2011) | 19 (19–19) | 0 | 0 | 19 (19–19) | 0 | 0.80 (0.77–1.08) |
| h6+2, loop on a shared runtime | 2000 (2000–2000) | 2007 (2007–2008) | 0 | 0 | 0 | 0 | 0 | 0.67 (0.66–0.88) |
| h6+2, loop on a write runtime | 2000 (2000–2000) | 26.54 (26.51–26.59) | 0 | 0 | 0 | 0 | 1 | 0.78 (0.71–0.84) |
| b, wait | 2001 (2000–2001) | 23.02 (22.33–23.87) | 0 | 0 | 0 | 0 | 0 | 0.70 (0.65–0.77) |
| h6+2, wait on a shared runtime | 2003 (2002–2003) | 26.69 (26.54–47.48) | 0 | 0 | 0 | 0 | 0 | 0.68 (0.65–0.75) |
| b, memory | 223 (221–228) | 231 (228–237) | 2 (2–3) | 3 (1–3) | 2 (2–4) | 2 (2–3) | 1 | 1.30 (1.01–1.78) |
| h6+2, memory on a shared runtime | 266 (251–270) | 274 (258–277) | 0 | 16 (15–17) | 8 (7–9) | 0 | 1 | 0.75 (0.70–0.82) |
| h6+2, memory on a write runtime | 268 (236–271) | 26.54 (26.52–49.65) | 0 | 0 | 0 | 0 | 1 | 0.74 (0.69–0.75) |
| b, never ends | 2001 (2000–2001) | 22.42 (22.33–24.38) | 0 | 0 | 0 | 0 | 0 | 0.69 (0.67–0.72) |
| h6+2, never ends on a shared runtime | 2002 (2001–2003) | 26.75 (26.56–29.03) | 0 | 0 | 0 | 0 | 0 | 0.65 (0.61–0.76) |

- **The loop is now one defined case.** A loop ends at the earliest deadline of the active calls of its runtime (the interrupt handler, section 3.4). In the first session, the loop of `b` started at a random moment. When a hook (100 ms limit) was active on its runtime at that moment, the interrupt at the hook's deadline stopped the loop after about 100 ms; else the loop ran its 2 s. Per run, the failed writes were 19, 1, 19, 0, 0, and the cut took 2000 ms in 2 runs and 100 ms in 3: a race, not a property of the model or of the count. Now the loop starts only when no call of its runtime has an earlier deadline (`ctx.firstToEnd()` in the harness), so it runs to its own limit: the worst case. In `b` this gave 19 failed writes in each of the 5 runs. Task 1's "18 (0–19)" (section 3.4) had the same race.
- **A loop on a shared runtime (measured).** It holds the one thread of its runtime. Each other call on that runtime stops until the loop ends: the longest job took 2007 ms, against 22 to 50 ms with no loop. The calls on the other shared runtime and each write session went on: 0 failures, 0 rollbacks. The test `a_loop_on_a_shared_runtime_stops_the_calls_of_that_runtime_and_no_write_session` proves the two facts by the order of events: the write commits while the loop holds the thread, and the other call of that runtime runs after the loop's end.
- **For how long (by reading).** A loop runs until the earliest deadline of the calls on its runtime. On a shared runtime that is the limit of a call that is not a hook: 10 s for a job or an `after` run (`call_limit`), and the limit of a 3b route.
- **The memory limit on a shared runtime (measured).** The recreation ends each call on that runtime: 16 (15–17) slow calls and 8 (7–9) jobs, that is, the calls of one of the 2 shared runtimes. No write session failed and nothing rolled back. The test `the_memory_limit_on_a_shared_runtime_ends_its_calls_and_no_write_session` proves it. With fewer shared runtimes, each recreation ends a larger part of the other calls: `b` spreads the same 48 calls on 8 runtimes and lost 3 (1–3) slow calls and 2 (2–4) jobs, but also 2 (2–3) writes.
- **A cut on a write runtime (measured).** As `a_big` in Task 1: 0 other calls fail; the runtime is recreated.
- **No stall.** With the writer that does not wait for the disk, the longest time to 20 writes in a row after a cut was 1.78 ms, and no job took more than 50 ms apart from those on a looping or recreated runtime. The first session had two stalls of about 3.9 s (section 10).

### 9.5 The hybrid against the criteria of spec 7.8

| Criterion | `h6+2` (handles only on the shared runtimes) | `hctx6+2` (a context for each call on the shared runtimes) |
|---|---|---|
| 1. Rust knows the top-level call of each primitive call, also of a global | **False (measured).** True on the write runtimes (model (a)). False on the shared runtimes of the hybrid: a global of a cut call makes a database request and a log event after the cut (`criterion_1_a_global_of_a_cut_shared_call_is_not_refused_with_handles_only`), and work left behind makes a database request (`criterion_1_work_left_behind_on_a_shared_runtime`). The handles of a cut call are refused (`criterion_1_the_handles_of_a_cut_shared_call_are_refused`). One part improves on model (b): a global `db` of a call on a shared runtime is never part of a hook's transaction, because no hook runs there (`writer_scope_a_global_db_of_a_shared_call_is_never_in_a_hooks_transaction`). **(by reading)** This stays true only while no transaction of a shared call is open on its own runtime (section 9.6) | **True (measured)** on the shared runtimes of the hybrid: the global of a cut call and work left behind are refused (`criterion_1_a_global_of_a_cut_shared_call_is_refused_with_a_context_for_each_call`, `criterion_1_work_left_behind_on_a_shared_runtime`); true on the write runtimes (model (a)) |
| 2. A cut call ends no write transaction of another call | **True for client write sessions (measured):** 0 failed writes and 0 rollbacks for the 4 cuts on a shared runtime and the 2 cuts on a write runtime, and the two tests of section 9.4. Model (b): 19 writes roll back for a loop that runs to its limit, 2 (2–3) at the memory limit. **Condition (by reading):** a transaction of a call on a shared runtime must not run its hooks or its callback on that runtime (section 9.6) | The same (by reading: the shared runtimes of `hctx6+2` run the same runtime loop; its subject 4 was not run) |
| 3. At S = 512, p99 ≤ 2 × its value at S = 0, no `server_busy`; and (a) cannot do the same, or needs > 2 × the memory | **True (measured).** p99 0.73 ms against 0.72 ms (1.01 ×); 0 `server_busy`; 1024 slow calls ended in 25 s (the most). `a`, `a_share` and `a_fair` starve the slow calls (8, 6 and 8 ended). `a_big`, which does not starve them, needs 136 MiB and 526 threads (Task 1) against 11.48 MiB and 14 threads (12 ×) | **True (measured).** p99 0.77 ms against 0.75 ms (1.03 ×); 0 `server_busy`; 1024 ended. Memory 46.11 MiB against 136 MiB for `a_big` (2.9 ×) |
| 4. At S = 0, ≥ 90 % of the writes/s of (a) | **True (measured).** 29476 against 29345 (100 %). `h8+2`: 29198 (99 %); `h8+1`: 29120 (99 %) | **True (measured).** 29166 (99 %) |

`b` in this session, for comparison **(measured)**: criterion 3 p99 0.79 against 0.74 ms (1.07 ×), 0 `server_busy`; criterion 4 98 %. With 512 short calls, `b` drops to 83 % of the writes (section 9.2).

**The result (by reading the table).** `h6+2` passes criteria 2, 3 and 4, with the condition of criterion 2. It fails criterion 1 on the shared runtimes, as model (b) with handles only does. `hctx6+2` passes all four, with the same condition. Its costs: about 35 MiB more for 512 waiting calls (46.11 against 11.48 MiB), and about 124 µs more thread time for each call on a shared runtime, so 3.3 times fewer short calls on the same 2 shared runtimes (section 9.2; the cost of a context and of the harness's small script, not of an app module: the product figure needs its own measurement). For calls that wait 10 s, that cost does not show: each kind ended the most (1024). The criteria of spec 7.8 were written for model (b) against model (a); the owner decides whether they apply to the hybrid as they are.

**The write runtimes (by reading).** `h6+2` gives write sessions 6 runtimes, not 8, and makes the same writes/s as `a` (measured). That holds only with a writer that does not wait for the disk (`synchronous = OFF`). With the product's default (`FULL`), a stall of the writer holds every write runtime, and fewer write runtimes give `server_busy` sooner: the first session's 10 `server_busy` came from `h6+2` (section 10). So the criteria 3 and 4 above are true for the hybrid with the disk out of the writer. **With the disk in, the hybrid's answer to criterion 3 is not measured** (section 9.7): in 10 runs no stall was long enough to give `server_busy` in any model, and the p99 values were too spread to rank the hybrids. For options C and D, the number of write runtimes is a setting to choose with the disk in mind; by reading, model (b) is less exposed to `server_busy` from the disk than any pool whose write sessions hold whole runtimes.

### 9.7 The pools with a writer that waits for the disk (measured 2026-12-07)

**The method.** As section 9.1, but the harness writer had `synchronous = FULL` (the product's default; `POOL_MODEL_WAIT_FOR_DISK=1`, subject `hdisk`). S = 512, slow calls of 10 s, interleaved, 5 runs, two sessions one after the other. Session 1: load 4.8 at the start and 7.8 at the end; session 2: load 6.5 and 4.3. In the kept runs other processes used 1.2 to 3.9 cores. 2 runs were thrown away in each session.

**Medians (low–high).**

| Configuration | Session 1: p99 ms | Session 1: server_busy | Session 2: p99 ms | Session 2: server_busy | Session 2: writes/s |
|---|---|---|---|---|---|
| a † | 1.94 (1.65–19.36) | 24 (16–31) | 2.60 (1.51–8.27) | 31 (23–32) | 9207 (9086–11250) |
| b | 3.29 (1.62–11.64) | 0 | 1.74 (1.55–16.10) | 0 | 15387 (12583–16883) |
| h6+2 | 16.25 (1.55–23.52) | 0 | 16.10 (1.67–23.50) | 0 | 9490 (8011–16616) |
| h8+2 | 16.40 (1.63–23.55) | 0 | 16.23 (12.50–16.96) | 0 | 9577 (8179–10083) |
| hctx6+2 | 23.46 (1.56–25.36) | 0 | 16.13 (2.04–23.43) | 0 | 11034 (8685–15205) |

† As in section 9.2: the `server_busy` of `a` come from the first 10 s, while the slow calls hold all 8 runtimes.

**Per run, session 2 (p99 ms, in the order of the runs).** `b`: 1.55, 1.74, 1.96, 16.10, 1.55. `h6+2`: 1.75, 16.10, 16.24, 23.50, 1.67. `h8+2`: 12.50, 16.32, 16.96, 16.23, 16.23. `hctx6+2`: 8.41, 16.18, 2.04, 23.43, 16.13. `a`: 2.03, 8.23, 2.60, 8.27, 1.51. Session 1 has no per-run values.

**What this shows, and what it does not.**

- **(measured)** No run of `b` or of a hybrid had `server_busy`: no stall reached 5 s in these 20 minutes. So `server_busy` cannot rank the models here; the first session's one case (10 in `h6+2`) is the only measured `server_busy` that came from the disk.
- **(measured)** The p99 of `b` was low (under 2 ms) in 4 of 5 runs of session 2, and its median was the lowest in the two sessions. The hybrids were near 16 ms in most runs. The writes/s of `b` were higher too. With the disk in, `b` did better than the hybrids at S = 512 in this measure.
- **(by reading)** A possible cause: when the writer waits for the disk, the 16 connections of the hybrids wait for one of 6 or 8 write runtimes, and that wait adds to their time; in `b` they do not wait for a place. No run separates this from other causes. The hybrids cannot be ranked among themselves: their ranges overlap.


### 9.6 What the hybrid leaves open, and the options

**What a slow call may do under the hybrid (by reading).**

- **A record write (`db.create` and others) with no hook:** as in each model. It goes to the writer as its own command and holds no runtime.
- **A record write whose collection has a `before` or `beforeCommit` hook.** Spec 8.4 runs the hooks on the runtime of the caller ("the session is a second handle to R itself"). On a shared runtime, that puts a write transaction on a runtime with other calls. Then a loop or the memory limit of another call on it can end that transaction, as in model (b) (19 and 2 (2–3) rolled-back writes in section 9.4). Criterion 2 is then false for these writes. With handles only, the writer scope is a state of the runtime, so a global `db` of another call joins the transaction (`writer_scope_a_global_db_of_another_call_joins_the_hooks_transaction_with_handles_only`). The other way: the write takes a lease of a write runtime for its hooks. The lock order becomes "shared place, then write runtime, then writer". It has no cycle, because a write runtime never waits for a shared place. The cost: the write waits in the queue of write sessions (5 s at most, then `server_busy`), as a client write does (p50 about 0.53 ms in section 9.2). A hook chain still uses one runtime, but not the caller's runtime.
- **`db.transaction(run)`.** The callback is JS of the caller. It runs on the caller's runtime, so it cannot move to a write runtime. On a shared runtime, the transaction and its writer scope share the thread with other calls. A loop of another call holds the callback until the 1 s limit of `db.transaction`, and the transaction rolls back. So criterion 2 is false for an explicit transaction of a shared call, and criterion 1 needs candidate (i) for its writer scope. The options: refuse `db.transaction` on a shared runtime (jobs and `after` runs use `db.batch`, or run on a write runtime), or accept the risk for these transactions only.

**Where jobs and `after` runs go (by reading, with the measured figures).**

- **On the shared runtimes.** They do not starve under write load: no write session uses their queue (the slow calls of section 9.2 stand for them). A loop of one of them holds the others on its runtime for up to its 10 s limit. The memory limit ends each of them on that runtime: a job counts one attempt, and an `after` run is lost with an `error` event. With 2 shared runtimes, that is half of them (section 9.4). Their writes and transactions follow the rule above.
- **On the write runtimes.** They keep the isolation of model (a) and the writer scope of a runtime. They starve under write load with the queue of spec 7.5, as in `a` (section 3.1), unless a share of the write runtimes serves them first, as in `a_fair` (at most the share at one time: 2 in section 9.2).

**The options for the owner.** None is chosen here.

| Option | What it costs (the measured numbers are in sections 9.2 to 9.4) | What it changes in Tasks 12 to 15 | What it changes in plan 2 |
|---|---|---|---|
| A. Model (a), the queue of spec 7.5 as written | Calls that are not write sessions starve under constant write load: of 512, only the 8 that started before the writes ended in 25 s. 512 waiting slow calls need 520 runtimes (136 MiB, 526 threads) | None | None. 3b must size the pool for slow routes |
| B. Model (a) with `a_fair` (a share of the queue for the other calls) | No starvation to zero, but at most the share (here 2) other calls at one time under write load: 2 for each length of a call (2 for each 10 s here), after the ones that started before the writes. It does not solve the slow route of 3b: each slow call still holds a whole runtime | Task 12: a setting (for example `PoolSettings::other_share`) and the rule of `release`; test P4 changes (a free runtime of the share goes to `After` or `Job` first); one test as `a_fair_a_runtime_of_the_share_for_other_calls_goes_to_a_waiting_other_call_first`. Tasks 13 to 15: none | None. 3b must size the pool for slow routes |
| C. The hybrid, handles only on the shared runtimes (`h6+2`) | Criterion 1 false on the shared runtimes. Two runtime loops (model (a) and model (b), with a driver task for each shared runtime). The memory limit on a shared runtime ends each call on it (half of the slow calls and jobs with 2 shared runtimes). A loop holds the calls of its shared runtime up to its limit. Writes and transactions of shared calls need the rule above. With a writer that waits for the disk (the product's default), each write session holds a whole write runtime while the writer waits, so the number of write runtimes decides how soon `server_busy` comes (by reading); its criterion 3 with the disk in is not measured, and `b` had the lower p99 then (section 9.7) | Task 12: two pools in one `Pool` (`write_runtimes`, `shared_runtimes`, `runtime_calls`); `Class::Write` to the write runtimes, `After` and `Job` (and 3b routes) to the shared runtimes; `write_share` goes; the recreation of a shared runtime answers each call on it; the tests of section 9.4 as P tests; L1 to L3 on both kinds. Task 13: a write with hooks from a shared call leases a write runtime (spec 8.4 changes), and `db.transaction` on a shared runtime is refused or accepted at risk; the writer scope stays a state of a write runtime. Tasks 14, 15: none (the sync server takes `Class::Write`) | As "if the owner chose model (b)" in plan 2, for the shared runtimes only: Task 1 (an `after` run takes a place), Task 3 (a job permit is a place; a recreation counts one attempt for each job on the runtime, test R8), Task 4 (a span is entered at each turn of a call on a shared runtime), Task 6 (`--shared-runtimes`, `--runtime-calls`), Task 10 (the fault tests assert the stated result for the calls of a recreated shared runtime, and that no write session fails) |
| D. The hybrid, a context for each call on the shared runtimes (`hctx6+2`) | As C (also for the write runtimes and the disk), but criterion 1 true. About 65 KiB of JS for each waiting call (46.11 MiB for 512, against 11.48); about 124 µs more thread time for each call on a shared runtime (a new context and a load of the bundle), so 3.3 times fewer short calls on 2 shared runtimes (11,242/s against 36,987/s). These figures are for the harness's script of about 50 lines, compiled for each call, not for an app module; the product cost can be higher or lower and needs its own measurement in the task that builds the shared pool. A pool of contexts may cut the load cost: not measured | As C, and Task 11's runtime gets a context for each call on the shared runtimes (a map from the call id to its context). With (i), the writer scope can be a state of the call, so `db.transaction` on a shared runtime is possible for criterion 1 (criterion 2 stays false for it) | As C |
| E. Model (b) | Criterion 2 false: a cut call rolls back writes of other calls (section 9.4: 19 for a loop that runs to its limit, 2 (2–3) at the memory limit). Calls that are not write sessions share the threads of the hooks (512 short calls: 83 % of the writes) | The table "If the owner chooses model (b)" of plan 1 | The table "If the owner chose model (b)" of plan 2 |

**For 3b (by reading).** Under C and D, a slow route runs on a shared runtime and holds a place, not a runtime: 512 waiting routes cost about 4 MiB (C) or 39 MiB (D), and no thread. Under A and B, each waiting route holds a runtime (about 0.25 MiB and one thread).

## 10. A finding for the owner: the single writer waits for the disk

**What the first session showed (measured), and why (by reading).** Two runs of subject 4 had about 3.9 s with no write commit, and in the same seconds the jobs took up to 4.8 s. One run of `h6+2` at S = 0 had 10 `server_busy`. The writes and the jobs share only one thing: the writer thread (a job's `db.get` is a command of the writer). 10 is 16 connections less 6 write runtimes: the 6 runtimes were held by write sessions that waited on the writer, and the other 10 writes waited more than 5 s for a runtime.

**The cause (measured with a direct probe).** A Python script with the `sqlite3` module of the machine, on the same machine, with no harness: WAL, one insert and one commit for each row, 20 s for each setting. Other processes used 2.9 cores; the load was 4.9.

| Setting | Commits in 20 s | Commits over 5 ms | Commits over 100 ms | Longest commit |
|---|---|---|---|---|
| `synchronous = FULL`, `wal_autocheckpoint = 1000` (SQLite's default) | 344,467 | 22 | 14 | 863 ms |
| `synchronous = FULL`, `wal_autocheckpoint = 0` (no automatic checkpoint) | 406,925 | 137 | 3 | 495 ms |
| `synchronous = OFF`, `wal_autocheckpoint = 1000` | 1,974,076 | 0 | 0 | 5 ms |

With `FULL`, a commit waits for the disk, and an automatic checkpoint inside a commit waits for it again. Other disk work of the machine makes these waits long. The CPU gate of the harness does not see disk work. With `OFF`, no commit waited more than 5 ms. The harness now uses `OFF` (section 9.1), and the second session had no stall.

**What it means for the product (by reading; no product code was changed).**

- The product writer (`crates/ferrobase-data/src/database.rs`) uses `synchronous = FULL` by default (the option `wait_for_disk`), with SQLite's automatic checkpoint. So it has the same waits: on this machine, commits up to 0.5 to 0.9 s, and stalls of seconds when other processes use the disk.
- **The effect depends on the model (by reading).** A write session takes its place first and then the writer (spec 8.2, the lock order). While the writer waits for the disk, each write session that holds a place waits too. In model (a) and in the write runtimes of a hybrid, a place is a whole runtime: when all of them are held, a new write waits in the queue, and after 5 s it gets `server_busy` (spec 7.5), although no JS is slow. In model (b), a place is one of 8 × 128, and the thread of the runtime stays free while its sessions wait, so the queue fills much later. So with a writer that waits for the disk, `server_busy` would rank model (b) best, then model (a) and a hybrid with 8 write runtimes, then `h6+2` (6 write runtimes) worst. The 10 `server_busy` of the first session came from `h6+2` at S = 0: 16 connections less 6 write runtimes.
- **What a session with the disk in showed (measured, section 9.7).** In 10 runs for each of `b`, `h6+2`, `h8+2` and `hctx6+2` at S = 512, no run had a stall of 5 s, so no run had `server_busy`: the ranking above is not measured. The p99 of `b` was lower than that of the hybrids in most runs.
- So the 5 s queue limit of spec 7.5 counts the disk's time as well as the time of the hooks. A `server_busy` is then not proof that the pool is too small or that a hook is slow. The log events for `server_busy` should be read with this in mind, and the owner can decide whether the limit, the checkpoint policy (for example a checkpoint off the write path) or the `wait_for_disk` default needs a decision. Under the hybrid, the shared runtimes are not held by write sessions, but their calls still wait for the writer when they write.

**Decided 2026-12-07.** The owner chose the pool model (option D of section 9.6) and the rule of the writer. Section 11 has the measurement for the writer, and spec section 8.10 has the rule.

## 11. The writer and the disk, measured on Linux (2026-12-07)

**Why.** Section 10 found that the single writer waits for the disk. This section measures the choices for the writer on the production system (Linux), with no pool and no JS. The owner's decision from it is in spec section 8.10: `synchronous = NORMAL`, the automatic checkpoint in line (SQLite's default), no checkpoint thread, and a new database id after a stop that was not clean.

**The machine and the method (measured on one machine).** Debian 13, ext4, a hardware RAID controller, SQLite 3.46.1. One writer. One insert and one commit for each row. Each variant ran 20 s, 3 rounds; each figure is the median of the 3 rounds. The raw log of the runs is not a tracked file.

**The variants.**

| Name | What it is |
|---|---|
| FULL, in line | `synchronous = FULL`, SQLite's automatic checkpoint at 1,000 pages, inside the writer's commit (the product before the decision) |
| NORMAL, in line | `synchronous = NORMAL`, the same automatic checkpoint (the decision) |
| NORMAL, in line at 8,000 pages | As above, with `wal_autocheckpoint = 8000` |
| A checkpoint thread alone | `wal_autocheckpoint = 0` on the writer; a second connection on its own thread runs PASSIVE checkpoints |
| A checkpoint thread with a ceiling | As above, and the writer runs a checkpoint itself when the WAL has 8,000 frames |

**With no other load on the disk (measured).**

| Variant | Commits/s | p99 of a commit, ms | Longest commit, ms | The WAL |
|---|---|---|---|---|
| FULL, in line | 4286 | 0.41 | 2 | starts again |
| NORMAL, in line | 15101 | 0.108 | 5 | starts again |
| NORMAL, in line at 8,000 pages | 18198 | – | 26 | starts again |
| FULL, a checkpoint thread alone | 1133 | – | – | never starts again: 193 MiB in 20 s |
| NORMAL, a checkpoint thread alone | – | – | – | never starts again: 3.4 to 4.0 GiB in 20 s |
| FULL, a checkpoint thread with a ceiling | 3676 | – | – | the writer ran the checkpoint itself almost each time |
| NORMAL, a checkpoint thread with a ceiling | 12250 | – | – | the writer ran the checkpoint itself almost each time |

**With other load on the disk (measured).**

| Variant | Commits/s | p99 of a commit, ms | Longest commit, ms |
|---|---|---|---|
| FULL, in line | 2288 | 13.7 | – |
| NORMAL, in line | 11745 | 0.112 | 34 |

**The longest commit of all variants and all rounds (measured):** 75 ms. No commit took more than 100 ms in any variant.

**What this shows (measured, on this machine).**

- NORMAL in line makes about 3.5 times the commits of FULL in line with no other load (15101 against 4286), and about 5 times with other load on the disk (11745 against 2288). Its p99 does not change with the other load (0.108 and 0.112 ms); the p99 of FULL goes from 0.41 to 13.7 ms.
- A separate checkpoint thread alone is not a solution: its PASSIVE checkpoints never let the WAL start again, so the WAL file grows without an end (193 MiB with FULL, 3.4 to 4.0 GiB with NORMAL, in 20 s), and FULL falls to 1133 commits/s.
- A checkpoint thread with a ceiling on the writer's side gives fewer commits than the in-line checkpoint (3676 against 4286 with FULL, 12250 against 15101 with NORMAL): the writer ran the checkpoint itself almost each time, so the thread only adds cost.
- A larger `wal_autocheckpoint` (8,000 pages) gives more commits (18198) and a longer longest commit (26 ms against 5 ms). The owner's decision: no larger `wal_autocheckpoint`.

**The limits of this measurement.**

- One machine. Its RAID controller makes a sync fast (about 0.2 ms). On storage with a slow sync, each figure of FULL is lower, and a checkpoint (which syncs under each setting) takes longer.
- A small database and short runs (20 s). A large database has larger checkpoints.
- The storage of a production system is not known.
- No reader ran. A long read holds the WAL (spec section 8.10, the ceiling); the growth of a WAL that cannot start again is the figure of the checkpoint thread alone.
- macOS is not measured here: Linux is the production system.

**What the decision means for durability (by reading SQLite's documentation; not measured).** With NORMAL in WAL mode, SQLite does not sync at each commit. It syncs the WAL before each checkpoint. So a power loss or a crash of the operating system can lose the commits after the last such sync, and the database stays consistent. A crash of the server process loses no commit. Spec section 8.10 says what the server does after a stop that was not clean.

**What each fact changes in the plan.**

| Fact | Result | Task that it changes |
|---|---|---|
| NORMAL in line is the fastest variant that keeps the WAL small | The writer's setting | Plan 1, Task 11W |
| A published `seq` can roll back at a power loss | A new database id after a stop that was not clean | Plan 1, Task 11W |
| A WAL that cannot start again grows by gigabytes in seconds at the full write rate | A ceiling for the WAL file, above which the writer stops the reads that run | Plan 1, Task 11W (it proves the facts of SQLite that the ceiling uses, first) |
| No commit over 100 ms on this machine | The 5 s wait for a write runtime stays; it is wall time, and the spec says so | None |

## 12. The facts of a context for each call (2026-12-07)

**Why.** Spec section 21, risk 9. The call engine of Task 12B (spec 7.1, 7.3, 18.1 Q9 and Q14) depends on these facts. The harness of Task 1 loaded a script, not an ES module, in each context, so it did not prove them.

**The method.** Tests in `crates/ferrobase-js/tests/quickjs_facts.rs`, with `rquickjs` =0.15.0 (feature `futures`) alone, no pool code. Each test ran on macOS and on Linux (Debian 13, the production system). Each test was made to fail one time by a mutation of the test (the right column), and the mutation was then removed. Fix round 1 (after the review) corrected fact 3, added the facts of the drop order, and added the load of the product's module `ferrobase:server` in a second context, which found a difference (fact 1b).

| # | Fact | Test | macOS | Linux | The mutation, and how the test failed |
|---|---|---|---|---|---|
| 1 | An ES module loads in a second context of one runtime, with its own module state | `an_es_module_loads_in_a_second_context_with_its_own_module_state` | true | true | The module is declared in the first context only, and the second context gets the first context's `next`: the results are `(1, 2, 3)`, not `(1, 2, 1)` |
| 1 | A change to `Array.prototype`, `Object.prototype` or a global in one context is not seen in another | `a_change_to_the_built_ins_of_one_context_is_not_seen_in_another_context` | true | true | The check runs in A, not B: `false,false,false` |
| 1b | **Different.** `AsyncContext::full` (`JS_NewContext`) gives the global `DOMException` only to the first context of a runtime: `JS_AddIntrinsicAToB` adds it only while the runtime has no class `DOMException`. A context of `AsyncContext::custom::<intrinsic::All>` gets it each time, and has no `atob`/`btoa` | `only_the_first_full_context_of_a_runtime_has_the_global_dom_exception` | true | true | Expect `DOMException` in the second full context: the second context gives `undefined` |
| 1b | So the product's module `ferrobase:server` (`src/server_module.js` reads `DOMException` at its load) loads in the first `full` context of a runtime and throws `ReferenceError: DOMException is not defined` in the second | `the_server_module_does_not_load_in_a_second_full_context_of_a_runtime` | true | true | The second context is made with `custom::<All>`: its load succeeds |
| 1b | In two contexts that have `DOMException` (`custom::<All>`), `ferrobase:server` and an entry module load in each, with their own table of registrations and their own module state | `the_server_module_loads_in_a_second_context_with_its_own_table_and_module_state` | true | true | Expect both registrations in the first table: each table has one |
| 2 | Rust holds the resolve function of a promise and resolves it later; the JS after the promise runs only then | `rust_resolves_a_promise_that_it_holds_and_the_js_goes_on` | true | true | Rust resolves before the first `idle()`: `out` is `after` where `before` is expected |
| 2 | The jobs of one resolve run to their end before the next resolve, so the JS between two resolves belongs to one context | `the_jobs_of_one_resolve_run_before_the_next_resolve` | true | true | Rust resolves A and B before the first `idle()`: the list is `[1, 3, 2, 4]`, not `[1, 2]` |
| 3 | A dropped context with **no job in the queue** runs no JS later and frees its memory and its objects (`obj_count` back to the value before the context); another context of the runtime still runs. The test runs a job of the context to its end before the drop | `a_dropped_context_with_a_promise_that_nothing_resolves_runs_no_js_and_frees_its_memory` | true | true | Rust resolves the held promise before the drop: the marks are `[1, 9]`, not `[1]` (a job in the queue at the drop runs) |
| 3 | **Different from the first statement.** A job left in the queue by a stopped call runs at the start of the next turn, also when its context is dropped: an interrupt inside `idle()` stops a job of A while A has one more job queued; `idle()` returns the error and the job stays in the runtime's one queue (`JS_EnqueueJob` keeps the job's context alive); A is dropped; B queues its own job; the next `idle()` runs A's job first: marks `[1, 2]` | `a_job_left_in_the_queue_by_a_stopped_call_runs_at_the_start_of_the_next_turn` | true | true | Expect `[2]`: the marks are `[1, 2]` |
| 3 | The left job runs on the clock of the next turn. When A's left job loops, the interrupt set for B's turn stops it; that `idle()` returns the error, and B's own job does **not** run in it (marks `[1]`); B's job runs in the `idle()` after that (marks `[1, 2]`) | `a_left_job_runs_under_the_interrupt_of_the_next_turn_and_holds_the_job_of_that_turn` | true | true | Expect `[1, 2]` after B's turn: the marks are `[1]` |
| – | An interrupt in one context leaves the other context, and the interrupted context, usable when the handler returns false again (for the turn limit). The loop has an end (10^7 turns), so a handler that never fires fails the test instead of a hang | `an_interrupt_in_one_context_leaves_the_other_context_usable` | true | true | (a) The test does not clear the flag: `1 + 1` in B throws. (b) The handler never sets the flag: the loop ends and `expect_err` fails, with no hang |

**The drop order (fix round 1).** Each case was proved by the reviewer and verified here, on macOS and Linux. The aborting cases run in a child process of the test binary (`std::env::current_exe()` with the variable `FERROBASE_FACTS_ABORT_CASE`); the parent asserts that the child printed its line before the drop of the runtime, that it ended by `SIGABRT`, and that its standard error names `list_empty(&rt->gc_obj_list)` (`JS_FreeRuntime`, `quickjs.c:2776`).

| Case | Test | Result | The mutation, and how the test failed |
|---|---|---|---|
| A resolve function dropped after its context and before the runtime: memory and objects free, no abort | `a_resolve_function_dropped_after_its_context_frees_the_context` | safe | The resolve function is dropped before the context: the "keeps the context" check fails |
| A plain `Persistent` that outlives its context and is dropped before the runtime: memory and objects free, no abort | `a_persistent_that_outlives_its_context_and_not_the_runtime_is_safe` | safe | The `Persistent` is dropped before the first measure: the "keeps the 8 MiB" check fails |
| A held resolve function in a cycle (the native closure of the context holds the cell) kept to the drop of the runtime | `a_held_resolve_function_in_a_cycle_to_the_runtime_drop_aborts_the_process` | abort | The resolve function is dropped before the runtime: the child does not abort |
| A `Persistent` of a plain function that outlives the runtime | `a_persistent_that_outlives_the_runtime_aborts_the_process` | abort | The `Persistent` is dropped before the runtime: the child does not abort |
| A native closure that holds a `Persistent` of its own context's global object, with no promise | `a_native_closure_that_holds_a_persistent_of_its_context_aborts_the_process` | abort | The closure does not hold the `Persistent`: the child does not abort |

The abort is in release builds too: `rquickjs-sys` defines `NDEBUG` only with its feature `disable-assertions`, and the workspace turns on only `futures` (the reviewer's finding; this round ran the tests in a release build on Linux, and the three children aborted).

**The counters (measured).** Fact 3: `malloc_size` with the context that holds 8 MiB, and after the drop: macOS 8,562,936 and 104,200 bytes; `obj_count` 187 before the context and 187 after its drop. The resolve function dropped after its context: macOS 8,510,864 bytes while it is held, 30,576 after its drop. Linux: fact 3 8,559,064 and 109,544 bytes, `obj_count` 187 and 187; the resolve function 8,504,400 and 30,688 bytes. The tests of the drop order also passed in a release build on Linux (the three children aborted).

**The rule of the drop order (a fact of the engine; how the engine obeys it is Task 12B's design).** Every `Persistent` (functions, promises, module promises, namespaces, objects) is dropped before the runtime. No JS value is held in Rust state that a value of the same runtime owns (native closures, userdata, class fields not marked by `Trace`) without a removal path: such a value is a cycle that the QuickJS GC cannot see. The engine keeps resolve and reject functions in a map that it owns, keyed by (call, request); it removes the entries of a call at the call's end or cut, before the drop of the context; and it clears the map and every other `Persistent` before the drop of the runtime, in `Drop` and at each recreation.

**What each fact changes in the plan.** Facts 1 (with an ES module of a test) and 2 are true. Two facts differ from the first statement, and the owner decides each before Task 12B starts:

1. **Fact 3:** "a dropped context with no job in the queue runs no JS; a job left in the queue by a stopped call runs at the start of the next turn", on the clock of that turn, and it holds the next turn's own job when it is stopped. So "a cut call runs no JS after the cut" (spec 7.3, 18.1 Q9) is not true of the engine as it is. **Task 12B waits for the owner's decision** on the remedy (options are being probed); this task designs none.
2. **Fact 1b:** a second `AsyncContext::full` context of a runtime has no `DOMException`, so the product's `ferrobase:server` does not load in it. The context of a call needs another way to get `DOMException` (for example, `custom` with the intrinsics that the product needs); the choice is for the owner or Task 12B, and this task makes none.

**Decided 2026-12-07 (the owner, with section 13):** a runtime for each call on the shared threads. The two differences above then do not occur between calls: each call has its own job queue, and its one context is the first full context of its runtime.

## 13. The job queue, the remedies, and a runtime for each call (2026-12-07)

**Why.** Section 12, fact 3: a job that a stopped call leaves in the queue runs in the turn of the next call. This section holds the probes of the engine's job queue, the five remedies that were examined, and the measurement that the owner used for the decision.

**The method.** Probe tests in a scratch copy of commit 25394d1 (`tests/jobs_drain.rs`, `tests/jobs_aborts.rs`, `tests/rt_cost.rs`), with `rquickjs` =0.15.0 (QuickJS-ng 0.18.0) alone. The scratch copy is not kept: section 13.7 names the probes that Task 12B adds to `tests/quickjs_facts.rs`. A probe that calls `rquickjs::qjs::*` needs `unsafe`; the workspace forbids it, so no such probe goes into the product. Each probe ran on macOS and on Linux. "By reading" means a line of `quickjs.c` in `rquickjs-sys` 0.15.0 or of `rquickjs-core` 0.15.0, and no probe.

**The machines.** macOS: Apple M4 Pro, 14 cores; load average 5 to 18 during the runs; a JS loop of 10^7 turns takes 65 ms. Linux: Debian 13, Intel Xeon X5650 (2010), 24 threads; load average 15 at the start, 11 at the end; the same loop takes 261 ms.

### 13.1 The facts of the engine

| # | Fact | Evidence | macOS | Linux |
|---|---|---|---|---|
| J1 | A job holds a plain pointer to its context, with no reference count (`e->ctx = ctx`). The values of the job keep their own contexts alive, not the context that queued it | By reading: `quickjs.c:2577` | – | – |
| J2 | The context of the job at the head of the queue is readable before the job runs: `JS_GetPendingJobContext`. `JS_ExecutePendingJob` gives the context only after the run, and `rquickjs` gives it to the caller only for a failed job | By reading: `quickjs.c:2593`, `2603`; `rquickjs-core/src/runtime/job_error.rs:135`. Probe `a6` | true | true |
| J3 | No function removes a job from the queue. Only `JS_FreeRuntime` frees the queue | By reading: `quickjs.c:2725` to `2731` | – | – |
| J4 | The interrupt counter belongs to a context. It starts at 0, so a new context polls the handler at its first function entry. Each poll sets it to 10,000. A poll point is each entry of `JS_CallInternal` (also for a native function) and each backward jump of a loop | By reading: `quickjs.c:573`, `8899` to `8918`, `18344`, `19421`. Probe `a1a` | true | true |
| J5 | With the handler at "stop" all the time, a job of a context that was stopped before made 4,999 host calls (`for (;;) mark(i)`) before it stopped | Probe `a1b` | 4,999 | 4,999 |
| J6 | JS cannot catch the interrupt: `try`/`catch`/`finally`, a promise `catch` and `finally`, an async function before and after an `await`, an outer async function that awaits the stopped one, a generator `finally`, a microtask. The promise of the stopped job stays pending | By reading: `quickjs.c:21194`, `21800`, `56178`. Probe `a2` (7 cases, no mark) | true | true |
| J7 | A host function can throw an error that JS cannot catch (`JS_ThrowInternalError`, then `Err(rquickjs::Error::Exception)`) | By reading: `quickjs.c:8735`. Probe `a2b` (3 cases, no mark) | true | true |
| J8 | Server code can throw such an error itself: `throw new InternalError('x')` is not caught by its own `catch`. So "an error that JS cannot catch" does not mean "the interrupt fired": the engine reads its own flag | By reading: `quickjs.c:43281`. Probe `a2c` | true | true |
| J9 | `AsyncRuntime::idle()` returns at the first job that throws, and the later jobs stay in the queue. With no interrupt and no cut: a microtask of A throws, and A's next job runs at the next `idle()` | By reading: `rquickjs-core/src/runtime/async.rs:263`. Probe `a4c` (marks `[1, 2]`) | true | true |
| J10 | `rquickjs` keeps the exception of each failed job in the runtime (the last 32). The exception holds its context. The 8 MiB of an ended call stay until 32 more jobs fail | By reading: `job_error.rs:25`, `opaque.rs:252`. Probes `a5b`, `a5c` (`obj_count` 187 before, 377 and 373 after), `a5d` (free after 32 more errors) | true | true |
| J11 | A `FinalizationRegistry` callback is a job of the context that made the registry. A GC that A's allocation starts puts B's callback into the queue in A's turn, and it runs there | By reading: `quickjs.c:64001`. Probe `a4b` (the head job is B's; mark 77) | true | true |
| J12 | When A calls the resolve function of a promise of B (Rust gave it to A), the job has A's pointer and B's values (J1). After the drop of A the job points to freed memory | Probes `a1c`, `x1` | the process ends with `SIGSEGV` | no crash: a new context gets the freed address and the job runs (silent use of freed memory) |
| J13 | At a stop inside a turn, each job of the queue has the context of the stopped call, for jobs of a promise, of `queueMicrotask`, of an async function, of a dynamic `import()` and of a rejection with no handler, while another call waits on a promise that Rust holds. J11 is the known exception | Probe `a4a` (5 jobs, 1 context) | true | true |
| J14 | A stopped call can leave jobs that never end under the handler at "stop": a loop that forks (`f(); f()` after each `await`) still had jobs after 200,000 jobs. One loop ends: `for (;;) await null` after 2,500 jobs, a promise chain after 1,667, a native microtask loop after 3,334, 16 async loops after 40,000 | Probe `a3` | 336 MB after 200,000 jobs (1.6 s, debug build) | 384 MB (6.0 s) |
| J15 | A runtime with jobs in its queue (a plain job, an async loop, a loop that forks, a `FinalizationRegistry`) drops with no abort after the drop of its context; no job runs. With the jobs in the queue, `obj_count` is not 0 (208) | By reading: J3. Probe `x4` | true | true |
| J16 | A call that ends clean leaves `obj_count` 0 after the drop of its context and a GC, also with a `FinalizationRegistry`, a `WeakRef` and cyclic garbage; an empty runtime has `obj_count` 0. A resolve function that Rust still holds leaves 196 | Probes `x2`, `x5` | true | true |
| J17 | A runtime that is kept (`std::mem::forget`) with a leftover does not abort. The drop of that runtime aborts (`SIGABRT`, `quickjs.c:2776`), in a debug and in a release build | Probes `x2`, `x3`; section 12, the drop order | true | true |

Thus fact 3 of section 12 has two more causes than the interrupt (J9, J11), and a second context has no `DOMException` (section 12, fact 1b).

### 13.2 The five remedies

| Design | Verdict | Evidence |
|---|---|---|
| A. Drain: mark the call dead, the handler at "stop", run the queue to its end, drop the context | Works with conditions. Probe `e1`: the next turn runs only its own job, and `obj_count` is back to the value before the call (macOS and Linux). It needs the engine's own job loop with `unsafe` FFI (J2, J9, J10), natives that refuse (J7), and a bound, because a drain can have no end (J14). Up to 10,000 poll points of JS run before each stop (J4, J5) | `e1`, `a1b`, `a3`, `a5a` |
| B. Recreate the shared runtime after a stop that leaves a job | Works, and ends each other started call of the runtime (up to 255). A loop in an async function is the common cause. It does not cure J9, J10, J11 or `DOMException` | Section 13.3, the last row |
| C. A hook of the runtime for jobs | Fails: no supported function removes or tags a job (J3). `JS_SetPromiseHook` and `JS_SetHostPromiseRejectionTracker` only tell. A patch of about 14 lines of C (`JS_DropJobsOfContext`) would do it; the owner holds engine patches back | By reading |
| D. The fallback of spec 18.1, Q9 (spawned futures, refused primitives) | Fails for the harm that was proved: JS of a cut call still runs on the clock of another call (section 12, fact 3; J5) | Section 12 |
| E. A runtime for each call, many runtimes on one OS thread | Works. The queue, the heap, the memory limit, the interrupt handler and the GC belong to one call; the drop of the runtime frees its jobs (J3, J15). Costs: section 13.3 and 13.4 | `rt_cost`, `x2`, `x4`, `x5`, `m1` |

**The decision (2026-12-07, the owner): design E.** The memory limit of a call on a shared thread is 16 MiB. A shared thread has a total cap. 139 to 758 MiB for 512 waiting calls is accepted.

### 13.3 The cost of a runtime for a call

Release build, median of 20 with the lowest and the highest. "Set-up" is: make it, set the natives, load `ferrobase:server` (20,896 bytes) and the entry module, run the jobs. The natives of the probe are stubs. "Small" is an entry module of 335 bytes with 6 registrations. "Big" is a made module of 153,005 bytes (the small one and 1,500 small functions); no real app bundle exists yet. C is a context in a runtime that lives; R is a new runtime with one context.

| Number | macOS C | macOS R | R/C | Linux C | Linux R | R/C |
|---|---|---|---|---|---|---|
| Set-up, small, µs | 325 (321–495) | 388 (371–509) | 1.19 | 1,394 (1,373–1,472) | 1,484 (1,470–1,681) | 1.06 |
| Set-up, big, µs | 4,710 (4,655–5,692) | 4,748 (4,689–5,740) | 1.01 | 18,362 (18,179–21,075) | 19,276 (18,656–30,033) | 1.05 |
| `AsyncContext::full` alone, µs | 33 (27–122) | – | – | 171 (131–423) | – | – |
| `AsyncRuntime::new` with limits and handlers, µs | – | 7 (6–18) | – | – | 24 (23–33) | – |
| The end of a call, small, 1 other call alive, µs | 40 (39–120) | 36 (35–71) | 0.9 | 181 (179–207) | 146 (144–148) | 0.8 |
| The end of a call with the others alive (256 small), µs | 6,391 (5,380–8,557) | 36 | 0.006 | 54,501 (40,268–66,391) | 146 | 0.003 |
| The end of a call with the others alive (128 big), µs | 23,650 (21,744–27,449) | 312 (303–357) | 0.013 | 82,255 (72,208–102,500) | 983 (961–1,394) | 0.012 |
| One GC, small: the runtime with 256 contexts, against one runtime, µs | 7,337 (6,237–8,565) | 15 (14–33) | – | 56,699 (55,778–95,795) | 363 (324–698) | – |
| One GC, big: the runtime with 128 contexts, against one runtime, µs | 26,242 (24,453–28,090) | 93 (83–177) | – | 83,833 (81,657–84,889) | 599 (491–659) | – |
| `malloc_size` for each call, small, bytes | 127,190 | 193,192 | 1.52 | 134,498 | 203,840 | 1.52 |
| `malloc_size` for each call, big, bytes | 1,049,616 | 1,351,864 | 1.29 | 1,112,774 | 1,437,152 | 1.29 |
| `RuntimeThread::start` (thread, runtime, context, the real natives, load), small and big, µs | – | 434 (401–553); 4,840 (4,698–5,629) | – | – | 1,705 (1,575–4,974); 20,032 (19,544–20,499) | – |

- The load of the bundle is the cost in the two forms. A runtime adds 5 to 19 % to the set-up.
- **A finding against a shared heap.** The end of a context needs a GC of the whole runtime (the context is a cycle), and each GC walks the heap of each call. With 256 small contexts one GC takes 7 ms on macOS and 57 ms on Linux, inside the turn of one call. 256 contexts of the big bundle (346 MB) do not fit in the 256 MiB limit of a shared runtime.

### 13.4 The memory of 512 calls that wait

Each number is from its own process; resident memory from `ps`, after the 512 loads. The runtimes had a limit of 32 MiB each; the one runtime of the contexts had no limit.

| Bundle | 512 runtimes, macOS | 512 runtimes, Linux | 512 contexts in one runtime, macOS | 512 contexts in one runtime, Linux |
|---|---|---|---|---|
| Small | +144.1 MiB (288 KiB for each; `malloc_size` 94.3 MiB) | +139.2 MiB (278 KiB; 99.5 MiB) | +71.4 MiB (142 KiB; 62.2 MiB) | +69.1 MiB (138 KiB; 65.7 MiB) |
| Big | +773.1 MiB (1,546 KiB; 660.1 MiB) | +758.0 MiB (1,516 KiB; 701.8 MiB) | +569.8 MiB (1,139 KiB; 512.8 MiB) | +560.6 MiB (1,121 KiB; 543.7 MiB) |

A runtime for each call costs 2.0 times the resident memory of a context for the small bundle and 1.35 times for the big one. The resident memory did not fall after the drop of the 512 runtimes, on the two systems: the allocator keeps it for the next calls.

### 13.5 The memory limit of one runtime

Probe `m1`: two runtimes on one thread, each with a limit of 16 MiB; B holds 8 MiB; A fills its heap with strings of 64 KiB. The results are the same on macOS and on Linux, but for the two numbers of the first row.

| Subject | Result |
|---|---|
| Is the limit exact? | It is never passed. The allocation that fails leaves `malloc_size` 23,736 bytes (macOS) and 41,632 bytes (Linux) below the limit |
| What the call sees | `InternalError: out of memory` in this probe. When no memory is left for the error object, QuickJS throws `null` (`JS_ThrowOutOfMemory`, `quickjs.c:8805`): see the correction below |
| Can the call catch it? | Not the `InternalError` form (`js_set_uncatchable_error`, `quickjs.c:8735`): a `try`/`catch` in A around the allocation does not run its `catch`. **Corrected 2026-12-09:** the `null` form can be caught (below) |
| The call after the error | `1 + 1` runs. After A frees its data, an allocation of 8 MiB works again |
| The other runtime on the thread | Its `malloc_size` does not change (8,508,696 on macOS, 8,501,896 on Linux), and an allocation of 4 MiB there works |
| The drop of a runtime at its limit | `obj_count` is 0 after the drop of its context; no abort |

Not measured: a total cap by a shared allocator (`AsyncRuntime::new_with_alloc`). The total of a thread is at most its count of runtimes times the limit.

**Correction (Task 12B, 2026-12-09; the owner's decision (a)).** The limit throws `null` when the allocation of the error object fails too, and `null` is an ordinary value: a `catch` of server code catches it, and so does a promise of the engine (a `then` reaction, `Promise.all`). Which form comes depends on the heap at the failure, on the two systems. Each row is a fill in a `try`/`catch` (`catch` returns a text) in a runtime of 16 MiB:

| Fill | Plain runtime, no module, macOS | Plain runtime, no module, Linux | Call of the engine (`ferrobase:server` loaded), macOS | Call of the engine, Linux | Facts test (module loaded, no engine), macOS | Facts test, Linux |
|---|---|---|---|---|---|---|
| strings of 64 KiB | not caught | not caught | caught `null` | not caught | not caught | not caught |
| small objects `a.push({ i: a.length })` | not caught | **caught `null`** | caught `null` | **caught `null`** | caught `null` | **caught `null`** |
| small strings | – | – | caught `null` | not caught | caught `null` | not caught |
| strings of 1 KiB | – | – | caught `null` | not caught | not caught | not caught |
| one growing array | – | – | not caught | not caught | not caught | not caught |

(The Linux column of the facts test: brokkr, Debian 13, a debug build, 2026-12-10. The test passes in a release build too; its lines were not read there.)

"Not caught" is always the `InternalError` form; no fill gave a caught `InternalError` or another value. The smallest program on Linux: `rquickjs::Runtime` with `set_memory_limit(16 MiB)`, `Context::full`, `let r = 'not caught'; try { const a = []; for (;;) a.push({ i: a.length }) } catch (e) { r = 'caught ' + String(e) } r` gives `caught null`.

What a caller sees: a call that does not catch the error ends `OutOfMemory` (the engine reads `InternalError: out of memory` and `null` as out of memory; a call's own `throw null` reads the same). A call that catches the `null` form goes on under the same limit, and can end with its own result. Memory stays bounded by the limit, time by the deadline and the turn limit (a load: the load limit), and the runtime of a shared call is dropped at the end of the call. Two consequences seen in the tests: `Promise.all` over a sparse array of 2^32 − 1 holes can catch the `null` form and go on until its time limit (`tests/native_loops.rs`); a chain `const again = () => Promise.resolve().then(again)` that reaches the limit in the `null` form catches it, and the rejection goes back through the chain while the heap is at the limit, which took more than 240 s with the engine's load on macOS (2 to 4 s in a plain runtime): such a load ends by its load limit (`tests/load.rs`). Test: `the_null_form_of_the_memory_limit_can_be_caught` (`tests/quickjs_facts.rs`).

**A job that runs out of memory inside `db.transaction` (plan 2 races, item 3, 2026-12-10).** The wrapper of `db.transaction` catches the throw of its function and awaits a `rollback` request. When the limit came in the `null` form, the wrapper catches it, and the promise machinery of the await can fail to allocate at the limit too: the call is left pending with no job and no request open, and the engine ends it as `NeverEnds`. When the limit came in the `InternalError` form, the call ends `OutOfMemory`. Which one comes is the heap at the failure (this section): Linux gave `NeverEnds` once in a full run. Either end drops the call's handle of the transaction, which rolls back, and the writer goes on. The test `primitives.rs::the_end_of_a_call_rolls_back_its_open_transaction_and_the_writer_goes_on` asserts the set of the two ends, the rollback and the next write.

### 13.6 The guard at the end of a call

A leftover `Persistent` aborts the process at the drop of its runtime (J17). With a runtime for each call that drop comes at the end of each call. The guard, from J15 and J16: the engine drops each `Persistent` that it holds, drops the context, and, when the queue has no job, runs the GC and reads `obj_count`. 0: it drops the runtime. Not 0: it keeps the runtime and does not drop it. When the queue has a job (a stopped call), `obj_count` is not 0 for that reason (J15), so the guard cannot judge: the engine drops the runtime, which frees the jobs. What stays open: a leftover in a stopped call that left a job aborts the process; the tests of the engine prove that a stopped call leaves no `Persistent`.

### 13.7 The facts tests that Task 12B adds

The probes that state lasting facts of the engine go into `crates/ferrobase-js/tests/quickjs_facts.rs` as the first step of Task 12B. Each uses the safe API only.

| Test | Fact | Probe |
|---|---|---|
| `a_new_context_polls_the_interrupt_handler_at_its_first_entry` | J4: with the handler at "stop", `mark(1)` in a new context fails and makes no mark | `a1a` |
| `no_js_catches_the_interrupt` | J6: the 7 cases; no mark; the promise is pending | `a2` |
| `server_code_can_throw_an_error_that_it_cannot_catch` | J8 | `a2c` |
| `idle_returns_at_a_job_that_throws_and_leaves_the_next_jobs` | J9: after the first `idle()` a job is pending; a loop of `idle()` until `Ok` runs each job (marks `[1]`) | `a4c` |
| `a_job_error_keeps_the_context_of_its_call_in_the_runtime` | J10: `obj_count` after the drop of the context is above its value before the context | `a5c` |
| `a_runtime_drops_with_jobs_in_its_queue_and_runs_none` | J15: a stopped call with a job, an async loop and a loop that forks; the context and the runtime drop; no mark; `obj_count` is not 0 before the drop of the runtime | `x4` |
| `a_clean_call_leaves_no_object_after_the_drop_of_its_context` | J16: `obj_count` 0, also with a `FinalizationRegistry`, a `WeakRef` and cyclic garbage; and 0 for an empty runtime | `x2`, `x5` |
| `a_leftover_resolve_function_is_seen_in_obj_count_and_a_kept_runtime_does_not_abort` | J16, J17: `obj_count` above 0; the test forgets the runtime | `x2` |
| `the_memory_limit_of_one_runtime_does_not_touch_another_runtime_of_the_thread` | Section 13.5: the limit is not passed; the error is not caught; the other runtime allocates | `m1` |
| `the_first_context_of_each_runtime_has_dom_exception_and_loads_the_server_module` | Two runtimes on one thread, one `full` context each: each has `DOMException`, and `ferrobase:server` loads in each with its own table | `rt_cost` |

The abort of J17 has its tests (section 12, the drop order). J2, J5, J11, J12, J13 and J14 are facts of a runtime that many calls share; the product has no such runtime for calls, and the write runtimes have one context, so these get no test.

### 13.8 What the facts change in the plan

| Fact | Change |
|---|---|
| The decision for design E | Spec 7.1 to 7.5, 7.8, 13, 18.1; Tasks 12B, 12C and 12D |
| J9 | Each turn of each kind of runtime calls `idle()` again until it returns `Ok` or the interrupt fired (Task 12B) |
| J10 | On a write runtime the kept exceptions hold values of the one context; they are freed at a recreation. On a shared thread they go with the runtime of the call |
| J15, J16, J17 | The guard of section 13.6 at each drop of a runtime (Task 12B) |
| Section 13.5 | An out-of-memory error ends one call on a shared thread; no recreation there (spec 7.4, Q12) |
| Section 13.3, the GC | No shared heap for calls. The cost of a call with a real bundle is still not measured (Task 12C, step 5) |

## 14. The cost of a runtime for a call, with the engine (Task 12C, 2026-12-10)

`crates/ferrobase-js/examples/call_load.rs`, release build, 20 runs for each bundle and each system; each number is the
median of the 20 runs with the lowest and the highest. One run: a shared `RuntimeThread` with one place, 16 MiB for a
call and a turn limit of 1 h runs 10,000 calls of a job one after the other, first with no idle runtime and then with
one; the time is from `begin` to `Ended`. `malloc_size` is that of one loaded call runtime that waits at a request.
The resident memory (from `ps`) is that of the process with 0, 128 and 512 calls that wait (a thread of 512 places),
measured before the timings in the same process. The example adds to each bundle one job that waits at `__test.wait`,
and `jobs.define('call-load', () => {})` to a bundle with no job (each of the three).

**The machines.** macOS: Apple M4 Pro (Mac16,7), 14 cores; the load average of the last minute during the runs was
very high (median 70 to 102, from 9 to 250): other work ran on the machine, so the macOS times are noisy, mostly the
99th percentiles. Linux (the production system): brokkr, Debian 13, kernel 6.12, x86_64 Xeon E5-2680 v4, 24 cores; load
median 8 to 17 (from 1.5 to 121).

**The bundles.** No real app bundle exists yet: the example app has no server code until Task 14 and plan 2, Task 8.
- "Example": `ferrobase build --app example`: `server/index.js` is 0 bytes (only the module `ferrobase:server`
  loads).
- "Npm": the server code of `crates/ferrobase-build/tests/fixture-server-pure` (a `before` hook that imports a pure
  ESM module and a pure CommonJS module), built in a copy of the example app: 1,581 bytes.
- "Made": a made module of 169,970 bytes (1,500 small functions in a table, in the form of the big module of section
  13.3, which had 153,005 bytes).

| Number | Example, macOS | Example, Linux | Npm, macOS | Npm, Linux | Made, macOS | Made, Linux |
|---|---|---|---|---|---|---|
| A call with a new runtime, median, µs | 623 (542–1,305) | 1,964 (1,942–2,046) | 1,453 (748–1,519) | 2,162 (2,140–2,213) | 6,468 (5,870–13,100) | 18,112 (17,750–18,556) |
| A call with a new runtime, 99th percentile, µs | 5,463 (2,449–46,423) | 2,506 (2,129–5,396) | 29,720 (10,111–87,789) | 2,817 (2,223–5,686) | 34,474 (6,391–145,389) | 23,034 (19,065–26,701) |
| A call on the idle runtime, median, µs | 18 (13–29) | 66 (56–72) | 24 (13–27) | 68 (62–75) | 43 (39–86) | 139 (125–143) |
| A call on the idle runtime, 99th percentile, µs | 216 (25–787) | 94 (77–209) | 239 (29–1,430) | 88 (75–125) | 64 (50–1,549) | 182 (141–291) |
| `malloc_size` of a loaded call runtime, bytes (limit 16,777,216) | 215,680 (1.3 %) | 228,504 (1.4 %) | 224,664 (1.3 %) | 238,384 (1.4 %) | 1,330,840 (7.9 %) | 1,417,060 (8.4 %) |
| Resident memory, 0 calls waiting, KiB | 4,368 | 4,944 | 4,464 | 5,004 | 8,280 | 7,744 |
| Resident memory, 128 calls waiting, KiB | 44,384 | 43,144 | 45,552 | 44,348 | 202,072 | 196,064 |
| Resident memory, 512 calls waiting, KiB | 164,336 | 158,518 | 168,888 | 163,184 | 786,808 | 764,860 |
| Resident memory of one waiting call (512 less 0, divided by 512), KiB | 312 | 300 | 321 | 309 | 1,521 | 1,479 |

The memory numbers vary little (the lowest and the highest are within 1 % of the median, except one npm run on macOS
that read 25,792 KiB at 512: a reading of `ps` while the system compressed memory). The made module agrees with
sections 13.3 and 13.4: set-up 4,748 µs (macOS) and 19,276 µs (Linux) there, 6,468 and 18,112 µs here; one waiting call
1,546 and 1,516 KiB there, 1,521 and 1,479 KiB here. The small module of section 13.3 (335 bytes) took 388 and 1,484 µs;
the example and npm bundles here take 0.6 to 2.2 ms, because the engine's load also has the real natives, the
registration table and the table check of each call.

What the numbers say for the defaults (the owner decides):
- **The idle runtime.** With one idle runtime a clean call costs 18 to 139 µs in place of 0.6 to 18 ms: 30 to 130 times
  less. Its cost is the module state that the next call sees (spec 7.3) and the memory of one runtime for each idle one.
- **The places of a thread.** A loaded call runtime uses 0.2 MiB (the small bundles) to 1.4 MiB (the made module) of
  its 16 MiB, so the 16 MiB limit is far above the need of a call that only loads. 128 places of 16 MiB (2 GiB) hold
  in practice 39 to 190 MiB of resident memory when 128 calls wait; the 2 GiB is the case in which each call fills
  its heap.
- **The limit.** A real app bundle is not measured: plan 2, Task 8 runs the example again with the example app's
  server code and adds its numbers here.

### 14.1 The cost of a call through the pool (Task 12C fix round 1, 2026-12-10)

The numbers above are the engine alone (`begin` to `Ended` on a `RuntimeThread`). The review of Task 12C measured a
call through the pool (`Pool::place` and `Place::run`) on an idle runtime at 124 µs median against 66 µs for the
engine alone (Linux, the example's `ok` job): each call had a bridge OS thread that moved the std events of the
engine to the tokio channel of `Place::run`, and with 4 shared threads of 128 places, 512 waiting calls made 522 OS
threads. The fix round removed the bridge (the engine sends to the tokio channel itself, `EventSink::Tokio`). With 512
calls that wait, the OS threads of the process are now the count before them (`tests/shared_threads.rs`: 11 and 11
on Linux and on macOS; 11 and 523 on macOS before the fix).

`call_load` now also measures `place_*`: the time from `Pool::place` to the result of `Place::run`, one call after
the other on a current-thread tokio runtime, with a pool of one write runtime and one shared thread of one place. Linux
only (brokkr, as above), release build, 20 runs for each bundle, 10,000 calls each; the median of the 20 runs with the
lowest and the highest. The load average of the last minute at the start of the runs: median 30 (from 16 to 127) for
the example bundle, 36 (from 9 to 140) for the npm bundle, 24 (from 9 to 185) for the made module: other work ran on
the machine, mostly the 99th percentiles are noisy. The engine columns of the same runs are beside them.

| Number, µs | Example, engine | Example, pool | Npm, engine | Npm, pool | Made, engine | Made, pool |
|---|---|---|---|---|---|---|
| A call with a new runtime, median | 1,960 (1,949–1,985) | 1,973 (1,960–2,008) | 2,167 (2,138–2,189) | 2,186 (2,162–2,222) | 18,149 (17,884–18,600) | 18,191 (17,820–18,970) |
| A call with a new runtime, 99th percentile | 3,216 (2,393–5,748) | 3,229 (2,517–5,519) | 3,550 (2,214–4,721) | 3,632 (2,258–4,517) | 24,660 (22,139–27,764) | 23,759 (20,848–31,369) |
| A call on the idle runtime, median | 68 (55–73) | 78 (67–88) | 67 (55–74) | 75 (65–86) | 135 (124–143) | 148 (132–162) |
| A call on the idle runtime, 99th percentile | 104 (74–130) | 116 (91–227) | 121 (83–195) | 131 (83–473) | 209 (141–524) | 264 (172–397) |

The engine numbers agree with the table of section 14 (1,964 / 66 µs there for the example bundle, 1,960 / 68 µs
here; the made module 18,112 / 139 µs there, 18,149 / 135 µs here). The pool adds 8 to 13 µs to the median of a call on the
idle runtime (78 against 68 µs for the example bundle; the review's 124 µs with the bridge) and 13 to 42 µs to the
median of a call with a new runtime (inside the spread of the runs). The memory numbers of the same runs equal those of section 14
within 1 %.

### 14.2 The example app with its real server code (plan 2, Task 8, Step 3b, 2026-12-11)

The bundle: `ferrobase build --app example` after Task 8 (a guard, two `before` hooks, a `beforeCommit` hook, an
`after` hook, the job `note-digest`, the generated field references and the filter module of the client):
`server/index.js` is 17,744 bytes. `call_load <dir>/server/index.js 10000 --empty-job`, release build, 3 runs on each
system; each number is the median of the 3 runs with the lowest and the highest. `--empty-job` runs the added empty
job, not `note-digest`, which reads its payload and the database that the tool does not give: so the time is the load
of the real bundle and a call that does nothing. The engine has the `rust-alloc` feature of `rquickjs` (the ruling
after review 6 of 3a). Linux: brokkr (as above), 24 cores; the load average of the last minute at the start of the
runs: median 7.4 (from 3.4 to 20.9). macOS: the M4 Pro (as above), 14 cores; load median 370 (from 214 to 409): other
work ran on the machine, so the macOS 99th percentiles are noisy.

| Number | Linux | macOS |
|---|---|---|
| A call with a new runtime, engine, median, µs | 4,705 (4,638–4,718) | 1,527 (1,513–1,823) |
| A call with a new runtime, engine, 99th percentile, µs | 5,563 (4,810–6,626) | 3,653 (3,284–26,018) |
| A call with a new runtime, pool, median, µs | 4,776 (4,742–4,785) | 1,518 (1,453–1,524) |
| A call on the idle runtime, engine, median, µs | 81 (76–85) | 20 (18–21) |
| A call on the idle runtime, pool, median, µs | 92 (86–127) | 23 (23–23) |
| `malloc_size` of one loaded call runtime that waits, bytes | 374,008 | 345,128 |
| Resident memory, 0 calls that wait, KiB | 6,672 (6,572–6,696) | 5,488 (5,488–5,536) |
| Resident memory, 128 calls that wait, KiB | 65,080 (64,956–65,184) | 66,320 (66,320–66,336) |
| Resident memory, 512 calls that wait, KiB | 240,560 (240,436–240,664) | 248,272 (248,240–248,320) |

- A loaded call runtime of the real bundle holds 0.36 MiB (`malloc_size`): 2.2 % of the 16 MiB of
  `--shared-call-memory-mb`, far from it. 512 calls that wait hold about 235 MiB resident, about 0.46 MiB each.
- A call with a new runtime costs 4.7 ms on Linux against 1.96 ms for the bundle of 0 bytes of section 14.1: the load
  of 17.7 KB of real server code is about 2.7 ms on this machine. An idle runtime (`--shared-idle-runtimes` above 0)
  cuts a call to 81 µs.
- The `rust-alloc` feature costs nothing that the runs can see: the same 3 Linux runs without it gave 4,670 µs
  (4,649–4,680) for a call with a new runtime, 79 µs (77–84) on the idle runtime, `malloc_size` 374,256 bytes, and the
  resident memory within 1 %.
