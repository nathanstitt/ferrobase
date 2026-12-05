# Sync 2b-1: live aggregates: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A client asks for a live aggregate (`count`, `sum`, `avg`, `min`, `max`) of one collection, with a filter and at most 2 group fields; the server computes it in SQL under the read rule, sends the groups, and sends their changes after commits, at most once per 250 ms for each aggregate. The adapter gives the groups as a small read-only TanStack DB collection.

**Architecture:** The data crate gets an aggregate request type, its validation (no field with a read rule), one SQL statement with `GROUP BY`, and `Database::query_aggregate`, proved equal to an in-memory model. The sync crate gets protocol version 2 with the message pair `agg` / `aggSnapshot` / `aggChange`, a per-connection aggregate state (groups, `synced_seq`, a dirty flag), and a timer in the connection's task loop that runs a dirty aggregate again when `AGGREGATE_INTERVAL` has passed. The client gets `Connection.aggregate`, `compileFilter` and `ferrobaseAggregate`.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37 (`libsqlite3-sys` 0.35, bundled SQLite), axum 0.8, tokio, proptest; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 and `@tanstack/react-db` 1.0.0-rc.1.6 (exact), vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md` (binding): sections 4, 5, 8, 9 (aggregates), 10, 11, 12 (aggregates), 13 (facts A-a to A-d). It builds on `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (protocol, limits, pending query) and `docs/specs/2026-12-01-data-core-1b-rules-design.md` (rules, masked filters, dependent collections).

## Global constraints

