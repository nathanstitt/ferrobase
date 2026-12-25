# Plan: the read side of the audit log (lane audit-read)

Spec: `docs/specs/2026-12-22-audit-core-design.md` (the core audit log, merged in #130). This plan adds a new section 12 "The read side" to that spec (Task 6). The controller rulings of 2026-12-23 are binding; they are copied in "Rulings" below.

## Goal

TinyCld shows one audit log screen for the whole org to the owner and the admins (the users whose role is a manager role). These users often cannot read the records themselves. This plan adds:

1. A registration option `readers: 'managers'`.
2. A server read API over many audited collections, or all of them.
3. A registration option `redact: [...]`.
4. `audit.event(...)` from server code.

## Rulings (controller, 2026-12-23, binding)

- R-S1: no new pass for a core migration. Edit `crates/ferrobase/core/migrations/0008_audit.sql` in place (through `client/src/schema.ts` and the generator). Nothing is released, and the standing rule is: no backward compatibility, replace formats outright. Update the pin of 0008 in `crates/ferrobase/tests/migration_pins.rs` with a comment that 0008 is unreleased. A dev DB that applied the old 0008 must be made again; the PR text says so.
- R-D1: a "manager" is exactly what `manage::is_manager` means: the role is in `auth.managerRoles` AND in `auth.roles`. There is one definition everywhere: the read rule, the read API and the events. In the rule, the roles are bound values. Add a test with a role that is in `managerRoles` but not in `auth.roles`, if the config allows that.
- R-J: a job that writes with `db.as(user)` records `actor_kind = 'job'`. This is not a defect: the job did the write, and `db.as` sets the rules, not the actor. Document it, and point to `db.withActor(u)` for a write that must name a user.
- R1 (changed by the controller 2026-12-23): the read API orders by `(at DESC, _seq DESC, id DESC)`, and the cursor is `(at, _seq, id)`. ULID ids of one ms have no order; id breaks ties only inside one commit. Indexes `(at,_seq)`, `(collection,at,_seq)`, `(actor,at,_seq)`.
- R2: the read API is on the db handles, not on a new `ctx.audit`. Cost if wrong: an API rename.
- R3: an event row has a `package` column, so the uninstall removes the events of the package. Cost if wrong: one more column.
- R4: the redacted marker also hides whether a value is null. Cost if wrong: none known.
- Bench target: 10 ms or less for each page at 1M rows, on brokkr.

## Facts (fact pass, 2026-12-23, against origin/main a45873a48)

- `auth.managerRoles` is read at start only (`crates/ferrobase-auth/src/settings.rs:248`). The roles are in the schema text only, through the `$managerRoles` marker (`crates/ferrobase/src/core_package.rs:76`). `Schema` and rule-SQL `Context` (`rule_sql.rs:222`) do not hold them. `manage::is_manager` (`crates/ferrobase-auth/src/manage.rs:120`) is `pub(crate)`. Task 1 finds whether `auth.roles` is read at start or live. If it is live, the audit set must follow a change of it (see Task 1).
- `_user.role` comes from the session (authenticator.rs:154-193). A role change closes a sync socket (`session_changed`). A disabled user never authenticates. A deleted user is disabled and has role `''`.
- `audit` today (0008): `collection`, `record` and `changes` are NOT NULL. `op` CHECKs `create, update, delete`. Indexes: `(collection,record,at)`, `(collection,parent,at)`, `(at)`, `(_seq)`. Copies of the audit schema JSON: `crates/ferrobase-sync/src/test_support.rs:1193`, `crates/ferrobase-data/examples/audit_cost.rs:20`, `crates/ferrobase-data/tests/audit_registration.rs:19`, `crates/ferrobase-js/tests/audit_actor.rs:22`, `crates/ferrobase-data/tests/support/audit_fixture.rs`. Core migration tests: `crates/ferrobase/tests/core.rs:336-355` (the generator check, bless with `FERROBASE_BLESS=1`), `core.rs:44` (schema.ts against schema.compiled.json), and `migration_pins.rs`.
- Trim (`crates/ferrobase-data/src/audit.rs:248-370`): an age cut on `at`, and a cap by `(collection, record)`. `CAP_PAGE` reads `collection` and `record` as `String` (audit.rs:337), so a NULL breaks it.
- Uninstall (`crates/ferrobase-data/src/uninstall.rs:194, 288, 345`): `collection >= ? AND collection < ?`, and `collection = ?`.
- Server JS reads: `db.get` and `db.find` (`crates/ferrobase-js/src/primitives.rs:443-482`, `server_read.rs:211`, `MAX_FIND_ROWS` 10 000). They have no cursor. The global `db` has full authority, and `db.as(user)` has user authority (`primitives.rs:465`). Rust `PackageData` (`crates/ferrobase-packages/src/package_data.rs:397`): `get` and `find`. Its authority comes from the handle (`rust_package.rs:795-811`).
- The model to copy for a read API that checks its caller: `ctx.auth.events` (`client/src/server.d.ts:419-440`, `crates/ferrobase-js/src/auth_events.rs`, `crates/ferrobase/src/auth_events_service.rs`, `crates/ferrobase-auth/src/events_read.rs:108, 262` `event_reader_of_user`). It refuses an API token and a session kind other than `user` and `impersonation` (`auth_events.rs:173-178`).
- `at` is the writer clock once per batch (`database.rs:4661`). The ids are ULIDs of `at` (`jobs::new_job_id`); two ids in the same ms have no order. `_seq` is monotonic.
- A JS registry entry: `crates/ferrobase-js/src/audit.rs:33-63` (`MEMBERS`, unknown members are refused). The checks: `Registrations::check_with` → `check_audit` (`table.rs:320, 365, 400`) → data `check_registration` (`audit.rs:515`). Rust: `AuditDecl` (`crates/ferrobase-packages/src/rust.rs:123-132`, no `Default`, 15 literals) and its conversion (`rust.rs:598-608`).
- actor_kind (confirmed): an API token gives `user` and the user id. An app password (Basic) gives `user`. A package session (G10, PR #134, still open) gives `user` and the user id, with no package marker. A job with `db.as(u)` gives `job` (R-J). An after hook, a seed, and a full-authority `PackageData` without `with_actor` give `system`. The CLI gives `cli`. An admin HTTP op of a superuser gives `system`.

## Global constraints

- Every rule of `/Users/nas/code/ferrobase-control/lane-brief.md`, in particular:
  - TDD: the new test fails on an assertion first.
  - No sleeps or time bounds except HANG_GUARD. No fixed ports. No real network.
  - No unwrap, expect or unreachable on production paths.
  - Never build SQL text from a variable. A choice between static statements is allowed. Lists are bound through `json_each(?)`.
  - No new process-wide state. No `unsafe`. No `git stash`. No bare `npx`.
  - Edit with Edit/Write only, stage named paths only, and each commit compiles.
  - A test that lists keys compares sets.
- Build and test on brokkr only, through `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-audit-read -- <cmd>`, with `CARGO_BUILD_JOBS=16 FERROBASE_REQUIRE_HERMESC=1` in the env of each cargo command (for example `buri-run <wt> -- env CARGO_BUILD_JOBS=16 FERROBASE_REQUIRE_HERMESC=1 cargo test -p ferrobase-data --test audit_read`). Locally (on brokkr), run only:
  - the task's new or changed tests (red, then green);
  - `cargo fmt --all --check`;
  - one `cargo clippy -p <changed crates> --all-targets -- -D warnings`.
  When a shared type changes, run `cargo clippy --workspace --all-targets -- -D warnings` before the push.
- Run each command in the foreground, at most 10 minutes for each.
- A manager is the `is_manager` definition (R-D1). It is never a second definition.
- Fail closed. An unknown collection, a reader that is neither a manager nor a superuser, an API token, and a bad value all refuse with a clear code.
- Docs use ASD-STE100.

## Security checklist (each implementer applies it; each review checks it)

1. Scope and authority:
   - An event row never passes a record branch of `_auditTarget` (`op IS NOT 'event'` in each record and parent branch).
   - A manager reads only collections with `readers:'managers'`, plus events whose collection is null or is such a collection.
   - The read API checks the reader live, in the read transaction: a disabled or deleted user is refused, and a role change counts at once.
   - An API token is refused. A session kind other than `user` or `impersonation` is refused.
   - No client message sets `kind`, `detail`, `package` or `actor`.
   - A package cannot name another package's collection in an event.
2. Size, time and count limits:
   - The read API: a limit of 1 to 200 (default 50), and at most 64 collections.
   - An event: `detail` at most 1 KiB of JSON text, and at most 64 events in one commit.
   - `kind` must match `^[a-z][a-z0-9_.-]{0,63}$`.
   - A cursor that does not parse is refused (`audit_cursor`). It is never trusted as SQL.
3. SQL: static statements only. Each value is bound. There is no string building from a value or a name.
4. Threads and races:
   - The reader check and the page read happen in one read transaction.
   - The audit set is installed with a monotonic stamp (as today). A change of the manager roles cannot leave a stale branch.
5. Durability: an event commits in its writer transaction with a `_seq`. An event alone makes a commit. Retention (age trim) covers events. The cap skips rows with a NULL record. The uninstall removes the events of the package.
6. Redaction: a redacted field never writes its value, its nullness, or its length into `changes`.
7. Fail-closed defaults: `readers` defaults to `rule`. An empty manager set gives no manager branch. A bad registration option refuses the bundle or the start (`audit_registration`).

## Tasks

### Task 1: `readers: 'managers'`

- `AuditRegistration` and `AuditEntry` get `readers: AuditReaders` (`Rule`, the default, or `Managers`). The JS entry gets the member `readers: 'rule' | 'managers'` (any other value is refused). Rust `AuditDecl` gets `readers: AuditReaders`. Update all literals (Facts list them).
- `AuditSet` holds the manager roles, the roles that `is_manager` accepts (`managerRoles` ∩ `auth.roles`). The loader of the app sets them (`crates/ferrobase/src/app.rs` / `schema.rs`, where `set_audit` is called). Expose one shared function for that intersection from ferrobase-auth (make the `is_manager` logic usable from there, for example a `pub fn manager_roles(&AuthSettings) -> Vec<String>`), so the definition stays single. If `auth.roles` is live (hot-reload), the audit set must follow: find out and either reinstall on that change or record a ruling with the reason.
- `audit_target_sql`: for each registered `c` with `Managers`, add the branch `(collection IS ? AND _user.role IN (SELECT value FROM json_each(?)))`, with both values bound. Use the existing rule-SQL forms of `_user.role` if they fit. The branch covers deleted records (no record EXISTS). An empty role list gives no manager branch. The record branch and the parent branch stay as they are.
- `audit` subscriptions: a commit of `users` already requeries them. Check that a session role change is covered (the socket closes).
- Tests (data `tests/audit_read.rs` or new `tests/audit_managers.rs`, plus a sync or ferrobase test):
  - a manager reads the rows of a managers collection whose record they cannot read, including after its delete with no parent;
  - a manager reads nothing of a `rule` collection they cannot read;
  - a non-manager reads only by the record rule;
  - a role that is in `managerRoles` but not in `auth.roles` is not a manager (if the config allows such a role; else record why not);
  - a JS entry with `readers: 'bad'` is refused;
  - a Rust decl with `Managers` works.
- Docs come in Task 6. Keep doc comments right in code now.

### Task 2: the new form of `audit` (0008 edited in place)

- `client/src/schema.ts` `ferrobaseTables` `audit`:
  - `op` adds `event`;
  - `collection`, `record` and `changes` become optional;
  - new fields: `kind` (text, optional), `detail` (json, optional), `package` (text, optional).
  - Indexes: `(at, _seq)` replaces `(at)`. Add `(collection, at, _seq)` and `(actor, at, _seq)`. Keep `(collection, record, at)`, `(collection, parent, at)` and `(_seq)` (the `_seq` index is implicit, if it is).
  - Regenerate `crates/ferrobase/core/migrations/0008_audit.sql` and `schema.compiled.json` with the generator and the bless (`FERROBASE_BLESS=1`; `ferrobase schema print --core`). Update the pin of 0008 in `migration_pins.rs`, with a comment that 0008 is unreleased (R-S1). Update every copy of the audit schema JSON (Facts).
- `audit_target_sql`: each record branch and each parent branch gets `op IS NOT 'event'`. That is bound text `'event'` or a bound value; prefer a bound value. Test: an event row (inserted in a test under the audit pass, or through the writer once Task 5 exists; for now, a test-only insert under `AuditPass` in the data crate's tests if the pass is reachable, else a `#[cfg(test)]` unit test) of a registered collection and record is not readable through the record rule by the record's reader.
- Trim: `CAP_PAGE` / `CAP_COUNT` / `CAP_DELETE` skip rows with a NULL `record` (or a NULL `collection`). Test: a NULL-record row does not break a cap step, and the age cut removes it.
- Uninstall and dropped-collection delete: also delete rows with `package = <name>` in the uninstall (not in the collection drop). Count them in `owned_on`. Test.
- Use the new `(at, _seq)` index in the age trim if the plan of the query changes; keep the trim tests green.
- The audit writer keeps writing `kind`, `detail` and `package` as NULL for record rows.

### Task 3: the read API

- Data layer (`crates/ferrobase-data`, a new module `audit_read.rs`):
  - `AuditQuery { actor: Option<String>, collections: Vec<CollectionName> (0 = all, max 64), record: Option<String> (needs exactly 1 collection), from: Option<i64>, to: Option<i64> (ms; from inclusive, to exclusive), ops: Vec<op>, kinds: Vec<String>, limit: u32 (1..=200, default 50), before: Option<AuditCursor> }`;
  - `AuditReader::{All, Managers}`;
  - `Database::audit_log(reader, query) -> Result<AuditPage { rows, next: Option<AuditCursor> }, ...>`.
  - A row has all columns, with `changes` and `detail` as JSON.
  - The order is `at DESC, _seq DESC, id DESC`, with a keyset `before (at, _seq, id)` (exclusive).
  - The cursor is opaque text (for example base64url or `<at>.<id>`), parsed strictly; `audit_cursor` on a bad one.
- SQL:
  - Static statements, with each value bound. Lists go through `json_each`, or a small fixed set of static forms chosen by which filters are present.
  - With 2 or more collections, run one indexed query per collection (`(collection, at, _seq)`), each with LIMIT n+1, and merge in Rust.
  - With no collection filter and an actor filter, use `(actor, at, _seq)`. With nothing else, use `(at, _seq)`. With a record, use `(collection, record, at)`.
  - `Managers` = only the collections registered `Managers` (from the current `AuditSet`) plus event rows whose `collection IS NULL`. The intersection with the query's `collections` is done in Rust, so an asked collection that is not a managers collection gives no rows (not an error).
  - Check each plan with `EXPLAIN QUERY PLAN` in a test (no `SCAN audit` without an index for each filter form).
- The reader check (live, in the same read transaction as the page):
  - from a user id, the `event_reader_of_user` semantics: not disabled and not deleted; a superuser gives `All`; a manager per `is_manager` gives `Managers`; anyone else gets `forbidden`.
  - Reuse the ferrobase-auth function; do not copy it.
- JS (`ferrobase-js`, `client/src/server.d.ts`): `db.auditLog(query)` on the full-authority `db` (reader `All`) and on `db.as(userId)` (the reader check above).
  - Refuse an API token caller and a session kind other than `user` or `impersonation` when `db.as` is given the caller of a request (copy the `ctx.auth.events` check, `auth_events.rs:173-178`). If `db.as(id)` has no session to check, check the user row only, and record the ruling.
  - The reply is `{ rows, next }`. The TS types are exact.
- Rust: `PackageData::audit_log(&AuditQuery)`. A full-authority handle reads `All`. A user handle runs the reader check.
- Tests: each filter, the paging across a page boundary with equal `at`, a bad cursor, a limit out of range, 65 collections, a manager vs a superuser vs a member (forbidden), a disabled manager, a role change, and an API token (JS).
- Bench: `crates/ferrobase-data/examples/audit_read_bench.rs`:
  - 1M audit rows over 20 collections and 200 actors, plus events;
  - each filter form: page 1, and page 100 through the cursor;
  - the manager reader.
  - It reports the mean, the p99 and the max.
  - Run it on brokkr (`cargo run --release`). The target is 10 ms or less for each page. Put the numbers in spec section 12.

### Task 4: `redact: [field]`

- `AuditRegistration`/`AuditEntry`, the JS entry and `AuditDecl` get `redact` (a list, default empty).
- Checks (`audit_registration`): a redacted field is a field of the collection and not a system column. It is not in `fields`, and it is not given two times. `fields.len() + redact.len()` is 1 to 64, and `fields` may be empty only when `redact` is not. A redacted field MAY have a field read rule.
- `row_of`: when a redacted field changed (or on a delete, for each redacted field), `changes[f] = [{"_redacted": true}, {"_redacted": true}]`, also on a create or a delete (R4). An update where only redacted fields changed still writes a row.
- Tests: an update of a redacted field with a read rule gives the marker and no value. A create, a delete and an update of no field give no value. A field both in `fields` and in `redact` is refused. A redacted system column is refused.

### Task 5: `audit.event`

- The data layer: a pending event list on a write batch (and a JS transaction):
  - `AuditEvent { kind, collection: Option<CollectionName>, record: Option<String>, detail: serde_json::Value, package: PackageName }`.
  - `finish_batch` writes the events with the commit's `_seq`, `at`, the actor (`AuditActor::of`, and `check_actor` for a named actor), `op = 'event'`, `changes` NULL.
  - A batch with only events is a commit (a new exception in spec 4.2). There are at most 64 events in a commit (`audit_event`).
- Checks (`audit_event`):
  - `kind` must match `^[a-z][a-z0-9_.-]{0,63}$`;
  - `detail` is a JSON object of at most 1024 bytes of text;
  - `collection` is the short name of a collection of the calling package, stored as its address, and a collection of another package is refused;
  - `record` is non-empty, at most 255 bytes, and needs `collection`.
- JS: `db.audit.event({ kind, collection?, record?, detail })` on the server-code `Db` (full authority), on `db.withActor(u)` and on the handle of a transaction (it writes in the same commit). It returns a promise that settles at the commit, as a write does. A client never reaches it.
- Rust: `PackageData::audit_event(AuditEventInput)`. It writes its own commit, or in an open transaction of the handle if PackageData has one.
- Readers: through `_auditTarget`, a manager reads an event when its collection is NULL or is a `readers:'managers'` collection, and a superuser reads all. The read API applies the same rule (Task 3's `Managers`).
- Tests:
  - the actor of each origin (a caller gives `user`, `withActor` gives the user, a job gives `job`);
  - an unknown actor gives `unknown_actor`;
  - a bad kind, a big detail, 65 events, and a foreign collection are refused;
  - the event is in the read API for a manager and for a superuser, and not for a member;
  - the event is not readable through the record rule (Task 2's test, now through the real path);
  - the age trim and the uninstall remove events.

### Task 6: docs

- README "The audit log": readers, redact, the read API, events, the actor_kind table (an API token gives `user`, an app password gives `user`, a package session gives `user` with no marker, a job with `db.as` gives `job` (R-J), plus the rest), the new columns, and "a dev DB made before this change must be made again".
- `client/src/server.d.ts`: exact types and doc comments.
- The spec: a new section 12 "The read side". It holds the rulings R-S1, R-D1, R-J and R1-R4, the bench numbers, and the changes to 4.1, 4.2, 5.1, 6, 7 and 10.
- The README's site nav, if a new heading needs it (CI site build).
