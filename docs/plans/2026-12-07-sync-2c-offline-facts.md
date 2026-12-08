# Sync 2c: facts

Tasks 1 to 4 of `docs/plans/2026-12-07-sync-2c-offline.md` write this file. "DB" is `@tanstack/db` 1.0.0-rc.1.6; paths are in its `src/`. "OT" is `@tanstack/offline-transactions` 1.2.1; paths are in its `src/`.

## Spike S1: a stored change shows again with the real adapter (Task 1)

Test files, all in `client/tests/`:

| File | What | Needs the server |
|---|---|---|
| `restore-probe.ts` | The overlay: `showOverlay`, `dropOverlay`, `refuseOverlay`, `restoreProbe` | — |
| `overlay-kit.ts` | A DB collection whose sync the test drives by hand | — |
| `queue-facts.test.ts` | S1.1 to S1.13 (14 tests: S1.9 is two tests) | Yes |
| `hold-facts.test.ts` | H1 to H7: what a `persisting` transaction holds | No |
| `overlay-facts.test.ts` | O1 to O12: the overlay with DB alone | No |
| `overlay-options-facts.test.ts` | The options that 2c did not take (9 tests) | No |
| `overlay-adapter-facts.test.ts` | T1a, T1b (the hold without a queue), T2 to T4 (the overlay with the adapter) | Yes |

Run on Linux on 2026-12-07: 47 tests, 47 pass (Node 26, in the whole client suite of 52 files and 992 tests, and in the React Native run; the 46 tests without O12 also on Node 25). The 28 tests that need no server also pass against DB 1.0.0-rc.1.7, the newest published version (one run on 2026-12-07, with that version installed outside the repository). They read no name that its build mangles (see "Internals").

### The hold (S1.0) and the correction of spec fact 11

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S1.0 | **A transaction in the state `persisting` holds back every committed sync transaction of each collection that it changes, until it settles.** The hold starts at `commit()` (the mutation function runs in the same tick) and ends at `completed` or `failed`. It holds a snapshot, a change of another row, and a change of the same row. A transaction over two collections holds both; a collection that it does not change is free. A second `persisting` transaction keeps the hold. Only a sync transaction with a truncate goes through, with the sync transactions before it. A live query with a join shows the rows of the free collection and not the held rows. **A transaction that is `pending` (made, not committed) holds nothing: the sync applies under it.** | Proved | DB `collection/state.ts` 1126 to 1131 (`hasPersistingTransaction`), 1133 to 1171 (`commitNextPendingTransactionBatch`; 1168 to 1171: "A persisting transaction holds sync transactions until it settles. A truncate applies at once, with every committed transaction before it"); `transactions.ts` 751 (`setState('persisting')`), 762 (the mutation function), 653 to 672 (`rollback`), 685 to 699 (`touchCollection` drains the held transactions). Tests H1 to H7 (`hold-facts.test.ts`) | The queue keeps no transaction in the state `persisting` while an entry waits for its answer. It shows the change with an overlay: a transaction that is never committed (spec section 9; Tasks 11 and 15). |
| S1.0a | The Ferrobase adapter waits for the receipt of `commit()` of the sync API, which resolves only when the rows are visible. A subset load waits for it. So under a hold a live query stays `loading`. The collection's own `markReady` does not wait. | Proved | DB `collection/sync.ts` 407 to 413 and 415 to 418; `types.ts` 462 to 470; `client/src/collection.ts`, `store()`; T1a | As S1.0. |
| S1.0b | The authors of DB intend the hold, and they refused a flag that ends it. Their reasons: a row with a temporary key and its server row can both show; a part of a server transaction can show; a mutation function must not wait on rows that its own hold keeps back. | Proved (documents) | DB `query/live/ARCHITECTURE.md` 1016 to 1024 and 1777 to 1780; `sync-receipt.ts` 22 to 31; https://github.com/TanStack/db/issues/1625 ("the existing contract remains: sync that could create ambiguous overlap with unsettled optimistic mutations must stay queued"); https://github.com/TanStack/db/issues/1625#issuecomment-5628666211 ("not a blanket `immediate` flag or a per-row exception"); https://github.com/TanStack/db/issues/2184 (open, no fix: "a slow mutation (offline, slow server) delays every live query that opens during it") | No patch of DB. No change is expected from the library before its 1.0. |
| S1.0c | The newest published DB (1.0.0-rc.1.7, 2026-12-02) has the same code and the same behaviour. OT 1.2.1 is the newest OT. | Proved | The npm registry; rc.1.7 `collection/state.ts` 1147 and 1189 to 1192; the 27 tests of DB alone, run against rc.1.7 | A newer pin does not remove the hold. |
| S1.0d | **Spec fact 11 was wrong in one point: OT never commits its restoration transaction.** OT makes it with `autoCommit: false` and no `commit()` ("It will never commit"). It stays `pending`, so it shows the change and holds nothing. OT ends it with `rollback()` (failure), or with `completeWithoutCommit()` and `touchCollection()` (success). The first form of `restore-probe.ts` added a `commit()` with a mutation function that waits; that made the hold for restored entries. | Proved | OT `executor/TransactionExecutor.ts` 431 to 470 (`restoreOptimisticState`); `OfflineExecutor.ts` 608 to 631 (`cleanupRestorationTransaction`) | `restore-probe.ts` has no `commit()`. Spec fact 11 is corrected. |
| S1.0e | A transaction that OT makes in the running session persists for the whole offline time and for the serial replay: its mutation function waits until the executor completes it. So OT has the hold for live writes. At a reconnect OT also sets `collection.deferDataRefresh` to the promise of the whole replay. | Proved (source) | OT `api/OfflineTransaction.ts` 44 to 80; `OfflineExecutor.ts` 259 to 283; https://github.com/TanStack/db/issues/2441 and https://github.com/TanStack/db/issues/1602 (both open) | One more reason not to use OT (spec section 4). |
| S1.0f | **Without a queue (2a, as the product is today) the same hold exists, for at most `MAX_WRITE_WAIT_MS` (60 s) for each write.** An online write with no answer holds the changes of other users of its collection. The hold ends at the answer, or at the wait limit with a reject (`unknown_outcome`); then the change leaves the screen. | Proved | `client/src/connection.ts` (`MAX_WRITE_WAIT_MS`; the wait limit of a write); T1a, T1b (`overlay-adapter-facts.test.ts`) | Not changed in 2c (spec decision 29). |

