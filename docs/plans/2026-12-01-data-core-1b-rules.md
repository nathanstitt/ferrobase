# Data core 1b: full rules and validation: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rules can use `inList`, `user.role` and `exists` on another collection; a field can have a read rule and a write rule; the change feed stays equal to a new snapshot for every subscription.

**Architecture:** The builder compiles the new forms into the rule tree (format version 2). Rust has two rule types: a pure `Expr` (evaluated in SQL and in memory, proved equal) and a `RowRule` that can hold `exists` (evaluated in SQL only). Writes check a `RowRule` on a candidate row with bound parameters inside the write transaction. A subscription to a collection whose read rule has `exists` is recomputed by query after each commit that touches the collection or a dependency, and the server sends the difference. Field read rules project each row for each user; a hidden field is null to a client filter.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37, proptest; TypeScript 7, vitest 5, Playwright; pnpm 12.

**Spec:** `docs/specs/2026-12-01-data-core-1b-rules-design.md` (binding). It builds on `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md` and `docs/specs/2026-11-30-thin-slice-design.md` (protocol).

## Global constraints

- No Node, Bun or Deno at build or run time of the server. pnpm only. No Docker.
- Every task ends with all of these green: `cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `cargo test --workspace`. A task that touches `client/`, `example/` or `e2e/` also runs: `cargo build --release -p ferrobase`; `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/`; `pnpm exec playwright test` in `e2e/`; `./target/release/ferrobase migrate check --app example`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, add a retry or a sleep, skip a test, or add `#[allow]`.
- Library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`.
- `tracing` for new operations: ids, names, counts, codes; never row values, rule literals or filter values.
- SQL: a value is always a bound parameter. An identifier in SQL text comes only from a validated schema name through `table()` and quoted field names.
- A rule or filter never evaluates to SQL NULL: every generated condition returns 0 or 1.
- Wire protocol: frames and existing codes do not change, except what this plan names: rows can lack keys; the code `too_many_rows` is new; a filter can hold `in`.
- No backward compatibility: compiled format version 1 is not read.
- TypeScript: no `any`, 4-space indent, single quotes, no semicolons. The builder stays pure and dependency-free.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude.
- Documentation and messages: short plain sentences, active voice, present tense.

## Review focus

1. A row that a user must not see, or a field value that a user must not see, reaches that user through ANY path: a snapshot, a change frame, a delete frame's content, an error message, a filter's effect (a row count or a row's presence that depends on a hidden value), a write rule's answer.
2. After a commit that changes only a dependency (for example a `members` row), a subscriber of the dependent collection holds exactly the rows of a new snapshot: no ghost row, no missing row, no stale field.
3. Two commits in quick succession, and a subscription made between a commit and its fan-out: frames never go back in time, and no change is lost or applied twice.
4. A batch of ops: a rule with `exists` sees the earlier ops of the same batch, and a failed op leaves nothing of the batch.
5. `inList` and a hidden-field-as-null filter give the same rows in SQL and in memory, with null values, an empty list, a null in the list and values of another kind.

---

### Task 1: Builder and compiled format version 2

**Files:**
- Modify: `client/src/schema.ts`, `client/src/protocol.ts` (the `Expr` type), `client/tests/schema.test.ts`, `client/tests/schema-types.test.ts`, `crates/ferrobase/core/schema.ts`

**Interfaces:**
- Produces: builder exports `inList`, `isNull`, `exists`, `user.role`, `core` (the core collection definitions, `core.users`), field options `read` and `write`; compiled format:

```json
{
    "formatVersion": 2,
    "collections": {
        "notes": {
            "fields": {
                "salary": { "type": "int", "required": false, "read": { "eq": [{ "user": "role" }, { "value": "admin" }] }, "write": { "eq": [{ "user": "role" }, { "value": "admin" }] } }
            },
            "indexes": [],
            "rules": {
                "read": { "exists": { "collection": "members", "where": [[{ "other": "project" }, { "field": "project" }], [{ "other": "user" }, { "user": "id" }]] } },
                "create": { "in": [{ "field": "state" }, [{ "value": "draft" }, { "value": "done" }]] },
                "update": null,
                "delete": null
            }
        }
    }
}
```

In the compiled tree, an `exists` names its collection by SHORT name for a collection of the same schema, and by `core/<name>` for a core collection. Key order inside a field: `type`, type keys, `required`, `default`, `read`, `write`.

- [ ] **Step 1: Run-time tests.** The compiled output for: `inList` (several literals; an empty list; a `null` literal; a list of 101 literals throws); `isNull`; `user.role`; `user.name` is a type error and throws; `exists` with one pair and with an `and` of pairs, each operand form on the non-`other` side (row field, `user.id`, `user.role`, literal); `exists` nested under `or` and `not`; field `read` and `write` rules. Refusals, each an error that names collection, rule and the problem: `exists` whose first argument is not a collection definition; a collection definition that is not in the schema passed to `defineSchema` and is not a core one; a condition in `exists` that is not `eq` or `and` of `eq`; a pair with no field of the other collection, or with one on both sides; `exists` inside `exists`; more than 4 `exists` in one rule; `exists` in a field rule; a `json` field in `inList`, in an `exists` pair, or in a field rule; a field rule on a field named `id` cannot be written (no such option exists). The same schema gives the same bytes on two evaluations.
- [ ] **Step 2: Type tests.** `InferRow` marks a field with a `read` rule as optional (`salary?: number | null`); `InferInsert` unchanged for it; `inList(note.state, ['draft', 'x'])` is a type error for an enum of `draft | done`; `inList` on a json field is a type error; in `exists(members, (m) => ...)` the proxy `m` has the fields of `members` and `m.nope` is a type error; a field rule function's row proxy has the collection's fields.
- [ ] **Step 3:** See the tests fail; implement. `formatVersion` becomes 2. The builder runs in QuickJS: no new global.
- [ ] **Step 4:** The core schema file uses the new exports only where Task 4 needs them (not yet). `pnpm exec vitest run`, `pnpm exec tsc --noEmit`. The Rust side still reads version 1 until Task 2: this task changes only `client/`; do not rebuild the binary, and run only the builder tests (`schema.test.ts`, `schema-types.test.ts`) plus `tsc`. Commit: `feat(client): inList, exists, user.role and field rules in the schema builder`.

---

### Task 2: Rule model in `ferrobase-data`

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs`, `schema.rs`, `scalar.rs` (`User`), `lib.rs`; `crates/ferrobase-data/tests/schema.rs`, `expr_differential.rs`; every caller in `ferrobase-sync`, `ferrobase-js`, `ferrobase` that the type changes force; `crates/ferrobase/core/schema.compiled.json` (format 2); `client/src/collection.ts` + tests for the `in` filter

