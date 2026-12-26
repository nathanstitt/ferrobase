# Sync, part 2c: offline write queue and local persistence: design

Date: 2026-12-07
Status: built (branch `offline-2c`, 2026-12-10). Plan: `docs/plans/2026-12-07-sync-2c-offline.md`. Section 20 lists the corrections that were made with the plan, after the spikes and during the build; section 21 lists the changes that the build made. Facts of the spikes: `docs/plans/2026-12-07-sync-2c-offline-facts.md`.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Writes", "Perhaps Later"). Builds on part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`, section 9: idempotent writes; section 8: reconnect).

## 1. Goal

A write that the app makes with no connection is stored on the device. It stays on the screen. It survives a reload of the page and a restart of the app. When the connection comes back, the client sends it, and the server applies it one time. A write that the server refuses leaves the screen, and the app learns why. This works on web and on native.

The parent design names `@tanstack/offline-transactions` for this part. This design does not use it (section 4). The owner decides (decision 1).

## 2. Not in part 2c

| Item | Where |
|---|---|
| Synced rows on the device (a cold start with no network that shows the lists) | A later part ("local row cache"). Section 15 says what it needs. With 2c, a cold start with no network shows only the queued changes. |
| An app shell that loads with no network (a service worker on web) | Sub-project 5. A native app has its bundle on the device. |
| A check of the base version of an offline edit, a merge, a conflict screen | Later. The server keeps its rule: the last write of a field wins (section 16). |
| RPC calls, channels and Yjs updates made offline | 2d |
| Sending while the app is closed (Background Sync, native background tasks) | Later |
| Encryption of the stored queue | 1c can add a key (decision 23) |
| Access tokens, token refresh while offline | 1c. 2c keeps the `userId` of `hello`. |
| More than one process of one native app on one queue | Not planned |

## 3. What exists (read in the code on `main`)

