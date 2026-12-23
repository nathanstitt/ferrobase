# The Record Audit Log Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package registers a collection and fields; each change of a registered record writes an audit row in the same transaction; a user reads a record's audit rows while that user can read the record (a deleted record: its parent's rule); clients read them through sync and aggregates; a core timer trims them; uninstall removes them.

**Architecture:** design `docs/specs/2026-12-22-audit-core-design.md`. A built-in collection `audit` (migration `0007_audit.sql`). Registrations come from `PackageDecl.audit` (Rust) and the core Data registry `ferrobase.audit` (JS); the server folds both into one `AuditSet` and gives it to the writer and to the schema. The `Schema` (with the `AuditSet`) lives in the `Served` cell (`database.rs:1193`), which only an operation replaces today (`served.install`, `database.rs:4705`); a JS swap (`Pool::swapped`, `pool.rs:941`) does not touch it. So a new writer command installs a new `Schema` with the new `AuditSet` after each swap; the writer reads it once per command when it builds the `Feed`. The writer derives the rows from the captured changes in `finish_batch`, after `files::refs::settle` and before `stamp`. The read rule is a new node `_auditTarget`, compiled from the `AuditSet`.

**Tech Stack:** Rust (edition 2024), rusqlite, serde_json, TypeScript (`client/`).

**Machine:** brokkr. Every cargo command runs through `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-audit-core -- <cmd>` with `CARGO_BUILD_JOBS=16`, in the foreground, at most 10 minutes each.

## Owner answers (binding, 2026-12-22)

1. (a) Readers of the parent read all rows of a deleted record. The spec records the risk of a record rule narrower than the parent's. A `parent` is refused when a cheap check proves the parent collection's read rule wider than the record's; else the docs warn (Task 4 rules how far the check goes).
2. Audit rows keep only the actor id. A user delete becomes a 'deleted' state in a separate lane (user-deleted-state; not built here): the `users` row stays with its name. Clients resolve the actor through `users`; a missing row shows "Deleted user".
3. Accept: access follows the current read rule.
4. Accept: a superuser reads all rows with no step-up.

Go: Tasks 1-5 and 7-9 now. Task 6 waits for the owner's word after #93 merges.

## Rulings of this plan (reversible; cost if wrong)

