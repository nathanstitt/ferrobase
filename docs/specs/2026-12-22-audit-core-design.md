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
- Events that are not record writes (TinyCld `audit.Log`: MFA, backups). The auth events of part 1c (`_auth_events`) keep that role. Section 12.5 adds events of server code to `audit`; the auth events stay in `_auth_events`.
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

Section 12 adds two members: `redact: &'static [&'static str]` (12.3) and `readers: AuditReaders` (12.2). Each literal names all five.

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

Section 12 changes these checks:

- `fields` and `redact` together name 1 to 64 fields. A field cannot be in both lists. A field of `redact` may have a field read rule, because a row holds only the marker (12.3).
- `parent` is refused when it is in `redact`, or when it has a field read rule. Each reader of a row reads its `parent` column (12.3, ruling L4).
- A JS entry of a wrong shape (an unknown member, a member of a wrong type, a `readers` that is not `rule` or `managers`) refuses the bundle with `registry_value`, as each other shape fault of a registry entry. `audit_registration` stays the code of the checks against the schema.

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

Section 12 changes this table (12.4, ruling R-S1: 0008 is edited in place):

- `op` can also be `event`.
- `collection`, `record` and `changes` can be null. An event has no `changes`, and it can have no collection and no record.
- New columns: `kind` (text, null), `detail` (json, null) and `package` (text, null). They are set only for an event.
- The indexes are `(collection, record, at)`, `(collection, parent, at)`, `(at, _seq, collection, op)`, `(collection, at, _seq, id, op)`, `(actor, at, _seq, collection)` and `(kind, at, _seq)`, with the system index on `_seq`. `(at, _seq, collection, op)` replaces `(at)`: the age trim reads it too.

### 4.2 When a row is written

- In `finish_batch` (`crates/ferrobase-data/src/database.rs:2835`), after `files::refs::settle` and before `stamp`. The `beforeCommit` hooks, `also` and the impersonation mark run in the callers before `finish_batch`, and the "no net change" exits too, so an audit row never makes a commit by itself. The row gets `_seq` from the same commit and reaches subscribers with it. All four commit paths go through `finish_batch`: record batches (`write_batch`, `database.rs:2767`), system and package writes (`system_batch`, `database.rs:3061`), JS transactions (`tx.rs:588`), and raw SQL (`run_sql_command`, `raw_sql.rs:1130`).
- The rows come from the captured changes of the transaction (the preupdate hook). So raw SQL writes and cascades from foreign keys are recorded too. Before the commit, the capture gives `Capture::all`/`changes_of`, the private `merge`, and `record_changes` (`capture.rs:478`, which drops raw-SQL changes and so cannot be used); `to_changes` runs only in `publish` after the commit. A new `capture::audit_changes` (merge of one table with no `by_record` filter, rows converted with `to_row`) gives the pre-commit view. The audit inserts run under `Capture::raw_mark`, so no hook sees them as record changes.
- One row per record per commit: several changes of one record in one transaction merge (old of the first, new of the last). A create and a delete of one record in one transaction write no row.
- An update that changes no registered field writes no row. A batch with no net change writes no row.
- A value of more than 1 KiB of JSON is stored as `{"_truncated": <bytes>}`.

Section 12 changes this part (12.5): an event of server code joins the commit of its transaction, or makes a commit of its own. So an event alone makes a commit (`WriteCommand::is_empty` and `jobs::commits` count the events), and "an audit row never makes a commit by itself" holds only for the record rows. The events of a commit are written after its record rows, with the same `_seq`, `at` and actor. A redacted field writes the marker in place of its values (12.3).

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

Section 12 changes the rule (12.2, 12.5):

- Each record branch and each parent branch has `op IS NOT 'event'`. So the readers of a record never read an event.
- For a registered collection `c` with `readers: managers`: `collection = c` and the user is a manager. The manager roles are bound values (ruling R-D1). With no manager role, there is no manager branch.
- For events with no collection: `op IS 'event' AND collection IS NULL` and the user is a manager.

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

Section 12 changes retention (12.5): the age trim removes events too. The cap by `(collection, record)` skips the rows with a null record. An event with a record counts in the cap of that record, with its record rows (ruling L5).

## 7. Package removal

