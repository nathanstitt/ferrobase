# Sync 2b-2: expand: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A subscription asks for related rows by path (`author`, `comments_via_note`, `comments_via_note.author`; depth 3 at most). The server sends them with the subscription's snapshot, each row under its own collection's read rule and field read rules, and keeps them live: a change of a related row, and a change that makes a row enter or leave an expansion, reaches the client. The adapter files each related row into its own TanStack DB collection under a holder, with pbtsdb's API (`alwaysFetchRelations`, `fetchRelations`), and serves a later join or include on those rows from the store.

**Architecture:** The data crate parses paths into an expand plan (breadth-first nodes, forward and back-relation links) from the schema, and reads a whole expansion in the snapshot's read transaction (a back-relation with a per-parent cap through `ROW_NUMBER() OVER (PARTITION BY ...)`). The sync crate keeps, per subscription with `expand`, the members of the root and of each node (fingerprints and link values), and after each commit updates the nodes breadth-first with in-memory checks and id queries (part 1b's tools); it sends node frames deepest first, then the root's frames. Protocol version 3. The client keeps a registry of collections per connection, files node rows into the target's holder table, mirrors the node keys and parents, and answers covered loads with no `sub`.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37 (`libsqlite3-sys` 0.35, bundled SQLite), axum 0.8, tokio, proptest; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 and `@tanstack/react-db` 1.0.0-rc.1.6 (exact), vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md` (binding): sections 4, 5, 6, 7, 9 (expand), 10, 11, 12 (expand), 13 (facts X1 to X8). It builds on `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (protocol, windows, reconnect, `SubsetRows`, tie loads) and `docs/specs/2026-12-01-data-core-1b-rules-design.md` (rules, field read rules, the queried feed). Plan 2b-1 (`docs/plans/2026-12-03-sync-2b-1-aggregates.md`) is built first: it gives protocol 2, `Session.protocol` and the version gating.

## Global constraints