**Interfaces:**
- Consumes: the compiled format of Task 1.
- Produces:

```rust
pub enum Expr { /* as before */ In(Box<Expr>, Vec<Scalar>) }       // pure: SQL and memory
pub struct Exists { pub collection: CollectionName, pub pairs: Vec<(String, Operand)> }   // other field = operand
pub enum Operand { Field(String), User(UserValue), Value(Scalar) }
pub enum UserValue { Id, Role }
pub enum RowRule { Pure(Expr), WithExists(RuleTree) }               // RuleTree: and/or/not over Expr leaves and Exists leaves
impl RowRule { pub fn pure(&self) -> Option<&Expr>; pub fn dependencies(&self) -> BTreeSet<CollectionName>; }
pub struct User { pub id: UserId, pub role: String }
pub struct Field { /* as before */ pub read: Option<Expr>, pub write: Option<Expr> }
pub struct Rules { pub read: Option<RowRule>, pub create: Option<RowRule>, pub update: Option<RowRule>, pub delete: Option<RowRule> }
impl Schema { pub fn dependents_of(&self, collection: &CollectionName) -> &[CollectionName]; }  // collections whose READ rule names it
```

The exact shape of `RuleTree` is the implementer's choice; the requirement is that a value that can hold `exists` cannot be passed to the in-memory evaluator (a compile error, not a run-time check).