- Uninstall: `uninstall_on` (`crates/ferrobase-data/src/uninstall.rs`) deletes the `audit` rows of the package by its address range (`collection` from `<package>/` up to `<package>0`), in the uninstall transaction. So the rows of a collection that an earlier version of the package dropped go too. `owned_on` counts them in `Owned::core_rows`. The uninstall runs with the capture off, so the deletes reach no subscriber as changes. When the delete removes a row, the uninstall raises (`raise_unstamped`): the sequence number and each horizon move up, so a cursor from before the uninstall gets a full read and drops the rows.
- A dropped collection (ruling 15): a package migration that drops the table of a collection deletes the `audit` rows of that collection in the migration transaction (`uninstall::delete_audit_rows_on`), and the transaction raises when it removed a row. This applies to an up step, a down step and an operation. Without it, a later version that adds a collection with the same name would show the old rows under its new read rule. A rebuild that keeps the name (a table copy) keeps the rows.
- A renamed collection (ruling 16): the migration runner cannot tell a rename from a drop and an add, so a rename deletes the rows of the old name, as a drop does (fail closed). The renamed collection starts with no history. Section 9 has the later item.
- Section 12 changes the uninstall (ruling R3): it also deletes the rows whose `package` is the package. So the events of the package go too, also an event with no collection. This delete has no index (a scan; ruling L8).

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

Section 12 adds these rules:

- A redacted field never writes its value, its nullness or its length into `changes` (12.3).
- A `parent` that is redacted or has a field read rule is refused (12.3).
- An event never passes a record branch or a parent branch of `_auditTarget` (12.5).
- A manager reads only the collections with `readers: managers`, and the events with no collection or of such a collection (12.2).
- The read API checks its reader in the read transaction of the page. A disabled or deleted user is refused, and a role change counts at once (12.6).
- The read API refuses an API token. `ctx.db` of a route also refuses each session kind that is not `user` or `impersonation`; `db.as(user)` and a Rust handle read with the kind `server` (12.6).
- The refusal of an API token covers each read path of `audit`, not only the read API. The manager branches and the superuser branch of `_auditTarget` have a bound term on the session kind, so a token gets no row through them on sync, `db.get`, `db.find` and `db.read`. A token reads only the rows that a record branch or a parent branch gives it (12.6).
- No client message sets `kind`, `detail`, `package` or `actor`. A package cannot name the collection of another package in an event (12.5).
- A cursor that does not parse is refused (`audit_cursor`). It is never SQL.

## 11. Decisions after the plan

Rulings 1 to 14 are in the plan. The build added these (cost if wrong in brackets):

- Ruling 15: a package migration that drops a collection deletes its audit rows in the same transaction. Else a later collection of the same name shows the old rows under its new read rule. (The history of a dropped collection is lost. Only a superuser could read those rows, and nobody could connect them to a live record.)
- Ruling 16: a collection rename deletes the audit rows of the old name. The runner cannot tell a rename from a drop and an add, so it fails closed. (A renamed collection loses its history. To keep it, the generator must record the rename; see section 9.)

## 12. The read side

Status: built, 2026-12-23. Lane audit-read. Plan: `docs/plans/2026-12-23-audit-read.md`.

This part adds who reads the rows besides the readers of a record (`readers`), fields that record a change with no value (`redact`), events of server code, and a read API in pages for server code. The README part "The audit log" is the user guide.

### 12.1 What changes

- A registration has two new members: `readers` (`rule` or `managers`) and `redact` (a list of fields).
- The table `audit` gets three columns, `op` `event`, nullable columns and new indexes (12.4). Migration 0008 is edited in place (ruling R-S1).
- Server code writes events: `db.audit.event` (JS) and `PackageData::audit_event` (Rust) (12.5).
- Server code reads pages: `db.auditLog` (JS) and `PackageData::audit_log` (Rust) (12.6).
- The schema rule of indexes lets `_seq` have fields after it (12.4).

### 12.2 Readers