- Work in the worktree `/Users/nas/code/ferrobase-5a`, branch `sync-2b`. Shell commands there usually run outside the Bash sandbox.
- One binary. Rust only at build and run time of Ferrobase; Node is a test tool only (vitest, Playwright, the e2e proxy). pnpm or npm only, never Bun. No Docker.
- Every Cargo command runs with `CARGO_HOME=$HOME/code/vendor/cargo`.
- Every task ends with all of these green: `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`. A task that touches `client/`, `example/`, `e2e/`, the binary or the wire also runs: `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/`; `pnpm exec playwright test` in `e2e/` (port from `FERROBASE_E2E_PORT`); `./target/release/ferrobase migrate check --app example`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, force serial runs, add a retry or a sleep, skip a test, or add `#[allow]`. A wait in a test waits on an event (a frame, a `commit` of a known number, a `pong` after a `ping`, a test seam that resolves), never on a time, except where the behaviour under test is a time (idle timeout, trim, write wait, the aggregate interval), which uses a test clock or test durations.
- A test never asserts an upper bound on elapsed wall-clock time. An e2e test reads a baseline value from the page only after the server's rows reached the page. (Two CI failures of this project came from exactly these two faults.)
- Library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`, no `#[allow]`, no `unwrap` or `expect` on a path that input reaches.
- SQL: a value is always a bound parameter. An identifier in SQL text comes only from a validated schema name (`table()`, quoted field names) or a constant of the code.
- Every operator, order, range and aggregate gives the same result in SQLite and in the in-memory model, proved by a differential or property test (part 1b's method); the only tolerance is the one of spec section 8.4 (real `sum` and `avg`).
- `tracing` for new operations: ids, names, counts, codes, sequence numbers; never row values, filter values, group key values or measure values.
- Wire: only what the spec's section 5 names changes. TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude.
- Documents, comments and messages: ASD-STE100 Simplified Technical English (short sentences, active voice, one meaning for each word).

## Review focus

1. A group value that differs from what the in-memory model computes over the rows that the user may read: a row the read rule hides is counted; a hidden field changes a filter's result other than as null; a null is counted; text `min`/`max` not by bytes; an int `avg` that is not the exact sum divided once.
2. A field with a read rule that can be aggregated or grouped, for any user.
3. An integer above 2^53 − 1 on the wire.
4. A live aggregate that misses a change after the stream is idle (a commit that does not make it dirty, a dependency of an `exists` rule, a dirty flag lost across a busy period or a reconnect), or that runs more than once per interval.
5. A version-1 connection that can send `agg`, or that gets a version-2 frame; `ready.protocol` not the `hello`'s version.
6. A limit that a client can bypass (`MAX_AGGREGATES`, `MAX_SUBSCRIPTIONS` shared, `MAX_GROUPS`), or an `unsub` that does not free an aggregate.

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `client/tests/aggregate-facts.test.ts` | `crates/ferrobase-data/tests/sqlite_facts.rs`; spec section 13 (facts A-a to A-d) |
| 2 | `crates/ferrobase-data/src/aggregate.rs`, `crates/ferrobase-data/tests/aggregate.rs`, `crates/ferrobase-data/tests/aggregate_differential.rs` | `crates/ferrobase-data/src/database.rs`, `lib.rs` |
| 3 | `crates/ferrobase-sync/tests/aggregates.rs` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/envelope.rs` |
| 4 | — | `crates/ferrobase-sync/src/server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/aggregates.rs`; `crates/ferrobase/src/main.rs`, `lib.rs`; `crates/ferrobase/tests/serve.rs` |
| 5 | `client/src/aggregate.ts`, `client/tests/aggregate.test.ts`, `client/tests/aggregate-types.test.ts` | `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/schema.ts`, `client/src/index.ts`; `client/tests/connection.test.ts`, `protocol.test.ts` |
| 6 | `crates/ferrobase-sync/tests/aggregates_property.rs` | `crates/ferrobase-sync/src/test_support.rs` |
| 7 | `e2e/aggregates.spec.ts` | `example/lib/db.ts`, `example/app/index.tsx` |
| 8 | — | `README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (sections 5 and 12); the 2b spec |

## Pre-flight: tasks that share a file or an interface

Each later task builds on the earlier one's result; it adds and does not rename. A task that finds the earlier interface wrong stops and reports.

| Tasks | Shared file or interface | What each one owns |
|---|---|---|
| 2, 3, 4, 6 | `AggregateQuery`, `Measure`, `AggregateFn`, `Group`, `AggregateSnapshot`, `query_aggregate`, the `QueryError` codes | 2 defines them; 3, 4 and 6 use them as they are |
| 3, 4 | `crates/ferrobase-sync/src/server.rs`: `Session`, `Connection`, the pending query slot, `Hub` | 3: `Session.protocol`, `Session.aggregates`, `PendingQuery`, the `agg` snapshot. 4: `LiveAggregate.dirty`/`last_run`, the timer branch, `aggChange`, `Hub::aggregate_queries`, `Hub::aggregates_settled` |
| 3, 4 | `crates/ferrobase-sync/tests/aggregates.rs` | 3: parse, gating, snapshot, limits. 4: live changes, the bound, ended aggregates |
| 3, 5 | the wire `agg`, `aggSnapshot`, `aggChange`, `PROTOCOL_VERSION` 2 | 3 the server, 5 the client; the JSON of spec section 5 |
| 4, 6 | `Limits::aggregate_interval`, `Hub::aggregates_settled` | 4 defines them; 6 uses them |
| 3, 4, 6 | `crates/ferrobase-sync/src/test_support.rs` | each adds helpers; none changes an existing helper's meaning |
| 5, 7 | `ferrobaseAggregate`, `compileFilter` | 5 defines them; 7 uses them in the example |
| 1, 8 | the 2b spec | 1: section 13 facts A-a to A-d. 8: status and "Changes made during the build" (aggregates) |

---

### Task 1: The facts of aggregates

**Files:**
- Create: `client/tests/aggregate-facts.test.ts`
- Modify: `crates/ferrobase-data/tests/sqlite_facts.rs`; `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md` (section 13, item 2: record each fact)

**Interfaces:**
- Consumes: nothing new.
- Produces: the facts A-a to A-d, each "Proved", "Refuted" or "Changed", with the file and line in `client/node_modules/@tanstack/db/src` or the SQLite version and statement.

- [ ] **Step 1: Fact A-a.** In `aggregate-facts.test.ts`, a TanStack DB collection with a recording `loadSubset` (the pattern of `client/tests/facts.test.ts`) and 20 rows; a live query `groupBy(owner)` with `count(id)`. Record the loads as JSON and assert them; assert that the result counts only the rows that the loads returned. Cite `types.ts` 338-379.
- [ ] **Step 2: Fact A-b.** A collection with no `onInsert`, `onUpdate`, `onDelete`: `insert`, `update` and `delete` throw. Record the error class and message.
- [ ] **Step 3: Fact A-d.** An eager collection whose `sync` calls `markReady()` only after a first frame (a timer of the fake clock), and one that calls `fail(error)` before it: record `status`, `isReady()`, `preload()` and `health.failureReason` in each case.
- [ ] **Step 4: Fact A-c.** In `sqlite_facts.rs`, on a STRICT table in a temporary database: `SELECT sqlite_version()`; the error text of `SUM` over two values of `9007199254740991 * 1024`; `SUM` of 0.1 repeated 10 times and of `[1e16, 1.0, -1e16]` against a plain f64 sum in id order; `MIN`/`MAX` of `'B'`, `'a'`, `'é'`, `'z'` with `COLLATE BINARY`; `MIN` of a bool column (0 and 1); `GROUP BY` of a column with two nulls (one group); `SELECT COUNT(*), SUM(x) FROM t WHERE 0` (one row: 0 and null). Assert each result.
- [ ] **Step 5:** Write each fact into spec section 13 with its consequence for Tasks 2, 4 and 5. If A-c shows that `SUM` of reals equals the plain sum in id order on every case, the spec's tolerance stays (the order is not defined). All checks. Commit: `test: facts of TanStack DB and SQLite for live aggregates`.

---

### Task 2: Aggregates in the data layer

**Files:**
- Create: `crates/ferrobase-data/src/aggregate.rs`, `crates/ferrobase-data/tests/aggregate.rs`, `crates/ferrobase-data/tests/aggregate_differential.rs`
- Modify: `crates/ferrobase-data/src/database.rs`, `lib.rs`

**Interfaces:**
- Consumes: `Collection::check_filter`, `Collection::filter_sql`, `RowRule::to_sql`, `Database::with_reader`, `read_seq`, `MAX_INT`, the facts A-c (Task 1).
- Produces:

```rust
// ferrobase-data::aggregate
pub const MAX_GROUP_FIELDS: usize = 2;
pub const MAX_MEASURES: usize = 8;
pub const MAX_GROUPS: usize = 1_000;
pub const MAX_MEASURE_NAME_BYTES: usize = 64;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)] #[serde(rename_all = "lowercase")]
pub enum AggregateFn { Count, Sum, Avg, Min, Max }
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)] #[serde(deny_unknown_fields)]
pub struct Measure {
    #[serde(rename = "fn")] pub function: AggregateFn,
    #[serde(default, deserialize_with = "present")] pub field: Option<String>,   // "field": null is refused at parse (a private `present` helper in aggregate.rs, as protocol.rs has)
    #[serde(rename = "as")] pub name: String,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AggregateQuery { pub group_by: Vec<String>, pub measures: Vec<Measure> }
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group { pub key: Vec<Scalar>, pub values: BTreeMap<String, Scalar> }   // wire {"key": [...], "values": {...}}
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSnapshot { pub groups: Vec<Group>, pub seq: u64 }              // groups in key order (the SQL's ORDER BY)
#[derive(Debug, thiserror::Error)] #[non_exhaustive]
pub enum AggregateError {
    NoMeasures, TooManyMeasures { limit: usize }, TooManyGroupFields { limit: usize },
    UnknownField { field: String }, HiddenField { field: String }, GroupKind { field: String, kind: &'static str },
    MeasureKind { function: AggregateFn, field: String, kind: &'static str }, FieldNeeded { function: AggregateFn },
    BadName { name: String }, DuplicateName { name: String }, DuplicateGroupField { field: String },
}
impl Collection { pub fn check_aggregate(&self, query: &AggregateQuery) -> Result<(), AggregateError>; }   // spec section 8.2; does not depend on the user
// ferrobase-data::database
QueryError::InvalidAggregate(AggregateError)       // code "invalid_aggregate"
QueryError::TooManyGroups { limit: usize }         // code "too_many_groups"
QueryError::AggregateOverflow { measure: String }  // code "aggregate_overflow"
impl Database {
    pub fn query_aggregate(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, query: &AggregateQuery) -> Result<AggregateSnapshot, QueryError>;
}
```

`lib.rs` re-exports `pub mod aggregate` and its public items. The SQL is exactly spec section 8.3; the values follow section 8.4 (a bool `min`/`max` is sent as `Scalar::Bool`; an int `sum` outside ±`MAX_INT`, or SQLite's overflow error, is `AggregateOverflow` naming the measure's `as`).

- [ ] **Step 1: Fixed tests (`aggregate.rs`).** Each `AggregateError` (one test each); `check_aggregate` refuses a field with a read rule for every user (no user is passed); the fixed cases of spec section 12 ("Fixed cases"); `query_aggregate` with a filter on a hidden field (null where hidden); a dependent collection; one read transaction (a writer thread commits in a loop while the test checks that each snapshot's `count` equals the rows of a `query` at the same `seq`, part 1b's method).
- [ ] **Step 2: Differential test (`aggregate_differential.rs`).** The bullet "Aggregate differential" of spec section 12, 2000 cases. The model is in the test: it reads `Database::query` for the user with the same filter (the rows that the user may read), and groups and computes in memory by spec section 8.4 (i128 for int sums; `MAX_INT` overflow; bytes for text; nulls ignored; one group `[]` with no `groupBy`). Exact comparison, except real `sum` and `avg` (relative 1e-9). Keep the regression file.
- [ ] **Step 3:** See them fail; implement. All checks. Commit: `feat(data): aggregates of one collection under its read rule, proved against an in-memory model`.

---

### Task 3: The `agg` message and its snapshot on the server

**Files:**
- Create: `crates/ferrobase-sync/tests/aggregates.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/envelope.rs` (`ready.protocol` and the version range)

**Interfaces:**
- Consumes: `AggregateQuery`, `Measure`, `Group`, `query_aggregate`, the `QueryError` codes (Task 2); 2a's pending `sub` machinery.
- Produces:

```rust
// ferrobase-sync::protocol
pub const PROTOCOL_VERSION: u32 = 2;
pub const MIN_PROTOCOL_VERSION: u32 = 1;
pub const AGGREGATE_PROTOCOL: u32 = 2;
ClientMessage::Agg {
    id: String, collection: String,
    r#where: Option<serde_json::Value>,                                     // required key, may be null
    #[serde(default, deserialize_with = "present")] group_by: Option<Vec<String>>,
    measures: Vec<Measure>,
}
ServerMessage::AggSnapshot { agg: String, seq: u64, groups: Vec<Group> }
ServerMessage::AggChange { agg: String, seq: u64, upserts: Vec<Group>, deletes: Vec<Vec<Scalar>> }
// ferrobase-sync::server
pub const MAX_AGGREGATES: usize = 16;
struct Session { ..., protocol: u32, aggregates: BTreeMap<String, LiveAggregate> }      // ids shared with `subscriptions`
struct LiveAggregate { collection: CollectionName, filter: Option<Expr>, query: AggregateQuery, groups: BTreeMap<Vec<Scalar>, BTreeMap<String, Scalar>>, synced_seq: u64 }
enum PendingQuery { Sub(PendingSub), Agg(PendingAgg) }                                    // the one pending slot of 2a
```

`ready.protocol` is the `hello`'s version. `agg` with an `id` longer than `MAX_ID_BYTES` is `invalid_message` with no id (as `sub`). After the parse, `agg` on a session below `AGGREGATE_PROTOCOL` is `invalid_message` with its id. An `agg` id that names a live `sub` or `agg`, and a `sub` id that names a live `agg`, is `invalid_message`. `subscriptions.len() + aggregates.len() >= MAX_SUBSCRIPTIONS` is `too_many_subscriptions`; `aggregates.len() >= MAX_AGGREGATES` is `too_many_aggregates`. `unsub` removes either. An `agg` takes a message token, waits for a `SUB_QUERY_PERMITS` permit and runs `query_aggregate` as a pending query (the connection keeps reading, as 2a section 10); the answer is `aggSnapshot` or `error` with the id. This task keeps the groups and `synced_seq`; Task 4 makes them live.

- [ ] **Step 1: Tests (`aggregates.rs`, part 1).** The JSON of spec section 5 for `agg`, `aggSnapshot` and `aggChange` parses and serializes exactly; `"groupBy": null` and `"measures": null` are `invalid_message`; a version-1 `hello` gets `ready` with `protocol: 1` and its `agg` is `invalid_message`; a version-2 `hello` gets `protocol: 2`; version 3 gets `unsupported_protocol` with `supported: {min: 1, max: 2}`; `invalid_aggregate` for a hidden field and an unknown field; `too_many_groups`; `aggregate_overflow`; the shared id space; the 17th aggregate is `too_many_aggregates`; 99 subs and 1 aggregate fill `MAX_SUBSCRIPTIONS`; `unsub` frees an aggregate's place; an `agg` waits for a permit while a `ping` gets `pong` (2a's pending test, with `agg`).
- [ ] **Step 2:** Update `envelope.rs` for `ready.protocol` and the new range. See the tests fail; implement. All checks. Commit: `feat(sync): protocol 2 with an aggregate query and its snapshot`.