- [ ] **Step 1: Schema tests.** `from_compiled` reads format 2 and refuses format 1 (the message names 2). It resolves an `exists` collection name to a `CollectionName` (same package, or `core/<name>`). Refusals with collection, rule and field named: an `exists` to a collection that does not exist (found in `validate` on the merged schema); an unknown `other` field; a `json` field on either side of a pair or in `in`; a pair whose two sides can never be equal by kind is NOT an error (it is false); `exists` inside a field rule; `exists` nested; more than 4; a field rule that names an unknown field or a json field; an `in` list longer than 100; an `in` on a `json` field; `{"user": "name"}`. `dependents_of` is correct for a schema with two dependent collections that share a dependency.
- [ ] **Step 2: `in` in both evaluators.** Unit tests, then extend `eval_agrees_with_sqlite`: `in` with 0 to 5 literals of mixed kinds and nulls, against every column kind; under `not`. The SQL form returns 0 or 1. A client filter may hold `in`; a filter still cannot hold a user value or `exists`.
- [ ] **Step 3: `user.role` in both evaluators** (a text value; `User` now has `role`). Callers that build a `User` set the role: `member` everywhere for now (Task 4 loads it).
- [ ] **Step 4: Client filter.** `translateWhere` translates TanStack DB's `inArray(row.field, [...])` to the `in` node. Test against the real server after the release build.
- [ ] **Step 5:** A read, create, update or delete rule with `exists` is parsed and validated in this task but NOT evaluated yet: until Tasks 5 to 7, `Database::query` and `write` return an error `unsupported` for a collection whose needed rule is `WithExists` (a clear internal error, with a test), so that no path treats such a rule as "allow". All checks, including e2e. Commit: `feat(data): in, user.role and a rule type that can hold exists`.

---

### Task 3: Field rules in the model and validation

**Files:**
- Modify: `crates/ferrobase-data/src/schema.rs`, `expr.rs`; `crates/ferrobase-data/tests/schema.rs`

**Interfaces:**
- Consumes: `Field.read`, `Field.write` (Task 2).
- Produces:

```rust
impl Collection {
    pub fn visible_fields(&self, row: &Row, user: &User) -> BTreeSet<&str>;      // fields whose read rule passes, plus id and fields with no rule
    pub fn project(&self, row: &Row, user: &User) -> Row;                         // the row without hidden fields; `_version` stays
    pub fn statically_hidden(&self, field: &str, user: &User) -> bool;            // the read rule names no row field and is false
    pub fn masked_filter(&self, filter: &Expr) -> Expr;                           // see Task 8
}
```

Only the first three are implemented and tested here; `masked_filter` arrives in Task 8.

- [ ] **Step 1: Tests.** `project` removes exactly the fields whose read rule fails for (row, user); `id` and `_version` always stay; a rule on `user.role`; a rule on another field of the row; a rule that reads the field itself. `statically_hidden` is true only for a rule with no row field. A field rule with a `not` and an `in`.
- [ ] **Step 2:** Implement. No behaviour of `query` or `write` changes in this task. All Rust checks. Commit: `feat(data): field rules in the schema model, with row projection`.

---

### Task 4: Roles

**Files:**
- Modify: `crates/ferrobase/core/schema.ts`, `core/schema.compiled.json`, create `core/migrations/0002_role.sql`; `crates/ferrobase/src/main.rs`, `lib.rs`; `crates/ferrobase-sync/src/server.rs`, `test_support.rs`; tests in each crate; `e2e/start-server.sh`; `client/tests` helpers; `README.md`

**Interfaces:**
- Produces: `users.role`; `--dev-user <id>[:<role>]`; the session's `User` has the role read at `hello`.

- [ ] **Step 1: Tests.** The core migration `0002_role.sql` equals what the generator writes for the changed core schema (the bless mechanism of part 1a). `--dev-user alice:admin` creates alice with the role; a second start with `--dev-user alice:member` sets the role; `--dev-user alice` on an existing admin leaves the role (state the rule: a bare id never changes a role); a bad role is an argument error. Protocol: a rule on `user.role` (test schema: a collection that only an admin can read) gives rows to an admin and none to a member; alice reads her own `users` row with `role`. An existing data directory with `0001_users` applied gets `0002` at start and existing users get `member`.
- [ ] **Step 2:** Implement. `hello` reads the user's row once (the existing lookup) and stores `id` and `role` in the session.
- [ ] **Step 3:** All checks, including e2e. Commit: `feat: user roles in the core users table and in rules`.