- `readers: rule` is the default: the readers of the record (sections 5.1 and 5.2), and a superuser.
- `readers: managers` adds each manager, for each row of the collection, also after the delete of the record and its parent.
- A manager is a user whose role is in `auth.managerRoles` and in `auth.roles`. This is `manage::is_manager`, the one definition (ruling R-D1). The config refuses a manager role that is not in `auth.roles` (`settings.rs`). So the case "in `managerRoles` but not in `auth.roles`" cannot occur. A test shows that a stored role in neither list is not a manager.
- In `_auditTarget`, the manager roles are bound values. With no manager role, there is no manager branch.
- A manager also reads the events with no collection, and the events of a `managers` collection.
- A wrong shape of `readers` (and of `redact`) refuses the JS bundle with `registry_value`, as each other shape fault of a registry entry. The checks against the schema keep `audit_registration`.

### 12.3 Redact

- A field of `redact` records that it changed, and when, but not its value. The old and the new value are each the marker `{"_redacted":true}`, so the entry of `changes` is `[{"_redacted":true},{"_redacted":true}]`.
- A create and a delete write the marker for each redacted field. An update writes it only for a redacted field that changed.
- The marker is the same for each value, so it hides the value, its length and its nullness (ruling R4).
- A redacted field may have a field read rule: a row never holds its value.
- `fields` and `redact` together name 1 to 64 fields. A field cannot be in both.
- A `parent` that is redacted is refused. A `parent` that has a field read rule is refused too, because each reader of a row reads its `parent` column (ruling L4). This leak was in the code since #130 for a parent with a read rule.

### 12.4 The table form and the index rule

| Field | Change |
|---|---|
| `op` | `create`, `update`, `delete` or `event` |
| `collection` | Now null for an event with no collection |
| `record` | Now null for an event with no record |
| `changes` | Now null for an event |
| `kind` | New. Text, null. The kind of an event |
| `detail` | New. JSON, null. The object of an event |
| `package` | New. Text, null. The package of the code that wrote an event; null for the core (ruling R3) |

Indexes (each read of 12.6 names its index with `INDEXED BY`):

| Index | Reads |
|---|---|
| `(collection, record, at)` | The history of one record, and the cap of a record |
| `(collection, parent, at)` | The history under one parent |
| `(at, _seq, collection, op)` | A page through the time, and the age trim. `collection` and `op` cover the terms of a list and of ops |
| `(collection, at, _seq, id, op)` | A page of one collection. `id` completes the key of a page; `op` covers the term of ops |
| `(actor, at, _seq, collection)` | A page of one actor. `collection` covers the term of a list |
| `(kind, at, _seq)` | A page of event kinds. A kind that few rows have must not read each row |

The order key is `(at, _seq, id)` (ruling R1). The covering fields are ruling L2.

The index rule of the schema (all collections, ruling L1):

- `_seq` is not the first field. The system index `ix_<table>:_seq` reads by `_seq` alone.
- An index with `_seq` is not unique. The rows of one commit share `_seq`.
- `_seq` occurs once. `id` can come only right after `_seq`, or last in an index with no `_seq`.
- Fields can come after `_seq`. They are covering fields, never keys. Each one has the checks of each field of an index.

The README part "Indexes" has the user form of the rule.

### 12.5 Events

- An event is one row with `op` `event`. It gets the `at`, the `_seq` and the actor of its commit. `parent` and `changes` are null (ruling L6).
- `kind` matches `^[a-z][a-z0-9_.-]{0,63}$`. `detail` is a JSON object of at most 1 KiB of JSON text. `record` is 1 to 255 bytes and needs `collection`.
- `collection` takes the short name of an own collection. The full address of an own collection is accepted too. A collection of another package, and a core collection, are refused.
- A commit holds at most 64 events.
- The error code is `audit_event`. Nothing is written.
- An event joins the commit of its transaction, or makes a commit of its own. An events-only batch is a commit.
- Hooks (`before`, `beforeCommit`) and guards refuse an event with `unavailable_here`: an event joins no savepoint.
- In a job run, an event outside `db.transaction` takes the next write key of the run, as a record write does. So a run again does not write it two times (ruling L7). A different event at the same order number is a divergence, and the event replaces the key of that number in its commit (G130).
- An event with a record counts in the cap of that record (ruling L5).
- Read: a superuser reads each event. A manager reads an event with no collection or of a `managers` collection. Each record branch and parent branch of `_auditTarget` has `op IS NOT 'event'`, so the readers of a record never read an event.
- JS: `db.audit.event(event)` on the module's `db`, `db.withActor(u)`, `ctx.admin.db` and their transaction handles. It gives `Promise<void>`. `db.as(u)` and `ctx.db` of a route do not have it.
- Rust: `PackageData::audit_event(AuditEventInput)` gives `Result<(), DataError>`. The data layer `Database::write_events` gives the `_seq`; the package API does not pass it on.

