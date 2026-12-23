# The record audit log (registry `audit`)

Status: design, 2026-12-22. Lane audit-core. Plan: `docs/plans/2026-12-22-audit-core.md`.

This is the "audit" registry of the master spec (section 6, "Registries") and of the 3c spec (section 6.1: "The core has no audit log of records"). Each named registry comes with its core consumer; this file is that consumer.

## 1. Goal

- A package registers a collection that it owns, and the fields to record.
- Each change of a record of a registered collection writes one audit row in the same transaction as the change.
- A user reads the audit rows of a record while that user can read the record. A superuser reads all.
- Clients read the rows through the normal sync (`sub`, aggregates; no `expand`, see 5.3) and server code reads them through the normal read API.
- The first consumer is the mail package: the members of a shared mailbox see who read, flagged, moved, labelled or deleted each message, and when.

## 2. Not in this part

- An admin screen. Ferrobase has no admin UI. A superuser reads the rows through sync or server code. TinyCld ports its Settings > Audit Log screen onto this collection.
- Events that are not record writes (TinyCld `audit.Log`: MFA, backups). The auth events of part 1c (`_auth_events`) keep that role.
- Writes that bypass change capture: migrations, package install and uninstall, `with_writer` and `operation` closures. They are schema operations, not record changes.
- An IP address or a user agent on a row. The auth events have them for sign-ins; a record change from a job has neither.

## 3. Registration

### 3.1 Rust packages

`PackageDecl` gets `audit: &'static [AuditDecl]`:

```rust
pub struct AuditDecl {
    /// The short name of a collection of this package.
    pub collection: &'static str,
    /// The fields to record. At least 1, at most 64.
    pub fields: &'static [&'static str],
    /// A required relation field of the collection. After the record is deleted, its audit rows are readable by each
    /// user who can read the row that this field names (section 5.2). None: only a superuser reads them.
    pub parent: Option<&'static str>,
}
```

