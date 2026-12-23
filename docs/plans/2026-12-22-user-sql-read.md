# Read SQL as a user (lane user-sql-read)

Fact-checked at 6aa145f5 (opus pass).

Spec: `docs/specs/2026-12-22-user-sql-read-design.md` (section 2a replaces any other text of the file where they differ).
Bench: `crates/ferrobase-js/examples/user_sql_bench.rs`.

## Size of the per-route heap setting (read first)

The per-call heap limit that a package raises for its routes is **more than one task of moderate size**. It is three
tasks here (Tasks 8, 9, 10). Reasons:

1. The 16 MiB is not only a limit of the QuickJS runtime. It is the unit of the place model of the shared threads:
   `places_of_a_thread = shared_thread_memory_bytes / shared_call_memory_bytes` (`crates/ferrobase-js/src/pool.rs:196`),
   and every class cap (`route_calls`, `after_calls`, ...) counts places (`pool.rs:80-90`, `shared.rs:520-545`). A call
   of 256 MiB on a place of 16 MiB lets a thread grow past its 2 GiB budget. A correct change weights the places of a
   call (256 MiB = 16 places) in the slot choice of `shared.rs` (`fn choose` at `:703`; its doc comment "the slot with a
   free place and the fewest calls" is at `:696`) and in the runtime count of the engine (`places_taken`, `engine.rs:976`).
2. The call runtime takes its limit from the thread, not the call: `RuntimeKind::Shared { call_memory_bytes }`
   (`call.rs:17-23`, `engine.rs:881`, `engine.rs:1059-1066`). An idle runtime is kept for the next call when it uses at
   most half of its limit (`engine.rs:1423-1434`): a runtime of a raised call must not go to a normal call, and the
   reverse.
3. There is no route option or manifest field for it. A route has only `public` and `stream` (`routes.rs:168-179`,
   `table.rs:160-165`); the manifest has `capabilities { fetch, sql, listen }` (`ferrobase-packages/src/manifest.rs:64-74`,
   `client/src/manifest.ts:31`), with `deny_unknown_fields`. The value must go from the manifest to the bundle (as
   `Bundle::grants`, `bundle.rs:49`, filled at `ferrobase/src/backend.rs:1584` from `App::grants`, `app.rs:898`), to the
   route table and to `CallStart`.
4. A new operator setting (`--call-memory-max-mb`, `serverCode.callMemoryMaxMb`) goes through the layer machinery of
   `ferrobase/src/server_code_settings.rs` (flags, `fill!`, `given_keys`, `flag_names`), with a check against
   `--shared-thread-memory-mb`.

A smaller form exists (Option B, see Owner decisions): a raised call still takes one place, so the thread budget can be
passed. This plan builds Option A (weighted places).

## Facts (checked at 6aa145f5)

Data core (`crates/ferrobase-data/src`):

- `raw_sql.rs:98` `MAX_SQL_RESULT_BYTES` 16 MiB; `:101` `MAX_SQL_TEXT_BYTES` 256 KiB; `:106` `ALLOWED_SQL_FUNCTIONS`;
  `:239` `DENIED_SQL_FUNCTIONS`; `:332` `PROGRESS_STEP` 1000; `:337` `RawFailure`; `:548` `judge` (the raw layer);
  `:634` `MAX_SQL_VALUES` 1000; `:643` `raw_limits`; `:659` `Fence` (`install`, layer push, progress handler, limits;
  `Drop` at `:735`); `:748` `Prepared`; `:760` `stopped_read`; `:810` `prepare_raw` (VACUUM by keyword, `Batch` second
  step for "one statement", `actions == 0` check, plain `?` only: `parameter_name(i).is_some()` is refused); `:887`
  `json_value`; `:905` `value_size`; `:914` `step_error`; `:769` `prepare_error` (`SQLITE_TOOBIG` → `forbidden_sql`);
  `:265` `first_keyword`; `:941` `readonly`; `:952` `Prepared::run` (row cap `MAX_FIND_ROWS` = 10,000,
  `server_read.rs:159`). `randomblob` is on `ALLOWED_SQL_FUNCTIONS`. The coverage test
  `raw_sql::each_function_of_sqlite_is_in_the_allow_list_or_the_deny_list` (`tests/raw_sql.rs:1081`) reads
  `pragma_function_list` on the writer: each function of the connection must be on exactly one of the two lists.
- `authorizer.rs:45` `install`; `:85` `push` → `Pushed` (thread-local stack, `!Send`); the first refusal is kept on the
  thread (`take_last_refusal`).
- `guard.rs:33` `USERS_TABLE`; `:37` `AuthGuard` (`private_tables`, `users_columns` = update-only columns); `:226`
  `decide`.
- `rule.rs:119` `RuleTree`; `:134` `RowRule { Pure, WithExists }`; `:64` `Exists`, `:79` `Through`; `:49` `Operand
  { Field, User, Value }`.
- `rule_sql.rs:62` `RowRule::to_sql(schema, collection, user)`; `:205` `column_class`; `:260` `pair_sql`; `:284`
  `class_of`; `:306` `exists_sql`; `:347` `tree_sql`. Pair forms plain / false / guarded: module doc `:11-23`.
- `expr.rs:31` `Expr` (has `Session(SessionField)` and `Masked` too); `:322` `Truth` (private); `:369` `Columns { Bare,
  Alias, Bound }`; `:467` `row_fields`; `:695` `eval`; `:699` `eval_condition`; `:772` `condition_sql(user, columns)`.
  A validated rule has no null literal (`check_names`, `ExprError::NullLiteral` at `:589`), and user and session values
  are never null (`user_value` `:304`, `session_value` below it); an `exists` is 1 or 0. So in a schema that passed
  `Schema::validate` a folded part is never NULL today. `check_shape` (`:499`), which `to_sql` uses, does not refuse a
  null literal: a tree built in Rust with `Expr::Value(Scalar::Null)` compiles to a NULL comparison.
- `schema.rs:279` `Field { read: Option<Expr>, .. }`; `:342` `Collection`; `:390` `project`; `:412` `masked_filter`;
  `:456` `query_sql`; `:573` `statically_hidden`. `scalar.rs:291` `User { id, role, session }`; `User::server`.
- `database.rs:6012` `condition_in` (the one read-rule path); `:7320` `Database::condition`.
- `database.rs:3732` `Reads` (`running: BTreeMap<u64, RunningRead>`), `:3741` `RunningRead { handle, stopped }`,
  `:3751` `stop_all`; `:3761` `WalCeiling`, `:3774` `after_commit` (the stop round; event `reads_stopped` at `:3794`);
  `:3862` `ReaderInUse<'a>` borrows `&Database`; `:4051` `open_reader` (`query_only = ON`); `:7218` `with_reader_parts`
  (pool pop, guard install, registry insert, `BEGIN DEFERRED`, registry remove before `ROLLBACK`, return to pool);
  `:8698` `shutdown` waits while `in_use > 0`. `:7189` `with_reader` is `pub(crate)`.
- Public test entries (`#[cfg(any(test, feature = "test-support"))]`): `database.rs:6862` `read_for_tests` (work on a
  reader in its transaction), `:6225` `idle_readers_for_tests`, `:6848` `script_reads_for_tests`, `open_connections`.
  The integration tests are built with `test-support` (dev-dependency on the crate itself, `Cargo.toml:47`), but they
  cannot reach a `pub(crate)` item (`fragment`, `prepare_read`, `Database::condition`). The public rule path for a
  test: `Database::query(user, collection, filter)` (`:7368`, through `Database::condition`). A real stop round in a
  test: `tests/wal_ceiling.rs` (small `Options::wal_ceiling`, writes that grow the WAL, events `reads_stopped`).
- `database.rs:6919` `Database::raw`: prepares on a reader with end `HookLimits::db_transaction` (1 s); a statement that
  is not read-only goes to the writer.
- `session.rs:179` `Limit` (no read limit yet); `:293` `HookLimits` (no read fields yet); `:311` default. The only full
  struct literal outside `session.rs` is `ferrobase/src/server_code_settings.rs:343` (`hooks()`); the tests use
  `..HookLimits::default()`.
- `database.rs:4269` `trim_when_due` (before a write batch, `TRIM_INTERVAL` 1 h at `:177`): the pattern for a daily
  optimize. No `ANALYZE` / `PRAGMA optimize` runs today.
- `connection.rs:94` `strict(conn)`: every connection of the database passes through it (writer, readers, migration,
  `open_in_memory`, `open_unchanged`): the place to register `fold` and `natural`. `guard.rs:156`/`:364` show
  `create_scalar_function`.
- rusqlite's `trace` feature is on only in the dev-dependencies of `ferrobase-data` (`Cargo.toml:53`); the workspace
  line (`Cargo.toml:32`) has no `trace`.
- `guard.rs`: the test fixture's private tables are `_secrets`, `_changes`, `_marks`
  (`tests/support/auth_fixture.rs:11`); `_credentials` is a table of `ferrobase-auth` only (`ferrobase-auth/src/schema.rs:24`).
- `packages.rs:57` `PackageAccess::can_address`; `grants.rs:11` `Capability { Fetch, Sql, Listen }`.
- `names.rs:331` `CollectionName::table()`. Core tables are bare: `users`, `user_groups`, `group_members`,
  `app_passwords` (`ferrobase/core/schema.compiled.json`). `users.email` read rule: own id or manager role; `users`
  read rule `{}`. The manager roles are the marker `$managerRoles`, which the server replaces at start
  (`ferrobase/src/core_package.rs:33`, `:67`); `ferrobase-sync/src/test_support.rs:1192` keeps a copy of the core schema
  text with the marker.

JS runtime (`crates/ferrobase-js/src`):

- `server_module.js:1517` `askVia`; `:1537` `ask`; `:1542` `askIn(P, …)`; `:1547` `checkScope`; `:1557` `sqlParam`;
  `:1568` `sqlRequest`; `:1590` `makeView(P, view, as, prefix)` (views `global`, `ctx`, `tx`, `route`, `admin`); `:1789`
  `makeViews` (`P.hookDb`, `P.guardDb`, `P.stepSql` are `ctx` views); `:1800` `routeStubDb` (the module `db` of a route;
  its fixed name list must get `read`); `:1207` `newSideHandle`, `:1217` `sideRequest`. `src/web/route.js:83` and
  `src/web/listener.js:89` make `ctx.db` = `makeView(P, 'route', caller, 'ctx.db')`, or a no-caller stub.
- `collectionArg` (`server_module.js:1408`) checks only the type. **The JS half does not know the schema names.**
- `primitives.rs:28` `CallScope { Guard, Hook, DataStep, Outside, InTransaction }`; `:117` `Outside` (built for each
  request, `shared.rs:1806`); `:437` `parse` (dispatch on `op` at `:457`; `"sql"` at `:512`); `:588` the
  `can_address` check (`collection_not_a_peer`); `:643` `fresh_caller` (writes only); `:696` `route_rules` (token scopes,
  `insufficient_scope`); `:1099` `blocking` (`ferrobase_log::spawn_blocking` with the trace context); `:1112`
  `serve_outside`. `invalid()` at `:276` gives `server_error`; `invalid_request` exists only in `mail.rs`, `convert.rs`,
  `files.rs`, `fetch.rs`, `push.rs`, `seed.rs`.
- `shared.rs:1491` `let mut scope = CallScope::Outside` in the call loop of an attempt; `:1497` `Side::default()`;
  `:1807` `Outside { … }` built for each request; `:1822` `serve_outside(scope, &outside, text)`. Database requests of
  one call keep their order (`later` queue, `shared.rs:1500`): a request waits while an earlier one runs. Side requests (`side.rs:92` `side_kind`) run at the same
  time; `side.rs:515` `SideContext` has no database, package or user.
- `runtime.rs:255` `Start` (bundle, settings, kind, timer, stacks, package_config, seed, counts): no schema.
- `pool.rs:63` `shared_call_memory_bytes` (16 MiB, `:141`); `:65` `shared_thread_memory_bytes` (2048 MiB); `:546`
  `shared_start`. `engine.rs:313` `Unit` (`memory`), `:328` `Unit::create(memory, …)`.
- `ferrobase/src/server_code_settings.rs:68` `shared_call_memory_mb`; `:243` `pool_of` calls `:251` `pool_for` (the
  memory fields at `:256-257`); `:342` `hooks()`; `:218` `flag_names`; `:518` `given_keys`; `fill!` lines `:631-646`.
- `ferrobase/src/backend.rs:1304` `after_open` (migrations on the writer), a step of `finish_backend` (`:987`). The
  ferrobase test `tests/backup_pre_migration.rs` starts the server process and reads its log lines in order
  (`index_of(&log, &["migrations applied"])`): the pattern for an order test of the start.
- Manifest: the compiler is `compile_js` (`ferrobase-packages/src/manifest.rs:268`), `RawManifest` (`:326`),
  `RawCapabilities` (`:347`), `check_capabilities` (`:675`), not `ferrobase-build`. `CompiledManifest` (`:189`) has
  `deny_unknown_fields` and no `serde(default)` field; it has 25 struct literals in 11 files (`ferrobase-packages`
  `src/manifest.rs`, `src/rust.rs`, `tests/{grants,manifest,order_property,plan,set,solve}.rs`; `ferrobase`
  `src/backend.rs`, `src/operation/npm.rs`, `src/types_command.rs`).

Other:

- `caseless` 0.2.2 is in `Cargo.lock` (dependency of `comrak`), no direct dependency. Its data is Unicode 16.0.0
  (`case_folding_data.rs`); public API: `default_case_fold_str`.
- rusqlite 0.37: `trace::StmtRef::expanded_sql()` exists; `Connection::get_interrupt_handle`.
- Types: `client/src/server.d.ts` (`Tx.sql` `:191`, `as(user): UserDb` `:190`). `Tx extends UserDb` (`:188`) and
  `Db extends Tx` (`:193`): a member put on `UserDb` also reaches `Tx` and `Db` (full authority). `RouteContext.db` is
  `UserDb & ReadDb` (`:350`), `ListenerContext.db` the same (`:489`). The type tests of `server.d.ts` are the fixture
  files of `client/tests/server-types.test.ts` (`tests/fixtures/server/packages/notes/server/good.ts` and the `bad-*.ts`
  files in its `checked` list, each error line marked `// error here`). Manifest type: `client/src/manifest.ts:31`.
  Client exports: `client/package.json` `exports`. `client/src/fold.ts` exists already (the filter fold); the new module
  is `text.ts`.
- Client tests: `client/package.json` `"test": "vitest run"`; `vitest.config.ts` has `globalSetup:
  tests/global-setup.ts`, which throws when `$CARGO_TARGET_DIR/release/ferrobase` or `release/ferrobase-test` is absent
  (`global-setup.ts:36-43`) and copies the example app. `vitest.updates.config.ts` is the precedent of a config with no
  server and no global setup. A shared vector file precedent: `crates/ferrobase-data/tests/fixtures/null_vectors.json`,
  written by a Rust test with `FERROBASE_WRITE_VECTORS=1` (`tests/expr_differential.rs:879`) and read by
  `client/tests/null-vectors.test.ts`.
- Spec: `docs/specs/2026-12-06-js-runtime-3-design.md` section 6.5 (`:232`).
- Tests: one binary per crate, `[[test]] name = "integration"` (`ferrobase-data`, `ferrobase-js`, `ferrobase`,
  `ferrobase-sync`, `ferrobase-packages`; `ferrobase` also has `numbers`); each file is a `mod` of `tests/main.rs`. CI
  runs `cargo nextest` from an archive (`ci.yml:121`). **No `cargo-nextest` on the Mac**: local runs use `cargo test`.

Corrections to the brief's list: `Prepared::run` is at `:952` and caps rows at 10,000 (the design's "no fixed row
count" needs a new run path); the JS half does not know schema names; `invalid` of primitives is `server_error`; a
numbered `?N` is refused by `prepare_raw` (`parameter_name` is `Some`); no `cargo-nextest` locally.

Corrections of the opus pass (6aa145f5): `WalCeiling::after_commit` is at `:3774` (not `:3765`); `blocking` at `:1099`;
`invalid_request` also in `push.rs` and `seed.rs`; `Outside` is built at `shared.rs:1807`; `shared_start` at
`pool.rs:546`; the slot choice is `fn choose` (`shared.rs:703`); the runtime count is `places_taken` (`engine.rs:976`);
the bundle grants are filled at `backend.rs:1584`; the settings fields come from `pool_for` (`:251`); `sqlParam` at
`:1557`; the manifest compiler is in `ferrobase-packages`, not `ferrobase-build`; the type of `read` cannot go on
`UserDb` (it would reach `Db`); a test in `tests/` cannot call a `pub(crate)` item; the client test command needs the
release binaries or a config with no global setup.

## Rulings (controller can change each; cost if wrong)

1. Schema names in JS: each shared thread `Start` gets `schema_names: Arc<SchemaNames>` (collection → field set, from
   the pool schema of the generation). A sync native `P.schemaHas(collection, field | null)` answers. Cost: one more
   field of `Start`; a schema change without a new generation keeps old names (Rust checks again).
2. A read request goes through the database primitive (`op: "read"`, with `kind`): it has the package, the views, the
   route rules and the token scopes. The cancel of `signal` is a side request `read.cancel`, served at once from a
   per-call `ReadCancels` table (an `Arc`) that `SideContext` holds; a primitive request would wait behind the running
   statement. Cost: two paths for one feature.
3. The reads of a call (`UserReads`, at most 4) live in the call loop beside `scope` (`shared.rs:1491`);
   `serve_outside` gets `&mut UserReads`. Their drop at the end of the attempt ends each read.
4. A read request while the call holds a transaction (`CallScope::InTransaction`) is `unavailable_here`, also for a read
   that opened before it. A guard, a hook, a data step: `unavailable_here`.
5. The read layer and the progress handler are on only around each prepare and each batch of steps, not for the life of
   an open statement. So `all` and `explain` can run while a stream is open (each pushes its own layer). SQLite prepares
   again only inside a step, where the layer is on. The SQLite limits are set for the life of the read (the reader is the
   read's alone) and put back at its end.
6. A new prepare path `prepare_read` (numbered `?N`), in a new module `user_read.rs`. It shares the checks of
   `prepare_raw` (NUL, `VACUUM` keyword, `Batch` second step, `actions == 0`) through small `pub(crate)` helpers taken out
   of `raw_sql.rs`; no behavior of `db.sql` changes.
7. `timeoutMs` is a work budget: prepare plus the steps of all batches; the wait between batches does not count.
8. `Database::begin_user_read(self: &Arc<Database>, …)`. The task drops its reader and its `ReaderInUse` before its
   `Arc<Database>`, so it never runs `shutdown` while it counts as a reader. `ReaderInUse` becomes owned (an `Arc` field)
   for this path.
9. `shutdown` ends the user reads first (a `user: true` mark in `RunningRead`); other reads keep today's wait. Without it a
   shutdown waits up to the hold limit (10 min).
10. A stop round ends an idle user read through a waker in `RunningRead` (`on_stop: Option<SyncSender<ReadMsg>>`), no poll.
11. The hold limit: checked at each request on the timer clock (`read_expired`), and an idle read waits with
    `recv_timeout` until its real end, then ends. Tests use the request check with a test timer.
12. The read layer allows `READ` of `json_each` and `json_tree` (table-valued, one bound value). Task 5 pins the action
    form of SQLite with a fact test first.
13. A write form is `forbidden_sql` with `reason: "read_only"`. Every other refusal of the read layer is `forbidden_sql`
    with no reason. More than 4 open reads: `invalid_request`.
14. `natural`: "keeps its first 99" means the first 99 digits after the leading zeros are trimmed. Cost: one vector if
    TinyCld's Go differs (confirm in the vector file).
15. `PRAGMA optimize`: at the end of `after_open` (after migrations) through `Database::optimize_now()` (a new
    `WriterCommand::Optimize`), and daily before a write batch (`optimize_when_due`, `OPTIMIZE_INTERVAL` 24 h, as
    `trim_when_due`). A day with no write needs no new statistics. Not after a package operation (not in the design).
16. Per-route heap (Option A): manifest field `routeMemoryMb` (top level, all routes of the package). Operator maximum
    `--call-memory-max-mb` / `serverCode.callMemoryMaxMb`, default 256, at least `--shared-call-memory-mb`, at most
    `--shared-thread-memory-mb`. A package operation with a value above the maximum is refused; at start a value above
    it is cut to it with an `error` log (fail closed: never more memory than the operator allows; the server still
    starts after the operator lowers the maximum).
17. `read.all` byte cap = the memory limit of the call (16 MiB default; the raised route limit). Other calls (jobs,
    `after`, registry, listener) use `shared_call_memory_bytes`. `SQLITE_LIMIT_LENGTH` of the read = the same cap.
18. JS fold table: the Rust test `text_keys::the_js_fold_table_is_the_generation_of_caseless` generates the table over
    every Unicode scalar value through `caseless::default_case_fold_str`; with `FERROBASE_WRITE_FOLD_TABLE=1` it writes
    `client/src/text-fold-table.ts`, else it fails when the checked-in file differs (the `FERROBASE_WRITE_VECTORS`
    pattern of `expr_differential.rs:879`). No example binary.
19. `caseless = "=0.2.2"` becomes a direct dependency of `ferrobase-data` (a `[workspace.dependencies]` line). No new
    crate in the lock. Sent to the caller before Task 1, as hook-limit-cpu did for `nix`.
20. Client tests. A server-free client test (Task 2) runs with a new `client/vitest.text.config.ts` (include
    `tests/text-keys.test.ts`, no global setup), as `vitest.updates.config.ts` does; CI runs it through the main config
    too. A test under the main config (Task 12, `server-types.test.ts`) needs the two release binaries in
    `CARGO_TARGET_DIR` (see Global Constraints). Cost: one small config file.
21. An unknown collection, field or alias in a piece list that reaches Rust gives `invalid_request`, the same code as
    in JS (design 2). `read` does not use `unknown_collection`. A collection that is not installed or not a peer:
    `collection_not_a_peer`.
22. Write keywords. The scan cannot let a write reach the authorizer: a write names its table in text, and the scan
    refuses that word first (`invalid_request`). So the scan has a first pass over all pieces: the word `INSERT`,
    `UPDATE`, `DELETE` (any ASCII case), or `REPLACE` not followed by `(` (as `has_replace_keyword`), outside strings,
    names and comments, gives `forbidden_sql` with reason `read_only`. The name pass runs after it. The read layer and
    `sqlite3_stmt_readonly` stay the second and third lock; Task 5 tests them with a `Statement` built by hand (text
    with a fragment table in `tables`), which skips the scan. A read-only statement holds none of these words outside
    strings (`ON DELETE` is DDL only). Cost: a column or alias named `update` must be quoted or renamed.
23. Folded parts keep three-valued logic. A folded part becomes its exact value: `(1)`, `(0)` or `(NULL)`. The
    simplifier keeps SQLite's rules: `AND` with 0 gives 0, `AND` drops 1; `OR` with 1 gives 1, `OR` drops 0; `NOT` of
    a constant folds (`NOT NULL` stays `NULL`); an empty `AND` is 1, an empty `OR` is 0. The whole row rule passes a row
    only when it is 1 (`WHERE` does this). A field rule that folds to 1 gives the plain column; to 0 or NULL, `NULL`; a
    field rule that still reads the row gives `CASE WHEN <rule> THEN r."f" END`. Never fold unknown to false: under a
    `NOT` it would become true.
24. Tests of crate-private items. A test in `tests/` reaches a `pub(crate)` item only through a public test entry with
    `#[cfg(any(test, feature = "test-support"))]` (as `read_for_tests`). Task 4 adds
    `Database::fragment_for_tests(&self, user: &User, collection: &CollectionName) -> Result<(String, Vec<SqlValue>),
    DbError>` and `Database::fragment_rows_for_tests(…) -> Result<Vec<SqlRow>, DbError>` (one reader, one `BEGIN`);
    Task 5 adds `Database::read_once_for_tests(user, pieces, values) -> Result<Vec<SqlRow>, DbError>`,
    `explain_once_for_tests` and `prepare_statement_for_tests(statement: Statement) -> Result<(), DbError>` (prepare
    under the read layer, no scan). A pure helper with no database (the folding of Task 4) is tested in a
    `#[cfg(test)] mod tests` of its module, run with `--lib`.
25. Types of `read`. A new interface `UserReadDb extends UserDb` holds `read`. `Db` (full authority) overrides
    `as(user): UserReadDb`; `Tx.as(user)` stays `UserDb` (no `read` in a transaction). `RouteContext.db` (with a caller)
    and `ListenerContext.db` become `UserReadDb & ReadDb`; `ctx.admin.db.as(user)` gives `UserReadDb` through `Db`.
    `Db`, `Tx` and the guard and hook contexts have no `read`.
26. `CompiledManifest::route_memory_mb` has `#[serde(default, skip_serializing_if = "Option::is_none")]`: a manifest
    with no value stores the same JSON as today, so an older binary still reads it. `MANIFEST_FORMAT` stays 1. Cost: an
    older binary refuses a stored manifest that has the field.
27. `test-support = ["rusqlite/trace"]` in `ferrobase-data`, so the Task 7 hook in `src` compiles for every crate that
    turns `test-support` on.
28. `read.collections()` counts only statements that ran (`all`, `open`); `explain` adds nothing.
29. A second `open` while a stream of the read is open: `invalid_request` (one stream at a time, design 2).
30. Range checks of options are `invalid_request` in JS before any request: `timeoutMs` outside 1 to 30,000, `batch`
    outside 1 to 1,000, `holdMs` outside 1 to `read_hold_max`. Rust checks each again.

## Global Constraints

- Project rules: TDD, red on an assertion first. No unwrap/expect/unreachable on production paths. Never build SQL text
  from a variable, except validated schema names, quoted. No new process-wide state (the thread-local authorizer stack
  exists; add nothing global). Start tasks and threads with `ferrobase_spawn` / `ferrobase_log` helpers. Tempdirs 0700
  (`ferrobase_testlog::private_tempdir`). No fixed ports, no real network. Tests that list keys or files compare sets.
  No `unsafe`. No `git stash`. No bare `npx` (`pnpm exec` in `client/`). No sleeps or time bounds except `HANG_GUARD`.
- Implementers edit with Edit/Write only, stage named paths only, each commit compiles. After green, each implementer
  breaks the production line each new test covers, sees red, and restores it; the report lists the mutations.
- A change to a shared type (`HookLimits`, `Limit`, `PoolSettings`, `CompiledManifest`, `CallStart`, `Start`): run
  `cargo clippy --workspace --all-targets -- -D warnings` before the push.
- Test command (Mac), one line, foreground, Bash timeout 600000:
  `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-user-sql-read/target CARGO_BUILD_JOBS=6 FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1 cargo test -p <crate> --test integration -- <module>::<test>`
  (written `$CARGO_ENV cargo test …` below). Unit tests in `src`: `--lib` in place of `--test integration`. Once per
  worktree: `mkdir -p target && ln -sfn /Volumes/builds/cargo/hermesc target/hermesc`. Client, once per worktree:
  `cd client && pnpm install --frozen-lockfile`. Client, server-free tests (ruling 20): `source ~/.nvm/nvm.sh && nvm
  use 26 && cd client && pnpm exec vitest run --config vitest.text.config.ts <file>`. Client, a test under the main
  config: first `$CARGO_ENV cargo build --release -p ferrobase` and `$CARGO_ENV cargo build --release -p ferrobase
  --features test-support --bin ferrobase-test` (two foreground commands), then `source ~/.nvm/nvm.sh && nvm use 26 &&
  cd client && CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-user-sql-read/target pnpm exec vitest run <file>`.

Exact design values:

| Name | Value |
| --- | --- |
| Server text of one statement (all text pieces) | at most 512 KiB (`MAX_READ_TEXT_BYTES`) |
| Made statement | at most 2 MiB (`SQLITE_LIMIT_SQL_LENGTH`) |
| Bound values of one statement, fragment values included | at most 32,766 (`SQLITE_LIMIT_VARIABLE_NUMBER`) |
| `LIKE`/`GLOB` pattern | 1,000 bytes (as raw) |
| Column form list | `IN (?N, …)` up to 64 values; above 64 `IN (SELECT value FROM json_each(?N))`; none `(0)` |
| `timeoutMs` | 1 to 30,000; default 30,000 (`HookLimits::read_statement`) |
| `holdMs` | 1 to `read_hold_max`; default 120,000; `--read-hold-max-ms` / `serverCode.readHoldMaxMs` default 600,000 |
| Open reads of one call | at most 4 |
| `read.all` answer | JSON bytes at most the call memory limit, no row count |
| `read.stream` batch | `batch` 1 to 1,000 rows (default 500), at most 1 MiB (one row may pass it alone) |
| Alias | `[A-Za-z_][A-Za-z0-9_]{0,63}`, not a table or view name |
| Per-call heap | default 16 MiB; `routeMemoryMb` up to `--call-memory-max-mb` (default 256) |
| `PRAGMA optimize` | `analysis_limit = 1000`; after migrations at open; every 24 h before a write batch |

Codes: `invalid_request` (unknown name in JS and in Rust, bad piece, scan refusal: message names the word, the piece
index, the byte position; more than 4 reads; an option out of range; a second open stream), `collection_not_a_peer`,
`forbidden_sql` (reason `read_only` for a write: the write-keyword pass of the scan, the read layer, the readonly
check), `too_many_rows` (message names `read.stream`), `hook_timeout` (reason `read_statement`), `server_busy` (stop
round), `read_expired` (hold), `unavailable_here` (full authority, no user, transaction, guard, hook, data step).
`signal` abort rejects with `signal.reason`, as `fetch` does. Log events: `sql_optimize` (info), `read_stopped` (warn
inside `reads_stopped` count), `read_expired` (debug).

## Security checklist (every brief carries it; every review checks it)

- **Threads and races.** One blocking task owns one reader for the read's life; all statements of the read run on that
  thread, so the thread-local authorizer layer is on the right thread. The interrupt handle is used from other threads
  (cancel, stop round, drop) only through the registry, under its lock, and is removed from the registry before
  `ROLLBACK` (as `with_reader_parts`). A cancel that comes when no statement runs stops nothing and is not kept for the
  next statement. Drop order: statement, fence, reader to the pool, `ReaderInUse`, `Arc<Database>` (ruling 8). The JS
  side: a request on a read that ended gets `invalid_request`; no answer reaches a call after its end.
- **Scope and authority.** A table is read only through `read.table`: the text scan (Task 3) and the read layer (Task 5)
  both refuse every other table, also `sqlite_*` and `_*`. A write is refused three times: the write-keyword pass of
  the scan, the read layer and `sqlite3_stmt_readonly` (ruling 22). Each fragment holds the read rule of the calling user and the
  field rules (`CASE`). The folded parts (i) and the grant lists (ii) are answered in the snapshot of the read and kept
  for that read only: never across reads, users or readers. `can_address` is checked for each `read.table` in JS and in
  Rust. Full authority has no `read`. A route view uses the caller from `route_rules` (token `read` scope), never the
  text. The guard of the auth tables stays a layer of the connection. `users` hidden fields come back null.
- **Limits.** Text 512 KiB before assembly; statement 2 MiB and 32,766 values by SQLite limits; `timeoutMs` work budget
  with the progress handler; `holdMs` with an operator maximum; 4 reads per call; byte cap of `read.all` = call memory
  checked before each value is copied; batch 1,000 rows / 1 MiB; the call limit ends every read of the call. The weighted
  places keep a thread inside `shared_thread_memory_bytes`.
- **Durability across restarts.** A read writes nothing (`query_only`, read layer, `sqlite3_stmt_readonly`). `PRAGMA
  optimize` writes `sqlite_stat1` on the writer, outside change capture; it runs only after migrations committed. A read
  never survives a restart; `shutdown` ends user reads first (ruling 9).
- **Descriptors and temp files.** At most one extra reader for each open read (bounded by 4 per call and the call
  places). A reader that failed its `ROLLBACK` is closed, not pooled. A sort or a large `GROUP BY` can use SQLite temp
  storage on the reader: `temp_store` stays as today; no file of ours.
- **Fail-closed defaults.** Unknown action of the authorizer: refused. A rule that does not compile: `(0)` (as
  `rule_sql`). A folded part is its exact three-valued value, `(1)`, `(0)` or `(NULL)`, never false for unknown (under
  a `NOT`, false would become true); the simplifier keeps SQLite's three-valued rules, and the row rule passes a row
  only when it is 1 (ruling 23). A field rule that folds to anything but 1 gives `NULL` for the field. A failed grant read: the
  statement fails (`storage`), never runs without the rule. No user: no `read`. A manifest memory value above the
  maximum: cut to the maximum (start) or refused (operation).

## Task 1: `fold` and `natural` SQL functions

Files: `Cargo.toml` (`[workspace.dependencies] caseless = "=0.2.2"`), `crates/ferrobase-data/Cargo.toml`,
`crates/ferrobase-data/src/text_keys.rs` (new), `src/connection.rs` (`strict`), `src/raw_sql.rs`
(`ALLOWED_SQL_FUNCTIONS`), `src/lib.rs`, `client/tests/fixtures/text-keys.json` (new, the shared vectors),
`crates/ferrobase-data/tests/text_keys.rs` (new), `tests/main.rs`.

Signatures: `pub fn fold(text: &str) -> String`; `pub fn natural(text: &str) -> String`;
`pub(crate) fn register_text_functions(conn: &Connection) -> rusqlite::Result<()>` (both with
`SQLITE_UTF8 | SQLITE_DETERMINISTIC`; NULL → NULL; integer/real → its text; blob → its bytes as text when UTF-8, else
the function fails).

Vector file form: `{ "fold": [[in, out], …], "natural": [[in, out], …], "order": [[a, b], …] }` (`order`: `natural(a) <
natural(b)` by bytes; `in`/`out` may be JSON `null`). This ONE file is read by the Rust tests and by the JS tests.
Cases: `ß`→`ss`, `ẞ`→`ss`, final `Σ`/`ς`/`σ`→`σ`, `ﬁ`→`fi`, `İ`→`i̇` (default, not Turkish), `I`→`i`, `null`→`null`;
natural: `A-0`→`a-00`, `A-000`→`a-00`, `A-007`→`a-017`, `A-2`→`a-012`, `a-02`→`a-012`, `A-10`→`a-0210`, `""`→`""`,
`null`→`null`, a 10-digit run, a 100-digit run (first 99 digits after the zeros are trimmed), mixed text `x1y22z`,
digits at the start and the end, a non-ASCII digit (`٣`, stays as text); order `A-2` < `A-10`, `a-02` and `A-2` give
equal keys (no tie-break), one pair with a character above U+FFFF (UTF-8 order differs from UTF-16 order).

First failing test: `text_keys::the_shared_vectors_hold_in_sqlite` in `crates/ferrobase-data/tests/text_keys.rs`. It
reads the vector file (`include_str!("../../../client/tests/fixtures/text-keys.json")`), opens
`connection::open_in_memory`, and asserts `SELECT fold(?1)` and `SELECT natural(?1)` equal each vector (a `null` vector
binds NULL and expects NULL), `fold(12)` = `'12'`, and each `order` pair by `natural(a) < natural(b)` in SQL. Expected
red: `no such function: fold`.

Steps:
1. Vector file and test (red).
2. `text_keys.rs`: `fold` = `caseless::default_case_fold_str`; `natural` = fold, then the digit runs (ruling 14).
3. Register in `strict`; add `fold` and `natural` to `ALLOWED_SQL_FUNCTIONS` (sorted). The coverage test
   `raw_sql::each_function_of_sqlite_is_in_the_allow_list_or_the_deny_list` (`tests/raw_sql.rs:1081`) fails while a
   registered function is on neither list: run it too.
4. More tests: `text_keys::order_by_natural_sorts_numbers_by_value` (a table of `A-10, A-2, a-1, A-02`, `ORDER BY
   natural(x), x` gives the expected list); `text_keys::db_sql_can_call_fold_and_natural` (a raw statement through
   `Database::sql` passes the raw layer); `text_keys::a_read_rule_does_not_use_them` is not needed (sync filters are
   unchanged).

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- text_keys raw_sql::each_function_of_sqlite`.

Mutations: drop the fold call inside `natural` → `A-2`/`a-02` vector red; keep leading zeros → `A-007` red; remove
`fold` from `ALLOWED_SQL_FUNCTIONS` → `db_sql_can_call_fold_and_natural` red; drop `SQLITE_DETERMINISTIC` → no test (an
index on `natural(x)` is not in scope; note it in the report).

Commit: `data: fold and natural SQL functions on every connection`.

## Task 2: `fold` and `natural` in JS (client package)

Files: `crates/ferrobase-data/tests/text_keys.rs` (the generator test, ruling 18), `client/src/text.ts` (new),
`client/src/text-fold-table.ts` (generated), `client/package.json` (`"./text": "./src/text.ts"`),
`client/tests/text-keys.test.ts` (new), `client/vitest.text.config.ts` (new, ruling 20).

First failing test: `client/tests/text-keys.test.ts`, "fold and natural give the bytes of the shared vectors": imports
`fold`, `natural` from `../src/text.ts`, reads `fixtures/text-keys.json` (`readFileSync`, as `null-vectors.test.ts`),
asserts each vector (a `null` vector: `null` in, `null` out) and each `order` pair (compare UTF-8 bytes, not UTF-16
order). Expected red: module `../src/text.ts` not found.

Steps:
1. Test and `vitest.text.config.ts` (red).
2. Generator: for each scalar value `c` where `default_case_fold_str(c) != c`, one entry; write a sorted table (code
   point → folded text) as a TS module. Rust test `text_keys::the_js_fold_table_is_the_generation_of_caseless` compares
   the file with a new generation (red first: file absent); `FERROBASE_WRITE_FOLD_TABLE=1` writes it.
3. `text.ts`: `fold(text: string | null): string | null` (iterate code points, map through the table);
   `natural(text: string | null): string | null` (same algorithm as Rust). Export from `./text`.

Green: `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm exec vitest run --config vitest.text.config.ts
tests/text-keys.test.ts`, then `pnpm exec tsc --noEmit` in `client/`, and
`$CARGO_ENV cargo test -p ferrobase-data --test integration -- text_keys`.

Mutations: remove one entry from the table → Rust table test red; compare by UTF-16 in `natural` → the `order` vector
with a non-BMP character red (add one).

Commit: `client: fold and natural for JS, from the same Unicode data`.

## Task 3: the scan of the text pieces

Files: `crates/ferrobase-data/src/read_scan.rs` (new, pure), `src/lib.rs`, `crates/ferrobase-data/tests/read_scan.rs`
(new), `tests/main.rs`.

Signatures:
```rust
pub struct ScanRefusal { pub piece: usize, pub at: usize, pub word: String, pub why: ScanWhy }
pub enum ScanWhy { Unterminated, ParameterMark, TableName, InternalName, Write }
pub fn scan_pieces(pieces: &[&str], names: &TableNames) -> Result<(), ScanRefusal>; // write pass over all pieces, then the per-piece pass
pub fn scan_piece(piece: usize, text: &str, names: &TableNames) -> Result<(), ScanRefusal>;
pub struct TableNames(BTreeSet<String>); // lower-case ASCII; tables and views of sqlite_schema
```
`ScanWhy::Write` maps to `forbidden_sql` with reason `read_only` (ruling 22); every other `ScanWhy` maps to
`invalid_request`.
Rules (design 5 and 2a): ends of `'…'` (`''`), `"…"` (`""`), `[…]`, `` `…` `` (` `` `), `X'…'`, `-- …` (to newline),
`/* … */`; a piece must end in plain text. A mark `?`, `:x`, `@x`, `$x`, `#x` outside a string is refused. A word
(`[A-Za-z0-9_$]` and bytes ≥ 0x80) or a quoted name or a whole string content equal in ASCII case to a name of
`TableNames`, or starting with `sqlite_` or `_`, is refused. Comment content is skipped. The message: `the word "<w>"
of piece <i> at byte <n> …`.

First failing test: `read_scan::a_piece_that_ends_inside_a_string_is_refused` (for each of `'a`, `"a`, `[a`, `` `a ``,
`X'0`, `/* a`: `Unterminated` with the piece index and byte position of the opening). Expected red: module absent
(compile error counts as red only after a stub `scan_piece` that returns `Ok(())`; write the stub first, then the
assertion fails).

More tests: each quote form ends and the next word is checked; `--` comment hides a table word, a newline ends it;
`'it''s'`; each mark form refused, a `?` inside a string allowed; a word equal to a table (`BOOKS_LINES`), a quoted name
`"books_lines"`, a string `'books_lines'`, `sqlite_schema`, `_meta`, `_x` refused; a word that only contains a table name
(`books_lines2`) allowed; a byte ≥ 0x80 joins a word;
`read_scan::write_words_are_write_refusals_before_table_names` (`INSERT INTO books_lines`, `update books_lines set`,
`WITH x AS (SELECT 1) DELETE FROM books_lines`, `REPLACE INTO t`, a write word in piece 1 and a table word in piece 0:
each `ScanWhy::Write`; `replace(a, 'b', 'c')`, `'insert'` in a string, `"update"` as a quoted name and `-- delete` in a
comment: not refused);
`read_scan::random_pieces_never_end_inside_a_token`: random pieces
from an alphabet of quote, comment and word bytes; whenever `scan_piece` accepts, the concatenation `piece + " x"`
tokenizes in SQLite (`sqlite3_complete` of `SELECT 1 /*…*/` is not enough: prepare `SELECT 1 WHERE 1 <piece>` in a
throwaway in-memory connection, and assert the error, if any, is never "unrecognized token" or "unterminated").

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- read_scan`.

Mutations: treat `""` as an end → `"a""b"` test red; skip the `X'` form → its test red; compare case-sensitively →
`BOOKS_LINES` red; run the name pass before the write pass → write test red; refuse `replace(` → its case red.

Commit: `data: the scan of the text pieces of a read`.

## Task 4: the fragment compiler

Files: `crates/ferrobase-data/src/read_fragment.rs` (new, with a `#[cfg(test)] mod tests` for the folding), `src/lib.rs`,
`src/rule_sql.rs` (expose pair/class helpers `pub(crate)`), `src/expr.rs` (a `pub(crate) fn fold_user(&self, user:
&User) -> Folded` for parts with no row field; `Truth` becomes `pub(crate)`), `src/database.rs` (the test entries of
ruling 24), `crates/ferrobase-data/tests/read_fragment.rs` (new), `tests/read_plans.rs` (new), `tests/main.rs`.

Signatures:
```rust
pub(crate) struct Params { values: Vec<SqlValue>, index: HashMap<ValueKey, usize> } // numbered, one number per distinct value
impl Params { pub(crate) fn number(&mut self, value: SqlValue) -> usize; }
pub(crate) struct FragmentCache { by_collection: BTreeMap<CollectionName, Fragment>, grants: BTreeMap<GrantKey, Vec<Scalar>>, folded_exists: BTreeMap<ExistsKey, bool> }
pub(crate) struct Fragment { pub(crate) sql: String, pub(crate) tables: BTreeSet<String>, pub(crate) collections: BTreeSet<CollectionName> }
pub(crate) fn fragment(conn: &Connection, schema: &Schema, collection: &CollectionName, user: &User, params: &mut Params, cache: &mut FragmentCache) -> Result<Fragment, QueryError>;
```
Form (design 4): `(SELECT r."id" AS "id", …, CASE WHEN <field rule> THEN r."f" END AS "f" … FROM main."<table>" AS r
WHERE <read rule>)`. (i) a pure part with no row field: `Expr` evaluation (three-valued: the part becomes `(1)`, `(0)` or
`(NULL)`, ruling 23), an `exists` with no row operand: one `SELECT EXISTS(…)` on `conn` (`(1)` or `(0)`);
`AND`/`OR`/`NOT` simplified by SQLite's three-valued rules only; a field rule 1 → plain column, 0 or NULL → `NULL`. (ii) an `exists` whose pairs hold exactly one row field of the same storage
class (`class_of`), other operands user values or literals: `SELECT DISTINCT o."g" FROM …` once per read (with the join
step), then `(+r."f" IN (?N, …))`, `json_each(?N)` above 64, `(0)` for none, `OR r."f" IS NULL` when the set has null.
Every other `exists`: `rule_sql` correlated form. No read rule: `(0)`. Only validated schema names in the text.

First failing test: `read_fragment::fragment_rows_equal_the_rule_path_for_random_users` (property test, proptest):
random schema-shaped data (the bench's ledger in small: companies, members, accounts, lines with a `memo` field rule;
plus a pure rule collection and a `Through` join rule), random users (admin, accountant, member of k companies, none).
For each user and collection: the rows of `SELECT * FROM <fragment>` in a `BEGIN` on a reader
(`Database::fragment_rows_for_tests`, ruling 24) equal the rows of `Database::query(user, collection, None)` (the rule
path through `Database::condition`) with hidden fields as null (`Collection::project`), as sets. The bench schema is
copied into the test (a `ferrobase-data` test cannot read the `ferrobase-js` example). Expected red: `fragment` stub
returns `(SELECT * FROM main."<table>" AS r WHERE 1)` → rows of other companies appear.

More tests:
- `read_fragment::tests::folded_parts_keep_three_valued_logic` (unit test in `src/read_fragment.rs`, `--lib`, proptest):
  random trees built in Rust (no `Schema::validate`, so a null literal can appear) of `And`/`Or`/`Not` over user-only
  parts (`Eq(User("role"), Value(Null))`, `Eq(User("role"), Value("admin"))`, `Session` parts), `exists` with no row
  operand, and row parts, on a small table with null and non-null values. For each row: the value (1, 0 or NULL) of the
  folded condition equals the value of `RowRule::to_sql` (`rule_sql.rs:62`, the current rule path) for the same tree.
  Fixed cases: `Not(Eq(User("role"), Value(Null)))` (folded `(NULL)`; the row does not pass; folding unknown to false
  would pass it), `Not(And([Eq(User("role"), Value(Null)), Eq(Field("f"), Value(1))]))`, `Or([<null part>, <row
  part>])`. For a field rule, the `CASE` output equals the value of `Expr::Masked { field, rule }` SQL.
- `read_fragment::a_collection_used_twice_binds_its_values_once` (two fragments of one collection share the numbers;
  `Params::values` holds the user id once).
- `read_fragment::over_64_grant_values_use_json_each` and `no_grant_value_is_zero`, `a_null_grant_adds_is_null`.
- `read_fragment::a_rule_that_does_not_compile_fails_closed` (`(0)`).
- `read_fragment::session_values_fold_with_the_server_session` (`_session.kind` = `server`).
- `read_fragment::a_grant_of_another_class_keeps_the_correlated_form` (an `exists` whose row field is text and grant
  field integer: the fragment holds `EXISTS (SELECT 1 …`, not `IN`; rows still equal the rule path).
- `read_fragment::an_exists_through_a_join_reads_the_grant_once` (a `Through` rule: one `SELECT DISTINCT` with the join
  step; the fragment of a second use in the same read runs no new grant read).
- `read_plans::the_rule_keeps_the_plan_of_no_rule` (ledger schema of the bench, 20,000 lines, no `ANALYZE` and after
  `ANALYZE`): for the trial balance, the detail and a 20-block statement, `EXPLAIN QUERY PLAN` of the fragment form
  (text from `Database::fragment_for_tests`, run through `read_for_tests`) has no `SCAN` of `books_lines` and no
  `AUTOMATIC` index that the no-rule form lacks.

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- read_fragment read_plans` and
`$CARGO_ENV cargo test -p ferrobase-data --lib -- read_fragment::tests`.

Mutations: drop the unary `+` → `read_plans` after `ANALYZE` red; fold unknown to false → three-valued test red (the
`NOT` case passes a row); fold unknown to true → property test red (a hidden `memo` shows); simplify `NOT NULL` to 1 →
three-valued test red; skip `OR … IS NULL` → null grant test red; cache grants across users → property test red.

Commit: `data: the fragment of a collection for a read as a user`.

## Task 5: assembly and the read layer of the authorizer

Files: `crates/ferrobase-data/src/user_read.rs` (new: pieces, assembly, `prepare_read`, run), `src/lib.rs`,
`src/raw_sql.rs` (shared helpers `pub(crate)`: `first_keyword`, the `Batch` one-statement check, `json_value`,
`value_size`, `Fence` made generic over its layer closure and its limits), `src/database.rs` (the test entries of
ruling 24), `crates/ferrobase-data/tests/read_layer.rs` (new), `tests/sqlite_facts.rs`, `tests/main.rs`.

Signatures:
```rust
pub enum Piece { Text(String), Value(usize), Table(CollectionName), Field(CollectionName, String), Alias(String) }
pub struct Statement { pub text: String, pub values: Vec<SqlValue>, pub tables: BTreeSet<String>, pub collections: BTreeSet<CollectionName> }
pub(crate) fn assemble(pieces: &[Piece], values: &[SqlValue], ctx: &mut ReadContext<'_>) -> Result<Statement, DbError>;
pub(crate) fn prepare_read<'c>(conn: &'c Connection, statement: &Statement, end: Deadline, timer: &Arc<dyn HookTimer>, stopped: &Arc<AtomicBool>, auth_triggers: &'static [&'static str]) -> Result<ReadStatement<'c>, RawFailure>;
pub(crate) fn run_all(statement: ReadStatement<'_>, cap: usize) -> Result<Vec<SqlRow>, RawFailure>;
pub(crate) fn explain(conn: &Connection, statement: &Statement, …) -> Result<Vec<SqlRow>, RawFailure>; // EXPLAIN QUERY PLAN; id, parent, detail
```
Read layer (`judge_read`): allow `Select`, `Recursive`, `Read` of a table in `statement.tables` or of `json_each` /
`json_tree`, `Function` on `ALLOWED_SQL_FUNCTIONS`; refuse every other action; a write action (insert, update, delete)
gives reason `read_only`. After prepare: `readonly()` must be true (else `read_only`); exactly one statement.

First failing test: `sqlite_facts::a_table_valued_json_each_is_a_read_of_json_each` (records the authorizer actions of
`SELECT value FROM json_each(?1)` and of `json_tree(?1)`; asserts the sets). Then
`read_layer::each_write_form_is_refused_read_only`, in two parts. (a) Through the pieces
(`Database::read_once_for_tests`): `INSERT`, `INSERT … SELECT`, `INSERT … RETURNING`, `INSERT OR REPLACE`, `REPLACE
INTO`, `UPDATE`, `UPDATE OR REPLACE`, `UPDATE … FROM`, `DELETE`, `DELETE … RETURNING`, `INSERT … ON CONFLICT DO UPDATE`,
`WITH x AS (SELECT 1) INSERT …`, `WITH … UPDATE …`, `WITH … DELETE …`, each also in lower case: code `forbidden_sql`,
reason `read_only` (the scan's write pass, ruling 22). (b) Past the scan (`Database::prepare_statement_for_tests` with a
hand-made `Statement` whose `tables` hold the target table): `INSERT INTO main."<t>" …`, `UPDATE main."<t>" …`,
`DELETE FROM main."<t>"`: `forbidden_sql`, reason `read_only` from the read layer. Expected red: stub `judge_read` that
allows all and a scan with no write pass → the statements prepare.

More tests (each a refusal with its code): `PRAGMA x`, `SELECT * FROM pragma_table_info('t')`, `ATTACH`, `DETACH`,
`VACUUM`, `VACUUM INTO 'f'`, `CREATE TEMP TABLE/VIEW/TRIGGER`, `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `RELEASE`,
`ANALYZE`, `REINDEX`, `load_extension('x')`, `fts3_tokenizer('x')`, a function off the list (`sqlite_log('x', 'x')`
from `DENIED_SQL_FUNCTIONS`; `randomblob` is allowed), two statements, a direct table name (`invalid_request` from the
scan, word and position in the message), a table reached only by an alias trick (refused by the layer: a fragment
table set without it), a private auth table (`_secrets` of `auth_fixture::GUARD`: scan refusal), the text of 512 KiB +
1 (`invalid_request`), a text under 512 KiB whose made statement passes 2 MiB (many uses of one fragment:
`forbidden_sql`), 32,767 values (`forbidden_sql`), a `LIKE` with a bound pattern of 1,001 bytes (fails; 1,000 passes),
`json_each(?)` of a 100,000-element list (allowed, all rows), `json_tree(?)` (allowed), a hand-made piece list with an
unknown collection, an unknown field, an alias `1a`, an alias of 65 characters and an alias equal to a table name
(each `invalid_request` from Rust, ruling 21), a piece list with a collection that the package cannot address
(`collection_not_a_peer`), `read_layer::hidden_users_fields_are_null_for_a_member` (the `users` collection of the core
schema text, `$managerRoles` replaced by `["manager"]`, two users; member B reads `email` of A as null and its own email
as text; a manager reads both), and `read_layer::explain_does_not_run_the_statement` (`EXPLAIN QUERY PLAN` rows have
`id`, `parent`, `detail`; a statement that fails at its first step, `SELECT abs(-9223372036854775807 - 1)`, gives plan
rows and no error).

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- read_layer sqlite_facts::a_table_valued`.

Mutations: allow `Insert` → write test part (b) red; drop the write pass → part (a) gives `invalid_request` (red); drop
the readonly check → a non-read-only case red (keep the keyword check too and break each in turn); allow any `Read` →
alias trick red; skip the Rust name check → unknown-name cases red.

Commit: `data: assemble a read statement with fragments under the read layer`.

## Task 6: the read session

Files: `crates/ferrobase-data/src/user_read.rs`, `src/database.rs` (`begin_user_read`, `RunningRead` gets `user` and
`on_stop`, `shutdown` ends user reads, owned `ReaderInUse` form), `src/session.rs` (`Limit::ReadStatement`,
`HookLimits::{read_statement, read_hold_max}`), `ferrobase/src/server_code_settings.rs` (the literal, and
`--read-hold-max-ms` / `serverCode.readHoldMaxMs`: field, `fill!`, `given_keys`, `flag_names`),
`crates/ferrobase-data/tests/user_read.rs` (new), `tests/main.rs`, `crates/ferrobase/tests/settings.rs`.

Signatures:
```rust
pub struct ReadOptions { pub hold: Duration, pub cap_bytes: usize }
impl Database { pub fn begin_user_read(self: &Arc<Database>, user: User, scope: SqlScope, options: ReadOptions) -> Result<UserRead, DbError>; }
pub struct UserRead { tx: SyncSender<ReadMsg>, cancel: ReadCancel, id: u64 } // Drop sends End and does not wait
#[derive(Clone)] pub struct ReadCancel(Arc<…>); impl ReadCancel { pub fn cancel(&self); }
impl UserRead {
    pub async fn all(&self, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Duration) -> Result<Vec<SqlRow>, DbError>;
    pub async fn explain(&self, pieces: Vec<Piece>, values: Vec<SqlValue>) -> Result<Vec<SqlRow>, DbError>;
    pub async fn open(&self, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Duration) -> Result<(), DbError>;
    pub async fn next(&self, batch: usize) -> Result<Option<Vec<SqlRow>>, DbError>; // None: the stream ended and is closed
    pub async fn close(&self) -> Result<(), DbError>;
    pub fn collections(&self) -> Vec<CollectionName>;
    pub async fn end(self);
}
```
The task (`ferrobase_log::spawn_blocking`) takes a reader as `with_reader_parts` does, registers itself (`user: true`,
`on_stop`), runs `BEGIN DEFERRED`, serves messages in order, ends at `End`, drop of the handle, hold end, stop round.
One open stream. `next` after the last row finalizes the statement. Errors after a stop round: `server_busy`; after the
hold: `read_expired`; statement over budget: `hook_timeout` reason `read_statement`; cancel: `aborted`.

First failing test: `user_read::a_read_keeps_its_snapshot_across_a_concurrent_write` (begin, `all` count = 1, a write
commits a second row, `all` again = 1; after `end`, a new read = 2). Expected red: stub that runs each request in its own
`with_reader` → count 2.

More tests:
- `a_stopped_iterator_finalizes_its_statement` (open, one `next`, `close`; then `open` of a second statement works; the
  reader's `sqlite3_next_stmt` count of the task is 0 after close: a test-support count).
- `a_drop_mid_stream_rolls_back_and_returns_the_reader` (`open_connections` back to the pool size; the reader is
  autocommit).
- `a_stop_round_ends_a_running_statement_with_server_busy` (a held long statement with the stepping timer of
  `raw_sql.rs` tests; a real round as in `tests/wal_ceiling.rs`: small `wal_ceiling`, writes that grow the WAL) and
  `…_ends_an_idle_read` (no statement runs; the next request gets `server_busy`; the reader is back in the pool before
  that request, `idle_readers_for_tests`). Both assert one `read_stopped` event (warn) and that the `reads` count of the
  `reads_stopped` event holds the read.
- `the_work_budget_ignores_the_wait_between_batches` (test timer: advance between `next` calls past `timeoutMs`; no
  error; advance inside a step past it → `hook_timeout`, reason `read_statement`).
- `a_cancel_stops_the_running_statement_only` (a cancel with no statement running; the next `all` runs).
- `the_hold_end_gives_read_expired` (test timer past `holdMs`: the next request gets `read_expired`; one `read_expired`
  debug event; the reader is back in the pool); `shutdown_ends_an_open_user_read` (shutdown returns; the read's next
  request fails). The `recv_timeout` path of an idle read runs on the real clock, so no test drives it (ruling 11; no
  time bounds in tests); the report names it.
- `read_all_over_the_byte_cap_is_too_many_rows` (cap 1 KiB; the message names `read.stream`); `read_all_has_no_row_count`
  (20,000 rows with a large cap).
- `a_stream_batch_holds_at_most_batch_rows_and_1_mib` (batch 3 gives 3 rows; rows of 300 KiB give 3 rows a batch; one
  row of 2 MiB comes alone); `a_second_open_while_a_stream_is_open_is_invalid_request` (ruling 29).
- `read_collections_are_the_exact_set` (two tables, one with an `exists` rule over a third: the set of three, sorted;
  an `explain` of a fourth table adds nothing, ruling 28).

`crates/ferrobase/tests/settings.rs`: `settings::read_hold_max_defaults_to_600000` (default 600,000 ms; the flag and the
key set it; 0 refused).

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- user_read` and
`$CARGO_ENV cargo test -p ferrobase --test integration -- settings::read_hold_max`.

Mutations: remove the registry entry for idle reads → idle stop test red; reset the budget at each `next` → work budget
test red; skip `ROLLBACK` on drop → drop test red; skip the user reads in `shutdown` → shutdown test hangs to
`HANG_GUARD` (red).

Commit: `data: the read session of a user: one reader, one snapshot, streams`.

## Task 7: `PRAGMA optimize` and the plan test of sync and rule shapes

Files: `crates/ferrobase-data/src/database.rs` (`WriterCommand::Optimize`, `optimize_now`, `optimize_when_due`,
`OPTIMIZE_INTERVAL`, `trace_reads_for_tests`), `crates/ferrobase-data/Cargo.toml` (`test-support = ["rusqlite/trace"]`,
ruling 27), `crates/ferrobase/src/backend.rs` (`after_open` calls `optimize_now` after migrations),
`crates/ferrobase-data/tests/optimize_plans.rs` (new), `tests/main.rs`, `crates/ferrobase/tests/optimize_open.rs` (new),
`crates/ferrobase/tests/main.rs`.

Signature: `pub fn optimize_now(&self) -> Result<OptimizeReport, WriterError>`; the writer runs `PRAGMA
analysis_limit = 1000; PRAGMA optimize;` outside change capture and logs `event = "sql_optimize"` with the duration and
the tables analyzed (count of `sqlite_stat1` rows before and after).

First failing test: `optimize_plans::sync_and_rule_shapes_keep_their_index_plans_with_statistics`. It opens a database
with a schema with indexes (a collection with an `exists` rule and an index on its grant), fills skewed data, records the
reader statements (rusqlite `trace_v2` with `StmtRef::expanded_sql`, through a test-support hook
`Database::trace_reads_for_tests`) of: a subscription snapshot and a delta (`ferrobase-data` read paths the sync uses), a
window, an aggregate, a find and a get with an `exists` rule. It takes `EXPLAIN QUERY PLAN` of each before
`optimize_now`, then after; asserts that no plan gains a `SCAN` of a table with an index it used before, and no new
`AUTOMATIC` index. It also asserts one `sql_optimize` info event with its duration and table count. Expected red:
`optimize_now` is a stub that does not run `ANALYZE` → assertion that `sqlite_stat1` has rows fails first; the plan
part then guards regressions.

More tests: `optimize_open::open_runs_optimize_after_migrations` (`ferrobase` crate, new module `tests/optimize_open.rs`,
the child-process pattern of `tests/backup_pre_migration.rs`: start, add a migration, start again; in the log lines
`index_of(&log, &["sql_optimize"])` > `index_of(&log, &["migrations applied"])`); `optimize_plans::optimize_when_due_runs_daily`
(test clock: no run within 24 h; a run after, before the next write batch).

Green: `$CARGO_ENV cargo test -p ferrobase-data --test integration -- optimize_plans` and
`$CARGO_ENV cargo test -p ferrobase --test integration -- optimize_open::open_runs_optimize_after_migrations` (the
child process is the test build's `ferrobase` binary, as in `backup_pre_migration.rs`).

Mutations: drop `analysis_limit` → no test (record it); run optimize before migrations → ordering test red.

Commit: `data: PRAGMA optimize after the migrations and once a day`.

## Task 8: the operator maximum and the manifest field of the route heap

Files: `crates/ferrobase-packages/src/manifest.rs` (`CompiledManifest::route_memory_mb: Option<u32>` with
`#[serde(default, skip_serializing_if = "Option::is_none")]`, ruling 26; `RawManifest` field and its check in
`compile_js`, `:268`), every other `CompiledManifest` literal (Facts: 25 in 11 files, `None`), `client/src/manifest.ts`
(`routeMemoryMb?: number`), `crates/ferrobase/src/server_code_settings.rs` (`call_memory_max_mb`, flag, key, `fill!`,
`given_keys`, `flag_names`, check), `crates/ferrobase-js/src/bundle.rs` (`Bundle::route_memory: BTreeMap<PackageName,
usize>`), `crates/ferrobase/src/backend.rs` (fill it where the bundle is made, `:1584`; cut to the maximum with an
`error` log), the package operation check (refuse above the maximum), `crates/ferrobase/tests/settings.rs`,
`crates/ferrobase-packages/tests/manifest.rs`.

First failing test: `settings::call_memory_max_defaults_to_256_and_is_checked` (`ferrobase` crate): default 256; below
`--shared-call-memory-mb` or above `--shared-thread-memory-mb` refused with both names in the message. Expected red:
unknown flag.

More tests: manifest parse accepts `routeMemoryMb: 64`, refuses 0 and non-integers; a manifest with no value
serializes with no `routeMemoryMb` key (the JSON equals today's); an operation with 512 and a maximum of 256 is refused
(`code` of the operation refusal); a start with a stored manifest of 512 and a maximum of 256 gives 256 in the bundle
and logs `error` once.

Green: `$CARGO_ENV cargo test -p ferrobase --test integration -- settings::call_memory_max` and
`$CARGO_ENV cargo test -p ferrobase-packages --test integration -- manifest::`, then
`cargo clippy --workspace --all-targets -- -D warnings` (shared type `CompiledManifest`).

Mutations: skip the cut → start test red; skip the upper check → settings test red.

Commit: `serverCode: the maximum call memory and the routeMemoryMb manifest field`.

## Task 9: weighted places on the shared threads

Files: `crates/ferrobase-js/src/shared.rs` (a call takes `places_of(memory) = ceil(memory / shared_call_memory_bytes)`
places; slot choice needs that many free places; class caps count places), `src/engine.rs` (`Unit::create` with the
call's memory; the runtime count weights; an idle runtime is reused only by a call of the same memory), `src/call.rs`
(`CallStart::memory_bytes: Option<usize>`), `src/runtime.rs` / `src/pool.rs` (route calls get the bundle's
`route_memory` of the package), `crates/ferrobase-js/tests/shared_threads.rs`, `tests/pool_model.rs`.

First failing test: `shared_threads::a_raised_route_call_takes_its_weight_in_places` (thread of 4 places of 16 MiB; a
route call of 48 MiB takes 3; a normal call takes the 4th; a second raised call waits until the first ends). Expected
red: the second raised call starts at once.

More tests: `pool_model` model test with random call sizes: the sum of the memory of the calls of a thread never passes
`shared_thread_memory_bytes`; `a_raised_call_has_its_heap_limit` (a JS call allocates 30 MiB in a 48 MiB route: ok; in a
normal route: `out_of_memory`); `an_idle_runtime_is_not_shared_between_sizes`.

Green: `$CARGO_ENV cargo test -p ferrobase-js --test integration -- shared_threads::a_raised pool_model`.

Mutations: count one place per call → model test red; reuse any idle runtime → idle test red.

Commit: `js: a call takes places by its memory limit`.

## Task 10: the call memory reaches the primitives

Files: `crates/ferrobase-js/src/primitives.rs` (`Outside::memory_bytes`), `src/shared.rs` (fill it from the call),
`crates/ferrobase-js/tests/primitives.rs`.

First failing test: `primitives::outside_has_the_memory_of_the_call` (a route of a package with `routeMemoryMb: 32`: a
test op echoes `Outside::memory_bytes` = 32 MiB; a job: 16 MiB). Expected red: field absent → stub 0.

Green: `$CARGO_ENV cargo test -p ferrobase-js --test integration -- primitives::outside_has_the_memory`.

Commit: `js: the primitives know the memory limit of their call`.

## Task 11: the JS half and the primitives

Files: `crates/ferrobase-js/src/server_module.js` (`read` on user views; the read object; frozen fragments; `read` in the
name list of `routeStubDb`, `:1800`, and absent from the `ctx` views of guards, hooks and data steps), `src/primitives.rs`
(`op: "read"` parse: `kind` = `begin | all | explain | open | next | close | end`, pieces, values; routing; `UserReads`
argument), `src/user_reads.rs` (new: `UserReads` table, at most 4, `ReadCancels`), `src/lib.rs`, `src/side.rs` (`SideKind::ReadCancel`,
op `read.cancel`), `src/shared.rs` (the table beside `scope`; drop at attempt end), `src/runtime.rs` + `src/pool.rs`
(`Start::schema_names`, native `schemaHas`), `web/route.js`, `web/listener.js` (no-caller stubs have no `read`),
`crates/ferrobase-js/tests/user_read_api.rs` (new), `tests/main.rs`.

JS surface: `view.read(fn, { holdMs })` on `route` view with a caller and on `.as(user)` of `global` and `admin`.
`read.sql` (tagged template → frozen fragment of pieces), `read.table`, `read.field`, `read.alias`, `read.join`
(sync `invalid_request` on unknown names through `schemaHas`), `read.all(fragment, { timeoutMs, signal })`,
`read.stream(fragment | template, { timeoutMs, signal, batch })` (async iterator; `return()` sends `close`; a throw in
the loop closes), `read.explain`, `read.collections()` (sync, from the last answers). `signal`: a listener sends
`read.cancel`; an aborted signal at the call rejects at once with `signal.reason`. The read ends when `fn` settles
(`end`), also on a throw. Full authority (`db.read` of `global`/`admin` with no `as`): `unavailable_here`. In a
transaction: `unavailable_here`.

First failing test: `user_read_api::a_route_reads_a_join_as_its_caller` (two users, two companies; a route that joins
lines and accounts through `read.table` returns only the caller's rows; `read.collections()` equals the exact set).
Expected red: `ctx.db.read is not a function`.

More tests: unknown collection / field / alias throw `invalid_request` synchronously (before any request: the test op
count is 0); a direct table name in text → `invalid_request` naming the word, piece and byte; `collection_not_a_peer`;
`db.as(user).read` in a job works; `db.read` with full authority → `unavailable_here`; inside `db.transaction` →
`unavailable_here`; a fifth open read → `invalid_request`; a stream `break` closes the statement (the next `open`
works); `signal` abort mid-statement → rejects with the reason; the end of the call drops the reads (pool reader count
back); `read.all` past the call memory → `too_many_rows`; a raised route (`routeMemoryMb: 64`) returns the same result;
`holdMs` above the maximum → `invalid_request`; `users` hidden email null through the API (the real core schema).
Also: `ctx.admin.db.as(user).read` in a route reads as `user`; a throw in `fn` ends the read (reader count back) and
the call gets the throw; the module `db.read` in a route → `unavailable_here` (`routeStubDb`); `db.read` in a guard, a
`before` hook and a data step → `unavailable_here`; `read.sql` binds null, a boolean, a number, a string, and an array
as its JSON text (read back through `json_each(${[1, 2]})`); a fragment is frozen (`Object.isFrozen`) and has no
`then`; `read.join([a, b], ', ')` and a fragment separator; `read.alias('1a')`, an alias of 65 characters and an alias
equal to a table name throw `invalid_request`; `read.stream` of a template; `timeoutMs` 0 or 30,001 and `batch` 0 or
1,001 → `invalid_request` (ruling 30); an aborted `signal` at the call rejects at once with `signal.reason` (no
request); a write text through `read.all` → `forbidden_sql` with reason `read_only`; `read.collections()` after an
`explain` only is empty.

Green: `$CARGO_ENV cargo test -p ferrobase-js --test integration -- user_read_api`.

Mutations: skip the Rust `can_address` check (JS check still on, bypass with a hand-made piece list through `P.request`)
→ peer test red; do not drop reads at attempt end → reader count test red; allow `read` in a transaction → its test red.

Commit: `js: ctx.db.read: SQL reads as a user with fragments and streams`.

## Task 12: types and docs

Files: `client/src/server.d.ts` (a new `UserReadDb extends UserDb` with `read<T>(fn: (read: Read) => Promise<T>,
options?: { holdMs?: number }): Promise<T>`, ruling 25; `Db.as(user): UserReadDb`; `RouteContext.db` and
`ListenerContext.db` become `UserReadDb & ReadDb`; `Read`, `Fragment` (branded, frozen), `ReadAllOptions`,
`ReadStreamOptions`, `QueryPlanRow`), the type fixture of `client/tests/server-types.test.ts`
(`tests/fixtures/server/packages/notes/server/good.ts` gains `read` uses; new `bad-read.ts`, added to `checked`),
`docs/specs/2026-12-06-js-runtime-3-design.md` new section 6.5a
"Read SQL as a user", `README.md` (bind literal values; large results stream or raise `routeMemoryMb`; `fold`,
`natural`; `--read-hold-max-ms`, `--call-memory-max-mb`), the in-app help of nothing (Ferrobase has no app help).

First failing test: `server-types.test.ts` with `good.ts` using `ctx.db.read` in a route, `db.as(user).read` in a job
and `ctx.admin.db.as(user).read`, `read.sql` assigned to `Fragment`; `bad-read.ts` marks `// error here` on `db.read`
of full authority (`Db`), on `tx.read` and `tx.as(user).read` in a transaction, and on `ctx.db.read` of a guard.
Expected red: property `read` does not exist (in `good.ts`).

Green: `source ~/.nvm/nvm.sh && nvm use 26 && cd client && CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-user-sql-read/target
pnpm exec vitest run tests/server-types.test.ts` (the release binaries first, Global Constraints) and `pnpm exec tsc
--noEmit` in `client/`.

Commit: `docs: read SQL as a user`.

## Task 13: release measurement through the real API

Files: `crates/ferrobase-js/examples/user_read_e2e.rs` (new, `required-features = ["test-support"]`),
`crates/ferrobase-js/Cargo.toml` (`[[example]]`).

It makes the 500,000-line ledger of the bench in a real `Database` with the bench schema as collections and rules, a
`Pool` with a bundle whose route runs (a) a report (trial balance + balance sheet in one read), (b) the four long-run
shapes, (c) a 50,000-row streamed export. It prints each time beside the bars (1 s / 2 s / 5 s) and the load average.
No assertion.

Run: `$CARGO_ENV cargo run --release -p ferrobase-js --features test-support --example user_read_e2e`.

Commit: `bench: read SQL as a user through the real API`.

## Docs

- `docs/specs/2026-12-06-js-runtime-3-design.md`: section 6.5a (API, fragments, scan, read layer, limits, codes, the
  session, stop rounds, `fold`/`natural`), and a line in 6.5 that `db.sql` can call `fold` and `natural`.
- `README.md`: the settings `--read-hold-max-ms`, `--call-memory-max-mb`, manifest `routeMemoryMb`; "bind literal
  values"; "a large result streams".
- `client/src/server.d.ts` doc comments; `client/src/text.ts` doc comments.

## Owner decisions

Answered by the controller (owner away), 2026-12-22:

1. Option A: weighted places, no overcommit.
2. The gate is the operator maximum alone (a memory raise is a resource limit, not a right); no grant line.
3. `caseless = "=0.2.2"` as a direct workspace dependency: accepted.
4. **Split.** PR 1 (this branch) ships G13 WITHOUT Tasks 8-10: `read.all` is bounded by the normal call heap
   (`shared_call_memory_bytes`), with no fixed row count; large results stream. Task 11 reads the call memory from the
   pool settings, not from `Outside::memory_bytes`. Tasks 8-10 are PR 2 of this lane, on a new branch from `main` right
   after the merge of PR 1; PR 2 then makes `read.all` use the raised route limit. PR 1 order: Tasks 1-7, 11, 12, 13.

Not owner items (opus pass): the write-keyword pass, three-valued folding, test entries, the `UserReadDb` type, the
manifest serde form and the client test config are controller rulings (19-30). The direct dependency `caseless`
(ruling 19) goes to the caller before Task 1.