---

### Task 4: Live aggregates

**Files:**
- Modify: `crates/ferrobase-sync/src/server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-sync/tests/aggregates.rs`; `crates/ferrobase/src/main.rs`, `lib.rs` (the hidden flag); `crates/ferrobase/tests/serve.rs`

**Interfaces:**
- Consumes: Task 3's `LiveAggregate`, `query_aggregate`, `Schema::dependents_of`, `FEED_QUERY_PERMITS`.
- Produces:

```rust
// ferrobase-sync::limits
pub const AGGREGATE_INTERVAL: Duration = Duration::from_millis(250);
pub struct Limits { ..., pub aggregate_interval: Duration }          // Default: AGGREGATE_INTERVAL
// ferrobase-sync::server
struct LiveAggregate { ..., dirty: bool, last_run: tokio::time::Instant }
impl Hub {
    /// The live aggregate queries that ran since the hub started (not the snapshots). A test seam.
    pub fn aggregate_queries(&self) -> u64;
    /// Resolves when no aggregate of any connection is dirty or running. A test seam.
    pub async fn aggregates_settled(&self);
}
// ferrobase (binary): hidden flag --aggregate-interval-ms <MS> (0 or more)
```

The rules are spec section 8.5: a commit above `synced_seq` that changes the collection, or a collection in `Schema::dependents_of` of a changed one that is the aggregate's, sets `dirty` (no query in the commit's step). The task loop gets one more branch: a `sleep_until` of the earliest `last_run + aggregate_interval` over the dirty aggregates; when it fires and the connection is not busy, it runs each due aggregate inline (a feed permit each), diffs the groups, and sends `aggChange` only when they changed; `synced_seq` becomes the query's `seq`. A storage error closes the connection; `too_many_groups` and `aggregate_overflow` end the aggregate with `error` and its id.