A Rust package cannot give registry entries today (3c-1 facts: entries come only from JS `registries.provide`), so the declaration is a field of the decl, as `registries` and `private_tables` are. `PackageDecl` has no `Default`; each full literal gets `audit: &[]` (list in the plan's File Map).

### 3.2 JS packages

The core declares its first product registry in the catalogue: `ferrobase.audit`, form `Data`, cardinality `Many`, `max_entries` 64. `max_entries` bounds the entries of the whole bundle (all JS packages together, `Registrations::add_registry`, `crates/ferrobase-js/src/table.rs:392`), not of one package.

The first segment of a registry name is read as its owner package when a package of that name is installed (`check_registry`, `table.rs:599`), and a Rust package declares registries under its own name. So `audit` becomes a reserved package name (`RESERVED_PACKAGE_NAMES`, `crates/ferrobase-data/src/names.rs:126`). The new core table `audit` needs that too (`crates/ferrobase/tests/reserved_names.rs`).

```ts
registries.provide('ferrobase.audit', { collection: 'notes', fields: ['title', 'done'], parent: 'project' })
```

`App::catalogue()` adds the core decls before the decls of the Rust packages. The text "The core declares none" changes.

### 3.3 Checks (both paths)

A registration is refused, with the code `audit_registration` and the reason, when:

- the collection is not a collection of the registering package (a built-in collection, such as `users`, cannot be registered);
- the same collection is registered twice (by one package; a Rust package has no JS bundle, `compile_rust` sets `server: None`, so a Rust decl and a JS entry never name one package);
- a field is not a field of the collection, is a system column (`id`, `_seq`, `_version`, `_doc`), or appears twice;
- a field has a field read rule. A field with a read rule is the only hidden field of the data model (no field kind marks a secret; secrets are in private `_` tables, which are never collections). The audit row has one read rule for all its values, so it cannot keep a field rule;
- `parent` is not a required relation field of the collection.

A refused JS registration refuses the bundle at load, before a swap (as `registry_value` does). The value check of a `RegistryDecl` (`ValueCheck = fn(&Value)`) sees no schema and no package, so the schema checks run after the registration loop of `Registrations::check_with` (`table.rs:316`, beside `check_cron_jobs` at `table.rs:356`), which has the merged `Schema` and the package of each entry. A refused Rust decl stops the start: the checks run in `compile_rust` (`crates/ferrobase-packages/src/rust.rs:209`, beside `check_schema`).

## 4. The rows

### 4.1 The collection

A built-in collection `audit` (migration `0008_audit.sql` of the built-in package; `0007_users_deleted.sql` of lane user-deleted-state came first, written by the migration generator from `client/src/schema.ts` `ferrobaseTables`, not by hand; it must not start with `_`, because `_` tables are not captured and not synced):

| Field | Type | Contents |
|---|---|---|
| `id` | ULID | |
| `at` | date (ms) | The time of the commit (the writer clock) |
| `op` | enum `create`, `update`, `delete` | |
| `collection` | text | The collection address, `<package>/<short>` |
| `record` | text | The record id |
| `parent` | text, null | The value of the `parent` field (the old value for a delete), when the registration has one |
| `actor_kind` | enum `user`, `system`, `cli`, `job` | |
| `actor` | text, null | The user id for `user`; null otherwise. A text field, not a relation: every relation has a foreign key (`OnDelete` is restrict, cascade or set null), so `actor` cannot be expanded. A client reads the `users` row by id |
| `changes` | json | `{ "<field>": [old, new] }` for the registered fields that changed. Create: old is null. Delete: new is null, and each registered field with its last value |

Indexes: `(collection, record, at)`, `(collection, parent, at)`, `(at)`.

### 4.2 When a row is written

- In `finish_batch` (`crates/ferrobase-data/src/database.rs:2835`), after `files::refs::settle` and before `stamp`. The `beforeCommit` hooks, `also` and the impersonation mark run in the callers before `finish_batch`, and the "no net change" exits too, so an audit row never makes a commit by itself. The row gets `_seq` from the same commit and reaches subscribers with it. All four commit paths go through `finish_batch`: record batches (`write_batch`, `database.rs:2767`), system and package writes (`system_batch`, `database.rs:3061`), JS transactions (`tx.rs:588`), and raw SQL (`run_sql_command`, `raw_sql.rs:1130`).
- The rows come from the captured changes of the transaction (the preupdate hook). So raw SQL writes and cascades from foreign keys are recorded too. Before the commit, the capture gives `Capture::all`/`changes_of`, the private `merge`, and `record_changes` (`capture.rs:478`, which drops raw-SQL changes and so cannot be used); `to_changes` runs only in `publish` after the commit. A new `capture::audit_changes` (merge of one table with no `by_record` filter, rows converted with `to_row`) gives the pre-commit view. The audit inserts run under `Capture::raw_mark`, so no hook sees them as record changes.
- One row per record per commit: several changes of one record in one transaction merge (old of the first, new of the last). A create and a delete of one record in one transaction write no row.
- An update that changes no registered field writes no row. A batch with no net change writes no row.
- A value of more than 1 KiB of JSON is stored as `{"_truncated": <bytes>}`.

### 4.3 The actor

- `Origin` (`crates/ferrobase-data/src/session.rs:25`) gets `kind: ActorKind`. A write with a caller (sync, RPC, routes, channels, and hooks under them) is `user` with the caller's id (`Origin::caller`).
- Jobs and cron: `job` (`crates/ferrobase-js/src/jobs.rs:714`, `cron.rs:262`). Everything else (system and package writes, after hooks `after.rs:215`, seeds `pool.rs:1390`): `system`.
- The control socket: `cli`. Its ops (`ferrobase_auth::control::dispatch`, `crates/ferrobase-auth/src/control.rs:536`, with `Actor::Cli`) write through `Database::system_write`/`system_write_checked` (`database.rs:6953`), and `system_batch` makes `plain_origin(None)` (`database.rs:3117`). So `cli` needs an actor kind on `WriterCommand::System` and on each auth op that writes (plan ruling 12). An admin HTTP op of a superuser (`Actor::User`) writes through the same path and is `system`.
- Authority and actor are separate on `Origin`. A package often does a user's action with system authority, because it must write derived rows (counters, a thread summary) in the same transaction (mail `delete_message` for an expunge). Server package code names the actor of such a write:
  - Rust: `PackageData::with_actor(user: &str) -> PackageData` gives a handle whose writes keep the handle's authority (system or user) and record `actor_kind = user`, `actor = user`.
  - JS: `db.withActor(userId)` on the full-authority `Db` of server code (hooks, jobs, routes, RPC, registry calls), with the same effect.
  - The id must be the id of a `users` row that is not disabled and not deleted (`users.deleted`, from lane user-deleted-state) at the time of the write, checked in the write transaction; else the write fails with `unknown_actor`. No client message, frame or field can set it: it exists only on the server handles.
  - The rule checks of such a write are those of the handle's authority, never of the named user.
  - After hooks and seeds stay `system` by default; they may call `withActor` to name a user.
- An impersonated write records the target user, as all other users see it (1c spec: impersonation writes look like the target's). The real actor stays in `_impersonation_commits`, which has the same commit sequence number.
- A deleted user: the row keeps only the id; clients resolve the actor through `users`. A user delete sets `users.deleted` (lane user-deleted-state, merged): the `users` row stays with its name, so a client shows "Alice (deleted)". A client that finds no `users` row shows "Deleted user", never "System" (`actor_kind` tells the two apart).

### 4.4 Guards

Only the audit writer, the trim and the uninstall write `audit`. A client write, a record write of server code with full authority (`apply`, `database.rs:2123`), a raw SQL write of `audit` (`writable`, `raw_sql.rs:384`; the peer check lets each core table through, `owner_of` is `None`), and a statement of a Rust package (`PackageScope::judge_table`, `package_scope.rs:97`, which reaches "the tables of core") are refused (`audit_read_only`).

The schema check refuses, in a package schema: a relation field into `audit`, and an `_exists` (or `_through`) on `audit`. A rule of a registered collection that reads `audit` would make the compile of `_auditTarget` recurse.

## 5. Read access

### 5.1 The rule

The read rule of `audit` is a new rule node, `{"_auditTarget": {}}`, allowed only on the built-in collection `audit`. The server compiles it from the current registrations to:

- the user is a superuser: an `_exists` on `users` with `id = _user.id` and `superuser = true`. The data `User` (`scalar.rs:291`) has `id`, `role` and `session` only, and `UserValue` has `Id` and `Role` only; `users.superuser` is a schema field. So the branch is the existing `_exists` node, and `users` is a dependency of `audit`; or
- for a registered collection `c`: `collection = c` and the record exists and passes the read rule of `c`; or
- for a registered collection `c` with a `parent` field into `p`: `collection = c`, the record does not exist, and the parent row exists and passes the read rule of `p`.

A collection that is no longer registered has no branch: only a superuser reads its rows.

The compile of a target rule: the private `RowRule::sql` (`rule_sql.rs`) takes a `Columns`; a crate-visible variant with `Columns::Alias("t")` puts the target rule in `EXISTS (SELECT 1 FROM "<target table>" AS t WHERE t."id" = r."record" AND <rule>)`. The `_exists` (and mail-2's `_through`) parts of the target rule take aliases `o0`, `o1`, ... inside the subquery, so they do not meet `r` or `t`. A target rule that does not compile (`compiles` is false) gives `(0)` for its branch.

### 5.2 Deleted records

The read rule of a record runs on its stored row. A deleted record has none, so its rows fall back to the parent rule. With no parent, only a superuser reads them. For mail `states`, the parent is the mailbox: the members read who deleted a message.

The parent branch gives all rows of the deleted record, with their values, to each reader of the parent. When the record's rule is narrower than the parent's (a private note in a shared project; fbtest `shared` with parent `group_id` into `user_groups`, which each non-guest reads), a deleted record's history becomes readable by users who never could read the record. The owner accepted this risk (2026-12-22). A registration is refused when a cheap check proves the parent's read rule wider than the record's; otherwise a package author must name a parent only when the record rule implies the parent rule, and the docs say so.

### 5.3 Subscriptions and aggregates

- The rule reads other tables, so `audit` is a dependent collection: a subscription is queried again after each commit that changes one of its tables, holds at most 10 000 rows, and resumes with a snapshot. These are the existing rules for `exists`.
- A subscription or an aggregate on `audit` must have `collection` `_eq` a value in its `where` (`audit_collection_required`; `subscribe`, `crates/ferrobase-sync/src/server.rs:3698`, after the filter parse; `aggregate`, `server.rs:4033`).
- Today the dependents are per collection, not per subscription: `Schema::dependents_of` (`schema.rs:1459`) reads `RowRule::dependencies`, and `requery_for`/`commit_scope_in` (`server.rs:4653`) requery every subscription of an affected collection. With no new code, a commit of any registered collection, parent, rule table or `users` requeries every `audit` subscription in full. To narrow it to the named collection, its parent and the tables of their rules, `requery_for` must read the `collection _eq` value of the subscription. This is new work (Task 6).
- `audit` has no relation field, so no `expand` starts at `audit`, and the schema check refuses a relation into `audit` (4.4).
- A client shows "Read by Alice at 10:02" with a sub on `audit` where `collection` is the states collection and `record` `_in` the ids it shows, ordered by `at`. A count of reads is an aggregate with the same `where`.

## 6. Retention

- `audit.keepDays`: default 180, from 1 to 3650.
- `audit.maxPerRecord`: default 1000, from 10 to 100 000. The trim keeps the newest rows of a record.
- A core timer (`ferrobase_sync::time::every`, `crates/ferrobase-sync/src/time.rs:128`; model: the auth timers, `crates/ferrobase-auth/src/trim.rs:236`) runs the trim every hour. Each step deletes at most 1000 rows in one `Database::system_write` with the DELETE in `also`, so a trim never holds the writer long. The deletes are captured, so subscribers drop the rows and each deleted row leaves a tombstone. The writer's own trim (`WriterCommand::Trim`, `database.rs:4738`) is not captured and is not used.

## 7. Package removal

- Uninstall: `uninstall_on` (`crates/ferrobase-data/src/uninstall.rs`) deletes the `audit` rows of the package by its address range (`collection` from `<package>/` up to `<package>0`), in the uninstall transaction. So the rows of a collection that an earlier version of the package dropped go too. `owned_on` counts them in `Owned::core_rows`. The uninstall runs with the capture off, so the deletes reach no subscriber as changes. When the delete removes a row, the uninstall raises (`raise_unstamped`): the sequence number and each horizon move up, so a cursor from before the uninstall gets a full read and drops the rows.
- A dropped collection (ruling 15): a package migration that drops the table of a collection deletes the `audit` rows of that collection in the migration transaction (`uninstall::delete_audit_rows_on`), and the transaction raises when it removed a row. This applies to an up step, a down step and an operation. Without it, a later version that adds a collection with the same name would show the old rows under its new read rule. A rebuild that keeps the name (a table copy) keeps the rows.
- A renamed collection (ruling 16): the migration runner cannot tell a rename from a drop and an add, so a rename deletes the rows of the old name, as a drop does (fail closed). The renamed collection starts with no history. Section 9 has the later item.

## 8. Cost

Measured on brokkr (2026-12-22) with `cargo run --release -p ferrobase-data --example audit_cost` (`crates/ferrobase-data/examples/audit_cost.rs`).

The setup:

- A collection of 12 fields with 1000 records.
- 10 000 updates of one bool field, each one `Database::system_write`, after 2000 warm-up updates.
- Two modes, each with its own file database in a temp dir (WAL, `synchronous = NORMAL`, as the server): no registration, and a registration of 7 fields that include the bool field. In the second mode, each update captures the old row and inserts one audit row.
- The trim: one age step of the trim timer (`audit::trim_step`, 1000 deletes, captured) through `system_write`, on the 13 000 audit rows of the second mode.

### 8.1 First measurement

The results of three runs at commit 759a4b42 (the load average of brokkr was 3.1, 3.1 and 4.3 at the start of the runs):

| Run | Mean, no audit | Mean, audit | Mean difference | p99, no audit | p99, audit | p99 difference | Trim step of 1000 rows (mean, max) |
|---|---|---|---|---|---|---|---|
| 1 | 304 µs | 508 µs | +205 µs (+67 %) | 350 µs | 755 µs | +406 µs | 17.7 ms, 28.9 ms |
| 2 | 321 µs | 513 µs | +193 µs (+60 %) | 384 µs | 752 µs | +368 µs | 17.1 ms, 21.9 ms |
| 3 | 320 µs | 510 µs | +189 µs (+59 %) | 383 µs | 715 µs | +333 µs | 17.4 ms, 22.4 ms |

### 8.2 Where the time goes

Temporary timers in the writer (not committed) measured each part of the additional time of one update with an audit row. The values are means over 10 000 updates, at a load average of 9 to 23, so each value is approximate:

| Part | Time |
|---|---|
| `capture::audit_changes` (the merge of the captured changes, and the conversion of the old and the new row) | 13 µs |
| `row_of` (the comparison of the 7 fields, and the JSON values of `changes`) | 6 µs |
| `serde_json::to_string` of `changes` | 0.5 µs |
| The prepare of the audit insert (not cached, under the pass) | 25 µs |
| The audit insert (the row, the primary key and 4 indexes, the CHECK constraints, and the capture of the row) | 35 µs |
| The stamp of the audit row: the read of a tombstone of its id (prepared again, because a system write empties the statement cache) | 22 µs |
| The stamp of the audit row: the prepare and the run of its `UPDATE` of `_seq` and `_version` (the row and the `_seq` index again, and a second capture) | 26 µs |
| The commit: more pages go into the WAL (the table, the primary key and 4 indexes) | 30 to 45 µs |
| Other (the loop of the stamp, `check_actor` with no actor, the writer around `finish_batch`) | approximately 10 µs |

The `UPDATE` and the tombstone read of the stamp were waste: the audit writer knows the `_seq` of the commit and can read the tombstone in its insert.

### 8.3 The change

- The audit insert writes the final `_seq` (the number of the commit) and the final `_version` at once. The `_version` comes from a subquery in the same statement: one above the version of a tombstone of the same id in `audit`, else 1. When the batch did not delete the same id first, this is the value that the stamp gives a row of a raw insert (test `an_audit_row_gets_the_number_of_its_commit_and_a_version_above_a_tombstone_of_its_id`).
- The stamp does not touch an audit row that has the number of the commit, unless the batch deleted the same id first. Only the core writes `audit` (the authorizer refuses all other writes), and no core path inserts or updates an audit row with the number of the commit except the audit writer. So such a row is always one that the audit writer inserted in this commit.
- The subquery reads only `_tombstones`, and the stamp writes the tombstones of the batch after the audit writer. So, for an id that the batch deleted first, the stamp gives the row its `_seq` and `_version` as for a raw insert: one above the version of the delete. An audit row without the number of the commit also gets them from the stamp (tests in `stamp.rs`).
- The insert is prepared once for all the audit rows of a commit, not once for each row. It stays outside the statement cache.

The security of the write does not change: the same fixed statements run under the same pass, and no statement prepared under the pass goes into a cache.

### 8.4 Measurement after the change

The before binary (commit 410f2ec6) and the after binary (commit f10b311e) ran one after the other, in pairs, so that each pair had the same load. The results of three pairs (the load average of brokkr is at the start of each run, before / after):

| Pair | Load | Mean, audit, before | Mean, audit, after | Mean difference to no audit, after | p99, audit, before | p99, audit, after | Trim step, after (mean, max) |
|---|---|---|---|---|---|---|---|
| 1 | 6.5 / 5.7 | 769 µs (noise) | 457 µs | +145 µs (+47 %) | 1860 µs | 641 µs | 17.9 ms, 23.0 ms |
| 2 | 5.2 / 4.7 | 492 µs | 457 µs | +144 µs (+46 %) | 679 µs | 640 µs | 17.5 ms, 22.1 ms |
| 3 | 4.1 / 3.8 | 499 µs | 485 µs | +185 µs (+62 %) | 681 µs | 724 µs | 18.3 ms, 23.8 ms |

The mean with no audit was 300 to 318 µs in all runs. In 4 more pairs at a load of 4 to 5.6, the mean with audit was lower after the change in each pair (the quietest pair: 510 µs before, 458 µs after).

So:

- A registration now adds approximately 0.15 ms to each update of a registered collection (before: approximately 0.19 ms): approximately 45 % of the time of a write of one row.
- The p99 increases by 0.24 to 0.36 ms (before: 0.33 to 0.41 ms). The p99 is noisy at these loads, so this result is not certain.
- One trim step holds the writer for approximately 18 ms (24 ms at most). The trim deletes 1000 rows in each step, so it does not hold the writer for a long time.
- An update of a collection with no registration costs no measurable time more when another collection of the database has a registration (the next table).

A third mode of the example updates `bench/items` while only `bench/peers`, a second collection with the same 12 fields, has the registration of 7 fields. The results of three runs on commit 469726511 (the load average of brokkr was 13.2, 13.9 and 15.3 at the start of the runs; each run does the three modes one after the other):

| Run | Load | Mean, no audit | Mean, other collection registered | Mean difference | p99, no audit | p99, other collection registered | Audit rows written |
|---|---|---|---|---|---|---|---|
| 1 | 13.2 | 310 µs | 286 µs | −24 µs (−7.7 %) | 484 µs | 341 µs | 0 |
| 2 | 13.9 | 303 µs | 292 µs | −10 µs (−3.4 %) | 360 µs | 417 µs | 0 |
| 3 | 15.3 | 302 µs | 326 µs | +24 µs (+8.0 %) | 483 µs | 616 µs | 0 |

The differences go in the two directions and are in the noise of this load. So an unregistered collection pays no measurable cost: the audit writer of its commit looks only for the captured changes of the registered collection, and finds none. In the same runs, the mode with the registration on the updated collection gave +185 to +198 µs; that is more than in the pairs above, because the load was higher.

### 8.5 What stays, and why

- The prepare of the audit insert (approximately 25 µs). A statement that the writer keeps for all commits would remove it. But a `rusqlite::Statement` borrows its `Connection`, and the writer takes the connection as `&mut` for each transaction. To keep a statement, the writer must begin its transactions in a different way, or use `unsafe`, which is forbidden. A shared cache is not safe: other code that prepares the same text would get a statement that has the write right of the pass. Also, each system write empties the statement cache.
- The indexes. Each has a query: (`collection`, `record`, `at`) the reads of the history of a record and the per-record cap; (`collection`, `parent`, `at`) the reads of the history by parent; (`at`) the age trim; (`_seq`) the sync reads and the page of the cap. The primary key on `id` is the key of all collections. A `WITHOUT ROWID` table would remove one b-tree, but the cap uses the rowid in its watermark.
- `audit_changes` converts all fields of the old and the new row, not only the registered fields. A conversion of only the registered fields would save some microseconds, but then a field that is not registered and cannot be read would not fail the commit. That changes the fail-closed rule (D2), so it stays.

## 9. Open items

- Mail drafts: the owner ruled (2026-12-22) that drafts are shared, as in TinyCld: each writer of the mailbox reads and edits a draft, and each reader sees it. So the history of a deleted draft, readable through the parent (the mailbox), is not a leak. A separate mail lane changes the draft rules.
- Mail-6 (IMAP STORE, MOVE, COPY, EXPUNGE): each write that the user of an IMAP connection causes passes that user as the actor (`delete_message` requires one). Before it calls `delete_message`, mail-6 checks the user's right to delete in that mailbox, because `delete_message` writes with system authority.
- Later: keep the audit history across a collection rename. Today a rename deletes the rows of the old name (ruling 16, fail closed). To move the rows to the new name, the migration generator must record the rename in the migration (for example a file step, as for the rename of a `file` field), so that the runner knows the old and the new name. Then the runner can update `collection` in the same transaction.
- Later: a core migration that changes or rebuilds `audit`. The `read_only_layer` refuses each write of `audit`, also the DDL of a later core migration. Before such a migration can run, core must have an entry point that gives that migration a pass.
- Later: a table drop in an up Rust `DataStep`. This step runs after the snapshot diff, so a table drop in it does not delete the audit rows of the collection. No production Rust `DataStep` exists today. A JS step cannot run DDL.

## 10. Security rules

- No path but the core writes `audit` (4.4).
- No field with a read rule is ever recorded (3.3).
- The read rule fails closed: an unknown collection, a deleted record with no parent, and a collection that is no longer registered give no access except to a superuser.
- Access is decided by the current rule, not by the rule at the time of the change. A user who joins a mailbox reads the history from before the join; a user who leaves reads none of it.
- Members of a shared mailbox read each other's read times. This is the feature.
- The rows of a removed package or of a dropped collection go with it (section 7), so a later collection of the same name never shows them.

## 11. Decisions after the plan

Rulings 1 to 14 are in the plan. The build added these (cost if wrong in brackets):

- Ruling 15: a package migration that drops a collection deletes its audit rows in the same transaction. Else a later collection of the same name shows the old rows under its new read rule. (The history of a dropped collection is lost. Only a superuser could read those rows, and nobody could connect them to a live record.)
- Ruling 16: a collection rename deletes the audit rows of the old name. The runner cannot tell a rename from a drop and an add, so it fails closed. (A renamed collection loses its history. To keep it, the generator must record the rename; see section 9.)
