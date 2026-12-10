# Sync 2c: facts

Tasks 1 to 4 of `docs/plans/2026-12-07-sync-2c-offline.md` write this file. "DB" is `@tanstack/db` 1.0.0-rc.1.6; paths are in its `src/`. "OT" is `@tanstack/offline-transactions` 1.2.1; paths are in its `src/`.

## Spike S1: a stored change shows again with the real adapter (Task 1)

Test files, all in `client/tests/`:

| File | What | Needs the server |
|---|---|---|
| `overlay-kit.ts` | A DB collection whose sync the test drives by hand; the overlay of the facts tests: `showOverlay`, `dropOverlay`, `refuseOverlay`, `restoreProbe` (adapters over `showQueued`, `dropShown`, `refuseShown` of `client/src/restore.ts`, since Task 15), and `testOverlay` (the first probe, with no subscription: O5, O10, S1.9a) | — |
| `queue-facts.test.ts` | S1.1 to S1.13 (14 tests: S1.9 is two tests) | Yes |
| `hold-facts.test.ts` | H1 to H7: what a `persisting` transaction holds | No |
| `overlay-facts.test.ts` | O1 to O16: the overlay with DB alone | No |
| `overlay-options-facts.test.ts` | The options that 2c did not take (9 tests) | No |
| `overlay-adapter-facts.test.ts` | T1a, T1b (the hold without a queue), T2 to T4 (the overlay with the adapter) | Yes |

Run on Linux on 2026-12-07: 47 tests, 47 pass (Node 26, in the whole client suite of 52 files and 992 tests, and in the React Native run; the 46 tests without O12 also on Node 25). The 28 tests that need no server also pass against DB 1.0.0-rc.1.7, the newest published version (one run on 2026-12-07, with that version installed outside the repository). They read no name that its build mangles (see "Internals"). The group review (2026-12-09) added O13 to O16 (51 tests) and made O6 independent of the test order; `overlay-facts.test.ts` ran on the Mac (Node 24.11.1): 16 pass.

### The hold (S1.0) and the correction of spec fact 11

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S1.0 | **A transaction in the state `persisting` holds back every committed sync transaction of each collection that it changes, until it settles.** The hold starts at `commit()` (the mutation function runs in the same tick) and ends at `completed` or `failed`. It holds a snapshot, a change of another row, and a change of the same row. A transaction over two collections holds both; a collection that it does not change is free. A second `persisting` transaction keeps the hold. Only a sync transaction with a truncate goes through, with the sync transactions before it. A live query with a join shows the rows of the free collection and not the held rows. **A transaction that is `pending` (made, not committed) holds nothing: the sync applies under it.** | Proved | DB `collection/state.ts` 1126 to 1131 (`hasPersistingTransaction`), 1133 to 1171 (`commitNextPendingTransactionBatch`; 1168 to 1171: "A persisting transaction holds sync transactions until it settles. A truncate applies at once, with every committed transaction before it"); `transactions.ts` 751 (`setState('persisting')`), 762 (the mutation function), 653 to 672 (`rollback`), 685 to 699 (`touchCollection` drains the held transactions). Tests H1 to H7 (`hold-facts.test.ts`) | The queue keeps no transaction in the state `persisting` while an entry waits for its answer. It shows the change with an overlay: a transaction that is never committed (spec section 9; Tasks 11 and 15). |
| S1.0a | The Ferrobase adapter waits for the receipt of `commit()` of the sync API, which resolves only when the rows are visible. A subset load waits for it. So under a hold a live query stays `loading`. The collection's own `markReady` does not wait. | Proved | DB `collection/sync.ts` 407 to 413 and 415 to 418; `types.ts` 462 to 470; `client/src/collection.ts`, `store()`; T1a | As S1.0. |
| S1.0b | The authors of DB intend the hold, and they refused a flag that ends it. Their reasons: a row with a temporary key and its server row can both show; a part of a server transaction can show; a mutation function must not wait on rows that its own hold keeps back. | Proved (documents) | DB `query/live/ARCHITECTURE.md` 1016 to 1024 and 1777 to 1780; `sync-receipt.ts` 22 to 31; https://github.com/TanStack/db/issues/1625 ("the existing contract remains: sync that could create ambiguous overlap with unsettled optimistic mutations must stay queued"); https://github.com/TanStack/db/issues/1625#issuecomment-5628666211 ("not a blanket `immediate` flag or a per-row exception"); https://github.com/TanStack/db/issues/2184 (open, no fix: "a slow mutation (offline, slow server) delays every live query that opens during it") | No patch of DB. No change is expected from the library before its 1.0. |
| S1.0c | The newest published DB (1.0.0-rc.1.7, 2026-12-02) has the same code and the same behaviour. OT 1.2.1 is the newest OT. | Proved | The npm registry; rc.1.7 `collection/state.ts` 1147 and 1189 to 1192; the 27 tests of DB alone, run against rc.1.7 | A newer pin does not remove the hold. |
| S1.0d | **Spec fact 11 was wrong in one point: OT never commits its restoration transaction.** OT makes it with `autoCommit: false` and no `commit()` ("It will never commit"). It stays `pending`, so it shows the change and holds nothing. OT ends it with `rollback()` (failure), or with `completeWithoutCommit()` and `touchCollection()` (success). The first form of the probe of Task 1 added a `commit()` with a mutation function that waits; that made the hold for restored entries. | Proved | OT `executor/TransactionExecutor.ts` 431 to 470 (`restoreOptimisticState`); `OfflineExecutor.ts` 608 to 631 (`cleanupRestorationTransaction`) | The overlay (`client/src/restore.ts`; `testOverlay` in `client/tests/overlay-kit.ts`) has no `commit()`. Spec fact 11 is corrected. |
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