- [ ] **Step 1: Tests (`aggregates.rs`, part 2).** The live bullets of "Protocol" in spec section 12, with `aggregate_interval` 0 through `HubConfig` (and 1 hour for the bound test). Each test waits for an `aggChange` whose `seq` is at or above the write's number, or, where no change is expected, for the write's `commit` frame, then `Hub::aggregates_settled()`, then `ping` and `pong`, then asserts no `aggChange` came. Also: an aggregate that is dirty while a `sub` is pending runs after the answer; a group's values that do not change give no frame; a dependent collection's aggregate changes after a dependency write.
- [ ] **Step 2: Binary.** `--aggregate-interval-ms` reaches `Limits::aggregate_interval`; a test of `crates/ferrobase/tests/serve.rs` checks that the flag parses and that a negative or text value is a usage error.
- [ ] **Step 3:** See them fail; implement. All checks. Commit: `feat(sync): live aggregates that run again at most once per interval`.

---

### Task 5: Aggregates in the client

**Files:**
- Create: `client/src/aggregate.ts`, `client/tests/aggregate.test.ts`, `client/tests/aggregate-types.test.ts`
- Modify: `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/schema.ts`, `client/src/index.ts`; `client/tests/connection.test.ts`, `protocol.test.ts`

**Interfaces:**
- Consumes: the wire of Task 3 and Task 4; the facts A-b and A-d (Task 1).
- Produces:

```ts
// protocol.ts
export const PROTOCOL_VERSION = 2
export type AggregateFn = 'count' | 'sum' | 'avg' | 'min' | 'max'
export interface Measure { fn: AggregateFn; field?: string; as: string }
export interface AggregateGroup { key: Scalar[]; values: Record<string, Scalar> }
// ClientMessage: { t: 'agg'; id: string; collection: string; where: Expr | null; groupBy?: string[]; measures: Measure[] }
// ServerMessage: { t: 'aggSnapshot'; agg: string; seq: number; groups: AggregateGroup[] }
//                { t: 'aggChange'; agg: string; seq: number; upserts: AggregateGroup[]; deletes: Scalar[][] }
// ServerErrorCode gains 'invalid_aggregate' | 'too_many_groups' | 'aggregate_overflow' | 'too_many_aggregates'
// connection.ts
export interface AggregateQuery { where: Expr | null; groupBy: string[]; measures: Measure[] }
export interface AggregateHandlers { onSnapshot(groups: AggregateGroup[]): void; onChange(upserts: AggregateGroup[], deletes: Scalar[][]): void; onError?(error: FerrobaseError): void }
Connection.aggregate(collection: string, query: AggregateQuery, handlers: AggregateHandlers): () => void
// schema.ts
export type RowRefs<C extends CollectionHandle> = /* the typed row of the collection's rules (RowProxy of its fields) */
export function compileFilter<C extends CollectionHandle>(handle: C, where: (row: RowRefs<C>) => RuleExpr): Expr   // throws FerrobaseError 'unsupported_expression' for `user` or `exists`
// aggregate.ts
export interface FerrobaseAggregateOptions<C extends CollectionHandle, G extends readonly GroupField<C>[], M extends readonly MeasureOf<C>[]> {
    connection: Connection; package?: string; collection: C
    where?: (row: RowRefs<C>) => RuleExpr; groupBy?: G; measures: M
}
export type AggregateRow<C, G, M>   // { key: string } & { [K in G[number]]: InferRow<C>[K] } & { [X in M[number] as X['as']]: count → number; sum, avg → number | null; min, max → InferRow<C>[field] | null }
export function ferrobaseAggregate<C extends CollectionHandle, const G extends readonly GroupField<C>[] = [], const M extends readonly MeasureOf<C>[] = never>(
    options: FerrobaseAggregateOptions<C, G, M>
): CollectionConfig<AggregateRow<C, G, M>, string>
```