---

### Task 5: `exists` in SQL, and row rules on a candidate row

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs` (or a new `rule_sql.rs`), `database.rs`; create `crates/ferrobase-data/tests/exists.rs`

**Interfaces:**
- Consumes: `RowRule` (Task 2).
- Produces:

```rust
impl RowRule {
    /// SQL for a query over the collection's table (alias `r`): a condition that is 0 or 1.
    pub fn to_sql(&self, schema: &Schema, user: &User) -> (String, Vec<Scalar>);
    /// SQL for one candidate row: the row's fields are bound parameters, not columns.
    pub fn to_candidate_sql(&self, schema: &Schema, user: &User, row: &Row) -> (String, Vec<Scalar>);
}
```

and, inside the write path, `fn rule_passes(tx, rule, user, row) -> Result<bool, WriteError>`: memory for `Pure`, one `SELECT` for `WithExists`.

- [ ] **Step 1: SQL tests (`tests/exists.rs`).** STRICT tables from the test DDL helper. For each operand form on the non-`other` side; null on either side (null equals null, as `eq`); a pair of different kinds is false; an empty other table; `exists` under `not` and `or`; two `exists` in one rule; a relation field against `id`. A differential property test: random small tables for a `members`-like and a `notes`-like collection, random users, random rules from a strategy with 1 to 2 `exists`: the SQL result for each row equals a model in the test that scans the other table in Rust with the documented `eq` semantics. 1000 cases.
- [ ] **Step 2: Candidate rows.** `to_candidate_sql` gives the same answer as `to_sql` gives for that row after it is stored (property: insert the row, compare). Values are bound with the kind that the field has (a bool as integer).
- [ ] **Step 3: Writes.** Remove the `unsupported` error of Task 2 for create, update and delete rules. Tests in `tests/database.rs`: each rule kind with `exists` allows and denies; review focus 4: a batch `[insert member, insert note]` where the note's create rule needs the member passes; `[delete member, insert note]` fails with `rule_denied` and the member is still there; the update rule is checked on the stored row and on the merged row, each with `exists`; a delete rule with `exists`. One `SELECT` for each check (count them in a test with a statement counter or state it by inspection).
- [ ] **Step 4:** All Rust checks. Commit: `feat(data): exists in rule SQL, and row rules checked on a candidate row in the write transaction`.

---

### Task 6: Snapshots of dependent collections, and the changed-ids query

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs`; `crates/ferrobase-data/tests/database.rs`

**Interfaces:**
- Consumes: `RowRule::to_sql` (Task 5).
- Produces:

```rust
impl Database {
    pub fn query(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>) -> Result<Snapshot, QueryError>;   // now also for a read rule with exists
    /// The rows among `ids` that the user can read and that pass the filter, at one point in time.
    pub fn query_ids(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, ids: &[RowId]) -> Result<Snapshot, QueryError>;
}
pub struct Snapshot { pub rows: Vec<Row>, pub seq: u64 }   // as before: rows and seq from one read transaction
```

`QueryError::TooManyRows { limit }` (wire code `too_many_rows`) when a dependent collection's query returns more than 10 000 rows. `query_ids` binds ids in chunks of 500.