### 12.6 The read API

- The API is on the db handles: `db.auditLog(query)` in JS, and `PackageData::audit_log(&AuditQuery)` in Rust (ruling R2). There is no `ctx.audit`.
- The order is `at DESC, _seq DESC, id DESC`. The cursor is `(at, _seq, id)` of the last row of a page, and its text is opaque. A cursor that does not parse is `audit_cursor`. It is never SQL.
- The limit is 1 to 200, with the default 50. A query names at most 64 collections, at most 64 kinds and at most 4 ops. Each other bad value is `audit_query`. An unknown collection is `unknown_collection`.
- Who reads what:
  - full authority (the module's `db`, `ctx.admin.db`, a `system()` handle) reads all rows;
  - a superuser reads all rows;
  - a manager reads the rows of each `managers` collection, and the events with no collection. A collection of the query that the manager does not read gives no row;
  - each other user gets `forbidden`.
- `db.as(id)` (and a Rust handle of `as_user`) names a user and no session. The server reads that `users` row live, in the read transaction of the page. A disabled or deleted user is `forbidden`, and a role change counts at once.
- `ctx.db` of a route, and a Rust handle of a route caller, also refuse an API token caller and each session kind that is not `user` or `impersonation` (`forbidden`), as `ctx.auth.events` does.
- The rule path uses the same list (`SessionKindValue::AUDIT_READERS`: `user`, `impersonation`, and `server` for `db.as`). Each manager branch and the superuser branch of `_auditTarget` has the term `(? IN (?, ?, ?))`, with the session kind and the list bound. So an API token of a manager or of a superuser gets no row through those branches on sync, `db.get`, `db.find` and `db.read`. It reads only the rows that a record branch or a parent branch gives it. A read of full authority uses no session and does not change.
- In a route, `ctx.db.auditLog` and `ctx.admin.db.auditLog` read the caller again first (`session_ended`, `server_busy`).
- The plan of a read:
  - a record: `(collection, record, at)`;
  - kinds: one statement for each kind on `(kind, at, _seq)`; the collections and the manager view are a residual term;
  - an actor: `(actor, at, _seq, collection)`; the list is a term on the covering field;
  - 1 or 2 collections (`MERGE_MAX = 2`): one statement for each, on `(collection, at, _seq, id, op)`, merged;
  - more collections, or a manager: `COUNT_TOP` counts, from the index only, the rows that pass in the newest `WIDE_SCAN = 5000` rows. With a page there, `READ_ALL` reads through the time. Else the rows are sparse, and `READ_IN` reads all rows of the list (ruling L3);
  - else `(at, _seq, collection, op)`.
- The worst case of the actor filter is an actor with many rows and few rows in the asked collections. The read walks the index entries of that actor to the end of the range, but it takes `collection` from the index and reads no row. In the bench (an actor with about 6000 rows), a page took 1.4 to 2.2 ms with 14 rows in the collection, and 1.4 to 1.5 ms with 0 rows. Before the covering field, it took 15 to 21 ms. The bound grows with the rows of one actor in `audit.keepDays`.

### 12.7 The actor kinds

| Write | `actor_kind` | `actor` |
|---|---|---|
| A caller with a session of a sign-in | `user` | the caller |
| A caller with an API token | `user` | the user of the token |
| A caller with an app password | `user` | the user |
| A session that a package made for a user (G10, PR #134) | `user` | the user. No mark of the package |
| An impersonated write | `user` | the target |
| `db.withActor(u)`, `PackageData::with_actor(u)` | `user` | `u` |
| A job or a cron run, also with `db.as(u)` | `job` | null (ruling R-J) |
| An `after` hook, a seed, a full-authority `PackageData` with no `with_actor` | `system` | null |
| The CLI (the control socket) | `cli` | null |
| An admin HTTP op of a superuser | `system` | null |

A job that writes with `db.as(u)` records `job`. This is not a defect: the job did the write, and `db.as` sets the rules, not the actor. For a write that must name a user, use `db.withActor(u)`.

### 12.8 Cost

**Reads.** `crates/ferrobase-data/examples/audit_read_bench.rs`, release, on brokkr, at commit `ac015da6b`. 1 000 000 rows: 950 000 record rows in 20 collections (5 of them `managers`) and 50 000 events (half with no collection), from 200 actors and the system. 200 timed reads of each page after 20 warm-up reads; page size 50. Load average at the start of the runs: 2.8, 96.6 and 31.7. The values are the mean ms of a page: page 1 / page 100.

| Form | Run 1 | Run 2 | Run 3 | Rows |
|---|---|---|---|---|
| no filter | 0.35 / 0.35 | 0.38 / 0.38 | 0.35 / 0.35 | 50 |
| actor | 0.41 / 0.41 | 0.43 / 0.43 | 0.40 / 0.41 | 50 |
| rare actor | 0.42 | 0.46 | 0.42 | 50 |
| 1 collection | 0.33 / 0.33 | 0.36 / 0.75 | 0.32 / 0.32 | 50 |
| 2 collections | 0.46 / 0.46 | 0.47 / 0.48 | 0.53 / 0.46 | 50 |
| 3 collections | 0.65 / 0.65 | 0.68 / 0.67 | 0.64 / 0.66 | 50 |
| 8 collections | 0.56 / 0.56 | 0.58 / 0.58 | 0.57 / 0.68 | 50 |
| 16 collections | 0.53 / 0.53 | 0.56 / 0.56 | 0.53 / 0.53 | 50 |
| 20 collections | 0.52 / 0.53 | 0.53 / 0.56 | 0.52 / 0.54 | 50 |
| rare actor + 3 collections | 0.28 | 0.30 | 0.28 | 15 |
| dense actor + other collection | 1.60 | 2.18 | 1.57 | 14 |
| actor + other collection | 1.41 | 1.51 | 1.39 | 0 |
| record | 0.43 / 0.43 | 0.46 / 0.45 | 0.45 / 0.45 | 50 |
| actor + collection | 0.44 | 0.46 | 0.44 | 50 |
| ops delete | 0.50 / 0.51 | 0.53 / 0.53 | 0.52 / 0.52 | 50 |
| kinds (2) | 0.68 / 0.68 | 0.72 / 0.70 | 0.70 / 0.70 | 50 |
| kind (rare) | 0.45 | 0.47 | 0.46 | 50 |
| actor + kind | 0.43 | 0.44 | 0.44 | 50 |
| from/to | 0.36 / 0.36 | 0.37 / 0.91 | 0.37 / 0.37 | 50 |
| managers | 0.60 / 0.60 | 0.60 / 0.61 | 0.62 / 0.61 | 50 |
| managers + kinds | 0.49 | 0.48 | 0.49 | 50 |
| managers + 1 collection | 0.34 / 0.34 | 0.35 / 0.34 | 0.36 / 0.36 | 50 |
| managers + rare actor | 0.36 | 0.36 | 0.38 | 28 |
| managers + actor | 1.51 | 1.53 | 1.52 | 0 |
| 64 collections | 0.57 / 0.61 | 0.62 / 0.67 | 0.63 / 0.68 | 50 |
| 64 collections + rare actor | 0.50 | 0.57 | 0.58 | 48 |
| 64 collections + kinds | 0.55 | 0.61 | 0.61 | 50 |
| managers (64) | 0.62 / 0.57 | 0.67 / 0.62 | 0.67 / 0.64 | 50 |
| managers (64) + rare actor | 0.51 | 0.56 | 0.58 | 50 |
| managers (64) + actor | 0.50 | 0.54 | 0.55 | 50 |
| managers (64) + ops | 1.51 / 1.47 | 2.35 / 1.58 | 1.65 / 1.62 | 50 |

Sparse databases (the range of the mean ms over the runs):

| Form | 300 rare, 1 878 rows | 64 rare, 1 in 110 (9 091, read all) | 64 rare, 1 in 90 (11 111, through the time) |
|---|---|---|---|
| 2 rare collections | 0.31-0.34 | 0.49-0.53 | 0.48 |
| 3 rare collections | 1.92-2.18 | 2.03-2.18 | 1.98-2.01 |
| 16 rare collections | 2.31-2.59 | 2.31-2.53 | 2.28-2.30 |
| 64 rare collections | 2.63-3.04 | 2.67-2.99 | 3.87-3.91 |
| 64 rare collections + actor | 1.98-2.20 | 1.86-2.14 | 1.89-1.93 |
| 64 rare collections + ops | 2.79-3.09 | 4.86-5.47 | 5.32-5.36 |
| managers (rare) | 2.70-3.07 | 1.76-1.92 | 1.73-1.75 |
| managers (rare) + actor | 2.66-3.16 | 1.98-2.14 | 1.96-2.01 |
| managers (rare) + ops | 3.98-4.70 | 4.81-5.38 | 5.30-5.34 |

The highest mean is 5.47 ms and the worst single read is 6.3 ms (a p99). Each form meets the target of 10 ms for each page at 1 000 000 rows.

**Writes.** `crates/ferrobase-data/examples/audit_cost.rs` (section 8), release, on brokkr, 2026-12-23. Base: `a45873a48` (origin/main before this lane: the old 0008 with 3 indexes and the system `_seq` index). After: `88e388b51` (the 6 indexes of 12.4 and the system `_seq` index). Each example holds the audit schema of its commit. Both have the same three modes. The two binaries ran one after the other in each pair. Pairs 1 to 3 ran the base first, and pairs 4 to 6 ran the after binary first. The load is the 1-minute load average at the start of each run (base / after). The values are means in µs, except the p99 (µs) and the trim (the mean ms of one step of 1000 deletes).

| Pair | Load | No audit, base / after | Audit 7 fields, base / after | Change | Audit p99, base / after | Other collection, base / after | Trim, base / after |
|---|---|---|---|---|---|---|---|
| 1 | 7.1 / 45.5 | 284.0 / 288.8 | 459.8 / 490.2 | +30.4 | 702.9 / 768.4 | 282.2 / 287.4 | 19.51 / 26.70 |
| 2 | 78.9 / 120.1 | 283.2 / 324.7 | 459.4 / 596.5 | +137.1 | 711.5 / 1574.0 | 294.5 / 365.4 | 22.35 / 22.63 |
| 3 | 113.9 / 89.1 | 320.1 / 303.5 | 460.3 / 508.4 | +48.1 | 616.0 / 744.4 | 332.4 / 326.0 | 17.67 / 23.93 |
| 4 | 4.6 / 3.7 | 314.8 / 316.1 | 581.5 / 506.2 | -75.3 | 1090.4 / 774.0 | 368.4 / 320.9 | 21.09 / 24.65 |
| 5 | 5.3 / 4.6 | 349.0 / 358.1 | 612.0 / 596.9 | -15.1 | 1229.6 / 1248.9 | 356.5 / 356.9 | 21.14 / 26.79 |
| 6 | 5.5 / 5.4 | 306.1 / 363.4 | 471.2 / 611.3 | +140.1 | 704.6 / 1215.8 | 318.1 / 404.1 | 18.81 / 23.65 |

- The audited write changes by -75 to +140 µs. The median of the six pairs is +39 µs (about +8 %). The spread is larger than the change, so this result is not certain. The base runs of pairs 1 to 3 give 460 µs, and the after runs of pairs 1 and 3 give 490 and 508 µs: about +30 to +50 µs.
- A write of a collection with no registration shows no change above the noise.
- The trim step is slower in each pair: +0.3 to +7.2 ms, with a median of +5.2 ms (about +25 %). Each delete now changes 7 indexes of `audit` in place of 4. One step still holds the writer for less than 36 ms.
- Pair 2 ran at a load of 79 to 120. Its after run is noise: its mode with no audit is also +41 µs.

### 12.9 Rulings

The cost if wrong is in brackets.

- R-S1: no new migration for the core. 0008 is edited in place (through `client/src/schema.ts` and the generator), and the pin in `crates/ferrobase/tests/migration_pins.rs` says that 0008 is not released. A dev database that applied the old 0008 must be made again: the start refuses it with `changed_checksum`, and the reads name indexes that it does not have. (A user of a dev database must delete it. Nothing is released, so no production database has the old 0008.)
- R-D1: a manager is exactly `manage::is_manager`: the role is in `auth.managerRoles` and in `auth.roles`. One definition for the read rule, the read API and the events. In the rule the roles are bound values. (If the config check that `managerRoles` is a subset of `auth.roles` goes away, the core `$managerRoles` marker, which holds the raw `managerRoles`, and `is_manager` differ.)
- R-J: a job that writes with `db.as(user)` records `actor_kind` `job`. `db.as` sets the rules, not the actor. `db.withActor(u)` names a user. (A reader expects the user, and sees `job`.)
- R1 (changed by the controller): the order is `(at DESC, _seq DESC, id DESC)`, and the cursor is `(at, _seq, id)`. The ULIDs of one ms have no order. `id` breaks ties only inside one commit, because the rows of one commit share `at` and `_seq`. (None known. With `(at, _seq)` only, a page boundary inside one commit would skip rows.)
- R2: the read API is on the db handles, not on a new `ctx.audit`. (An API rename.)
- R3: an event row has a `package` column, so the uninstall removes the events of the package. (One more column.)
- R4: the redacted marker also hides whether a value is null. (None known.)
- L1: an index may name `_seq` with fields after it, in a plain index: never first, never unique, never twice. `id` comes only right after `_seq`, or last. The covering indexes need it. The old rule is a subset. (A wider schema rule for all packages.)
- L2: the covering indexes `(actor, at, _seq, collection)`, `(at, _seq, collection, op)` and `(collection, at, _seq, id, op)`, in place of new indexes. A dense actor with a rare collection went from 15-21 ms to 1.4-2.2 ms. The index `(kind, at, _seq)` is in 0008 too: a filter of kinds took 182 ms for each page without it. (One more index for each audit row write, and wider entries; see the trim in 12.8.)
- L3: `MERGE_MAX = 2` and `WIDE_SCAN = 5000`, by measurement. One statement for each collection is faster up to 2 collections; from 3, one statement for the list is faster. With 10 000 the dense count cost 3-4 ms for each read; with 5000 and the early stop, about 0.1 ms. (A slower page in the forms that the bench does not have; see 12.11.)
- L4: a `parent` that is redacted, or that has a field read rule, is refused. Each reader of a row reads its `parent` column. (A package with a relation that a rule hides cannot use it as a parent.)
- L5: an event with a record shares the cap of that record. (Many events of one record push out the record history.)
- L6: an event never has a `parent`. The parent field belongs to the record rows. The term `op IS NOT 'event'` in the record and parent branches stays as a second defense. (None known.)
- L7: in a job, an event outside a transaction takes the write key of the run. So a run again does not write it two times. (None known.)
- L8: the uninstall delete by `package` has no index. It is a rare operation, and a scan is accepted. (A slower uninstall at 1 000 000 rows and more.)

### 12.10 Changes to earlier sections

- 2: events of server code are now in `audit`. The auth events stay in `_auth_events`.
- 3.1: `AuditDecl` has `redact` and `readers`.
- 3.3: the checks of `redact`, of a redacted parent and of a parent with a read rule; `registry_value` for a wrong shape.
- 4.1: the new columns, the nullable columns, `op` `event`, and the indexes of 12.4.
- 4.2: an event alone makes a commit; a redacted field writes the marker.
- 5.1: the manager branches, and `op IS NOT 'event'` in the record and parent branches.
- 6: the age trim covers events; the cap skips a null record; an event with a record shares the cap.
- 7: the uninstall also deletes by `package`.
- 10: the security rules of the read side.

Each of these sections has a short paragraph "Section 12 changes ..." at its place.

### 12.11 Limits and open items

- `COUNT_TOP` estimates the cost from the top of the range. Two forms have no good plan with these indexes: a list of collections with many rows of which few pass the ops, and a filter of ops with no list. The bench does not have them. An index that starts with `op` would fix them.
- The cost of `READ_IN` grows with the rows of the list. At 1 000 000 rows the fallback reads at most about 1 % of the rows. `WIDE_SCAN` is fixed, so in a larger range the bound grows with the range.
- The worst case of the actor filter grows with the rows of one actor in `audit.keepDays` (12.6).
- The reads name their indexes with `INDEXED BY`. A database whose indexes differ fails the read (it fails closed). See ruling R-S1.
- A sync subscription on `audit` still needs `collection _eq` a value. So a manager reads the events with no collection only through the read API.