The connection sends `agg` through its paced send queue (as `sub`), routes `aggSnapshot`, `aggChange` and `error` with the id to the handlers, and after every `ready` (resumed or not) sends `agg` again with no `since`. A `rate_limited` `error` with the id sends it again after `RATE_RETRY_MS` (as `sub`). The collection is `syncMode: 'eager'`; its key is `row.key`; `markReady()` after the first `aggSnapshot`; a refusal before it calls `fail(error)`; an `error` after it calls `reportError(error)` and the rows stay; a later `aggSnapshot` (after a reconnect) is applied as a diff in one store transaction. `index.ts` exports `ferrobaseAggregate`, `compileFilter` and the types.

- [ ] **Step 1: Unit tests.** `compileFilter`: the operators of the builder give the wire tree; `user` and `exists` throw `unsupported_expression`. Fake socket: `agg` is paced and resent after `ready`; `aggChange` applies upserts and deletes; a reconnect's `aggSnapshot` replaces the rows by a diff (the collection's change events show only the real differences); writes throw (fact A-b).
- [ ] **Step 2: Type tests (`aggregate-types.test.ts`).** `AggregateRow` of the example's notes: `count` is `number`; `max` of `title` is `string | null`; a group field `owner` is `string`; a measure on an unknown field, a `groupBy` of three fields, and a field with a read rule (a fixture collection) are type errors where the types can see them.
- [ ] **Step 3: Real-server tests (`aggregate.test.ts`).** The "Client" bullet of the aggregates in spec section 12.
- [ ] **Step 4:** See them fail; implement. All checks, including e2e. Commit: `feat(client): live aggregates as a read-only collection`.

