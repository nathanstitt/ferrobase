# Sync 2b, Part B: key subscriptions and expand as a prefetch: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Related rows are live through subscriptions that the client owns: a `sub` with `keys: {field, values}`, changed by `keys` and answered by `keyed`. The server keeps no membership of related rows. `expand` stays as a prefetch that the server computes for the rows of one frame and then forgets. Protocol version 4.

**Architecture:** The data crate reads "the rows whose `<field>` is one of these values" with one bound JSON value, for a snapshot and for a delta, and expands a given list of rows. The sync crate holds one hash set for each key subscription, matches a changed row by one lookup, and adds `expanded` to `snapshot`, `delta`, `keyed` and (bounded, never waiting) `change`. The client keeps one synchronous ledger of needed values for each (target collection, field, paths), files the link values of the rows that it holds, and applies each frame in five steps with no `await`.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37 (bundled SQLite), axum 0.8, tokio, proptest; TypeScript, `@tanstack/db` and `@tanstack/react-db` 1.0.0-rc.1.6 (exact), vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md` (binding): sections 2, 8 to 17, 20 and 21. It builds on `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (protocol, delta, reconnect, the pending query slot) and `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md` section 6.2 (paths).

**Code maps (read-only help, made at commit `d8d61fa`):** `/private/tmp/claude-501/s/963730855122/scratchpad/partb-server-map.md` and `partb-client-map.md` in the same directory. They give file, line and signature for each item that this plan names. Line numbers move after Task 1.

## Global constraints

