# Free the Package Name `core` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package can have the name `core`. The built-in schema of Ferrobase (`users`, `user_groups`, `group_members`, `app_passwords`) gets the name `ferrobase` in the ledger, in compiled addresses, in the schema version, in output and in errors. The client exports `core` and `coreSchema` become `ferrobaseTables` and `ferrobaseSchema`.

**Architecture:** One constant in `crates/ferrobase-data/src/names.rs` holds the built-in name. `PackageName::core()` / `is_core()` become `PackageName::builtin()` / `is_builtin()`, so that no reader confuses them with a package `core`. `core` leaves the reserved list; `ferrobase` stays in it, so no package takes the built-in name. The address prefix `core/` of a built-in collection in a compiled schema becomes `ferrobase/` (Rust reader and client writer). The migration runner refuses a ledger of an older Ferrobase (rows, but none of `ferrobase`) before it writes anything.

**Tech Stack:** Rust (edition 2024), rusqlite, TypeScript (`client/`, vitest).

**Spec:** Research brief `/Users/nas/code/ferrobase-control/prep/free-core-name.md` (base 9d72e487) with the owner answers of 2026-12-21; `docs/specs/2026-12-14-packages-4-design.md` sections 6.1 and 7.1 (changed by Task 1 and Task 2). This plan cites `origin/main` at `2fbeadc8` (after #73, #74, #76). Line numbers are of that commit.

## Owner answers (binding, 2026-12-21)

1. The built-in schema is named `ferrobase`, so a package can be named `core`.
2. A fresh data directory for each install. No start step migrates an old one. The start refuses an old ledger with a clear error.
3. Rename the client exports `core` and `coreSchema`.
4. No backward compatibility: nothing is live.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: Rust names `PackageName::builtin()`, `PackageName::is_builtin()`, `pub const BUILTIN_PACKAGE: &str = "ferrobase"` (in `names.rs`, re-exported from `ferrobase_data` beside `PackageName`) — the brief asks for a name that says "built-in" — a rename later.
2. Ruling: client names `ferrobaseTables` (was `core`), `ferrobaseSchema` (was `coreSchema`), type `FerrobaseHandles` (was `CoreHandles` in `server.d.ts`) — brief recommendation, owner answer 3 — a rename later in apps.
3. Ruling: internal identifiers that do not name the package keep their names: the module `core_package.rs`, the directory `crates/ferrobase/core/`, `RunError::CoreTableChanged` and its code `core_table_changed`, `FOLLOWED_CORE`, the CLI flag `schema print --core`, comments that say "the core". Message texts that print the package name print `ferrobase` because they print `PackageName::builtin()` — owner: "keep the change to the schema name and the client exports"; fewer conflicts with running lanes — a second, cosmetic rename later.
4. Ruling: old-ledger rule: when the run includes the built-in package (`packages` has an item with `is_builtin()`), and the ledger has at least one row, and no row has package `ferrobase`, the runner returns `RunError::LedgerOldBuiltinName` (code `ledger_old_builtin_name`) before any write. The library tests that run `up` with no built-in package are not affected — the built-in migrations always run first in the same transaction, so a ledger made by this version always has `ferrobase` rows; the check cannot use the value `core` because `core` is now a valid package — a hand-made ledger with package rows and no built-in rows is refused (only tests make one).
5. Ruling: the old-ledger check is in `ferrobase-migrate` at each public entry that reads the ledger and gets the package set: `up_with` (run.rs:1398), `down_in` (:1502), `run_operation` (:1627), `status` (:1910). The binary needs no own check — one place, fail closed — none.
6. Ruling: the seed writer stream is `BUILTIN_PACKAGE` (`seed.rs:34`), and a JS call with no package uses the same stream (`ferrobase-js/src/runtime.rs:1145`, ruling 3 of plan 4d) — the stream must not be a name a package can have — the seed ids of each fixture change once.
7. Ruling: `packages-4` design 6.1 (reserved list) and 7.1, `README.md` and `client/README.md` change with the code; older specs and plans keep their text (history) — none.
8. Ruling: if mail-2 (or another lane) merges a compiled schema with `core/<x>` before this PR merges, this branch merges `origin/main` and re-blesses that file in the merge commit; if this PR merges first, the controller tells the caller so that mail-2 re-blesses its file — the fbtest test (`crates/ferrobase-pkg-fbtest/tests/schema.rs`) pattern catches a stale file — one more bless.

## Owner questions

None. Every decision above is reversible and inside the owner answers.

## Global Constraints

- TDD: red on an assertion first, then green. No sleeps or time bounds except HANG_GUARD. No fixed ports. No real network. Tempdirs 0700.
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable. No new process-wide state. `unsafe` is forbidden.
- Tests that list keys or files compare sets, not fixed counts.
- Built-in table names do not change: `users`, `user_groups`, `group_members`, `app_passwords` (no prefix).
- `ferrobase` stays in `RESERVED_PACKAGE_NAMES`; `core` leaves it. The list stays sorted (binary search).
- Builds and tests run only on brokkr: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-free-core-name -- env CARGO_BUILD_JOBS=16 <cmd>`. Locally (on brokkr) run only the task's own new or changed tests, `cargo fmt --all --check`, and one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. Client: `sh -c 'cd client && pnpm vitest run <files>'` and `pnpm exec tsc --noEmit -p client`. CI runs the rest.
- Every command runs in the foreground; split commands over 10 minutes.
- Edit files only with Edit/Write. Stage named paths only. Each commit compiles.
- No mention of Claude or AI in commits or the PR.

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority:** an address `core/<x>` names only a collection of the package `core`. From another package it is refused unless `core` is a required peer (the rule of `References::address`, schema.rs:1006-1020). No reader maps `core/<x>` or a bare `core` to the built-in tables. `ferrobase/<x>` names a built-in collection only, and an unknown `<x>` is refused, as `core/<x>` was. A package named `ferrobase` is still refused.
- **Own collections first:** a package `core` with its own collection `users` gets table `core_users`; its relation target `users` resolves to its own collection (schema.rs:1097-1103 rule unchanged). Its rules, routes `/api/core/`, settings `pkg.core.<key>` and client routes `/core/` are those of any package.
- **Fail-closed defaults:** an old ledger stops every runner entry before any write; the database file is byte-identical after the refusal. The client refuses `package: 'ferrobase'` with `invalid_request`.
- **Durability across restarts:** a database made by this version has `ferrobase` ledger rows; a restart of it passes the old-ledger check. A package `core` keeps its ledger rows across a restart and is never mixed with the built-in rows (`run` set at run.rs:1757-1762 keeps only non-built-in packages).
- **Seed streams:** no package can share the writer stream (`ferrobase` is reserved).
- **Threads, races, limits, descriptors, temp files:** this change adds none. Tests use 0700 tempdirs and free ports.

## Review Focus

1. An existing data directory from before this change: the start must stop with the clear message and change nothing (Task 3, serve test).
2. A package `core` whose schema uses `exists(ferrobaseTables.users, …)` and a relation to its own `things`: the compiled text has `ferrobase/users` and `things`, and the server reads both right (Task 1 schema test + Task 3 serve test).
3. A package `notes` that writes `core/things` with no peer `core`: refused with the peer refusal, not read as built-in (Task 1).
4. `migrate status` and `migrate generate --package core` on an app with a package `core`: no literal `"core"` skips it (migrate.rs:532, :641) (Task 3).
5. Type generation for a package `core` (`types_command.rs:189`, :292, :302): its own collections are listed, and the built-in ones once (Task 3).

## File Map

- `crates/ferrobase-data/src/names.rs` — constant, list, `builtin()`/`is_builtin()`, tests N2 and a new N2b.
- `crates/ferrobase-data/src/schema.rs` — prefix `ferrobase/` (:1007), readers :1101, :1319, :1430, the doc comment at :1001-1002.
- `crates/ferrobase-data/src/database.rs:7838`, `src/database/search_read.rs:434`, `src/seed.rs:33-34`, :285, `src/lib.rs` (re-export).
- `crates/ferrobase-js/src/runtime.rs:1137-1146`, :1241-1243, `src/stack.rs:333`.
- `crates/ferrobase-migrate/src/{run,shape,generate,file_steps}.rs` — readers; `run.rs` the new error (Task 3).
- `crates/ferrobase/src/{core_package,migrate,schema,schema_version,backend,types_command,auth_command,reload,app}.rs` — readers and literals.
- `crates/ferrobase-auth/src/test_support.rs:1132`, `crates/ferrobase-sync/src/test_support.rs:1635`.
- `client/src/{schema,expand,react,server.d}.ts`, `client/README.md`, `README.md`.
- `crates/ferrobase/core/schema.ts`, `crates/ferrobase-pkg-fbtest/schema.ts` and `schema.compiled.json`, `crates/ferrobase/core/schema.compiled.json` (re-bless only if it changes), `example/lib/db.ts`.
- Tests with the literal (find each with `git grep -n -E "'core'|\"core\"|core/(users|user_groups|group_members|app_passwords)|coreSchema|\bcore\.(users|user_groups|group_members|app_passwords)"`): `ferrobase-data/tests/schema.rs` (:336, :848), `ferrobase-migrate/tests/order.rs:417`, `ferrobase/tests/operation_start.rs:796`, :810, `ferrobase/src/schema_version.rs:58-64`, `ferrobase/src/app.rs:952`, `ferrobase/src/types_command.rs:688`, `client/tests/*.test.ts`.
- `docs/specs/2026-12-14-packages-4-design.md` 6.1 and 7.1 (lines ~155-204, :59).

## Names that the tasks share

| Name | Where | Made in |
|---|---|---|
| `ferrobase_data::BUILTIN_PACKAGE: &str = "ferrobase"` | names.rs, re-exported in lib.rs | Task 1 |
| `PackageName::builtin() -> PackageName` | names.rs | Task 1 |
| `PackageName::is_builtin(&self) -> bool` | names.rs | Task 1 |
| address prefix `ferrobase/` | schema.rs, client `defineSchema` | Task 1 |
| `ferrobaseTables`, `ferrobaseSchema`, `FerrobaseHandles` | client | Task 2 |
| `RunError::LedgerOldBuiltinName`, code `ledger_old_builtin_name` | ferrobase-migrate run.rs | Task 3 |

---

### Task 1: The built-in name `ferrobase`; `core` is a package name **[Security]**

**Files:**
- Modify: every Rust file of the File Map except the Task 3 error; `client/src/schema.ts:1203`, :1216 (prefix only); `crates/ferrobase-pkg-fbtest/schema.compiled.json` (bless); `docs/specs/2026-12-14-packages-4-design.md` 6.1, 7.1.
- Test: `crates/ferrobase-data/src/names.rs` (unit), `crates/ferrobase-data/tests/schema.rs`, `crates/ferrobase-data/tests/seed_source.rs`, `crates/ferrobase-migrate/tests/order.rs`, `client/tests/schema.test.ts`.

**Interfaces:**
- Produces: `BUILTIN_PACKAGE`, `PackageName::builtin()`, `PackageName::is_builtin()`; compiled address `ferrobase/<x>`.

- [ ] **Step 1: Write the failing tests**
  - names.rs N2 changes: `RESERVED_PACKAGE_NAMES` contains `"ferrobase"` and `"app"` and does not contain `"core"`; the twin list is `["appx", "filesx", "ferrobasex"]`.
  - New N2b `core_is_a_package_name`: `PackageName::parse("core")` is `Ok` with text `core`; `!parsed.is_builtin()`; `PackageName::builtin().as_str() == "ferrobase"` and `is_builtin()`; `PackageName::parse("ferrobase") == Err(NameError::ReservedPackage("ferrobase"))`; `CollectionName::new(&core, "things")` has `package() == Some(&core)`, `table() == "core_things"`, `to_string() == "core/things"`; `CollectionName::new(&PackageName::builtin(), "users")` has `package() == None` and `table() == "users"`.
  - `ferrobase-data/tests/schema.rs`: the test at :848 uses `exists_on("ferrobase/users", …)` and reads the built-in `users`. New test `a_package_core_reads_its_own_and_the_builtin`: package `core` compiled with collections `things` and `notes`, a rule `exists` on `core/things` and one on `ferrobase/users`: the schema has `core/things` (table `core_things`) and the second rule targets `users`. New test `core_slash_from_another_package_is_a_peer_address`: package `notes` with `exists` on `core/things` and no peers is refused with the peer refusal (same error kind as any non-peer package address); with `core` as required peer it resolves to `core/things`. The list at :336 drops `"core/users"` from the bad addresses and adds `"ferrobase/users"` (bad for `CollectionName::parse`).
  - `seed_source.rs` new test `the_writer_stream_is_the_builtin_name`: two `SeedSource::new(SEED_EPOCH_MS, "e")`: the last 16 characters of `a.writer_id()` equal those of `b.new_id("ferrobase")` and differ from those of `c.new_id("core")` (fresh source each).
  - `ferrobase-migrate/tests/order.rs` new test `a_package_core_and_the_builtin_have_two_ledger_values`: `up` with the built-in migrations (package `PackageName::builtin()`, files of the existing support helper) and a package `core` with one file: `ledger(&conn)` package set is `{"ferrobase", "core"}`; the package `core` file made table `core_things`.
  - `client/tests/schema.test.ts:731`: the compiled `_collection` is `'ferrobase/users'`.

- [ ] **Step 2: Run them; they fail on assertions** (`buri-run … -- cargo test -p ferrobase-data --lib names` etc.; `cd client && pnpm vitest run tests/schema.test.ts`).

- [ ] **Step 3: Implement**
  - names.rs: `pub const BUILTIN_PACKAGE: &str = "ferrobase"` replaces `CORE`; remove `"core"` from the list; rename `core()`/`is_core()`; fix the docs of `parse`, `builtin()`, `CollectionName` ("none for the built-in package"). Re-export the const.
  - Replace each reader of `PackageName::core()` / `is_core()` in every crate (list: `git grep -n -E "PackageName::core\(\)|is_core\(\)|unwrap_or_else\(PackageName::core\)"`). Literals: `migrate.rs:532` and :641 use `BUILTIN_PACKAGE`; `types_command.rs:189` compares with `BUILTIN_PACKAGE`; `seed.rs:34` and `runtime.rs:1145` use `BUILTIN_PACKAGE`; fix the comments at seed.rs:33, :285, runtime.rs:1137, :1241.
  - schema.rs:1007 strips `"ferrobase/"`; the error text at :1319 prints the address form; :1430 prints `builtin()`.
  - `client/src/schema.ts`: the map at :1216 writes `ferrobase/${name}`; the comment at :1203 and the doc at :1255 say `ferrobase/<name>`.
  - Test fixtures with ledger SQL `package = 'core'` (order.rs:417, operation_start.rs:796, :810), `schema_version.rs:58-64`, `app.rs:952`, `types_command.rs:688`: use `ferrobase`.
  - Bless `crates/ferrobase-pkg-fbtest/schema.compiled.json` with `FERROBASE_BLESS=1` (its test); `crates/ferrobase/core/schema.compiled.json` is re-made only if `tests/core.rs` says it differs.
  - packages-4 design: 6.1 list without `core`, with a line "the built-in schema has the name `ferrobase`; its collections have no package part in their address and table"; 7.1 and :59 say "the built-in collections".

- [ ] **Step 4: Run the new and changed tests; green.** Then `cargo fmt --all --check`; `cargo clippy -p ferrobase-data -p ferrobase-migrate -p ferrobase-js -p ferrobase --all-targets -- -D warnings`; `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(data): the built-in schema is ferrobase; core is a package name`.

### Task 2: Client exports `ferrobaseTables` and `ferrobaseSchema`

**Files:**
- Modify: `client/src/schema.ts:1254-1379`, `client/src/expand.ts:5`, :29, `client/src/react.ts:34-37`, `client/src/server.d.ts:20`, :28, :33, :41-42, `crates/ferrobase/core/schema.ts`, `crates/ferrobase-pkg-fbtest/schema.ts`, `example/lib/db.ts:5`, :66, `client/README.md:163-165`, `README.md:2071`, :2253, :2355-2359, `docs/specs/2026-12-14-packages-4-design.md` (the client lines).
- Test: `client/tests/react.test.ts:81-82`, and each client test that imports `core`/`coreSchema` (aggregate, collection, expand, expand-types, filter, keys, schema, schema-types).

**Interfaces:**
- Consumes: Task 1 prefix `ferrobase/`.
- Produces: `export const ferrobaseTables`, `export const ferrobaseSchema: Schema<typeof ferrobaseTables>`, `type FerrobaseHandles`.

- [ ] **Step 1: Write the failing tests:** react.test.ts: `package: 'ferrobase'` throws `FerrobaseError` with `/ferrobase/`; `value.collection({ package: 'core', collection: <a handle of a package core schema> })` does not throw and gives address `core/<name>`. schema.test.ts: `import { ferrobaseSchema, ferrobaseTables }`, and a test that the module has no export named `core` or `coreSchema` (`expect(Object.keys(await import('../src/schema.ts'))).not.toContain('core')`, same for `coreSchema`). keys.test.ts :236, :667 use `'ferrobase/users'` only if that text is an address the server can send; else leave (the implementer checks `expand.ts` `packageOf`; the wire address of a built-in collection is `users`).
- [ ] **Step 2: Run; red on assertions.**
- [ ] **Step 3: Rename** the exports and type; react.ts refuses `options.package === BUILTIN` (`'ferrobase'`) with text `ferrobase is no package name: give no package for a built-in collection`; update every importer and the docs listed.
- [ ] **Step 4: Run** the changed client tests, `pnpm exec tsc --noEmit -p client`, and the Rust tests that evaluate `schema.ts` files: `cargo test -p ferrobase --test core`, `cargo test -p ferrobase-pkg-fbtest --test schema`. Green.
- [ ] **Step 5: Commit** `feat(client): rename core and coreSchema to ferrobaseTables and ferrobaseSchema`.

### Task 3: The start refuses an old ledger; a package `core` runs end to end **[Security]**

**Files:**
- Modify: `crates/ferrobase-migrate/src/run.rs` (error at ~:651, code at ~:734, checks in `up_with`, `down_in`, `run_operation`, `status`).
- Test: `crates/ferrobase-migrate/tests/ledger_down.rs`, `crates/ferrobase/tests/serve.rs` (or the binary test file that already starts `serve` on a seeded app; use its helpers and a free port).

**Interfaces:**
- Consumes: `PackageName::is_builtin()`, `BUILTIN_PACKAGE`.
- Produces: `RunError::LedgerOldBuiltinName`, code `ledger_old_builtin_name`.

- [ ] **Step 1: Write the failing tests**
  - ledger_down.rs `an_old_builtin_ledger_stops_the_runner`: a 0700 tempdir database with the current ledger DDL (`LEDGER` form, run.rs:55) and one row `('core', '0001_users.sql', 'x', 0, NULL, NULL, 0)`; `up` with the built-in package and one other: `error.code() == "ledger_old_builtin_name"`, message contains `older Ferrobase` and `fresh data directory`; `status` with the same set gives the same code; the file bytes are unchanged. Twin `a_package_ledger_with_no_builtin_run_is_read`: the same row, `up` with only a package `notes` (no built-in) is not refused by this check.
  - serve test `an_old_data_directory_is_refused_at_start`: make the data directory with `serve` once (or `migrate up`), stop it, then `UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'` by a test connection; start `serve` again: it exits non-zero, stderr has `ledger_old_builtin_name` or the message text, and the database bytes are unchanged.
  - serve test `a_package_core_starts`: an app fixture with `packages/core` (schema with collection `things`, `exists(ferrobaseTables.users, …)` in a rule, one generated migration); `serve` starts; the ledger package set is `{"ferrobase", "core"}`; table `core_things` exists; `migrate status` lists `core` as a package (not skipped).
- [ ] **Step 2: Run; red on assertions** (the first two fail because no check exists; `a_package_core_starts` may already pass after Task 1 — then it is a guard, and the implementer says so in the report).
- [ ] **Step 3: Implement** `RunError::LedgerOldBuiltinName` with text `the migration ledger _migrations has rows but none of the built-in package ferrobase: this data directory was made by an older Ferrobase, which named it core; there is no upgrade path; use a fresh data directory; nothing was changed`; one private helper `refuse_old_builtin(ledger, packages) -> Result<(), RunError>` called right after the ledger read in the four entries (ruling 4, 5). Update the module docs (run.rs:11).
- [ ] **Step 4: Run** the new tests; green. fmt, clippy on `ferrobase-migrate` and `ferrobase`.
- [ ] **Step 5: Commit** `feat(migrate): refuse a ledger of the old built-in name`.

### Task 4: Whole-branch review, PR, CI, merge

- [ ] Final whole-branch review (opus) against this plan, the security checklist and the brief's "Wanted behavior" 1-5.
- [ ] Push; open the PR (short description); `gh pr checks` until green; fix any red at its root; merge with a merge commit. On conflict: merge `origin/main` into the branch (ruling 8), push, green, merge.

## Self-review

- Brief "Wanted behavior" 1 → Task 1 (names, tables, addresses) and Task 3 (serve, migrate status); 2 → Task 1 (ledger value via `builtin()`, schema version via package names, errors) and Task 3 (message); 3 → Global Constraints and N2b; 4 → Task 1 schema tests; 5 → Task 3.
- Owner answers 1-3 → Tasks 1, 3, 2.
- Brief "Not verified": a stored package name outside the ledger. `_packages` (packages.rs:94) holds installed packages only; Task 1's implementer confirms that no code writes the built-in package into `_packages`, `_settings` or a backup manifest (`git grep -n "PackageName::builtin"` after the rename) and reports the result.

## SDD ledger

(Filled by the controller: commits, review results, rulings.)