---

### Task 6: The aggregate property test

**Files:**
- Create: `crates/ferrobase-sync/tests/aggregates_property.rs`
- Modify: `crates/ferrobase-sync/src/test_support.rs` (a model client of aggregates that applies `aggSnapshot` and `aggChange`)

**Interfaces:**
- Consumes: everything of Tasks 2 to 4; `Hub::aggregates_settled` (Task 4); the in-memory model of Task 2's differential test (move it into `test_support.rs` or a shared test module, without a change of meaning).
- Produces: the bullet "Aggregate property test" of spec section 12.

- [ ] **Step 1:** The test, 300 cases: a schema with a plain collection (every kind, a field read rule) and a dependent collection with its dependency; aggregates by random users with random filters, `groupBy` and measures; random batches; disconnects at random points (also between a commit and its `commit` frame, and while an aggregate is dirty) and reconnects. The waits are those of the spec bullet. Assert also that both a reconnect `aggSnapshot` and a live `aggChange` happened over the run.
- [ ] **Step 2:** Run it in `--release` too and record its time in the report (not asserted). See any failure as a defect of the code under test: fix it at its cause, keep the regression file. All checks. Commit: `test(sync): a property test of live aggregates over random histories`.

---

### Task 7: The example's live count

**Files:**
- Create: `e2e/aggregates.spec.ts`
- Modify: `example/lib/db.ts`, `example/app/index.tsx`

**Interfaces:**
- Consumes: `ferrobaseAggregate`, `compileFilter`'s builder (Task 5).
- Produces: the example's "Public notes: N" (spec section 9) with `testID="public-count"`; `publicCountCollection` in `example/lib/db.ts`.

- [ ] **Step 1: Browser test.** Spec section 9, aggregates: Alice's page; the test waits until her list shows the server's seeded notes, THEN reads the count (the baseline); Bob adds a public note through his page; Alice's count is the baseline + 1; Bob makes it private; the count is the baseline. No console error. The test waits on the page's text (Playwright's `expect(...).toHaveText`), never on a time.
- [ ] **Step 2:** See it fail; implement. All checks, including e2e three times in a row. Commit: `feat(example): a live count of public notes`.

---

### Task 8: Documents

**Files:**
- Modify: `README.md`; `docs/specs/2026-11-30-ferrobase-design.md`; `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md`

**Interfaces:**
- Consumes: the built result and the task reports.
- Produces: documents that agree with the code.

- [ ] **Step 1: README.** A section "Aggregates": the API with the example of spec section 8.8, the measures and their kinds, the numbers (section 8.4), the limits and the interval, the error codes; the protocol version 2 in "Sync protocol"; the hidden test flag is not documented.
- [ ] **Step 2: The overall design.** Section 5, "Queries": the aggregate sentence says "built (part 2b-1)" with the interval rule. Section 12: the 2b row says "2b-1 (aggregates) built; 2b-2 (expand) planned". Change nothing else.
- [ ] **Step 3: The 2b spec.** A section "Changes made during the build (2b-1)" with each ruling of the build that changed the aggregate design; `Status: 2b-1 built`.
- [ ] **Step 4:** All checks. Commit: `docs: live aggregates of part 2b-1`.
