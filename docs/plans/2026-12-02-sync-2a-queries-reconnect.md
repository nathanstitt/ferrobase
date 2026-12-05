# Sync 2a: protocol version, ordered queries, reconnect, idempotent writes and limits: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A versioned protocol; ordered and limited live queries that stay a correct prefix; reconnect that sends only what changed; writes that apply once when they are sent again; bounds on what one client can ask; the adapter on TanStack DB 1.0.

**Architecture:** The data crate gets a system column `_seq` (the commit that last changed a row), a tombstone table, a write-key table and a horizon, all written by the one writer in the write transaction. An ordered subscription is a window: a fixed range of the first order term's value, which becomes an extra condition of the subscription's filter, so the existing change feed (in memory, or by query for `exists`) keeps it live. A reconnect sends one sequence number for each subscription; the server answers with a delta (rows with `_seq` after it, and tombstones) or a snapshot. The adapter maps TanStack DB 1.0's `loadSubset` (where, orderBy, limit, offset, cursor) onto these windows.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37, axum 0.8 with WebSockets, tokio, sha2, getrandom, proptest; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 and `@tanstack/react-db` 1.0.0-rc.1.6 (exact), vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (binding). It builds on `docs/specs/2026-11-30-thin-slice-design.md` (protocol), `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md` (migrations) and `docs/specs/2026-12-01-data-core-1b-rules-design.md` (rules and the dependent feed).

## Global constraints