### The overlay with DB alone (O1 to O16)

In these tests the handler makes the overlay in the tick of the app's transaction, and resolves when the test says "stored". Test file: `client/tests/overlay-facts.test.ts`; each test name starts with its id.

| Id | What it proves | Result |
|---|---|---|
| O1 | An update: the row makes no event when the app's transaction completes (the hand-over). After it the sync is free: a row of another user shows at once. At the answer the server's row is applied under the overlay, then the overlay goes: the row never shows the old value. `$hasPendingWrites` is true until then. | Proved |
| O2 | A refused entry: `rollback({ isSecondaryRollback: true })` ends its overlay; a later overlay on the same row stays. Limit: the later overlay is a whole row, so it still shows the refused field until its own answer. | Proved |
| O3 | An insert shows and never leaves the screen at its answer. A delete hides the row; a refused delete shows it again. The app can change a row that only an overlay holds. A restored update of a row that the store does not hold shows `modified`, and a later snapshot is applied under it. | Proved |
| O4 | A change of the same row by another user while the entry waits is applied to the synced rows, and hidden by the overlay's whole-row snapshot until the answer. After the answer the row is the server's merged row. | Proved (a limit) |
| O5 | A transaction of the app that fails rolls back the `pending` transactions of its own scope that share a row with it. An overlay of the default scope is lost (`failed`, the row shows the server value). An overlay of its own `TransactionScope` stays. | Proved, both cases |
| O6 | Two entries on one row keep their order when the storage steps settle out of order, and at each answer, because the overlay takes `createdAt` and `sequenceNumber` of its app transaction. The row shows `one`, then `two`, and never `one` again. The test sets the clock (fake `Date`) before each write: with an equal `createdAt`, DB compares the sequence numbers of two scopes, and the result depended on the tests that ran before (group review). O6 alone does not fail when the overlay does not take the order fields (the overlays are made in the order of the writes); O13 does. | Proved |
| O7 | A live query with a join, and one with `orderBy` and `limit`, show the overlay rows, and a row of another user in its place, while the entries wait. A new live query's `preload()` resolves while the entries wait. | Proved |
| O8 | One transaction over two collections is one overlay; both collections are free; a refusal removes both rows. | Proved |
| O9 | A row of a live query has `$hasPendingWrites` true while its overlay lives, and false after. | Proved |
| O10 | A collection with an overlay and no subscriber is cleaned up at its `gcTime`, and the overlay is lost (the overlay stays `pending`, and shows nothing after the collection starts again). | Proved |
| O11 | One more subscription keeps the collection and the overlay; after the overlay ended and the subscription left, the collection is cleaned up. | Proved |
| O12 | The transaction that a collection handler gets, and that a mutation function of `createTransaction` gets, is the object that the write call returned (`collection.insert(...)`, `createTransaction(...)`). So the queue can keep the answer of the server for that object (`answered(transaction)`). | Proved |
| O13 | **The overlays sort by the creation of the app's transactions; the queue sends in the order of the commits.** Transaction `first` is made (time 1000), then `second` (2000), both on one row; the app commits `second` (3000), then `first` (4000). The queue stores and sends `second`, then `first`, so the server's last value is `first`. The overlays take the places 1000 and 2000 (`of`), so the row shows `second`, as DB shows two `persisting` transactions. At the answer of `second` the row shows `first`: the screen showed another value than the server's result until the last answer. Overlays placed at the time that they are made (3000, 4000) would show `first`. This test fails when the overlay does not take the order fields (group review, mutation M6). | Proved (a limit). Only an app that commits its transactions in another order than it made them meets it. |
| O14 | A restored or adopted entry (place `order`: `createdAt` 0) that gets its overlay after a live write on the same row (its collection registered late, or another tab's entry was adopted) sorts below the live write: the row shows the live write. After the restored entry's answer the live write still shows. This test fails when the place `order` does not set `createdAt` to 0 (the overlay is then above). | Proved |
| O15 | **The server deletes a row that has a queued update** (another user deleted it): the delete is applied to the synced rows (`collection.base` has no row), and the row still shows with the queued value and `$hasPendingWrites` true. Nothing ends it but the answer of the entry (`not_found`); then the row leaves the screen. While the device is offline, or the entry is stalled, there is no limit. | Proved (a limit; spec section 16) |
| O16 | **A queued insert whose id the server holds** (another device made the row): the server's row is applied to the synced rows and hidden; the row shows the queued insert until the `conflict` refusal, then the server's row. | Proved (a limit; spec section 16) |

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
| The order fields `Transaction.createdAt` and `Transaction.sequenceNumber` (public, written by the overlay) | No | O13 (the place `of`), O14 (the place `order`); O6 (independent of the test order since the group review) |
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

## Spike S3: Web Locks and BroadcastChannel between pages (Task 3)

Test file: `e2e/storage/locks.spec.ts` (config `e2e/playwright.storage.config.ts`; the page functions are in `client/tests/browser/storage-facts-entry.ts`). Run on Linux on 2026-12-07 with Playwright 1.65.1: 30 tests in 3 projects, 24 pass, 6 skipped (the 3 tests "with the back/forward cache of Chromium on" run in Chromium only). The group review added 4 more tests of Chromium with its cache on (S3.3d, S3.3e): 42 tests in 3 projects; the Chromium project ran on the Mac on 2026-12-09 (14 pass). The pages of a test are tabs of one browser context (one origin, one storage partition). Each wait is a `page.evaluate` of a promise that resolves at a lock grant or a message: no timer, no poll.

The engines are Playwright's builds on Linux: Chromium 159 (the headless shell; the cache tests use the full Chromium of the same build in its new headless mode), Firefox 159.0, WebKit 27.2 (WPE MiniBrowser). **Playwright's WebKit is not Safari, and its Firefox is a patched build.** A row is a strong sign for the desktop browser of the same engine (the lock manager and the channel are engine code), not a proof. No row is proved for Safari on macOS or iOS, or for Chrome on Android.

| Id | Fact | Chromium | Firefox | WebKit | Evidence | Consequence |
|---|---|---|---|---|---|---|
| S3.1 (fact 16) | A lock of a page that closes (`page.close()`) goes to the queued request of another page. Before the close, an `ifAvailable` request of the other page is refused and its queued request has not resolved. | Proved | Proved | Proved | `a lock of a page that closed goes to the page that waits` | none |
| S3.2 (fact 16) | A lock of a page whose content process ends goes to the queued request of another page; the other page lives on. | Proved: `chrome://crash` (the renderer process ends; `crash` event) | Proved: `about:crashcontent` (the content process ends; `crash` event) | Proved: SIGKILL of the page's `WPEWebProcess` (`crash` event). Linux only: the test finds the process in `/proc` by a mark of 400 MiB of memory, and first proves that the mark makes the process unique | `a lock of a page that crashed goes to the page that waits` | none |
| S3.3 (fact 16) | A lock of a page that navigates away (`goto('/other')`) goes to the queued request of another page. At `goBack()` the page is a new document (`pageshow` with `persisted` false), its code holds no lock, and its `ifAvailable` request is refused (the other page holds the lock). | Proved, with the cache off (Playwright's default, and the headless shell turns it off in its embedder) | Proved; the cache is not reached (see below) | Proved; the cache is not reached (see below) | `a lock of a page that navigated away goes to the page that waits` (the record includes a control page with no lock: no engine restored it from the cache) | See "The back/forward cache" |
| S3.3b | **With the back/forward cache of Chromium on:** a page that holds a lock goes into the cache and keeps its lock. A request that another page queued before the page left is not granted while the page is in the cache. At `goBack()` the page is the same document (`pageshow` with `persisted` true) and still holds the lock. When it closes, the queued request is granted. | Proved | Not reached | Not reached | `with the back/forward cache of Chromium on › a page in the cache keeps its lock: ...` (positive control: a page with no lock is restored) | See below |
| S3.3c | **With the back/forward cache of Chromium on:** a new request of another page for the lock of a page in the cache (an `ifAvailable` request, or a queued request) gets the lock at once, and the cache drops that page (reason `WebLocksContention` in the DevTools event `Page.backForwardCacheNotUsed`). At `goBack()` the page is a new document with no lock. | Proved (both kinds of request) | Not reached | Not reached | `... › a new ifAvailable request ...`, `... › a new queued request ...` | See below |
| S3.4 (fact 16) | A page behind another page (`B.bringToFront()`) keeps its lock (an `ifAvailable` request of B is refused); its lock goes to B's queued request when it closes. In Chromium, a page that is frozen (`Page.setWebLifecycleState` `frozen`, as Chromium freezes a background page) also keeps its lock, and its close releases it. | Proved (also frozen) | Proved (not hidden) | Proved (not hidden) | `a lock of a page in the background stays, and is released when that page closes` | A living owner keeps its entries: correct. |
| S3.5 | Two pages hold one shared lock at the same time (the second shared request is granted while the first is held). An exclusive request with `ifAvailable` is refused while a shared lock is held. A queued exclusive request is not granted while one of the two pages still holds the shared lock, and is granted when both closed. | Proved | Proved | Proved | `a shared lock refuses an exclusive request with ifAvailable, and two pages can hold it` | none (decision 9 of the plan stands) |
| S3.6 (fact 24) | `navigator.locks.query()` in page B lists, in `held`, the locks that page A holds, by name (exactly the two names of the test). | Proved | Proved | Proved | `navigator.locks.query lists the locks that other pages hold, by name` | none |
| S3.7 (fact 18) | A message posted on a `BroadcastChannel` reaches the channel objects of the same name in every other page of the origin, and not the object that posted it. | Proved | Proved | Proved | `a BroadcastChannel message reaches every other page of the origin, and not its sender` (each page posts after it got the message before; so a message to its own sender would come before the next message, and the list of each page would show it) | none |

### What each engine does at `goBack()` (row S3.3)

In each engine as Playwright starts it, the page that held the lock comes back as a new document: `pageshow` with `persisted` false, no lock in its code, `ifAvailable` refused because B holds the lock. A control page with no lock is also not restored. So the case of Review Focus 2 ("a page comes back from the back/forward cache after another tab adopted its entries") does not occur in these runs.

- **Chromium.** Playwright starts Chromium with `--disable-back-forward-cache`. Without that switch, the headless shell still does not cache a page (reason `BackForwardCacheDisabledForDelegate`). The full Chromium in its new headless mode, without the switch, caches pages: rows S3.3b and S3.3c. In it, a page that comes back from the cache always still holds its lock (S3.3b), and a page whose lock another page took is dropped from the cache (S3.3c). So **in Chromium a restored page never finds its lock with another page**: the case of Review Focus 2 does not occur.
- **Firefox.** Not restored, also a control page with no lock. With the preferences `browser.sessionhistory.max_total_viewers` 8 and `fission.bfcacheInParent` true, `goBack()` did not end (Playwright saw no commit of the back navigation; one probe run, not kept in the suite). So the cache of Firefox cannot be reached with Playwright. **Not proved for Firefox.**
- **WebKit.** Not restored, also a control page with no lock. Playwright has no switch for the cache of WebKit. **Not proved for Safari or WebKit.**

### The back/forward cache: consequence for the design (S3.3b, S3.3c)

In Chromium with its cache on (the default of Chrome), an owner whose tab navigated away and is in the cache still holds its owner lock. The queued request that a living tab made before (at `load`, from `query()` or from a channel message) is not granted while that tab is in the cache. The entries of the cached tab then wait until one of these occurs:

1. The tab comes back: it is the same document, it holds its lock, and it sends its own entries. No other tab adopted them.
2. A page of the origin starts: its `load` asks for the owner lock with `ifAvailable`. Chromium drops the cached tab, and the new page gets the lock and adopts the entries at once (S3.3c).
3. The cache drops the tab for another reason (its time limit, memory). Then the lock is released and the queued request is granted. This was not tested: no test waits for the time limit of the cache.

No write is applied twice and no entry is lost. ~~The limit is only a delay.~~ **Correction of the group review (2026-12-09): it is not only a delay; it loses a newer write.** Tab B is live; tab A goes into the cache with an unsent update X=1; B then writes X=2 and sends it at once; when A comes back (case 1) or is dropped and adopted (cases 2 and 3), its older X=1 is sent after B's X=2. The server keeps X=1, and B's newer edit is lost with no refusal. The order of the entries (`n`, the storage's counter, S2.1) says that X=1 is older, but nothing makes a tab wait for it.

**The rule that replaces it (a ruling of the controller; the owner can veto; spec section 10, decision 33):** before a tab sends an entry, every older entry (smaller `n`) of another owner must be sent or adopted. A tab that finds such entries of an owner whose lock it does not hold makes a NEW lock request for that owner. Chromium grants a new request at once when the owner's page is in the cache, and drops that page (S3.3c, and S3.3e with the resources of a queue page open). The tab then adopts the entries and sends them in `n` order before its own. When the owner lives (not in the cache), the request waits until it dies, and the tab's own entries wait until the owner sent its older entries (they leave the store). Fixed after the group review of PR group B (spec corrections 21 to 23): the adopted entries below `n` are sent at once, before the tab waits for a living owner (else two living tabs can wait for each other); the adopted entries at or above `n` wait for their turn by `n`; a lock request that is no longer needed is aborted.

### A page of the queue in the cache (S3.3d, S3.3e)

A page of the queue keeps a WebSocket, an IndexedDB connection and a BroadcastChannel open while it lives. Each can change whether a browser caches a page. Test: `with the back/forward cache of Chromium on › a page in the cache with an open <resource> and a lock` (three tests) and `… › a new request for the lock of a page in the cache that keeps all three resources open …`. Run on the Mac on 2026-12-09 with Playwright 1.65.1, the full Chromium 159 (revision 1255; Firefox and WebKit not reached, as for S3.3).

| Id | Fact | Chromium | Evidence | Consequence |
|---|---|---|---|---|
| S3.3d | A page that holds a lock and an open **WebSocket** goes into the cache. Chromium closes the WebSocket when the page enters the cache (the page gets its `close` event; `readyState` 3 at the return), and the page keeps its lock: a request that another page queued before does not get it. The same with an open **IndexedDB connection** (not closed) and with a **BroadcastChannel** with a listener (cached, lock kept). | Proved | The three tests; each record is `{ cached: true, reasons: [], bGranted: false, heldHere: [lock] }`, with `kept.closed` `['websocket']` for the WebSocket and `[]` for the other two | The case of the correction above occurs with the pages of the queue: their resources do not keep them out of the cache. A page that comes back must open its socket again (2a's reconnect does it at the `close` event). |
| S3.3e | A NEW queued request of another page for the lock of a cached page that keeps all three resources open is granted at once, and the cache drops that page (reason `WebLocksContention`); at `goBack()` it is a new document with no lock. | Proved | The test above (`… all three resources open …`) | The rule above works in Chromium. |

Deliberate wrong expectations (each failed, then restored): S3.3d WebSocket `cached: false` (Received `true`) and `closed: []` (Received `['websocket']`); IndexedDB `cached: false` (Received `true`); BroadcastChannel `bGranted: true` (Received `false`); S3.3e `sameDocument: true` (Received `false`).

Firefox and Safari were not reached. If an engine keeps the lock of a cached page with no drop on contention, the new request of the rule waits until the cache drops the page, and the entries of the tab that found the older entries wait with it (no write is lost: a delay). If an engine releases the lock when the page enters the cache and restores the page later, the page's code thinks that it holds the lock while another page adopted its entries: the case of Review Focus 2. The write key then prevents a second apply (Task 14: `an entry that two connections hold is sent with one key`); the order rule makes the restored page wait for its own older entries, which another tab now owns and sends.

Task 9, test `a page that comes back from the back/forward cache`: no engine restores a page whose lock went to another page (Chromium drops such a page; Firefox and WebKit were not reached). By its own condition, that test is not written.

### The background (S3.4)

`B.bringToFront()` does not hide A in any engine: each headless page has its own window, and `document.visibilityState` of A stays `visible` (the test pins it, so it fails when an engine starts to hide A). So no test reached a hidden tab, or the throttling of a hidden tab. Chromium's freeze (`Page.setWebLifecycleState`) was reached: a frozen page keeps its lock. **Not proved:** a hidden tab of a real browser, a tab that the browser discards (Chrome's tab discarding; it ends the page, so S3.1 and S3.2 suggest that the lock is released), and the suspension of background tabs in Safari. What the design does: a living owner keeps its lock and its entries, and only its own entries wait (spec section 10: no leader). A tab that the browser discards is a closed page.

### Test tooling notes (for Task 9 and Task 18)

- A `goBack()` to a page that the cache restores has no `load` event, so `page.goBack()` with the default `waitUntil: 'load'` does not end. The tests use `waitUntil: 'commit'`, then wait for the `pageshow` console message of the entry (`pageshow <persisted> <document id>`), told apart from the message of the page before by the document id.
- A helper that is an `async` function must not return the promise of a queued request itself: the `await` of the helper then waits for the grant. `waitBehind` returns it in an object.
- A test that crashes a page waits for the page's `crash` event. In Chromium `chrome://crash`, in Firefox `about:crashcontent`; in WebKit the test ends the page's web process (Linux only).

## Spike S4, part 1: `op-sqlite` in the native fixture (Task 4)

Files: `e2e-native/fixture/app/sqlite.tsx` (the page), `e2e-native/maestro/sqlite.yaml` and `sqlite-again.yaml` (the flows), the flow `sqlite` of `e2e-native/run.sh` (the steps `sqlite` and `sqlite-again`).

### The version: the one that One bundles

**One 2.24.0 already has `@op-engineering/op-sqlite` 18.2.5** (an exact dependency of One, and an entry of `bundledNativePackages` in One's `react-native-config.cjs`). So each native app of One autolinks op-sqlite 18.2.5, also an app that does not import it. The fingerprint of the fixture had the line `native @op-engineering/op-sqlite 18.2.5 <hash>` before this task (`ferrobase fingerprint --json`). The plan's range `^15.2.5` (spec fact 12: the range of TanStack's React Native persistence package) gave a second copy, 15.2.14, at the root of `node_modules`: the app would import the JavaScript of 15.2.14, and the binary would have the native code of 18.2.5 (One's entry wins in the linking). So the fixture depends on `@op-engineering/op-sqlite` `18.2.5` (exact, the version of One). Then `node_modules` has one copy.

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S4.v | The fingerprint does not change when the app adds the dependency on op-sqlite 18.2.5: iOS `02a9401111a4cc9d666a` and Android `125e60240ebabdb19c40` at the commit before (7c37b4f) and after. The native code is already in the binary. A binary that `build-binaries.sh` made before this task can run the page. | Proved | `ferrobase fingerprint --app e2e-native/fixture --platform <p>` on a copy of the fixture at 7c37b4f and on the fixture of this task (release binary of the same source) | No new binary is needed for this dependency. An app of Ferrobase on One must use the op-sqlite version of its One, else the JavaScript and the native code of op-sqlite differ. Task 8 and the README (Task 20) say so. |

### S4.0: the call form (from the type file of op-sqlite 18.2.5)

Source: `node_modules/@op-engineering/op-sqlite/lib/typescript/src/` (`package.json` `types`: `./lib/typescript/src/index.d.ts`, which exports `./functions` and the types of `./types`). The JavaScript is `src/functions.ts`. Task 8 writes `sqliteQueue(open)` from this row.

| Name | Exact type | Notes from the source |
|---|---|---|
| `open` | `(params: OpenOptions) => DB`, with `interface OpenOptions { name: string; location?: string; encryptionKey?: string; failOnCreate?: boolean; readOnly?: boolean }` | Synchronous. Opens or makes the file `name` in the default directory of the platform (`location` is a directory prefix; `':memory:'` gives a memory database). The first import of the package installs the JSI module and throws when the native module is not there ("Base module not found"). |
| `Scalar` | `string \| number \| boolean \| null \| ArrayBuffer \| ArrayBufferView` | The type of a bound parameter and of a column value. |
| `DB.execute` | `(query: string, params?: Scalar[]) => Promise<QueryResult>` | Parameters bind to `?`. It does not wait for a transaction of `db.transaction` that runs (only transactions wait for each other): a statement outside the transaction can run inside it. |
| `QueryResult` | `{ insertId?: number; rowsAffected: number; res?: any[]; rows: Array<Record<string, Scalar>>; rawRows?: Scalar[][]; columnNames?: string[]; metadata?: ColumnMetadata[] }` | `rows` is always set (the wrapper builds it from `rawRows`). `insertId` is optional in the type: the adapter checks it. A `PRAGMA journal_mode = WAL` gives `rows[0].journal_mode`. |
| `DB.transaction` | `(fn: (tx: Transaction) => Promise<void>) => Promise<void>`, with `type Transaction = { execute: (query: string, params?: Scalar[]) => Promise<QueryResult>; commit: () => QueryResult; rollback: () => QueryResult }` | `BEGIN TRANSACTION`, then `fn`, then `COMMIT` when `fn` resolves and did not call `commit` or `rollback`; `ROLLBACK` and a reject with the error of `fn` when `fn` throws. The transactions of one `DB` run one after the other (a queue in JavaScript). `commit` and `rollback` are synchronous in 18 (in 15, `commit` gave a promise). |
| `DB.close` | `() => void` | Also `closeAsync: () => Promise<void>` (it calls `close`). |
| `DB.delete` | `() => void` | Closes and deletes the file of this `DB`. In 15 it had a parameter `location?: string`; in 18 it has none. To delete the file of another scope, the adapter opens it and calls `delete()`. |

### S4.1: rows stay over a stop of the app (device)

The page opens `ferrobase-probe.sqlite`, sets `journal_mode = WAL` and `synchronous = FULL`, makes the table `entries (n INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL)`, and logs `sqlite rows=<count> last=<n> journal=<mode>`. A tap inserts a row and deletes the rows before it in one `db.transaction`, and logs `sqlite added n=<insertId>`. The step `sqlite` starts with no app data (`clearState`) and taps two times; the step `sqlite-again` stops the app's process (`stopApp`), starts it with its data, and taps one time.

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S4.1 (fact 19, part 1) | op-sqlite 18.2.5 opens a file in the release binary of the fixture (React Native 0.88, the bundle of `ferrobase build-native`), takes WAL, keeps the rows of a committed transaction over a stop of the app's process, and AUTOINCREMENT does not give a number again (`rows=1 last=2`, then `n=3`). | **Proved on iOS and on Android** (2026-12-09) | iOS: simulator iPhone 17 Pro Max, iOS 26.5, `ios: 26 checks ok, 0 failed`. Android: emulator Medium_Phone, `android: 26 checks ok, 0 failed`. In each: the step `sqlite` logged `sqlite rows=0 last=0 journal=wal` and `sqlite added n=2`; the step `sqlite-again` (after `stopApp`) logged `sqlite rows=1 last=2 journal=wal` and `sqlite added n=3`. Binaries of `build-binaries.sh` at 5c8f336 (fingerprints iOS `02a9401111a4cc9d666a`, Android `125e60240ebabdb19c40`) | op-sqlite stays the documented binding. Task 8 writes `sqliteQueue(open)` from row S4.0. |

Deliberate wrong expectation (failed, then restored): the step `sqlite-again` with `rows=0 last=0` and `added n=1` (the result if the file did not survive the stop): `android: 24 checks ok, 2 failed`. The whole runner on Android with the new steps: `android: 225 checks ok, 0 failed` (26 steps, 224 checks).

Not proved here: a stop of the whole device (power), and the flush of `synchronous = FULL` to the medium (no test can see it); the queue itself on a device (Task 19).

The command (macOS; for Android put `ANDROID_HOME=<Android SDK>` in front of both scripts and use `android`):

```bash
cd /Users/nas/code/ferrobase-2c && (cd e2e-native/fixture && pnpm install --frozen-lockfile) && e2e-native/build-binaries.sh ios && JAVA_HOME=<JDK 17> e2e-native/run.sh ios sqlite
```

The fact is proved when the last line is `ios: 26 checks ok, 0 failed` and `e2e-native/out/run-ios/result.txt` shows the steps `sqlite` and `sqlite-again` with each check ok (8 checks before the device, 7 for each step, 3 of the whole log, 1 that steps ran).

## Spike S4, part 2: the queue on a device (Task 19)

Files: `e2e-native/fixture/app/queue.tsx` (the page), `e2e-native/maestro/queue-write.yaml` and `queue-read.yaml` (the flows), the flow `queue` of `e2e-native/run.sh` (the steps `queue-write` and `queue-read`, and the runner's server between them).

The page makes `connect({ url, userId: '0616C696365000000000000000', queue })` with `queue` = `sqliteQueue(open)` of `@ferrobase/client/sqlite-queue` on op-sqlite 18.2.5, wrapped only to count the `add` calls of the SQLite store that resolved (`stored:<n>`, the log line `queue stored=<n>`). `url` is `FERROBASE_PUBLIC_E2E_SERVER`, which the runner gives to `build-native` as it gives the nonce: `ws://127.0.0.1:<port>/ws` on iOS, `ws://10.0.2.2:<port>/ws` on Android. The port is the runner's relay (`e2e-native/lib/relay.py`): it binds port 0 at the start of the run and holds the port to the end, so no other process can take it; it closes each connection at once until the server is ready, and then relays to the server's own port. The rows come from a plain `connection.subscribe` of `notes/notes` (no TanStack DB collection). The status shows and logs only after the queue loaded its store (`refused()` resolved): before that the status is the empty start state, which a flow must not read as the state after the answers.

- `queue-write`: no server. `launchApp` with `clearState`, two taps of `queue-add`, `entries:2 mode:persistent` and `stored:2` on the screen, the mark, then `stopApp`. Checks: `queue entries=2 mode=persistent socket=(connecting|closed)`, `queue stored=2`, no `queue rows=`, no `queue error`.
- The runner starts `target/release/ferrobase serve --app example --data <new temporary directory> --port 0 --insecure-dev-auth --allow-origin http://<host as the device reaches it>:<relay port> --dev-user 0616C696365000000000000000`, waits for its `ready` line on stdout, and points the relay at the port of that line (one runner check). `--allow-origin`: React Native on Android sends the endpoint's own origin in the upgrade (`WebSocketModule.kt`, `getDefaultOrigin`), and the server lets in only localhost origins and the named ones; without it the upgrade got `403 Forbidden`.
- `queue-read`: `launchApp` with the app's data, `entries:0 mode:persistent` and `rows:2` on the screen, the mark. Checks: the first line after the load `queue entries=2 mode=persistent socket=(connecting|open)` (the two writes came from the store), `queue entries=0 mode=persistent socket=open`, `queue rows=2`, `queue titles=native 1,native 2`, no `queue error`. The runner stops the server after the step and in its exit trap.

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S4.2 (fact 19, part 2) | The offline queue stores two writes with `sqliteQueue(open)` in the release binary of the fixture with no server; after a stop of the app and a start with a server, the queue loads the two entries from SQLite, sends them, and the server applies each one time (`rows=2`, titles `native 1,native 2`, `entries=0`). | **Proved on iOS and on Android** (2026-12-10). | Android, emulator Medium_Phone, with the APK of the fixture's network security config (below; fingerprint `6ab6b87db12218f45f67`): `run.sh android queue`: `android: 32 checks ok, 0 failed`; the log of `queue-read`: `entries=2 ... socket=connecting`, `rows=0`, `entries=1 socket=open`, `rows=1`, `rows=2`, `titles=native 1,native 2`, `entries=0 mode=persistent socket=open`. Before the config (the first APK): iOS: simulator iPhone 17 Pro Max, iOS 26.5, `run.sh ios queue`: `ios: 32 checks ok, 0 failed`; the whole runner `ios: 245 checks ok, 0 failed` (28 steps, 244 checks). Binaries of `build-binaries.sh` at 5c8f336 (fingerprints unchanged: iOS `02a9401111a4cc9d666a`, Android `125e60240ebabdb19c40`; the new dependencies have no native code). Red first: the flow and the checks with no page: `ios: 22 checks ok, 10 failed` (`queue-add` not found). Android, emulator Medium_Phone: `queue-write` all ok (`queue entries=2 mode=persistent socket=closed`, `queue stored=2`); `queue-read` logged `queue entries=2 mode=persistent socket=connecting` and then `queue socket closed 1006 CLEARTEXT communication to 10.0.2.2 not permitted by network security policy` at each attempt: `android: 27 checks ok, 5 failed`. Then, with the config and before `--allow-origin`: `queue socket closed 1006 Expected HTTP 101 response but was '403 Forbidden'`. | The example uses `sqliteQueue(open)` on native (`example/lib/queue-storage.native.ts`; `queue-storage.web.ts` keeps `indexedDbQueue()`). A server that Android apps reach by another host than localhost needs `--allow-origin` with the endpoint's origin (README, "Limits and flags"). |

**Android: cleartext.** The first APK of the fixture had `android:usesCleartextTraffic=false` (`aapt2 dump xmltree`): React Native's Gradle plugin sets the placeholder to `false` for the release build type (`AgpConfiguratorUtils.kt`), and One's prebuild has no option for it. OkHttp refused `ws://` to any host. Ruling of the controller (2026-12-10; the owner can veto): the fixture gets a network security config, `e2e-native/fixture/e2e-network/network_security_config.xml`, that permits cleartext only to `10.0.2.2` and `localhost`. `package.json` lists it in `ferrobase.nativeFiles.android` (a fingerprint input: Android `125e60240ebabdb19c40` became `6ab6b87db12218f45f67`; iOS stays `02a9401111a4cc9d666a`), and `build-binaries.sh` copies it into the generated project after the prebuild, names it in the manifest (`lib/android-network-config.py set`), and checks the APK's manifest (`check`; it failed on the first APK). **For the fixture only:** a product app uses `wss://` and must not copy the file (the file's comment, the header of `build-binaries.sh`, the README).

Not proved here: a stop of the whole device; a write that the server refuses on a device; iOS's `Origin` header (127.0.0.1 is let in either way).

The command (macOS; for Android put `ANDROID_HOME=<Android SDK>` in front of both scripts and use `android`; the flow serves `example/`, so `example/node_modules` must be installed):

```bash
cd /Users/nas/code/ferrobase-2c && (cd e2e-native/fixture && pnpm install --frozen-lockfile) && e2e-native/build-binaries.sh ios && JAVA_HOME=<JDK 17> e2e-native/run.sh ios queue
```

The fact is proved when the last line is `ios: 32 checks ok, 0 failed` and `e2e-native/out/run-ios/result.txt` shows the steps `queue-write` and `queue-read` with each check ok (8 checks before the device, 9 for `queue-write`, 1 for the server, 10 for `queue-read`, 3 of the whole log, 1 that steps ran).