- Work in the worktree `/Users/nas/code/ferrobase-5a`, branch `key-subscriptions`. Use absolute paths. Never touch `/Users/nas/code/ferrobase` or `/Users/nas/code/tinycld`, and ignore TinyCld's `CLAUDE.md`.
- One binary. Rust only at build and run time; Node is a test tool only. pnpm or npm only, never Bun. No Docker.
- Every Cargo command runs with `CARGO_HOME=$HOME/code/vendor/cargo`. Playwright runs with `FERROBASE_E2E_PORT=4300`.
- Every task ends with all of these green: `cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `cargo test --workspace`. A task that touches `client/`, `example/`, `e2e/`, the binary or the wire also runs: `cargo build --release -p ferrobase`; `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `client/`; `pnpm exec tsc --noEmit` in `example/` and `e2e/`; `pnpm exec playwright test` in `e2e/`; `./target/release/ferrobase migrate check --app example`. Tasks 3 to 6 change the wire before the client follows: for them the client and browser suites are expected to be red, and the report lists each red test by name with the reason "the client speaks version 3". Task 8 makes them green.
- The full output of each test command goes to a file in the plan's workspace; the report gives the path and the counts. The client writes `client/.vitest/results.xml`; the browser tests write `e2e/.results/`.
- Test-first: write the test, see it fail for the expected reason, then write the code. Record the failing output in the report.
- A failing check is fixed at its cause. Never re-run to get a pass, raise a timeout, force serial runs, add a retry or a sleep, skip a test, or add `#[allow]`. Do not ask if a failure is older than the task: fix it, or stop and report when the fix is out of scope.
- A wait in a test waits on an event (a frame, a `commit` of a known number, a `pong`, a live query's result), never on a time. No test asserts an upper bound on elapsed time, or a count of events that depends on timing. A browser test does not need an empty database or a spec order.
- Ids in tests are ULIDs (`names::test_id` in Rust, `testId` in `client/tests/helpers.ts`). Filters use the spelling of Part A (`{"f": {"_eq": 1}}`), read from text by `wire.rs` and written by `client/src/wire.ts`.
- Library crates return `thiserror` enums (`#[non_exhaustive]`); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`, no `#[allow]`, no `unwrap` or `expect` on a path that input reaches.
- SQL: a value is always a bound parameter. An identifier in SQL text comes only from a validated schema name or a constant.
- `tracing`: ids, names, paths, counts, codes, sequence numbers; never row values, filter values or key values. An error message names a field or a limit, never a value.
- A query that waits for a permit never stops its connection from reading. Memory for each connection is bounded in bytes. Every read goes through the rules of the session's user.
- TypeScript: no `any`, 4-space indent, single quotes, no semicolons. The client uses no `AbortSignal.any`.
- Commits: one or more for each task, conventional prefix, explicit paths, no mention of AI or Claude. Do not push; the controller pushes.
- Documents, comments and messages: ASD-STE100 Simplified Technical English.
- An implementer dispatches no subagent.

## Review focus

1. After any history (a link changes, a child moves between parents, a value is added, removed and added again before an answer, a rule changes what the user may read, a reconnect at any point), a client store differs from a fresh read: a missing row, a ghost row, a stale row that replaced a newer one, or a row whose last holder ended.
2. A count in the key ledger that disagrees with the filings that exist: after a throw in the middle of a frame, after sync cleanup, after an aborted load, after an `unloadSubset` that TanStack DB never calls.
3. Something that the user must not read arrives through a key subscription or a prefetch: a row that its read rule hides, a hidden field, a key on a field with a read rule, an error message that carries a value.
4. A `keys` error that ends the subscription, or a refused `keys` whose `add` partly joined the set.
5. A prefetch that waits for a permit, runs for a `delete` or for an `update` with no link change, passes `MAX_PREFETCH_ROWS`, or whose absence changes the final state.
6. A value that the server treats as live before the `seq` of its `keyed` (a commit at or below that `seq` sent for it), or after its `remove`.
7. Cost: a table scan for a key read; a `keys` that reads the whole set and not only the new values; state for a key subscription other than its set.

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | — | the 12 files with merge conflicts; every test and fixture of the branch that uses old ids, the old spelling or `formatVersion` 2; `example/packages/notes/migrations/0003_authors.sql` |
| 2 | `client/tests/keys-facts.test.ts`; `crates/ferrobase-data/tests/key_facts.rs` | the spec, section 17 (answers) |
| 3 | `crates/ferrobase-data/src/keys.rs`, `tests/key_query.rs`, `tests/key_differential.rs` | `database.rs`, `schema.rs`, `expand.rs`, `lib.rs`; `tests/expand_query.rs` |
| 4 | `crates/ferrobase-sync/src/keys.rs`, `tests/keys.rs` | `protocol.rs`, `server.rs`, `matching.rs`, `limits.rs`, `test_support.rs`; `tests/envelope.rs`, `tests/reconnect.rs` |
| 5 | — | `crates/ferrobase-sync/src/expand.rs` (most of it goes), `server.rs`, `protocol.rs`, `limits.rs`, `test_support.rs`; `tests/expand.rs`; `crates/ferrobase-data/src/database.rs` |
| 6 | `crates/ferrobase-sync/tests/keys_property.rs` | `tests/expand_property.rs` (its harness moves to `test_support.rs`; its membership model goes) |
| 7 | `client/src/key-ledger.ts`, `client/src/version.ts`, `client/tests/key-ledger.test.ts`, `client/tests/version.test.ts` | `client/src/subset-rows.ts`, `client/tests/subset-rows.test.ts` |
| 8 | `client/tests/keys.test.ts`, `client/tests/frame-gate.ts` | `client/src/protocol.ts`, `connection.ts`; `client/tests/protocol.test.ts`, `connection.test.ts`, `reconnect.test.ts`, `server.ts` |
| 9 | `client/src/filing.ts`, `client/tests/filing.test.ts` | `client/src/collection.ts`, `expand.ts`, `registry.ts`, `registered.ts`, `index.ts`; `client/tests/expand.test.ts`; deletes `client/src/cover.ts`, `client/tests/expand-cover.test.ts` |
| 10 | `client/tests/keys-property.test.ts`, `client/tests/relations.test.ts` | `client/tests/frame-gate.ts` |
| 11 | — | `example/`, `e2e/expand.spec.ts`, `README.md`, the three specs |

## Pre-flight: tasks that share a file or an interface

| Tasks | Shared | What each one owns |
|---|---|---|
| 3, 4, 5, 6 | `KeyField`, `Schema::key_field`, `Database::query_keys`, `query_keys_delta`, `expand_rows` | 3 defines them; the rest call them as they are |
| 4, 5 | `server.rs`: `Subscription`, `subscribe`, `answer_sub`, `finish_sub`, `on_commit`, `PendingQuery` | 4: the `keys` kind, `PendingQuery::Keys`, `Session.ready_seq`, protocol 4. 5: `expanded` in each frame, the removal of `Expansion` |
| 4, 5, 8 | the JSON of spec section 8 | 4 and 5 the server, 8 the client |
| 4, 5, 6 | `test_support.rs` | each adds helpers; none changes the meaning of one |
| 7, 8, 9 | `KeyLedger`, `applyVersionRule` | 7 defines them; 8 sends what the ledger returns; 9 feeds it |
| 8, 9 | `Connection.subscribeKeys`, `KeySubscription` | 8 defines them; 9 calls them |
| 8, 9, 10 | `client/tests/frame-gate.ts` | 8 defines it; 9 and 10 use it |
| 2, all | the answers of spec section 17 | 2 writes them; after Task 2 the controller records a ruling for each answer that changes Tasks 7 to 10, and amends this plan before Task 7 |

A task that finds an earlier interface wrong stops and reports.

---

### Task 1: Merge `main` into the branch

The branch is at `d8d61fa` (pull request 7, closed). `main` has Part 0 (ULID ids) and Part A (the new filter spelling, protocol 3 with no version gating, schema format 3).

- [ ] `git merge origin/main` (a merge, not a rebase: 32 commits would each conflict). Resolve the 12 conflicts. The maps' "Merge note" sections say what each side changed.
- [ ] The result is protocol version 3 = the least version, with `expand` of pull request 7 still in place and NO version gating: delete `EXPAND_PROTOCOL`, `Session.protocol` and each test of the gate.
- [ ] Fix what merges with no conflict but is wrong: `SubRequest.filter` is `Json` read by `wire.rs`; `ExpandModel::try_fresh` reads a filter from text; every test and fixture of the branch gets ULID ids, the new spelling and `formatVersion` 3; `example/app/index.tsx` uses `newId()`; generate `0003_authors.sql` again with the binary and check `migrate check`.
- [ ] All suites of the global constraints are green. Commit the merge, then the fixes.

No new behaviour. The review checks that nothing of `main` was lost (the duplicate-key refusals, `fold.ts`, `holds`, the ULID checks) and nothing of the branch's tests was deleted or weakened to pass.

### Task 2: The facts

Each item is a test that pins the fact, and one paragraph in the spec's section 17 under a new heading "Answers". No production code.

- [ ] **Item 3** (`key_facts.rs`): `EXPLAIN QUERY PLAN` of `r."<f>" IN (SELECT value FROM json_each(?))` with the read rule in the same `WHERE`, on `id` and on an indexed relation field, with 1, 500 and 10 000 values. Record if SQLite uses the index in each case, and what to write if it does not (a `CROSS JOIN json_each`, an `INDEXED BY`).
- [ ] **Item 4**: the store after a row with a lower `_version` arrives (today: it replaces the stored row).
- [ ] **Item 5**: `unloadSubset` has no grace time today (the map says so; pin it).
- [ ] **Items 6 and 8** (`keys-facts.test.ts`, extends the facts of `expand-facts.test.ts`): the exact `where` of the lazy side for a join with its own `where` on the lazy side, an include, `eq` for one key, 150 keys, and an inner join (the map reports a load with NO `where` on one side).
- [ ] **Item 7**: on the server, a `keys` frame that arrives while the pending slot is busy waits in `queued_frames` as a `sub` does. On the client, `sendPaced` orders only writes. State the order rule that Task 8 must keep.
- [ ] **Item 9**: each path on which rc.1.6 ends a load (unmount, a changed query, `options.signal`, collection cleanup, a restarted sync) and if `unloadSubset` runs.
- [ ] **Item 10**: a live query after a rejected first load.
- [ ] **Item 11**: `collection.reload()`, a restarted sync session, and the remount of a query with no grace time (does a row flicker out and in?).
- [ ] **Item 12**: an optimistic insert of a related row between the settle of its write and a later sync write.
- [ ] Also record: how a client test gives the server its limits today (`startServer` options), for the switches of Task 10.

### Task 3: Key reads in the data crate

**Interfaces (produces):**

```rust
// keys.rs
pub struct KeyField { /* the collection, the field name, validated */ }
#[non_exhaustive] pub enum KeyError { UnknownField, NotAllowed { reason: &'static str }, .. }
impl Schema { pub fn key_field(&self, collection: &CollectionName, field: &str) -> Result<KeyField, KeyError>; }

// database.rs
pub fn query_keys(&self, user: &User, key: &KeyField, values: &[RowId]) -> Result<Snapshot, QueryError>;
pub fn query_keys_delta(&self, user: &User, key: &KeyField, values: &[RowId], since: u64) -> Result<Resume, QueryError>;
pub fn expand_rows(&self, user: &User, collection: &CollectionName, rows: &[Row], plan: &ExpandPlan, only: Option<&BTreeSet<String>>, limits: ExpandLimits) -> Result<Vec<NodeRows>, QueryError>;
```

- [ ] `key_field` (spec 9.2): `id`, or a `relation` field with no field read rule that is the first column of a declared index. Make the private index check of `expand.rs` one public function and use it in both places. Tests: each refusal with its reason.
- [ ] `query_keys`: one statement, `IN (SELECT value FROM json_each(?))` in the form that Task 2 found, ANDed with the read rule; field read rules on output; `TooManyRows` above the snapshot limit. A test asserts the query plan (no scan) on `id` and on a relation field.
- [ ] `query_keys_delta`: 2a's two statements with the set as the filter. It refuses for the reasons of `query_delta` (also `Dependent`). Known cost, as for each filtered delta of 2a: a changed row outside the set comes back as a delete id and counts toward `MAX_DELTA_ENTRIES`; a refusal makes the caller send a full answer. Record this in spec section 20.
- [ ] `expand_rows`: move the node loop of `query_expanded` into a function that takes the connection and the parent rows; `query_expanded`, `query_keys` with a plan, and a delta call it in their own read transaction. `only` limits the nodes to those under the named forward fields (spec 10.3, an `update`).
- [ ] The left-out rule (spec 10.4): a dependent node, a node above the snapshot limit, and a node that would pass `MAX_EXPANDED_BYTES` are left out with every node under them. They are no longer errors. The root's bytes do not count. Change `expand_query.rs` to this.
- [ ] `key_differential.rs`: random schemas, users, rows and sets; `query_keys` equals the in-memory filter "the field is in the set" under the rules; `query_keys_delta` applied to the earlier answer equals a fresh `query_keys`.

### Task 4: Key subscriptions on the server (protocol 4)

**Interfaces (produces), wire as spec section 8:**

- `Sub` gets `keys: Option<KeySpec { field, values }>`. Exactly one of the key `where` (its value can be null) and `keys` is present; both or none is `invalid_message`. `orderBy`, `limit`, `until` with `keys` is `invalid_message`.
- `Keys { sub, n: u64, add: Option<Vec<String>>, remove: Option<Vec<String>>, since: Option<u64> }`; `Keyed { sub, n, seq, values, rows, deletes: Option<..>, full, expanded: Option<..> }`.
- `ErrorCode::InvalidKeys`. `PROTOCOL_VERSION` = `MIN_PROTOCOL_VERSION` = 4.
- `Limits::key_values` (10 000), `Limits::key_set_bytes` (1 MiB).
- `sync/src/keys.rs`: `KeySet` (a hash set of values, its byte count, and for each value the `seq` from which it is live).

- [ ] Protocol tests first (`tests/keys.rs`), frames asserted exactly: `sub` with `keys`; add; remove; add with `since`; a value given twice; a row whose value moves into and out of the set (`insert`, `delete`); a row that the user loses; each limit; each error.
- [ ] `subscribe` and `answer_sub`: a `keys` subscription is `Subscription.filter = None` with a new `keys: Option<KeySet>`; its snapshot is `query_keys`, its delta `query_keys_delta`.
- [ ] `on_commit`: a changed row matches when its value of the field is in the set AND the value's live `seq` is below the commit's `seq`; then the read rule as today (`Tracking::InMemory` or `Queried`). State is the set only (spec 9.5).
- [ ] `keys` (spec 9.4): `remove` first, at once, no answer. `add`: only the new values are read, in one transaction, through `PendingQuery::Keys` and `permitted_query` (the slot and a permit, as a `sub`). `keyed` with `full: true`, or `full: false` with `deletes` when `since` is given and the conditions hold. One token of the message bucket.
- [ ] Errors of `keys`: `invalid_keys` and `too_many_rows` carry the subscription's id and leave the subscription live with its old set; a refused `add` joins nothing. `frame_head`, `parse_failure` and `rate_limited` read `sub` for a `keys` frame, and the id length check covers it. `keys` for an unknown subscription, for one with `where`, or with an `n` that is not larger than the last one is `invalid_message`.
- [ ] Reconnect (spec 12): `Session.ready_seq`, set at `ready`. A `since: N` gets a delta when the session is resumed OR `N >= ready_seq`, with 2a's other conditions unchanged. Tests in `tests/reconnect.rs`: both branches, and `N` below `ready_seq` on a session that is not resumed gives a snapshot.
- [ ] A `keys` frame while the slot is busy waits its turn and the connection keeps reading (a test with `ping` and `pong`).

### Task 5: Expand as a prefetch on the server

- [ ] Delete the live membership: all of `sync/src/expand.rs` but `snapshot_nodes` (now a free function over `&ExpandPlan`), `Subscription.expansion`, the expand-first frame order, `Change.path`, `Cap`, `Database::has_child_after` with its statement and test, the cap and path code of `ExpandModel`, and the live tests of `tests/expand.rs`. The map's "Delete" list names the ranges.
- [ ] `expanded` (spec 10.3) on `snapshot`, on `delta` (for its `rows`; the rule "a `sub` with `expand` takes no delta" goes), and on `keyed`, each read in the frame's own transaction through `expand_rows`. A key subscription can have `expand`.
- [ ] `change`: `expanded` for an `insert`, and for an `update` whose forward link field of a path changed (only the nodes under that field). The read takes a feed permit with `try_acquire_owned`; with no free permit the `change` goes out with no `expanded`. At most `Limits::prefetch_rows` (100) rows of one subscription in one commit. A `delete`, and an `update` with no link change, run no query (a test counts the statements with the existing counter of `test_support`).
- [ ] `Limits::prefetch` (default true): when false, no frame has `expanded`. `Limits::feed_permits` set to 0 in a test gives `change` frames with no `expanded`.
- [ ] Tests, frames asserted exactly: the example of spec section 8; a back node with `capped`; a left-out node (dependent, too large); the three switches.

### Task 6: The server property test

- [ ] Move the harness of `tests/expand_property.rs` (generators, `Stored`, paths, `Run`, restarts) into `test_support.rs`; delete its membership model and its node and cap checks.
- [ ] `tests/keys_property.rs`: a reference client in Rust that follows spec sections 11.2 to 11.4 in the simplest form (a map of counts, filings from link values, `keys` add and remove, the version rule). Random schemas, users, commits (link changes, children added and removed, visibility changes, a dependent target), disconnects and reconnects (resumed and not).
- [ ] After each step: each key subscription holds exactly the rows of a fresh `query_keys` of its set; the reference client's stores equal a fresh `query_expanded` of each root query.
- [ ] The same run with `prefetch: false` and with no feed permit: the same final state.
- [ ] A meta-test, as in the old file: a planted defect (a live `seq` ignored; a `remove` ignored) makes the property fail.

### Task 7: The client's ledger and the version rule

Pure modules. No socket, no TanStack DB.

**Interfaces (produces):**

```ts
// version.ts
export function applyVersionRule<R extends { _version: number }>(stored: R | undefined, incoming: R): R

// key-ledger.ts
export interface KeyChange { add: string[]; remove: string[] }
export class KeyLedger {
    need(value: string): void            // count + 1
    release(value: string): void         // count - 1
    flush(): KeyChange                   // the values whose count crossed 0 since the last flush
    sent(values: readonly string[], n: number): void
    answered(values: readonly string[], n: number): string[]   // the values whose stored n equals n: now live
    isLive(value: string): boolean
    prefetched(value: string, seq: number): void
    takePrefetched(value: string): number | undefined
    reset(): void                        // every value not live; counts kept
    clear(): KeyChange                   // every count to 0
    journal<T>(run: () => T): T          // undoes each change of `run` when it throws
}
```

- [ ] `applyVersionRule`: the row with the higher `_version` wins; equal versions take the incoming row. `SubsetRows` gets the stored row from its caller and calls this one function in each upsert path (snapshot, delta, insert, update, keyed, expanded). Tests: each path.
- [ ] `KeyLedger`: synchronous; no value is the empty text or null (it throws for a programmer error); a value added and removed in one tick gives no frame; the old-answer rule of spec 11.2 (`n`); the journal.
- [ ] A model-based property test: random sequences of `need`, `release`, `flush`, `sent`, `answered` (also old and out of order), `reset`, a throw inside `journal`; the ledger equals a naive model after each step, and the union of `flush` results equals the model's set.

### Task 8: Key subscriptions in the connection

**Interfaces (produces):**

```ts
export interface KeyQuery { field: string; expand?: readonly string[] }
export interface KeyHandlers {
    onRows(frame: { seq: number; rows: Row[]; deletes?: string[]; full: boolean; values: string[]; expanded?: ExpandedNode[] }): void
    onInsert / onUpdate / onDelete  // as SubscriptionHandlers
    onKeysError(error: ServerError, values: string[]): void
    onError(error: ServerError): void   // the subscription ended
}
export interface KeySubscription { change(change: KeyChange, since?: (value: string) => number | undefined): void; end(): void }
Connection.subscribeKeys(collection: string, query: KeyQuery, values: string[], handlers: KeyHandlers): KeySubscription
```

- [ ] `protocol.ts`: the types and validators of spec section 8 (`keys`, `keyed`, `expanded` on `delta`, `change` and `keyed`); `cap` and `change.path` go; version 4.
- [ ] `client/tests/frame-gate.ts` (lesson 13): a proxy in front of the real server that holds each server frame and releases them one by one, or by a predicate, on the test's command. Each order of this plan becomes a deterministic test with it.
- [ ] `subscribeKeys`: the first values go in `sub`; later changes in `keys` frames with a rising `n`, `add` in chunks of `KEY_ADD_CHUNK` (500), all changes of one tick in one frame for each chunk. A second key subscription when the set would pass 10 000 values.
- [ ] `since` for a `sub` and for a `keys`: the client sends it when the socket is resumed, or when the number came from a frame of this socket (spec 12). The rule "no `since` with `expand`" goes.
- [ ] Errors: an `error` for a `keys` (`invalid_keys`, `too_many_rows`, `forbidden`) calls `onKeysError` and keeps the subscription; `rate_limited`, `storage` and a closed socket send the values again. No path calls `endSubscription` for a `keys` error.
- [ ] After `ready`: resumed, each key subscription sends `sub` with its live values and its `since`, then `keys` for the values that were not live. Not resumed: every subscription takes a snapshot, the subscriptions with `expand` first.
- [ ] Tests (`keys.test.ts`, `FakeSocket` for exact frames and the real server through the gate): each item above; add, remove and add again before the first answer (the old answer is dropped); the order rule of Task 2 item 7.

### Task 9: Filings, loads and the five-step apply

- [ ] `filing.ts`: for a row and the paths of its subset, the values that it needs (spec 11.3: forward `row[f]` when not null; back `row.id`), and the key set that owns each: (target address, field, the rest of the paths). One key set for each such triple and connection, held in the registry in place of the node mirrors.
- [ ] Shapes (ruling after Task 2): a bare `in(f, values)` always goes to the key set. `and(w, in(f, values))` (rc.1.6 puts the `in` last) goes to the key set only above `MAX_IN_VALUES` (100) values; TanStack DB applies `w` on the client. At or below 100 it is a plain `sub`, as today. One key is `in(f, [v])`, never `eq`.
- [ ] A new sync run (ruling after Task 2, item 11): `reload()` and a restarted sync call no `unloadSubset`, and today the new snapshot writes a kept row as an insert and fails with `DuplicateKeySyncError`. The write of a row that the store holds is an update, by the store's content, after the version rule. Test: `reload()` of a collection with rows and with filed relations gives no error, no ghost row and the newest version.
- [ ] `loadSubset` (spec 11.2): a load whose `where` is one of the shapes that Task 2 pinned, with a field that `key_field` would allow (the client reads this from `CompiledCollection`), goes to the key set with no limit of 100. It resolves when all its values are live, at once when they are. It rejects only for `invalid_keys`, `too_many_rows`, `forbidden`; an aborted load resolves with no rows. Every other `where` is a plain `sub`. `MAX_IN_VALUES` stays only for a plain `sub`.
- [ ] The five steps of spec 11.4 in one function with no `await`, used for `snapshot`, `delta`, `change` and `keyed`: count first (and record prefetched values with the frame's `seq`); the rows of `expanded` under their holders; the frame's own rows; the `keys` frames (a prefetched value with `since`); the releases. A throw undoes the earlier steps (`KeyLedger.journal`, `SubsetRows.change`).
- [ ] A link change adds the new value before it releases the old one. A row that moves inside a set moves its holder in the same step. A row that leaves ends its filings. A key subscription with paths files its own rows the same way.
- [ ] Sync cleanup (lesson 9): the session's counts go to zero and the client sends `keys` remove or `unsub`; a target collection that is cleaned up resets "live" for its values.
- [ ] Health (lesson 11): notifications go out in a microtask, compared by value.
- [ ] Delete (spec 11.5): `cover.ts`; the mirror, covers, pending releases and `cap` code of `expand.ts`; `borrow`, `checkCovers`, `watchCovers`, `nodesTargeting` of the registry; `covered`, `demote`, `lend`, `refresh`, `onCommit`, `onExpanded` of `collection.ts`; `expand-cover.test.ts`; the mirror tests of `expand.test.ts`. The map's "Delete" list names them.
- [ ] Tests (`filing.test.ts`, and `expand.test.ts` with the gate): TanStack DB asks for a join's key inside the parent's write and finds the value counted and prefetched (lesson 3); a joined row never shows without its relation; a prefetched row that no filing claimed leaves; a throw in step 3 leaves counts and stores equal to the state before the frame; an unknown delete is nothing (lesson 12).

### Task 10: The client proofs

- [ ] The switches (ruling after Task 2: the binary has no test setting, and gets none): the frame gate of Task 8 removes `expanded` from every frame ("prefetch off") or from `change` frames only ("no feed permit"). The server side of both switches is proved in Task 6.
- [ ] `keys-property.test.ts`: the real client against the real server. Random commits (through a second connection), link changes, mounts and unmounts of queries with joins, includes and `fetchRelations`, disconnects. After each step, when the client is settled (an event: the `commit` of the last write and no pending load): the stores hold exactly the rows that a fresh read of each query and its relations gives. Three runs: normal, prefetch off, no feed permit. Seeds are printed; a failure is fixed at its cause.
- [ ] `relations.test.ts` (spec section 16, real server): the two queries of the 2b spec's section 7.6; a join over 300 keys; a link change; a reconnect that sends `since` for every subscription and gets no snapshot (asserted on the frames); a membership added while mounted, in both mount orders (lesson 10); a mutation handler that waits for acceptance and not for visibility (lesson 8).
- [ ] An optimistic insert of a related row (Task 2, item 12): with the parent's value live, the row never leaves the live query's result between the settle and the `change` (a subscriber records every result). With the value not live yet, it can leave for one round trip: a known limit for spec section 20.
- [ ] The client suite runs one time more with the React Native polyfills (lesson 14): add the script and the CI step if they do not exist.

### Task 11: The example, the browser test and the documents

- [ ] `example/`: the authors collection reads through the new mechanism with no code change in the app if the API stayed; else the smallest change.
- [ ] `e2e/expand.spec.ts`: the new socket log (the `sub` with `expand`, the key subscriptions with `since`, an empty `delta`).
- [ ] `README.md`: relations (how they are live, the limits of spec section 20, TinyCld's rule for inner joins), protocol 4.
- [ ] The specs: this spec's status and a section "Changes made during the build (Part B)"; the design spec section 5; the 2b spec's sections that this part replaces get one line that points here.

## After the last task

The final review of the whole branch, on the most capable model, with the Review focus above and the ledger's rulings; one fix pass; a scoped re-review; push; a pull request. The merge waits for the owner.