- Work in the worktree `/Users/nas/code/ferrobase-5a`, branch `sync-2b`. Shell commands there usually run outside the Bash sandbox.
- One binary. Rust only at build and run time of Ferrobase; Node is a test tool only (vitest, Playwright, the e2e proxy). pnpm or npm only, never Bun. No Docker.
- Every Cargo command runs with `CARGO_HOME=$HOME/code/vendor/cargo`.
- Every task ends with all of these green: `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`. A task that touches `client/`, `example/`, `e2e/`, the binary or the wire also runs: `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/`; `pnpm exec playwright test` in `e2e/` (port from `FERROBASE_E2E_PORT`); `./target/release/ferrobase migrate check --app example`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, force serial runs, add a retry or a sleep, skip a test, or add `#[allow]`. A wait in a test waits on an event (a frame, a `commit` of a known number, a `pong` after a `ping`, a live query's result), never on a time, except where the behaviour under test is a time, which uses a test clock or test durations.
- A test never asserts an upper bound on elapsed wall-clock time. An e2e test reads a baseline value from the page only after the server's rows reached the page. (Two CI failures of this project came from exactly these two faults.)
- Library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`, no `#[allow]`, no `unwrap` or `expect` on a path that input reaches.
- SQL: a value is always a bound parameter. An identifier in SQL text comes only from a validated schema name (`table()`, quoted field names) or a constant of the code.
- Every operator, order, range and expansion gives the same result in SQLite and in the in-memory model, proved by a differential or property test (part 1b's method).
- `tracing` for new operations: ids, names, paths, counts, codes, sequence numbers; never row values, filter values, `until` values or link values.
- Wire: only what the spec's section 5 names changes. TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude.
- Documents, comments and messages: ASD-STE100 Simplified Technical English (short sentences, active voice, one meaning for each word).

## Review focus

1. After any history (a parent's link changes, a child moves between parents, a parent reaches or leaves the cap, a rule or an `exists` dependency changes visibility, a field rule hides a field, a cascade, a reconnect at any point), a node holder on the client differs from a fresh evaluation: a missing row, a ghost row, a stale field, a wrong capped set.
2. Something that a user must not see reaches the user through an expansion: a row that its own read rule hides, a hidden field, the value of a relation field that has a read rule (an expand through it must be refused), the existence of a hidden row.
3. A covered load answered from the store while the store does not hold every row of its demand: a capped parent, a key or parent that is no longer in the node, a node whose first snapshot has not applied, a failed subset; or a promoted load that never gets its subscription.
4. A target row that stays after its last holder released it, or that leaves while a holder holds it; a target collection cleaned up while it holds filed rows.
5. Frame order: within one commit, a parent row before the rows that it points to, or a node frame after the `commit` frame.
6. A connection below version 3 that can send `expand` or receives `expanded`, `path` or `cap`.
7. Server cost outside spec section 6.5: a full node query where an in-memory step or an id query is enough, or node state that grows without the `MAX_SNAPSHOT_ROWS` bound.

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `client/tests/expand-facts.test.ts` | `crates/ferrobase-data/tests/sqlite_facts.rs`; spec section 13 (facts X1 to X8) |
| 2 | `crates/ferrobase-data/src/expand.rs`, `crates/ferrobase-data/tests/expand_paths.rs` | `crates/ferrobase-data/src/schema.rs`, `database.rs`, `lib.rs` |
| 3 | `crates/ferrobase-data/tests/expand_query.rs`, `crates/ferrobase-data/tests/expand_differential.rs` | `crates/ferrobase-data/src/expand.rs`, `database.rs`, `lib.rs` |
| 4 | `crates/ferrobase-sync/tests/expand.rs` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/envelope.rs` |
| 5 | `crates/ferrobase-sync/src/expand.rs` | `crates/ferrobase-sync/src/server.rs`, `lib.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/expand.rs` |
| 6 | `crates/ferrobase-sync/tests/expand_property.rs` | `crates/ferrobase-sync/src/test_support.rs` |
| 7 | `client/tests/expand-types.test.ts` | `client/src/schema.ts`, `client/src/index.ts`; `client/tests/schema-types.test.ts` |
| 8 | `client/src/registry.ts`, `client/src/expand.ts`, `client/tests/expand.test.ts` | `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/collection.ts`, `client/src/index.ts`; `client/tests/connection.test.ts`, `protocol.test.ts`, `collection.test.ts` |
| 9 | `client/tests/expand-cover.test.ts` | `client/src/expand.ts`, `client/src/collection.ts`; `client/tests/expand.test.ts` |
| 10 | `example/packages/notes/migrations/0003_authors.sql`, `e2e/expand.spec.ts` | `example/packages/notes/schema.ts`, `example/lib/db.ts`, `example/app/index.tsx`; `e2e/notes.spec.ts` (only if a selector moves) |
| 11 | — | `README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (sections 5 and 12); the 2b spec |

## Pre-flight: tasks that share a file or an interface

Each later task builds on the earlier one's result; it adds and does not rename. A task that finds the earlier interface wrong stops and reports.

| Tasks | Shared file or interface | What each one owns |
|---|---|---|
| 2, 3, 4, 5, 6 | `ExpandPlan`, `ExpandNode`, `Link`, `ExpandError`, `Schema::expand_plan` | 2 defines them; the rest use them as they are |
| 3, 4, 5, 6 | `query_expanded`, `query_children`, `ExpandedSnapshot`, `NodeRows`, `Children` | 3 defines them; 4 and 5 call them; 6 uses `query_expanded` as the fresh evaluation |
| 2, 3, 4, 5, 6 | the test schemas of back-relations | each child field that a test expands through a back-relation is the first column of a declared index (`expand_plan` refuses it otherwise: spec section 6.2) |
| 2, 3 | `crates/ferrobase-data/src/expand.rs` | 2: paths, plan, errors, constants. 3: the queries' row types |
| 2, 3 | `crates/ferrobase-data/src/database.rs` | 2: `QueryError::InvalidExpand`. 3: `query_expanded`, `query_children` |
| 4, 5 | `crates/ferrobase-sync/src/server.rs`: `Subscription`, `answer_sub`, `finish_sub`, `on_commit` | 4: the plan in `subscribe`, the snapshot with `expanded`, `Subscription.expansion` built from it, `since` ignored. 5: `Expansion::follow` called from `on_commit`, the frame order |
| 4, 5 | `crates/ferrobase-sync/tests/expand.rs` | 4: parse, gating, snapshot, limits, reconnect. 5: live changes and order |
| 4, 8 | the wire `sub.expand`, `snapshot.expanded`, `change.path`, `cap`, `PROTOCOL_VERSION` 3 | 4 and 5 the server, 8 the client; the JSON of spec section 5 |
| 4, 5, 6 | `Limits::back_relation_rows`; `crates/ferrobase-sync/src/test_support.rs` | 4 adds the limit; each adds helpers; none changes an existing helper's meaning |
| 7, 8, 10 | `ExpandPath<C>`, `relation` with a literal target, the handle's phantom types | 7 defines them; 8 uses them in the options; 10 uses them in the example |
| 8, 9 | `client/src/collection.ts` (`loadSubset`, `Subset`, the demand key), `client/src/expand.ts` (`NodeMirror`, `ExpandMirror`) | 8: filing, holders, mirrors, `alwaysFetchRelations`, `fetchRelations`. 9: `coverOf`, covered loads, promotion |
| 8, 9 | `client/src/registry.ts` (`Registry`, `FiledTarget`) | 8 defines it; 9 reads the nodes of a target from it |
| 1, 11 | the 2b spec | 1: section 13 facts X1 to X8. 11: status and "Changes made during the build (2b-2)" |

---

### Task 1: The facts of expand

**Files:**
- Create: `client/tests/expand-facts.test.ts`
- Modify: `crates/ferrobase-data/tests/sqlite_facts.rs`; `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md` (section 13, item 3: record each fact)

**Interfaces:**
- Consumes: nothing new.
- Produces: the facts X1 to X8 of spec section 13, each "Proved", "Refuted" or "Changed", with the file and line in `client/node_modules/@tanstack/db/src`.

- [ ] **Step 1: Facts X1, X2, X8.** In `expand-facts.test.ts`, three TanStack DB collections (`notes`, `authors`, `comments`) with recording `loadSubset` functions (the pattern of `client/tests/facts.test.ts`). Run the queries of fact X1 and record the loads of each side as JSON; assert them. For X2: put the rows into `authors` first through its sync, then run the forward join, with a `loadSubset` that answers `true`: assert that the join shows the authors and that `loadSubset` was called (and with what). For X8: a join over 150 distinct owners: record what `authors` receives.
- [ ] **Step 2: Facts X3, X4, X5.** X3: a view `Object.create(notes)` with its own `id` and a `subscribeChanges` that records the subscription it returns; a live query `.from({ n: view })`; assert that each load of `notes` carries `options.subscription` equal to a recorded subscription, and record what a load made inside `subscribeChanges` (before it returns) carries. X4: an `authors` collection that no query uses: from inside `notes`'s sync handler, call `authors.startSyncImmediate()` (record whether its `sync` runs at once) and write rows through the `begin`/`write`/`commit` that its `sync` received; a later live query on `authors` shows them; with `gcTime: 10` and fake timers, a `subscribeChanges(() => {}, { includeInitialState: false })` hold keeps the collection out of cleanup, and without it the collection is cleaned up. X5: one handler writes an author row, then a note row that points to it (two store transactions); record the order in which the join's `loadSubset` of `authors` runs relative to the two commits (is the author in the store when it runs?).
- [ ] **Step 3: Fact X6.** Write a draft of `ExpandPath` (spec section 7.6, "Types") in a scratch file under the system temporary directory (not in the repository), run `pnpm exec tsc --noEmit --extendedDiagnostics` on the example and on a copy of `client/tests/fixtures/schema-50.ts` with and without it, record the check times and instantiation counts in the report, then delete the scratch files. A TypeScript error of instantiation depth is "Changed": record what limit of depth works.
- [ ] **Step 4: Fact X7.** In `sqlite_facts.rs`: `SELECT sqlite_version()`; the children query of spec section 6.4 on a STRICT table with an index on the child field, with a cap of 2 and three parents (one with 3 children): assert the rows and that the parent with 3 is marked by a row with `__n = 3`; `EXPLAIN QUERY PLAN` uses the index (record the plan text).
- [ ] **Step 5:** Write each fact into spec section 13 with its consequence for Tasks 3, 7, 8 and 9. If X3 is refuted, `fetchRelations` cannot be a prototype view: stop and report to the owner before Task 8. If X5 shows that the join's load runs before the target's rows are in the store, Task 8 writes the node rows and the root rows in an order that X5 shows to work, and the spec's section 7.2 is changed to say so. All checks. Commit: `test: facts of TanStack DB and SQLite for expand`.

---

### Task 2: Expand paths and the expand plan

**Files:**
- Create: `crates/ferrobase-data/src/expand.rs`, `crates/ferrobase-data/tests/expand_paths.rs`
- Modify: `crates/ferrobase-data/src/schema.rs` (`Schema::expand_plan`), `database.rs` (`QueryError::InvalidExpand`), `lib.rs`

**Interfaces:**
- Consumes: `Schema`, `Collection`, `FieldType::Relation`, `CollectionName` (its package).
- Produces:

```rust
// ferrobase-data::expand
pub const MAX_EXPAND_DEPTH: usize = 3;
pub const MAX_EXPAND_PATHS: usize = 16;
pub const MAX_BACK_RELATION_ROWS: usize = 1_000;
/// How a node's rows relate to its parent's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// The parent rows' relation field `field`; the node's rows are its targets.
    Forward { field: String },
    /// The node collection's relation field `field`, which targets the parent's collection.
    Back { field: String },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandNode { pub path: String, pub parent: Option<usize>, pub collection: CollectionName, pub link: Link }   // parent: index in `nodes`; None for the root
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExpandPlan { pub nodes: Vec<ExpandNode> }    // breadth-first: depth, then first appearance; every parent before its children
impl ExpandPlan {
    pub fn children(&self, parent: Option<usize>) -> impl Iterator<Item = (usize, &ExpandNode)>;
    /// The fields of `parent`'s rows (None: the root's) that its forward children read, each once, in node order.
    pub fn link_fields(&self, parent: Option<usize>) -> Vec<&str>;
}
#[derive(Debug, thiserror::Error)] #[non_exhaustive]
pub enum ExpandError {
    NoPaths, TooManyPaths { limit: usize }, EmptySegment { path: String }, TooDeep { path: String, limit: usize },
    UnknownRoot { collection: CollectionName },
    UnknownSegment { path: String, segment: String }, NotARelation { path: String, segment: String },
    WrongTarget { path: String, segment: String }, OtherPackage { path: String, segment: String },
    /// A segment that names more than one relation (a forward field and a back split, or two splits at `_via_`).
    AmbiguousSegment { path: String, segment: String },
    HiddenLink { path: String, field: String },
    /// A back-relation over a field that is the first column of no index of the child collection (fact X7).
    UnindexedLink { path: String, collection: CollectionName, field: String },
}
// ferrobase-data::schema
impl Schema { pub fn expand_plan(&self, root: &CollectionName, paths: &[String]) -> Result<ExpandPlan, ExpandError>; }
// ferrobase-data::database
QueryError::InvalidExpand(ExpandError)      // code "invalid_expand"
```

The rules are spec section 6.2 exactly (the split of a back-relation segment at the last `_via_`, and a segment that names more than one relation is refused; package scope; no link field with a read rule; a back field must be the first column of an index; prefixes added and repeats merged, not refused).

- [ ] **Step 1: Tests (`expand_paths.rs`).** The bullet "Paths" of spec section 12, and: `link_fields` of the root and of a node; a forward relation to core `users` from a package; a self relation (`parent` of a tree) to depth 3; a back-relation and a forward segment with the same target in one plan are two nodes; a back-relation over a field with no index is refused, and over the first column of a unique index and of a multi-column index it is allowed (over the second column it is refused); an ambiguous segment (`a_via_b_via_c`) is refused.
- [ ] **Step 2:** See them fail; implement. All checks. Commit: `feat(data): expand paths and the expand plan from the schema's relations`.

---

### Task 3: The rows of an expansion

**Files:**
- Create: `crates/ferrobase-data/tests/expand_query.rs`, `crates/ferrobase-data/tests/expand_differential.rs`
- Modify: `crates/ferrobase-data/src/expand.rs`, `database.rs`, `lib.rs`

**Interfaces:**
- Consumes: `ExpandPlan` (Task 2); `query_ids`, `query_ordered`'s statements, `RowRule::to_sql`, `projected`, `ID_CHUNK`; fact X7 (Task 1).
- Produces:

```rust
// ferrobase-data::expand
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRows { pub rows: Vec<Row>, pub capped: Vec<RowId> }                    // rows in id order, projected; capped: back nodes only, in id order
#[derive(Debug, Clone, PartialEq)]
pub struct ExpandedSnapshot { pub rows: Vec<Row>, pub end: Option<WindowEnd>, pub nodes: Vec<NodeRows>, pub seq: u64 }   // nodes: one for each plan node, in plan order; end: Some for an ordered query
#[derive(Debug, Clone, PartialEq)]
pub struct Children { pub rows: Vec<Row>, pub capped: Vec<RowId>, pub seq: u64 }
// ferrobase-data::database
impl Database {
    /// The root rows (as `query`, or `query_ordered` when `order` is given) and every node of `plan`, in one read transaction (spec section 6.4).
    pub fn query_expanded(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, order: Option<(&[OrderTerm], &Extent)>, plan: &ExpandPlan, cap: usize) -> Result<ExpandedSnapshot, QueryError>;
    /// The readable rows of `child` whose `field` is one of `parents`, at most `cap` for each parent (the first by id); a parent with more is in `capped`. No row limit beyond the cap.
    pub fn query_children(&self, user: &User, child: &CollectionName, field: &str, parents: &[RowId], cap: usize) -> Result<Children, QueryError>;
}
```

A forward node reads the targets of its keys with the statements of `query_ids` (no filter); a back node with the SQL of spec section 6.4; both bind their keys or parents in chunks of `ID_CHUNK`. A node of more than `MAX_SNAPSHOT_ROWS` rows is `QueryError::TooManyRows`. The root's checks and errors are those of `query` and `query_ordered`.

- [ ] **Step 1: Fixed tests (`expand_query.rs`).** Forward, back, nested to depth 3, a target hidden by its read rule (absent), a field hidden by a field rule (absent key), a dependent target (`exists`), a cap of 2 (first 2 by id, parent capped), a parent with exactly the cap (not capped), a null link (no key), two parents with one target (one row), a window root (`order` given; the nodes follow the window's rows), one read transaction (a writer thread commits in a loop; the test checks each snapshot's nodes against the root rows of the same `seq`), a node of `MAX_SNAPSHOT_ROWS + 1` rows is `too_many_rows`.
- [ ] **Step 2: Differential (`expand_differential.rs`).** The bullet "Snapshot differential" of spec section 12, 1000 cases, cap 3. The model walks `Database::query` results for the user level by level. Keep the regression file.
- [ ] **Step 3:** See them fail; implement. All checks. Commit: `feat(data): read an expansion in the snapshot's transaction, with a cap for each parent`.

---

### Task 4: `sub` with `expand` and its snapshot on the server

**Files:**
- Create: `crates/ferrobase-sync/tests/expand.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/envelope.rs` (the version range)

**Interfaces:**
- Consumes: `Schema::expand_plan` (Task 2); `query_expanded` (Task 3); `Session.protocol` and the gating of plan 2b-1.
- Produces:

```rust
// ferrobase-sync::protocol
pub const PROTOCOL_VERSION: u32 = 3;
pub const EXPAND_PROTOCOL: u32 = 3;
ClientMessage::Sub { ..., #[serde(default, deserialize_with = "present")] expand: Option<Vec<String>> }
#[derive(Debug, Clone, Serialize)] #[serde(rename_all = "camelCase")]
pub struct ExpandedNode { pub path: String, pub collection: String, pub rows: Vec<Row>, #[serde(skip_serializing_if = "Option::is_none")] pub capped: Option<Vec<RowId>> }
ServerMessage::Snapshot { ..., #[serde(skip_serializing_if = "Option::is_none")] expanded: Option<Vec<ExpandedNode>> }
ServerMessage::Change { ..., #[serde(skip_serializing_if = "Option::is_none")] path: Option<String> }
ServerMessage::Cap { sub: String, seq: u64, path: String, parent: RowId, capped: bool }
// ferrobase-sync::limits
pub struct Limits { ..., pub back_relation_rows: usize }       // Default: MAX_BACK_RELATION_ROWS
// ferrobase-sync::server
struct Subscription { ..., expansion: Option<crate::expand::Expansion> }   // Task 5 fills the type; this task stores the plan and the snapshot's members
```

`subscribe` builds the plan before the query (`invalid_expand` with the id; `invalid_message` below `EXPAND_PROTOCOL`). A `sub` with `expand` ignores `since` (it records `no_delta = "expand"` on its span) and reads `query_expanded` with `Limits::back_relation_rows`. The snapshot frame carries `expanded` (one entry per node, `capped` only for a back node). The root rows and the node rows count together against `MAX_CONNECTION_ROWS`. This task does not make the nodes live: a subscription with `expand` follows its root as before, and this task's tests cover only the snapshot. Task 5 makes the nodes live.

- [ ] **Step 1: Tests (`expand.rs`, part 1).** The JSON of spec section 5 for `sub` with `expand`, `snapshot` with `expanded`, `change` with `path`, and `cap`, parse and serialize exactly; `"expand": null` is `invalid_message`; `expand` on a version-2 connection is `invalid_message`; a version-2 `hello` gets `ready` with `protocol: 2` and version 4 gets `unsupported_protocol` with `supported: {min: 1, max: 3}`; each `invalid_expand` cause reaches the client with the id; the snapshot of a `sub` with three paths has the nodes in breadth-first order with the right rows and `capped`; a window `sub` with `expand`; a `sub` with `expand` and `since` on a resumed connection gets a `snapshot`; root plus node rows past `MAX_CONNECTION_ROWS` is `too_many_rows`; a node past `MAX_SNAPSHOT_ROWS` is `too_many_rows`.
- [ ] **Step 2:** See them fail; implement. All checks. Commit: `feat(sync): protocol 3 with expand paths and the expanded rows of a snapshot`.

---

### Task 5: Live expansions

**Files:**
- Create: `crates/ferrobase-sync/src/expand.rs`
- Modify: `crates/ferrobase-sync/src/server.rs`, `lib.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/expand.rs`

**Interfaces:**
- Consumes: Task 4's `Subscription.expansion` and frames; `query_ids`, `query_children` (Task 3); `event_for`, `row_as_sent`, `fingerprint`, `changed_ids`, `Schema::dependents_of`, `Schema::is_dependent`, `FEED_QUERY_PERMITS`, `Ended`.
- Produces:

```rust
// ferrobase-sync::expand (crate-private)
pub(crate) struct Member { pub(crate) fingerprint: u64, pub(crate) links: Vec<Option<RowId>>, pub(crate) parent: Option<RowId> }   // links: in the order of ExpandPlan::link_fields
pub(crate) struct NodeState {
    pub(crate) members: BTreeMap<RowId, Member>,
    pub(crate) keys: BTreeMap<RowId, usize>,                 // forward: link value -> count of parent members
    pub(crate) children: BTreeMap<RowId, BTreeSet<RowId>>,   // back: parent id -> member ids
    pub(crate) capped: BTreeSet<RowId>,                      // back: capped parents
}
pub(crate) struct Expansion { pub(crate) plan: ExpandPlan, pub(crate) root: BTreeMap<RowId, Member>, pub(crate) nodes: Vec<NodeState> }
impl Expansion {
    pub(crate) fn from_snapshot(schema: &Schema, plan: ExpandPlan, root_rows: &[Row], nodes: &[NodeRows]) -> Expansion;
    /// Spec section 6.5, steps 1 to 3, for commit `commit`: `own` holds the subscription's own frames of this commit; `full` is true when the root's `synced_seq` moved past the commit. Pushes the node frames to `out` deepest node first (with `path`, and `cap` frames); the caller pushes `own` after them.
    pub(crate) async fn follow(&mut self, query: ExpandQuery<'_>, sub: &str, commit: &Commit, own: &[ServerMessage], full: bool, out: &mut Vec<ServerMessage>) -> Result<(), Ended>;
}
pub(crate) struct ExpandQuery<'a> { pub(crate) database: &'a Arc<Database>, pub(crate) user: &'a User, pub(crate) counters: &'a Counters, pub(crate) permits: &'a Arc<Semaphore>, pub(crate) cap: usize }
```

The rules are spec section 6.5 exactly. `on_commit` computes a subscription's own frames into a separate list, calls `Expansion::follow`, and then appends the own frames. A node past `MAX_SNAPSHOT_ROWS` members ends the subscription with `too_many_rows`; a storage failure closes the connection (part 1b). The `Ended`, `Counters` and permit types of `server.rs` become `pub(crate)` where `expand.rs` needs them.

- [ ] **Step 1: Tests (`expand.rs`, part 2).** The bullet "Live expand" of spec section 12, with the frames asserted exactly and the cap at 3 through `HubConfig`. Also count the feed queries of one commit through `Hub::feed_counts` or a new counter: a commit that changes a non-dependent target row of a held key runs no query; an added key runs one id query.
- [ ] **Step 2: Memory.** Record in the report the heap of one subscription with 3 nodes of 10 000 members each (count the map entries and estimate their bytes; no time is asserted).
- [ ] **Step 3:** See them fail; implement. All checks. Commit: `feat(sync): expanded rows stay live: link changes, child moves, caps and rule changes`.

---

### Task 6: The expand property test

**Files:**
- Create: `crates/ferrobase-sync/tests/expand_property.rs`
- Modify: `crates/ferrobase-sync/src/test_support.rs` (the model client keeps one map for each holder: the root, and each node by `path`; it applies `snapshot` with `expanded`, `change` with and without `path`, `cap` and `commit`; a `snapshot` replaces the root and every node map)

**Interfaces:**
- Consumes: everything of Tasks 2 to 5; `query_expanded` as the fresh evaluation.
- Produces: the core proof of spec section 12 ("Expand property test").

- [ ] **Step 1:** The test, 500 cases, as the spec bullet says. Assert also, over the run, that each of these happened at least once: a forward key added and removed, a child moved between parents, a `cap` with `true` and with `false`, a visibility change through the `exists` dependency, a reconnect snapshot.
- [ ] **Step 2:** Run it in `--release` too and record its time (not asserted). See any failure as a defect of the code under test: fix it at its cause, keep the regression file. All checks. Commit: `test(sync): a property test of live expansions over random histories and reconnects`.

---

### Task 7: Expand paths in the schema types

**Files:**
- Create: `client/tests/expand-types.test.ts`
- Modify: `client/src/schema.ts`, `client/src/index.ts`; `client/tests/schema-types.test.ts`

**Interfaces:**
- Consumes: fact X6 (Task 1).
- Produces:

```ts
// schema.ts
declare const relationTarget: unique symbol
export interface RelationSpec<T extends string> { readonly [relationTarget]: T }
export function relation<const T extends string, O extends FieldOptions<string> & { onDelete?: OnDelete } = {}>(
    target: T, options?: O
): FieldSpec<string, IsRequired<O>, HasDefault<O>, 'equality'> & RelationSpec<T>
// CollectionHandle gains two phantom type parameters (no runtime value): its name N and its schema's definitions S
export interface CollectionHandle<F extends FieldMap = FieldMap, H extends PropertyKey = PropertyKey, N extends string = string, S = unknown> { ...; readonly [nameType]: N; readonly [schemaType]: S }
// ExpandPath is NON-RECURSIVE (fact X6; a recursive alias fails with TS2589): Graph<S> once for each schema, then Depth1<G>, Depth2<G> (uses Depth1), Depth3<G> (uses Depth2); ExpandPath<C> = Depth3<Graph<S>>[N]
export type ExpandPath<C extends CollectionHandle>    // spec section 7.6, "Types": forward and back segments, joined with '.', depth 3; no link field with a read rule; a back segment tests `[Target] extends [never]` first
```

`defineSchema` gives each handle its name and the definitions; the compiled output and the runtime objects do not change. `index.ts` exports `ExpandPath`. Every existing type test passes unchanged.

- [ ] **Step 1: Type tests (`expand-types.test.ts`).** The bullet "Types" of spec section 12, with a fixture schema that has notes, authors (a field read rule on a non-link field), comments (`note` and `author`) and a self relation: forward, back, nested, a link field with a read rule left out, an unknown path and depth 4 are type errors (`@ts-expect-error`); `coreSchema.users` has no paths. Record the `tsc` time of `client/` and `example/` before and after in the report.
- [ ] **Step 2:** See them fail; implement. All checks. Commit: `feat(client): typed expand paths from the schema's relations`.

---

### Task 8: Filing expanded rows in the client

**Files:**
- Create: `client/src/registry.ts`, `client/src/expand.ts`, `client/tests/expand.test.ts`
- Modify: `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/collection.ts`, `client/src/index.ts`; `client/tests/connection.test.ts`, `protocol.test.ts`, `collection.test.ts` (`SubsetRows` is used as it is: a node's holder is one more subset name)

**Interfaces:**
- Consumes: the wire of Tasks 4 and 5; `ExpandPath` (Task 7); facts X3, X4, X5 (Task 1).
- Produces:

```ts
// protocol.ts
export const PROTOCOL_VERSION = 3
export interface ExpandedNode { path: string; collection: string; rows: Row[]; capped?: string[] }
// ClientMessage sub: ...; expand?: string[]
// ServerMessage: snapshot gains expanded?: ExpandedNode[]; change gains path?: string;
//                { t: 'cap'; sub: string; seq: number; path: string; parent: string; capped: boolean }
// ServerErrorCode gains 'invalid_expand'
// connection.ts
export interface SubscriptionQuery { where: Expr | null; orderBy?: OrderTerm[]; limit?: number; expand?: string[] }
export type ExpandedChange =
    | { path: string; event: 'insert' | 'update'; row: Row }
    | { path: string; event: 'delete'; id: string }
    | { path: string; event: 'cap'; parent: string; capped: boolean }
interface SubscriptionHandlers { onSnapshot(rows: Row[], until?: UntilValue, expanded?: ExpandedNode[]): void; ...; onExpanded?(change: ExpandedChange): void }
// a subscription with `expand` never sends `since`
// registry.ts
export interface FiledTarget {
    readonly address: string
    /** Runs `compute` on the target's holder table and writes its result to the target's store in one transaction; returns the store's receipt. Starts and holds the target's sync first when needed. */
    file(compute: (rows: SubsetRows) => CollectionWrite[]): Promise<void>
    /** Holds the target live (startSyncImmediate when idle, and a subscribeChanges hold); the result ends the hold. */
    hold(): () => void
}
export interface Registry { register(address: string, target: FiledTarget): void; target(address: string): FiledTarget | undefined; nodesTargeting(address: string): ReadonlySet<NodeMirror> }
export function registryOf(connection: Connection): Registry
// expand.ts
export interface NodeMirror {
    readonly path: string; readonly collection: string; readonly parent: NodeMirror | null; readonly link: { kind: 'forward' | 'back'; field: string }
    readonly holder: string                    // `x:<parent address>:<owner>:<path>`
    keys: Map<string, number>                  // forward: link value -> count
    parents: Set<string>                       // back
    capped: Set<string>                        // back
    live: boolean                              // its subset is established and has no failure
}
export interface ExpandMirror { readonly nodes: NodeMirror[]; links: Map<string, Map<string, string | null>> }   // links: path ('' for the root) -> member id -> forward link values
export function expandNodes(paths: readonly string[], root: CompiledCollection & { address: string }, schemaOf: (address: string) => CompiledCollection | undefined): NodeMirror[]   // the client's copy of the plan (breadth-first, prefixes)
// collection.ts
export interface FerrobaseCollectionOptions<C extends CollectionHandle> { connection: Connection; package?: string; collection: C; alwaysFetchRelations?: readonly ExpandPath<C>[] }
export type FerrobaseCollection<C extends CollectionHandle> = Collection<FerrobaseRow<C>, string, ...> & { fetchRelations<const P extends readonly ExpandPath<C>[]>(...paths: P): FerrobaseCollection<C> }
export function createFerrobaseCollection<C extends CollectionHandle>(options: FerrobaseCollectionOptions<C>): FerrobaseCollection<C>
```

The behaviour is spec section 7.1 to 7.5 (without covered loads, which are Task 9): registration (a second registration of one address throws); `unregistered_collection` before any `sub`; the view of `fetchRelations` (fact X3); the demand key with the expand list; filing a snapshot's nodes deepest first, then the root (or the order of fact X5); `change` with `path` and `cap` to the node's holder and mirror; release of the node holders and the hold at `end`; a snapshot after a reconnect applied as a diff to every holder.

- [ ] **Step 1: Unit tests.** `expandNodes` gives the server's order; the mirror's keys, parents and capped sets after a snapshot and after each kind of frame; holders: a row held by two nodes and by an own subset leaves the target only when the last lets go; `unregistered_collection`; a second registration throws; the demand key includes the expand list; a `sub` with `expand` never carries `since` after a resumed `ready`; `fetchRelations` returns one cached view per path set and the view's loads send the paths, also the first load of an unordered query, which runs inside `subscribeChanges` before the subscription is in the `WeakMap` (fact X3: the adapter keeps the "view that is subscribing now" beside the `WeakMap` and a load whose subscription is not in the map uses it).
- [ ] **Step 2: Real-server tests (`expand.test.ts`).** The bullet "Client (vitest, real server)" of spec section 12 for filing: the two queries of spec section 7.6 show the related rows; changes on another connection (a link change, a target change, a child insert and delete) show; a reconnect snapshot gives no moment without a held row (recorded through the collections' change events). The socket count of `sub` frames is recorded here and asserted in Task 9.
- [ ] **Step 3:** See them fail; implement. All checks, including e2e. Commit: `feat(client): expanded rows filed into their own collections under holders`.

---

### Task 9: Covered loads

**Files:**
- Create: `client/tests/expand-cover.test.ts`
- Modify: `client/src/expand.ts`, `client/src/collection.ts`; `client/tests/expand.test.ts`

**Interfaces:**
- Consumes: Task 8's `NodeMirror`, `Registry.nodesTargeting`, `Subset`; 2a's `translateLoad`, tie loads; facts X1, X2 (Task 1).
- Produces:

```ts
// expand.ts
export interface Cover { field: string; values: Scalar[] }
/** The `inArray(field, values)` or `eq(field, value)` of a load's `where`, alone or as a conjunct of its top `and`; null for a load with a limit, an offset or a cursor, or with no such conjunct. */
export function coverOf(options: LoadSubsetOptions): Cover | null
/** The live node that covers the load: forward on `id` with every value a key, or back on its field with every value a parent that is not capped; null when none. */
export function coveringNode(cover: Cover, nodes: ReadonlySet<NodeMirror>): NodeMirror | null
```

Spec section 7.4: a covered load sends no `sub`, takes one reference on the covering subset, and `loadSubset` returns `true`; it is checked before `translateLoad`. After each frame of a subset with `expand`, the adapter checks the loads that it covers; one that lost its cover is promoted (a normal subset for its translated query; its acquisition moves; the reference on the old subset is given back). A tie load is covered by a window only when their expand lists are equal.

- [ ] **Step 1: Unit tests (`expand-cover.test.ts`).** The bullet "Client unit" of spec section 12 for covers; a covered `inArray` of 150 values does not fail; a node whose subset has not applied its first snapshot, or has failed, covers nothing; the covering subset does not end while a covered load holds it; promotion when the parent leaves, when the link changes, and when the parent becomes capped.
- [ ] **Step 2: Real-server tests (`expand.test.ts`).** Assert the socket counts of Task 8 step 2: one `sub` (for `notes/notes`) and none for `notes/authors` or `notes/comments`; a second live query that joins authors while a first one holds the expansion, then the first one's parent leaves: the second query's join stays correct after the promotion's snapshot.
- [ ] **Step 3:** See them fail; implement. All checks, including e2e. Commit: `feat(client): joins and includes on expanded rows are served from the store`.

---

### Task 10: The example's author names

**Files:**
- Create: `example/packages/notes/migrations/0003_authors.sql` (written by `ferrobase migrate generate`, never by hand), `e2e/expand.spec.ts`
- Modify: `example/packages/notes/schema.ts`, `example/lib/db.ts`, `example/app/index.tsx`; `e2e/notes.spec.ts` (only if a selector moves)

**Interfaces:**
- Consumes: `createFerrobaseCollection`, `alwaysFetchRelations` (Task 8); covered loads (Task 9).
- Produces: spec section 9, expand: the `authors` collection, the field `notes.author`, the "Your name" field (`testID="author-name"`, a save button `testID="author-save"`), each list row's author text `testID="note-author-<id>"`. The example reads authors with a `left` join (never an `inner` join: fact X1).

- [ ] **Step 1: Schema and migration.** Add `authors` and `notes.author` as spec section 9 says; run `./target/release/ferrobase migrate generate --app example` and commit its file; `migrate check --app example` passes.
- [ ] **Step 2: Browser test (`expand.spec.ts`).** Spec section 9, expand. The test waits for each page's list to show the server's notes before it reads anything; it reads Alice's WebSocket frames through `page.on('websocket')` and asserts no `sub` with `"collection":"notes/authors"`; no console error.
- [ ] **Step 3:** See it fail; implement. All checks, including e2e three times in a row. Commit: `feat(example): note authors through an expand`.

---

### Task 11: Documents

**Files:**
- Modify: `README.md`; `docs/specs/2026-11-30-ferrobase-design.md`; `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md`

**Interfaces:**
- Consumes: the built result and the task reports.
- Produces: documents that agree with the code.

- [ ] **Step 1: README.** A section "Expand": `createFerrobaseCollection`, `alwaysFetchRelations`, `fetchRelations`, the path rules (forward, `<child>_via_<field>`, depth 3, the package scope, no link field with a read rule), the two queries of spec section 7.6 (a `left` join or an include; an `inner` join can make a plain subscription that loads the whole target, fact X1), the index that a back-relation needs on the child's relation field (`invalid_expand` otherwise), covered loads, the cap and "complete", the limits and error codes, the snapshot on reconnect; protocol version 3 in "Sync protocol".
- [ ] **Step 2: The overall design.** Section 5, "Queries": the expand sentence says "built (part 2b-2)", with the server-computed expansion and the snapshot on reconnect. Section 5, "Reconnect": a `sub` with `expand` takes a snapshot. Section 12: the 2b row is marked built. Change nothing else.
- [ ] **Step 3: The 2b spec.** `Status: built`; a section "Changes made during the build (2b-2)" with each ruling of the build that changed the expand design.
- [ ] **Step 4:** All checks. Commit: `docs: expand of part 2b-2`.
