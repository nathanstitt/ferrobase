# App Fields on `users` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An app declares extra fields of the built-in collection `users` in `<app>/users.ts`. They are real columns of `users`, with their own migrations in `<app>/migrations/` and the ledger owner `app`. Each extra field has an explicit read rule. A client writes an extra field only when its write rule permits it, and never writes a built-in field through this path.

**Architecture:** `users.ts` default-exports `extendUsers({ fields, fieldRules })` from `@ferrobase/client/schema`. The server bundles and evaluates it as it does a `schema.ts`, and `ferrobase_data::merge_user_fields` merges the extension JSON into the compiled built-in schema text before the manager-role fill. When an extension exists, the merge also gives `users` the update rule "the user of the row, or a manager", and gives each field with no write rule (built-in and extra) the rule `{"_or": []}` (nobody). So the existing write path (`authority.rs`, `database.rs`) enforces the rules with no change. The migration runner gets a third owner, `PackageName::app()`, which runs after the built-in files and before the packages, and which may only add or drop its own columns of `users`. A built-in file that loses an app column is refused.

**Tech Stack:** Rust (edition 2024), rusqlite, serde_json, Rolldown (schema bundle), QuickJS (pure evaluation), TypeScript (`client/`, vitest, tsc).

**Spec:** Research brief `/Users/nas/code/ferrobase-control/prep/app-user-fields.md` (base 9d72e487, older) with the owner answers below. Design documents that this plan changes: `docs/specs/2026-12-14-packages-4-design.md` 11.1, `docs/specs/2026-12-10-auth-1c-design.md` 5.1 and 5.5. Line numbers in this plan are of `origin/main` at `4f345674` (after #73 one test binary per crate, #74, #76, #78, #82 built-in schema `ferrobase`, #84 ScopeNeed, #87 `invalid_config`, #90 `ferrobase_testlog::private_tempdir`).

## Owner answers (binding, 2026-12-21/22)

1. Q1, option A: the extra fields are real columns of `users`, declared by the app project.
2. Q7: each extra field must have an explicit read rule; the generator and the start refuse a field with no read rule. The read rule of Ferrobase for `users` rows stays.
3. Q2: free names. The generator and the start refuse a name that collides with a built-in field of `users`, with a clear error. No fixed prefix.
4. Q3: the declaration is `<app>/users.ts`.
5. Q4: only `users`, not `user_groups`.
6. Q5: no schema maximum length for text now (a separate gap; out of scope).
7. Q6: a manager may write an extra field of a user with an equal or higher role. The row rule is "the user of the row, or a manager"; the field write rule makes it narrower.
8. No backward compatibility: nothing is live. No upgrade paths or shims.
9. A field with no write rule means that no client can write it. A client never writes a built-in field of `users` through this path (the `FieldDenied` refusal), whatever the app declares.

## Facts checked on 4f345674 (the brief's "Not verified" items and changed facts)

- **Inserts into `users` with a fixed column list:** none on a production path. Auth makes users with `Op::Insert` through the schema (`ferrobase-auth/src/setup.rs:187`, `ops.rs:672` (`create-user`), `invite.rs:189`; provider sign-in goes through the invite and ops paths). Fixed lists exist only in tests and test support (`ferrobase-sync/src/test_support.rs:447`, :456, :1772; `crates/ferrobase/tests/core.rs:194`; `seed_snapshot.rs:910` test). An extra field that is nullable or has a default needs no value there. So the merge refuses `required` with no `default` (ruling 3).
- **Files on a built-in collection:** a reference stores the collection address text, and `users` parses as the built-in collection (`ferrobase-data/src/files/rows.rs:464`). File URLs go by file id (`crates/ferrobase/src/files_http.rs:231-234`). No code limits a file field to a package collection. Only the migration file-step check refuses it: `file_steps.rs:117` accepts a built-in collection only for the built-in package. Task 6 proves the whole path.
- **Backup and restore:** a backup set is the database file. A restore into an app with other extra fields meets the ledger plan at the next start (`run.rs` `plan`, :903-943: `AppliedMissing`, `ChangedChecksum` for `app` rows, because ruling 10 always passes the app set) and then the shape check (`backend.rs:1340-1357`). Both stop the start before a write. No backup code reads the schema.
- **Auth effects of a client write of `users`:** the effects are SQLite triggers on `role`, `disabled`, `superuser` and on delete (`ferrobase-auth/src/schema.rs:161-260`). An update of extra fields only fires none of them. Built-in fields are refused before the write (ruling 4). The auth guard refuses an update of `id`, `superuser`, `disabled`, `email` and `username` outside the auth scope (`ferrobase-auth/src/schema.rs:313`, `ferrobase-data/src/guard.rs:242-246`); it does not refuse other columns.
- **Who reads `metadata` in TinyCld v1:** not in this repository; an app decision. The plan makes each app state a read rule (owner answer 2).
- **Changed since the brief:** the guard now also lists `username` (fix-items merged; brief said `superuser`, `disabled`, `email` only). The client error code of `WriteError::FieldDenied` is `rule_denied` (`database.rs:827-835`, :965); there is no code `field_denied`. The built-in schema is `ferrobase` (`PackageName::builtin()`, `BUILTIN_PACKAGE`, `names.rs:112`; client `ferrobaseTables`/`ferrobaseSchema`). `auth.managerRoles` is empty by default (`ferrobase-auth/src/settings.rs:241`): a test that needs a manager sets it. Migrations at a start that changes the package set run after `install` sets the guard, but in the system scope (`operation/steps.rs:1227`, `ferrobase-auth/src/schema.rs:379-382`), so an `ALTER TABLE "users"` there passes the guard. The generator never writes `DROP COLUMN`: a dropped column is a rebuild (`generate.rs:11-18`); a rebuild of `users` would drop the auth triggers and other columns, so the app path has its own planner (ruling 8).
- **Built-in files that touch `users`:** 6 built-in files (`core_package.rs:17-24`). `0001` makes `users`; the up parts of `0002`, `0003` and `0004` only add columns (and `0003` an index); their down parts rebuild `users` (`0002_role.sql:6-13`, `0003_seq.sql:7-15`, `0004_users_auth.sql:11-21`). No command runs a built-in down: `migrate down` refuses the built-in package (`migrate.rs:138-145`, :671), and operations reverse only packages. The one existing test reads the up part of `0004` alone (`crates/ferrobase/tests/core.rs:332-344`).
- **`app` is reserved** (`names.rs:124`), so no package takes it. `table_owner` maps `app_passwords` (a built-in table) to an owner named `app` (`names.rs:190-201`), so the app never enters a table-owner set (ruling 5).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: `users.ts` default-exports `extendUsers({ fields, fieldRules })`; the result is a frozen object `{ compiled, users }`, branded so that `isUsersExtension(value)` is true only for it. `compiled` is a `CompiledSchema` (`formatVersion: 6`) with the one collection `users` that holds the extra fields only, `indexes: []`, all four rules `null`, no `search`. `users` is a `CollectionHandle` named `users` whose compiled form is the built-in `users` plus the extra fields — the format reuses the field parser of the server and keeps the client handle usable for subscriptions — a rename of the function in each app.
2. Ruling: the server merges at the JSON level: `merge_user_fields(core_text, extension_text)` in a new module `crates/ferrobase-data/src/users_fields.rs` makes the merged built-in text, and `core_package::compiled_schema_with_users` fills the manager roles over the merged text. The merged text replaces the one `ferrobase` entry of `App.compiled`. An app with no `users.ts` gets the byte-identical built-in text, so the same schema version, no file and no ledger row (brief "Wanted behavior" 7) — the write path needs no change, and the files that dav-3 and mail-2 change (`database.rs`, `authority.rs`, `rule.rs`, `server_read.rs`) stay untouched — a later move of the rules into Rust structs.
3. Ruling: allowed field types are `text`, `int`, `real`, `bool`, `date`, `enumOf`, `json` and `file`. Refused, by the client builder and again by the server merge: `relation`, `unique`, `search`, a field `required` with no `default` (a `file` field can have no default, so a required file field is refused), the names `id` and each built-in field name of `users`, a `fieldRules` key that is not an extra field, an extra field with no `read`, and an extension with no field. Each refusal is `SchemaError::Invalid` with `collection: "users"`, the field, and a message that names `users.ts` — each Ferrobase-made insert of `users` must succeed with no value for the field (Facts) — a later relaxation is additive.
4. Ruling: when an extension exists, the merged `users` has the update rule `{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}` (the compiled form of `userOrManager`, the same text as the read rules of the private fields), create and delete stay `null`, and each field (built-in and extra) that has no `write` gets `"write": {"_or": []}` (an empty `or` is false, `expr.rs` test `empty_and_is_true_and_empty_or_is_false`). A refused field is `WriteError::FieldDenied` (client code `rule_denied`); no new error code — owner answers 7 and 9, and the existing order of checks (row rule on the old and new row, then field rules, `authority.rs:81-94`) — a new code later is a protocol change.
5. Ruling: names `ferrobase_data::APP_PACKAGE: &str = "app"`, `PackageName::app()`, `PackageName::is_app()` (in `names.rs`, re-exported beside `BUILTIN_PACKAGE`). `CollectionName::new(&PackageName::app(), _)` is never made. The app is never in a table-owner set (`run` sets of `up_inner` :1511, `down_inner` :1633, `plan_operation`, `Current::owners`): filter it as the built-in package is filtered — `table_owner("app_passwords", {app})` would give `app` — a rename of the ledger value (nothing is live).
6. Ruling: run order is built-in, then app, then the packages in the caller's order (`ordered`, `run.rs:958-961`, a stable three-way partition) — app fields exist before a package file reads `users` — none.
7. Ruling: an app file may hold only `ALTER TABLE "users" ADD COLUMN "<c>" …;` and `ALTER TABLE "users" DROP COLUMN "<c>";` statements (quoted or bare names, any ASCII case), where `<c>` is no built-in column of `users` (the columns that the built-in files make, read from the scratch database of `core_tables`, `run.rs:1053-1067`), and file-step lines. No data step (`NNNN_x.data.ts`). The runner checks each section at plan time, before the migration transaction opens, with `crate::lex`, and gives `RunError::AppFileRefused { file, reason }` (code `app_file_refused`). After the statements, the snapshot check accepts for the app only a change of the `table` row of `users`; any other changed object gives `AppFileRefused` too — a mistake guard for trusted app code, two layers because the lexer check misses a statement form that SQLite accepts — a refused hand-written file that SQLite would accept.
8. Ruling: `migrate generate --package app` uses its own planner `generate_app_users`: a new extra field gives `ALTER TABLE "users" ADD COLUMN <column_definition>;` (`ddl.rs:155`) in the up part and `ALTER TABLE "users" DROP COLUMN "<f>";` in the down part (fields in name order; downs in reverse order), with the loss line `users.<f>` and, for a file field, the down free step `users.<f>`. A removed extra field needs `--allow-drop users.<f>` (else exit 3, `NeedsDecision`) and gives `DROP COLUMN` up (free step for a file field) and `ADD COLUMN` down. Any other difference of a column of `users` (type, default, required, check) is `GenerateError::AppUsersChange { field, reason }` with the text "drop the field and add a new one". The planner never rebuilds `users` — a rebuild drops the auth triggers and every column that it does not copy — no in-place type change of an extra field.
9. Ruling: the runner refuses a built-in file that removes a column of `users` that no built-in file makes: before each built-in item it reads the column names of `users` (none when the table does not exist), and after the item each such app column must still exist; else `RunError::AppColumnsLost { file, columns }` (code `app_columns_lost`) and the whole transaction rolls back. A static test also checks the up part of each built-in file (Task 3) — owner's concern "a later built-in migration drops the app columns with no error" — one read of `PRAGMA table_info` per built-in file.
10. Ruling: the app set is always passed to the runner by the binary (`backend::migrations_of`, `migrate` commands), with no files when `<app>/migrations/` does not exist (`PackageMigrations::from_dir`, `run.rs:211-220`). So `app` ledger rows with no file give `AppliedMissing`. `migrate status` lists `app` only when it has a file or a ledger row, so an app with no extension has unchanged output — fail closed on a restore; stable output — none.
11. Ruling: the direct auth CLI (`auth_command.rs:1048-1067`) keeps the built-in schema: it runs only the built-in migrations and writes only built-in fields; an extra column gets its SQL default or null from the `ADD COLUMN`. Task 4 proves `create-user` with and without a running server in an app with extra fields — `--app` is optional there (`DirectInputs.app`, :630), so the direct path cannot always find `users.ts` — none for the fields that ruling 3 allows.
12. Ruling: `users.ts` is bundled with the app directory as its package directory: it may import `@ferrobase/client/schema` and files under the app directory (the rule of a package `schema.ts`, `schema_bundle.rs:350-359`). New `ferrobase_build::build_users_bundle_with_files(app: &Path) -> (Result<String, BuildError>, Vec<PathBuf>)`; its entry checks `isUsersExtension` and exports `value.compiled`; the read files go to the dev watch set (`compiled_schemas_with_files`, `crates/ferrobase/src/schema.rs:42`) — the same bundle rules as a package — none.
13. Ruling: the marker `$managerRoles` is allowed in `users.ts` (the fill runs over the merged text) and refused in a package schema (`schema.ts` and the JSON of a Rust package) with `the marker "$managerRoles" is only for users.ts`: there the marker is never filled, so a rule with it would never match a manager — fail closed with a clear error instead of a silent false rule — a package that wants managers waits for a package-level helper.
14. Ruling: `exists` on extra fields is not supported: `ferrobaseTables.users` stays the built-in definition — YAGNI — an app that needs it asks later.
15. Ruling: types: `client/src/server.d.ts` gets `export interface AppUsers {}` and `type FerrobaseHandles = Omit<(typeof ferrobaseSchema)['collections'], keyof AppUsers> & AppUsers`. When the app has an extension (`!app.schema.app_user_fields().is_empty()`), the generated `ferrobase-env.d.ts` of each package adds `import type appUsers from '<path to <app>/users>'` and, inside `declare module 'ferrobase:server'`, `interface AppUsers { users: (typeof appUsers)['users'] }`. `ferrobase-fields.ts` lists the extra non-json fields of `users` after the built-in ones, from the merged text with no new code — a package binding has no capital letter, so `appUsers` never collides — a rename later.
16. Ruling: a shape difference on a column of `users` that is no built-in field (`schema.app_user_fields()`, or a column that the schema does not have) belongs to `PackageName::app()` in `Mismatch.package` (`run.rs:2206-2217`); `mismatch_message` and `schema_pending` (`backend.rs:1645-1680`) then print `run: ferrobase migrate generate --package app --name <name>` and not the "binary and data directory" text — a clear next step — none.
17. Ruling: no own limit on the count of extra fields; SQLite's column limit (2000) is the bound, and its error names the statement — no need found — a later limit.
18. Ruling: documents change with the code in Task 7 only: packages-4 11.1, auth-1c 5.1 and 5.5, `README.md` (a new section "Extra fields of users" beside the section on `users`), `client/README.md`. Older plans keep their text — none.
19. Ruling: on a conflict with mail-2 (`client/src/schema.ts`, package schemas) or dav-3 (`database.rs`, `server_read.rs`), the controller merges `origin/main`; this plan adds its client code as one block after `ferrobaseSchema` (`schema.ts:1381`) and does not touch `rule.rs`, `database.rs`, `authority.rs` or `server_read.rs` — fewer conflicts — one merge commit.

## Owner questions

None. Every decision above is reversible (nothing is live) and inside the owner answers.

## Global Constraints

- TDD: red on an assertion first, then green. No sleeps or time bounds except `HANG_GUARD`. Random input is allowed, but not in end-to-end tests. No fixed ports (`serve --port 0`, `start_app`). No real network. Temp directories are 0700: `ferrobase_testlog::private_tempdir()`.
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable: a column name in generated migration text goes through `ident`/`column_definition` (`ddl.rs`), and a runtime read binds values (`PRAGMA table_info` with a constant table name). No new process-wide state. `unsafe` is forbidden. Start tasks and threads with the `ferrobase_spawn`/`ferrobase_log::spawn_*` helpers.
- Tests that list keys, fields or files compare sets, not fixed counts.
- Changes to vendored crates (`vendor/`, `third-party/`) are owner items: none are planned.
- Every cargo command uses this prefix exactly (written `$ENV` below):
  `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-app-user-fields/target CARGO_BUILD_JOBS=6`
- Machine: this Mac, worktree `/Users/nas/code/ferrobase-app-user-fields`. Locally run only the task's own new or changed tests (red, then green), `$ENV cargo fmt --all --check`, and one `$ENV cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest (`cargo nextest run --workspace`).
- One test binary per crate (#73): a test of `tests/<file>.rs` runs with `$ENV cargo test -p <crate> --test integration -- <file>::<test>`. A new test file needs `mod <file>;` in that crate's `tests/main.rs` (in name order). Unit tests: `$ENV cargo test -p <crate> --lib <module>::`.
- Client tests need Node 26 or later and both release binaries, because `client/tests/global-setup.ts:11-13` refuses to start without them, also for one schema test: `$ENV cargo build --release -p ferrobase` and `$ENV cargo build --release -p ferrobase --features test-support --bin ferrobase-test` (README "Checks", :5027-5039). Then `sh -c 'cd client && pnpm exec vitest run <files>'` and `pnpm exec tsc --noEmit -p client`. Run them only in the tasks that change `client/`.
- No file of `example/app` or `example/lib` changes, so no React Compiler record changes. Tests write `users.ts` into copies (`common::example_copy()`).
- Every command runs in the foreground; split a command that runs more than 10 minutes.
- Implementers edit files only with Edit/Write, stage named paths only, and each commit compiles.
- No mention of Claude or AI in commits or the PR.

## Security checklist (every implementer brief carries it; every review checks it)

- **Read rules of extra fields:** each extra field has an explicit `read`; the client builder and the server merge both refuse a field with no `read` (also `read: undefined`). The row read rule of `users` stays "each signed-in user" (`schema.ts:1323`). A guest or a member who fails a field's read rule never gets the value: through a subscription snapshot and delta, through `changes`/realtime commits, through a filter or an order on the field (it is null for them), through `expand` from another collection, and through a user-scoped server read (`ctx.db` with the user's authority). These all go through the existing field projection, which Task 2 tests on the extra fields. Server code with full authority reads all fields, as for built-in fields.
- **Who may write:** no client insert and no client delete of `users` (rules stay `null`). An update needs the row rule "the user of the row, or a manager" on the stored row and on the new row. Then each changed field's write rule: a missing write rule is `{"_or": []}` (nobody), also for a superuser client (`Authority::User`; the superuser flag gives no rule bypass, `authority.rs:21-26`). Each built-in field (`name`, `role`, `email`, `username`, `email_verified`, `disabled`, `superuser`) is always `FieldDenied` through this path, also for a manager, also when the app declares a `write` for it (a built-in name in `fieldRules` is refused). A built-in field that a later version adds is refused by default (the merge gives every field with no write rule the empty `or`). Server code with full authority is unchanged; the auth guard still refuses `id`, `superuser`, `disabled`, `email` and `username` outside the auth scope.
- **Names:** an extra field with the name of a built-in field of `users` (or `id`) is refused by the client builder, by `migrate generate`, `migrate check` and by the start (all go through `merge_user_fields`) before any database write. A later Ferrobase with a new built-in field that an app already uses stops at the schema load with a message that names `users.ts` and the field. The name form is `^[a-z][a-z0-9_]*$` (the existing field-name check), so no name starts with `_` (`_version`, `_seq`, `_doc`).
- **Schema changes of `users`:** only app files change `users`, and only by `ADD COLUMN`/`DROP COLUMN` of non-built-in columns (ruling 7). A package file that touches `users` still gives `core_table_changed` (`run.rs:1170`). A built-in file that loses an app column gives `app_columns_lost` (ruling 9) and rolls back. The down part of an app file is `DROP COLUMN`, never a rebuild, so the auth triggers on `users` survive (`ferrobase-auth` `install` also makes them again at each start, `schema.rs:359-404`). No command runs a built-in down part (Facts).
- **Scope and authority:** the `users.ts` bundle is pure (`evaluate_pure` under `LOAD_LIMIT`, the same as a package schema) and imports only the builder and app files (ruling 12). The marker `$managerRoles` is filled only in the merged built-in text; a package schema with it is refused (ruling 13).
- **Threads and races:** no new thread or task; the evaluation runs on `ferrobase_log::spawn_blocking` as for a `schema.ts` (`crates/ferrobase/src/schema.rs:108-123`). App files run inside the one migration transaction of the start, under the data-directory lock.
- **Limits:** evaluation time is `LOAD_LIMIT`; file size per field is its `maxBytes` or the upload limit; field count: SQLite's column limit (ruling 17). No text length limit (owner answer 6).
- **Durability across restarts:** app files and built-in files commit in one transaction with their ledger rows; a restart re-checks checksums of `app` rows. A restore with other app files stops at the ledger plan or the shape check (Facts).
- **Descriptors and temp files:** `generate --package app` writes with `write_new` (temp file, `sync_all`, `hard_link`, remove, `migrate.rs`), into `<app>/migrations/` made with `create_dir_all`. Tests use `private_tempdir()`.
- **Fail-closed defaults:** no extension → no change at all. An extension → only the declared rules open anything. A missing write rule → nobody. An unknown statement in an app file → refused before the transaction. An orphan `app` ledger row → `AppliedMissing`.

## Review Focus

1. A member sends one update with `nickname` and `role` (a new value): the whole write is refused with `FieldDenied` for `role`, and `nickname` does not change (Task 2, `a_write_with_a_builtin_field_is_refused_whole`).
2. A member updates a field of another user that the field's write rule would pass: the row rule refuses it first (`RuleDenied`), so a field rule never opens another user's row (Task 2, `a_member_cannot_write_a_field_of_another_user`).
3. A start of a data directory whose `app` rows have no files in the app (a restore into another app): refused with `AppliedMissing`, the database file unchanged (Task 4, `a_restore_with_app_rows_and_no_app_files_is_refused`).
4. A start with a changed package set and a pending app file in the same start: the app file runs in the hold, in the system scope, after `install` set the guard (Task 4, `an_app_file_and_a_new_package_in_one_start`).
5. `migrate down --package app` on a data directory that a server made (auth triggers on `users`): `DROP COLUMN` keeps the triggers and the built-in columns, and the next start passes (Task 4, `down_of_an_app_field_keeps_the_auth_triggers`).

## File Map

- `client/src/schema.ts` — new block after `ferrobaseSchema` (:1381): `extendUsers`, `isUsersExtension`, `userOrManager` (export the private function at :1240-1242 under the same name), types `UsersExtension`, `UsersExtensionOptions`. `client/src/server.d.ts:28` (`AppUsers`). `client/tests/schema.test.ts`, `client/tests/schema-types.test.ts`, `client/tests/fixtures/server/` (Task 5), `client/tests/server-types.test.ts`.
- `crates/ferrobase-build/src/schema_bundle.rs` — `entry_code` (:63-70) takes the check function and the message; new `build_users_bundle_with_files`; `USERS_FILE` const; `crates/ferrobase-build/src/lib.rs` re-export.
- `crates/ferrobase-data/src/users_fields.rs` (new), `src/lib.rs` (module and re-exports), `src/names.rs` (`APP_PACKAGE`, `app()`, `is_app()`), `src/schema.rs` (one private field `app_user_fields: BTreeSet<String>` of `Schema` (:628-635) with `app_user_fields()` and `set_app_user_fields()`; `merge` keeps the field of `self`).
- `crates/ferrobase-migrate/src/run.rs` — `ordered` :958, owner sets :1511, :1633, `plan_operation`, `first_violation` :1145-1210, `run_items` :1322-1404, `core_tables` :1053-1067 (also gives the built-in columns of `users`), new errors beside `CoreTableChanged` (:489-498, codes :725), `package_of` :2206-2217, `ShapeMismatch::packages` :2143-2149. `src/app_users.rs` (new: the statement check). `src/generate.rs` (`Names` :414-432, new `generate_app_users`, `GenerateError::AppUsersChange` beside :235). `src/file_steps.rs:117`. `src/lib.rs` exports.
- `crates/ferrobase/src/schema.rs:42-77` (load `users.ts`, merge, marker refusal), `src/core_package.rs` (`compiled_schema_with_users`, `schema_with_users`), `src/app_users.rs` (new: `app_migrations(app_dir)`), `src/backend.rs` (`migrations_of` :1606-1612, `schema_pending` :1645-1661, `mismatch_message` :1666-1680), `src/migrate.rs` (`generate` :266-317, `check` :456-492, `status` :521-600, `down` :670-726, `Current` :177-227), `src/types_command.rs` (`generated_for` :288-349), `src/lib.rs` (module).
- Tests: `crates/ferrobase-data/src/users_fields.rs` (unit), `crates/ferrobase-data/src/names.rs` (unit), `crates/ferrobase-migrate/tests/app_users.rs` (new), `crates/ferrobase/tests/user_fields.rs` (new), `crates/ferrobase/tests/migrate.rs`, `crates/ferrobase/tests/core.rs`, `crates/ferrobase/tests/types_command.rs`, `crates/ferrobase/src/types_command.rs` (unit), `crates/ferrobase-build/tests/` (the schema bundle tests file that tests `build_schema_bundle`).
- Docs (Task 7): `docs/specs/2026-12-14-packages-4-design.md` 11.1 (:324-344), `docs/specs/2026-12-10-auth-1c-design.md` 5.1 (:70-91) and 5.5 (:148-165), `README.md`, `client/README.md`.

## Names the tasks share

| Name | Where | Made in |
|---|---|---|
| `extendUsers(options)`, `isUsersExtension(value): boolean`, `userOrManager(row)` | `client/src/schema.ts` | Task 1 |
| `ferrobase_build::USERS_FILE: &str = "users.ts"`, `build_users_bundle_with_files(app: &Path) -> (Result<String, BuildError>, Vec<PathBuf>)` | `schema_bundle.rs` | Task 1 |
| `ferrobase_data::merge_user_fields(core: &str, extension: &str) -> Result<MergedUsers, SchemaError>`; `pub struct MergedUsers { pub compiled: String, pub fields: BTreeSet<String> }` | `users_fields.rs` | Task 1 (rules: Task 2) |
| `Schema::app_user_fields(&self) -> &BTreeSet<String>`, `Schema::set_app_user_fields(&mut self, fields: BTreeSet<String>)` | `ferrobase-data/src/schema.rs` | Task 1 |
| `ferrobase_data::APP_PACKAGE: &str = "app"`, `PackageName::app()`, `PackageName::is_app(&self) -> bool` | `names.rs` | Task 1 |
| `core_package::compiled_schema_with_users(manager_roles: &[String], extension: Option<&str>) -> Result<(String, BTreeSet<String>), SchemaError>`; `core_package::schema_with_users(manager_roles: &[String], extension: Option<&str>) -> Result<Schema, SchemaError>` | `crates/ferrobase/src/core_package.rs` | Task 1 |
| `app_users::app_migrations(app_dir: &Path) -> anyhow::Result<PackageMigrations>` (package `app`, dir `<app>/migrations`) | `crates/ferrobase/src/app_users.rs` | Task 1 |
| `ferrobase_migrate::generate_app_users(current: &Shape, schema: &Schema, decisions: &Decisions) -> Result<Option<Migration>, GenerateError>`; `GenerateError::AppUsersChange { field: String, reason: String }` | `generate.rs` | Task 1 (drop: Task 4) |
| `RunError::AppFileRefused { file: String, reason: String }` (`app_file_refused`), `RunError::AppColumnsLost { file: String, columns: Vec<String> }` (`app_columns_lost`) | `run.rs` | Task 3 |
| `interface AppUsers {}` | `client/src/server.d.ts` | Task 5 |

---

### Task 1: An extra read-only field from `users.ts` to a client read (tracer)

**Files:**
- Modify: `client/src/schema.ts`, `crates/ferrobase-build/src/schema_bundle.rs`, `crates/ferrobase-build/src/lib.rs`, `crates/ferrobase-data/src/{names,schema,lib}.rs`, `crates/ferrobase-migrate/src/{run,generate,lib}.rs`, `crates/ferrobase/src/{schema,core_package,backend,migrate,lib}.rs`.
- Create: `crates/ferrobase-data/src/users_fields.rs`, `crates/ferrobase/src/app_users.rs`.
- Test: `crates/ferrobase/tests/migrate.rs`, `crates/ferrobase-data/src/users_fields.rs` (unit), `crates/ferrobase-data/src/names.rs` (unit), `client/tests/schema.test.ts`.

**Interfaces:**
- Produces: all names of the table marked Task 1. In this task the merge appends the fields and checks them (ruling 3); it does not yet add the update rule or the write defaults (Task 2). `users` keeps no update rule, so no client can write yet.

- [ ] **Step 1: Write the failing tests**
  - `crates/ferrobase/tests/migrate.rs`, new section `// ---- users.ts ----`, helper `fn write_users_ts(app: &Path, body: &str)` that writes `<app>/users.ts` as `import { and, extendUsers, text, userOrManager } from '@ferrobase/client/schema'\n` + body. Test `an_extra_users_field_from_users_ts_to_a_client_read` (`#[tokio::test]`): `example_copy()`; body `export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })`. `migrate("generate", app, &["--package", "app", "--name", "nickname"])` exits 0 with stdout `migrations/0001_nickname.sql\n`; the file text contains `ALTER TABLE "users" ADD COLUMN "nickname" TEXT;` in the up part and `ALTER TABLE "users" DROP COLUMN "nickname";` in the down part. `start_app`, set the value as test setup (`UPDATE users SET nickname = 'Al' WHERE id = ?1` with `test_id("alice")` on a `ferrobase_data::connection::open` of `<data>/db/data.sqlite` after the user exists via `token_for`, server stopped, then started again — comment why: no client write exists before Task 2); `connect_as(port, data, "bob")`, `sub` on `users`: the row of alice has `nickname == "Al"`. `migrate status --json` lists package `app` with `0001_nickname.sql` applied. The ledger order of applied rows on a fresh data directory: every `ferrobase` row before the `app` row, the `app` row before every package row (read `_migrations` ordered by `rowid`).
  - `migrate.rs` `generate_and_serve_refuse_users_ts_problems`: for each body (a) a field with no `fieldRules` entry, (b) `read: undefined`, (c) a field named `email`, (d) `required: true` with no default, (e) a `relation('users')` field: `migrate("check", …)` exits 1 and stderr contains `users.ts` and the field name; for (c) also `exit_output(serve_command(...))` exits 1 with the same words, and no `db/data.sqlite` exists after.
  - `users_fields.rs` unit tests: `an_extension_appends_its_fields_after_the_builtin_ones` (field order of `users` in the merged JSON is the built-in order then `nickname`, `level`; `MergedUsers.fields == {"nickname","level"}`); `each_refusal_names_users_ts_and_the_field` (table of inputs: no read rule, built-in name `role`, name `id`, `relation`, `unique` index, `search`, a rule not null, a second collection `notes`, no field, `formatVersion` 5, required without default → each `Err(SchemaError::Invalid { collection, field, message })` with `collection == "users"` and the expected field; the message contains `users.ts`).
  - `names.rs` unit test `the_app_owner_is_reserved_and_is_no_builtin`: `PackageName::app().as_str() == "app"`, `is_app()`, `!is_builtin()`; `PackageName::parse("app") == Err(NameError::ReservedPackage("app".into()))`; `!PackageName::builtin().is_app()`.
  - `client/tests/schema.test.ts` `describe('extendUsers')`: the result has `compiled.collections.users.fields.nickname` and nothing else in `collections`; `isUsersExtension(result)` true, `isUsersExtension(defineSchema({}))` false, `isSchema(result)` false; `result.users.name === 'users'` and its compiled fields hold the built-in fields and `nickname`; each refusal of ruling 3 throws an `Error` whose message names the field.

- [ ] **Step 2: Run; red on assertions.** `$ENV cargo test -p ferrobase --test integration -- migrate::an_extra_users_field migrate::generate_and_serve_refuse_users_ts`; `$ENV cargo test -p ferrobase-data --lib users_fields:: names::`; after both release builds, `sh -c 'cd client && pnpm exec vitest run tests/schema.test.ts'`.

- [ ] **Step 3: Implement**
  - Client: `extendUsers<F extends FieldMap, R>(options: { fields: F; fieldRules: FieldRulesMap<F> & R }): UsersExtension<…>` per ruling 1 and 3; compile the extra fields with the same code path as `collection()` (rules resolve with `ferrobaseTables` names); brand with a module-level `WeakSet` as `madeSchemas`. Export `userOrManager` (no body change).
  - Build: `entry_code(file, name, check, what)`; `build_users_bundle_with_files(app)` calls `build_file(&app, "app", &app, &app.join(USERS_FILE), &app.join("schema.ts"))` with the check `isUsersExtension` and the message `users.ts: the default export must be the result of extendUsers(...) from @ferrobase/client/schema`.
  - Data: `merge_user_fields` on `serde_json::Value` (the workspace has `preserve_order`); validate by building `Schema::from_compiled(&PackageName::builtin(), extension)` first (field parse), then the checks of ruling 3; append to `collections.users.fields`. `names.rs` per ruling 5.
  - Migrate: `ordered` per ruling 6; owner sets per ruling 5; in `first_violation`, for `package.is_app()`, a changed row whose table is `users` and whose name is `users` is no violation (the strict rules come in Task 3); `Names::table`/`path` treat `is_app()` as `is_builtin()`. `generate_app_users` per ruling 8 for added fields only; any other difference gives `AppUsersChange`.
  - Binary: `compiled_schemas_with_files` evaluates `<app>/users.ts` when it is a file (ruling 12), calls `compiled_schema_with_users`, and sets `schema.set_app_user_fields`. `app_users::app_migrations` returns `PackageMigrations::from_dir(PackageName::app(), &app.join("migrations"))`. `backend::migrations_of`, and in `migrate.rs` `Current::build`/`apply`, `generate`, `status` put the app set right after the built-in set. `generate` takes `--package app` before `refuse_rust`/`find_package`: part = the `users` table of the current shape, wanted = the `users` table of `wanted_shape(&schema)`; it writes `<app>/migrations/NNNN_<name>.sql` and prints `migrations/NNNN_<name>.sql`; `verify` compares the same two parts.

- [ ] **Step 4: Run the tests of Step 2; green.** Then `$ENV cargo test -p ferrobase --test integration -- migrate::generate_on_the_unchanged_example core::` (guards: no `users.ts` → no change). `$ENV cargo fmt --all --check`; `$ENV cargo clippy -p ferrobase-data -p ferrobase-migrate -p ferrobase-build -p ferrobase --all-targets -- -D warnings`; `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat: extra fields of users from users.ts, with the migration owner app`.

### Task 2: Write rules of `users` with an extension **[Security]**

**Files:**
- Modify: `crates/ferrobase-data/src/users_fields.rs`, `crates/ferrobase/src/schema.rs` (marker refusal in package schemas).
- Create: `crates/ferrobase/tests/user_fields.rs` (and `mod user_fields;` in `crates/ferrobase/tests/main.rs`).
- Test: that file, `users_fields.rs` (unit), `crates/ferrobase/tests/migrate.rs`.

**Interfaces:**
- Consumes: `merge_user_fields`, `core_package::schema_with_users`.
- Produces: the update rule and write defaults of ruling 4 in `MergedUsers.compiled`.

- [ ] **Step 1: Write the failing tests**
  - `user_fields.rs` helper `fn database(dir: &Path) -> Database`: `schema_with_users(&roles(["owner","admin"]), Some(EXTENSION))` where `EXTENSION` is the compiled JSON of: `nickname` text, write `eq(row.id, user.id)`; `avatar_color` text, write `eq(row.id, user.id)`; `avatar` text (a file field comes in Task 6), write `userOrManager`; `metadata` json, read `userOrManager`, no write; each of the others read `ne(user.role, 'guest')`. Run the built-in migrations, then the test's own `ALTER TABLE users ADD COLUMN …` (comment: it stands for the app file of Task 1), then insert `alice` and `bob` (member), `gil` (guest), `olga` (owner, a manager), `sam` (member, superuser) as `core.rs:190-206` does.
  - `a_member_writes_the_own_extra_fields`: alice sets `nickname` and `avatar_color` on her row: ok; the stored values changed.
  - `a_write_with_a_builtin_field_is_refused_whole`: for each built-in field (`name`, `role`, `email`, `username`, `email_verified`, `disabled`, `superuser`), alice sends `{nickname: "x", <field>: <a new value>}` on her row: `Err(WriteError::FieldDenied { field, .. })` with that field; olga on alice's row: the same; `nickname` of alice is unchanged.
  - `a_field_with_no_write_rule_is_refused_for_each_client`: `metadata` by alice (own row), olga, sam (own row and another): `FieldDenied` for `metadata`.
  - `a_manager_writes_avatar_of_another_user_and_not_avatar_color`: olga sets `avatar` of bob: ok; olga sets `avatar_color` of bob: `FieldDenied`; an admin (`adam`, role `admin`) sets `avatar` of olga (an owner, a higher role): ok (owner answer 7).
  - `a_member_cannot_write_a_field_of_another_user`: alice sets `nickname` and `avatar` of bob: `Err(WriteError::RuleDenied { op: "update", .. })`.
  - `no_client_inserts_or_deletes_a_user`: insert and delete by alice, olga and sam: `RuleDenied`.
  - `a_guest_and_a_member_do_not_read_private_extra_fields`: with `visible_fields` as `core.rs:213-224`: gil sees no extra field of any row and `metadata` of none; alice sees `metadata` of her row only; olga sees `metadata` of each row; a filter `metadata IS NULL` by alice matches bob, gil, olga, sam (hidden is null).
  - `an_app_with_no_extension_has_the_builtin_text`: `compiled_schema_with_users(&r, None).0 == compiled_schema(&r)` byte for byte, and `schema_with_users(&r, None)` has no update rule on `users`.
  - `users_fields.rs` unit `the_merge_adds_the_update_rule_and_the_nobody_writes`: the merged `users.rules.update` equals the JSON of ruling 4; each built-in field and `metadata` have `write == {"_or": []}`; `nickname` keeps its own write.
  - `migrate.rs` `a_client_writes_its_nickname_and_not_its_role` (`#[tokio::test]`, end to end): `users.ts` with `nickname` (read `and()`, write `eq(row.id, user.id)`); generate; `start_app_with(…, &["--set", "auth.roles=admin,member,guest", "--set", "auth.managerRoles=admin"])`; alice writes `{"op":"update","collection":"users","id":<alice>,"set":{"nickname":"Al"}}`: `ok == true`; bob's subscription to `users` gets a change with `nickname == "Al"`; alice's write of `{"role":"admin"}` gives `ok == false` and code `rule_denied`.
  - `migrate.rs` `a_package_schema_with_the_manager_marker_is_refused`: the notes `schema.ts` of a copy gets a rule `inList(user.role, ['$managerRoles'])`: `migrate check` exits 1, stderr contains `only for users.ts`.

- [ ] **Step 2: Run; red on assertions.** `$ENV cargo test -p ferrobase --test integration -- user_fields:: migrate::a_client_writes_its_nickname migrate::a_package_schema_with_the_manager_marker`; `$ENV cargo test -p ferrobase-data --lib users_fields::`.

- [ ] **Step 3: Implement** ruling 4 in `merge_user_fields` (the update rule text is a `const` with the marker), and ruling 13 in `compiled_schemas_with_files` (use `core_package`'s marker search on each package text; message `the schema <file> has the marker "$managerRoles", which is only for users.ts`).

- [ ] **Step 4: Run the tests of Step 2; green.** Also `$ENV cargo test -p ferrobase --test integration -- core::users_not_writable core::users_field_rules` (no extension: unchanged). fmt; `$ENV cargo clippy -p ferrobase-data -p ferrobase --all-targets -- -D warnings`.

- [ ] **Step 5: Commit** `feat(data): write rules of the extra fields of users`.

### Task 3: Runner guards for app files and built-in files **[Security]**

**Files:**
- Create: `crates/ferrobase-migrate/src/app_users.rs`, `crates/ferrobase-migrate/tests/app_users.rs` (and `mod app_users;` in `crates/ferrobase-migrate/tests/main.rs`).
- Modify: `crates/ferrobase-migrate/src/{run,file_steps,lib}.rs`.
- Test: the new file; `crates/ferrobase/tests/core.rs`.

**Interfaces:**
- Consumes: `PackageName::app()`.
- Produces: `RunError::AppFileRefused`, `RunError::AppColumnsLost`; `core_tables` also gives the built-in columns of `users`.

- [ ] **Step 1: Write the failing tests** (`app_users.rs`; local helpers `builtin(files)` with package `PackageName::builtin()` and a file `0001_users.sql` that makes `users` with `id`, `_version`, `name`; `app(files)` with package `PackageName::app()`; `package(name, files)`; a 0700 file database from `private_tempdir()`):
  - `app_files_run_after_the_builtin_and_before_the_packages`: `up` with the sets given out of order, `[package("notes", [0001 CREATE TABLE notes_x (id TEXT PRIMARY KEY) STRICT]), app([0001 ADD COLUMN nickname]), builtin([0001])]`: the `Applied` list is the built-in file, then the app file, then the notes file.
  - `an_app_file_may_only_add_or_drop_its_own_columns`: each up text (`CREATE TABLE app_x (id TEXT)`, `ALTER TABLE "users" ADD COLUMN "name" TEXT`, `ALTER TABLE "users" DROP COLUMN "name"`, `ALTER TABLE "users" RENAME TO "u2"`, `CREATE INDEX "ix" ON "users" ("nickname")`, `UPDATE "users" SET "name" = 'x'`, `DROP TABLE "users"`, `ALTER TABLE "app_passwords" ADD COLUMN "x" TEXT`): `error.code() == "app_file_refused"`, the database bytes are unchanged, and the ledger has no `app` row.
  - `an_app_file_with_a_data_step_is_refused`: a `MigrationFile` with `data` set: `app_file_refused`.
  - `a_package_file_that_adds_a_users_column_is_still_refused`: package `notes` with `ALTER TABLE "users" ADD COLUMN "x" TEXT`: `core_table_changed`.
  - `the_app_down_drops_its_column_and_keeps_the_others`: up app `[0001 ADD nickname / down DROP nickname]`; a test trigger `CREATE TRIGGER t AFTER UPDATE OF name ON users BEGIN SELECT 1; END` stands for an auth trigger; `down_in(&mut conn, &app, None, None, &builtin)`: `users` has no `nickname`, still has `name`, the trigger exists, no `app` ledger row.
  - `a_builtin_file_that_loses_an_app_column_is_refused`: first `up` with `builtin([0001])` and `app([ADD nickname])`; then `up` with `builtin([0001, 0002 that rebuilds users with id, _version, name])`: `app_columns_lost`, the message names `nickname` and `0002`, `users` still has `nickname`, no ledger row for `0002`.
  - `an_app_free_step_of_users_is_accepted`: app down section with `-- This step frees the files of: users.avatar` after `DROP COLUMN "avatar"` where `avatar` was `TEXT CHECK (length("avatar") = 26)`: the down runs.
  - `app_ledger_rows_with_no_file_are_refused`: up `app([0001])`, then up with `app([])`: `error.code()` is the code of `AppliedMissing`.
  - `crates/ferrobase/tests/core.rs` `no_builtin_up_part_rebuilds_or_drops_users` (replaces the single-file check at :332-344, keeps its intent): for each file of `core_package::MIGRATIONS`, the up section (`parse(text).up`) has no statement that drops `users`, renames a table to `users`, or makes `_new_users`; the test lists the files that touch `users` and compares the set with `{"0001_users.sql", "0002_role.sql", "0003_seq.sql", "0004_users_auth.sql"}`.

- [ ] **Step 2: Run; red on assertions.** `$ENV cargo test -p ferrobase-migrate --test integration -- app_users::`; `$ENV cargo test -p ferrobase --test integration -- core::no_builtin_up_part`.

- [ ] **Step 3: Implement** ruling 7 (`app_users.rs`: `pub(crate) fn check_app_section(file: &str, statements: &[String], builtin_columns: &BTreeSet<String>) -> Result<(), RunError>` with `crate::lex` tokens; called in `up_inner`, `down_inner` and `plan_operation` for each app `Work` before `run_files`; the data-step refusal in the same places), the snapshot rule for the app in `first_violation`, ruling 9 in `run_items` (columns of `users` with `PRAGMA table_info("users")`, a constant text), and `file_steps.rs:117`: a collection with no package is accepted for `package.is_builtin()`, and for `package.is_app()` when its short name is `users`. Add both errors with their codes beside :725 and their messages (`the migration migrations/<file> of the app: <reason>; an app file may only add or drop its own columns of users`; `the built-in migration <file> removes the app columns <list> of users; this ferrobase binary cannot run on this data directory`).

- [ ] **Step 4: Run the tests of Step 2; green.** Also `$ENV cargo test -p ferrobase-migrate --test integration -- order:: run:: operation:: ledger_down::` (no change for package rows). fmt; `$ENV cargo clippy -p ferrobase-migrate -p ferrobase --all-targets -- -D warnings`.

- [ ] **Step 5: Commit** `feat(migrate): an app file only adds or drops its own users columns; a built-in file keeps them`.

### Task 4: The commands and the start with app files

**Files:**
- Modify: `crates/ferrobase-migrate/src/{run,generate}.rs` (`package_of`, drop in `generate_app_users`), `crates/ferrobase/src/{migrate,backend}.rs`.
- Test: `crates/ferrobase/tests/migrate.rs`, `crates/ferrobase/tests/user_fields.rs`.

**Interfaces:**
- Consumes: Tasks 1-3.
- Produces: `migrate check|status|down --package app`; messages of ruling 16; drop support of ruling 8.

- [ ] **Step 1: Write the failing tests** (in `migrate.rs`, except the two that name another file):
  - `check_names_the_app_command_for_a_new_users_field`: `users.ts` with `nickname`, no file: `migrate check` exits 1, stderr has `the table users has no column nickname` and `--package app`; after `generate --package app`, `check` exits 0.
  - `serve_names_the_app_command_when_users_ts_has_a_field_with_no_file`: a data directory made before `users.ts`, then `users.ts` added: `serve` exits 1, stderr has `--package app` and does not have `the core tables do not match`.
  - `a_removed_users_field_needs_allow_drop`: generate `nickname`, then remove it from `users.ts` (keep one other field): `generate --package app --name drop` exits 3 and names `--allow-drop users.nickname`; with the flag it writes `ALTER TABLE "users" DROP COLUMN "nickname";` up and `ADD COLUMN` down. A type change (`text()` → `int()`) exits 1 with `drop the field and add a new one`.
  - `down_of_an_app_field_keeps_the_auth_triggers`: serve once (auth triggers exist), stop; `migrate down --package app --to none` exits 0, stdout `reversed app/0001_nickname.sql`; the trigger names of `ferrobase_auth::schema::PRIVATE_OBJECTS` on `users` are all in `sqlite_schema`; `status --json` shows the file pending.
  - `status_lists_app_only_when_it_has_files_or_rows`: on the unchanged example, `status --json` has no entry `app` and `order` is as before; with one app file, `app` is listed second.
  - `an_app_with_no_users_ts_keeps_its_schema_version`: the `schemaVersion` of `ready` of a server of the unchanged example copy equals the value of a second copy that has an empty `migrations/` directory and no `users.ts`, and `_migrations` has no `app` row.
  - `a_restore_with_app_rows_and_no_app_files_is_refused`: serve a copy with `users.ts` and its file; remove `users.ts` and `migrations/`; `serve` exits 1 with the `AppliedMissing` text naming `app` and `0001_nickname.sql`; the bytes of `db/data.sqlite` are unchanged.
  - `operation_start.rs` `an_app_file_and_a_new_package_in_one_start` (its `Fixture`, `add_package`): the first start, then `users.ts` + its file and one new package in the same next start: it starts; the ledger has the app row and the package rows; `users` has `nickname`.
  - `user_fields.rs` `setup_invite_and_create_user_make_users_with_extra_fields`: an app copy with `nickname` text and `level` `int({ default: 1 })`, generated and started with `auth.managerRoles=admin`: `auth create-user` while the server runs gives a row with `level == 1`; stop; direct `auth create-user` (no server) gives the same; `auth create-user --invite` (the pattern of `cli_create_user_invite`, `crates/ferrobase/tests/auth_cli.rs:350`) gives the same; on a fresh data directory, the first-owner setup through `POST /api/auth/setup` (the pattern at `auth_cli.rs:443-445`) gives the same.

- [ ] **Step 2: Run; red on assertions.** `$ENV cargo test -p ferrobase --test integration -- migrate::check_names_the_app migrate::serve_names_the_app migrate::a_removed_users_field migrate::down_of_an_app_field migrate::status_lists_app migrate::an_app_with_no_users_ts migrate::a_restore_with_app_rows operation_start::an_app_file_and_a_new_package user_fields::setup_invite`.

- [ ] **Step 3: Implement** ruling 16 (`package_of` takes the difference; for table `users` and a column that is no built-in field → `PackageName::app()`), `ShapeMismatch::packages` order built-in, app, packages; `mismatch_message`/`schema_pending` print the app command; `check` adds the app part (text `error: the migrations of the app do not match users.ts:` and `run: ferrobase migrate generate --app <app> --package app --name <name>`); `status` per ruling 10; `down --package app` (no `refuse_while_required` loop for it, no data steps); drop in `generate_app_users` per ruling 8.

- [ ] **Step 4: Run the tests of Step 2; green.** Also `$ENV cargo test -p ferrobase --test integration -- migrate::status_shows_the_order migrate::a_new_field_from_the_schema`. fmt; `$ENV cargo clippy -p ferrobase-migrate -p ferrobase --all-targets -- -D warnings`.

- [ ] **Step 5: Commit** `feat(migrate): check, status and down of the app migrations`.

### Task 5: Types of the extra fields

**Files:**
- Modify: `client/src/schema.ts` (types only), `client/src/server.d.ts:20-42`, `crates/ferrobase/src/types_command.rs` (`generated_for` :288-349).
- Modify: `client/tests/fixtures/server/` (add `users.ts`; the generated `packages/notes/server/ferrobase-env.d.ts` and `ferrobase-fields.ts` again with `FERROBASE_BLESS=1`), `client/tests/server-types.test.ts` (the `shared` list gets `users.ts`; new checked file `bad-user-field.ts`).
- Test: `client/tests/schema-types.test.ts`, `client/tests/server-types.test.ts`, `crates/ferrobase/src/types_command.rs` (unit), `crates/ferrobase/tests/types_command.rs`.

**Interfaces:**
- Consumes: `Schema::app_user_fields()`, `UsersExtension`.
- Produces: `interface AppUsers`; generated `import type appUsers …` (ruling 15).

- [ ] **Step 1: Write the failing tests**
  - `types_command.rs` unit `an_app_with_users_ts_gets_its_users_fields_and_handle`: an `App` whose builtin text is `compiled_schema_with_users(&[], Some(<nickname text, metadata json>))` and whose schema has `app_user_fields == {"nickname","metadata"}`: `fields` contains `users: fieldRefs('users', ['id', 'name', 'role', 'email', 'username', 'email_verified', 'disabled', 'superuser', 'nickname'])` (no `metadata`: json); `env` contains `import type appUsers from '../../../users'` and `interface AppUsers { users: (typeof appUsers)['users'] }`. The existing test at :683-704 (no extension) keeps its text and has no `AppUsers`.
  - `schema-types.test.ts`: `InferRow<typeof ext.users>` has `nickname: string | null` and `role` (built-in, readable by a rule: optional as today); a field with a read rule is optional in the row type.
  - `server-types.test.ts`: `good.ts` reads `rec.nickname` of a `Rec<'users'>`; `bad-user-field.ts` reads `rec.nicknam` with `// error here`.

- [ ] **Step 2: Run; red.** `$ENV cargo test -p ferrobase --lib types_command::`; release builds; `sh -c 'cd client && pnpm exec vitest run tests/schema-types.test.ts tests/server-types.test.ts'`.

- [ ] **Step 3: Implement** ruling 15. The path from a package's `server` directory to `<app>/users` uses `relative_path` (:247) with the absolute app directory; `../../../users` for a package in `packages/`.

- [ ] **Step 4: Run Step 2 again; green.** Also `$ENV cargo test -p ferrobase --test integration -- types_command::` (bless the client fixture files there first), `pnpm exec tsc --noEmit -p client`. fmt; `$ENV cargo clippy -p ferrobase --all-targets -- -D warnings`.

- [ ] **Step 5: Commit** `feat(types): the extra fields of users in the generated types`.

### Task 6: A file field on `users` **[Security]**

**Files:**
- Modify: only what the tests show to be missing (expected: none beyond Task 3's `file_steps.rs` change).
- Test: `crates/ferrobase/tests/user_fields.rs`.

**Interfaces:**
- Consumes: Tasks 1-4.

- [ ] **Step 1: Write the failing test** `an_avatar_file_on_users_is_uploaded_read_replaced_and_freed` (`#[tokio::test]`): `users.ts` with `avatar: file({ types: ['image/png'], maxBytes: 65536 })`, read `() => and()`, write `userOrManager`; generate; start with `auth.roles=admin,member,guest` and `auth.managerRoles=admin`. Alice uploads a PNG with `POST /api/files` (bearer token from `token_for`; the request form of `crates/ferrobase/tests/files_serve.rs`), writes `users.avatar` of her row: ok; bob reads alice's row and gets the file with `GET /api/files/<id>`: 200 and the same bytes; alice writes a second file to `avatar`: the first file's `_file_refs` row is gone (it is free; read `_files`/`_file_refs` on a read-only connection); a text file upload written to `avatar` is refused (`invalid_row`, type). `migrate down --package app --to none` after a stop frees the second file (no `_file_refs` row with collection `users` and field `avatar`).

- [ ] **Step 2: Run; red or green.** `$ENV cargo test -p ferrobase --test integration -- user_fields::an_avatar_file`. If it passes at once, it is a guard: say so in the report.

- [ ] **Step 3: Fix** each failure at its root (expected place: a file path that assumes a package collection).

- [ ] **Step 4: Run; green.** fmt; clippy on the changed crates.

- [ ] **Step 5: Commit** `test: a file field on users from users.ts`.

### Task 7: Documents

**Files:**
- Modify: `docs/specs/2026-12-14-packages-4-design.md` 11.1 (:324-344), `docs/specs/2026-12-10-auth-1c-design.md` 5.1 (:70-91) and 5.5 (:148-165), `README.md` (new section "Extra fields of users", beside the text on the `users` collection), `client/README.md` (`extendUsers`, `userOrManager`, the typed handle).

- [ ] **Step 1:** 11.1: the tree gets `users.ts` and `migrations/` at the app root, with one line each; a list item: "`users.ts` declares the extra fields of `users`; `ferrobase migrate generate --package app` writes their migrations into `migrations/`; the ledger owner is `app`; built-in files run first, then the app files, then the packages."
- [ ] **Step 2:** auth-1c 5.1: after the table, "An app can add fields (`users.ts`)": rulings 3, 4 and owner answers 2, 7, 9 in plain sentences; the row rule bullet says that no client writes `users` unless the app declares extra fields, and then only those fields under their write rules. 5.5: an app file changes `users` only by `ADD COLUMN`/`DROP COLUMN` of its own columns; a built-in file must keep them (ruling 9).
- [ ] **Step 3:** README and client README: how to declare, generate, read and write an extra field; "a field with no write rule: no client can write it" (the opposite of a normal collection); "each extra field needs a read rule"; a field with no read rule for others is readable by each signed-in user, guests too, when its rule says `and()`; the manager default (`auth.managerRoles` is empty by default); the refused types; `exists` cannot read extra fields. Use ASD-STE100.
- [ ] **Step 4:** `git diff --check`.
- [ ] **Step 5: Commit** `docs: extra fields of users`.

### Task 8: Whole-branch review, PR, CI, merge

- [ ] Final whole-branch review (opus) against this plan, the security checklist, the owner answers and the brief's "Wanted behavior" 1-8.
- [ ] Push; open the PR (short description); `gh pr checks` until green; fix any red check at its root; merge with a merge commit. On a conflict: merge `origin/main` into the branch (ruling 19), push, green, merge.

## Self-review

- Brief "Wanted behavior" 1 → Tasks 1, 2 (declaration, rules); 2 → Tasks 1, 4 (generate, order, `migrations/`); 3 → Task 1 (`app` owner, reserved); 4 → Tasks 1, 5 (normal `users` collection, types); 5 → Task 2; 6 → ruling 3 and Task 4 (setup, invite, `create-user`); 7 → Task 2 `an_app_with_no_extension_has_the_builtin_text`, Task 4 `an_app_with_no_users_ts_keeps_its_schema_version`, `status_lists_app_only…`; 8 → Task 1 (collision refusals), Task 3 (`app_columns_lost`, static test).
- Brief "Next tests": own nickname vs `role`/`username`/`email_verified`/`name` → Task 2; no write rule incl. superuser → Task 2; manager `avatar` vs `avatar_color`, member refused → Task 2; no read rule refused, member no `metadata` → Tasks 1, 2; setup/invite/`create-user` → Task 4; field `email` refused by generate and start → Task 1; package file on `users` → Task 3; file field upload/read/replace/free → Task 6; same schema version → Task 4.
- Owner answers 1-9 → rulings 1-4, 7-9 and Tasks 1-3; answer 5 (only `users`) → ruling 1 (one collection); answer 6 → out of scope; answer 8 → no shim anywhere.
- Names: `merge_user_fields`, `MergedUsers`, `compiled_schema_with_users`, `schema_with_users`, `generate_app_users`, `AppFileRefused`, `AppColumnsLost`, `AppUsers` are used with the same names and types in each task.

## SDD ledger

(Filled by the controller: commits, review results, rulings.)