- [ ] **Step 1: Tests.** `query` for a dependent collection returns the rows that the model predicts, with a filter, for several users. `query_ids` returns the subset; an id that does not exist or is not visible is absent; `seq` and rows are from one read transaction (a write between them is not possible: test with a writer thread that commits in a loop while the reader checks `seq` against the rows' content). 10 001 visible rows give `TooManyRows`; 10 000 pass. A collection with no `exists` has no limit, as before.
- [ ] **Step 2:** Implement; remove the `unsupported` error for read rules. All Rust checks. Commit: `feat(data): snapshots and id queries for collections whose read rule has exists`.

---

### Task 7: Change feed for dependent collections

**Files:**
- Modify: `crates/ferrobase-sync/src/server.rs`, `matching.rs`, `protocol.rs` (the code `too_many_rows`), `test_support.rs`; create `crates/ferrobase-sync/tests/dependent.rs`, `crates/ferrobase-sync/tests/dependent_property.rs`; `client/src/protocol.ts` (the code); `docs/specs/2026-11-30-thin-slice-design.md` section 6 (the code)

**Interfaces:**
- Consumes: `Schema::dependents_of`, `RowRule::dependencies`, `Database::query`, `query_ids` (Tasks 2, 6).
- Produces: for a subscription to a dependent collection, the server holds `sent: BTreeMap<RowId, u64>` (id to a fingerprint of the row as sent) and sends differences.

Design rules (binding; the implementer states how each is met):
1. A subscription to a dependent collection never uses the in-memory decision of `matching.rs`.
2. For a commit that changes rows of the subscribed collection and no dependency: `query_ids` for the changed ids; compare with `sent`.
3. For a commit that changes a dependency: `query` the whole subscription; compare with `sent`.
4. The query can return a state LATER than the commit (other commits ran meanwhile). The result's `seq` is recorded as the subscription's `synced_seq`; a queued commit with `seq <= synced_seq` is skipped for that subscription; the frames are labelled with the commit being handled, and frames never carry a row state older than one already sent.
5. The fingerprint covers the visible row (after projection, Task 8 extends it); `_version` alone is not enough, because visibility of the row can change with no change of the row.
6. One connection handles its commits in order; the queries run in `spawn_blocking` with the connection's span.
7. `too_many_rows` at subscribe time is an `error` frame with the sub's id, and the subscription is not created; at a later recompute it is an `error` frame with the sub's id and the subscription ends (the client's `onError` runs and releases the rows).

- [ ] **Step 1: Fixed protocol tests (`dependent.rs`),** with a test schema `projects`, `members`, `notes` (notes readable through membership): a new member row gives the new member the project's notes as `insert` frames in the commit of the member row; a deleted member row gives `delete` frames; a note insert, update and delete by a member reach the other members and no one else; a note moved to another project (update of the field that the `exists` reads) leaves one group and enters the other; a commit that changes both a member and a note; two subscriptions of one connection (one dependent, one plain); the frames come before the `commit` frame and carry its seq; a subscription with a filter; review focus 3: a `sub` sent while a commit is in flight ends with the right rows and no duplicate insert.
- [ ] **Step 2: Property test (`dependent_property.rs`).** A model client applies frames to a map. Strategy: 2 projects, 3 users, random member rows and notes, 1 to 3 subscriptions (different users, optional filters), then 1 to 12 random batches (member insert/delete, note insert/update/delete/move, by random users; rule denials are fine). After each commit and after the stream is idle (wait on the `commit` frame of that seq, never on time), each model client's rows equal `Database::query` for that user and filter. 300 cases. Each failure is a defect: fix the server, keep the regression file.
- [ ] **Step 3:** See Steps 1 and 2 fail; implement. Client: the code `too_many_rows` exists in the `FerrobaseError` code list; a subscription that gets it calls `onError`.
- [ ] **Step 4:** All checks, including the client tests and e2e. Commit: `feat(sync): the change feed for collections whose read rule has exists`.

---

### Task 8: Field read rules on the wire

**Files:**
- Modify: `crates/ferrobase-data/src/schema.rs` (`masked_filter`), `database.rs` (projection in `query`, `query_ids`; filter masking in SQL), `expr.rs`; `crates/ferrobase-sync/src/matching.rs`, `server.rs`; tests in both crates; `crates/ferrobase-data/tests/expr_differential.rs`; `client/src/subset-rows.ts`, `collection.ts` + tests

**Interfaces:**
- Consumes: `Collection::project`, `statically_hidden` (Task 3).
- Produces: every row that leaves the server for a user is `project(row, user)`. A client filter is evaluated on the masked row: a field hidden for (row, user) is null. `masked_filter` rewrites a filter so that each field reference `f` with a read rule `R` becomes "`f` if `R`, else null", as an `Expr` that both evaluators accept (a new node `Expr::Masked { field, rule }` or an equivalent; it compiles to `CASE WHEN <R> THEN f ELSE NULL END` in SQL).

- [ ] **Step 1: Differential test.** Extend the SQL-against-memory test: random field read rules on random columns, random filters that name those columns: the SQL rows equal the memory rows; and both equal a model that first replaces hidden fields by null and then evaluates the plain filter. 2000 cases.
- [ ] **Step 2: Data tests.** A snapshot lacks hidden keys per user and per row; a filter on a hidden field does not select by its real value (review focus 1: two rows that differ only in a hidden field are both in or both out); a filter on a statically hidden field is `invalid_expression`; the read rule of the ROW still sees the real value.
- [ ] **Step 3: Feed tests (protocol).** A change frame's row is projected for each subscriber; a write that changes only a hidden field gives a subscriber who cannot see it NO frame (the visible row is equal) and a subscriber who can see it an `update`; a write that flips the field's visibility for a subscriber gives an `update` whose row gains or loses the key; a delete frame has only the id; for a dependent collection the fingerprint is of the projected row. A subscription filter on a field whose visibility changes: the row enters or leaves the subscription.
- [ ] **Step 4: Client.** An `update` frame replaces the stored row (a key that is absent in the frame is removed from the collection's row); the adapter's local checks treat a field with a read rule as optional. Tests.
- [ ] **Step 5:** See them fail; implement. All checks, including e2e. Commit: `feat: field read rules hide fields in snapshots, change frames and filters`.

---

### Task 9: Field write rules

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs`; `crates/ferrobase-data/tests/database.rs`; `crates/ferrobase-sync/tests/protocol.rs`

**Interfaces:**
- Consumes: `Field.write`, `Collection::visible_fields` (Tasks 2, 3).

- [ ] **Step 1: Tests.** Update: a `set` with a new value for a write-protected field is `rule_denied` naming the field; the same value as stored passes; a `set` without the field passes. Insert: the field present with a non-default value is denied; present with the default (or null for a nullable field) passes; absent passes. The rule sees the stored row on update and the new row on insert. The no-leak case: for a field that the user cannot READ, a `set` that contains the field is denied whatever the value (so the answer does not reveal the stored value), and a `set` without it passes. A hook's change to a write-protected field is allowed. Order: row rule first (a row that the user cannot update gives the row rule's denial, with no field named), then field write rules, then the type check; state the final order in the report. A batch with one denied field leaves nothing.
- [ ] **Step 2:** Implement. All checks, including e2e. Commit: `feat(data): field write rules, checked when a write changes the field`.

---

### Task 10: Example, client types and documents

**Files:**
- Modify: `example/packages/notes/schema.ts`, `e2e/notes.spec.ts`, `e2e/start-server.sh`; `client/tests` (a fixture collection with field rules and `exists`, against the real server); `README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (section 4 "Access rules" and "Validation"; section 12: 1b built); `docs/specs/2026-12-01-data-core-1b-rules-design.md` (`Status: built`, "Changes made during the build")

- [ ] **Step 1: Tests.** e2e: carol (admin) deletes alice's note and it leaves alice's and bob's pages; bob (member) has no delete button on alice's note, as before (the screen shows the button when the user owns the note or is an admin: the screen reads the own `users` row for the role). Client (vitest, real server, the `kinds` fixture package extended): a collection with a field read rule: the typed row has the field optional, and the value is absent for a user who fails the rule and present for one who passes; a dependent collection: a member row inserted by another connection makes rows appear in a live TanStack collection; `inArray` in a live query.
- [ ] **Step 2:** Implement. The example's delete rule is `or(eq(note.owner, user.id), eq(user.role, 'admin'))`; no migration changes (`migrate check` passes).
- [ ] **Step 3: Documents.** As listed in Files. README: a section "Rules" with one example of each form and the limits (one level of `exists`, 4 for each rule, 10 000 rows for a dependent subscription, the role is read at `hello`).
- [ ] **Step 4:** All checks; e2e three times in a row. Push the branch; read CI on the three systems. Commit: `feat(example): an admin role rule; documents for part 1b`.