- **A write on the client.** `connection.write(ops)` makes a `PendingWrite` with a write key (`newWriteKey`: 16 random bytes as 32 hex characters), an order number and a timer (`client/src/connection.ts`, lines 203 and 278 to 297). The key is the same on every send (line 671). After a reconnect, `ready` sends every write with no answer again, in creation order, before any newer write (lines 1252 to 1259).
- **The wait limit.** A write waits `MAX_WRITE_WAIT_MS` (60 s) from its creation. Then it rejects with `unknown_outcome` (sent at least once), `offline` (never sent) or `rate_limited` (lines 184 and 699 to 717). All of this state is in memory: a reload loses it.
- **The order.** Writes reach the server in creation order (the invariant at lines 461 to 466). Several writes can be on the wire at the same time.
- **The collection handler.** `onInsert`, `onUpdate` and `onDelete` are one function, `persist`. It turns the mutations of the TanStack DB transaction into `WriteOp`s and calls `connection.write` (`client/src/collection.ts`, lines 493 to 515 and 875 to 886). Its promise resolves when the stream reaches the commit's number, and then TanStack DB drops the optimistic state. A reject rolls the optimistic state back.
- **The write key on the server.** `_writes` has the primary key `(user, key)` and holds the payload hash and the answer. A key with the same hash gets the stored answer. A key with another hash gets `key_reused`. The stored refusals are `rule_denied`, `invalid_row`, `hook_rejected`, `not_found`, `conflict` and `unknown_collection` (`crates/ferrobase-data/src/database.rs`, lines 545, 1253, 1314, 1331 and 3057). `storage` and `hook_timeout` are not stored. The rate check comes before the key check.
- **Retention.** The trim deletes a key whose `at` (the server's clock at the commit, in ms) is older than the retention (line 1359). The default is 7 days, the minimum is 1 day. `ready.limits.writeKeyRetentionSeconds` tells the client (`crates/ferrobase-sync/src/server.rs`, line 503). A resend after the trim runs the batch again.
- **The session.** `ready.resumed` is false when the database id, the schema version, the user or the role changed. The client does not see which of them changed.
- **The protocol version** is 5 (`crates/ferrobase-sync/src/protocol.rs`, line 11).

A branch that is not merged changes the write path. This design reads it as follows (commits `d8eb0aa`, `99859cd`, `e750707`; the id change is from the owner's note, the code was not read):

- A write with no net change makes no commit. Its answer is `ok` with the current sequence number, and its key is stored.
- An update or a delete of a row that the user cannot read is `not_found`.
- After a stop that was not clean, the server can have a new database id. Then no session resumes and every client takes snapshots.

## 4. The library does not fit; the queue is part of the client

`@tanstack/offline-transactions` 1.2.1 is the version for the client's pin: its peer range is `@tanstack/db` `^1.0.0-rc.0`, and `1.0.0-rc.1.6` is in that range (fact 1). Its source was read (section 5). It has an outbox, a retry loop, a leader election and a restore of the optimistic state. These parts do not fit Ferrobase:

| # | What the library does | Why it does not fit |
|---|---|---|
| 1 | Only a transaction that the app makes with `executor.createOfflineTransaction` or `createOfflineAction` enters the outbox. A `collection.insert()` goes to the collection's `onInsert` and is not stored. | Every screen of every package must change its writes. A write that an author forgets is lost with no error. |
| 2 | A tab that is not the leader stores nothing. It calls the mutation function directly. | A write made offline in a second tab is lost when that tab closes. |
| 3 | The order is `createdAt`, a wall clock in milliseconds. After a restart, two entries of one millisecond come in the order of their storage keys (random UUIDs). A clock that goes back changes the order. | Ferrobase gives creation order (2a, section 10). An insert and the update after it can be made in one millisecond. |
| 4 | One entry runs at a time. The next one starts after the mutation function of the first resolves. | The connection can have many writes on the wire. A long queue would take one round trip for each entry. |
| 5 | The default retry rule reads the error text: a message that holds `400`, `401`, `403` or `422` is final. | A Ferrobase message can hold such digits. The hook `shouldRetry` can replace the rule, so this alone is not a blocker. |
| 6 | "Online" is `navigator.onLine` or a visible tab. | The fact that counts is the `ready` of the socket. A custom detector can give it. Not a blocker alone. |
| 7 | No rule for the age of an entry against the key retention, and no hook before each send. | 2a requires it (section 9 of 2a). |
| 8 | The IndexedDB adapter turns a failed read into "no entry" (`get` gives null, `keys` gives an empty list), and it uses the default durability. | A failed read at the start must not look like an empty queue. |
| 9 | No storage adapter for native. | An own adapter is necessary in any case. |

Items 1 to 4 are the blockers. Items 1 and 2 cannot be changed from outside the library. The queue is therefore a module of `@ferrobase/client`. It sits under `connection.write`, where every write passes. From TanStack DB it uses only the calls that the library itself uses to restore optimistic state (fact 11).

What the library would cost if the owner keeps it: section 19.

## 5. Facts

Each fact that the design depends on, and how it is known. "OT" is `@tanstack/offline-transactions` 1.2.1, "DB" is `@tanstack/db` 1.0.0-rc.1.6; both were read from the public npm registry, paths are in the package's `src/`. "MDN" pages are under `https://developer.mozilla.org/en-US/docs/Web/API/`.

| # | Fact | Result | Evidence |
|---|---|---|---|
| 1 | OT 1.2.1 accepts DB 1.0.0-rc.1.6 | Proved | OT `package.json` lines 54 to 56 (peer `^1.0.0-rc.0`) and 74 (built against rc.1.5); `semver.satisfies('1.0.0-rc.1.6', '^1.0.0-rc.0')` is true. 1.1.4 and older pin DB 0.15.2 or older. |
| 2 | Only executor-made transactions are stored | Proved | OT `OfflineExecutor.ts` 389 to 420; `api/OfflineTransaction.ts` 43 to 87 |
| 3 | The idempotency key is a UUID, or a text that the caller gives; the mutation function gets it. Ferrobase's key rule (16 to 64 characters of `[A-Za-z0-9_-]`) takes both. | Proved | OT `api/OfflineTransaction.ts` 31; `executor/TransactionExecutor.ts` 169 to 172; 2a spec section 9 |
| 4 | Order by `createdAt`; one entry at a time | Proved | OT `executor/KeyScheduler.ts` 30, 38, 113; `outbox/OutboxManager.ts` 125 |
| 5 | Retry: no limit; delay `min(1000 × 2^n, 60 000)` ms plus up to 30 %; final by message text; `shouldRetry` replaces the rule | Proved | OT `retry/BackoffCalculator.ts` 9 to 11; `retry/RetryPolicy.ts` 31 to 37; `executor/TransactionExecutor.ts` 193 to 212 |
| 6 | A tab that is not the leader stores nothing | Proved | OT `OfflineExecutor.ts` 377 and 399 to 411 |
| 7 | Leader election: Web Locks, else BroadcastChannel, else "always leader" | Proved | OT `OfflineExecutor.ts` 216 to 233 |
| 8 | Storage adapters: IndexedDB and localStorage only; an adapter is 5 async functions on text | Proved | OT `types.ts` 140 to 146; `OfflineExecutor.ts` 145 to 173; `storage/IndexedDBAdapter.ts` 109 to 121 and 154 to 165 (errors become null and `[]`) |
| 9 | React Native: an entry point with a NetInfo detector; a custom detector is possible | Proved | OT `react-native/OfflineExecutor.ts` 13; `types.ts` 137 |
| 10 | No age rule; `beforeRetry` runs only when the outbox loads | Proved | OT `executor/TransactionExecutor.ts` 375 to 376 |
| 11 | A stored change can show again as optimistic state, as an **overlay**: `createTransaction({ autoCommit: false })`, `applyMutations`, `collection._state.trackTransaction`, `recomputeOptimisticState(true)`, and **no `commit()`**. The transaction stays in the state `pending`. This works for an insert, and for an update and a delete of a row that the store does not hold. `rollback({ isSecondaryRollback: true })` removes the change. `completeWithoutCommit()` and `touchCollection()` drop it, and the synced rows show. OT restores its outbox in this way: it never commits its restoration transaction. | Proved, for DB alone and with the Ferrobase adapter (key sets, kept rows, views): spike S1, facts S1.0d, S1.1 to S1.9, O1 to O11, T2 to T4. | DB `transactions.ts` 112 to 131, 412 to 416, 639 to 676; `collection/state.ts` 666 to 674; `collection/mutations.ts` 185 (the form of `globalKey`); OT `executor/TransactionExecutor.ts` 431 to 470, `OfflineExecutor.ts` 608 to 631 |
| 11a | A transaction in the state `persisting` holds back every committed sync transaction of each collection that it changes, from `commit()` until it settles: a snapshot, a change of another row, a change of the same row. Only a truncate goes through. A live query of such a collection stays `loading`. A transaction in the state `pending` holds nothing. The same is true in DB 1.0.0-rc.1.7. The authors of DB intend it and refused a flag that ends it. | Proved: facts S1.0, S1.0a to S1.0c, H1 to H7 | DB `collection/state.ts` 1126 to 1171; https://github.com/TanStack/db/issues/1625#issuecomment-5628666211; https://github.com/TanStack/db/issues/2184 |
| 11b | Without a queue (2a), a write with no answer holds its collections in this way for at most `MAX_WRITE_WAIT_MS` (60 s). | Proved: facts S1.0f, T1a, T1b | `client/src/connection.ts` (the wait limit of a write) |
| 11c | DB rolls back, with a transaction that fails, the `pending` transactions of the same `TransactionScope` that share a row with it. A transaction of another scope stays. | Proved: facts O5, S1.7 | DB `transactions.ts` 112 to 131 |
| 11d | The garbage collection of DB keeps a collection for a `persisting` transaction only. A collection with an overlay and no subscriber is cleaned up after its `gcTime` (5 minutes when the config names none), and the overlay is lost. One more subscription keeps both. | Proved: facts S1.9, O10, O11 | DB `collection/lifecycle.ts` 41, 577 to 586 |
| 12 | TanStack has packages that keep synced rows in SQLite: `@tanstack/db-sqlite-persistence-core`, `browser-` (wa-sqlite and OPFS), `react-native-` (`@op-engineering/op-sqlite` ^15.2.5), `expo-` (`expo-sqlite`). Each has a version 1.0.0-rc.1.6 that pins DB rc.1.6. | Proved that they exist. NOT PROVED that they fit the Ferrobase adapter. Not used in 2c. | npm registry; the README of the core package |
| 13 | Browser storage is "best-effort" by default: the browser can delete all data of an origin under storage pressure, the least recently used origin first. `navigator.storage.persist()` asks for storage that only the user deletes. Safari deletes data that a script wrote when the origin had no user interaction in 7 days of browser use. Private browsing deletes the data at its end. A full quota gives `QuotaExceededError`. Quotas are a share of the disk (Chromium 60 %, Firefox the smaller of 10 % and 10 GiB, Safari about 60 %). | Proved (documentation). Tested where a test can see it: a full quota aborts the transaction with `QuotaExceededError` and the records before it stay (Chromium only: no quota control in Firefox and WebKit); `navigator.storage.persisted()` is `false` in each engine. The eviction itself: NOT PROVED (no test reaches it). | MDN `Storage_API/Storage_quotas_and_eviction_criteria`; facts file S2.4, S2.6 |
| 14 | An IndexedDB transaction takes `durability: "strict"`: the commit is reported after the data is on the storage medium | Proved (documentation), and each engine accepts the option and reports `'strict'` (Chromium, Firefox, Playwright's WebKit). Whether each browser writes to the medium before `complete`: NOT PROVED (no test can see it). | MDN `IDBTransaction/durability`, `IDBDatabase/transaction`; facts file S2.3 |
| 15 | Web Locks: a lock has a name in the origin, one holder for an exclusive lock, a queue of requests, and `ifAvailable`. It needs a secure context (`https`, or `localhost`). | Proved (documentation) | MDN `Web_Locks_API` |
| 16 | A lock that a page holds is released when the page closes or crashes. A page in the background, also a frozen page, keeps its lock while it lives. **A page in Chromium's back/forward cache keeps its lock**, also with an open WebSocket, IndexedDB connection or BroadcastChannel: a request queued before it left waits; a NEW request is granted at once and Chromium drops the cached page. | Proved in Chromium, Firefox and Playwright's WebKit for close, crash and background; the cache in Chromium only (Firefox and WebKit not reached). Not proved for Safari or Chrome on Android. | Facts file S3.1 to S3.4, S3.3b to S3.3e |
| 17 | An object store with `autoIncrement` gives keys that grow over all connections of the database, and never gives a key again (also after the browser starts again) | Proved in Chromium, Firefox and Playwright's WebKit | Facts file S2.1, S2.2 |
| 18 | `BroadcastChannel` reaches every other page of the origin, and not its sender | Proved in Chromium, Firefox and Playwright's WebKit | Facts file S3.7 |
| 19 | `@op-engineering/op-sqlite` builds and runs in a Ferrobase native app (React Native 0.88, the native bundles of part 5b) | Proved, with op-sqlite 18.2.5 (the version that One 2.24.0 bundles). Part 1: the module stores rows that stay over a stop of the app (WAL, AUTOINCREMENT), on the iOS simulator and the Android emulator. Part 2 (the queue): `sqliteQueue(open)` stores two writes with no server, and after a stop of the app and a start with a server the server applies each one time; proved on the iOS simulator and on the Android emulator (the fixture's Android binary permits cleartext to the emulator's host address for the local test server; a product app uses `wss://`). | Facts file S4.v, S4.0, S4.1, S4.2 |
| 20 | React Native has no IndexedDB, no Web Locks and no BroadcastChannel | NOT PROVED (not read in React Native's source; not seen on a device). The design uses none of them on native: a native app gives `sqliteQueue(open)`, and the example picks it by platform (`example/lib/queue-storage.native.ts`). | — |
| 21 | The unmerged write path: `ok` with the current number for no net change; `not_found` for a row that the user cannot read; a new database id after a stop that was not clean | The first two: read in the commits. The third: the owner's note. | Section 3 |
| 22 | Node has a built-in SQLite module (`node:sqlite`) that the SQL adapter's tests can use | Proved for Node 22.23.5 and 25.9.0 (spike S2). Node 22 and 24 print `ExperimentalWarning` one time for each process that loads it; Node 25 prints none. The client's tests run on Node 26 or later, also in CI (decision 32: on macOS the undici of Node 25 throws an uncaught `setTypeOfService EINVAL` when a test server restarts). | Facts file, "Fact 22" |
| 23 | `indexedDB.databases()` lists the databases of the origin by name, in Chromium, Firefox and WebKit (the purge of another user's store and the format check need the list) | Proved in Chromium, Firefox and Playwright's WebKit | Facts file S2.5 |
| 24 | `navigator.locks.query()` lists the locks that other pages hold, by name | Proved in Chromium, Firefox and Playwright's WebKit | Facts file S3.6 |
| 25 | A queued change shows until its answer, also when the server deleted its row (an update) or holds a row with its id (an insert): the server's row is applied to the synced rows and hidden, with no limit while the entry waits | Proved (DB alone) | Facts file O15, O16 |
| 26 | The overlays sort by the creation of the app's transactions (`of`), and a restored entry below every live write (`order`); the queue sends in the order of the commits | Proved (DB alone) | Facts file O13, O14 |

### Spikes: the first task of the plan

Each one is a facts test that stays in the suite, as in 2a.

| Spike | What it proves | If it is false |
|---|---|---|
| S1 | Fact 11 with the real adapter and the real server: a restored insert, update and delete show; a refusal removes them; `ok` drops them when the stream reaches the number; a kept row of a key set is not lost. Done: it is true with the overlay, and it found facts 11a to 11d. | Not used. (It was: the restore replays the ops through `collection.insert`, `update` and `delete` inside a transaction. Such a transaction persists, so it has the hold of fact 11a.) |
| S2 | Fact 17, in Chromium, Firefox and WebKit (Playwright), and facts 13 and 14 as far as a test can see them (a strict transaction completes; a quota error is an event) | The order number comes from one record that each `add` reads and raises in its own transaction. |
| S3 | Facts 16 and 18: a second page gets the lock of a page that closed, that crashed (Chromium), that navigated away and that the test put in the background | Entries of a dead owner are adopted only when a page starts (the lock is asked with `ifAvailable` then). A page that died while others live waits for the next page load. |
| S4 | Fact 19: the queue on a simulator: write offline, stop the app, start it, the write is applied one time | The native adapter stores entries through AsyncStorage (one key for each entry, an index key), or the app gives its own `QueueStorage`. The interface of section 8 does not change. |

## 6. The client API

### What the app does

```ts
import { connect, indexedDbQueue } from '@ferrobase/client'

export const connection = connect({ url, userId, queue: indexedDbQueue() })
```

On native:

```ts
import { sqliteQueue } from '@ferrobase/client/sqlite-queue'
import { open } from '@op-engineering/op-sqlite'

export const connection = connect({ url, userId, queue: sqliteQueue(open) })
```

That is all. `collection.insert`, `update` and `delete`, a transaction of the app, and a direct `connection.write` are queued.

### What stays the same

- Without `queue`, nothing changes: a write waits 60 s, as in 2a. Its transaction persists until the server answers, and for that time its collections take no data from the server (fact 11b; decision 29).
- The collections, the live queries, and the calls that make a write.
- The write frame, the write key and the write order.

### What changes with `queue`

- **The transaction of a collection write settles when the entry is stored on the device** (decision 28). `collection.insert(...)`, `update`, `delete`, and a transaction with `writeMutations`, complete after the storage step, online and offline. `transaction.when('settled')` then resolves. It rejects only when the queue does not take the write: `queue_full`, `queue_storage`, `frame_too_large`, a problem of the ops that the client finds, or `offline` for a write after `close()` or `signOut()`. So a form that waits for `when('settled')` closes at once, also with no connection.
- **What `when('settled')` means with `queue`** (decision 28, Owner, accepted 2026-12-09): in `persistent` mode, "the entry is stored on the device"; in `memory` mode, "the entry is in memory: a reload loses it". It never means "the server has the change".
- **A refusal of the server never comes through `when('settled')`, `isPersisted` or a `catch` around a collection write.** Such code never runs for a refusal. A refusal comes through `connection.queue.onRefused` and `refused()`, and the change leaves the screen then. Code that must have the answer of the server for one write calls `connection.queue.answered(transaction)`.
- **The change stays on the screen from the write to the answer**, and the collection takes the data of the server all the time: a snapshot, a change of another user, a new live query (section 9, "How a change stays on the screen"). A row with a change that waits has `$hasPendingWrites === true` (a virtual property of TanStack DB).
- A write has no wait limit. A direct `connection.write(ops)` keeps its promise: it settles with the answer of the server, however long that takes.
- `connection.queue` (absent without the option):

```ts
interface WriteQueue {
    /** The same object until something changes: it fits `useSyncExternalStore`. */
    status(): QueueStatus
    subscribe(listener: () => void): () => void
    /** The writes that the server refused and that the app did not dismiss, oldest first (at most `MAX_REFUSED`). */
    refused(): Promise<RefusedWrite[]>
    onRefused(listener: (refused: RefusedWrite) => void): () => void
    /** Called for each refused write that the store deleted because the list had more than `MAX_REFUSED` (the oldest goes). */
    onRefusedDropped(listener: (dropped: RefusedWrite) => void): () => void
    dismiss(key: string): Promise<void>
    /** Removes an entry that is not on the wire now. Its change leaves the screen. */
    discard(key: string): Promise<void>
    /**
     * The answer of the server for the entry of `transaction`: it resolves when the server applied the entry and the
     * stream reached its commit, and it rejects with the code of the refusal (or `discarded`, `signed_out`, `closed`).
     * It resolves for a transaction whose handler ran in this queue and made no op. It REJECTS with `not_queued` for an
     * object that this queue does not know: a transaction of another connection, a transaction that is not committed,
     * a transaction whose own mutation function returned `connection.write(...)`, any other object. The same promise
     * for each call.
     */
    answered(transaction: object): Promise<void>
    /** Resolves when the queue holds no entry and no change of the queue is on the screen as a change that waits. For tests and for "all changes saved". */
    whenIdle(): Promise<void>
}
interface QueueStatus {
    mode: 'persistent' | 'memory'
    entries: number
    bytes: number
    /** Set while the first entry gets a transient refusal again and again (section 9). */
    stalled: { key: string; code: string; attempts: number } | null
    /** False when the browser can delete the store under storage pressure (fact 13). Null when unknown. */
    durable: boolean | null
}
interface RefusedWrite {
    key: string
    ops: WriteOp[]
    code: string
    message: string
    /** The field at fault and the app's code of the refusal, when the server gave them (protocol 6, part 3a). */
    field?: string
    reason?: string
    createdAt: number
    refusedAt: number
}
```

- `connection.signOut(): Promise<void>` closes the connection and deletes the user's store (section 8). It is a required member of `Connection` (a wrapper of a connection passes it on). A failed delete rejects, and a later call tries the delete again (correction 38).
- `memoryQueue()` is a storage in memory, for tests: `connect({ url, userId, queue: memoryQueue() })`. Its `mode` is `memory`.
- `discard` of an entry that is on the wire rejects with `discard_refused`. `discard` and `dismiss` of an unknown key resolve.
- `writeMutations(connection)` is a mutation function for `createTransaction`. It sends the mutations of all Ferrobase collections of the transaction as one batch, and it gives the queue what it needs to keep them on the screen, also after a restart. With `queue` it resolves when the entry is stored, as a collection handler does. A transaction whose own mutation function calls `connection.write(ops)` and returns that promise is queued too, but the queue does not show its change: the transaction persists until the server answers (with the hold of fact 11a for that time), and after a restart its change is not on the screen until the server answers. The README tells an app to use `writeMutations`.
- `answered` takes the transaction object that `collection.insert`, `update`, `delete` or `createTransaction` returned. After a restart no such object exists: the refused list is the record. An object that the queue does not know rejects with `not_queued` (decision 30, an `Owner` row): a silent resolve would tell the app "saved" for a write that this queue never had.
- The refused list keeps `MAX_REFUSED` (100) writes. When a refusal makes it longer, the store deletes the oldest in the same transaction, and `onRefusedDropped` tells the app each one that it deleted.

## 7. The queue

### An entry

One entry is one `write` frame: one batch, one server transaction, all or nothing.

| Field | Content |
|---|---|
| `n` | The order number. The storage gives it: it grows with each `add`, over all tabs. |
| `owner` | The connection that sends the entry (section 10). |
| `key` | The write key: 32 hex characters, made at creation. It never changes. |
| `ops` | The JSON text of the `ops` of the frame. Every send uses this text, so the server's payload hash is the same on every send. |
| `mutations` | For each mutation of the transaction: the collection address, the type, the row key, `modified`, `original`, `changes`. JSON. It serves only to show the change again (section 9). Empty for a direct `connection.write`. |
| `createdAt` | The device's clock, in ms. For display only. No decision reads it. |
| `sentUnder` | Null until the first send. Then the `ready.time` of the connection that first sent it (the server's clock, section 11). |
| `bytes` | The length of `ops` and `mutations`. |

### The key

- The idempotency key of the queue IS the write key of 2a. There is one key, not two. The parent design's sentence "the queue sends its own idempotency key as that key" holds: the queue makes the key and keeps it.
- The key is stored with the entry before the first send. So every send of the entry, before and after a restart, in any tab, carries the same key and the same payload text.
- The client never makes a new key for an entry. A new key for a write that the server possibly applied would apply it twice.

### Order

- **One owner.** The entries of one owner reach the server in `n` order, which is creation order. Several can be on the wire. The invariant of 2a holds unchanged: no write is on the wire while an earlier write waits to be sent again.
- **The overtaken rule (Ruling, correction 26; the owner can veto).** The server can hold back entry w1 (`rate_limited` or a transient code) while a later entry w2 of the same owner is on the wire. w1 is overtaken when the outcome of w2 is applied (`ok`) OR unknown: the socket closes before the answer of w2, or the app or the process stops. An overtaken entry ends as a refusal with the code of its wait, and is never sent again. When w2 is not applied (a refusal, or held back too), w1 goes out again. So that a restart decides the same, the entry stores the code of its wait (`heldFor`, `markHeld`) when the server holds it back with a later entry on the wire; the mark is cleared before w1 goes out again. A loaded or adopted entry with the mark ends as overtaken. The refusal of an overtaken entry is stored before the later entry leaves the store. While a mark or the refusal of an overtaken entry is being stored, no write frame goes out (also not a later entry that goes out again on a new socket), so a crash never finds a later entry on the wire with no stored mark of a refusal that the client got. An entry is on the wire only when its frame left: an entry whose `sentUnder` is being stored is not on the wire yet. When the server holds w1 back during that step, or a step of this rule starts, the frame of w2 does not leave when the step ends: its `sentUnder` is cleared, and w2 goes out after w1 (correction 36). So w1 is not overtaken, and is not marked.
- **Limit; owner informed (correction 28).** Two entries w1 and w2 of one owner are on the wire, and the process stops before the client stored any answer (no answer came, or the transient answer of w1 came and the process stopped before its mark was stored). The client cannot know whether the server ran w1 or w2. After the restart it sends w1, then w2, with their keys: if the server had held w1 back and applied w2, the server now applies w1 after w2. Only the server can close this, with an **order check by the server**: each `write` frame names the key of the write before it of the same owner (`after`), and the server refuses a write whose `after` key it holds as not applied (`out_of_order`), so that the client ends w1 as overtaken. That is a change of the protocol, outside 2c.
  - **A failed store.** When the mark of w1 cannot be stored (the store gives an error), the client ends w1 as overtaken at once, as it does when it cannot clear a mark: the refusal is a step of the rule, so no write frame goes out until it is stored. If the refusal cannot be stored too and the process then stops, the restart finds w1 with no mark and sends it before w2: this is the limit above, and the error of the store was reported to the app (`queue_storage`).
- **Across collections.** The order is over all collections: the queue is one list for each connection. An insert into `authors` and a later insert into `notes` that names the author arrive in that order.
- **Across owners** (decision 33): the entries of all owners reach the server in `n` order as far as one tab can see them. Before a tab sends an entry, no entry of another owner with a smaller `n` is in the store: each such entry was sent and removed by its owner, or this tab adopted it and sent it first. Each tab has its own socket, as today. At a cold start one owner takes all entries and sends them in `n` order.
- **A refusal does not stop the queue.** The entries after a refused entry are sent. Each one is decided by the server on its own. An update of a row whose insert was refused gets `not_found`.
- **An entry is stored before it is sent.** `write` adds the entry with a strict transaction and sends the frame when the add is done. The adds of one owner run in creation order. The add stores no `sentUnder`: an entry is marked only when its frame goes out, on every path (a pass of the queue marks the entries that it sends in one storage step before their frames; correction 27). So an entry that waits (behind a held-back entry, or for the order check of a living owner) never ends as `unknown_outcome`.

### Batches and transactions

- A TanStack DB transaction is one entry. The server applies all of its ops or none.
- A `collection.insert()` outside a transaction is a transaction of its own in TanStack DB: one entry.
- The queue does not join entries and does not split one. An entry larger than the server's frame limit rejects at creation with `frame_too_large`. The limit comes from the last `ready` (the queue stores it); before the first `ready` it is 1 MiB.

### Limits

`MAX_QUEUE_ENTRIES` (10 000) entries and `MAX_QUEUE_BYTES` (64 MiB). A write above one of them rejects at once with `queue_full`, and its change leaves the screen. At the client's pace (40 frames in a second with the default limits) a full queue takes about 250 s to send.

## 8. Local persistence

### What is stored

The queue, the refused writes (at most `MAX_REFUSED`, 100; the oldest go), and a small record: the limits of the last `ready`. Not the synced rows (decision 4).

### The storage interface

The queue talks to a `QueueStorage`. An app can give its own.

```ts
interface QueueStorage {
    /** Opens the store of one server and one user. Deletes the stores of other users of that server (see below). */
    open(scope: { server: string; user: string }, owner: string): Promise<QueueStore>
    /** Ends what the storage keeps open while no store is open (the SQL adapter: its index connection). The connection calls it after `close()` and `signOut()`. Optional. */
    close?(): Promise<void>
}
interface NewEntry { key: string; ops: string; mutations: string; createdAt: number; sentUnder: number | null; bytes: number }
/** `heldFor`: null, or the code of a wait that the server gave the entry while a later entry was on the wire (section 7, the overtaken rule). */
interface StoredEntry extends NewEntry { n: number; owner: string; heldFor: string | null }
interface StoredLimits { maxFrameBytes: number; writeKeyRetentionSeconds: number }
interface QueueNotice { code: 'queue_unavailable' | 'queue_format' | 'queue_purged'; entries: number }
interface QueueStore {
    readonly mode: 'persistent' | 'memory'
    /** What the open found: a deleted store of another format or of another user (with the count of its entries), or no usable storage. */
    readonly notices: readonly QueueNotice[]
    durable(): Promise<boolean | null>
    /** Takes the entries of every owner that no longer lives, and gives them with the refused writes and the record. */
    load(): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }>
    /** Resolves with `n` when the entry is on the storage medium. */
    add(entry: NewEntry): Promise<number>
    /** Stores `sentUnder` of the entries `ns` where it is null (their frames leave now). Null clears it: the frames did not leave (the socket closed during the step). */
    markSent(ns: number[], sentUnder: number | null): Promise<void>
    /** Stores `heldFor` of the entry `n` (null clears it). */
    markHeld(n: number, heldFor: string | null): Promise<void>
    /**
     * The order over owners (section 10, decision 33): resolves when the store holds no entry of a LIVING other owner
     * with a number below `n`. It makes a new lock request for each other owner of such entries; when it gets the lock
     * (the owner is dead or was dropped from the cache), all entries of that owner become this owner's AT ONCE: the ones
     * below `n` go to `adopted` (in `n` order) before the call waits for any living owner, and the connection takes them
     * at once (not behind the wait for `n`); the ones at or above `n` go to the `onAdopted` listeners and are merged by `n` with this owner's entries.
     */
    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void): Promise<void>
    /**
     * Removes the entry. With `refused`, adds the refusal in the same transaction, and deletes the oldest refused writes
     * above `MAX_REFUSED`: it resolves with the deleted ones (for `onRefusedDropped`).
     */
    settle(n: number, refused: RefusedWrite | null): Promise<RefusedWrite[]>
    dismiss(key: string): Promise<void>
    setLimits(limits: StoredLimits): Promise<void>
    /** Calls `listener` when this owner got the entries of an owner that died. */
    onAdopted(listener: (entries: StoredEntry[]) => void): () => void
    /** Deletes the store. */
    destroy(): Promise<void>
    close(): void
}
```

A failed read rejects: it never looks like an empty queue. When the open or the load fails, the connection reports `queue_storage` one time, refuses each write with `queue_storage`, and sends no write. The stored entries stay for the next start.

### Web: IndexedDB

- One database for each scope: `ferrobase-queue-v1:<server>:<user>`. Object stores: `entries` (key `n`, `autoIncrement`), `refused` (key `key`), `meta`.
- Every write transaction uses `durability: "strict"`.
- Why not OPFS: SQLite on OPFS needs a WebAssembly build and a worker, and the queue needs three small tables. Why not localStorage: 5 MiB, synchronous, and no transaction over two tabs.
- The browser can delete the store (fact 13). The client does not call `navigator.storage.persist()`: Firefox asks the user, and that must come from a gesture in the app. `status().durable` tells the app. The README says when to call it.
- Safari's rule of 7 days (fact 13) can delete a queue that the user did not open for a week. This is a known limit.
- No `indexedDB` or no `navigator.locks` (private mode in some browsers, an origin that is not secure): the queue runs in `memory` mode and reports `queue_unavailable` one time. Writes then wait with no limit and are lost at a reload.

### Native: SQLite

- `sqliteQueue(open)` takes a small driver: open a file, run a statement, run statements in a transaction, delete the file. The documented binding is `@op-engineering/op-sqlite` (spike S4). The same module can serve the local row cache later (fact 12).
- One file for each scope, in the app's own data directory. Tables `entries` (`n INTEGER PRIMARY KEY AUTOINCREMENT`), `refused`, `meta`. `journal_mode = WAL`, `synchronous = FULL`.
- The scope text (a URL and a user id) is not a file name. One index file, `ferrobase-queue-v1-index.sqlite`, gives each scope a number, and the file of a scope is `ferrobase-queue-v1-<number>.sqlite`. The purge of another user's store reads the index.
- One process, one owner: `load` takes every entry. When an app has two connections on one storage object, `load` does not take the entries of the other open connection, and `clearOlder` waits for the older entries of the other open connection (the same rule as the tabs, with "the connection closed" in place of "the lock is granted").
- One storage object for one location: a second SQL storage object on the same files is refused (a registry in the process, and the exclusive locking mode of the index file). Two objects would each think that they own every entry, and would send the same entries twice (correction 30).
- `destroy` (sign-out) closes every other open store of the scope first, in every storage (correction 30).
- Use the op-sqlite version that One bundles (18.2.5 with One 2.24.0): One autolinks it into every native app, and another version gives JavaScript that does not match the binary's native code (fact 19).
- The SQL of the adapter runs in the test suite against Node's SQLite through the same driver interface, so its logic is proved without a device.

### Size

Section 7 gives the queue's own limits. A storage error on `add` (a full quota) rejects that write with `queue_storage`; the change leaves the screen. The entries that are stored stay.

### A change of the stored format

The format version is in the store's name (`v1`). A client with another version deletes the old store and reports `queue_format` with the count of entries that it dropped. Nothing is live, so no reader of an old format exists. When Ferrobase is live, a new format must read the old entries first (section 15).

### A change of the app's schema

An entry holds wire ops. After an app update the server decides each one: an op that the new schema does not take is `invalid_row` or `unknown_collection`, which are refusals (section 9). A stored change of a collection that the app no longer registers is sent but not shown.

### Sign-out and a change of user

- A store belongs to one server and one user. The client opens only the store of the `userId` of `connect`.
- `connection.signOut()` closes the connection, rejects the entries that are not answered with `signed_out`, and deletes the store: the entries, the refused writes and the record. The app reads `status().entries` first and asks the user when it is not 0. `signOut()` after `close()` deletes the store too: it opens the store again for the deletion (correction 30).
- `connection.close()` keeps the store. The same user gets the entries at the next `connect`. The promise of each write with no answer rejects with `closed`.
- **A change of user deletes.** `open` for user B deletes every store of the same server that belongs to another user, unless a live connection of that user holds it (its lock is held: another account in another tab). On web, each open store also holds the shared lock `ferrobase-queue:<scope>`; the purge asks for that lock in exclusive mode with `ifAvailable` and deletes inside it. It finds the stores with `indexedDB.databases()` (fact 23). The deleted entries are lost. `queue_purged` is reported with the count. So the next user cannot read the rows of the user before, also not with the browser's tools.
- The stored rows are plain text. A person with access to the device's files or to the browser's tools during a session can read them, as they can read the page.

## 9. Replay at reconnect

### Start

1. `connect` opens the store and calls `load`. The entries come in `n` order.
2. Each entry becomes a pending write of the connection, in that order, before any write that the app makes after the start.
3. The change of each entry shows again: for each entry with `mutations`, the client makes one overlay (fact 11; "How a change stays on the screen", below). A collection that registers later gets its entries then. No overlay holds a frame of the server back: the first snapshots show under the overlays.
4. At `ready`, the subscriptions go out first, as today, but not before the load ended: a `ready` that comes during the load sends no `sub`, key subscription or `agg`, and the end of the load sends them. So no snapshot shows a row before its restored overlay (no flash of the server's value). Then the queue checks the age of each entry that was sent before (section 11) and sends all entries in order. The send queue stores `sentUnder` for the entries whose frames leave now for the first time (one transaction), just before they leave.

### How a change stays on the screen

A transaction of TanStack DB that persists holds back every frame of the server for its collections (fact 11a). An entry can wait for its answer for a long time: offline, a slow server, `rate_limited`, a transient refusal. So the queue keeps no transaction in the state `persisting` while an entry waits. It shows the change with an **overlay**.

- **The overlay** is one TanStack DB transaction for each entry that has `mutations`. It holds the stored mutations (`modified`, `original`, `changes`) of all collections of the entry. It is never committed, so it stays `pending`: its rows show as optimistic state, and the sync of its collections is free (fact 11). The app does not see the overlay as an object.
- **A live write.** The collection handler (and `writeMutations`) runs inside `commit()` of the app's transaction. In that same tick it makes the overlay, with the place of the app's transaction in the order of the collection's transactions (the fields `createdAt` and `sequenceNumber`). Then it gives the write to the queue, and its promise resolves when the entry is stored. The app's transaction then completes, and TanStack DB drops its optimistic state; the overlay shows the same rows, so no row changes on the screen (facts O1, O6). The collections of the write are held only for the storage step.
- **A write that the queue does not take** (`queue_full`, `frame_too_large`: found before the storage step; `queue_storage`: the storage step failed): the queue ends the overlay, then the handler rejects. The app's transaction rolls back, as in 2a.
- **A restored entry** (after a restart, or adopted from a dead owner) gets its overlay when its collection is registered. Its place in the order is before every transaction of this run: `createdAt` 0 and the entry's `n` as `sequenceNumber`. No clock is read.
- **The overlays have a `TransactionScope` of their own.** TanStack DB rolls back, with a transaction that fails, the `pending` transactions of the same scope that share a row (fact 11c). A failed write of the app must not remove the change of an entry that still waits.
- **The end of an overlay.** `ok`: the queue drops it (`completeWithoutCommit`, `touchCollection`) when the stream reached the commit's number, so the server's row is in the collection before the overlay goes (facts O1, T2). A refusal, `discard`, `signOut`, `close`: the queue rolls it back with `rollback({ isSecondaryRollback: true })`, which touches no other transaction (facts O2, T3).
- **The queue keeps the collection.** A collection with an overlay and no subscriber is cleaned up by TanStack DB, and the overlay is lost (fact 11d). While a collection has an overlay, the queue holds one subscription of it (`collection.subscribeChanges` with a listener that does nothing). It ends the subscription with the last overlay of that collection.
- **A row of an overlay is a whole row.** A change of another user to another field of the same row is applied to the synced rows, and the screen shows it when the entry is answered (section 16).
- **The internals of TanStack DB that this uses** are in the facts file ("Internals of TanStack DB that the overlay uses"). Each one has a facts test that fails when a new version changes it (decision 31).

### The answers

| The server's answer | Meaning | The queue | The screen |
|---|---|---|---|
| `ok` with a new number | Applied now | Removes the entry at once | The change stays. The overlay goes when the stream reaches the number; `answered` resolves then. |
| `ok` with a stored number | Applied before; the answer was lost | Removes the entry | The change stays. The overlay goes when the resumed subscriptions are in (the carried write of 2a). |
| `ok` with the current number (no net change) | The rows already had these values | Removes the entry | The overlay goes at once. |
| `rule_denied`, `invalid_row`, `hook_rejected`, `not_found`, `conflict`, `unknown_collection` (new or stored) | The server decided: no | Removes the entry and adds a refused write, in one transaction. Never sends it again. | The overlay is rolled back: the change leaves the screen. `onRefused`, `answered` and the promise of a direct `connection.write` give the code and the message. |
| `key_reused` | The stored payload differs. This is a defect or a damaged store. | As a refusal. Never a new key. | As a refusal |
| `storage` (and `server_busy`) | The server did not run the batch | Keeps the entry. Sends it again with the same key after 1, 2, 5, 10, 30, then every 60 s. The later entries wait behind it. After 3 attempts `status().stalled` is set. | The change stays. The app can show "not saved yet" and offer `discard`. |
| `rate_limited` | The server did not run the batch | Keeps the entry. Sends it again with the same key after 1 s, doubled for each `rate_limited` answer in a row, at most 30 s (`RATE_RETRY_MAX_MS`). The later entries wait behind it. After 3 such answers in a row `status().stalled` is set (code `rate_limited`). Another answer starts the count again. | The change stays. The app can show "not saved yet" and offer `discard`. |
| `storage`, `server_busy` or `rate_limited`, and then `ok` for a later entry of the same connection that was on the wire | The later entry overtook this one | As 2a's rule for an overtaken write: a refusal with the code of the wait. It is not sent again, because the server would apply it after the later entry. | As a refusal |
| The socket closes before the answer | Not known | Keeps the entry with its `sentUnder`. Sends it again after the next `ready`. | The change stays |
| The key is no longer kept | The server cannot say this: it would run the batch again | The queue never sends such an entry (section 11). It removes it and adds a refused write with `unknown_outcome`. | The change leaves the screen. The rows from the server show what is true. |
| `unsupported_protocol`, `unknown_user` | The connection stops | Keeps every entry. A new app version, or `signOut`, decides. | The changes stay until then |
| The frame is larger than the limit of this server | The limit went down after the entry was made | As a refusal, with `frame_too_large` | As a refusal |

The rule for a code that the table does not name: `rate_limited` is as in the table (a write with no queue keeps the rule of 2a: again after 1 s); `storage` and `server_busy` are transient (`server_busy` comes with part 3a); every other code of a failed write is a refusal (also `rejected`, which replaces `hook_rejected` in part 3a, and `server_error` of part 3a: a hook that throws throws again, so the write goes to the refused list with its code, where the app keeps it and can send it again; a ruling for the merge with 3a, correction 42). `hook_timeout` is a refusal too (a ruling, 2026-12-24): the hook limits count CPU time, so the same write passes the same limit again; the refused write has the name of the limit in `reason`.

### How optimistic state is rolled back

- With no queue: the handler's promise rejects, and TanStack DB rolls the transaction back, as today.
- With a queue, a write that the queue does not take: the same, at once.
- With a queue, an entry that the server refuses, live or restored: the queue rolls its overlay back. The app's transaction completed before (at "stored"), so it does not reject.
- TanStack DB also rolls back other transactions on the same rows, but only those that are `pending` and in the same scope. The overlays are `pending`, in a scope of their own, and the queue rolls each one back as a secondary rollback. So the end of one entry, and a failed write of the app, never remove the change of another entry (facts O2, O5). The queue cancels no entry by itself. The server decides each one, and the stream brings the result.

### What the user sees

- Offline: each change shows at once and stays, also after a reload.
- Back online: nothing moves when the server accepts. A refused change disappears.
- At all times the lists show the data of the server: a change of another user shows while an own change waits for its answer, also when the first entry of the queue is stalled.
- The app shows the count of unsent changes from `status()`, and a list of refused writes from `refused()` until the user dismisses each one. A refusal that comes while no screen listens (at the start) is in that list.

## 10. Multiple tabs

- **Each entry has one owner at a time.** An owner is one connection. It has a random id and holds the Web Lock `ferrobase-queue:<scope>:<owner>` until it closes or its page goes away.
- **A tab stores and sends its own writes.** Every tab stores its entries in the shared store, so a write of any tab survives. Each tab sends its own entries on its own socket.
- **Adoption.** At `load`, the store asks for the lock of each other owner that has entries, with `ifAvailable`. A lock that it gets belongs to a dead owner. It moves the entries of all dead owners to itself in one transaction and gives them in `n` order. For each living owner it queues a lock request. When the request is granted, that owner died: the store moves its entries and calls `onAdopted`. The connection shows them and sends them.
- **New owners.** Each owner posts its id on the `BroadcastChannel` `ferrobase-queue:<scope>` when it opens. The others then queue a request for its lock. A new owner reads `navigator.locks.query()` (fact 24) and queues a request for the lock of each living owner, also of one that has no entry yet.
- **Two tabs that start at the same time:** only one gets the lock of a dead owner. The other waits in the queue of that lock and then finds no entry.
- **The order over tabs (decision 33, a `Ruling`).** Before a tab sends an entry `n`, it reads the store for entries of other owners with a number below `n`. While there is one: (1) for each owner of such entries, the tab makes a NEW request for that owner's lock (a request queued earlier does not count: Chromium does not grant a request that was queued before the owner's page went into the back/forward cache, facts S3.3b, S3.3d); (2) when the request is granted, the owner is dead or was dropped from the cache (Chromium drops a cached page at once for a new request: facts S3.3c, S3.3e), and the tab adopts all of its entries at once: the entries below `n` are given to the connection at once, and it takes them in `n` order while its wait for `n` goes on: each by the same rule (it waits only for older entries of living owners, which is usually none), so they are not held behind the wait for `n`; the entries at or above `n` become this tab's and are merged by `n` with its own entries (they are not sent before `n`); (3) when the owner lives, the tab waits until those entries leave the store (each owner posts `settled` on the channel after a removal, and the tab reads the store again); (4) a lock request that is still queued when those entries leave the store, or when the wait ends, is aborted (an `AbortSignal`). The wait is only for the entries of living owners. Why the adopted entries go out at once: tab B waits for an entry `c2` of living tab C, and C waits for an entry `a1` that B adopted from a dead tab A; if B sent `a1` only after its own wait ended, neither tab would send (a deadlock). Why only the entries below `n`: a dead tab A with `a1` and `a3`, and B with `b2`; if B sent `a3` before `b2` and both change one row, the server would keep the older `b2`. Without this rule a tab in the cache with an older unsent update X=1 comes back, or is adopted, after another tab sent a newer X=2; the server then keeps X=1, and the newer edit is lost with no refusal.
- **Lock requests** (correction 30). A store keeps at most ONE lock request for each other owner; `clearOlder` aborts it and puts a NEW one in its place (Chromium never grants a request that was queued before the owner's page went into the back/forward cache). An owner posts `hidden` at `pagehide` and `shown` at `pageshow`; at `hidden` the other stores renew their request for that owner after 100 ms, 500 ms and 2 s, then every 5 s, until it is granted, no entry of that owner waits, or the owner posts `shown`. Without them, a page that went into the cache after another store's request stalled that store (the group review of Tasks 7 to 9). With the `hidden` message alone, 5 of 10 runs raced; with the renewals, 20 of 20 passed.
- There is no leader and no election. A tab waits for another tab only for an entry that is older than its own. A background tab that the browser slows down delays its own entries and the newer entries of the other tabs.
- **What the other tabs see.** A tab does not show the unsent changes of another tab. It gets each change from the server after it is applied, as today.
- **Why not one leader that sends everything:** it gives one order over all tabs, but every write of every tab then waits for the leader's tab, also when that tab is in the background, and the result must come back over a channel. The cost of the choice made: a newer write of one tab waits for an older write of another living tab (decision 33).
- Native: one owner. No lock and no channel.

## 11. Time and ids

- **Ids.** `newId()` makes a ULID from the device's clock and random bytes, online or offline (`client/src/id.ts`). The server checks the form, not the time. An id made offline is valid when it arrives days later. A wrong clock makes ids that sort before or after the ids of other devices; nothing else depends on it.
- **The server never reads a clock of the client.** A queued write has no time field of its own. Its commit time is the time of the replay. A date field that the app fills holds the device's time.
- **The age of an entry is measured with the server's clock.** `ready` gets the field `time`: the server's clock in ms. This is protocol version 6 (decision 11).
  - When an entry goes on the wire for the first time, the queue stores `sentUnder`: the `time` of that connection's `ready`. The entry is never sent before this is stored. The mark is stored when the frame leaves the send queue for the socket, not when it goes into the send queue: a frame that waits there for a token of the rate or for a step of the order is not marked. If the socket closes while the mark is stored, the frame did not leave, and this process does not refuse the entry for its age.
  - The server can apply that send at or after `sentUnder`. It keeps the key at least until `sentUnder + retention`.
  - At each `ready`, an entry with `sentUnder` is sent again only when `ready.time < sentUnder + writeKeyRetentionSeconds × 1000 − EXPIRY_MARGIN_MS` (1 hour). Else its key can be gone: the queue removes it with `unknown_outcome`.
  - An entry that was never sent has no age limit: no key of it can exist, so it cannot be applied twice.
  - A clock of the device that jumps changes nothing. A clock of the server that goes back only keeps keys longer.
- An entry reaches this limit only when it was sent, got no answer, and the device then stayed away for the whole retention (7 days by default).

## 12. A change of the database id

The queue does the same as at any reconnect: it sends every entry, with its key, in order. It does not need to know that the id changed.

| The entry | A stop that was not clean | A restore from an older backup (`ferrobase data new-id`) | Another database behind the same URL |
|---|---|---|---|
| Never sent | Applied now | Applied now, against the older rows | Applied now |
| Sent, no answer, and the server kept the commit | The key was stored in the commit's transaction, so it is there: the stored answer | The same, when the backup holds the commit | — |
| Sent, no answer, and the commit is lost | The key is lost with it: the batch runs now, one time | The same | The batch runs now |
| Answered `ok`, removed from the queue, and the commit is lost | Lost. The queue no longer holds it. | Lost | — |

- Every entry was made against an older state. That is true for every offline write: other users changed rows in the meantime. The server checks each op against the rows and the rules of now. An update or a delete of a row that is gone is `not_found`; an insert of an id that exists is `conflict`. Both are refusals that the app sees.
- The client takes snapshots of every subscription first (the subscriptions go out before the writes). The new rows show at once; the queued changes stay on top of them, as overlays, until the server answers each one.
- The age rule of section 11 holds across the change: it uses the server's clock, not the database.
- The alternative, to drop the queue when the id changes, loses the user's work in the common case (a server that stopped without a clean shutdown and has the same data). The client also cannot see the id: `resumed: false` is the same for a new schema or a new role.
- The last row of the table is a limit of the server's durability, not of the queue. Section 15 says what would close it.

## 13. Limits, constants and error codes

| Name | Value | Where |
|---|---|---|
| `PROTOCOL_VERSION` | 6: `ready.time`. Parts 1d (`fts-1d`) and 3a (`js-runtime-3a`), not merged, also take 6. No release speaks 6, so version 6 holds the additions of all three parts, each in its own list in the doc comment of `PROTOCOL_VERSION`, and `MIN_PROTOCOL_VERSION` stays 6. The merge plan is in section 21. | `ferrobase-sync` `protocol.rs`, `client/src/protocol.ts` |
| `MAX_QUEUE_ENTRIES`, `MAX_QUEUE_BYTES` | 10 000, 64 MiB | `client/src/queue.ts` |
| `MAX_REFUSED` | 100 | `client/src/queue.ts` |
| `EXPIRY_MARGIN_MS` | 3 600 000 | `client/src/queue.ts` |
| `TRANSIENT_RETRY_DELAYS_MS` | 1000, 2000, 5000, 10 000, 30 000, 60 000 | `client/src/queue.ts` |
| `STALLED_AFTER` | 3 attempts (also 3 `rate_limited` answers in a row) | `client/src/queue.ts` |
| `RATE_RETRY_MAX_MS` | 30 000 (the longest wait after `rate_limited` answers in a row; the wait starts at 1000 and doubles) | `client/src/queue.ts` |
| `QUEUE_FORMAT` | 1 | `client/src/queue.ts` |
| `MAX_WRITE_WAIT_MS` | 60 000, only without `queue` | `client/src/connection.ts` (as before) |

New codes of the client (no new code of the server):

| Code | Given to | Meaning |
|---|---|---|
| `queue_full` | The write | The queue holds `MAX_QUEUE_ENTRIES` or `MAX_QUEUE_BYTES` |
| `queue_storage` | The write; and `onProtocolError`, one time | The storage refused the entry (a full quota, a failed transaction); the open or the load failed; a removal failed; the delete of `signOut()` failed (it rejects too); a store or the storage failed to close (the close of the connection goes on) |
| `signed_out` | The write | `signOut` ended it before the server answered |
| `closed` | The write; a load that waits at `close()` | `close()` ended the connection before the server answered; the entry stays in the store. A subscription, an aggregate or a key subscription that waits for its first answer when the app calls `close()` or `signOut()` ends with this code, and the adapters end its load with no rows and no error (a rejected load makes TanStack DB log each live query). A call or a load after the close gets `offline` (correction 30) |
| `discarded` | The write | The app called `discard` |
| `discard_refused` | `discard` | The entry is on the wire |
| `not_queued` | `answered` | The queue does not know the object (decision 30) |
| `queue_unavailable` | `onProtocolError`, one time | No usable storage: `memory` mode |
| `queue_format` | `onProtocolError`, one time | A store of another format was deleted, with the count of entries |
| `queue_purged` | `onProtocolError`, one time | The stores of other users were deleted, with the count of entries |

"The write" is: the promise of a direct `connection.write`, and `connection.queue.answered(transaction)`. The transaction of a collection write itself rejects only with `queue_full`, `queue_storage`, `frame_too_large`, a problem of the ops (section 6), or `offline` after the close.

`unknown_outcome` gets one more cause with `queue`: an entry that was sent, got no answer, and is older than the key retention. With `queue`, a write that the app makes while the connection is open never gets `offline`: it waits in the queue with no limit. A write that the app makes after `close()` or `signOut()` makes no entry and rejects with `offline`, as a call after the close does (correction 39).

## 14. Proof

No test asserts an upper bound of elapsed time. No test sleeps or polls with a deadline. A test waits for an event: a frame in the gate, `whenIdle()`, `onRefused`, a status change, a row in the page.

**Unit (vitest; `memoryQueue()` and a storage with faults; the frame gate of `client/tests/frame-gate.ts`)**

- One test for each row of the table in section 9: the frames, the store after it, the status, and what the collection shows.
- The key and the payload text are the same on the first send, on a resend, and on a send by a new connection over the same storage.
- Order: 50 writes over two collections made with the socket closed arrive in creation order; a write made after the start goes after the loaded entries; the entries after a refused entry are sent.
- "Stored before sent": the gate holds the storage's `add`; no `write` frame is on the socket until it resolves.
- Age: with `ready.time` given by the gate, an entry with `sentUnder` at the limit is not sent and ends as `unknown_outcome`; one below the limit is sent; an entry never sent is sent at any age.
- Transient refusals: the delays come from a test clock; `stalled` is set after 3; `discard` removes the entry and the change. While the first entry is stalled, a row that another user adds shows in the collection.
- The overlay: the hand-over inside the adapter's handler makes no event of the row; two entries on one row keep their order when the storage steps settle out of order; a failed transaction of the app on the same row leaves the overlay; a collection with an overlay and no other subscriber is not cleaned up.
- `answered(transaction)` resolves for an accepted entry when the stream reached its commit, and rejects with the code of a refusal.
- Limits: entry 10 001, the byte limit, a quota error of the storage, a failed read at `load` (the connection reports it and does not start with an empty queue).
- `signOut` deletes the store; a `connect` for another user deletes the first user's store and reports `queue_purged`; it does not delete a store whose lock is held.
- A restart: a connection is dropped with entries in each state (never sent, sent with no answer, answered with the removal not done), and a new one over the same storage ends with each write applied one time.
- The contract suite of `QueueStorage` runs against the memory store, the SQL adapter (Node's SQLite) and, through Playwright, the IndexedDB adapter in Chromium, Firefox and WebKit.

**Property test (vitest, the real server; the core proof)**

A model makes random steps: a write (insert, update, delete on a small set of ids, by two users, some against a rule that refuses), a cut of the socket, a release, a lost answer, a restart of the client at a random storage step (the storage with faults stops after the k-th operation), a restart of the server, a restart of the server with a new database id. At the end, when `whenIdle()` resolved for each client: (1) the server's rows equal the model's rows, where the model applies the accepted entries of each client in creation order; (2) each entry was accepted one time or refused one time, and each refused one is in `refused()`; (3) each client's collection equals a new client's collection, with no optimistic state left; (4) each store has no entry. After each step, when no storage step of a client runs: (5) no collection of that client holds a committed sync transaction back (the hold of fact 11a never lasts longer than a storage step).

**Server (Rust)**

- `ready` carries `time`; protocol 5 gets `unsupported_protocol`.
- A write that is sent again after a restart of the server with a new database id: one row, in both cases of section 12 (the commit kept, the commit not there).

**Browser (Playwright, `e2e/offline.spec.ts`)**

`e2e/proxy.ts` gets a mode that holds only new WebSocket connections, so that a reload still loads the page.

1. Alice goes offline, adds a note, edits one, deletes one. Her list shows it. The proxy lets the socket through. Bob's list equals hers. The socket log shows the three `write` frames in order, each one time.
2. A reload with a queue that is not empty: Alice goes offline, adds two notes, reloads. The notes are on the screen before any socket is open. After the release, Bob sees each one time.
3. A restart of the browser page: the same with the page closed and a new page in the same browser context.
4. A lost answer and a reload: the proxy freezes the replies, Alice adds a note, the page reloads, the proxy releases. The new page sends the same key. One row.
5. A refused replay: Alice edits a note offline; Bob deletes it. While Alice is offline her list still shows the note with her edit (fact 25); after the release, Alice's edit is gone and the app's list of refused writes shows `not_found`.
6. Two tabs: tab A adds notes offline and closes. Tab B shows them and sends them after the release. And the order over tabs (decision 33): tab A writes X=1 offline and goes into the back/forward cache (full Chromium with the cache on); tab B writes X=2; after the release the server's X is 2, and the socket log of B has A's key before its own.
7. Sign-out: the origin has no queue database after it.
8. A write that waits for its answer: the proxy holds the bytes that Alice's socket sends (her `write` frame does not reach the server; the frames of the server still reach her). Alice edits a note. Bob adds a note. Bob's note shows in Alice's list while her edit is on the screen and the count of unsent changes is 1. The proxy lets the bytes go: Bob sees her edit.
9. Each test runs with no console error.

**Native:** spike S4 is the proof on a device: the flow `queue` of `e2e-native/run.sh` (facts file S4.2). The client suite's second run with the globals of React Native covers the queue with the memory store and the SQL adapter.

## 15. What later parts need from it

| Part | What |
|---|---|
| 1c (auth) | The store's user is the user of the token. Sign-out calls `signOut()`. A revoked token stops the connection and keeps the queue until the user signs in again or signs out. 1c can give a key to encrypt the store. |
| 1e (backups) | A restore writes a new database id. The queue then follows section 12. |
| The write path | A sequence number up to which commits are on disk, in a frame. With it the queue can keep an answered entry until its commit is durable, which closes the last row of section 12. |
| A base-version check | An op that carries the `_version` that the edit was made on, and a refusal when the row is newer. The queue already keeps `original` for each mutation. |
| The local row cache | The same scope (server and user), the same sign-out and change-of-user rules, the same SQLite module on native. Its spike: fact 12 with the Ferrobase adapter. |
| 2d | RPC calls are not queued. Yjs has its own merge of offline updates; it can use `QueueStorage`'s scope and deletion rules. |
| 5c (bundles) | A new bundle with a new `QUEUE_FORMAT` or a new form of `ops` must read the entries of the old one, once Ferrobase is live. |
| Sub-project 3 (hooks) | A hook sees an offline write at replay time. `hook_rejected` is a refusal that reaches the user late. |

## 16. Known limits

- An offline update overwrites a newer value of the same field that another user wrote in the meantime. An offline delete removes a row that another user edited. The update holds only the changed fields, so other fields keep their newer values.
- A cold start with no network shows the queued changes and no synced rows.
- A tab does not show the unsent changes of another tab. A newer write of one tab waits while an older write of another living tab waits (offline, stalled, a slow background tab): decision 33. In a browser whose back/forward cache keeps a page's lock and does not drop the page for a new request (not seen in Chromium; Firefox and Safari not reached), the newer writes wait until the cache drops the page.
- **A row whose server row is gone, or whose id the server holds, still shows the queued change.** The server deletes a row with a queued update: the row shows with the queued value until the `not_found` answer. A queued insert of an id that the server holds hides the server's row until the `conflict` refusal. There is no limit while the device is offline or the entry is stalled (facts O15, O16; fact 25).
- An app that commits its transactions in another order than it made them sees, on a row that both change, the value of the transaction made last until the first answer (the answer of that transaction, which it committed first); from then on the row shows the value of the one committed last, which the server also keeps (fact O13).
- A browser can delete the store (storage pressure, Safari's 7 days, private browsing). The queued writes are then lost with no error.
- A write that the server answered `ok` and then lost in a stop that was not clean is lost.
- A change of user deletes the unsent writes of the user before.
- A refused write can be followed by a later write on the same row that the server accepts. The screen then shows the server's rows.
- A device that loses power can lose the last entries where the storage does not obey strict durability.
- While an entry waits for its answer, its row on the screen is the whole row as the user left it. A change that another user made to another field of that row is not on the screen until the entry is answered (fact O4).
- When the server refuses an entry and a later entry on the same row still waits, the row still shows the refused value until the later entry is answered (fact O2).
- While a collection has an entry that waits, the queue keeps the collection in memory, also when no screen reads it.
- The overlay uses internals of TanStack DB: the calls that OT uses, and `TransactionScope` and the order fields, which OT does not use. A new version of TanStack DB can change them. Then the facts tests fail, and the pin of the version stays until the queue is changed.
- With `queue`, `transaction.when('settled')` of a collection write does not tell that the server has the change: in `persistent` mode it means "stored on the device", in `memory` mode "in memory, lost at a reload". A refusal never comes through `when('settled')` or a `catch`. `answered(transaction)` tells the answer.
- The refused list keeps 100 writes; an older one is deleted, and `onRefusedDropped` tells it.
- Without `queue`, a write with no answer holds the data of the server for its collections for at most 60 s (as in 2a).
- **The order after a stop with two entries on the wire** (correction 28; the owner is informed). w1 and w2 of one owner are on the wire, and the process stops before the client stored any answer. After the restart the client sends w1, then w2. If the server had held w1 back and applied w2, it now applies w1 after w2. Three forms of it:
  - no answer came before the stop;
  - the transient answer of w1 came, and the process stopped before its mark (`heldFor`) was stored (follow-up item 2b);
  - the mark of w1 could not be stored, its overtaken refusal could not be stored either, and the process stopped (probe R5; the app got `queue_storage`). A test pins this limit: it asserts that the restart sends w1, then w2.

  Only a server-side order check closes it: each `write` names the key of the write before it (`after`), and the server refuses a write whose `after` key it holds as not applied (`out_of_order`). That is a change of the protocol, outside 2c.
- **A cleared mark that was not stored.** The socket closes while the mark of an entry is stored; its frame did not leave, so the queue clears the mark (`markSent(ns, null)`). If the clear fails, this process still knows that the entry never left and does not refuse it for its age. But if the process then stops, a restart reads the mark and counts the entry as sent: past the key retention it ends as `unknown_outcome`, although it was never sent (the same class as the limit above).
- The native queue was proved on the iOS simulator and the Android emulator, not on a real phone, and not with a stop of the whole device.
- React Native on Android sends the endpoint's own origin in the WebSocket upgrade. A server that Android apps reach by another host than localhost needs `--allow-origin` with that origin, or it refuses the upgrade (`403`). This is the origin rule of part 2a, found on the device in spike S4.

## 17. Decisions

`Ruling`: easy to reverse; the owner can veto. `Owner`: hard to reverse, a matter of security, a protocol or an API that apps depend on, or a product choice.

| # | Decision | Options | Choice | Why | Cost if wrong | Mark |
|---|---|---|---|---|---|---|
| 1 | Where the queue is | `@tanstack/offline-transactions` with glue; an own module of the client | An own module | Section 4: the library stores only its own transactions, and nothing in a tab that is not the leader | An own module of about the size of the library's executor to keep; the parent design changes one sentence | Owner, accepted 2026-12-10 |
| 2 | On or off by default | On; an option of `connect` | The option `queue` | It stores the user's rows on the device | Apps forget the option and stay with 60 s | Owner, accepted 2026-12-10 |
| 3 | Which writes are queued | Only a new write API; every `connection.write` | Every write | No screen changes, no write can be forgotten | None seen | Ruling |
| 4 | What is stored | The queue; the queue and the synced rows | The queue and the refused writes | The rows need TanStack's persistence layer under the adapter, which is not proved (fact 12) | A cold start with no network shows no list until the later part | Owner, accepted 2026-12-10 |
| 5 | Storage on web | IndexedDB; SQLite on OPFS; localStorage | IndexedDB, strict durability | Three small tables, every browser, transactions over tabs | A move to OPFS later is one adapter | Ruling |
| 6 | Storage on native | SQLite (`op-sqlite`); AsyncStorage; MMKV | SQLite through a small driver | Ordered rows, transactions, and the module that the row cache needs | Spike S4 fails: AsyncStorage adapter | Ruling |
| 7 | Store, then send | Store first; send and store at the same time | Store first | One invariant: a write on the wire is in the store | One strict storage write before each frame when online | Ruling |
| 8 | The key and the payload | A new key for the queue; the write key of 2a, stored with the JSON text of the ops | The write key and the text | The same key and the same hash on every send | None seen | Ruling |
| 9 | The order number | The wall clock; a counter of the storage | The storage's counter | No clock; an order over tabs at a cold start | Spike S2 fails: a counter record | Ruling |
| 10 | Tabs | One leader sends all; each tab sends its own and the entries of dead tabs | Each tab its own, in the order of decision 33 | No write waits for a newer write of another tab; no channel for results | A newer write waits for an older write of another living tab | Ruling |
| 11 | The age of an entry | The device's clock with a margin; `ready.time` (protocol 6) | `ready.time` | The server's clock trims the keys; a device clock can jump by days | One field and a protocol version | Owner, accepted 2026-12-10 |
| 12 | A sent entry past the retention | Send it (possibly twice); drop it as `unknown_outcome` | Drop it | 2a forbids the resend | A change that possibly was applied leaves the screen until the rows come | Ruling |
| 13 | An entry never sent | An age limit; no limit | No limit | It cannot be applied twice, and it is the user's work | A very old edit is applied late; one constant adds a limit | Ruling |
| 14 | A new database id | Drop the queue; hold it and ask the app; replay | Replay | The common cause is a stop that was not clean, with the same data; the server checks each op | Old inserts appear in a database that was replaced on purpose | Owner, accepted 2026-12-10 |
| 15 | A decided refusal | Drop it and reject; also keep it in a list | Drop, roll back, keep in `refused` | After a restart no code holds the promise | 100 small records in the store | Ruling |
| 16 | A transient refusal | Drop after N attempts; keep and retry | Keep, retry, report `stalled`, let the app `discard` | `storage` on the server must not delete the user's work | One bad entry holds the queue until the app discards it | Ruling |
| 17 | Entries after a refused entry | Cancel those that depend on it; send all | Send all | The server decides each batch; the client cannot know the rules | A later write is accepted after the screen rolled back | Ruling |
| 18 | A change of user | Keep the other user's store; delete it | Delete it, and `signOut` deletes the own store | The next user must not read the rows of the user before | Unsent work of a user who did not sign out is lost | Owner, accepted 2026-12-10 |
| 19 | The limits | None; 10 000 entries and 64 MiB | The limits, `queue_full` | Memory and replay time stay bounded | An app with large offline imports meets the limit | Ruling |
| 20 | A change of the format | Read old formats; delete | Delete and report | Nothing is live | Must change before the first release | Ruling |
| 21 | No usable storage | Refuse writes; `memory` mode | `memory` mode, reported one time | The app still works; `status().mode` tells it | A user believes that the changes are stored | Ruling |
| 22 | `navigator.storage.persist()` | The client calls it; the app calls it | The app | Firefox asks the user; it needs a gesture | Apps do not call it; the store stays best-effort | Ruling |
| 23 | Plain text in the store | Plain; encrypted | Plain | No key exists before 1c | A person with the device reads unsent rows of a signed-in user | Owner, accepted 2026-12-10 |
| 24 | How a change of the queue stays on the screen | A transaction that persists until the answer; the change written as synced data; an overlay collection; a patch of TanStack DB; an overlay transaction that is never committed | The overlay transaction, for live and restored entries | A transaction that persists holds every frame of the server for its collections with no limit (fact 11a). The overlay holds nothing, shows an update of a row that the store does not hold, and is the form that OT uses. The other options fail or change every screen (facts file, "The options"). | It uses `collection._state`, which a new TanStack DB version can change; the facts tests show it | Ruling |
| 25 | When the entry is removed | At `ok`; when the stream reaches the number | At `ok` | The server has it; a crash before the removal gives the stored answer | None seen | Ruling |
| 26 | The store's name | A hash of the scope; the server URL and the user id as text | The text | No hash function is necessary on native | The user id is readable in the name | Ruling |
| 27 | The e2e proxy | Playwright's offline mode; a proxy mode for WebSocket only | The proxy mode | A reload must still load the page | The proxy reads the first bytes of a connection | Ruling |
| 28 | When the transaction of a collection write settles, with `queue` | At the answer of the server; at the answer or after a short limit; when the entry is stored on the device | When the entry is stored. A refusal of the server comes through `onRefused` and `refused()`. A direct `connection.write(ops)` keeps its promise. | Only this ends the hold of fact 11a after one storage step. A limit keeps the hold for its length and makes `settled` mean two things. | An app that reads the server's refusal from `when('settled')` or a `catch` does not get it; it must call `answered` or read `refused()`. In `memory` mode `settled` means "in memory". This is an API that apps depend on. | Owner, accepted 2026-12-09 |
| 29 | The path without `queue` | Give it the overlay too; leave it as 2a | As 2a: the transaction persists until the answer, at most 60 s | 2c changes nothing for an app that does not turn the queue on | Such an app keeps the hold of at most 60 s for each write with no answer (fact 11b) | Ruling |
| 30 | The server's answer for one write of a collection | Only `onRefused` and `refused()`; also `connection.queue.answered(transaction)`, which resolves or rejects for an unknown object | `answered` is part of 2c; it REJECTS with `not_queued` for an object that the queue does not know (another connection, a transaction that is not committed, a custom mutation function that returns `connection.write`) | A form that must show a refusal of the server needs the answer of its own write; a resolve for an unknown object tells the app "saved" for a write that this queue never had | One more function and one more code to keep; it holds one promise for each transaction that is alive; a handler that made no op must still register its transaction | Owner, accepted 2026-12-09 |
| 31 | The internals of TanStack DB that the overlay uses | Only the calls that OT uses; also `TransactionScope` and the order fields `createdAt` and `sequenceNumber` | Both sets | Without the scope a failed write of the app removes the change of a waiting entry (fact 11c); without the order fields two entries on one row can show in the wrong order (fact O6). Facts tests pin every internal. | A version of TanStack DB that changes them fails the facts tests; the version pin stays until the queue follows. No request to the TanStack project is made without the owner. | Ruling |
| 32 | The Node version for the client's tests | Node 22 with its `ExperimentalWarning`; a SQLite package for Node; Node 25 or later; Node 26 or later | Node 26 or later (`engines` of the client; the test set-up stops an older Node with one message), also in CI. It was Node 25 until the build found that Node 25's undici throws an uncaught `setTypeOfService EINVAL` on macOS when a test server restarts; undici 8 (Node 26) guards it | `node:sqlite` prints no warning there; a warning or a crash is removed at its source, not hidden | Every CI job that installs the client (`rust`, `client`, `react-native`, `e2e`) runs on Node 26; `build-numbers`, which does not install it, keeps Node 22, and `release` sets up no Node. A developer with an older Node runs the suite through `npx -y node@26`. The floor holds for an app on Node too (`engines`), because the crash of Node 25's undici is in the path of the client's socket on macOS, not only in the tests (a ruling of the final review) | Ruling |
| 33 | The order of the entries of two tabs | No order between owners; a tab sends an entry only when no older entry of another owner is in the store (a new lock request adopts the entries of a dead or cached owner) | The order by `n` over owners; the adopted entries below `n` are sent at once, the wait is only for living owners, and the adopted entries above `n` are merged by `n` (corrections 21 and 22) | Without it a tab in the back/forward cache sends an older update after a newer write of another tab, and the server keeps the older value with no refusal (facts S3.3b to S3.3e; the group review) | A newer write of one tab waits for an older write of another living tab (offline, stalled, slowed in the background); a store read before each send that has older entries of others | Ruling |
| 34 | The refused list over `MAX_REFUSED` | Delete the oldest with no word; delete it and tell the app | Delete it and call `onRefusedDropped` | The app can keep or show what the list no longer holds | One more listener | Ruling |
## 18. Questions for the owner

1. The queue as a module of the client, not through `@tanstack/offline-transactions` (decision 1)? Recommendation: yes; section 19 is the other way. Owner, accepted 2026-12-10.
2. The queue as an option of `connect`, off by default (decision 2)? Recommendation: yes. Owner, accepted 2026-12-10.
3. 2c stores the queue only, and the synced rows come in a later part (decision 4)? Recommendation: yes. Owner, accepted 2026-12-10.
4. `ready.time` and protocol version 6 (decision 11)? Recommendation: yes. Without it: the device's clock, and a sent entry ends at half of the retention. Owner, accepted 2026-12-10.
5. At a new database id the queue replays every entry (decision 14)? Recommendation: yes. Owner, accepted 2026-12-10.
6. A change of user deletes the store of the user before (decision 18)? Recommendation: yes. Owner, accepted 2026-12-10.
7. The store is plain text until 1c gives a key (decision 23)? Recommendation: yes. Owner, accepted 2026-12-10.
8. With `queue`, the transaction of a collection write settles when the entry is stored (in `memory` mode: in memory), and a refusal comes only through `onRefused`, `refused()` and `answered` (decision 28)? Recommendation: yes; it is the only proved design with no hold of the server's data. Owner, accepted 2026-12-09.
9. `answered(transaction)` is part of 2c, and it rejects with `not_queued` for an object that the queue does not know (decision 30)? Recommendation: yes. Owner, accepted 2026-12-09.

## 19. If the owner keeps the library

The design then changes as follows. Sections 7 to 12 keep their rules where the library allows them.

- The app writes through `connection.offline.transaction()` and `connection.offline.action()`, which wrap the executor. A plain `collection.insert()` keeps the 60 s of 2a.
- The executor gets: a storage adapter of Ferrobase (IndexedDB with strict durability and no swallowed errors; SQLite on native); an online detector that follows `ready`; `shouldRetry` by error code; a mutation function that checks the age (section 11) and calls `connection.write` with the library's `idempotencyKey` as the write key; `beforeRetry` that sets each entry's `createdAt` from a stored counter, so that the order survives a restart.
- Known limits that stay: a write of a tab that is not the leader is not stored; one entry is on the wire at a time; the refused list and `discard` need the library's outbox calls.
- A first task proves that OT 1.2.1 runs with DB rc.1.6 and the adapter (it was built against rc.1.5).

## 20. Corrections made with the plan (2026-12-07)

Each one was found when the plan was written. None changes a decision of section 17.

| # | Where | Correction | Reason |
|---|---|---|---|
| 1 | Section 8, the interface | `NewEntry`, `StoredEntry`, `StoredLimits` and `QueueNotice` are defined; `QueueStore` gets `mode`, `notices` and `durable()` | The interface used three types that it did not define, and gave the queue no way to learn the mode, the durability, or the counts of `queue_format` and `queue_purged` |
| 2 | Section 8, a failed read | A failed open or load is reported as `queue_storage`, and the connection then refuses each write | Section 14 requires that the connection reports it and does not start with an empty queue, but no code and no behaviour was given |
| 3 | Section 8, a change of user; facts 23 | The scope lock, and `indexedDB.databases()` | "Its lock is held" named the owner locks, which a purge cannot list without the owner ids; and the purge needs the list of stores, which was not a fact |
| 4 | Section 8, native | The index file and numbered scope files; two connections on one storage object | A URL is not a file name; and the contract suite needs the same owner rule for each adapter |
| 5 | Section 9, the table | The row for an entry that a later entry overtook | Section 7 says that the write order invariant of 2a holds unchanged. Without the row, a transient refusal of an entry while a later entry is on the wire lets the server apply the earlier one after the later one |
| 6 | Section 9 | The rule for a code that the table does not name | Part 3a changes the codes of a failed write; the queue must be correct with both sets |
| 7 | Section 10; fact 24 | A new owner reads the held locks | A new tab did not learn of a living tab that had no entry yet; the entries that such a tab made later were not adopted when it died |
| 8 | Sections 6, 8 and 13 | The codes `closed` and `discard_refused`; `memoryQueue()`; `whenIdle` | `close()` left the promises of unanswered writes with no result (`offline` is not given with a queue); `discard` of an entry on the wire had no result; section 14 used `memoryQueue()`, which section 6 did not name; the property test needs "no write waits" |
| 9 | Section 13 | Protocol 6 is shared with part 3a | Two unmerged branches took the same number |

### Corrections made after the spikes S1 and S2 (2026-12-07)

Decisions 24 and 28 to 32 are rulings: the owner can veto each one.

| # | Where | Correction | Reason |
|---|---|---|---|
| 10 | Section 5, fact 11; facts 11a to 11d | OT never commits its restoration transaction; a transaction that persists holds the sync of its collections; the scope rule of the rollback; the garbage collection | Spike S1 found the hold. The first form of the restore added a `commit()` that OT does not have. |
| 11 | Sections 6 and 13 | The transaction of a collection write settles when the entry is stored; `answered(transaction)`; which codes reject the transaction | Decisions 28 and 30 |
| 12 | Section 9 | "How a change stays on the screen": the overlay for live and restored entries, its scope, its order, its end, the subscription that the queue holds; the table and the rollback rules name the overlay | Decision 24 |
| 13 | Sections 14 and 16 | The new tests and the new limits | The overlay |
| 14 | Section 5, fact 22 | `node:sqlite` is proved; the tests of the SQL adapter run on Node 25 or later | Spike S2; decision 32 |

### Corrections made after the group review of the spikes S1 to S3 (2026-12-09)

| # | Where | Correction | Reason |
|---|---|---|---|
| 15 | Sections 7, 8, 10 and 16; decision 33 | The order by `n` over owners; `QueueStore.clearOlder` | The ruling of Task 3 ("a tab in the cache only delays its entries") was wrong: its older update is sent after a newer write of another tab, and the server keeps the older value |
| 16 | Sections 6, 13 and 16; decisions 28 and 30 | `answered` rejects with `not_queued` for an unknown object; what `when('settled')` means in each mode; a refusal never comes through `when('settled')` or a `catch`; decisions 28 and 30 are `Owner` rows | A silent resolve told "saved" for a write that the queue never had; the meaning of `settled` is an API that apps depend on |
| 17 | Sections 6, 8 and 16; decision 34 | `onRefusedDropped`; `settle` gives the deleted refused writes | The store deleted refused writes over 100 with no word |
| 18 | Section 5, facts 16 to 19, 23 to 26 | The results of the spikes | Facts 16, 17, 18, 23, 24 still said NOT PROVED, and the text of fact 16 contradicted spike S3 |
| 19 | Sections 14 and 16 | A row that the server deleted, or an id that it holds, still shows the queued change until the refusal; the browser test 5 checks the screen during the wait; test 6 checks the order over tabs | Facts O15, O16 |
| 20 | Section 16 | The order of the overlays is the order in which the app made its transactions, not the order of the commits | Fact O13 |

### Corrections made after the group review of PR group B (2026-12-10)

| # | Where | Correction | Reason |
|---|---|---|---|
| 21 | Sections 8 and 10; decision 33 | `clearOlder(n, adopted)`: the adopted entries below `n` go to the connection at once and are sent before the wait for a living owner; the wait is only for living owners | Three owners: B adopts `a1` of dead A and waits for `c2` of living C, while C waits for `a1`: a deadlock |
| 22 | Sections 8 and 10; decision 33 | `clearOlder` gives only the adopted entries below `n`; the others of that owner go to `onAdopted` and are merged by `n` | Dead A with `a1` and `a3`, B with `b2`: B sent 1, 3, 2, and the server kept the older `b2` of a row that `a3` and `b2` change |
| 23 | Section 10 | A lock request of `clearOlder` that is still queued is aborted when the entries leave the store or the wait ends | The request stayed queued with no end |
| 24 | Section 16 | The screen differs from the server's result until the FIRST answer (of the transaction made last), not until the last answer | Fact O13: at the answer of that transaction the row shows the value that the server keeps |

### Corrections made with Task 13 (2026-12-10, a ruling: the owner can veto)

| # | Where | Correction | Reason |
|---|---|---|---|
| 25 | Sections 9 and 13 | A queued write that gets `rate_limited` again and again waits 1 s, doubled for each answer in a row, at most 30 s, and shows `stalled` after 3 such answers in a row; another answer starts the count again | With the rule of 2a (again after 1 s, no count) a server that never takes the write leaves it waiting with no sign for the app, and sends it every second |

### Corrections made after the group review of Tasks 11 to 14 (2026-12-10, rulings: the owner can veto)

| # | Where | Correction | Reason |
|---|---|---|---|
| 26 | Sections 7 and 8 | The overtaken rule covers a later entry whose outcome is unknown (a socket close, a stop), not only one that is applied. The entry stores the mark `heldFor` (`QueueStore.markHeld`), so that a restart refuses it too | Held-back w1 and w2 on the wire, the socket closes: the next socket sent w1 before w2, and the server could have applied w2 on the old socket (probe P1) |
| 27 | Sections 7 and 11 | `sentUnder` is stored only when an entry goes on the wire, on every path: no add stores it, and a pass marks only the entries that it sends | An entry stored behind a held-back write, or waiting for the order check of a living owner, and never sent, ended as `unknown_outcome` after the retention (probe P5; follow-up item 3) |
| 28 | Section 7 | Two entries on the wire and a stop with no stored answer: the order is not known after the restart. A known limit (the owner is informed); a server-side order check (`after`, `out_of_order`) would close it. A mark that cannot be stored ends w1 as overtaken at once; if that refusal cannot be stored either, a stop leaves the same limit | Follow-up item 2b; Group 4 item 3 |
| 29 | Sections 9 and 11 | `sentUnder` is stored when a frame leaves the send queue for the socket (not when it enters it); with a queue, no `sub`, key subscription or `agg` goes before the load of the store | An entry whose frame waited for a token, then a close and a `ready` past the retention, ended as `unknown_outcome` although never sent (probe R1); a snapshot showed a row before its restored overlay (probe R6). Group 4 items 1 and 2 |

### Corrections made during the build, after Task 14 (2026-12-10; rulings: the owner can veto)

| # | Where | Correction | Reason |
|---|---|---|---|
| 30 | Sections 8 and 10 | A second SQL storage object on one location is refused; `destroy` closes every other open store of the scope (all three storages); `signOut()` after `close()` deletes the store; one lock request for each other owner, renewed at `hidden` (100 ms, 500 ms, 2 s, then every 5 s) and replaced by a NEW one in `clearOlder` | The group reviews of Tasks 7 to 9 and 11 to 14: two SQL objects on one directory sent entries twice and lost data; a destroy broke other open pages; a sign-out after a close deleted nothing (a leak on a shared device); a store stalled when the owner's page went into the cache after the request |
| 31 | Section 8, the interface | `markSent(ns, sentUnder: number \| null)`: null clears `sentUnder` (the frames did not leave: the socket closed during the step); `QueueStorage.close?()` | A mark of frames that did not leave stayed in the store, and after a crash the entry, never sent, ended as `unknown_outcome` (Group 4 follow-up, N3; contract case 28). The SQL adapter keeps its index connection open and needs an end |
| 32 | Section 13 | `closed` also ends a subscription, an aggregate or a key subscription that waits for its first answer at `close()` or `signOut()`; its load ends with no rows and no error; a call or a key-set load after the close gets `offline`. A store or a storage that fails to close is reported as `queue_storage` | A rejected first load made TanStack DB log `[Live Query Error] ... connection is closed` for each mounted query (Task 17 follow-up); a key-set load after the close got `closed` (Review 18) |
| 33 | Section 5, fact 22; decision 32 | Node 26 or later for the client's tests (was 25) | Node 25's undici throws an uncaught `setTypeOfService EINVAL` on macOS when a test server restarts |
| 34 | Section 16 | The three forms of the order limit after a stop with two entries on the wire (no answer; the transient answer of w1 with no stored mark; a mark and a refusal that could not be stored, probe R5), and the limit of a cleared mark that was not stored | Each one is a case of correction 28 that the build found and pinned with a test |
| 35 | Section 5, fact 19; sections 8 and 14 | The queue on a device (spike S4, part 2); use the op-sqlite version that One bundles | Task 19; facts file S4.2 |

### Corrections made after the final review (2026-12-10; rulings: the owner can veto)

| # | Where | Correction | Reason |
|---|---|---|---|
| 36 | Section 7, the overtaken rule | The frames of a batch whose `sentUnder` was stored leave only when no earlier write is held back and no step of the overtaken rule runs; else their marks are cleared and they go out after the earlier write. An entry is on the wire only when its frame left | w1 on the wire, the step of w2's mark, w1 held back: w2 left while w1 waited; after a close the next socket sent w1 before w2 (lost update), and a crash left w1 with no mark (probes F1 to F3, F6) |
| 37 | Sections 8 and 9 | A close or a sign-out during the load makes no restored write and announces none; an adoption after the stop is dropped | The restored writes of the load had a `settled` that never settled, so their overlays stayed; after a sign-out the rows of the user who left stayed on the screen (probe F4) |
| 38 | Sections 6 and 8 | `Connection.signOut` is required. A failed delete rejects, and the next call tries the delete again; a call while the delete runs gets the same promise | A second call after a failed one resolved with the store still there (probe F5); an optional member let a wrapper drop it, and the example then signed out with no delete |
| 39 | Sections 6 and 13 | A write after `close()` or `signOut()` rejects with `offline` (also the transaction of a collection write); before, the text said that a write with `queue` never gets `offline` | The code gave `offline` there, as for every call after the close |
| 40 | Section 9, how a change stays on the screen | An adopted entry that goes out after a live write of this connection shows its overlay just above the app's transaction of that write (`RestoredWrite.after`); an adopted entry with no live write before it, and a loaded entry, stay below every transaction of the run | An adopted entry above `n` sorted below the live write that the server applies before it, so the screen showed the older value |
| 41 | Section 6 | `HandledTransaction`, `MutationLike` and `MutationCollection`, the types of the result of `writeMutations`, are exported | An app could not name the type of the mutation function |
| 42 | Sections 9 and 21 | `server_error` is a refusal for a queued write (it was transient); `server_busy` and `hook_timeout` stay transient (2026-12-24: `hook_timeout` is a refusal too; only `server_busy` stays transient) | 3a never sends `server_error` again: a hook that throws throws again. As a transient code it kept the write in the queue and held every later write behind it |
| 43 | Sections 6 and 13 | A failed delete of `signOut()` rejects with `queue_storage` and is reported as the other storage failures are | It rejected with the raw error of the storage and was not reported |

## 21. Changes made during the build

Each ruling of the plan that the build changed, or that the build added. `Ruling`: the owner can veto. Decisions 28 and 30 are `Owner` decisions, accepted 2026-12-09. Questions 1 to 7 of section 18 (decisions 1, 2, 4, 11, 14, 18 and 23) are `Owner` decisions, accepted 2026-12-10, with the recommended choice that the build made.

| Ruling | What the build does |
|---|---|
| With `queue`, the transaction of a collection write settles at "stored on the device" (decision 28) | Built; the owner accepted it 2026-12-09 |
| `connection.queue.answered(transaction)`, which rejects `not_queued` for an unknown object (decision 30) | Built; the owner accepted it 2026-12-09 |
| The overlay in its own `TransactionScope`, with the order fields (decisions 24, 31) | Built; facts tests pin the internals |
| The order over tabs (decision 33) replaced the ruling of Task 3 ("a cached tab only delays its entries") | Built, with corrections 21 to 23 and 30. An adopted entry is not `ordered`: it gets its own `clearOlder`, and each call waits only for smaller numbers, so the smallest unsent entry waits for nothing (no cycle) |
| `rate_limited` again and again backs off (1 s doubled, at most 30 s) and shows `stalled` after 3 in a row | Built (correction 25) |
| The overtaken rule covers a later entry whose outcome is unknown; `heldFor` is stored | Built (correction 26). A mark that cannot be stored ends w1 as overtaken at once; no write frame goes out while a mark or such a refusal is stored |
| `sentUnder` is stored only when a frame leaves for the socket | Built (corrections 27 and 29). The Task 11 ruling "mark all stored unmarked entries" was replaced |
| A failed clear of a mark | The write is not refused for its age in this process (it is known never to have left); a restart decides from the store (correction 34, Review 18) |
| The age rule | Runs at the start of each pass of the queue on a ready socket, not only at `ready`: an entry loaded or adopted after the `ready` is checked too |
| The limits of the store | Read from each `ready` (`maxFrameBytes`, `writeKeyRetentionSeconds`) and stored |
| No `sub` before the load of the store | Built (correction 29) |
| A close ends a waiting load with `closed`, no rows and no error; a load after it gets `offline` | Built (correction 32) |
| The stored format is not a parameter of the public factories | `indexedDbQueue()` and `sqlQueue(driver)` take no format; the tests use internal factories |
| `StoredEntry`, `NewEntry` and `RATE_RETRY_MAX_MS` are exported | They are the interface of an app's own storage |
| Node 26 for the client's tests (decision 32) | Built (correction 33) |
| The example app | Uses the queue: `indexedDbQueue()` on the web, `sqliteQueue(open)` on native; it shows the count of unsent changes, the mode and the refused list, and has a sign-out button |
| The native e2e fixture's Android binary | Permits cleartext only to `10.0.2.2` and `localhost`, for the local test server of the flow `queue`. For the fixture only: a product app uses `wss://` |

The known limit of correction 28 stays open: only a server-side order check closes it.

### The merges with the parts that are not merged

Checked with `git merge-tree --write-tree` on 2026-12-10, against `fts-1d` at `259723e` (part 1d, full-text search) and `js-runtime-3a` at `1de8e57` (part 3a, the JS runtime). `fts-1d` has the same base as this branch (`1989a3f`); `js-runtime-3a` has an older base (`1184216`), and 12 of its 22 conflicts with this branch are also its conflicts with `main` (the build crates, `.gitattributes`, `crates/ferrobase/Cargo.toml`): merge `main` into 3a first.

**Protocol 6 in all three parts.** Each part takes version 6 for its additions, and no release speaks 6. The merged `PROTOCOL_VERSION` doc comment in `crates/ferrobase-sync/src/protocol.rs` keeps three lists in version 6: 1d (the `search` member of `sub`, the key `_snippets` of a row, `snapshot.ignored`, the code `invalid_search`, the limit name `search` of `too_many_rows`); 2c (`ready.time`); 3a (`field` and `reason` of the error of a write; the codes `rejected`, `server_error`, `server_busy`; the hooks' refusal code is gone). `MIN_PROTOCOL_VERSION` stays 6, and its comment names what version 5 lacks in all three parts. `client/src/protocol.ts` takes the same union (`PROTOCOL_VERSION = 6`, `ReadyMessage.time`, the search fields, `ErrorBody.field` and `reason`). The protocol tests (`crates/ferrobase-sync/tests/protocol.rs`, `client/tests/protocol.test.ts`) keep the cases of all three.

**The merge with 1d: 14 files in conflict.** Done on 2026-12-10: 1d merged into `main` first (`442afa2`), and `main` was merged into this branch (`e89bfbf`) as below. The merge also removed a second `messageOf` that both parts added to `example/app/index.tsx`; the 1d text of the search's `closed` case is in the README ("A search collection ... `closed`") and in `client/tests/search.test.ts` (two tests). `MIN_PROTOCOL_VERSION` keeps 6; the comments list the additions of 3a too, marked "not merged yet".

| File | What the merge keeps |
|---|---|
| `crates/ferrobase-sync/src/protocol.rs`, `client/src/protocol.ts` | The union above |
| `crates/ferrobase-sync/tests/protocol.rs`, `envelope.rs`, `aggregates.rs`; `client/tests/protocol.test.ts` | The tests of both. Every schema text of 1d says `formatVersion: 5` (1d raises `FORMAT_VERSION` to 5); the lines that 2c changed keep 5 |
| `client/tests/fake-socket.ts` | 2c's `ready` helper (protocol 6 with `time`); 1d changed only the number to 6 |
| `client/src/index.ts` | The exports of both (search; the queue) |
| `client/vitest.config.ts` | The type tests of both in `typecheck.include` (`queue-types.test.ts`, `search-schema-types.test.ts`) |
| `example/app/index.tsx` | The search of 1d and the queue panel of 2c (the sign-out button, the refused list) |
| `README.md` | Both sections; the protocol paragraph names version 6 once, with the three lists |
| `crates/ferrobase-react-compiler/tests/fixture-babel-expected/107.expected.txt`, `differences.json`, `events.json` | Not merged by hand: after the merge run `node tools/regenerate-react-compiler-expected.mjs` (`--scan` when the list of files changed), then `cargo test -p ferrobase-react-compiler --test babel_reference` |

Two more changes that the merge does not show as conflicts:

- `crates/ferrobase-sync/tests/new_database_id.rs` (a file of 2c) has `"formatVersion": 4`. It merges with no conflict and fails at run time on 1d's server, which reads only 5. Change it to 5.
- 1d's `client/src/search.ts` must end its first load quietly on `closed` (correction 32): since 2c, `close()` and `signOut()` end a subscription that waits for its first answer with `closed`. Its `refused()` calls `fail(error)` for that code, so a mounted search query logs `[Live Query Error]`. As `collection.ts` and `aggregate.ts` do: when the first text is refused with `closed` before the collection is ready, the collection becomes ready with no rows and no error. Add a test for it in 1d's search tests.

**The merge with 3a: 22 files in conflict.** After `main` is in 3a, these stay:

| File | What the merge keeps |
|---|---|
| `crates/ferrobase-sync/src/protocol.rs`, `client/src/protocol.ts`, the two protocol tests, `client/tests/fake-socket.ts` | The union above |
| `crates/ferrobase-sync/src/server.rs` | 2c's `ready` (the time is read after the sequence number) with 3a's server code |
| `crates/ferrobase-data/src/database.rs` | 2c's `clock` field and `Database::now_ms` with 3a's changes |
| `crates/ferrobase-sync/tests/aggregates.rs`, `envelope.rs`, `protocol.rs` | 3a's `start(schema)` with no hooks; the cases of 2c. `start_with_clock(schema, clock, retention)` loses its hooks parameter, as 3a has it |
| `client/package.json` | 3a's exports `./filter` and `./server` with 2c's `./sqlite-queue` and `engines.node >=26` |
| `client/src/connection.ts` | See below |
| `README.md` | Both sections |

- `crates/ferrobase-sync/tests/new_database_id.rs` (a file of 2c) merges with no conflict and does not compile on 3a: it imports `Hooks`, `HooksFactory` and `NoHooks` and calls `start(SCHEMA, hooks)`, which 3a removed. Use `start(SCHEMA)` and drop the imports.
- `client/src/connection.ts`: both parts changed the wait of a refused write. 3a replaced `refusedForRate` with `refused` (a code of `RESENT_WRITE_CODES`, `server_busy` and, before 2026-12-24, `hook_timeout`, sent again at most `BUSY_RETRY_ATTEMPTS` times) and added `busyRetries` to subscriptions and aggregates. 2c replaced it with `heldBack`, `heldFor`, `transient`, `rateAnswers` and the overtaken rule. The merged code keeps 2c's fields and rules for a write with a queue entry, and 3a's rule for a write with none; a held-back write of either kind holds the later writes (`firstRefusedWrite`).
- **`server_error` (ruling of 2026-12-10, correction 42; the owner can veto).** For a queued write `server_error` is a refusal, as 3a never sends it again: a hook that throws throws again. The write goes to the refused list with its code, where the app keeps it and can send it again. `server_busy` and `hook_timeout` stay transient. 2c builds this now (`TRANSIENT_CODES`), so the merge has no decision left here.
- With 3a's codes, `rejected` (which replaces `hook_rejected`) is a refusal for the queue, as every code that section 9 does not name.
- **The field of a refusal (the merge of 3a, 2026-12-11).** 3a's error of a failed write has `field` and `reason`, so that a form shows the server's refusal at its field. With the queue a refusal of the server never comes through the transaction of the write, so the refused write keeps them: `RefusedWrite` has the optional `field` and `reason`, each storage keeps them (the SQL storage in two columns of `refused`, which the format 1 has from this merge on; no release had the format before), and the example shows the field error of the newest refused add under its title input.