### The facts of the restore (S1.1 to S1.13)

`restoreProbe` makes an overlay and ends it as its `settled` promise does.

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S1.1 | A restored insert shows before the first frame. The snapshot is not held: a row of another user shows while the overlay is `pending`. The row stays; after the answer it is the server's row. | Proved | `S1.1 a restored insert shows before the first frame and stays after the snapshot` | none |
| S1.2 | A restored update of a row that the store does not hold shows the new value (from `modified`) before any frame. After the snapshot the server's row is in the synced rows (`collection.base`), and the row still shows the new value. After the answer the row has the new value and the server's `_version`. | Proved | `S1.2 a restored update of a row that the store does not hold shows the new value` | none |
| S1.3 | A restored delete of a row that the store does not hold hides the row after the snapshot (the server's row is in the synced rows). After the answer the row is in no list and no optimistic state is left. | Proved | `S1.3 a restored delete of a row that the store does not hold hides the row after the snapshot` | none |
| S1.4 | A reject removes the restored changes: the insert goes, the update shows the server's title, the deleted row shows again. | Proved | `S1.4 a reject removes the restored changes` | none |
| S1.5 | A resolve after the stream reached the commit (the `connection.write` promise of the same ops) leaves no optimistic state: the row has the server's `_version` and no pending write. | Proved | `S1.5 a resolve after the stream reached the commit leaves no optimistic state` | none |
| S1.6 | A row that a key set holds (the author row of the example's join through `fetchRelations('author')`) stays in `authorsCollection` after a restored update of it ends: by resolve (new name), by reject (old name), also after a later change of the server. | Proved | `S1.6 a row that a key set holds is kept after a restored update of it settles, by resolve and by reject` | none |
| S1.7 | An overlay stays when a later transaction of the app on the same row fails: the query shows the restored title again, and the overlay stays `pending`. The reason is the overlay's own `TransactionScope` (O5), not its state. | Proved | `S1.7 a restored transaction stays when a later transaction on the same row fails` | The queue makes its overlays in a scope of its own (Task 15). |
| S1.8 | The app can change a row that only a restored insert holds: `collection.update` does not throw and the query shows the change. With the insert's write before the change's write (as the queue sends them), both are applied. | Proved | `S1.8 the app can change a row that only a restored insert holds` | none |
| S1.9 | A collection with no `gcTime` in its config is cleaned up 5 minutes after its last subscriber left (`DEFAULT_GC_TIME_MS`), and the guard of the garbage collection counts only `persisting` transactions. So: (a) a collection with an overlay and no subscriber is cleaned up after 6 minutes of fake time, and a query that mounts later does not show the overlay's row; (b) with one more subscription on the collection, the collection stays `ready`, and a query that mounts later shows the row. The first form of this test advanced 60 s, less than the 5 minutes, so it could not fail. | Proved (two tests; each fails when the other's result occurs) | `S1.9a a collection with an overlay and no subscriber is cleaned up, and the overlay is lost`; `S1.9b a subscription that the queue holds keeps the collection and the overlay until a query mounts`; DB `collection/lifecycle.ts` 41 and 577 to 586 | While an entry of a collection waits, the queue holds one subscription of that collection: `collection.subscribeChanges` with a listener that does nothing (Task 15). |
| S1.10 | The global key of a real mutation is `KEY::` + `JSON.stringify([collection.id, 'string', id])`, the form of the probe. A mutation made through a view of `fetchRelations` has the id of the base collection, not the view's id. | Proved | `S1.10 the global key of a real mutation has the form of the probe` | none |
| S1.11 | A mutation handler gets `original` (the row before, with `_version`), `modified` (the row after) and `changes` (only the changed field) for an update; for an insert `original` is `{}`. | Proved | `S1.11 a mutation handler gets original, modified and changes` | none |
| S1.12 | A config key `utils: { ferrobase: ... }` is readable in a handler as `mutation.collection.utils.ferrobase`. | Proved | `S1.12 a config key utils.ferrobase is readable as mutation.collection.utils.ferrobase` | none (the `WeakMap` fallback is not needed) |
| S1.13 | `createTransaction` with a mutation function over two collections calls it one time, with the mutations of both in the order of the calls. | Proved | `S1.13 createTransaction with a mutation function over two collections calls it one time with the mutations of both, in the order of the calls` | none |

### The overlay with DB alone (O1 to O12)

In these tests the handler makes the overlay in the tick of the app's transaction, and resolves when the test says "stored". Test file: `client/tests/overlay-facts.test.ts`; each test name starts with its id.

| Id | What it proves | Result |
|---|---|---|
| O1 | An update: the row makes no event when the app's transaction completes (the hand-over). After it the sync is free: a row of another user shows at once. At the answer the server's row is applied under the overlay, then the overlay goes: the row never shows the old value. `$hasPendingWrites` is true until then. | Proved |
| O2 | A refused entry: `rollback({ isSecondaryRollback: true })` ends its overlay; a later overlay on the same row stays. Limit: the later overlay is a whole row, so it still shows the refused field until its own answer. | Proved |
| O3 | An insert shows and never leaves the screen at its answer. A delete hides the row; a refused delete shows it again. The app can change a row that only an overlay holds. A restored update of a row that the store does not hold shows `modified`, and a later snapshot is applied under it. | Proved |
| O4 | A change of the same row by another user while the entry waits is applied to the synced rows, and hidden by the overlay's whole-row snapshot until the answer. After the answer the row is the server's merged row. | Proved (a limit) |
| O5 | A transaction of the app that fails rolls back the `pending` transactions of its own scope that share a row with it. An overlay of the default scope is lost (`failed`, the row shows the server value). An overlay of its own `TransactionScope` stays. | Proved, both cases |
| O6 | Two entries on one row keep their order when the storage steps settle out of order, and at each answer, because the overlay takes `createdAt` and `sequenceNumber` of its app transaction. The row shows `one`, then `two`, and never `one` again. | Proved |
| O7 | A live query with a join, and one with `orderBy` and `limit`, show the overlay rows, and a row of another user in its place, while the entries wait. A new live query's `preload()` resolves while the entries wait. | Proved |
| O8 | One transaction over two collections is one overlay; both collections are free; a refusal removes both rows. | Proved |
| O9 | A row of a live query has `$hasPendingWrites` true while its overlay lives, and false after. | Proved |
| O10 | A collection with an overlay and no subscriber is cleaned up at its `gcTime`, and the overlay is lost (the overlay stays `pending`, and shows nothing after the collection starts again). | Proved |
| O11 | One more subscription keeps the collection and the overlay; after the overlay ended and the subscription left, the collection is cleaned up. | Proved |
| O12 | The transaction that a collection handler gets, and that a mutation function of `createTransaction` gets, is the object that the write call returned (`collection.insert(...)`, `createTransaction(...)`). So the queue can keep the answer of the server for that object (`answered(transaction)`). | Proved |

### The hold without a queue, and the overlay with the adapter (T1 to T4)

Test file: `client/tests/overlay-adapter-facts.test.ts`, the real server. A write that waits for its answer: the gate holds the client's `write` frame on the uplink.

| Id | What it proves | Result |
|---|---|---|
| T1a | Without a queue: alice's update has no answer; a `change` frame of bob's new note reaches alice's client and is a committed sync transaction that the collection holds back; the note is not in the synced rows and not in the query. After the answer it shows. | Proved (S1.0f) |
| T1b | Without a queue: the same hold ends at the wait limit of the write, with the reject `unknown_outcome`; bob's note then shows and alice's change leaves the screen. | Proved (S1.0f) |
| T2 | Overlays of an update, an insert and a delete show before any frame. The snapshot is not held (bob's row shows, the subset load ends, no committed sync transaction waits). While the three writes wait for their answers: a new note of bob shows, and a change of the updated row by another session is applied to the synced rows under the overlay. After the answers: each row is the server's row, no optimistic state is left, and the updated row showed only the queued title from the first frame to the end. | Proved |
| T3 | A refused entry (`rule_denied`): its overlay is `failed`, a later overlay on the row stays `pending`; when that one ends too, the server's title shows. | Proved |
| T4 | A row that a key set holds is kept after an overlay of it ends, by `ok` and by a refusal, also after a later change of the server. | Proved |

Not proved in Task 1: the hand-over inside the adapter's own handler (the handler has no queue before Task 11). O1 proves it for DB alone. It is the first step of Task 15, with a STOP rule.

### The options

Test file: `client/tests/overlay-options-facts.test.ts`. Each test name starts with the verdict.

| Option | Verdict | Why |
|---|---|---|
| The transaction completes at "stored" and nothing else keeps the change | Fails | The row shows the old server value from the hand-over until the answer. |
| The adapter writes the change as synced data (`begin`, `write`, `commit`) | Fails without a second store of the server rows | The hand-over works. But the server's row is lost: a change of the row by another user shows the server's old value, a refusal has no row to go back to, and the row says "saved". |
| An overlay collection (a live query that merges queue rows over the synced rows) | Works, with a condition that 2c does not accept | Every screen must read the overlay collection and write the base collection. |
| Keep `persisting` for a short wait, then hand over to the overlay | Works; not taken | It needs the overlay and a timer, it keeps the hold for the length of the wait, and `settled` then means "the server answered, or the limit passed". |
| Keep `persisting` only while offline, release at the reconnect | Fails alone; works only with the overlay | A release that only settles the transaction shows the old value until the replay is answered. With the overlay it adds a mode and nothing else. |
| A patch of DB so that a `persisting` transaction holds nothing | Works in a probe; not taken | The authors refused it (S1.0b); a patch must follow each version of a release candidate. |
| Accept the hold, with a limit after which the write rejects | Fails for the user | Until the limit the collection gets no data. At the limit the change leaves the screen while the entry is still in the queue, and it comes back when the server applies it. |

### Internals of TanStack DB that the overlay uses

A facts test fails when a new version of DB changes one of them.

| Internal | OT 1.2.1 uses it | Pinned by |
|---|---|---|
| `createTransaction({ autoCommit: false, mutationFn })`, `Transaction.applyMutations` | Yes | Every test that makes an overlay |
| `collection._state.trackTransaction`, `collection._state.recomputeOptimisticState(true)` | Yes | Every test that makes an overlay |
| `Transaction.completeWithoutCommit`, `Transaction.touchCollection` | Yes | O1, T2, S1.5 |
| `Transaction.rollback({ isSecondaryRollback: true })` | Yes | O2, T3, S1.4 |
| `new TransactionScope()`, `scope.createTransaction` | No | O5, S1.7 |
| The order fields `Transaction.createdAt` and `Transaction.sequenceNumber` (public, written by the overlay) | No | O6 |
| `collection._state.pendingSyncedTransactions` (read only by tests: "a committed sync transaction waits") | No | H1, T1a, T2 |
| The form of `globalKey` | No (OT stores the key) | S1.10 |

The build of DB 1.0.0-rc.1.7 mangles other names of `collection._state` (`optimisticUpserts`, `optimisticDeletes`). No facts test reads them: a test reads the synced rows through `collection.base` (public) and the optimistic state through the row's `$hasPendingWrites`.

## Spike S2: IndexedDB in three browsers, and SQLite in Node (Task 2)

Test files: `e2e/storage/facts.spec.ts` (config `e2e/playwright.storage.config.ts`; the page code is `client/tests/browser/storage-facts-entry.ts`, bundled and served by `e2e/storage/serve.ts`) and `client/tests/node-sqlite-facts.test.ts`. Run on Linux on 2026-12-07 with Playwright 1.65.1: 21 tests, 19 pass, 2 skipped (S2.4 runs in Chromium only).

The engines are Playwright's builds on Linux: Chromium 159.0.8154.6 (headless shell), Firefox 159.0, WebKit 27.2. **Playwright's WebKit is not Safari**: the WebKit rows are a strong sign for Safari (the same IndexedDB code), not a proof. No row is proved for Safari on macOS or iOS, for Chrome on Android, or for a real browser profile with storage pressure. Each test has a new browser context (an empty origin); the test "the browser starts again" uses a profile on disk.

| Id | Fact | Chromium | Firefox | WebKit | Evidence | Consequence |
|---|---|---|---|---|---|---|
| S2.1 (fact 17) | `autoIncrement` keys grow over two pages (two open connections) of one origin: calls A, B, A, B, B, A give keys that rise strictly in the order of the calls. | Proved | Proved | Proved | `auto-increment keys grow over two pages of one origin` | The order number is the key of `entries` (no counter record). |
| S2.2 (fact 17) | A key is never given again: add 3, remove key 3, close both pages, a new page adds: its key is 4. Also after the browser stops and starts again with the same profile on disk. | Proved | Proved | Proved | `a key is never given again after its record is removed and the database is opened again`; `... and the browser starts again` | As S2.1. |
| S2.3 (facts 13, 14) | A transaction opened with `durability: 'strict'` completes, its record is read in a new page, and the transaction reports `durability` `'strict'` (each engine knows the option). | Proved | Proved | Proved | `a strict transaction completes` | Whether the engine writes to the medium before `complete` cannot be seen by a test (fact 14 stays "documentation" for the flush). |
| S2.4 (fact 13) | With a quota of 5 MiB (CDP `Storage.overrideQuotaForOrigin`), records of 1 MiB, each in its own transaction, are added until one transaction aborts with the error `QuotaExceededError` (an `abort` event of the transaction); the records before it stay (5 records). | Proved | Not tested (no quota control) | Not tested (no quota control) | `a full quota is an error event of the transaction, not a silent loss` | The adapter treats an `abort` of a write transaction as a failed `put`. |
| S2.5 (fact 23) | `indexedDB.databases()` lists each database of the origin by name (exactly the two that the test made). | Proved | Proved | Proved | `indexedDB.databases lists each database of the origin by name` | No index database (`ferrobase-queue-index`) is needed. |
| S2.6 (fact 15) | A page of `http://127.0.0.1:<port>` is a secure context with `navigator.locks`; `navigator.storage.persisted()` gives a boolean (`false` in each engine). | Proved | Proved | Proved | `a page of http://127.0.0.1 is a secure context with navigator.locks and navigator.storage.persisted` | Task 9 can serve its pages from `http://127.0.0.1`. |

### Fact 22: the built-in SQLite of Node

Test: `the built-in SQLite of Node opens a file, keeps AUTOINCREMENT numbers that never repeat, and takes WAL and synchronous FULL` (`client/tests/node-sqlite-facts.test.ts`). `journal_mode = WAL` gives `wal`, `synchronous` reads 2 (FULL), insert 3, delete `n = 3`, close, open, insert: `lastInsertRowid` is 4.

| Node | Where | `node:sqlite` with no flag | Warning | Test | SQLite |
|---|---|---|---|---|---|
| 25.9.0 | Linux (the heavy machine) | Loads | None | Pass | 3.51.3 |
| 22.23.5 | Linux, `npx -p node@22` (CI uses `node-version: 22`, the newest 22) | Loads | `ExperimentalWarning: SQLite is an experimental feature` at the first load | Pass | 3.54.1 |
| 24.11.1 | Mac (module loaded only; the client suite needs the release binary, which the Mac does not have) | Loads | The same `ExperimentalWarning` | Not run | 3.50.4 |

Fact 22 is true for Node 22 and Node 25: Task 8 uses `node:sqlite`, not `better-sqlite3`. Node 22 and 24 print the experimental warning one time for each process that loads the module; see the Task 2 report. Ruling: the client's tests run on Node 25 or later in CI, where the module prints no warning. Task 8 makes that change of CI; no warning is hidden.