- Work in the worktree `/Users/nas/code/ferrobase-5a`, branch `sync-2a`. Shell commands there usually run outside the Bash sandbox.
- One binary. Rust only at build and run time of Ferrobase; Node is a test tool only (vitest, Playwright, the e2e proxy). pnpm or npm only, never Bun. No Docker.
- Every Cargo command runs with `CARGO_HOME=$HOME/code/vendor/cargo`.
- Every task ends with all of these green: `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_HOME=$HOME/code/vendor/cargo CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace`. A task that touches `client/`, `example/`, `e2e/`, the binary or the wire also runs: `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`; `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/`; `pnpm exec playwright test` in `e2e/` (port from `FERROBASE_E2E_PORT`); `./target/release/ferrobase migrate check --app example`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, force serial runs, add a retry or a sleep, skip a test, or add `#[allow]`. A wait in a test waits on an event (a frame, a `commit` of a known number), never on a time, except where the behaviour under test is a time (idle timeout, trim, write wait), which uses a test clock or test durations.
- Library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`, no `#[allow]`, no `unwrap` or `expect` on a path that input reaches.
- SQL: a value is always a bound parameter. An identifier in SQL text comes only from a validated schema name (`table()`, quoted field names) or a constant of the code.
- Every operator, order and range gives the same result in SQLite and in the in-memory check, proved by a differential or property test (part 1b's method).
- `tracing` for new operations: ids, names, counts, codes, sequence numbers; never row values, filter values, `until` values or write keys.
- Wire: only what the spec's section 5 names changes. TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude.
- Documents, comments and messages: ASD-STE100 Simplified Technical English (short sentences, active voice, one meaning for each word).

## Review focus

1. After a reconnect, by ANY path (delta, fallback snapshot, windowed, dependent, field rules, cascades, a deleted and re-made id, a trim during the gap), a client's rows differ from a fresh snapshot of its subscription: a missing row, a ghost row, a stale field.
2. A served ordered prefix has a hole: a row between the start of the order and the window's end value that the client never receives, also across pages of one query and across a reconnect.
3. Something that a user must not see reaches the user: a field value (also through the ORDER of rows, a `until` value or a delta), a row that the read rule hides. Only the ids of a delta's `deletes` may name rows that the user cannot read (accepted, spec section 8).
4. A write runs twice, a stored answer goes to another user or another payload, or a commit is stored without its key (or the reverse).
5. SQLite and the in-memory check disagree on an order or a range: nulls first or last, descending, booleans, reals, dates, text by bytes, hidden fields as null.
6. A limit that a client can bypass, or that blocks a correct client (an `unsub` or a `ping` refused, a browser that answers pings timed out).

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `client/tests/facts.test.ts`, `e2e/proxy.ts`, `e2e/facts.spec.ts` | `client/package.json`, `client/pnpm-lock.yaml`, `client/src/collection.ts`, `example/package.json`, `example/pnpm-lock.yaml`, spec section 16 |
| 2 | `crates/ferrobase/src/schema_version.rs`, `crates/ferrobase-sync/tests/envelope.rs` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`; `crates/ferrobase-data/src/database.rs`; `crates/ferrobase/src/lib.rs`; `client/src/protocol.ts`, `client/src/connection.ts`; client tests |
| 3 | `crates/ferrobase-data/src/stamp.rs`, `crates/ferrobase-data/tests/seq.rs`, `crates/ferrobase/core/migrations/0003_seq.sql`, `example/packages/notes/migrations/0002_seq.sql`, a `_seq` migration in each test app with migrations | `crates/ferrobase-data/src/database.rs`, `capture.rs`, `lib.rs`; `crates/ferrobase-migrate/src/ddl.rs`, `generate.rs` and their tests; `crates/ferrobase/src/lib.rs`, `main.rs`; `crates/ferrobase-sync/src/test_support.rs` |
| 4 | `crates/ferrobase-data/src/write_key.rs`, `crates/ferrobase-data/tests/write_keys.rs`, `crates/ferrobase-sync/tests/write_keys.rs`, `client/tests/write-retry.test.ts` | `crates/ferrobase-data/src/database.rs`, `lib.rs`; `crates/ferrobase-sync/src/protocol.rs`, `server.rs`; `client/src/protocol.ts`, `client/src/connection.ts` |
| 5 | `crates/ferrobase-data/src/order.rs`, `crates/ferrobase-data/tests/order.rs`, `crates/ferrobase-data/tests/order_differential.rs` | `crates/ferrobase-data/src/database.rs`, `schema.rs`, `lib.rs`; `crates/ferrobase-sync/src/server.rs` (the renamed constant) |
| 6 | `crates/ferrobase-sync/tests/ordered.rs` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs` |
| 7 | `client/tests/ordered.test.ts` | `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/collection.ts`, `client/src/index.ts`; `example/app/index.tsx`; `e2e/notes.spec.ts` |
| 8 | `crates/ferrobase-data/tests/delta.rs`, `crates/ferrobase-sync/tests/reconnect.rs` | `crates/ferrobase-data/src/database.rs`, `lib.rs`; `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs` |
| 9 | `client/tests/reconnect.test.ts` | `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/subset-rows.ts`, `client/src/collection.ts`; `client/tests/subset-rows.test.ts` |
| 10 | `crates/ferrobase-sync/src/limits.rs`, `crates/ferrobase-sync/tests/limits.rs`, `client/tests/keepalive.test.ts` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `lib.rs`, `test_support.rs`; `crates/ferrobase/src/lib.rs`, `main.rs`, `http.rs`; `client/src/protocol.ts`, `client/src/connection.ts` |
| 11 | `crates/ferrobase-sync/tests/reconnect_property.rs`, `e2e/reconnect.spec.ts` | `crates/ferrobase-sync/src/test_support.rs`; `e2e/proxy.ts`; `e2e/playwright.config.ts` |
| 12 | — | `README.md`; `docs/specs/2026-11-30-ferrobase-design.md`; `docs/specs/2026-11-30-thin-slice-design.md` (section 6); the 2a spec |

## Pre-flight: tasks that share a file or an interface

Each later task builds on the earlier one's result; it adds and does not rename. A task that finds the earlier interface wrong stops and reports.

| Tasks | Shared file or interface | What each one owns |
|---|---|---|
| 2, 4, 6, 8, 10 | `crates/ferrobase-sync/src/protocol.rs`: `ClientMessage`, `ServerMessage` | 2: `Hello` fields, `Ready {protocol, seq, schema_version, session, resumed}`, `Error.supported`. 4: `Write.key`. 6: `Sub.order_by/limit/until`, `Snapshot.until`, `UntilValue`. 8: `Sub.since`, `Delta`. 10: `Ping`, `Pong`, `Ready.limits`, `WireLimits` |
| 2, 4, 6, 8, 10 | `crates/ferrobase-sync/src/server.rs`: `Connection`, `Session`, `Subscription`, `Hub` | 2: `Session.session`, `Session.resumed`, `Hub::attach(database, schema_version)`. 4: keyed writes. 6: ordered `subscribe`, `Subscription.filter` is the effective filter, row counts. 8: `since`. 10: `HubConfig`, limits, close codes |
| 2, 4, 7, 9, 10 | `client/src/connection.ts` | 2: `protocol`, `resume`, `unsupported_protocol`. 4: write keys, writes kept across a reconnect. 7: `subscribe(collection, query, handlers)`, stored `until`. 9: `since`, `appliedSeq`, `delta`, back-off. 10: keepalive, close codes |
| 2, 4, 7, 9, 10 | `client/src/protocol.ts` | the TypeScript side of the same messages as the Rust rows above |
| 1, 7, 9 | `client/src/collection.ts` | 1: the TanStack DB 1.0 API (`reportError`, `reportHealthy`; `fail` is not used). 7: `translateLoad`, `tieOf`, the demand key, collation and index options. 9: `onDelta` |
| 3, 4, 5, 8 | `crates/ferrobase-data/src/database.rs` | 3: `Options` (retentions, `clock`), bookkeeping tables, `_seq`, tombstones, trim, `horizon`, `raise_horizon`, `database_id` is Task 2's. 4: `write_keyed`. 5: `query_ordered`, the snapshot cap. 8: `query_delta` |
| 3, 4 | `_writes`, `Clock`, `trim_now` | 3 makes the table and trims it; 4 reads and writes its rows |
| 5, 6, 8 | `OrderTerm`, `Extent`, `WindowEnd`, `window_range`, `effective_filter`, `MAX_SNAPSHOT_ROWS` | 5 defines them; 6 and 8 use them as they are |
| 6, 7 | wire `sub.orderBy/limit/until`, `snapshot.until` | 6 the server, 7 the client; the JSON of spec section 5 |
| 8, 9 | wire `sub.since`, `delta` | 8 the server, 9 the client |
| 2, 8 | `Session.resumed` | 2 sets it; 8 reads it as condition 1 of spec section 8 |
| 3, 8 | `_seq`, `_tombstones`, `horizon` | 3 writes them; 8 reads them |
| 4, 9 | settling of writes after a reconnect | 4 resends kept writes and settles them after the new snapshots; 9 makes "after the new snapshots or deltas" |
| 2, 3, 10 | `crates/ferrobase/src/lib.rs` `serve`, `main.rs` | 2: schema version and `attach`. 3: retention flags, `raise_horizon` after dev users. 10: `--allow-origin`, `--max-connections`, `--max-connections-per-user` |
| 1, 7, 11 | `e2e/` | 1: `proxy.ts` and a fact test. 7: the "first five notes" test. 11: `reconnect.spec.ts` and the proxy's controls |
| 3, 7 | `example/` | 3: `migrations/0002_seq.sql`. 7: the "first five notes" list |
| 3, 6, 8, 10, 11 | `crates/ferrobase-sync/src/test_support.rs` | each adds helpers; none changes an existing helper's meaning |
| 1, 12 | the 2a spec | 1: section 16 facts. 12: status and "Changes made during the build" |

---

### Task 1: TanStack DB 1.0 and the facts

**Files:**
- Create: `client/tests/facts.test.ts`, `e2e/proxy.ts`, `e2e/facts.spec.ts`
- Modify: `client/package.json`, `client/pnpm-lock.yaml`, `client/src/collection.ts`, `example/package.json`, `example/pnpm-lock.yaml`, `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (section 16: record the facts)

**Interfaces:**
- Consumes: nothing new.
- Produces: `@tanstack/db` `1.0.0-rc.1.6` exact in `client` (peer and dev) and `example`; `@tanstack/react-db` `1.0.0-rc.1.6` exact in `example`. The facts A to G of spec section 16, each "Proved", "Refuted" or "Changed" with the file and line in `node_modules/@tanstack/db/src`. `e2e/proxy.ts`:

```ts
export interface Proxy { port: number; cut(): void; hold(): void; release(): void; close(): Promise<void> }
export function startProxy(targetPort: number): Promise<Proxy>   // cut: destroys every open pair; hold: new connections wait; release: they go through
```

- [ ] **Step 1: Upgrade.** Pin the versions. Change `collection.ts` only where the 1.0 API forces it: `markError` is gone; a subscription that the server ends after its first snapshot calls `reportError(error)` and, when the last failed demand ends, `reportHealthy(error)`; a refusal before the first `markReady()` is not possible (the adapter calls `markReady()` at once), so `fail` is not used. Update the header comment of `collection.ts` with the 1.0 answers and their file references. All existing client tests, the example's `tsc` and the e2e suite pass (fact A and F).
- [ ] **Step 2: Fact B.** `facts.test.ts` makes a TanStack DB collection with a recording `loadSubset` (it records the options as JSON with the expressions printed as trees, and answers from an in-memory table with the documented prefix rule). It runs the live queries of spec section 16, fact B, with 20 rows, and asserts the recorded JSON (so a later rc shows any change).
- [ ] **Step 3: Facts C, D and E,** in the same file: a window of 5 by title; delete 2 rows of the window; record the next load (cursor, `limit`, `offset`); answer it with only `CONTINUATION_LIMIT` (100; use 2 in the test) rows and assert that core asks again until its window is full. With and without `defaultStringCollation: { stringSort: 'lexical' }` and with and without `autoIndex: 'eager'` plus `defaultIndexType: BasicIndex`: record which settings give a cursor load and which give one unbounded load.
- [ ] **Step 4: Fact G.** `proxy.ts` (Node `net`, a test tool). `facts.spec.ts` loads the example through the proxy, cuts the proxy, sees the page's WebSocket close (`page.on('websocket')`, `close` event), releases, and sees a new WebSocket and its frames.
- [ ] **Step 5:** Write each fact into spec section 16 with its consequence for Tasks 7, 9 and 11. If fact C is refuted, the spec's section 6 rule applies: Task 7 sends cursor loads with no limit. If fact D shows that `autoIndex` is needed, Task 7 sets it. All checks, including e2e. Commit: `build(client): TanStack DB 1.0.0-rc.1.6, and tests that record what loadSubset receives`.

---

### Task 2: Protocol version, envelope and session

**Files:**
- Create: `crates/ferrobase/src/schema_version.rs`, `crates/ferrobase-sync/tests/envelope.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`, `crates/ferrobase-sync/tests/protocol.rs` (the new `hello`); `crates/ferrobase-data/src/database.rs` (`database_id`); `crates/ferrobase/src/lib.rs`; `client/src/protocol.ts`, `client/src/connection.ts`, client tests that send or read `hello` and `ready`

**Interfaces:**
- Consumes: `_meta` of `Database::open`.
- Produces:

```rust
// ferrobase-sync::protocol
pub const PROTOCOL_VERSION: u32 = 1;
pub const MIN_PROTOCOL_VERSION: u32 = 1;
ClientMessage::Hello {
    #[serde(default)] protocol: u32,             // absent: 0
    user_id: UserId,
    #[serde(default)] bundle_id: Option<String>,
    #[serde(default)] schema_version: Option<String>,
    #[serde(default)] resume: Option<String>,
}
ServerMessage::Ready { protocol: u32, seq: u64, schema_version: String, session: String, resumed: bool }
ServerMessage::Error { code: String, message: String, id: Option<String>, supported: Option<Supported> }   // supported: skipped when None
pub struct Supported { pub min: u32, pub max: u32 }
// ferrobase-sync::server
pub const CLOSE_UNSUPPORTED_PROTOCOL: u16 = 4001;
pub fn session_fingerprint(database_id: u64, schema_version: &str, user: &User) -> String;   // spec section 8: 32 hex characters
impl Hub { pub fn attach(self: &Arc<Self>, database: Arc<Database>, schema_version: String); }
// ferrobase-data
impl Database { pub fn database_id(&self) -> Result<u64, QueryError>; }   // `_meta('database_id')`, made at open from getrandom
// ferrobase (binary)
pub fn schema_version(compiled: &[(String, String)], ledger: &[(String, String, String)]) -> String;   // (package, compiled JSON); (package, file, checksum)
```

```ts
export const PROTOCOL_VERSION = 1
// ClientMessage: { t: 'hello'; protocol: number; userId: string; bundleId?: string | null; schemaVersion?: string | null; resume?: string }
// ServerMessage: { t: 'ready'; protocol: number; seq: number; schemaVersion: string; session: string; resumed: boolean }
//                { t: 'error'; code: string; message: string; id?: string; supported?: { min: number; max: number } }
```

- [ ] **Step 1: Rust tests (`envelope.rs`).** The JSON of spec section 5 for `hello` and `ready` parses and serializes exactly. Protocol 1 gets `ready` with every field; a `hello` with no `protocol`, with 2 and with a string gets `unsupported_protocol` with `supported: {min: 1, max: 1}`, then a close frame with 4001, and nothing else (a string `protocol` is a parse failure: state in the report whether it is `invalid_message` or `unsupported_protocol`, and test it). `session` has 32 hex characters and is the same for two connections of one user; `resume` equal to it gives `resumed: true`, another value or none gives false. The session differs when the role changes between two connections, when the schema version given to `attach` differs, and when the database id differs. `schema_version` is the same for the same inputs and changes with one byte of a compiled schema and with one ledger row. `database_id` is stable across two opens of one directory and differs between two directories.
- [ ] **Step 2: Client tests.** `hello` carries `protocol: 1` and, after a reconnect, the `resume` of the last `ready`. `unsupported_protocol` stops the connection like `unknown_user`: pending writes and loads reject with it, it is reported once, and no reconnect follows (fake socket).
- [ ] **Step 3:** See them fail; implement. The binary computes the schema version after the migrations (from the compiled schemas it loaded and the `_migrations` rows) and passes it to `attach`. `bundleId` and `schemaVersion` of `hello` go to the connection's span only. All checks, including e2e. Commit: `feat(sync): a protocol version in hello, and a session fingerprint in ready`.

---

### Task 3: The `_seq` column, tombstones, the horizon and their migrations

**Files:**
- Create: `crates/ferrobase-data/src/stamp.rs`, `crates/ferrobase-data/tests/seq.rs`, `crates/ferrobase/core/migrations/0003_seq.sql`, `example/packages/notes/migrations/0002_seq.sql`, and the `_seq` migration of each other app that a test serves with migrations (find them: `rg -l --glob '**/migrations/*.sql' '' crates client e2e`, and the writer of `crates/ferrobase-build/tests/support/generate_app.rs`)
- Modify: `crates/ferrobase-data/src/database.rs`, `capture.rs`, `lib.rs`; `crates/ferrobase-migrate/src/ddl.rs`, `generate.rs`; `crates/ferrobase-migrate/tests/ddl.rs`, `generate.rs`, `shape.rs`; `crates/ferrobase/src/lib.rs`, `main.rs`; `crates/ferrobase/tests/migrate.rs`, `core.rs`; `crates/ferrobase-sync/src/test_support.rs` (if it writes DDL by hand)

**Interfaces:**
- Consumes: the preupdate capture (`Capture::visit_since`), `version_set_null_rows`.
- Produces:

```rust
// ferrobase-data
pub const DEFAULT_TOMBSTONE_RETENTION: Duration;   // 7 days
pub const DEFAULT_WRITE_KEY_RETENTION: Duration;   // 7 days
pub const TRIM_INTERVAL: Duration;                 // 1 hour
pub trait Clock: Send + Sync { fn now_ms(&self) -> i64; }
pub struct SystemClock;                            // impl Clock
pub struct Options { pub hooks: HooksFactory, pub on_commit: ..., pub tombstone_retention: Duration, pub write_key_retention: Duration, pub clock: Arc<dyn Clock> }   // Default: the constants and SystemClock
pub struct TrimReport { pub tombstones: usize, pub write_keys: usize, pub horizon: u64 }
impl Database {
    pub fn horizon(&self) -> Result<u64, QueryError>;
    pub fn raise_horizon(&self) -> Result<u64, WriterError>;      // horizon := current seq; returns it
    pub fn trim_now(&self) -> Result<TrimReport, WriterError>;     // the trim of spec section 7, at once
}
// ferrobase-migrate
pub const SEQ_COLUMN: &str = "_seq";
pub fn seq_index_name(table: &str) -> String;                    // "ix_<table>:_seq"
```

Tables and SQL: exactly spec section 7 (`_tombstones`, `_writes`, `_meta` rows `horizon` and `database_id`; the trim statements). The writer reads the commit's number at the start of the batch and sets `_seq` as spec section 7 says. The binary gets `--tombstone-retention-days <N>` and `--write-key-retention-days <N>` (default 7, at least 1; 0 is a usage error) and calls `raise_horizon` when `dev_users::apply` added or changed a row.

- [ ] **Step 1: Data tests (`seq.rs`).** Each bullet "`_seq` and tombstones" and "Trim" of spec section 15, with a test clock (`Options.clock`). Also: `horizon` of a new database is 0; a database whose `_meta` has `seq` 40 and no `horizon` row (made by a binary before 2a) gets horizon 40 at open; `raise_horizon` sets it to the current number; a trim runs before a write batch only when `TRIM_INTERVAL` passed (count trims through the report or a counter). A batch of 1000 inserts and a delete that cascades to 1000 rows: record the time before and after this task in the report (`--release`, median of 5).
- [ ] **Step 2: Migration tests.** Each bullet "Migrations" of spec section 15. `Source::addable` is true for `_seq`. The core migration and the example's are written by `ferrobase migrate generate` and checked by the bless mechanism of part 1a, never by hand.
- [ ] **Step 3:** See them fail; implement. `_seq` must not appear in any `Row` (snapshot, change, hook input). The stamping pass is in `stamp.rs`: it collects from the capture first, then runs its statements (the capture's lock must not be held while SQL runs).
- [ ] **Step 4:** All checks, including e2e and `migrate check --app example`. Commit: `feat(data): a _seq column and tombstones for every change, with their migrations`.

---

### Task 4: Idempotent writes

**Files:**
- Create: `crates/ferrobase-data/src/write_key.rs`, `crates/ferrobase-data/tests/write_keys.rs`, `crates/ferrobase-sync/tests/write_keys.rs`, `client/tests/write-retry.test.ts`
- Modify: `crates/ferrobase-data/src/database.rs`, `lib.rs`; `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, every Rust test that sends a `write` frame (add `key`); `client/src/protocol.ts`, `client/src/connection.ts`; `client/tests/connection.test.ts`, `settle.test.ts`

**Interfaces:**
- Consumes: `_writes`, `Options.write_key_retention`, `trim_now` (Task 3).
- Produces:

```rust
pub struct WriteKey(String);   // 16 to 64 of [A-Za-z0-9_-]
impl WriteKey { pub fn parse(text: &str) -> Result<WriteKey, WriteKeyError>; pub fn as_str(&self) -> &str; }
#[non_exhaustive] pub enum WriteKeyError { Length { length: usize }, Character { position: usize } }
impl Database { pub fn write_keyed(&self, user: &User, key: &WriteKey, ops: Vec<Op>) -> Result<u64, WriteError>; }
WriteError::KeyReused                                     // code "key_reused"; the message names no payload
WriteError::Stored { code: &'static str, message: String } // a refusal that this key got before; code() is the stored code
ClientMessage::Write { id: String, key: String, ops: Vec<WriteOp> }
```

```ts
// ClientMessage: { t: 'write'; id: string; key: string; ops: WriteOp[] }
export const MAX_WRITE_WAIT_MS = 60_000
export function newWriteKey(): string   // 16 bytes from crypto.getRandomValues, as 32 lowercase hex characters
```

`Database::write` (no key) stays for internal callers and tests. The wire `write` requires `key`; a missing key is `invalid_message`, a key that `WriteKey::parse` refuses is a `writeResult` with `invalid_message`.

- [ ] **Step 1: Data tests.** Each bullet "Idempotent writes" of spec section 15 at the `Database` level, with a hook that counts its calls. The stored key and the commit are in one transaction: a batch whose hook panics on its last op stores no key and no row, and a later write with that key runs. The payload hash ignores key order in a row (`{"a":1,"b":2}` and `{"b":2,"a":1}`), and differs for another value. Record the time of a batch of 1000 inserts with a key against the same batch with no key (`--release`, median of 5) in the report.
- [ ] **Step 2: Protocol tests.** Two connections of one user send one key at once: one row, both get `ok` with the same `seq`. A user sends another user's key with the same payload: it runs as its own write. A refused write sent again gets the same refusal and the hook does not run.
- [ ] **Step 3: Client tests (`write-retry.test.ts`, real server).** The server is told (a test hook of `test_support`, or a client-side fake socket that drops the `writeResult` frame and then closes) to lose the answer of a committed write: after the reconnect the write resolves, the row exists once, no `unknown_outcome`. A write not yet sent at the close is sent after the reconnect. A write that waits more than `MAX_WRITE_WAIT_MS` (a test value through an option) rejects with `unknown_outcome` if sent, `offline` if not. `write()` on a closed connection rejects at once with `offline`, as before. Retried writes go before new writes, in their first order.
- [ ] **Step 4:** See them fail; implement. All checks, including e2e. Commit: `feat(sync): write keys make a resent write apply once`.

---

### Task 5: Ordered windows in the data layer

**Files:**
- Create: `crates/ferrobase-data/src/order.rs`, `crates/ferrobase-data/tests/order.rs`, `crates/ferrobase-data/tests/order_differential.rs`
- Modify: `crates/ferrobase-data/src/database.rs`, `schema.rs`, `lib.rs`; `crates/ferrobase-sync/src/server.rs` (uses `MAX_SNAPSHOT_ROWS` in place of `MAX_DEPENDENT_ROWS`); tests that name `MAX_DEPENDENT_ROWS`

**Interfaces:**
- Consumes: `Expr` and its two evaluators; `Collection::filter_sql`, `statically_hidden`.
- Produces:

```rust
pub const MAX_ORDER_TERMS: usize = 3;
pub const MAX_LIMIT: usize = 1_000;
pub const MAX_SNAPSHOT_ROWS: usize = 10_000;        // replaces MAX_DEPENDENT_ROWS (removed)
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderTerm { pub field: String, pub direction: Direction, pub nulls: Nulls }
#[serde(rename_all = "lowercase")] pub enum Direction { Asc, Desc }
#[serde(rename_all = "lowercase")] pub enum Nulls { First, Last }
pub enum Extent { All, Limit(usize), Until(Scalar) }
pub enum WindowEnd { Open, Until(Scalar) }
pub struct OrderedSnapshot { pub rows: Vec<Row>, pub seq: u64, pub end: WindowEnd }
#[non_exhaustive] pub enum OrderError {
    NoTerms, TooManyTerms { limit: usize }, UnknownField { field: String }, NotOrderable { field: String },
    HiddenField { field: String }, Limit { limit: usize, max: usize }, UntilKind { field: String },
}
pub fn window_range(term: &OrderTerm, end: &Scalar) -> Expr;                                         // the table of spec section 6
pub fn effective_filter(filter: Option<&Expr>, order: &[OrderTerm], end: &WindowEnd) -> Option<Expr>; // filter AND window_range(order[0], end)
impl Collection {
    pub fn check_order(&self, order: &[OrderTerm], extent: &Extent, user: &User) -> Result<(), OrderError>;
    pub fn query_sql(&self, table: &str, filter: Option<&Expr>, order: &[OrderTerm], user: &User) -> FilterSql;   // FilterSql gains `order_by: String`
}
QueryError::InvalidOrder(OrderError)                 // code "invalid_order"
impl Database {
    pub fn query_ordered(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, order: &[OrderTerm], extent: &Extent) -> Result<OrderedSnapshot, QueryError>;
}
```

`Database::query` and `query_ordered` refuse more than `MAX_SNAPSHOT_ROWS` rows for EVERY collection (`too_many_rows`). `query_ids` keeps no limit (its ids bound it). The SQL is exactly spec section 6 ("SQL").

- [ ] **Step 1: Unit tests (`order.rs`).** `window_range` for the 8 cells of the spec's table, evaluated in memory on rows with null, below, equal and above. `check_order`: each `OrderError`; `id` is orderable; a `json` field is not; a statically hidden field is refused; `until` of the wrong kind (text for an int field) is refused, null is accepted for a field that can hold null. `query_ordered` on fixed rows: `Limit(3)` with a tie at the 3rd row's value returns all the tie and `end = Until(value)`; fewer rows than the limit gives `Open`; `Until(v)` gives the same rows as the `Limit` that made `v`; `All` gives every row in order; descending and `nulls` both ways; a dependent collection (`exists`) gives the rows its rule allows; 10 001 rows (plain collection, no `exists`) give `too_many_rows` for `query` and for `query_ordered` with `All`; a tie at the end that passes the cap gives `too_many_rows`.
- [ ] **Step 2: Differential test (`order_differential.rs`).** The bullet "Order differential" of spec section 15, 2000 cases, with the masked operand for the hidden field. Keep the regression file.
- [ ] **Step 3:** See them fail; implement. Text terms are `COLLATE BINARY`; every term has `NULLS FIRST` or `NULLS LAST`; the last term is `r."id" COLLATE BINARY ASC`. A hidden field orders by its masked column. All checks. Commit: `feat(data): ordered windows with a fixed end value, and one snapshot limit for every collection`.

---

### Task 6: Ordered subscriptions on the server

**Files:**
- Create: `crates/ferrobase-sync/tests/ordered.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`

**Interfaces:**
- Consumes: `OrderTerm`, `Extent`, `WindowEnd`, `query_ordered`, `effective_filter`, `check_order` (Task 5).
- Produces:

```rust
pub struct UntilValue { pub value: Scalar }                         // wire {"value": v}
ClientMessage::Sub { id: String, collection: String, r#where: Option<serde_json::Value>,
    #[serde(default)] order_by: Option<Vec<OrderTerm>>, #[serde(default)] limit: Option<usize>, #[serde(default)] until: Option<UntilValue> }
ServerMessage::Snapshot { sub: String, rows: Vec<Row>, seq: u64, until: Option<UntilValue> }   // until: skipped when None
pub const MAX_CONNECTION_ROWS: usize = 100_000;
```

A subscription's stored filter is `effective_filter(where, order_by, end)`: the in-memory path masks it (`Collection::masked_filter`) and the queried path passes it to `query` and `query_ids`, with no other change to the feed. `Session` counts the snapshot rows of its live subscriptions; a `sub` that would pass `MAX_CONNECTION_ROWS` gets `too_many_rows` and nothing is kept; an `unsub` or an ended subscription frees its count.

- [ ] **Step 1: Tests (`ordered.rs`).** The bullets "Window feed" and "Limits of queries" of spec section 15, as protocol tests with the frames asserted exactly. Also: a plain `sub` (no `orderBy`) still works as before and its snapshot has no `until`; a hidden field sorts as null in the frame's order for one user and by value for another.
- [ ] **Step 2:** See them fail; implement. All checks. Commit: `feat(sync): ordered and limited subscriptions as windows with a fixed end`.

---

### Task 7: Ordered subsets in the adapter

**Files:**
- Create: `client/tests/ordered.test.ts`
- Modify: `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/collection.ts`, `client/src/index.ts`; `client/tests/collection.test.ts`, `connection.test.ts`; `example/app/index.tsx`; `e2e/notes.spec.ts`

**Interfaces:**
- Consumes: the wire of Task 6; the facts B to E (Task 1).
- Produces:

```ts
export interface OrderTerm { field: string; direction: 'asc' | 'desc'; nulls: 'first' | 'last' }
export interface SubscriptionQuery { where: Expr | null; orderBy?: OrderTerm[]; limit?: number }
// ClientMessage: { t: 'sub'; id: string; collection: string; where: Expr | null; orderBy?: OrderTerm[]; limit?: number; until?: { value: Scalar } }
// ServerMessage: { t: 'snapshot'; sub: string; rows: Row[]; seq: number; until?: { value: Scalar } }
Connection.subscribe(collection: string, query: SubscriptionQuery, handlers: SubscriptionHandlers): () => void
export function translateLoad(options: LoadSubsetOptions): SubscriptionQuery   // throws FerrobaseError 'unsupported_expression' | 'unsupported_order'
export function tieOf(options: LoadSubsetOptions): { where: Expr | null; field: string; value: Scalar } | null   // a tie load (spec section 6, "Tie loads"), else null
```

The connection keeps, for each subscription, the window end of its first snapshot (`until`, or "open") and sends it in place of `limit` on every later `sub` of that subscription. The collection options set `defaultStringCollation: { stringSort: 'lexical' }` and `autoIndex: 'eager'` with `defaultIndexType: BasicIndex` (fact D). The demand key is `JSON.stringify(translateLoad(options))`; `refetch: true` makes a new server subscription that no other demand shares (fact E). A tie load that a live window covers gets no server subscription: it takes a reference on that window and resolves when the window's first snapshot has applied (spec section 6, "Tie loads"; fact B).

- [ ] **Step 1: Unit tests.** `translateLoad`: `orderBy` of one and two plain fields, both directions, both nulls; a text term with `locale` or `custom` is `unsupported_order` naming the field; an expression term is `unsupported_order`; a term with no `stringSort` is accepted as `lexical`; `offset` 10 and `limit` 5 with no cursor give `limit: 15`; a sum above 1000 is `unsupported_order`; a cursor load adds `whereFrom` (never `whereCurrent`) to `where` and keeps its own `limit` (`limit: 5, offset: 5` gives `limit: 5`, the `offset` is ignored); a cursor load with no `limit` gives no limit; `tieOf` finds `eq(f, v)` and `and(w, eq(f, v))` and nothing else; a tie load inside a live window's range sends no `sub`, one with `v` past the end or before the cursor value sends one; `isNull` and `isUndefined` become `eq(field, null)`; `limit` without `orderBy` never reaches the wire.
- [ ] **Step 2: Real-server tests (`ordered.test.ts`).** The ordered bullets of "Client" in spec section 15. A second connection makes the changes; the test waits on the live query's result, never on a time. The test counts `sub` frames through `webSocketFactory`:
  - Delete 2 rows of a window of 5 (one at a time): the window is full again with the next 2 rows. Expected: 3 `sub` frames in total (1 for the window, none for its tie load, 1 with `limit: 5` for each delete's repair), from the Task 1 model. If the real count differs, record it and say why in the report.
  - Move the window from 5 to 10 rows (`setWindow`): 1 `sub` whose `where` holds `whereFrom` and whose `limit` is 5.
  - Measure and record in the report: live server subscriptions of one window in steady state (model: 1), and after 10 deletes (model: 1 live, 11 `sub` frames in total). `MAX_SUBSCRIPTIONS` stays 100.
- [ ] **Step 3: Example and e2e.** The example page shows a second list, "First five", with `orderBy(title).limit(5)`. `e2e/notes.spec.ts` gains: Bob adds a note whose title sorts first; it appears at the top of Alice's "First five" list and the fifth note leaves that list (it stays in the full list).
- [ ] **Step 4:** See them fail; implement. All checks, including e2e. Commit: `feat(client): ordered and limited live queries as server windows`.

---

### Task 8: Reconnect by sequence number on the server

**Files:**
- Create: `crates/ferrobase-data/tests/delta.rs`, `crates/ferrobase-sync/tests/reconnect.rs`
- Modify: `crates/ferrobase-data/src/database.rs`, `lib.rs`; `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `test_support.rs`

**Interfaces:**
- Consumes: `_seq`, `_tombstones`, `horizon` (Task 3); `effective_filter` (Task 5); `Session.resumed` (Task 2); the ordered `sub` (Task 6).
- Produces:

```rust
pub const MAX_DELTA_ENTRIES: usize = 10_000;
pub struct Delta { pub rows: Vec<Row>, pub deletes: Vec<RowId>, pub seq: u64 }
#[non_exhaustive] pub enum ResumeRefusal { BelowHorizon, AboveSeq, Dependent, TooLarge }
pub enum Resume { Delta(Delta), Refused(ResumeRefusal) }
impl Database {
    /// `filter` is the subscription's effective filter (with the window range).
    pub fn query_delta(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, since: u64) -> Result<Resume, QueryError>;
}
ClientMessage::Sub { ..., #[serde(default)] since: Option<u64> }
ServerMessage::Delta { sub: String, since: u64, seq: u64, rows: Vec<Row>, deletes: Vec<RowId> }
```

The SQL and the rules are exactly spec section 8. A refusal or a connection that is not resumed gives a snapshot (the same path as a `sub` with no `since`). A delta counts its `rows` against `MAX_CONNECTION_ROWS`.

- [ ] **Step 1: Data tests (`delta.rs`).** For a plain collection, a filter, a window (`effective_filter` with an `Until`), and a field read rule: after random batches from N, `query_delta` applied to a model of the snapshot at N gives the snapshot at the delta's `seq`. Each `ResumeRefusal`: `BelowHorizon` after a trim; `AboveSeq`; `Dependent` for `exists`; `TooLarge` at 10 001 entries. A deleted and re-made id is in `rows`, not in `deletes`. A row changed after N that the user cannot read is in `deletes` with its id only. The rows and `seq` come from one read transaction (a writer thread commits in a loop while the test checks `seq` against the rows, as part 1b's test of `query_ids`).
- [ ] **Step 2: Protocol tests (`reconnect.rs`).** The bullet "Fallbacks" of spec section 15. A resumed connection with `since` gets `delta`, then the live feed continues with no gap and no repeat (commits at or below the delta's `seq` give no frame). A `since` on a connection that is not resumed gets `snapshot`.
- [ ] **Step 3:** See them fail; implement. All checks. Commit: `feat(sync): a delta from one sequence number on reconnect, with tombstones and fallbacks`.

---

### Task 9: Reconnect by sequence number in the client

**Files:**
- Create: `client/tests/reconnect.test.ts`
- Modify: `client/src/protocol.ts`, `client/src/connection.ts`, `client/src/subset-rows.ts`, `client/src/collection.ts`; `client/tests/subset-rows.test.ts`, `connection.test.ts`

**Interfaces:**
- Consumes: the wire of Task 8; `resume` and `resumed` (Task 2); the stored window end (Task 7); kept writes (Task 4).
- Produces:

```ts
// ClientMessage sub: ...; since?: number
// ServerMessage: { t: 'delta'; sub: string; since: number; seq: number; rows: Row[]; deletes: string[] }
interface SubscriptionHandlers { onSnapshot(rows: Row[]): void; onDelta(rows: Row[], deletes: string[]): void; onInsert(row: Row): void; onUpdate(row: Row): void; onDelete(id: string): void; onError?(error: FerrobaseError): void }
SubsetRows.applyDelta(subset: string, rows: Row[], deletes: string[]): CollectionWrite[]   // upsert rows; delete held ids only
export const RECONNECT_DELAYS_MS = [250, 500, 1000, 2000, 5000, 10_000]                    // each ±20 % jitter
```

Each live subscription keeps `appliedSeq` (spec section 8). After a `ready` with `resumed: true`, each `sub` carries `since: appliedSeq`; with `resumed: false`, none does. Kept writes settle after every resumed subscription has its `snapshot` or `delta` (the rule of the thin slice for carried writes, with `delta` added).

- [ ] **Step 1: Unit tests.** `applyDelta`: an upsert of a held row is an `update`, of a new row an `insert`; a delete of a held id that no other subset holds is a `delete`; of an id held elsewhere, nothing; of an unknown id, nothing. Fake-socket tests of `connection.ts`: `appliedSeq` follows `snapshot`, `delta` and `commit`; the `sub` after a resumed `ready` has `since` and the stored `until`; after a not-resumed `ready` it has neither; the back-off delays stay within ±20 % of the list and the last one repeats; a refusal of a resumed `sub` (for example `too_many_subscriptions`) shows in the collection's `health.failureReason`, and its `status` stays `ready` (fact A).
- [ ] **Step 2: Real-server tests (`reconnect.test.ts`).** The reconnect bullets of "Client" in spec section 15: the test closes the socket from the server side (a test hook of the server, or `TestServer.restart()` for the restart case), another connection changes rows in the gap, and the live query ends equal to a fresh one, with `delta` frames seen (record the frames through `webSocketFactory`) and no moment where a held row is absent that was present before and after. A test that checks a sync error reads `health.failureReason`, not `status` (fact A). The tie loads of a window stay covered by the window after a reconnect (the window keeps its `until`).
- [ ] **Step 3:** See them fail; implement. All checks, including e2e. Commit: `feat(client): resume subscriptions from their last sequence number`.

---

### Task 10: Connection and frame limits

**Files:**
- Create: `crates/ferrobase-sync/src/limits.rs`, `crates/ferrobase-sync/tests/limits.rs`, `client/tests/keepalive.test.ts`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `lib.rs`, `test_support.rs`; `crates/ferrobase/src/lib.rs`, `main.rs`, `http.rs`; `crates/ferrobase/tests/serve.rs`; `client/src/protocol.ts`, `client/src/connection.ts`

**Interfaces:**
- Consumes: `MAX_LIMIT`, `MAX_SNAPSHOT_ROWS` (Task 5); `MAX_SUBSCRIPTIONS`; `Options.write_key_retention` (Task 3).
- Produces:

```rust
pub struct Limits {
    pub max_frame_bytes: usize, pub max_connections: usize, pub max_connections_per_user: usize,
    pub rate_per_second: u32, pub rate_burst: u32, pub ping_interval: Duration, pub idle_timeout: Duration,
    pub commit_buffer: usize, pub feed_queries: usize,
}   // Default: spec section 12
pub struct AllowedOrigin(..); impl AllowedOrigin { pub fn parse(text: &str) -> Result<AllowedOrigin, OriginError>; }
pub struct HubConfig { pub limits: Limits, pub allowed_origins: Vec<AllowedOrigin>, pub write_key_retention: Duration }
impl Hub { pub fn with_config(config: HubConfig) -> Arc<Hub>; }   // `new`, `with_commit_buffer`, `with_limits` stay as short forms
pub const CLOSE_FRAME_TOO_LARGE: u16 = 1009; pub const CLOSE_TRY_AGAIN: u16 = 1013; pub const CLOSE_IDLE: u16 = 4000;
ClientMessage::Ping; ServerMessage::Pong;
pub struct WireLimits { pub max_frame_bytes: usize, pub max_limit: usize, pub max_snapshot_rows: usize, pub max_subscriptions: usize, pub write_key_retention_seconds: u64 }
ServerMessage::Ready { ..., limits: WireLimits }
```

```ts
// ClientMessage: { t: 'ping' }; ServerMessage: { t: 'pong' }; ready gains limits: { maxFrameBytes, maxLimit, maxSnapshotRows, maxSubscriptions, writeKeyRetentionSeconds }
export const PING_AFTER_MS = 25_000
export const PONG_TIMEOUT_MS = 10_000
```

Binary flags: `--allow-origin <ORIGIN>` (repeatable), `--max-connections <N>`, `--max-connections-per-user <N>`. The rate, frame, ping and idle values are constants of `Limits::default()`, given other values only by tests.

- [ ] **Step 1: Server tests (`limits.rs`).** The bullet "Limits" of spec section 15, with small test values through `HubConfig` (never long sleeps: an idle timeout of 200 ms in the test, a rate of 5 with a burst of 10). Also: `ready.limits` has the configured values; a refused `sub` for `rate_limited` carries its id; the total connection count goes down when a socket closes (open, close, open again within the limit). `AllowedOrigin::parse` refuses a path, a query, a user part and a wildcard.
- [ ] **Step 2: Client tests (`keepalive.test.ts`, fake socket and fake timers).** No frame for `PING_AFTER_MS` sends `ping`; a `pong` (or any frame) resets the timer; no frame for `PONG_TIMEOUT_MS` after the ping closes the socket and reconnects; close 4001 never reconnects; 1013 and 4000 reconnect with the back-off.
- [ ] **Step 3: Binary tests (`serve.rs`).** `--allow-origin https://app.example.com` admits that `Origin` header and refuses `https://app.example.com.evil.com`; `--max-connections 0` is a usage error.
- [ ] **Step 4:** See them fail; implement. All checks, including e2e. Commit: `feat(sync): limits on frames, connections, message rate and idle sockets`.

---

### Task 11: The reconnect property test and browser tests with a real disconnect

**Files:**
- Create: `crates/ferrobase-sync/tests/reconnect_property.rs`, `e2e/reconnect.spec.ts`
- Modify: `crates/ferrobase-sync/src/test_support.rs` (a model client that applies `snapshot`, `delta` and `change`, and a socket close on command); `e2e/proxy.ts` (the "cut after the server's `writeResult` leaves and before it arrives" control: the proxy holds server-to-client bytes and drops them on cut); `e2e/playwright.config.ts`

**Interfaces:**
- Consumes: everything above.
- Produces: the core proof of spec section 15 ("Reconnect property test") and the three browser tests ("Browser").

- [ ] **Step 1: Property test.** As spec section 15 says, 500 cases, with a test schema that has every collection kind of the bullet and a test clock for one trim in the gap. Assert the counts of deltas and snapshots (both are above zero over the run). Run it in `--release` too and record its time in the report.
- [ ] **Step 2: Browser tests.** As spec section 15 says. The page loads through the proxy (its port comes from the test; `FERROBASE_E2E_PORT` stays the server's port). The test reads the page's WebSocket frames with `page.on('websocket')` and asserts `delta` frames for the resumed subscriptions. Each test asserts no console error. A test that checks a sync error reads `health.failureReason`, never `status`, which stays `ready` after the first ready (fact A).
- [ ] **Step 3:** See any failure as a defect of the code under test: fix it at its cause, keep the proptest regression file. All checks; e2e three times in a row. Commit: `test(sync): a reconnect property test and browser tests with a real disconnect`.

---

### Task 12: Documents

**Files:**
- Modify: `README.md`; `docs/specs/2026-11-30-ferrobase-design.md`; `docs/specs/2026-11-30-thin-slice-design.md` (section 6); `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`

**Interfaces:**
- Consumes: the built result and the task reports.
- Produces: documents that agree with the code.

- [ ] **Step 1: The overall design.** Take over the owner's edits of section 5 and section 6 from the file `/Users/nas/code/ferrobase/docs/specs/2026-11-30-ferrobase-design.md` (read it; do not write there). Take ONLY those two sections: that file is older than part 5a in sections 8 and 12, and its 5a lines must not come back. Replace each "investigate" or "should, if possible" sentence with what was decided:
  - "Queries": `orderBy`, `limit`, windows with a fixed end value (spec 2a section 6); expand as in PocketBase and pbtsdb, with each expanded row under its own rules, is part 2b; counts and aggregates as a separate live aggregate query are part 2b (the decided limits of 2b, from spec 2a section 2); the access rules apply to expanded rows.
  - "Reconnect": the client sends one sequence number for each subscription; `_seq`, tombstones, the horizon, the fallbacks to a snapshot, and the accepted cost (spec 2a sections 7 and 8). Remove the sentence that the client sends ids and versions.
  - "Writes": write keys (spec 2a section 9).
  - "Perhaps Later" becomes: the offline write queue is part 2c, through `@tanstack/offline-transactions`.
  - Section 6, "Package server code": the owner's sentence on npm modules, in Simplified Technical English, with no decision added (sub-project 3 and 4 decide).
  - Section 12: a table of the parts 2a to 2d (spec 2a section 2), with 2a marked built.
- [ ] **Step 2: Thin slice section 6.** A note at the top of section 6 that part 2a changes the protocol, with a link to spec 2a section 5; the error code list gains the codes of spec 2a section 13.
- [ ] **Step 3: README.** A section "Sync protocol" with the message table, the limits, the close codes, the reconnect rule and the write keys; the new `serve` flags.
- [ ] **Step 4: The 2a spec.** `Status: built`; a section "Changes made during the build" with each ruling of the build that changed the design (as part 1b and part 5a have it).
- [ ] **Step 5:** All checks. Push the branch; read CI on the three systems. Commit: `docs: the sync protocol of part 2a`.