1. Storage is a built-in collection `audit`, not a `_` table: `_` tables are not captured, synced or readable by rules. Cost: a guard layer (Task 5).
2. Rust packages declare `PackageDecl.audit`; JS packages use the core Data registry `ferrobase.audit`. The catalogue gets its first core decl. Cost: none known; the 3c text "the core declares none" changes.
3. A field with a field read rule cannot be registered (the only hidden-field mechanism). Cost: a package that wants such a field audited must move the rule to the row.
4. One row per record per commit; no row when no registered field changed. Cost: two changes of one field in one transaction show as one.
5. Values over 1 KiB JSON are stored as `{"_truncated": <bytes>}`. Cost: a long text change shows no value.
6. Actor kinds `user`, `system`, `cli`, `job`; after hooks and seeds are `system`. Impersonation records the target user. Cost: an after-hook write does not name the user whose write caused it.
7. Writes outside capture (migrations, install, uninstall) are not audited. Cost: a data backfill in a migration leaves no trail.
8. `audit` subscriptions and aggregates must have `collection _eq`. Cost: an all-collections admin view needs one subscription per collection.
9. Retention defaults: 180 days, 1000 rows per record; trim hourly, 1000 rows per transaction, captured deletes. Cost: tombstones of trimmed rows for the tombstone period (7 days).
11. Registry name `ferrobase.audit` (its first word is the reserved name `ferrobase`), not `audit.collections`. The package name `audit` is reserved only because the core table `audit` needs it (C7) (fact-pass item 7). Cost: none.
12. Keep the actor kind `cli` (the owner brief names it); Task 3 adds the actor to `WriterCommand::System` and the auth ops (fact-pass item 5). Cost: a change in ferrobase-auth.
13. Column names and the `changes` format as in spec 4.1 (fact-pass item 8). Nothing is live, so a change before release is a plain edit of migration 0007. Cost after release: a migration.
14. Task 6 runs after mail-2 (#93) merges (both change `rule.rs`, `rule_sql.rs`, `wire.rs`); Tasks 1-5 and 7-9 do not wait. The second of this PR and #93 to merge adds `audit: &[]` to the mail `PackageDecl`. Cost: one rebase-free merge of main.
10. A registration that is removed (package upgrade) keeps its rows until the trim; only a superuser reads them. Cost: rows kept up to 180 days.

## Global Constraints

- TDD: red on an assertion first, then green. A test that names a new item adds it as a stub with its final signature and a wrong result (never `todo!`, `unimplemented!` or a throw). No sleeps or time bounds except `HANG_GUARD`; timers are tested with `TestClock` (`ferrobase-sync/src/test_support.rs`). No fixed ports. No real network. Temp dirs 0700 (`ferrobase_testlog::private_tempdir()`).
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable: the compiled rule SQL takes table and column names only through the existing identifier quoting of the rule compiler and binds every value. No new process-wide state. `unsafe` is forbidden. Start tasks with the `ferrobase_spawn` helpers.
- Tests that list keys, fields or files compare sets, not counts.
- No vendored crate changes.
- One test binary per crate: `cargo test -p <crate> --test integration -- <file>::<test>`; a new test file needs `mod <file>;` in `tests/main.rs`.
- Locally run only the task's new or changed tests (red, then green), `cargo fmt --all --check`, and one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest.
- Implementers edit only with Edit/Write, stage named paths only, and each commit compiles. No mention of Claude or AI in commits or the PR.
- Do not edit the mail package (`crates/ferrobase-pkg-mailproto`); lane mail-2 owns it.

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority:** a package registers only its own collections; no built-in collection. No field with a read rule. Only the audit writer, the trim and the uninstall write `audit`: client writes, full-authority record writes and raw SQL writes of `audit` are refused (`audit_read_only`). The read rule fails closed: unknown or unregistered collection, deleted record with no parent → superuser only. The `_auditTarget` node is refused on any collection but the built-in `audit`. The compiled rule uses the target collection's own read rule, exactly (no weaker copy), including its `exists` parts.
- **Leaks:** a user who cannot read a record gets none of its audit rows through `sub`, aggregates, the `changes` frames of other commits, `server_read` with `ctx.as(user)`, and reconnect. No `expand` reaches `audit`: it has no relation field, and a relation into it, or an `_exists`/`_through` on it, is refused at schema load. `changes` never holds a field with a read rule.
- **Same transaction:** the audit row commits or rolls back with the change, on all four `finish_batch` paths. A rolled-back batch leaves no row.
- **Threads and races:** the `AuditSet` changes only at a generation swap; a batch reads it once. No new thread except the trim timer (`ferrobase_sync::time::every`, dropped on stop).
- **Limits:** 64 JS registrations per bundle (`max_entries` counts all packages, `table.rs:392`; a Rust decl: 64 per package), 64 fields per registration, 1 KiB per value, 10 000 rows per subscription, 1000 rows per trim step, `maxPerRecord` bound.
- **Durability:** rows are in the data database; a restart reads the registrations again; a restore keeps the rows.
- **Descriptors and temp files:** none new.
- **Fail-closed defaults:** no registration → no row, no read branch.

## File Map (checked by the fact pass, 2026-12-22, at origin/main 3e40990c)

- Schema of core: `client/src/schema.ts` (`ferrobaseTables`, `app_passwords` at :1364 as the model; the builder `auditTarget()`); `crates/ferrobase/core/schema.ts` only re-exports it. `crates/ferrobase/core/schema.compiled.json` is refreshed with `ferrobase schema print --core` (checked by `crates/ferrobase/tests/core.rs:49`). `crates/ferrobase/core/migrations/0007_audit.sql` is written by the generator (`FERROBASE_BLESS=1`, `core.rs:318` `the_last_core_migration_is_what_the_generator_gives_from_the_files_before_it`, which then names `0007_audit.sql`). The file list: `crates/ferrobase/src/core_package.rs:25`; the name lists in `crates/ferrobase/tests/core.rs:324`, `serve.rs:390`, `serve.rs:466`, `migrate.rs:584`; the pin in `crates/ferrobase/tests/migration_pins.rs:16` (`CORE` grows to 7).
- Reserved name: `crates/ferrobase-data/src/names.rs:126` (`RESERVED_PACKAGE_NAMES` gets `audit`); checked by `crates/ferrobase/tests/reserved_names.rs:51`.
- `crates/ferrobase-data/src/audit.rs` (new: `AuditSet`, `AuditEntry`, row derivation; ids with `names::new_ulid` and the seed source, as `jobs::new_job_id`, `jobs.rs:383`, so a seed run stays repeatable).
- `crates/ferrobase-data/src/database.rs`: `finish_batch` (:2835) gets the origin's actor (`kind`, `caller`) as a new argument; its four callers `write_batch` (:2767), `system_batch` (:3061, `plain_origin` :3117), `tx.rs:588`, `raw_sql.rs:1130`. `Feed` (:1782) gets `audit: &AuditSet`; it is built at :4390, :4562, :4616, :4748, and in the unit test `stamp.rs:328`. `apply` (:2123): the `audit_read_only` refusal. `Served` (:1193) and a new writer command to install a `Schema` with a new `AuditSet`.
- `crates/ferrobase-data/src/capture.rs`: new `audit_changes(feed, schema, collection)` beside `record_changes` (:478), with no `by_record` filter; `merge` (:369), `to_row` (:252). The inserts run under `Capture::raw_mark` (:163).
- `crates/ferrobase-data/src/session.rs:25` (`ActorKind` on `Origin`). `Origin` has 124 struct literals (about 75 files, most in tests); each gets the field, or `Origin` gets a constructor first.
- `crates/ferrobase-data/src/rule.rs` (`RuleTree` node; `to_expr` gives `None` for it so `is_dependent` is true; `dependencies`), `wire.rs` (`read_rule` reads `{"_auditTarget": {}}`), `rule_sql.rs` (a crate-visible `RowRule::sql` with a table alias; `tree_sql`, `compiles`). `schema.rs`: `AuditSet` on `Schema` (:628), `dependents_of` (:1459), `is_dependent` (:1469), and the validate checks: `_auditTarget` only on core `audit`; no relation into `audit`; no `_exists`/`_through` on `audit`.
- Guards: `raw_sql.rs:384` (`writable`); `package_scope.rs:97` (`judge_table`, the SQL of a Rust package); `database.rs:2123` (`apply`).
- `crates/ferrobase-data/src/uninstall.rs` (`owned_on` :137, `uninstall_on` :216).
- `crates/ferrobase-packages/src/rust.rs` (`AuditDecl`, `PackageDecl.audit` at :70, the check in `compile_rust` :209 beside `check_schema` :223). Full `PackageDecl` literals that need `audit: &[]`: `crates/ferrobase-packages/tests/rust_packages.rs:32`, `crates/ferrobase-packages/tests/rust_decl.rs:30`, `crates/ferrobase/src/listener_settings.rs:908`, `crates/ferrobase/src/rust_runtime.rs:1075`, `crates/ferrobase-pkg-dav/src/lib.rs:47`, `crates/ferrobase-pkg-fbtest/src/lib.rs:78`; all others use `..`. Not on main: `crates/ferrobase-pkg-mailproto` (branch mail-2) has one too.
- `crates/ferrobase/src/app.rs:854` (`App::catalogue`: the core decl before the Rust decls; fix the doc "The core declares none" at :849); a core consumer that watches `Pool::swapped`, reads `pool.registry_data("ferrobase.audit")` (`registries.rs:213`), merges the Rust decls and installs the `AuditSet`.
- `crates/ferrobase-js/src/table.rs`: the schema checks of `ferrobase.audit` entries after the loop of `Registrations::check_with` (:316, beside `check_cron_jobs` :356). `check_registry` (:590) checks only the shape (`ValueCheck`, `registries.rs:75`).
- A new `crates/ferrobase/src/audit_settings.rs` (`KEYS`, model `seed_settings.rs`) with one line in `SERVE_KEY_GROUPS` (`serve_settings.rs:85`); the trim timer with `ferrobase_sync::time::every` (`time.rs:128`; model `crates/ferrobase-auth/src/trim.rs:236`).
- Actor: `crates/ferrobase-js/src/jobs.rs:714`, `cron.rs:262` (`job`). `cli`: `crates/ferrobase-auth/src/control.rs:536` (`dispatch` with `Actor::Cli`) writes through `Database::system_write` (`database.rs:6953`), which has no origin (owner question 5).
- `crates/ferrobase-sync/src/server.rs`: `subscribe` (:3698; the filter is parsed at about :3772) and `aggregate` (:4033) for `audit_collection_required`; `commit_scope_in` (:4653) and `requery_for` (:4661) for the narrowed dependency of an `audit` subscription.
- `crates/ferrobase-pkg-fbtest`: the Rust decl on `items` (read rule `{}`: every user reads it) for Tasks 1 to 3, and on `shared` (read rule `_exists` on `group_members`, required relation `group_id` into `user_groups`) for the access tests of Task 6; a JS test package for the JS path.

## Tasks

### Task 1: The tracer — a client update of a registered collection writes an audit row
- [ ] Red test (`crates/ferrobase/tests/audit.rs`, `a_client_update_writes_an_audit_row`): start an app with fbtest, which declares `AuditDecl { collection: "items", fields: &["title"], parent: None }`; alice creates and updates an item through sync; a full-authority server read of `audit` gives two rows (`create`, `update`), `actor_kind = user`, `actor = alice`, `changes = {"title": [old, new]}`, and each row's `_seq` equals the commit's.
- [ ] Green: the collection in `client/src/schema.ts` `ferrobaseTables` (read rule `{"_or": []}` for now; create, update and delete `null`); refresh `schema.compiled.json`; generate `0007_audit.sql` with `FERROBASE_BLESS=1` (`core.rs:318`); add it to `core_package.rs:25`, to the name lists of `core.rs:324`, `serve.rs:390`, `serve.rs:466`, `migrate.rs:584`, and its pin to `migration_pins.rs:16`. Add `audit` to `RESERVED_PACKAGE_NAMES` (`names.rs:126`), or `reserved_names.rs:51` fails. `AuditDecl` and `PackageDecl.audit` (`audit: &[]` in the six full literals of the File Map). `AuditSet` on `Schema` from the start (Task 6 reads it there), built at start from the Rust decls. `Feed` gets `audit`. New `capture::audit_changes` (no `by_record` filter: `record_changes` drops raw-SQL changes). `finish_batch` gets the actor of the origin (for now: `user` when `origin.caller` is `Some`, else `system`) and writes the rows after `files::refs::settle` and before `stamp`, under `Capture::raw_mark`; ids as `jobs::new_job_id`.
- [ ] Commit `data: the record audit log, first row`.

### Task 2: All write paths and the row rules
- [ ] Red tests in `crates/ferrobase-data/tests/audit.rs`: delete (last values; `parent` old value); raw SQL update; a JS transaction; a system batch; an FK cascade delete; two updates of one record in one batch → one row; create+delete in one batch → no row; an update of an unregistered field only → no row; a batch that rolls back (a hook rejects) → no row; a value of 1025 bytes → `{"_truncated": 1025}`; a write of an unregistered collection → no row.
- [ ] Green; commit `data: audit rows on every commit path`.

### Task 3: The actor
- [ ] Red tests: a job write → `job`, null actor; a cron write → `job`; `ferrobase auth` op through the control socket on a registered collection's cascade (or a test op) → `cli` (only if owner question 5 keeps `cli`); a package system write → `system`; an after-hook write → `system`; an impersonated client write → the target user, and `_impersonation_commits` has the same seq.
- [ ] Green: `ActorKind` on `Origin` (`session.rs:25`; default `System`; 124 literals, add a constructor first to keep the diff small), set at `jobs.rs:714` and `cron.rs:262`. Actor separate from authority (requirement from mail-2, 2026-12-22, spec 4.3): `Origin` carries an optional actor user id beside `caller`; Rust `PackageData::with_actor(user: &str) -> PackageData` and JS `db.withActor(userId)` (full-authority `Db` of server code only; add to `server.d.ts`) set it; the id is checked against `users` in the write transaction (`unknown_actor`). Tests: a `PackageData::system()` write through `with_actor("alice")` passes a check that only system authority passes (a field with `serverOnly` write rule, or a collection with no client update rule) and writes an audit row with `actor_kind = user`, `actor = alice`; the same through JS `db.withActor`; an unknown id → `unknown_actor` and no row and no change; a disabled user's id → `unknown_actor` (when user-deleted-state has merged first: a `deleted = true` user too; else that lane adds it); when Task 3 commits, tell lane mail-2 the API names (through the coordinator); a client frame cannot set the actor (no wire field; a test that a sync write with an extra `actor` member records the caller); `with_actor` on a user-authority handle keeps the user's rule checks. For `cli`: `system_batch` uses `plain_origin(None)` (`database.rs:3117`) and `Database::system_write` (`database.rs:6953`) takes no origin, so `WriterCommand::System` gets an `ActorKind`, and the auth ops under `control::dispatch` (`control.rs:536`, `Actor::Cli`) pass it down. Commit `data: the actor of an audit row`.

### Task 4: Registration checks and the JS path **[Security]**
- [ ] Red tests: each refusal of spec 3.3 for a Rust decl (start fails with `audit_registration` and the reason) and for a JS entry (bundle refused before a swap); a JS package's `registries.provide('ferrobase.audit', …)` registers and writes rows; after a swap that drops the entry, new writes write no row; `AuditSet` changes with the generation.
- [ ] Green: core catalogue decl `ferrobase.audit` in `App::catalogue` (`app.rs:854`, before the Rust decls; fix the doc at :849); the value check (shape, `ValueCheck`); the ownership and field checks: Rust in `compile_rust` (`rust.rs:209`, beside `check_schema`), JS after the loop of `Registrations::check_with` (`table.rs:316`, beside `check_cron_jobs`), where the merged `Schema` and each entry's package are known. A core consumer watches `Pool::swapped` (`pool.rs:941`), reads `registry_data("ferrobase.audit")` (`registries.rs:213`), merges the Rust decls and installs a `Schema` with the new `AuditSet` through a new writer command (the `Served` cell, `database.rs:1193`). Test the window between the swap and the install (risk R3). Commit `audit: registrations from Rust and JS packages`.

### Task 5: Guards **[Security]**
- [ ] Red tests: a client create/update/delete of `audit` → refused; a full-authority server record write of `audit` → `audit_read_only`; raw SQL `INSERT`/`UPDATE`/`DELETE` of `audit` from JS → refused; a write of `audit` by the SQL of a Rust package (`PackageDb::write`) → refused; a package schema with a relation into `audit`, or an `_exists` on `audit` → refused at load; the audit writer and the trim still write.
- [ ] Green: `apply` (`database.rs:2123`); `writable` (`raw_sql.rs:384`; the peer check lets each core table through); `PackageScope::judge_table` (`package_scope.rs:97`); the schema validate in `schema.rs`. Commit `data: only the core writes the audit log`.

### Task 6: The read rule **[Security]**
- [ ] Before this task: rebase on main after mail-2 (#93) merges, or settle the order with that lane. mail-2 changes `rule.rs`, `rule_sql.rs` (`compiles` gets `own_name`; `Exists` gets `through`) and `wire.rs`.
- [ ] Red tests (`crates/ferrobase-sync/tests/audit.rs` and data tests), on fbtest `shared` (`items` has read rule `{}`, so every user reads it): bob (not in the group) subscribes to `audit` with `collection _eq fbtest/shared` → no rows of the group's row; carol (in the group, through `_exists` on `group_members`) sees them; a change of membership adds and removes the rows live; a superuser (`users.superuser`) sees all; deleted record with parent → readable by who reads the parent; deleted with no parent → superuser only; an unregistered collection's rows → superuser only; a sub or an aggregate with no `collection _eq` → `audit_collection_required`; an aggregate count by `actor`; a commit of another registered collection does not requery the sub (narrowing); `ctx.as(user)` server read; the `_auditTarget` node in a package schema → refused at load; with mail-2 merged, a target rule with `_through`.
- [ ] Green: the node in `RuleTree` (`to_expr` gives `None`), `wire.rs` `read_rule`; the SQL compile from the `AuditSet` (per-branch `r."collection" = ?`, bound values; the target rule through a crate-visible `RowRule::sql` with `Columns::Alias("t")`; the superuser branch as `_exists` on `users` with `superuser = true`); `dependencies`/`dependents_of` (`schema.rs:1459`) from the `AuditSet` plus `users`; narrowing in `requery_for` (`server.rs:4661`) by the sub's `collection _eq`; the refusal in `subscribe` (`server.rs:3698`) and `aggregate` (`server.rs:4033`); the client builder `auditTarget()`. Commit `data: who reads an audit row`.

### Task 6b: The mail registration (coordinator, 2026-12-22)
- [ ] Red tests in `crates/ferrobase-pkg-mailproto/tests/` (follow the existing test helpers there): in a shared mailbox with members alice and bob and non-member dave, alice marks a message seen through sync; bob's `sub` on `audit` with `collection _eq mailproto/states` and `record _eq <state id>` gets one row `op = update`, `actor_kind = user`, `actor = alice`, `changes.seen = [false, true]`; dave gets no row and his `sub` stays empty; a move (folder change), a flag and a keyword change each give a row with the right field; an expunge through the package (`delete_message` or the IMAP EXPUNGE path) gives an `op = delete` row with `actor = <the user who expunged>` (not `system`), readable by bob through the parent (mailbox) and not by dave.
- [ ] Green: in the mail `PackageDecl`, `audit: &[AuditDecl { collection: "states", fields: &["seen", "flagged", "answered", "deleted", "draft", "keywords", "folder"], parent: Some("mailbox") }]`, each name checked against the merged mail schema (if a name differs, use the schema's and record it); the registration must pass the Task 4 checks (no field with a read rule; `mailbox` a required relation; the R-P1 parent check: the mailbox read rule is conditional). In mail code, each system-authority write that a user's action causes (expunge in `delete_message`, IMAP STORE/MOVE/COPY/EXPUNGE paths that write `states` with system authority for a signed-in user) goes through `PackageData::system().with_actor(user_id)`; list each site changed in the report. Writes with no user (delivery, rules run by a job) stay `system`/`job`.
- [ ] Commit `mail: the history of each message`.

### Task 7: Retention
- [ ] Red tests (TestClock, no sleeps): rows older than `keepDays` go after the hourly tick; with `maxPerRecord` 10 and 15 rows of a record, the 5 oldest go; a trim of 2500 rows takes three steps; a subscriber gets the deletes; settings out of bounds refuse the start.
- [ ] Green: `audit.keepDays` (180, 1..3650), `audit.maxPerRecord` (1000, 10..100000) in `crates/ferrobase/src/audit_settings.rs` `KEYS` (model `seed_settings.rs`), one line in `SERVE_KEY_GROUPS` (`serve_settings.rs:85`); the timer with `ferrobase_sync::time::every` (model `crates/ferrobase-auth/src/trim.rs:236`); each step one `Database::system_write` with the DELETE in `also` (captured; not the uncaptured `WriterCommand::Trim`). Commit `audit: retention`.

### Task 8: Package removal
- [ ] Red test: uninstall of a package removes its audit rows in the same transaction; another package's rows stay; `owned_on` counts them; a superuser's `audit` sub loses the rows after the uninstall (the capture is off then: check how a session learns of it).
- [ ] Green: `uninstall_on` (`uninstall.rs:216`, beside the `_tombstones` delete at :256), `owned_on` (:137, `Owned::core_rows`). Commit `packages: uninstall removes audit rows`.

### Task 9: A deleted user
- [ ] Red test: alice updates an item, alice is deleted; the row keeps `actor = alice` and `actor_kind = user`; the delete of alice changes no `audit` row (no captured change of `audit` in that commit); a read of `users` by that id gives no row. (`actor` is text: no `expand`.)
- [ ] Green (expected to pass with no code change; then the test is the guard — prove it red by a mutation that makes `actor` a relation with `setNull`); commit `audit: the actor of a deleted user`.

### Task 10: Cost on brokkr
- [ ] An example binary `crates/ferrobase-data/examples/audit_cost.rs`: 10 000 updates of one bool field of a 12-field collection, with and without a registration of 7 fields, warm cache, prints the mean and the p99 per update. Run on brokkr through buri-run; write the numbers into spec section 8 and the ledger.
- [ ] Commit `docs: the cost of the audit log`.

### Task 11: Types and docs
- [ ] Client: the `audit` collection type, `auditTarget()`, `AuditDecl` docs, the `ferrobase.audit` entry in `Registries` of `server.d.ts`; vitest for the types.
- [ ] Docs: master spec section 6 and 7 (Uninstall step 4), 3c spec 6.1 and 6.2 (the core decl), README "The audit log" (register, read, retention, "Deleted user"). ASD-STE100. Commit `docs: the record audit log`.

### Task 12: Whole-branch review, PR, CI, merge
- [ ] Final whole-branch review (opus) against this plan, the spec and the security checklist. Push; PR (short); `gh pr checks` until green; fix at the root; merge commit.

## The mail follow-up (after this PR and mail-2 #93 merge)

In `crates/ferrobase-pkg-mailproto` (on branch mail-2; not on main at 3e40990c), the `PackageDecl` gets (whichever of the two PRs merges second adds `audit: &[]` or this, or main does not compile):

```rust
audit: &[AuditDecl {
    collection: "states",
    fields: &["seen", "flagged", "answered", "deleted", "draft", "keywords", "folder"],
    parent: Some("mailbox"),
}],
```

With mail-2's shared state (one `states` row per message, read rule `memberOf(row.mailbox)`), a member reads the history of each message: `seen` = read, `flagged`, `folder` = moved, `keywords` = labelled, `deleted` = flagged for deletion, and an `op = delete` row = expunged (through the parent rule). A test there: bob (member) reads "alice set seen at T"; dave (not a member) reads nothing. The fields that mail-2 renames or adds are taken from its merged schema.

## SDD ledger

(Filled by the controller: commits, review results, rulings.)

## Fact pass (2026-12-22)

Checked against origin/main 3e40990c. No build was run.

### Corrected

- C1. `finish_batch` has four callers, as written (`database.rs:2767`, `:3061`, `tx.rs:588`, `raw_sql.rs:1130`). But it takes no origin, no schema and no `AuditSet`, and the hooks, `also` and the mark run in the callers before it. Position fixed: after `files::refs::settle`, before `stamp`. New argument: the actor. New `Feed` field: `audit`.
- C2. Pre-commit view: `record_changes` exists before the commit too, but it drops raw-SQL changes. Task 1 adds `capture::audit_changes` (no `by_record` filter). `to_changes` runs only in `publish`.
- C3. `actor` cannot be expanded: each relation has a foreign key, and `actor` is text. Removed the `expand` tests (Tasks 6 and 9). The "expand" leak line now refuses a relation into `audit` and `_exists`/`_through` on `audit`, which would also make the compile recurse.
- C4. fbtest `items` has read rule `{}` (each user reads it). Task 6 uses `shared` (`_exists` on `group_members`, parent `group_id`).
- C5. Superuser: `User` has no superuser flag and `UserValue` is `Id`/`Role` only. The branch is an `_exists` on `users` with `superuser = true` (a schema field). `users` becomes a dependency of `audit`.
- C6. The narrowing of spec 5.3 does not exist: dependents are per collection (`dependents_of`, `requery_for`). Task 6 adds it.
- C7. `audit` must be a reserved package name (registry owner word, core table word; `reserved_names.rs` fails otherwise). Added to Task 1.
- C8. The core migration is generated (`FERROBASE_BLESS=1`) and pinned; five test lists name the core files. Added to Task 1.
- C9. A JS swap does not replace the `Schema` (only an operation does). Added the install path (Task 4).
- C10. `max_entries` is per bundle, not per package. A Rust decl and a JS entry never share a package (`compile_rust`: `server: None`).
- C11. Guards: the raw-SQL peer check lets each core table through; the SQL of a Rust package (`package_scope.rs`) reaches core tables. Both added to Task 5.
- C12. `crates/ferrobase-pkg-mailproto` is not on main (branch mail-2). Six full `PackageDecl` literals on main need `audit: &[]`.
- C13. Trim: the writer's `WriterCommand::Trim` is not captured; the audit trim is a `system_write`.
- C14. Task 6 reruns after mail-2 (#93): it changes `rule.rs`, `rule_sql.rs`, `wire.rs`. A target rule with `_through` compiles inside the subquery (its aliases are `oN`).

### Risks

- R1. Each commit of any registered collection, its parent, a rule table or `users` requeries each `audit` sub in full (10 000 rows each) until the narrowing of Task 6 is in. Mail `states` changes often.
- R2. Each trimmed row leaves a tombstone for 7 days.
- R3. The `AuditSet` changes after the swap, not with it. Writes between the swap and the install use the old set: a new registration misses some rows, and a dropped one writes some more.
- R4. 124 `Origin` literals; merge conflicts with open lanes.
- R5. `PackageDecl` field and mail-2 PR: the second to merge breaks the build until it adds the field.
- R6. Uninstall deletes `audit` rows with the capture off: subscribers get no delete. Verify how a session learns of it (Task 8).
- R7. A package migration can make a trigger that writes `audit` from a record write; no layer judges a record write's triggers. Hygiene only.
- R8. An after hook on core `audit` would see each audit row (hooks on core collections are allowed). Server code has full authority anyway.
- R9. The `cli` kind needs an actor through each auth op that writes, a change in `ferrobase-auth`.

### Owner decisions (beyond questions 1 to 3)

4. **[Security] The parent branch leaks a deleted record's values.** All rows of a deleted record go to each parent reader. When the record rule is narrower (private note in a shared project; fbtest `shared` → `user_groups`, which each non-guest reads), the history becomes readable by users who never could read the record. Options: (a) as written, and the docs tell package authors to give `parent` only when the record rule implies the parent rule; (b) the parent branch gives only the `op = delete` row, with `changes` empty; (c) no parent (superuser only).
5. **The `cli` actor kind.** Keep it (Task 3 adds an actor kind to `WriterCommand::System` and to each auth op that writes) or merge it into `system`. The enum values are stored in rows, so a later change needs a migration. Also: an admin HTTP op of a superuser records `system`, not the admin.
6. **[Security] A superuser reads all audit rows with no step-up.** Impersonation needs a superuser with step-up; the `_exists` on `users.superuser` does not look at the session. Accept, or add `_session.mfa` to the branch.
7. **The registry name `audit.collections` and the reserved package name `audit`.** Both are public names that are hard to take back. Alternative: `ferrobase.audit` (already reserved) for the registry.
8. **The collection name `audit` and its columns** (`at`, `op`, `actor_kind`, `changes` with `[old, new]`, `{"_truncated": n}`). Clients and the TinyCld port read them; a change after release needs a migration.
