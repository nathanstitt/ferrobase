# Sync 2c: the offline write queue and local persistence: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A write that the app makes with no connection is stored on the device, stays on the screen, survives a reload and a restart, and is applied one time when the connection comes back. A write that the server refuses leaves the screen, and the app learns why. Web and native.

**Architecture:** The queue is a part of `@ferrobase/client`, under `connection.write`, where every write passes. A `QueueStorage` (IndexedDB on web, SQLite on native, memory for tests) holds one entry for each `write` frame: the write key of 2a, the JSON text of the ops, and the mutations that show the change again. The connection stores an entry before it sends it, sends the entries in creation order, and removes an entry at the server's answer. `ready` gets the server's clock (`time`), with which the client refuses to send an old entry whose key the server can have deleted. After a start, each stored change shows again as a TanStack DB transaction in the state `persisting`. Each browser tab stores and sends its own entries and adopts the entries of a tab that died (Web Locks).

**Tech stack:** Rust 1.100.1 (edition 2024), axum 0.8, tokio; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 (exact), vitest 5, Playwright (Chromium, Firefox, WebKit), esbuild (a test tool of `e2e/`), Node's `node:sqlite` (a test tool), `@op-engineering/op-sqlite` (the native fixture only); pnpm.

**Spec:** `docs/specs/2026-12-07-sync-2c-offline-design.md` (binding), with its section 20 "Corrections made with the plan". It builds on `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` (sections 8, 9, 10).

**Facts file:** `docs/plans/2026-12-07-sync-2c-offline-facts.md`. Tasks 1 to 4 write it. It does not exist before Task 1.

## Owner decisions that this plan assumes

The owner has not answered the `Owner` rows of spec section 17. The plan follows the spec's recommendations. If the owner decides otherwise:

| # | The plan assumes | If the owner decides otherwise | Tasks that change |
|---|---|---|---|
| 1 | The queue is a module of the client | The library `@tanstack/offline-transactions` with glue (spec section 19) | Tasks 7 to 16 and 18 are replaced by a new plan. Tasks 1 to 6 stay (Task 1 gets one more fact: the library 1.2.1 runs with DB rc.1.6). STOP after Task 6. |
| 2 | `queue` is an option of `connect`, off by default | On by default | Task 11 (`connect` makes `indexedDbQueue()` when `queue` is left out and `indexedDB` exists; `queue: false` turns it off); each client test that calls `connect` with no queue passes `queue: false`; Tasks 17, 18 and 20 (the example, the README) |
| 4 | 2c stores the queue and the refused writes, not the synced rows | The rows too | No task of this plan changes. A new spike (fact 12 with the Ferrobase adapter) and a new plan. Task 20 changes one README sentence. |
| 11 | `ready.time` and protocol 6 | The device's clock | Task 5 is dropped (Task 6 stays). Task 10: `isExpired` takes the device's clock and the limit is half of the retention; `QueueEntry.sentUnder` holds `Date.now()`. Task 12: the three age tests. Task 16: no change. |
| 14 | A new database id: the queue replays | The queue is dropped, or held for the app | Task 5 adds a `databaseId` to `ready` (the client cannot see the id today). Task 12 adds the drop or the hold. Task 6's two tests and Task 16's step "a new database id" assert the other result. |
| 18 | A change of user deletes the store of the user before | Keep it | Tasks 7, 8 and 9 (no purge at `open`, contract cases 14 to 16 go), Task 10 (no `queue_purged`), Task 14 (one test), Task 20 |
| 23 | The store is plain text | Encrypted | Blocked on part 1c (no key exists). Tasks 8 and 9 would get a codec for `ops` and `mutations`. |

## Global Constraints

- Work only in the worktree `/Users/nas/code/ferrobase-2c`, branch `offline-2c`. Use absolute paths in every command: the shell's working directory resets to another project. Never write in `/Users/nas/code/tinycld`, and ignore its `CLAUDE.md`. Never touch `/Users/nas/code/ferrobase` or another `/Users/nas/code/ferrobase-*` worktree.
- **Test first.** Write the test, run it, see it fail for the expected reason, then write the code. Record the failing output in the task report.
- **Root-cause fixes only.** A failing check is never fixed by a re-run, a skip, a longer time-out, a serial run, a retry or an `#[allow]`. Do not ask if a failure is older than the task: fix it, or STOP and report when the fix is out of scope.
- **Tests:** no assertion on an upper bound of elapsed time. No poll with a deadline (`waitFor` of `client/tests/helpers.ts` is such a poll: do not use it in a new test). No sleep. A wait is on an event: a frame (`FakeSocket.sentFrame`, `FrameGate.next`), a storage operation in the gate of `faulty` (`untilHeld`), `whenIdle()`, `onRefused`, a status change, a row in the page (Playwright's `expect(locator)`). Where time is the behaviour under test (the retry delays, the wait limit), the test uses vitest's fake timers and the injected `now`. A check that passes because a step did not run is a failed check: each test that asserts "not sent" or "no error" also asserts a positive event of the same run (a frame after it, a count of the operations that ran).
- No `unwrap()` and no `expect()` on a Rust production path (tests and `test_support` can use them). No `any` in TypeScript to pass a type check; no `// @ts-ignore`. One `as unknown as` cast is permitted only where a task names it.
- **No backward compatibility.** Nothing is live: no reader of an old format, no shim, no protocol version below the current one.
- pnpm or npm only, never Bun. No Docker. No simulator and no emulator, except where a task says so with the owner's permission (Tasks 4 and 19: the owner runs the device command, not an agent).
- **Web and native must both work.** No module of `client/src` reads `indexedDB`, `navigator`, `BroadcastChannel`, `window` or `document` at import time. Only `client/src/idb-queue.ts` uses them, inside functions. `client/src/queue-storage.ts`, `memory-queue.ts`, `sqlite-queue.ts`, `idb-queue.ts` and `client/tests/queue-contract.ts` import nothing from npm (the browser bundle of the storage tests reads them with no `node_modules`). `connection.ts` does not import `@tanstack/db`.
- **Heavy commands run on the Linux machine.** Once: `/Users/nas/code/vendor/bin/buri-setup /Users/nas/code/ferrobase-2c` (again after a change of a `pnpm-lock.yaml`). Then each command is `BURI <command>`, where `BURI` is `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-2c --` (Rust 1.100.1, Node 25, pnpm 12). Heavy: every Cargo build and suite, every Playwright run, and every vitest run (the client's global setup needs `target/release/ferrobase`, which is built only there: `BURI cargo build --release -p ferrobase`). Chromium, Firefox and WebKit: `BURI sh -c 'cd e2e && pnpm exec playwright install --with-deps chromium firefox webkit'` (sudo works there). The copy to the Linux machine deletes what is not in the worktree: run `pnpm add` on the Mac, in the worktree, never through `BURI`.
- On the Mac: `pnpm exec tsc --noEmit`, `pnpm add`, and a small single Rust test with `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo test -p <crate> --test <file> <name>`, with no `RUSTFLAGS`.
- Playwright on the Linux machine runs with `FERROBASE_E2E_PORT=4320`.
- **Every task ends with these green** (the task's own commands first, then): a task that touches `crates/`: `BURI cargo fmt --all --check`, `BURI env CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`, `BURI cargo test -p <each crate it touched>`. A task that touches `client/`: `pnpm exec tsc --noEmit` in `client/` (Mac), `BURI sh -c 'cd client && pnpm exec vitest run'`, `BURI sh -c 'cd client && pnpm run test:react-native'`. A task that touches `example/` or `e2e/`: `pnpm exec tsc --noEmit` in each (Mac), `BURI sh -c 'cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test'` and, when it touched `e2e/storage/` or a storage adapter, `BURI sh -c 'cd e2e && pnpm exec playwright test -c playwright.storage.config.ts'`. The last task of each PR group also runs `BURI cargo test --workspace`.
- Rust: library crates return `thiserror` enums; every public item has a doc comment; no `unsafe`. `tracing` records ids, names, counts, codes and sequence numbers, never row values or write keys.
- TypeScript: 4-space indent, single quotes, no semicolons. An error message names a code, a count or a limit, never a row value. A queue log line or error message never holds the `ops` text.
- Exact values (spec section 13): `PROTOCOL_VERSION` 6; `MAX_QUEUE_ENTRIES` 10 000; `MAX_QUEUE_BYTES` 67 108 864; `MAX_REFUSED` 100; `EXPIRY_MARGIN_MS` 3 600 000; `TRANSIENT_RETRY_DELAYS_MS` 1000, 2000, 5000, 10 000, 30 000, 60 000; `STALLED_AFTER` 3; `QUEUE_FORMAT` 1; `MAX_WRITE_WAIT_MS` 60 000 (only with no queue); the frame limit before the first `ready` is 1 048 576 bytes.
- Documents, comments and messages: ASD-STE100 Simplified Technical English. Commit messages and tracked text hold no mention of an AI tool and no attribution line. One or more commits for each task, conventional prefix, explicit paths. **No push by an agent.** An implementer dispatches no subagent.
- A task that finds an interface of an earlier task wrong STOPS and reports. It does not change the interface alone.

## Protocol 6 and the branch `js-runtime-3a`

The branch `js-runtime-3a` (not merged) also takes protocol 6 in its Task 14 (`ErrorBody` gets `field` and `reason`; the sync server runs server code). Rule of this plan: **the branch that merges first changes the number from 5 to 6. The second branch adds its fields to version 6 and does not change the number.** Nothing is live, so no client of "version 6 without the other part" exists outside a branch. In both orders the constants are `(6, 6)` at the end, and the tests of Task 5 are the same text.

Task 5, Step 1 merges `origin/main` into `offline-2c` and reads `PROTOCOL_VERSION` in `crates/ferrobase-sync/src/protocol.rs`:

- **It reads 5 (2c merges first).** Task 5 sets `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` to 6 in Rust and `PROTOCOL_VERSION` to 6 in the client, changes each literal `5` of the tests that its file list names, and adds `time`. The doc comment of `PROTOCOL_VERSION` gets: "Version 6 adds `ready.time` (part 2c). Part 3a adds the `field` and the `reason` of an error to version 6 and does not change the number: no release speaks 6 yet." The base check of `js-runtime-3a` (its plan 1, Task 1, Step 1: "`PROTOCOL_VERSION` is 5 ... If not, STOP") then stops that branch; its controller reads this comment, expects 6, and its Task 14 leaves the two constants as they are. The report of Task 5 says so for the owner.
- **It reads 6 (3a merged first).** Task 5 does not change the constants and changes no literal `5` (3a did). It adds `time`, and adds to the doc comment: "Version 6 also has `ready.time` (part 2c)." Its test `the_constants_are_version_6_with_a_minimum_of_6` then exists already and passes before the change; the task's failing tests are the three `time` tests.
- **It reads another number.** STOP and report.

Other meeting points with `js-runtime-3a`, each correct in both orders:

| Point | Before 3a | After 3a | What this plan does |
|---|---|---|---|
| The codes of a failed write | `hook_rejected` is a stored refusal; `storage` and `hook_timeout` are not stored | `rejected` replaces `hook_rejected`; `server_busy` and `server_error` are not stored | `answerKind` (Task 10): `rate_limited` is `rate`; the set `TRANSIENT_CODES` = `storage`, `hook_timeout`, `server_busy`, `server_error` is `transient`; **every other code is a refusal**. The tests name both `hook_rejected` and `rejected` as text in a fake frame; they need no server. |
| A write with no net change | A commit with a new number | `ok` with the current number, no commit, the key stored | The existing rule covers both: a write settles when `seq <= settledSeq` (Task 11 has one test for an `ok` whose number is the number of `ready`). |
| An update or a delete of a row that the user cannot read | `rule_denied` | `not_found` | Both are refusals. No test of this plan asserts which of the two codes a hidden row gives. `e2e/offline.spec.ts` test 5 uses a row that was deleted: `not_found` in both orders. |
| A stop that was not clean | The database id stays | The database id can change | Task 6 and Task 16 test a new database id with `ferrobase data new-id`, which exists on `main`. |
| `test_support::start` | `start(schema, hooks)` | `start(schema)` | Task 6, Step 1 reads the signature and uses the form that it finds (both forms are in the task). |
| A retry of `server_busy`, `hook_timeout`, `server_error` with no queue | A write with no queue rejects with the code at once | 3a's Task 14 sends such a write again with its key | Task 13, Step 1 reads `connection.ts`. The behaviour with no queue stays as that step finds it. Task 13 changes only writes that have a queue entry. |

## Decisions of this plan (rulings; the owner can veto)

1. **A code that is not transient is a refusal** (above).
2. **The overtaken rule holds for every held-back entry.** An entry that waits to be sent again (`rate_limited` or a transient code) while the server applies a later entry of the same connection is not sent again: it ends as a refusal with the code of its wait. Spec section 7 says that the invariant of 2a holds unchanged; without this rule the server would apply an earlier write after a later one (spec section 20, correction 5).
3. **`connection.close()` with a queue** rejects each write with no answer with the new client code `closed`. The entries stay in the store for the next `connect`. `offline` is not given with a queue (spec section 13).
4. **`discard` of an entry that is on the wire** rejects with the new client code `discard_refused`. `discard` and `dismiss` of an unknown key resolve.
5. **A failed open or load** is reported one time with `queue_storage`; the connection then refuses each write with `queue_storage` and sends none. The stored entries stay for the next start. Only a missing API (`indexedDB`, `navigator.locks`) gives `memory` mode.
6. **After `unsupported_protocol` or `unknown_user`** the stored entries and their promises stay (spec section 9). A new `write` rejects with that error, as it does today.
7. **`whenIdle()`** resolves when the store holds no entry and no write of the queue waits for its settlement (the spec's sentence, made exact: the property test needs "no optimistic state left").
8. **Restoration needs a registered collection** (`createFerrobaseCollection`). A stored change of a collection made with `createCollection(ferrobaseCollection(...))` is sent and not shown.
9. **The scope lock.** Each open store of the IndexedDB adapter also holds the shared Web Lock `ferrobase-queue:<server>:<user>`. The purge of another user's store asks for that lock in exclusive mode with `ifAvailable` and deletes inside it.
10. **Native file names.** The scope text is not a file name. The SQL adapter keeps one index file that gives each scope a number.
11. **Spike S4 has two parts.** Task 4 proves early that `op-sqlite` builds, runs and keeps rows over a stop of the app. Task 19 proves the queue itself on the device.

## Review Focus

Each item is a failure that hurts a user and that the tests of a task would not exercise by themselves. The test for each is in the task that owns the code.

1. **A crash between "stored" and "sent", between "sent" and "answered", and between "answered" and "removed".** The write must be applied one time, with the same key, and never with a new key. Tests: Task 11 ("crash points", every storage step); Task 16 (the property, a restart at a random storage step); Task 18 (browser tests 2, 3, 4).
2. **Two tabs offline together.** One closes or crashes: the other shows and sends its entries. Both start at the same time: one adopts. A page comes back from the back/forward cache after another tab adopted its entries: no write is applied twice. Tests: Task 3 (the facts), Task 9 (`idb-tabs.spec.ts`), Task 14 (two connections on one storage), Task 18 (browser test 6).
3. **The browser's storage fails.** A quota error on `add`, a failed `settle` after `ok`, a failed read at the start. No failure looks like an empty queue, and no failure sends a write that is not stored. Tests: Task 2 (a quota error is an event), Task 9 (a quota error in Chromium), Task 10 and Task 14.
4. **The server's state changed while the entry waited.** The row was deleted (`not_found`), the insert before was refused, the database id changed, the key is past the retention, a transient refusal came while later entries were on the wire. Tests: Task 6, Task 12 (the refusals, the age rule), Task 13 (the overtaken rule), Task 18 (browser test 5).
5. **The user changes with unsent writes.** User B never sees and never sends a write of user A. A sign-out with an entry on the wire deletes the store and the entry is not sent again. A second account in another tab keeps its store. Tests: Task 7 (contract cases 14 to 16), Task 9, Task 14, Task 18 (browser test 7).

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `docs/plans/2026-12-07-sync-2c-offline-facts.md`, `client/tests/queue-facts.test.ts`, `client/tests/restore-probe.ts` | — |
| 2 | `e2e/playwright.storage.config.ts`, `e2e/storage/serve.ts`, `e2e/storage/facts.spec.ts`, `client/tests/browser/storage-facts-entry.ts`, `client/tests/node-sqlite-facts.test.ts` | `e2e/package.json`, `e2e/pnpm-lock.yaml`, `e2e/playwright.config.ts`, `e2e/tsconfig.json`, `.github/workflows/ci.yml`, the facts file |
| 3 | `e2e/storage/locks.spec.ts` | `client/tests/browser/storage-facts-entry.ts`, the facts file |
| 4 | `e2e-native/fixture/app/sqlite.tsx`, `e2e-native/maestro/sqlite.yaml`, `e2e-native/maestro/sqlite-again.yaml` | `e2e-native/fixture/package.json`, `e2e-native/fixture/pnpm-lock.yaml`, `e2e-native/fixture/app/index.tsx`, `e2e-native/run.sh`, the facts file |
| 5 | — | `crates/ferrobase-data/src/database.rs`, `crates/ferrobase-data/tests/seq.rs`; `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `tests/envelope.rs`; with base 5 also the literal `5` in `crates/ferrobase-sync/tests/protocol.rs`, `limits.rs`, `aggregates.rs`, `crates/ferrobase/tests/serve.rs`, `readme.rs`, `e2e/reconnect.spec.ts`; `client/src/protocol.ts`, `connection.ts`; `client/tests/fake-socket.ts`, `protocol.test.ts`, `socket-events.test.ts`; `README.md` ("Sync protocol") |
| 6 | `crates/ferrobase-sync/tests/new_database_id.rs` | — |
| 7 | `client/src/queue-storage.ts`, `client/src/memory-queue.ts`, `client/tests/queue-contract.ts`, `client/tests/faulty-storage.ts`, `client/tests/queue-memory.test.ts` | — |
| 8 | `client/src/sqlite-queue.ts`, `client/tests/node-sqlite-driver.ts`, `client/tests/queue-sqlite.test.ts` | — |
| 9 | `client/src/idb-queue.ts`, `client/tests/browser/contract-entry.ts`, `e2e/storage/idb-contract.spec.ts`, `e2e/storage/idb-tabs.spec.ts` | — |
| 10 | `client/src/queue.ts`, `client/tests/queue-core.test.ts` | — |
| 11 | `client/tests/queue-write.test.ts` | `client/src/connection.ts` |
| 12 | `client/tests/queue-answers.test.ts` | `client/src/connection.ts` |
| 13 | `client/tests/queue-transient.test.ts` | `client/src/connection.ts` |
| 14 | `client/tests/queue-lifecycle.test.ts` | `client/src/connection.ts` |
| 15 | `client/src/restore.ts`, `client/tests/queue-restore.test.ts` | `client/src/collection.ts`, `registry.ts`, `registered.ts`, `connection.ts`; `client/tests/queue-facts.test.ts`; deletes `client/tests/restore-probe.ts` |
| 16 | `client/tests/queue-property.test.ts` | `client/tests/server.ts`, `.github/workflows/ci.yml` |
| 17 | `client/tests/queue-types.test.ts` | `client/src/index.ts`, `client/package.json`, `client/vitest.config.ts` |
| 18 | `e2e/offline.spec.ts` | `e2e/proxy.ts`, `example/lib/db.ts`, `example/app/index.tsx` |
| 19 | `e2e-native/fixture/app/queue.tsx`, `e2e-native/maestro/queue-write.yaml`, `e2e-native/maestro/queue-read.yaml` | `e2e-native/fixture/package.json`, `e2e-native/fixture/pnpm-lock.yaml`, `e2e-native/fixture/app/index.tsx`, `e2e-native/run.sh`, the facts file |
| 20 | — | `README.md`, `docs/specs/2026-12-07-sync-2c-offline-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` (section 5) |

## PR groups

Each group can go to a pull request and merge when CI is green. Each one leaves `main` working. The queue is not reachable by an app until group E: before Task 17 no storage factory is exported from the package, and `ConnectOptions.queue` has the doc comment "Not public yet".

| Group | Tasks | What `main` gets |
|---|---|---|
| A | 1 to 4 | The facts tests, the browser storage test tooling, CI steps. No product code. Merge after the owner has read the facts file (Task 4's device result can come later: only Tasks 8 and 19 wait for it). |
| B | 5, 6 | Protocol 6 with `ready.time`. Small on purpose: it shortens the time in which `js-runtime-3a` and this branch both change the protocol. |
| C | 7 to 9 | The storage interface and its three adapters, with no user. |
| D | 10 to 16 | The queue in the connection, behind an option that is not public. |
| E | 17 to 20 | The public API, the example with the queue on, the browser tests, the native proof, the documents. |

## Pre-flight scan

One row for each pair of tasks that share a file or an interface, and one row for each task (its tests against its code). "Conflict" rows have a ruling, and the task text below has the fix.

### Shared files and interfaces

| Tasks | Shared | Produced against consumed | Result |
|---|---|---|---|
| 1, 15 | `client/tests/restore-probe.ts`, `queue-facts.test.ts` | 1 makes the probe `restoreProbe(collection, mutations, settled)`; 15 makes `client/src/restore.ts` with the same steps | Agrees. 15 deletes the probe and points the facts test at `showRestored` of `restore.ts`, so the facts stay in the suite. |
| 1, 15 | The fact "`collection.utils.ferrobase` is readable from a mutation" | 15's `writeMutations` reads it | Agrees. If Task 1 refutes it, the facts file gives the fallback (a `WeakMap` filled in `sync`), and 15 uses it. |
| 2, 3, 9 | `e2e/storage/serve.ts`, `e2e/playwright.storage.config.ts`, `client/tests/browser/storage-facts-entry.ts` | 2 defines `startStoragePage(entry)`; 3 adds functions to the same entry; 9 adds its own entry | Agrees. |
| 2, 18 | `e2e/playwright.config.ts` | 2 adds `testIgnore: 'storage/**'`; 18 adds `offline.spec.ts` in the root | Agrees. `playwright.prebuilt.config.ts` spreads the base config and has its own `testMatch`. |
| 2, 9 | Fact "`indexedDB.databases()` lists the stores" | 9's purge and format check | Agrees. If refuted: 9 keeps a database `ferrobase-queue-index` (the facts file says so). |
| 3, 9 | Facts 16 and 18, and "`navigator.locks.query()` lists held locks" | 9's adoption | Agrees. If fact 16 is refuted, 9 adopts only at `load` (spec section 5, S3). |
| 4, 8 | The call form of `op-sqlite` (`open`, `execute`, `transaction`, `close`, `delete`) | 8's `sqliteQueue(open)` wraps it | **Conflict:** 8 would write the wrapper from memory before the device proved the form. **Ruling:** Task 4 records the exact call form in the facts file from the package's type file (no device needed), and 8 reads it there. The device result changes only whether `op-sqlite` stays the documented binding. |
| 4, 19 | `e2e-native/fixture/app/`, `run.sh`, the Maestro flows | 4 adds the page `sqlite` and the flow `sqlite`; 19 adds the page `queue` and the flow `queue` | Agrees: other files and other flow names. |
| 5, 11, 12 | `ready.time` → `readyTime` in `connection.ts` | 5 stores it; 11 gives it to `store` and `markSent`; 12 gives it to `isExpired` | Agrees. |
| 5, 11 to 14 | `ready()` of `client/tests/fake-socket.ts` | 5 gives it a fifth parameter `time` with the default `READY_TIME` | Agrees: the old call forms still compile. |
| 5, 6 | `crates/ferrobase-sync/src/test_support.rs` | 6 uses `start`, `backup`, `restart`, `Client::write_keyed` as they are | Agrees: 6 adds no helper. |
| 7, 8, 9 | `QueueStorage`, `QueueStore`, the contract suite | 7 defines; 8 and 9 implement | **Conflict:** the spec says of native "one process, one owner: `load` takes every entry", and contract case 11 says that a living owner keeps its entries. **Ruling:** the SQL adapter knows the owners that are open on the same storage object and does not take their entries. With one connection (the native case) `load` takes every entry. Task 8 says so. |
| 7, 10 | `mutations` is JSON text in the store and `StoredMutation[]` in the core | 10 writes and parses the text | Agrees. Text that does not parse gives no mutations and one `queue_storage` report (Task 10). |
| 7, 11, 14, 16 | "A connection that died" over the memory storage | The memory store counts an owner as dead only after `close()` | **Conflict:** a test that only drops a connection would leave a living owner, and the next connection would get no entry. **Ruling:** `Faults.kill()` (Task 7) closes the inner store with no call into the connection. Tasks 11, 14 and 16 use it for a crash. |
| 10, 11 | `QueueCore` | 10 defines `start`, `refusalOf`, `create`, `store`, `markSent`, `settle`, `bind`, `poke`; 11 calls them | Agrees. |
| 10, 13 | `QueueCore.setStalled`, `transientDelay`, `answerKind` | 13 calls them | Agrees. |
| 10, 14 | `QueueCore.signOut`, `close`, `onAdopted`, the notices | 14 calls them | Agrees. |
| 11, 12 | A failed `writeResult` of a write with an entry | 11 leaves the old branch (the promise rejects, the entry stays in the store) | **Conflict:** between the two tasks a refused entry would be sent again at each start. **Ruling:** it is one PR group, and Task 11's tests do not cover a refusal. Task 12 owns every failed answer. |
| 12, 13 | The kind `transient` | 12 must do something with it before 13 exists | **Conflict:** as a refusal it would delete the user's work. **Ruling:** in Task 12 a transient code takes the `rate` branch (held back, again after `RATE_RETRY_MS`, the same key). Task 13 replaces the delay and adds `stalled`, `discard` and the overtaken refusal. |
| 11, 13 | `PendingWrite.refusedForRate` | 13 renames it to `heldBack` | Agrees: only `connection.ts` uses the name (checked with `grep -rn refusedForRate client/`). 11 and 12 do not rename. |
| 11, 15 | `WriteOptions.mutations`, `restoredWritesOf(connection)` | 11 stores what it gets and lists the restored writes; 15 fills the option in `persist` and reads the list | Agrees. |
| 14, 3a | A new write after a permanent failure | Decision 6 | Agrees with today's code. |
| 15, 17 | `writeMutations`, `FiledTarget.collection` | 15 defines; 17 exports `writeMutations` | Agrees. |
| 16, 7 | `faulty`, `stopAt` | 16 uses them | Agrees. |
| 16, 3a | The code of a write to a row of another user | The model asserts "refused", not the code | Agrees in both merge orders. |
| 17, 18 | The exports `indexedDbQueue`, `memoryQueue` | 18's example imports them | **Conflict (found in the first draft):** the example task was before the export task. **Ruling:** the exports are Task 17 and the example is Task 18. |
| 18, 5 | `e2e/reconnect.spec.ts` | 5 changes one literal; 18 does not touch the file | Agrees. |
| 19, 17 | `@ferrobase/client/sqlite-queue` | 19's fixture imports it | Agrees. |
| 20, all | `README.md` | 5 changes "Sync protocol"; 20 adds "Offline writes" and changes "Reconnect" | Agrees: other sections. |

### Each task: its tests against its code

| Task | Check | Result |
|---|---|---|
| 1 | Each fact is a test that can fail (it asserts a row or its absence after an event), and the "if false" branch is in the facts file | Agrees. |
| 2 | The quota fact needs a quota override, which only Chromium has | Agrees: the test is `test.skip(browserName !== 'chromium')` with the reason in the facts file. This is the one permitted skip: the fact is about one engine. |
| 3 | "A page that crashed" needs `chrome://crash` | Agrees: Chromium only, as the spec says. |
| 4 | An agent cannot prove the device part | Agrees: the task's own checks are the bundle build and the type check; the device command is the owner's. |
| 5 | The test of the constants passes before the change when 3a merged first | Agrees: the task says which tests fail first in each order. |
| 6 | Both tests pass with no production change if the server is already correct | Agrees: they are proofs (spec section 14, "Server"). The task makes each fail one time by a planted change (a new key in the resend) and records it. |
| 7 | Contract case 12 needs "an owner closes while another is open" | Agrees for the three adapters (memory: `close()`; SQL: `close()`; IndexedDB: `close()` releases the lock). |
| 8 | `node:sqlite` under Node 22 (CI) and Node 25 | Depends on fact 22 (Task 2). If refuted: the dev dependency `better-sqlite3` and the same driver file. |
| 9 | The contract runs in the page, the asserts are the contract's own | Agrees: the spec file only reads the result list and asserts that each case ran (a count), so a case that did not run fails. |
| 10 | 10 000 entries and 64 MiB in a unit test | Agrees: `create` only counts; the byte test uses two texts of 33 554 432 characters. |
| 11 | "No write frame before the add resolves" passes if the write is never sent | Agrees: the same test releases the add and waits for the frame. |
| 12 | "Never sent again" passes if nothing is sent after the reconnect | Agrees: each test makes a second write and waits for its frame on the new socket. |
| 13 | The delays | Agrees: fake timers; each step asserts no frame 1 ms before the delay and the frame at the delay. |
| 14 | "The store is deleted" | Agrees: the test opens the storage again and asserts an empty load, after it asserted the entry before the sign-out. |
| 15 | "Shows before any socket is open" | Agrees: the `FrameGate` holds `ready`; the test asserts the row and that `gate.delivered` is empty. |
| 16 | A property that never makes a refusal or a crash would pass empty | Agrees: the test counts the refusals, the restarts and the lost answers over all seeds and asserts each count above 0. |
| 17 | A type test does nothing at run time | Agrees: the file is in `typecheck.include` of `vitest.config.ts`. |
| 18 | "Each test runs with no console error" | Agrees: `afterEach` asserts `errors` empty; the expected `not_found` is shown in the page, not logged. |
| 19 | As Task 4 | Agrees. |
| 20 | `client/tests/readme-rules.test.ts` reads the README | Agrees: the task runs the client suite. |

---

## Spike tasks

Each spike is a set of facts tests that stay in the suite. Each one ends with its answers in the facts file and a STOP for the owner when a fact is false. The order is by risk: Task 1 can change the design of the restore (Tasks 15, 16), Task 2 the order number and the test tooling of Tasks 8 and 9, Task 3 the adoption (Task 9), Task 4 only the documented native binding.

The facts file has this form (Task 1 creates it):

```markdown
# Sync 2c: facts

| Id | Fact | Result | Evidence | Consequence |
|---|---|---|---|---|
| S1.1 | ... | Proved / Refuted / Not run (reason) | test file and test name, or command and output | "none", or the tasks that change and how |
```

### Task 1: Spike S1: a stored change shows again with the real adapter

**Files:**
- Create: `docs/plans/2026-12-07-sync-2c-offline-facts.md`, `client/tests/queue-facts.test.ts`, `client/tests/restore-probe.ts`

**Interfaces:**
- Consumes: `createFerrobaseCollection`, `connect`, `FrameGate` (`client/tests/frame-gate.ts`), `startServer`, `mounted`, `untilChanged`, `testId`; `@tanstack/db`: `createTransaction({ autoCommit: false, mutationFn })`, `Transaction.applyMutations(mutations)`, `Transaction.commit()`, `collection._state.trackTransaction(transaction)`, `collection._state.recomputeOptimisticState(true)` (`node_modules/@tanstack/db/src/transactions.ts` 320, 567; `collection/state.ts` 583, 666; `collection/mutations.ts` 185).
- Produces (a test tool; Task 15 moves it to `client/src/restore.ts`):

```ts
// client/tests/restore-probe.ts
import type { Collection, PendingMutation, Transaction } from '@tanstack/db'
export interface ProbeMutation { type: 'insert' | 'update' | 'delete'; key: string; modified: Record<string, unknown>; original: Record<string, unknown>; changes: Record<string, unknown> }
/** Shows `mutations` on `collection` as one transaction in the state `persisting`; it settles as `settled` does. */
export function restoreProbe(collection: Collection, mutations: readonly ProbeMutation[], settled: Promise<void>): Transaction
```

The body: `createTransaction({ autoCommit: false, mutationFn: () => settled })`; for each mutation a `PendingMutation` with `mutationId: 'probe-<index>'`, `globalKey: 'KEY::' + JSON.stringify([collection.id, 'string', key])`, `metadata: undefined`, `syncMetadata: {}`, `optimistic: true`, `createdAt` and `updatedAt` a `new Date(0)`, and `collection`; then `transaction.applyMutations(pending)`, `collection._state.trackTransaction(transaction)`, `collection._state.recomputeOptimisticState(true)`, `transaction.commit().catch(() => {})`. The one permitted cast: `createFerrobaseCollection(...) as unknown as Collection` in the test.

- [ ] **Step 1: Write the facts tests** in `client/tests/queue-facts.test.ts`. One real server for the file (`startServer()` in `beforeAll`), one `FrameGate` for each test, the user alice, the collections `notes/notes` and `notes/authors` of the example. A second connection (bob, no gate) changes rows on the server. Each test mounts its live query with `mounted` and waits with `untilChanged`.

| Id | Test name | What it asserts |
|---|---|---|
| S1.1 | `a restored insert shows before the first frame and stays after the snapshot` | With every server frame held (`gate.delivered.length === 0`), after `restoreProbe` of an insert the live query of all notes has the row. After `gate.releaseAll()` and the snapshot (a row of bob in the query is the event), the row is still there. |
| S1.2 | `a restored update of a row that the store does not hold shows the new value` | Bob made the note before. With the frames held, the probe of an update (`modified` with the new title) shows a row with the new title in a query `where id = <id>`. After the snapshot the row has the new title, not the server's. |
| S1.3 | `a restored delete of a row that the store does not hold hides the row after the snapshot` | Bob made the note. The probe of a delete; after the snapshot (another note of bob is the event) the row is not in the query. |
| S1.4 | `a reject removes the restored changes` | For each of the three kinds: `settled` rejects; then the insert is gone, the update shows the server's title, the deleted row shows again. The event is the change of the query. |
| S1.5 | `a resolve after the stream reached the commit leaves no optimistic state` | The test sends the same ops with `connection.write(ops)` and resolves `settled` with that promise. Then the row is in the query with the server's `_version`, and `collection._state.optimisticUpserts.size` and `optimisticDeletes.size` are 0. |
| S1.6 | `a row that a key set holds is kept after a restored update of it settles, by resolve and by reject` | The query is `notesCollection.fetchRelations('author')` joined with `authorsCollection` (the example's query). The probe updates the author row. After the resolve the join still shows the author with the new name; after a reject (a second run) with the old name. In both the author row is in `authorsCollection`. |
| S1.7 | `a restored transaction stays when a later transaction on the same row fails` | The probe updates note X (state `persisting`). Then `notesCollection.update(X, ...)` with a value that the server refuses (a title of only spaces: the example's hook). When that transaction rejects (`when('settled')`), the query still shows the probe's title. |
| S1.8 | `the app can change a row that only a restored insert holds` | The probe inserts X with the frames held. `notesCollection.update(X, draft => { draft.title = 'edited' })` does not throw, and the query shows `edited`. |
| S1.9 | `a restored transaction on a collection with no subscriber stays until a query mounts` | Fake timers. The probe inserts X; no query is mounted; `vi.advanceTimersByTime(60_000)` (past TanStack DB's `gcTime` of 5 s); then the query mounts and has X. |
| S1.10 | `the global key of a real mutation has the form of the probe` | A real `notesCollection.insert` with a recording `onInsert` (a second collection made with `createCollection({ ...ferrobaseCollection(options), onInsert })`): `mutation.globalKey === 'KEY::' + JSON.stringify([collection.id, 'string', id])`. The same for a view (`fetchRelations('author')`): the key holds the id of the base collection. |
| S1.11 | `a mutation handler gets original, modified and changes` | For an update through the recording handler: `original` is the row before, `modified` the row after, `changes` only the changed field; for an insert `original` is `{}`. |
| S1.12 | `a config key utils.ferrobase is readable as mutation.collection.utils.ferrobase` | A collection made with `createCollection({ ...ferrobaseCollection(options), utils: { ferrobase: { address: 'notes/notes' } } })`: in the handler `mutation.collection.utils.ferrobase.address === 'notes/notes'`. |
| S1.13 | `createTransaction with a mutation function over two collections calls it one time with the mutations of both, in the order of the calls` | `createTransaction({ mutationFn: record })`, `tx.mutate(() => { authors.insert(a); notes.insert(n) })`, `tx.commit()`: one call; `mutations.map(m => m.type + ':' + m.key)` is the two inserts in that order. |

- [ ] **Step 2: Run.** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-facts.test.ts'`. Expected before the probe file exists: FAIL, `Cannot find module './restore-probe.ts'`. Write the probe. Run again. Expected: 13 tests, each passes or fails as a fact.
- [ ] **Step 3: Write the facts file** with one row for each of S1.1 to S1.13.
- [ ] **Step 4: STOP rule.** If S1.1 to S1.7 all pass: go on. If one of S1.2, S1.3, S1.6, S1.7 fails: STOP for the owner. The spec's fallback (section 5, S1) applies: the restore replays the ops through `collection.insert`, `update` and `delete` inside a transaction, and Tasks 15 and 16 change (an update or a delete of a row that the store does not hold shows nothing until the server answers). Do not delete a failing facts test: change its name to say what is true, assert that, and record it. S1.8 or S1.9 false: STOP (a user-visible limit that the owner must accept). S1.10 to S1.13 false: record the fallback in the facts file (S1.12: a `WeakMap<object, AdapterInfo>` that the adapter's `sync` fills) and go on.
- [ ] **Step 5: All checks of a client task. Commit** `test(client): facts of a restored optimistic change with the Ferrobase adapter`.

### Task 2: Spike S2: IndexedDB in three browsers, and SQLite in Node

**Files:**
- Create: `e2e/playwright.storage.config.ts`, `e2e/storage/serve.ts`, `e2e/storage/facts.spec.ts`, `client/tests/browser/storage-facts-entry.ts`, `client/tests/node-sqlite-facts.test.ts`
- Modify: `e2e/package.json` and `e2e/pnpm-lock.yaml` (`pnpm add -D esbuild` on the Mac, in `/Users/nas/code/ferrobase-2c/e2e`), `e2e/playwright.config.ts` (`testIgnore: 'storage/**'`), `e2e/tsconfig.json` (`"include": ["*.ts", "storage/*.ts"]`), `.github/workflows/ci.yml`, the facts file

**Interfaces:**
- Produces:

```ts
// e2e/storage/serve.ts
export interface StoragePage { /** `http://127.0.0.1:<port>`; `/` and `/other` are two pages of one origin, each with the bundle. */ url: string; close(): Promise<void> }
/** Bundles `entry` (a path from the repository root) with esbuild as an IIFE with the global name `ferrobaseTest`, and serves it. */
export function startStoragePage(entry: string): Promise<StoragePage>
```

```ts
// e2e/playwright.storage.config.ts
export default defineConfig({
    testDir: './storage',
    reporter: [['line'], ['junit', { outputFile: '.results/results-storage.xml' }]],
    projects: [{ name: 'chromium', use: devices['Desktop Chrome'] }, { name: 'firefox', use: devices['Desktop Firefox'] }, { name: 'webkit', use: devices['Desktop Safari'] }],
})
```

- `client/tests/browser/storage-facts-entry.ts` exports plain functions that a page calls through `page.evaluate(() => ferrobaseTest.<name>(...))`. Each returns JSON. Task 2 adds: `addTo(db: string): Promise<number>` (opens the database `db` with a store `entries` `{ keyPath: 'n', autoIncrement: true }`, adds one record in a transaction with `durability: 'strict'`, resolves with the key at `oncomplete`), `removeFrom(db, n)`, `databases(): Promise<string[]>`, `fill(db: string, bytes: number): Promise<'done' | { name: string }>` (adds records of 1 MiB until `bytes`; a failure resolves with the name of the transaction's error), `context(): { secure: boolean; locks: boolean; persisted: boolean | null }`.
- CI (`e2e` job): the install step becomes `pnpm exec playwright install --with-deps chromium firefox webkit`, and after the two existing runs: `pnpm exec playwright test -c playwright.storage.config.ts` in `e2e`.

- [ ] **Step 1: The tooling.** Add esbuild, the config, `serve.ts` (Node `http` on `127.0.0.1`, port 0; `esbuild.build({ entryPoints: [entry], bundle: true, format: 'iife', globalName: 'ferrobaseTest', write: false })`) and the entry.
- [ ] **Step 2: Write the facts tests** in `e2e/storage/facts.spec.ts`. Each test uses a database name with `test.info().testId`.

| Id | Test name | What it asserts |
|---|---|---|
| S2.1 | `auto-increment keys grow over two pages of one origin` | Pages A and B of one context call `addTo` in the order A, B, A, B, B, A: the six keys are strictly rising in the order of the calls. |
| S2.2 | `a key is never given again after its record is removed and the database is opened again` | Add 3, remove key 3, close both pages, a new page adds: its key is 4. |
| S2.3 | `a strict transaction completes` | `addTo` resolved (S2.1) is the proof; this test also reads the record back in a new page. |
| S2.4 | `a full quota is an error event of the transaction, not a silent loss` | Chromium only (`test.skip(browserName !== 'chromium', 'only Chromium can set a quota')`): a CDP session sends `Storage.overrideQuotaForOrigin` with 5 MiB; `fill(db, 16 MiB)` resolves with `{ name: 'QuotaExceededError' }`, and a record added before is still read. |
| S2.5 | `indexedDB.databases lists each database of the origin by name` | After `addTo` of two names, `databases()` holds both. |
| S2.6 | `a page of http://127.0.0.1 is a secure context with navigator.locks and navigator.storage.persisted` | `context()` is `{ secure: true, locks: true, persisted: false or true }` (a boolean, not null). |

- [ ] **Step 3: `client/tests/node-sqlite-facts.test.ts`** (fact 22): `the built-in SQLite of Node opens a file, keeps AUTOINCREMENT numbers that never repeat, and takes WAL and synchronous FULL`: `import { DatabaseSync } from 'node:sqlite'`; a file in `mkdtempSync`; `PRAGMA journal_mode = WAL` gives `wal`; `PRAGMA synchronous = FULL`; a table `entries (n INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT)`; insert 3, delete `n = 3`, close, open, insert: `lastInsertRowid` is 4.
- [ ] **Step 4: Run.** `BURI sh -c 'cd e2e && pnpm exec playwright install --with-deps chromium firefox webkit && pnpm exec playwright test -c playwright.storage.config.ts'` — expected: 6 tests in 3 projects; S2.4 runs in one. `BURI sh -c 'cd client && pnpm exec vitest run tests/node-sqlite-facts.test.ts'` — expected: 1 passed. Also run the fact with the Node of CI: `BURI sh -c 'cd client && npx --yes node@22 --version'` and record whether `node:sqlite` loads in that version with no flag (`npx --yes node@22 -e "require('node:sqlite')"`).
- [ ] **Step 5: The facts file**, rows S2.1 to S2.6 for each engine, and fact 22 for Node 22 and Node 25.
- [ ] **Step 6: STOP rule.** S2.1 or S2.2 false in an engine: STOP; the spec's fallback is a counter record that each `add` reads and raises in its own transaction (Task 9 changes; the owner accepts the cost). S2.3 false: STOP. S2.6 `secure` or `locks` false in an engine: record it; Task 9 then serves its pages from `http://localhost` (change `serve.ts` to listen on `localhost`), and if it is still false STOP. S2.5 false: record the fallback (a database `ferrobase-queue-index` that lists the scopes) for Task 9. Fact 22 false for Node 22: record "the dev dependency `better-sqlite3`" for Task 8.
- [ ] **Step 7: All checks. Commit** `test(e2e): facts of IndexedDB in three browsers and of SQLite in Node; the storage test tooling`.

### Task 3: Spike S3: Web Locks and BroadcastChannel between pages

**Files:**
- Create: `e2e/storage/locks.spec.ts`
- Modify: `client/tests/browser/storage-facts-entry.ts`, the facts file

**Interfaces:**
- Consumes: `startStoragePage` (Task 2).
- Produces, in the entry: `hold(name: string): Promise<'held'>` (takes the exclusive lock and keeps it for the life of the page), `holdShared(name)`, `tryLock(name: string): Promise<boolean>` (`ifAvailable`; releases at once), `waitLock(name: string): Promise<'granted'>` (a queued request; resolves when granted, then releases), `heldLocks(): Promise<string[]>` (`navigator.locks.query()`), `listen(channel: string): void` and `heard(channel: string): Promise<string[]>` (a `BroadcastChannel`), `say(channel: string, text: string): void`.

- [ ] **Step 1: Write the facts tests.** Each wait is `page.evaluate` of `waitLock`, which resolves at the grant: no timer.

| Id | Test name | What it asserts |
|---|---|---|
| S3.1 | `a lock of a page that closed goes to the page that waits` | A `hold`s; B starts `waitLock`; `tryLock` in B is false (positive control: the lock is held); `A.close()`; B's `waitLock` resolves. |
| S3.2 | `a lock of a page that crashed goes to the page that waits` | Chromium only: A `hold`s; B waits; `A.goto('chrome://crash')` (the `crash` event of A is awaited); B's wait resolves. |
| S3.3 | `a lock of a page that navigated away goes to the page that waits` | A `hold`s; B waits; `A.goto(url + '/other')`; B's wait resolves. Then `A.goBack()`: record whether A's page is the same document (a value on `window` set before) and whether `tryLock` in B is true. If A came back from the back/forward cache and B holds the lock, A does not hold it: this is the case of Review Focus 2. |
| S3.4 | `a lock of a page in the background stays, and is released when that page closes` | A `hold`s; `B.bringToFront()`; `tryLock` in B is false (A still lives: its entries are not adopted); `A.close()`; B's `waitLock` resolves. Record: a background page keeps its lock, which is correct (the owner lives). |
| S3.5 | `a shared lock refuses an exclusive request with ifAvailable, and two pages can hold it` | A and B `holdShared`; a third page: `tryLock` is false; after A and B close it is true. |
| S3.6 | `navigator.locks.query lists the locks that other pages hold, by name` | A `hold`s two names; `heldLocks()` in B has both. |
| S3.7 | `a BroadcastChannel message reaches every other page of the origin, and not its sender` | A, B, C `listen`; A `say`s; `heard` in B and C has the text; in A it is empty after B and C have it. |

- [ ] **Step 2: Run** `BURI sh -c 'cd e2e && pnpm exec playwright test -c playwright.storage.config.ts locks.spec.ts'`. Expected: 7 tests in 3 projects; S3.2 in one.
- [ ] **Step 3: The facts file**, rows S3.1 to S3.7 for each engine, and for S3.3 what each engine does at `goBack()`.
- [ ] **Step 4: STOP rule.** S3.1 or S3.3 false in an engine: STOP; the spec's fallback is adoption only when a page starts (Task 9 changes, and Review Focus 2 gets the limit "a tab that died while others live waits for the next page load"). S3.2 false: the same STOP. S3.5 false: record "the purge reads `navigator.locks.query()` for the scope's owner locks" for Task 9. S3.6 false: record "a living owner answers the post of a new owner with its own id" for Task 9. S3.7 false: STOP. S3.3's record of `goBack()` decides one test of Task 9 (it is in that task).
- [ ] **Step 5: All checks. Commit** `test(e2e): facts of Web Locks and BroadcastChannel between pages`.

### Task 4: Spike S4, part 1: `op-sqlite` in the native fixture

An agent has no simulator. The agent does every part below. The owner runs one command on a Mac with the simulator.

**Files:**
- Create: `e2e-native/fixture/app/sqlite.tsx`, `e2e-native/maestro/sqlite.yaml`, `e2e-native/maestro/sqlite-again.yaml`
- Modify: `e2e-native/fixture/package.json` and `pnpm-lock.yaml` (`pnpm add @op-engineering/op-sqlite@^15.2.5` on the Mac, in `/Users/nas/code/ferrobase-2c/e2e-native/fixture`; then `buri-setup` again), `e2e-native/fixture/app/index.tsx` (a link with `testID="go-sqlite"`), `e2e-native/run.sh` (the flow name `sqlite`, its two steps and their check counts), the facts file

**Interfaces:**
- Produces: the page `sqlite` and the log lines that prove the fact. The page uses the package directly (no client code yet):

```ts
import { open } from '@op-engineering/op-sqlite'
// On mount: open({ name: 'ferrobase-probe.sqlite' }); PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;
// CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL);
// read: SELECT n, key FROM entries ORDER BY n;  log(`sqlite rows=${rows.length} last=${last n or 0} journal=${mode}`)
// The button testID="sqlite-add": inside db.transaction: INSERT INTO entries (key) VALUES (?), then DELETE of the row before it;
//   log(`sqlite added n=${insertId}`), and the text testID="sqlite-last" shows `n:${insertId}`.
```

- The flow `sqlite.yaml`: `launchApp` with `clearState: true`, tap `go-sqlite`, tap `sqlite-add` two times, assert the text `n:2`, run `mark.yaml`. The flow `sqlite-again.yaml`: `stopApp`, `launchApp` with no `clearState`, tap `go-sqlite`, tap `sqlite-add`, assert the text `n:3`, run `mark.yaml`.
- `run.sh`: in `run_flow`, `sqlite)` runs two steps. Step `sqlite` checks the lines `^\[fixture\] sqlite rows=0 last=0 journal=wal$` and `^\[fixture\] sqlite added n=2$`. Step `sqlite-again` checks `^\[fixture\] sqlite rows=1 last=2 journal=wal$` and `^\[fixture\] sqlite added n=3$`. Add both steps to the script's table of check counts and to the count of a whole run (read how the step `smoke` is counted and follow it; the script fails on a wrong count).

- [ ] **Step 1: The call form.** Read `node_modules/@op-engineering/op-sqlite/lib/typescript/src/index.d.ts` (or the path that its `package.json` `types` names) after the install. Write into the facts file, row S4.0, the exact types of `open`, `DB.execute` (its result: `rows`, `insertId`), `DB.transaction`, `DB.close`, `DB.delete`. Task 8 writes its wrapper from this row.
- [ ] **Step 2: The page, the flows, `run.sh`.**
- [ ] **Step 3: What an agent can run.** `pnpm exec tsc --noEmit` in `e2e-native/fixture` (Mac). `BURI cargo build --release -p ferrobase`, then for `ios` and for `android` (the arguments of `e2e-native/run.sh`, lines 148 to 151): `BURI sh -c 'RV=$(./target/release/ferrobase fingerprint --app e2e-native/fixture --platform ios) && echo "fingerprint $RV" && ./target/release/ferrobase build-native --app e2e-native/fixture --platform ios --out "$(mktemp -d)" --fingerprint "$RV" --json'`. Expected: exit 0, and the `warnings` of the JSON are only the two of `EXPECTED_WARNINGS` in `run.sh` (a new warning fails the runner: find its cause; do not add it to the list without a reason in the report). The fingerprint is another one than before the dependency (run the same `fingerprint` command at the commit before and record both): the owner's binary must be built again. `BURI cargo test -p ferrobase-build --test native` (it reads the fixture).
- [ ] **Step 4: The facts file**, row S4.1 "Not run: needs a device", with the owner's command:

```bash
cd /Users/nas/code/ferrobase-2c && (cd e2e-native/fixture && pnpm install --frozen-lockfile) && e2e-native/build-binaries.sh ios && JAVA_HOME=<JDK 17> e2e-native/run.sh ios sqlite
```

The fact is proved when the last line is `ios: <n> checks ok, 0 failed` and `e2e-native/out/run-ios/result.txt` shows the steps `sqlite` and `sqlite-again` with each check ok. The same with `android` (`ANDROID_HOME=<Android SDK>` in front of both scripts) proves it for Android.
- [ ] **Step 5: STOP for the owner.** Report the command. The plan goes on with Tasks 5 to 7 and 9 to 18 while the owner runs it. Task 8 needs only row S4.0. If the owner's run fails (the module does not build, or the rows do not survive): the spec's fallback applies. The interface of Task 7 does not change; Task 8's `sqliteQueue(open)` wrapper and Task 19 are replaced by an AsyncStorage adapter (one key for each entry, an index key) in a plan change that the owner approves.
- [ ] **Step 6: Commit** `test(native): a page and a flow that prove op-sqlite in the fixture`.

**PR group A ends here.**

---

## Build tasks

### Task 5: `ready.time` and protocol 6

**Files:** as in the file map, row 5.

**Interfaces:**
- Consumes: `Options::clock` (`Arc<dyn Clock>`), `Clock::now_ms`.
- Produces:

```rust
// ferrobase-data, database.rs: `Database` gets the field `clock: Arc<dyn Clock>` (a clone of `options.clock`, taken in `open` before the writer thread starts).
impl Database {
    /// The time of the writer's clock, in milliseconds since the Unix epoch: the clock that stamps a write key and that the trim reads.
    #[must_use]
    pub fn now_ms(&self) -> i64;
}
// ferrobase-sync, protocol.rs
pub const PROTOCOL_VERSION: u32 = 6;
pub const MIN_PROTOCOL_VERSION: u32 = 6;
ServerMessage::Ready { protocol: u32, seq: u64, schema_version: String, session: String, resumed: bool,
    /// The server's clock in milliseconds since the Unix epoch, read after `seq`. A client measures the age of a write key with it.
    time: i64,
    limits: WireLimits }
```

```ts
// client/src/protocol.ts
export const PROTOCOL_VERSION = 6
// ServerMessage: { t: 'ready'; protocol: number; seq: number; schemaVersion: string; session: string; resumed: boolean; time: number; limits: WireLimits }
// parseServerMessage: a `ready` with no `time`, or with a `time` that is not a finite number, is not valid (null).
// client/src/connection.ts: `let readyTime = 0`, set from `message.time` in the `ready` case, before the subscriptions go out.
// client/tests/fake-socket.ts
export const READY_TIME = 1_800_000_000_000
export function ready(seq = 0, session = 'a'.repeat(32), resumed = false, limits: object = LIMITS, time = READY_TIME): object   // protocol: PROTOCOL_VERSION
```

- [ ] **Step 1: The base.** `git -C /Users/nas/code/ferrobase-2c fetch origin && git -C /Users/nas/code/ferrobase-2c merge origin/main`. Then `grep -n 'pub const PROTOCOL_VERSION' /Users/nas/code/ferrobase-2c/crates/ferrobase-sync/src/protocol.rs`. Follow the section "Protocol 6 and the branch `js-runtime-3a`" for 5, 6 or another number. Record the number in the report.
- [ ] **Step 2: Rust tests.**
  - `crates/ferrobase-data/tests/seq.rs`: `now_ms_is_the_clock_of_the_options`: a database opened with that file's `TestClock` at 1 765 065 600 000 gives `now_ms() == 1_765_065_600_000`; after the clock moves by 90 000 it gives 1 765 065 690 000.
  - `crates/ferrobase-sync/tests/envelope.rs`: (a) `the_constants_are_version_6_with_a_minimum_of_6` (the old test of 5, changed): `(PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, CLOSE_UNSUPPORTED_PROTOCOL) == (6, 6, 4001)`. (b) `ready_and_the_refusal_serialize_to_the_json_of_the_spec`: the `Ready` value gets `time: 1_765_065_600_000`, the expected text has `"resumed":true,"time":1765065600000,"limits":{` and `"protocol":6`; the refusal text is `this server speaks protocol 6 to 6; the client sent protocol 2` with `"supported":{"min":6,"max":6}`. (c) `protocol_6_gets_ready_with_every_field` (the old test of 5): the sorted keys are `["limits", "protocol", "resumed", "schemaVersion", "seq", "session", "t", "time"]`. (d) new, `ready_carries_the_time_of_the_writers_clock`: a server of `start_with_clock(SCHEMA, <hooks, when the signature has them>, clock.clone(), ferrobase_data::DEFAULT_TOMBSTONE_RETENTION)` with `TestClock::at(1_765_065_600_000)`; the `ready` of a first connection has `time == 1_765_065_600_000`; `clock.advance(Duration::from_secs(90))`; the `ready` of a second connection has `1_765_065_690_000`. (e) new, `protocol_5_gets_unsupported_protocol`: a `hello` with `"protocol": 5` gets `code == "unsupported_protocol"`, `supported == {"min": 6, "max": 6}`, then the close code 4001.
  - With base 5 only: each literal `"protocol": 5` and `(5, 5)` in the files of the file map becomes 6.
- [ ] **Step 3: Run** `BURI cargo test -p ferrobase-data --test seq now_ms` — expected: a compile error, `no method named now_ms`. `BURI cargo test -p ferrobase-sync --test envelope` — expected: a compile error, `missing field time` (and with base 5, after the field exists, the constants test fails with `left: (5, 5, 4001)`).
- [ ] **Step 4: Implement the server.** `Database::open` clones the clock; `now_ms`. In the `hello` path of `server.rs`, the blocking read that gives `(seq, database_id)` also gives `database.now_ms()`, read after the sequence number in the same closure; `Ready { .., time, .. }`. The constants and the doc comment as the protocol section says.
- [ ] **Step 5: Client tests.** `client/tests/protocol.test.ts`: `expect(PROTOCOL_VERSION).toBe(6)`; the `hello` expectation has `protocol: 6`; new: `a ready with no time is not valid`, `a ready with a time that is not a number is not valid` (`parseServerMessage` gives null for `{...ready(), time: undefined}` written as JSON, and for `time: 'x'`), `a ready with a time is valid and keeps it` (`toMatchObject({ t: 'ready', time: READY_TIME })`). `client/tests/socket-events.test.ts`: the four `hello` expectations have `protocol: 6`. `e2e/reconnect.spec.ts` line 348: `protocol: 6`.
- [ ] **Step 6: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/protocol.test.ts'` — expected: FAIL, `expected 5 to be 6` and the three `time` tests. Implement `protocol.ts`, `connection.ts` (`readyTime`), `fake-socket.ts`. Run the whole client suite: every test that builds a `ready` by hand with no `time` now fails with a pending connection; give each such frame `time: READY_TIME` (find them: `grep -rn "t: 'ready'" /Users/nas/code/ferrobase-2c/client/tests`).
- [ ] **Step 7: README**, "Sync protocol": "The protocol version is 6. ... Version 6 adds `ready.time`, the server's clock in milliseconds." and `time` in the `ready` row of the table; the refusal text `this server speaks protocol 6 to 6`. With base 6 only the `time` parts.
- [ ] **Step 8: All checks**, with `BURI cargo test --workspace` (the binary's tests read `ready`). **Commit** `feat(sync): ready carries the server's clock; protocol 6`.

### Task 6: A write that is sent again after a new database id is applied one time

**Files:**
- Create: `crates/ferrobase-sync/tests/new_database_id.rs`

**Interfaces:**
- Consumes: `test_support::{start, Client, TestServer, test_id, TEST_SCHEMA_VERSION}`, `TestServer::backup`, `TestServer::restart(self, schema_version, restore)`, `Client::write_keyed(id, key, ops)`, `TestServer::rows_of`, `Database::with_writer`, `ferrobase_data::replace_database_id`, `Database::database_id`.
- Produces: tests only.

- [ ] **Step 1: The signature.** `grep -n 'pub async fn start(' /Users/nas/code/ferrobase-2c/crates/ferrobase-sync/src/test_support.rs`. With `hooks: HooksFactory`: the file has `fn serve() -> TestServer { start(SCHEMA, Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)).await }`. With one parameter: `start(SCHEMA).await`. `SCHEMA` and `KEY` are the constants of `tests/write_keys.rs`, copied.
- [ ] **Step 2: Write the tests.** A helper `async fn new_id(server: TestServer, restore: Option<PathBuf>) -> TestServer`: `let server = server.restart(TEST_SCHEMA_VERSION, restore).await; let before = server.database.database_id().unwrap(); server.database.with_writer(|conn| replace_database_id(conn).map(|_| ())).unwrap().unwrap(); let server = server.restart(TEST_SCHEMA_VERSION, None).await; assert_ne!(server.database.database_id().unwrap(), before); server`.
  - `a_resend_after_a_new_database_id_gets_the_stored_answer_when_the_commit_is_kept`: alice writes an insert with `KEY` and gets `ok` with `seq` S; the client is dropped; `new_id(server, None)`; a new client's `ready` has `resumed == false` when it sends the old session as `resume`; `write_keyed("w2", KEY, same ops)` gives `ok` with `seq == S`; `rows_of(alice, "notes/notes", {})` has 1 row.
  - `a_resend_after_a_new_database_id_runs_one_time_when_the_commit_is_lost`: `let backup = server.backup()` before the write; the write gets `ok`; the client is dropped; `new_id(server, Some(backup))`; the row count is 0 (positive control: the commit is lost); `write_keyed("w2", KEY, same ops)` gives `ok`; a third send of the same frame gives `ok` with the same `seq`; the row count is 1.
- [ ] **Step 3: Run** `BURI cargo test -p ferrobase-sync --test new_database_id`. Expected: 2 passed (the server is correct already; spec section 12). Then prove that each test can fail: change the resend's key to `fresh_key()` in a scratch edit: the first test fails with `seq` not equal, the second with 1 row after a third send under another key giving `conflict`. Put the key back. Record both failing outputs in the report. If a test fails with the right key: STOP; the server is wrong, and the fix is in the data crate, not here.
- [ ] **Step 4: All checks. Commit** `test(sync): a keyed write that is sent again after a new database id applies once`.

**PR group B ends here.**

### Task 7: The storage interface, the memory storage, the contract suite and the fault tool

**Files:**
- Create: `client/src/queue-storage.ts`, `client/src/memory-queue.ts`, `client/tests/queue-contract.ts`, `client/tests/faulty-storage.ts`, `client/tests/queue-memory.test.ts`

**Interfaces:**
- Consumes: `WriteOp` (type only).
- Produces:

```ts
// client/src/queue-storage.ts
import type { WriteOp } from './protocol.ts'
export const QUEUE_FORMAT = 1
export const MAX_REFUSED = 100
export interface QueueScope { server: string; user: string }
/** One mutation of a TanStack DB transaction, as an entry keeps it to show the change again. */
export interface StoredMutation {
    /** The collection's address on the wire. */
    collection: string
    type: 'insert' | 'update' | 'delete'
    key: string
    modified: Record<string, unknown>
    original: Record<string, unknown>
    changes: Record<string, unknown>
}
export interface NewEntry {
    key: string
    /** The JSON text of the `ops` of the frame. */
    ops: string
    /** The JSON text of a `StoredMutation[]`. */
    mutations: string
    createdAt: number
    sentUnder: number | null
    bytes: number
}
export interface StoredEntry extends NewEntry { n: number; owner: string }
export interface StoredLimits { maxFrameBytes: number; writeKeyRetentionSeconds: number }
export interface RefusedWrite { key: string; ops: WriteOp[]; code: string; message: string; createdAt: number; refusedAt: number }
export interface QueueNotice { code: 'queue_unavailable' | 'queue_format' | 'queue_purged'; entries: number }
export interface QueueStorage {
    /** Opens the store of one server and one user for `owner`. Deletes the stores of other users of that server that no open owner holds. */
    open(scope: QueueScope, owner: string): Promise<QueueStore>
}
export interface QueueStore {
    readonly mode: 'persistent' | 'memory'
    /** What the open found: a store of another format or of another user that it deleted (only with entries), or no usable storage. */
    readonly notices: readonly QueueNotice[]
    /** False when the platform can delete the store under storage pressure; null when unknown. */
    durable(): Promise<boolean | null>
    load(): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }>
    add(entry: NewEntry): Promise<number>
    markSent(ns: number[], sentUnder: number): Promise<void>
    settle(n: number, refused: RefusedWrite | null): Promise<void>
    dismiss(key: string): Promise<void>
    setLimits(limits: StoredLimits): Promise<void>
    onAdopted(listener: (entries: StoredEntry[]) => void): () => void
    destroy(): Promise<void>
    close(): void
}
// client/src/memory-queue.ts
/** A storage in memory: lost at a reload. Every `connect` that gets the same object shares its stores, as the tabs of one origin share IndexedDB. */
export function memoryQueue(): QueueStorage
```

The contract of each method (the suite proves it for each adapter):

- `add` resolves with `n` when the entry is stored. The numbers of one scope rise with each `add` of any owner and never repeat, also after a `settle` and a new `open`.
- `load` is called one time for each store. It gives this owner's entries and the entries of each owner that is not open (it makes them this owner's), all in `n` order, the refused writes oldest first (by `refusedAt`, then by the order of their `settle`), and the limits or null.
- `markSent` sets `sentUnder` of each named entry whose `sentUnder` is null. A number that is gone is nothing.
- `settle(n, null)` removes the entry. `settle(n, refused)` removes it and adds `refused` in the same step, then removes the oldest refused writes above `MAX_REFUSED`. A number that is gone: only the refused write is added.
- `dismiss` removes one refused write; an unknown key is nothing.
- When an owner's store closes while other stores of the scope are open, one of them gets its entries (they become that owner's) and its `onAdopted` listeners get them in `n` order.
- `destroy` deletes the scope's entries, refused writes and limits, and closes the store.
- After `close()` or `destroy()`, each method of the store rejects with an `Error`.
- A storage failure rejects with an `Error`. No method resolves with an empty result after a failed read.

```ts
// client/tests/faulty-storage.ts
export type StorageOp = 'open' | 'load' | 'add' | 'markSent' | 'settle' | 'dismiss' | 'setLimits' | 'destroy'
export interface Faults {
    /** The operations that started, in order. */
    readonly log: StorageOp[]
    /** An operation of a name in this set rejects with `new Error('storage fault')` and does not change the store. */
    readonly failing: Set<StorageOp>
    /** An operation of a name in this set waits (before it changes the store) until `release`. */
    readonly held: Set<StorageOp>
    /** Lets the first `count` waiting operations go (all when left out), in order. */
    release(count?: number): void
    /** Resolves when an operation of `name` waits. */
    untilHeld(name: StorageOp): Promise<void>
    /** Resolves when `count` operations of `name` have completed since the wrapper was made. */
    untilDone(name: StorageOp, count: number): Promise<void>
    /**
     * The process dies at the `count`-th operation from now (1 is the next one). `before`: that operation does not change the
     * store. `after`: it changes the store and its promise never settles. Every later operation never changes the store and
     * never settles, and the owner of each store that the wrapper opened counts as dead.
     */
    stopAt(count: number, mode: 'before' | 'after'): void
    /** The process dies now: as `stopAt(1, 'before')` for the next operation, and the owners count as dead at once. */
    kill(): void
    /**
     * The owner loses its place and lives on (a page that came back from the back/forward cache after it lost its lock): the
     * inner store closes, so that another open store of the scope adopts its entries, and the wrapper opens a new inner store
     * for the same owner and uses it from now.
     */
    loseOwnership(): Promise<void>
}
export function faulty(inner: QueueStorage): { storage: QueueStorage; faults: Faults }
```

```ts
// client/tests/queue-contract.ts  (no import from vitest or npm)
export interface ContractTools {
    /** A storage over the same data at each call (the same memory object, the same directory, the same origin). */
    storage(): QueueStorage
    /** A server text that no other case of the run uses. */
    server(): string
}
export interface ContractCase { name: string; run(tools: ContractTools): Promise<void> }
export function check(condition: boolean, message: string): asserts condition
export function same(actual: unknown, expected: unknown, message: string): void   // by JSON text
export const CONTRACT: readonly ContractCase[]
```

- [ ] **Step 1: Write the contract cases** (the `name` of each, exactly):
  1. `add gives numbers that grow, and load gives the entries in that order`
  2. `the numbers grow over two open stores of one scope and never repeat after a settle and a new open`
  3. `an entry survives a close and a new open with its key, its ops text, its mutations text, its createdAt and its sentUnder`
  4. `markSent sets sentUnder only where it is null and skips a number that is gone`
  5. `settle removes the entry, and settle of a number that is gone does nothing`
  6. `settle with a refusal removes the entry and adds the refused write, and load gives it`
  7. `the store keeps at most MAX_REFUSED refused writes and drops the oldest` (105 settles with refusals of rising `refusedAt`: `load` gives 100, the first has the `refusedAt` of the sixth)
  8. `dismiss removes one refused write, and dismiss of an unknown key does nothing`
  9. `load gives null limits before the first setLimits and the last limits after`
  10. `load takes the entries of an owner that closed and gives all entries in number order`
  11. `a second open store does not get the entries of an owner that is open`
  12. `when an owner closes, one other open store of the scope gets its entries through onAdopted, in number order`
  13. `two users of one server that are open at the same time do not see the entries of each other`
  14. `open for another user deletes the closed store of the first user and gives the notice queue_purged with the count of its entries`
  15. `open for another user does not delete a store that an open owner holds, and gives no notice`
  16. `open for the same user on another server deletes nothing`
  17. `destroy deletes the entries, the refused writes and the limits, and a new open is empty`
  18. `each method of a store rejects after close`
  19. `a purge of a store with no entry gives no notice`
- [ ] **Step 2: `client/tests/queue-memory.test.ts`**: `describe('the contract, memory', ...)` with one `it(contractCase.name, () => contractCase.run(tools))` for each case, and `the suite has 19 cases` (`expect(CONTRACT).toHaveLength(19)`); `mode is memory, durable is null, and there is no notice`; and the tests of `faulty`: `failing rejects and does not change the store`, `held waits until release, in order`, `stopAt before: the operation does not change the store and never settles`, `stopAt after: the operation changes the store and never settles`, `kill makes the owner dead: a new open gets its entries at load`, `untilDone resolves at the count`, `loseOwnership gives the entries to another open store, and the wrapper's store still takes an add`.
- [ ] **Step 3: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-memory.test.ts'`. Expected: FAIL, `Cannot find module '../src/memory-queue.ts'`.
- [ ] **Step 4: Implement** `queue-storage.ts` (types and the two constants only), `memory-queue.ts` (one `Map` of scopes by `server + '\n' + user`; each scope has `entries`, `refused`, `limits`, `next` and the open stores by owner; the purge at `open` reads the scopes of the same `server`), `faulty-storage.ts`.
- [ ] **Step 5: Run again.** Expected: 19 + 1 + 1 + 7 tests pass. All checks of a client task. **Commit** `feat(client): the queue's storage interface, a memory storage, and its contract suite`.

### Task 8: The SQL adapter

**Files:**
- Create: `client/src/sqlite-queue.ts`, `client/tests/node-sqlite-driver.ts`, `client/tests/queue-sqlite.test.ts`

**Interfaces:**
- Consumes: Task 7's types and `CONTRACT`; fact 22 (Task 2); the facts file row S4.0 (the call form of `op-sqlite`).
- Produces:

```ts
// client/src/sqlite-queue.ts
export type SqlValue = string | number | null
export interface SqlRunner {
    /** Runs one statement. `rows`: the result rows by column name. `insertId`: the row id of an INSERT, else null. */
    run(sql: string, params?: readonly SqlValue[]): Promise<{ rows: Record<string, SqlValue>[]; insertId: number | null }>
}
export interface SqlDatabase extends SqlRunner {
    /** Runs `work` in one transaction (BEGIN IMMEDIATE; COMMIT; ROLLBACK when it throws), and resolves after the commit. */
    transaction<T>(work: (tx: SqlRunner) => Promise<T>): Promise<T>
    close(): Promise<void>
}
export interface SqlDriver {
    /** Opens (and makes) the database file `name` in the app's own data directory. */
    open(name: string): Promise<SqlDatabase>
    /** Deletes the closed database file `name`; a file that is not there is nothing. */
    delete(name: string): Promise<void>
}
/** A queue storage on any SQLite binding. `format` is a test seam (`QUEUE_FORMAT` when left out). */
export function sqlQueue(driver: SqlDriver, format?: number): QueueStorage
/** The `open` of `@op-engineering/op-sqlite`, as far as the queue uses it (the facts file, row S4.0). */
export type OpSqliteOpen = (options: { name: string }) => OpSqliteDb
export interface OpSqliteDb {
    execute(query: string, params?: SqlValue[]): Promise<{ rows: Record<string, unknown>[]; insertId?: number }>
    transaction(work: (tx: { execute: OpSqliteDb['execute'] }) => Promise<void>): Promise<void>
    close(): void
    delete(): void
}
// The form above is the expected one. Row S4.0 of the facts file is the authority: where it differs, write the type from the row and say so in the report.
/** A queue storage on `@op-engineering/op-sqlite`: `sqliteQueue(open)`. */
export function sqliteQueue(open: OpSqliteOpen): QueueStorage
// client/tests/node-sqlite-driver.ts
/** A driver on Node's `node:sqlite` with its files in `directory`. A test tool. */
export function nodeSqliteDriver(directory: string): SqlDriver
```

Rules of the adapter:

- The index file `ferrobase-queue-v<format>-index.sqlite` has `scopes (id INTEGER PRIMARY KEY AUTOINCREMENT, server TEXT NOT NULL, user TEXT NOT NULL, UNIQUE (server, user))`. The file of a scope is `ferrobase-queue-v<format>-<id>.sqlite`. The scope row is written before its file is made; a purge deletes the file and then the row.
- A scope file: `PRAGMA journal_mode = WAL`, `PRAGMA synchronous = FULL`; `entries (n INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, mutations TEXT NOT NULL, created_at INTEGER NOT NULL, sent_under INTEGER, bytes INTEGER NOT NULL)`; `refused (seq INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, code TEXT NOT NULL, message TEXT NOT NULL, created_at INTEGER NOT NULL, refused_at INTEGER NOT NULL)`; `meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)`.
- Every value is a bound parameter. A table name in SQL text is a constant of the code.
- `add`, `markSent`, `settle` and the adoption each run in one `transaction`.
- The storage object knows the owners that are open on it, by scope. `load` takes the entries of each owner that is not open on this object: with one connection (the native case) it takes every entry. When a store closes while another store of the scope is open on the object, that one adopts (contract case 12).
- The purge at `open`: each scope row of the same `server` and another `user` with no open owner on this object: open its file, count its entries, close, `driver.delete`, delete the row; a notice `queue_purged` when the count is above 0.
- The format: for each `v` from 1 below `format`, when the index file of `v` holds scope rows: count the entries of its scope files, delete the files and the index file, and give the notice `queue_format` with the count when it is above 0. (With `QUEUE_FORMAT` 1 the loop has no pass. The test uses the seam.)
- `mode` is `persistent`; `durable()` resolves with `true`.
- `sqliteQueue(open)` is `sqlQueue` of a driver that wraps the `open` of row S4.0: `run` calls `execute` and maps its result; `transaction` calls the binding's `transaction`; `delete` opens the file and calls the binding's `delete`.

- [ ] **Step 1: Tests** in `client/tests/queue-sqlite.test.ts`: `describe('the contract, SQLite', ...)` with one `it` for each case of `CONTRACT` (a new temporary directory for the file, the same driver directory inside one case) and `the suite has 19 cases`; then:
  - `the scope files have WAL and synchronous FULL` (the test opens the scope file with `node:sqlite` after a `close` and reads `PRAGMA journal_mode`: `wal`; and the driver's log of statements holds `PRAGMA synchronous = FULL` for that file).
  - `a store survives a new driver over the same directory` (a new `nodeSqliteDriver(directory)` and a new `sqlQueue`: `load` gives the entries, the refused writes and the limits).
  - `a scope with characters that no file name takes opens` (`server: 'wss://host.example:8443/ws?x=/../a'`).
  - `a store of an older format is deleted and gives the notice queue_format with the count` (`sqlQueue(driver, 1)` adds 3 entries and closes; `sqlQueue(driver, 2).open(...)`: `notices` is `[{ code: 'queue_format', entries: 3 }]`, `load` is empty, and the directory has no file whose name starts with `ferrobase-queue-v1-`).
  - `a statement that fails rejects the method and leaves the store as it was` (a driver wrapper that throws at the second statement of a `settle` with a refusal: the entry is still there and the refused write is not).
  - `sqliteQueue wraps a binding of the form of op-sqlite` (a fake `open` of row S4.0's form on top of `node:sqlite`: contract cases 1, 3 and 6 pass through it).
- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-sqlite.test.ts'`. Expected: FAIL, `Cannot find module '../src/sqlite-queue.ts'`.
- [ ] **Step 3: Implement.** Run again: 19 + 1 + 6 pass. `BURI sh -c 'cd client && pnpm run test:react-native'` passes with the file.
- [ ] **Step 4: All checks. Commit** `feat(client): a queue storage on SQLite through a small driver`.

### Task 9: The IndexedDB adapter

**Files:**
- Create: `client/src/idb-queue.ts`, `client/tests/browser/contract-entry.ts`, `e2e/storage/idb-contract.spec.ts`, `e2e/storage/idb-tabs.spec.ts`

**Interfaces:**
- Consumes: Task 7's types and `CONTRACT`; `memoryQueue` (the fallback); `startStoragePage`; the facts of Tasks 2 and 3.
- Produces:

```ts
// client/src/idb-queue.ts
/** The queue storage of a browser: IndexedDB, with Web Locks for the owners. `format` is a test seam. */
export function indexedDbQueue(options?: { format?: number }): QueueStorage
```

```ts
// client/tests/browser/contract-entry.ts  (the page's global `ferrobaseTest`)
export function runContract(index: number): Promise<{ name: string; ok: boolean; message: string }>
export const contractNames: string[]
// and the helpers that idb-tabs.spec.ts calls, each on one store that the page keeps in a variable:
export function openStore(server: string, user: string, owner: string, format?: number): Promise<{ mode: string; notices: { code: string; entries: number }[] }>
export function loadStore(): Promise<{ keys: string[]; owners: string[] }>
export function addEntry(key: string): Promise<number>
export function adopted(): Promise<string[]>            // resolves at the next onAdopted call, with the keys
export function adoptedSoFar(): string[]
export function settleEntry(n: number): Promise<void>
export function destroyStore(): Promise<void>
export function databaseNames(): Promise<string[]>
```

Rules of the adapter:

- The database of a scope: `ferrobase-queue-v<format>:<server>:<user>`, version 1. Object stores: `entries` (`keyPath: 'n'`, `autoIncrement: true`, an index `owner`), `refused` (`keyPath: 'key'`, an index `refusedAt`; each record also has `at`, the number of a counter in `meta`, for the order of equal times), `meta` (out-of-line keys: `limits`, `refusedCount`).
- Every write transaction is `db.transaction(stores, 'readwrite', { durability: 'strict' })`. A method resolves at `oncomplete` and rejects at `onabort` and `onerror` with the transaction's error. No `get` or cursor error resolves with an empty result.
- `open`: (1) no `indexedDB` global or no `navigator.locks`: resolve with a store of a private `memoryQueue()` for this scope whose `notices` has `{ code: 'queue_unavailable', entries: 0 }` and whose `mode` is `memory`. (2) Take the shared lock `ferrobase-queue:<server>:<user>` and the exclusive lock `ferrobase-queue:<server>:<user>:<owner>`, each held until `close`. (3) The format and the purge: list the databases (`indexedDB.databases()`, or the fallback of fact S2.5). A name `ferrobase-queue-v<other>:<server>:<user>` of the same scope with another format: open it, count `entries` when it has that store, close, `deleteDatabase`; a notice `queue_format` when the count is above 0. A name of the same format and server with another user: ask for its scope lock with `{ mode: 'exclusive', ifAvailable: true }`; with the lock: count, `deleteDatabase`, a notice `queue_purged` when the count is above 0; without it, leave the database. A server text holds `:`; the user id is a ULID (26 characters, no `:`), so the user is the text after the last `:` of the name. (4) Open the own database. (5) Listen on the `BroadcastChannel` `ferrobase-queue:<server>:<user>`, then read `navigator.locks.query()` for the held owner locks of the scope, queue a request for each one that is not this owner's, then post the own owner id on the channel.
- `load`: in one `readwrite` transaction read every entry; for each other owner in them, ask for its lock with `ifAvailable`; a lock that comes is of a dead owner: its entries get this owner (one more transaction) and the lock is released. Give all of this owner's entries in `n` order.
- A queued request for the lock of a living owner (from `query()`, from a channel message, or from `load`) is granted when that owner died: then move its entries to this owner in one transaction and call the `onAdopted` listeners with them (not with an empty list). The requests end with an `AbortController` at `close`.
- `durable()`: `navigator.storage?.persisted?.()` or null.
- `destroy`: close the database, `deleteDatabase`, release the locks.
- `close`: abort the queued requests, close the channel and the database, release the two locks.
- If fact 16 is refuted (Task 3): no queued request; adoption only in `load`.

- [ ] **Step 1: `e2e/storage/idb-contract.spec.ts`.** `beforeAll` starts `startStoragePage('client/tests/browser/contract-entry.ts')`. One Playwright test for each index 0 to 18 (`for (let index = 0; index < 19; index += 1) test(\`contract case ${index + 1}\`, ...)`): a new page, `runContract(index)`, `expect(result, result.message).toMatchObject({ ok: true })`. One more test, `the page has the 19 cases of the contract, with the names of the suite`: `contractNames` has length 19 and its first and last names are those of Task 7's list. In the page, "an owner that closed" is `store.close()`; `tools.storage()` is `indexedDbQueue()`; `tools.server()` is a new text for each call.
- [ ] **Step 2: `e2e/storage/idb-tabs.spec.ts`** (pages are tabs of one context; each wait is a `page.evaluate` of a promise):
  - `a page that closes gives its entries to the page that is open`: A and B open; A adds `k1`, `k2`; `B.adopted()` is started; `A.close()`; the promise gives `['k1', 'k2']`; `B.loadStore()` after a new open in a third page gives nothing for the third (B owns them).
  - `a page that crashes gives its entries to the page that is open` (Chromium only: `chrome://crash`).
  - `a page that starts gets the entries of a page that closed before` (`load` gives them; `adoptedSoFar()` is empty).
  - `two pages that start at the same time: the entries of a dead owner come to one of them, one time`: A adds 3 and closes; B and C are opened and call `openStore` and `loadStore` in one `Promise.all`; the union of the two key lists is the 3 keys, and their total length is 3.
  - `a new page learns of a living owner with no entry, and adopts when that owner adds and closes`: A opens (no entry); B opens; A adds `k1`; A closes; `B.adopted()` gives `['k1']`. (This is the case that `locks.query()` at open exists for.)
  - `an open for another user deletes the closed store of the first user and gives queue_purged with the count`, and `it does not delete the store of a page that is open` (`databaseNames()` proves both).
  - `destroy removes the database of the scope` (`databaseNames()` has it before and not after).
  - `a store of another format is deleted and gives queue_format with the count` (`openStore(..., 0)` adds 2 and the page closes; `openStore(...)` with no format in a new page: the notice with 2; the name with `-v0:` is gone).
  - `a quota error on add rejects the add and keeps the entries that are stored` (Chromium only: `Storage.overrideQuotaForOrigin` with 2 MiB; `addEntry` of entries with 512 KiB of ops text until one rejects; the page's `loadStore` gives every key that resolved, and the rejected key is not in it).
  - `with no navigator.locks the store is in memory mode with the notice queue_unavailable` (the page deletes `Navigator.prototype.locks` with `page.addInitScript` before the bundle runs).
  - `a page that comes back from the back/forward cache`: only when the facts file, row S3.3, says that an engine restores the page and that the lock went to another page. Then: A adds `k1` and navigates to `/other`; B adopts `k1`; `A.goBack()`; in A, `addEntry('k2')` works and `loadStore` state is not asserted; B's `adoptedSoFar()` is `['k1']`. The proof that nothing is applied twice is the write key (Task 14 has the unit test `an entry that two connections hold is sent with one key`). When row S3.3 says that no engine restores such a page, this test is not written, and the facts file says why.
- [ ] **Step 3: Run** `BURI sh -c 'cd e2e && pnpm exec playwright test -c playwright.storage.config.ts idb-contract.spec.ts idb-tabs.spec.ts'`. Expected: FAIL at the bundle: `Could not resolve "../../src/idb-queue.ts"`.
- [ ] **Step 4: Implement** `idb-queue.ts` and the entry. Run again: 20 contract tests and the tab tests pass in the three projects (the two Chromium-only tests run in one).
- [ ] **Step 5:** `pnpm exec tsc --noEmit` in `client/` (the entry is type-checked there). Add to `client/tests/queue-memory.test.ts` the test `the IndexedDB adapter loads with no browser global, and opens in memory mode with the notice queue_unavailable`: it imports `../src/idb-queue.ts`, and `await indexedDbQueue().open(scope, owner)` has `mode === 'memory'` and the notice (Node has no `indexedDB`). It passes in the Node run and in the React Native run.
- [ ] **Step 6: All checks. Commit** `feat(client): a queue storage on IndexedDB with owners by Web Locks`.

**PR group C ends here.**

### Task 10: The queue core

A module with no socket and no TanStack DB: the bookkeeping, the limits, the status, the refused list, the order of storage operations, and the pure rules.

**Files:**
- Create: `client/src/queue.ts`, `client/tests/queue-core.test.ts`

**Interfaces:**
- Consumes: Task 7's types; `FerrobaseError`; `DEFAULT_MAX_FRAME_BYTES` is not imported (the core has its own constant 1 048 576, so that `queue.ts` does not import `connection.ts`).
- Produces:

```ts
// client/src/queue.ts
export const MAX_QUEUE_ENTRIES = 10_000
export const MAX_QUEUE_BYTES = 67_108_864
export const EXPIRY_MARGIN_MS = 3_600_000
export const TRANSIENT_RETRY_DELAYS_MS: readonly number[]   // frozen: 1000, 2000, 5000, 10_000, 30_000, 60_000
export const STALLED_AFTER = 3
export const TRANSIENT_CODES: ReadonlySet<string>            // storage, hook_timeout, server_busy, server_error
export { MAX_REFUSED, QUEUE_FORMAT } from './queue-storage.ts'

export interface QueueStatus { mode: 'persistent' | 'memory'; entries: number; bytes: number; stalled: { key: string; code: string; attempts: number } | null; durable: boolean | null }
export interface WriteQueue {
    status(): QueueStatus
    subscribe(listener: () => void): () => void
    refused(): Promise<RefusedWrite[]>
    onRefused(listener: (refused: RefusedWrite) => void): () => void
    dismiss(key: string): Promise<void>
    discard(key: string): Promise<void>
    whenIdle(): Promise<void>
}
/** One entry as the connection holds it. */
export interface QueueEntry {
    readonly key: string
    readonly ops: string
    readonly mutations: readonly StoredMutation[]
    readonly createdAt: number
    readonly bytes: number
    /** Null until the store gave the number. */
    n: number | null
    sentUnder: number | null
}
export type AnswerKind = 'refusal' | 'transient' | 'rate'
export function answerKind(code: string): AnswerKind
/** True when an entry first sent under `sentUnder` must not be sent again at a `ready` of `readyTime`. */
export function isExpired(sentUnder: number, readyTime: number, retentionSeconds: number): boolean   // !(readyTime < sentUnder + retentionSeconds * 1000 - EXPIRY_MARGIN_MS)
/** The wait before the send after the `attempts`-th transient refusal (1 is the first). */
export function transientDelay(attempts: number): number

export interface QueueDeps { storage: QueueStorage; scope: QueueScope; owner: string; now(): number; report(error: FerrobaseError): void }
export interface QueueHooks {
    /** True when the write of `key` is on the current socket with no answer. */
    onWire(key: string): boolean
    /** Ends the write of `key` in the connection: its promise rejects with `error`. */
    drop(key: string, error: FerrobaseError): void
    /** True when no write of the queue waits for its settlement. */
    settled(): boolean
}
export interface QueueCore {
    readonly api: WriteQueue
    bind(hooks: QueueHooks): void
    /** Opens the store and loads it. The entries in `n` order; null when the open or the load failed (reported one time as `queue_storage`). */
    start(): Promise<QueueEntry[] | null>
    /** The frame limit of the last `ready` that any connection of this scope stored; 1 048 576 before the first. */
    maxFrameBytes(): number
    /** Why a new entry of `bytes` cannot be taken (`queue_full`, or `queue_storage` after a failed start), or null. */
    refusalOf(bytes: number): FerrobaseError | null
    /** A new entry; it counts in the status from now. */
    create(key: string, ops: string, mutations: readonly StoredMutation[]): QueueEntry
    /** Stores the entry. Rejects with `queue_storage` (the entry then leaves the status). */
    store(entry: QueueEntry, sentUnder: number | null): Promise<void>
    markSent(entries: readonly QueueEntry[], sentUnder: number): Promise<void>
    /** Removes the entry from the store; with `refusal`, adds the refused write and calls `onRefused` after the store has it. Never rejects: a failure is reported one time as `queue_storage`. */
    settle(entry: QueueEntry, refusal: { code: string; message: string } | null): Promise<void>
    /** Stores the limits of a `ready` when they differ from the stored ones. */
    limitsFromReady(limits: StoredLimits): void
    setStalled(stalled: QueueStatus['stalled']): void
    onAdopted(listener: (entries: QueueEntry[]) => void): void
    /** The connection calls it when a write of the queue settled: `whenIdle` checks again. */
    poke(): void
    /** Deletes the store, after the storage operations that wait. */
    signOut(): Promise<void>
    /** Ends the owner, after the storage operations that wait. */
    close(): void
}
export function createQueue(deps: QueueDeps): QueueCore
```

Rules:

- Every storage operation of the core goes through one promise chain, so that they run in call order: `open`, `load`, then each `add`, `markSent`, `settle`, `dismiss`, `setLimits` in the order of the calls.
- `bytes` of an entry is `ops.length + mutationsText.length`.
- `status()` gives the same frozen object until a field changes. Before the store is open: `mode: 'persistent'`, `durable: null`, 0 entries. `entries` and `bytes` count each entry from `create` (or from `start` or an adoption) until its `settle` is in the store.
- `refusalOf`: after a failed start, `queue_storage`; when `entries >= MAX_QUEUE_ENTRIES` or `bytes + new > MAX_QUEUE_BYTES`, `queue_full` ("The offline queue holds 10000 writes or 64 MiB; the write was not stored").
- `start`: `storage.open(scope, owner)`; each notice is reported one time as a `FerrobaseError` with the notice's code and the count in the message (`queue_format`: "A stored queue of another format was deleted; <n> writes were lost"; `queue_purged`: "The stored queue of another user was deleted; <n> writes were lost"; `queue_unavailable`: "This platform has no usable storage; the offline queue is in memory and is lost at a reload"); `mode` and `durable()` go into the status; `load`; the entries become `QueueEntry` values (a `mutations` text that does not parse gives no mutations and one `queue_storage` report: "The stored mutations of <n> writes cannot be read; the writes are sent and not shown").
- `settle` with a refusal builds the `RefusedWrite`: `ops` parsed from the entry's text (an empty list when it does not parse), `refusedAt: now()`.
- `discard(key)`: an unknown key resolves; `hooks.onWire(key)` rejects with `discard_refused` ("The write is on the wire; wait for the answer of the server"); else, after the entry's `add` (the chain), `store.settle(n, null)`, then `hooks.drop(key, new FerrobaseError('discarded', 'The app discarded this write before the server took it'))`.
- `whenIdle()` resolves when `entries === 0` and `hooks.settled()`; it checks at each status change and each `poke`.
- A listener that throws does not stop the queue: the error is reported as `handler_failed`.

- [ ] **Step 1: Tests** in `client/tests/queue-core.test.ts` (with `memoryQueue()`, `faulty`, and hooks that the test controls):

| Test name | What it asserts |
|---|---|
| `the constants have the values of the design` | The exact values of the Global Constraints; `TRANSIENT_RETRY_DELAYS_MS` is frozen. |
| `rate_limited is rate; storage, hook_timeout, server_busy and server_error are transient; every other code is a refusal` | `answerKind` of each; "other": `rule_denied`, `invalid_row`, `hook_rejected`, `rejected`, `not_found`, `conflict`, `unknown_collection`, `key_reused`, `invalid_message`, `a_code_of_a_later_server`. |
| `an entry is expired at the limit and not one millisecond before it` | `isExpired(1000, 82_800_999, 86_400)` is false; `isExpired(1000, 82_801_000, 86_400)` is true; with the default 604 800 s the limit is `sentUnder + 601_200_000`. |
| `the transient delays are 1, 2, 5, 10, 30 and then 60 s` | `transientDelay(1..8)` is `[1000, 2000, 5000, 10000, 30000, 60000, 60000, 60000]`. |
| `start gives the stored entries in number order and the status counts them` | Three entries of an owner that closed: `start()` has their keys in order, `status().entries === 3`, `bytes` is the sum. |
| `status gives the same object until something changes, and a new one after` | `status() === status()`; after `create` it is another object; the old one is frozen. |
| `a listener of subscribe runs for each change and not after its end function` | Counts. |
| `the queue is full at 10 000 entries and at 64 MiB` | 10 000 `create` calls: `refusalOf(1)` has the code `queue_full`; a new core with two entries of 33 554 432 characters: `refusalOf(1)` is `queue_full`, and with one such entry `refusalOf(1)` is null. |
| `store resolves after the add of the storage and sets the number` | `faults.held.add('add')`; `store` is pending (`untilHeld('add')`); `entry.n === null`; `release()`; resolved; `entry.n` is a number. |
| `a failed add rejects with queue_storage, the entry leaves the status, and the entries before it stay in the store` | After two good stores, `failing.add('add')`: the third rejects with the code; `status().entries === 2`; a new store's `load` has 2. |
| `the storage operations run in the order of the calls` | With `add` held: `store(a)`, `markSent([a], 5)`, `settle(a, null)` are called; after the release `faults.log` ends with `add, markSent, settle`. |
| `a refusal is in refused() and onRefused runs after the store has it` | `held.add('settle')`: after `settle(entry, { code, message })` the listener did not run; after the release it ran one time with `key`, `code`, `message`, `ops` (parsed), `createdAt`, `refusedAt`; `refused()` has it. |
| `a failed settle is reported one time as queue_storage and does not reject` | `failing.add('settle')`: `settle` resolves; one report; the entry still counts in the status. |
| `dismiss removes the write from refused() and from the store` | A new store's `load` has no refused write. |
| `a failed load: start gives null, one queue_storage report, every refusalOf is queue_storage, and the store is not written` | `failing.add('load')`; `faults.log` is `open, load` and nothing after a `create` attempt. |
| `each notice of the store is reported one time with its count` | A stub storage whose store has three notices. |
| `mode and durable come from the store` | A stub with `mode: 'memory'`, `durable()` false: the status has them after `start`, and a subscribe listener ran. |
| `mutations text that does not parse gives an entry with no mutation and one report` | A stored entry with `mutations: '{'`. |
| `whenIdle resolves at once with no entry` / `whenIdle waits for the last settle in the store and for the connection's writes` | With `settle` held it is pending; after the release and with `settled()` false it is pending; after `poke()` with `settled()` true it resolves. |
| `discard of an entry on the wire rejects with discard_refused and changes nothing` | `onWire` true. |
| `discard removes the entry and drops the write with discarded` | `drop` got the key and the code; the store has no entry. |
| `discard and dismiss of an unknown key resolve` | — |
| `signOut destroys the store after the operations that wait` / `close ends the owner after the operations that wait` | With `add` held: `signOut()`; after the release `faults.log` ends with `add, destroy`. For `close`: a second store of the scope adopts the entry (its `onAdopted` ran). |
| `a listener that throws is reported as handler_failed and the next listener runs` | — |

- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-core.test.ts'`. Expected: FAIL, `Cannot find module '../src/queue.ts'`.
- [ ] **Step 3: Implement. Run again:** all pass. All checks of a client task.
- [ ] **Step 4: Commit** `feat(client): the core of the offline queue: entries, limits, status, refused writes`.

### Task 11: A write goes through the queue: stored, then sent, in order

**Files:**
- Create: `client/tests/queue-write.test.ts`
- Modify: `client/src/connection.ts`

**Interfaces:**
- Consumes: `createQueue`, `QueueCore`, `QueueEntry` (Task 10); `readyTime` (Task 5); `faulty`, `memoryQueue` (Task 7); `fakeSockets`, `ready`, `READY_TIME`.
- Produces:

```ts
// connection.ts
export interface ConnectOptions {
    /** Not public yet. The storage of the offline write queue. Left out: no queue, a write waits `MAX_WRITE_WAIT_MS`. */
    queue?: QueueStorage
}
export interface WriteOptions {
    /** The mutations of the TanStack DB transaction that made the ops: the queue keeps them to show the change again. Set by the collection adapter. */
    mutations?: readonly StoredMutation[]
}
export interface Connection {
    /** The offline write queue; absent when `connect` got no `queue`. */
    readonly queue?: WriteQueue
}
/** A stored write that the connection loaded or adopted and that has no answer yet. */
export interface RestoredWrite { key: string; mutations: readonly StoredMutation[]; createdAt: number; settled: Promise<void> }
export interface RestoredWrites { list(): RestoredWrite[]; subscribe(listener: (write: RestoredWrite) => void): () => void }
/** The restored writes of a connection that `connect` made with a queue; undefined for any other connection. Not exported from the package. */
export function restoredWritesOf(connection: Connection): RestoredWrites | undefined
```

- `PendingWrite` gets `entry: QueueEntry | null` (null with no queue), `stored: boolean` (true with no queue; with a queue true after `store` resolved) and `sentOn: number` (the number of the socket on which it was last put in the send queue; 0 for none). The connection counts its sockets in `epoch` (1 for the first).

Rules (with `options.queue`; with none, the code paths of today do not change):

- `connect` makes the core with `scope: { server: options.url, user: options.userId }`, `owner: newWriteKey()`, the connection's `now` and `report`, and calls `core.start()` at once. Until `start` settles, a call of `write` is kept in a list `beforeLoad` in call order (its promise is returned at once) and runs after the loaded entries are in `writes`. So the loaded entries are before every write of the app.
- A loaded entry becomes a `PendingWrite` with `stored: true`, `firstSentAt: entry.sentUnder === null ? null : entry.createdAt` (so that its first send on this connection counts as a repeat when another connection sent it), no timer, and a deferred whose promise is the `settled` of its `RestoredWrite`. `settled` gets a `.catch(() => {})` of its own, so that a refusal with no listener is not an unhandled rejection.
- `write(ops, options)`: the checks of today (`checkWriteOps`, the permanent failure, `stopped`); `opsText = JSON.stringify(ops)`; the frame-size check against `core.maxFrameBytes()` (reject with `frame_too_large`, nothing stored); `core.refusalOf(bytes)` (reject, nothing stored); `core.create(newWriteKey(), opsText, options?.mutations ?? [])`; a `PendingWrite` with no timer, in `writes`; `core.store(entry, isReady ? readyTime : null)`; when it resolves: `stored = true`, `drain()`; when it rejects: the write leaves `writes` and rejects with the error (`queue_storage`).
- The `write` frame of an entry is built from the stored text: `'{"t":"write","id":' + JSON.stringify(wireId) + ',"key":"' + key + '","ops":' + entry.ops + '}'`.
- `drain()` replaces the loop at `ready` that sends the writes with no answer, and runs at `ready` (after the subscriptions and the aggregates), after each `store` and after each `markSent`. It does nothing unless the socket is ready and the load is done, and nothing while a `markSent` of this socket is in flight. It goes through `writes` in order and takes each write with an entry, with `seq === null` and `sentOn !== epoch`: (a) a write that is not `stored` ends the pass (the later writes wait: order); (b) a write whose `entry.sentUnder` is null: collect it and every later stored write with a null `sentUnder`, call `core.markSent(them, readyTime)` one time, end the pass; when it resolves and `epoch` is the same, set their `sentUnder` and run `drain()` again; (c) else `sendWrite`, `sentOn = epoch`.
- `ok`: `core.settle(entry, null)` at once; the rest as today (`seq`, the carried rule for a repeat, `settleWrites`).
- A failed answer stays on the code path of today in this task (Task 12 owns it).
- `connection.queue` is `core.api`. `core.bind({ onWire: key => the write of the key is in `unanswered`, drop: (key, error) => the write leaves `writes` and rejects, settled: () => no write with an entry is in `writes` })`. Each time a write with an entry leaves `writes`: `core.poke()`.
- The wait limit: a write with an entry has no timer. `lapse` never runs for it.

- [ ] **Step 1: Tests** in `client/tests/queue-write.test.ts` (fake sockets; `vi.useFakeTimers()`; a helper `opened(storage, user = 'alice')` that gives `{ connection, sockets, faults }`; a helper `online(socket, time = READY_TIME)` that fires `open` and gives `ready(0, 'a'.repeat(32), false, LIMITS, time)`; `insert(name)` as in `write-retry.test.ts`):

```ts
it('a write is stored before it is sent', async () => {
    const { connection, sockets, faults } = opened(memoryQueue())
    await faults.untilDone('load', 1)
    online(sockets[0])
    faults.held.add('add')
    const done = connection.write(insert('n1'))
    await faults.untilHeld('add')
    expect(sockets[0].frames().filter((frame) => frame.t === 'write')).toHaveLength(0)
    faults.release()
    const frame = await sockets[0].sentFrame((sent) => sent.t === 'write')
    expect(frame.key).toMatch(/^[0-9a-f]{32}$/)
    sockets[0].receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
    sockets[0].receive({ t: 'commit', seq: 1 })
    await done
})
```

| Test name | What it asserts |
|---|---|
| `the add of a write made on a ready socket carries the time of that ready as sentUnder` | A recording storage: the `NewEntry` has `sentUnder === READY_TIME`; `faults.log` has no `markSent`. |
| `a write with no socket is stored, has no wait limit, and goes out after ready` | The write is made before `open`; `vi.advanceTimersByTime(MAX_WRITE_WAIT_MS * 100)`; the promise is pending (a `Promise.race` with a resolved marker); `online`; the log has `markSent` before the frame is on the socket (`untilDone('markSent', 1)`, then `sentFrame`); the store's entry has `sentUnder === READY_TIME`. |
| `the key and the ops text are the same on the first send, on a resend after a close, and on a send by a new connection over the same storage` | Three frames: socket 1; socket 2 of the same connection after `fireClose()` and the reconnect timer; then `faults.kill()`, a new `opened(sameInner)`: its frame. `key` equal, and `JSON.stringify(frame.ops)` equal to the stored text. |
| `50 writes over two collections made with the socket closed arrive in creation order` | 50 writes that alternate `notes/notes` and `notes/authors`; after `online` the 50 `write` frames have the ops in the order of the calls, with one `markSent` of 50 numbers. |
| `the loaded entries go out before a write that the app made before the load ended` | A storage with 2 entries of a dead owner; `held.add('load')`; `connection.write(insert('n3'))`; `online`; no write frame; `release()`; the frames have the 2 loaded keys, then n3. |
| `a write made after the start goes after the loaded entries` | The same with no hold. |
| `ok removes the entry from the store at once, and the promise resolves at the commit` | After `writeResult` and before `commit`: `untilDone('settle', 1)`, the store has no entry, the promise is pending; after `commit` it resolves; `whenIdle()` resolves. |
| `an entry that another connection sent before gets its stored answer and settles after the resumed snapshots` | A loaded entry with `sentUnder` set; a subscription is live; `ready` with `seq: 7`; the answer `ok` with `seq: 3`: `settled` is pending until the `snapshot` of the subscription, then resolved. |
| `an ok whose number is the number of ready settles at once` | A new write on a socket whose `ready` had `seq: 9`; the answer `ok` with `seq: 9`: resolved with no `commit` frame. |
| `a write larger than the frame limit rejects with frame_too_large and is not stored` | `faults.log` has no `add`; then a small write is sent (positive control). |
| `write 10 001 rejects with queue_full and is not stored` | 10 000 writes with no socket (the storage is a stub whose `add` resolves with a counter); the next rejects with the code; `status().entries === 10_000`. |
| `connection.queue is absent with no queue option, and a write then waits 60 s as before` | `connection.queue === undefined`; after `MAX_WRITE_WAIT_MS` the write rejects with `offline`. |
| `the status counts an entry from the write until its answer is in the store` | 0, 1 after `write`, 0 after the `ok` and `untilDone('settle', 1)`. |
| `restoredWritesOf lists the loaded entries with no answer, and its subscribers get an adopted entry` | The list has the 2 keys with their mutations; it is empty after their `ok`. |

  **Crash points** (Review Focus 1), one test for each row, by a loop over a table:

```ts
// One write on a ready socket; the storage operations of its life are: add, settle. With no socket at the write: add, markSent, settle.
const POINTS = [
    { name: 'before the add', online: true, stop: [1, 'before'], firstSends: false, secondSends: false },
    { name: 'after the add, before the frame', online: true, stop: [1, 'after'], firstSends: false, secondSends: true },
    { name: 'after the frame, before the answer', online: true, stop: [2, 'before'], answer: false, firstSends: true, secondSends: true },
    { name: 'after the answer, before the removal', online: true, stop: [2, 'before'], answer: true, firstSends: true, secondSends: true },
    { name: 'after the removal', online: true, stop: [2, 'after'], answer: true, firstSends: true, secondSends: false },
    { name: 'offline: after the add', online: false, stop: [1, 'after'], firstSends: false, secondSends: true },
    { name: 'offline, then ready: before markSent', online: false, stop: [2, 'before'], firstSends: false, secondSends: true },
    { name: 'offline, then ready: after markSent, before the frame', online: false, stop: [2, 'after'], firstSends: false, secondSends: true },
] as const
```

  Each test: `await faults.untilDone('load', 1)` (so that the count of `stopAt` starts at the write's `add`), `faults.stopAt(...)`, the write, the events of the row, then `faults.kill()` and a second connection over the same inner storage with a new `faulty`. It asserts: the first connection sent a `write` frame exactly when `firstSends`; the second sends a `write` frame exactly when `secondSends` (the wait is `sentFrame`; for "does not send", the second connection makes its own write `n2` and the test waits for that frame and asserts that it is the only one); when both sent, the two keys are equal; the second connection never sends a key that the first did not make. In the row "after the frame, before the answer" with `secondSends`, the stored `sentUnder` is not null.

- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-write.test.ts'`. Expected: FAIL: `connection.queue` is undefined in the first test (`Cannot read properties of undefined`), because `connect` ignores `queue`.
- [ ] **Step 3: Implement. Run again**, then the whole client suite (the tests of 2a must pass unchanged: no queue, no change).
- [ ] **Step 4: All checks. Commit** `feat(client): a write with a queue is stored before it is sent and has no wait limit`.

### Task 12: The server's refusals, the age rule and the refused list

**Files:**
- Create: `client/tests/queue-answers.test.ts`
- Modify: `client/src/connection.ts`

**Interfaces:**
- Consumes: `answerKind`, `isExpired`, `QueueCore.settle` (Task 10); `readyTime`; the limits of `ready` (`writeKeyRetentionSeconds`, `maxFrameBytes`).
- Produces: in `connection.ts`, one function `refuseQueued(wireId: string, write: PendingWrite, code: string, message: string): void`: the write leaves `writes` and `unanswered`; `core.settle(entry, { code, message })`; the promise rejects with `new FerrobaseError(code, message)`; `core.poke()`; `flushOutbox()`.

Rules (for a write with an entry):

- A failed `writeResult`, and an `error` frame with the write's id: `answerKind(code)`. `refusal` → `refuseQueued`. `rate` → the branch of today. `transient` → the `rate` branch in this task (Task 13 replaces it).
- At each `ready`, before `drain()`: `core.limitsFromReady({ maxFrameBytes, writeKeyRetentionSeconds })`; then each stored write with `seq === null` and `entry.sentUnder !== null` for which `isExpired(entry.sentUnder, readyTime, limits.writeKeyRetentionSeconds)` is true → `refuseQueued(..., 'unknown_outcome', 'The server no longer keeps the key of this write; the write was sent before and may or may not be stored')`. It is not sent.
- `sendWrite` of a frame that is larger than the limit of this `ready` → `refuseQueued(..., 'frame_too_large', <the message of frameTooLarge('write')>)`.
- A close 1009 (`failRefusedFrame`) whose first unanswered frame is a write with an entry → `refuseQueued(..., 'frame_too_large', ...)`.
- `key_reused` is a refusal as any other. No code path makes a new key for an entry.

- [ ] **Step 1: Tests** in `client/tests/queue-answers.test.ts` (fake sockets, `memoryQueue`, `faulty`):

| Test name | What it asserts |
|---|---|
| `it.each(['rule_denied', 'invalid_row', 'hook_rejected', 'rejected', 'not_found', 'conflict', 'unknown_collection', 'key_reused'])('%s is a refusal: the entry goes, the refused list has it, the promise rejects')` | After the failed `writeResult`: the promise rejects with the code and the message; `untilDone('settle', 1)`; the store has no entry and one refused write (code, message, key, parsed ops); `onRefused` ran one time; `status().entries === 0`. Then `fireClose()`, the reconnect, a new `ready`, and a second write `n2`: the new socket's only `write` frame is n2 (the refused key is not sent again). |
| `the entries after a refused entry are sent and decided on their own` | Three writes offline; after `ready` three frames; the first gets `conflict`, the second `ok`, the third `not_found`: the second resolves at its commit, the refused list has the first and the third, in that order. |
| `a refusal of a loaded entry is in refused() though no code holds its promise` | A stored entry of a dead owner; after its `not_found`: `await connection.queue.refused()` has it (the positive event). The test has a `process.on('unhandledRejection')` listener for its run; after `await connection.queue.whenIdle()` the listener got nothing. |
| `an entry that was sent and whose key is past the retention is not sent and ends as unknown_outcome` | A stored entry with `sentUnder: 1000`; `ready` with `time: 1000 + 604_800_000 - 3_600_000`: no frame with its key; a refused write with `unknown_outcome`; a second write is sent (positive control). |
| `an entry one millisecond below the limit is sent` | `time` one less: the frame has the key. |
| `an entry that was never sent is sent at any age` | `sentUnder: null`, `createdAt: 0`, `ready` with `time: READY_TIME + 10 * 365 * 86_400_000`: `markSent` with that time, then the frame. |
| `the age rule reads the retention of the current ready` | Limits with `writeKeyRetentionSeconds: 86_400`: the limit is `sentUnder + 82_800_000`. |
| `an entry that is larger than the frame limit of the new ready is refused with frame_too_large` | A stored entry of 2000 characters; `ready` with `maxFrameBytes: 1000`. |
| `a close 1009 refuses the first entry on the wire with frame_too_large and sends the others again` | Two frames with no answer; `fireClose(1009)`: the refused list has the first; the second is sent on the next socket with its key. |
| `an error frame with the id of a write is decided by the same rule` | `{ t: 'error', code: 'invalid_message', id }` → a refusal. |
| `a transient code does not refuse the entry` | `storage`: the store still has the entry, the refused list is empty, the promise is pending, and the key goes out again after `RATE_RETRY_MS` (the full rule is Task 13's). |
| `the stored limits of a ready are the frame limit of the next start` | `ready` with `maxFrameBytes: 5000`; `faults.kill()`; a new connection with no socket yet: a write of 6000 characters rejects with `frame_too_large`. |
| `dismiss removes a refused write for the next start too` | — |

- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-answers.test.ts'`. Expected: FAIL in the first test: the store still has the entry (`expected 1 to be 0`), because Task 11 left the old branch.
- [ ] **Step 3: Implement. Run again**, then the whole client suite.
- [ ] **Step 4: All checks. Commit** `feat(client): a refused write leaves the queue and is kept for the app; an old sent entry is not sent again`.

### Task 13: Transient refusals: retry, `stalled`, `discard`, and the overtaken rule

**Files:**
- Create: `client/tests/queue-transient.test.ts`
- Modify: `client/src/connection.ts`

**Interfaces:**
- Consumes: `answerKind`, `transientDelay`, `STALLED_AFTER`, `QueueCore.setStalled`, `WriteQueue.discard` and the hooks `onWire` and `drop` (Task 10); `refuseQueued` (Task 12).
- Produces: `PendingWrite.refusedForRate` is renamed `heldBack` (the server did not run the write, by `rate_limited` or by a transient code: it waits to be sent again, and the later writes wait behind it); `PendingWrite.transient: { code: string; attempts: number } | null`.

- [ ] **Step 1: Read** `connection.ts` for `server_busy`: `grep -n "server_busy\|hook_timeout" /Users/nas/code/ferrobase-2c/client/src/connection.ts`. No match: a write with no entry rejects with a transient code at once, as today; the test of that is `with no queue, storage rejects the write at once`. A match (3a merged): the retry of a write with no entry stays as it is, and that test is not written; record which case in the report.

Rules (for a write with an entry):

- A transient code: `heldBack = true`, `retryDue = false`, `transient = { code, attempts: (transient?.attempts ?? 0) + 1 }`; a timer of `transientDelay(attempts)` (in `retryTimers`, as `afterRateRetry`), then `retryDue = true` and `resendRefusedWrites()`. When `attempts >= STALLED_AFTER`: `core.setStalled({ key, code, attempts })`.
- `rate_limited`: as today (`RATE_RETRY_MS`); it does not count an attempt and does not set `stalled`.
- Any other answer to that write, its discard, and a close of the socket clear `stalled` (`core.setStalled(null)`). A close keeps `transient.attempts`; the next `ready` sends every entry in order at once (the rule of 2a), and the next transient refusal counts on.
- **Overtaken:** `rejectOvertakenWrites(applied)` for a held-back write with an entry calls `refuseQueued` with the code of its wait (`transient.code`, or `rate_limited`) and the message "The server did not run this write, and a later write was applied first; this write was not stored".
- `discard` works through the hooks of Task 11: `onWire` is true only for a write in `unanswered`; a held-back write and a write that waits for the socket can be discarded. After `drop`, `resendRefusedWrites()` and `flushOutbox()` run, so that the entries behind it go.

- [ ] **Step 2: Tests** in `client/tests/queue-transient.test.ts` (fake timers; a helper `refuse(socket, frame, code)` gives the failed `writeResult`):

| Test name | What it asserts |
|---|---|
| `it.each(['storage', 'hook_timeout', 'server_busy', 'server_error'])('%s keeps the entry and sends it again with the same key')` | After the refusal: the store has the entry, the promise is pending, the refused list is empty; after 1000 ms a second frame with the same key and the same ops text. |
| `the waits are 1, 2, 5, 10, 30, 60 and 60 s` | Seven refusals of `storage`. Before each resend: `vi.advanceTimersByTime(delay - 1)` and the count of `write` frames did not change; `vi.advanceTimersByTime(1)` and the count is one more. |
| `the later entries wait behind an entry that waits` | Write A gets `storage`; write B is made: no frame of B until A went out again and got `ok`; then B's frame. |
| `stalled is set at the third refusal with the key, the code and the count, and a subscriber is told` | After two refusals `status().stalled` is null; after the third it is `{ key, code: 'storage', attempts: 3 }`; after the fourth `attempts: 4`. |
| `an ok clears stalled` / `a refusal clears stalled` / `a close clears stalled and keeps the count` | After the close and a new `ready` the entry goes out at once; its next `storage` gives `attempts: 4` and `stalled` again. |
| `discard removes a stalled entry, its promise rejects with discarded, and the queue goes on` | The store has no entry; B's frame goes out with no timer step; `stalled` is null. |
| `discard of an entry on the wire rejects with discard_refused and the entry stays` | Then its `ok` resolves it (positive control). |
| `discard of an entry that waits for the socket removes it before it is ever sent` | Offline; after `ready` only the other write's frame. |
| `rate_limited: again after 1 s, no count, no stalled` | Five `rate_limited` answers: `stalled` is null. |
| `an entry that waits while a later entry is applied ends as a refusal with its code` | A and B are on the wire; A gets `storage`, then B gets `ok`: A's promise rejects with `storage`; the refused list has A; A's key is never sent again (a third write C is sent: the only new frame). The same with `rate_limited`. |
| `an entry that waits while a later entry is refused is sent again` | A gets `storage`, B gets `not_found`: after 1000 ms A's key goes out again. |
| `with no queue, storage rejects the write at once` | Only in the case "no match" of Step 1. |

- [ ] **Step 3: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-transient.test.ts'`. Expected: FAIL in `the waits are ...` at the second step (`RATE_RETRY_MS` doubles by the old rule or stays 1000) and in the `stalled` tests (`expected null`).
- [ ] **Step 4: Implement. Run again**, then the whole client suite (`write-retry.test.ts` and `pacing.test.ts` cover the rename).
- [ ] **Step 5: All checks. Commit** `feat(client): a transient refusal keeps the entry, retries on a schedule, and reports a stalled queue`.

### Task 14: The life of the store: close, sign-out, a change of user, a failed store, adopted entries

**Files:**
- Create: `client/tests/queue-lifecycle.test.ts`
- Modify: `client/src/connection.ts`

**Interfaces:**
- Consumes: `QueueCore.signOut`, `close`, `onAdopted`, `start` (Task 10); `Faults.kill` (Task 7).
- Produces:

```ts
export interface Connection {
    /**
     * Closes the connection and deletes the stored queue of this user: the entries, the refused writes and the limits.
     * Each write with no answer rejects with `signed_out`. With no queue it is `close()`. Read `queue.status().entries` first.
     * Optional, so that a wrapper of a connection can leave it out.
     */
    signOut?(): Promise<void>
}
```

Rules:

- `close()` with a queue: each write with an entry and `seq === null` rejects with `new FerrobaseError('closed', 'The connection was closed; the write stays in the queue for the next connection')`; a write that the server answered `ok` resolves, as today; then `core.close()`. Nothing is removed from the store.
- `signOut()`: as `close()`, but the code is `signed_out` ("The user signed out before the server answered; the write was deleted"), and then `await core.signOut()`. A second call resolves.
- `failPermanently` with a queue: a write with an entry and `seq === null` stays in `writes` with its promise pending. The error is reported one time. A new `write` rejects with the permanent error (as today). `signOut()` after it deletes the store and rejects them with `signed_out`.
- A failed start (`core.start()` gives null): the writes of `beforeLoad` and each later write reject with `queue_storage` (from `refusalOf`); no `write` frame is ever sent by this connection; subscriptions work.
- `core.onAdopted(entries)`: each entry becomes a `PendingWrite` at the end of `writes` (as a loaded entry), its `RestoredWrite` goes to the subscribers of `restoredWritesOf`, and `drain()` runs.

- [ ] **Step 1: Tests** in `client/tests/queue-lifecycle.test.ts`:

| Test name | What it asserts |
|---|---|
| `close rejects the writes with no answer with closed and keeps them in the store` | One write on the wire and one that waits: both reject with `closed`; a new connection of the same user over the same storage sends both keys in order. |
| `close resolves a write that the server answered ok` | — |
| `signOut rejects the writes with signed_out and deletes the store` | Before: the storage (opened by the test with another owner after the sign-out) — first `status().entries === 2` on the connection; after `await signOut()`: a new open of the scope loads no entry, no refused write and null limits; `faults.log` ends with `destroy`. |
| `signOut with an entry on the wire: the entry is not sent again by a later connection` | A new connection of the user sends only its own write. |
| `signOut with no queue closes the connection and resolves` | `status() === 'closed'`. |
| `unsupported_protocol keeps the entries and their promises, reports one time, and refuses a new write` | After the error frame and the close 4001: the store has the 2 entries; the two promises are pending; `connection.write` rejects with `unsupported_protocol`; one report. A new connection (a new app version) sends both keys. The same test with `unknown_user`. |
| `signOut after unknown_user deletes the store` | — |
| `a connect for another user deletes the store of the first user and reports queue_purged with the count` | Alice's connection has 2 entries and is killed (`faults.kill()`); bob's connection over the same inner storage: one report with the code and "2" in the message; bob's socket never carries a frame with one of alice's keys (bob makes a write: the only `write` frame); a new open for alice is empty. |
| `a connect for another user does not delete the store of a connection that is open` | Alice's connection is open: after bob's start, alice's write still goes out with its key, and bob got no report. |
| `a failed load is reported one time, every write rejects with queue_storage, and no write frame is sent` | `failing.add('load')`; a subscription still gets its `sub` frame (positive control); the stored entries are still there for a later connection that loads without the fault. |
| `a failed add rejects that write with queue_storage; the entries before it stay and are sent` | `failing.add('add')` after one good write. |
| `the notice queue_unavailable is reported one time and the status says memory` | A stub storage whose store has the notice and `mode: 'memory'`. |
| `two connections on one storage each send their own entries` | Two connections of alice, both offline, two writes each; after both are ready, each socket carries only its own two keys. |
| `when a connection dies, the other one adopts its entries and sends them with the same keys` | A is killed with 2 entries (both offline before); B is ready: B's socket carries A's two keys after its own; `B.queue.status().entries` counted them; `restoredWritesOf(B)` gave them to a subscriber. |
| `an entry that two connections hold is sent with one key` | The case of a page that came back from the back/forward cache. A and B are open and offline; A makes one write; `await faultsOfA.loseOwnership()`: B adopts the entry while A's connection still holds its write. Both become ready. Both sockets carry the key, and no other key is on either socket. Each gets `ok` with the same number (the test's fake server answers the second with the stored number). A's promise resolves; `A.queue.whenIdle()` and `B.queue.whenIdle()` resolve (the `settle` of a number that is gone is nothing); the storage has no entry. |

- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-lifecycle.test.ts'`. Expected: FAIL in the first test: the writes reject with `unknown_outcome` and `offline` (the old codes), not `closed`.
- [ ] **Step 3: Implement. Run again**, then the whole client suite.
- [ ] **Step 4: All checks. Commit** `feat(client): close keeps the queue, sign-out deletes it, and a connection adopts the entries of one that died`.

### Task 15: The mutations of an entry, `writeMutations`, and the restore

**Files:**
- Create: `client/src/restore.ts`, `client/tests/queue-restore.test.ts`
- Modify: `client/src/collection.ts`, `registry.ts`, `registered.ts`, `connection.ts` (only if `restoredWritesOf` needs a change: then STOP and report first); `client/tests/queue-facts.test.ts`; delete `client/tests/restore-probe.ts`

**Interfaces:**
- Consumes: the facts of Task 1; `restoredWritesOf`, `RestoredWrite`, `WriteOptions.mutations` (Task 11); `registryOf`, `FiledTarget`.
- Produces:

```ts
// collection.ts
/** What `writeMutations` and the restore need of an adapter: in the config as `utils.ferrobase`. */
export interface AdapterInfo { connection: Connection; address: string; definition: CompiledCollection; jsonFields: ReadonlySet<string> }
/**
 * A mutation function for `createTransaction`: it sends the mutations of all Ferrobase collections of the transaction as one
 * batch, in the order of the mutations, and gives the queue what it needs to show them again after a restart.
 */
export function writeMutations(connection: Connection): (params: { transaction: { mutations: readonly MutationLike[] } }) => Promise<void>
// MutationLike gets `original: object` and `collection: { utils: Record<string, unknown> }`.
// adapterConfig adds `utils: { ferrobase: info }` to the config that it returns.
export function storedMutation(address: string, mutation: MutationLike): StoredMutation
// registry.ts: FiledTarget gets
    /** The TanStack DB collection of the target, for the restore. */
    collection?(): Collection
// restore.ts
/** Shows `mutations` on `collection` as one transaction in the state `persisting` that settles as `settled` does (Task 1's probe). */
export function showRestored(collection: Collection, mutations: readonly StoredMutation[], settled: Promise<void>, id: string): Transaction
/** Shows each restored write of the connection on the registered collections, now and when a collection registers later. */
export function createRestorer(writes: RestoredWrites, target: (address: string) => Collection | undefined): { registered(address: string): void; stop(): void }
```

Rules:

- `storedMutation`: `collection` is the address, `key` is `String(mutation.key)`; `modified`, `original` and `changes` are copies without the keys that start with `$` and without `undefined` values (`_version` stays: the screen shows the row as it was).
- `persist` (the handler of `onInsert`, `onUpdate`, `onDelete`) passes `mutations: transaction.mutations.map(m => storedMutation(address, m))` in the `WriteOptions`.
- `writeMutations`: for each mutation read `mutation.collection.utils.ferrobase` (or the fallback of fact S1.12). A mutation with no info, or with the info of another connection, rejects with `new FerrobaseError('unregistered_collection', 'writeMutations got a mutation of a collection that is not a Ferrobase collection of this connection')` and sends nothing. Else: the ops of each mutation by `toWriteOps` of its own address, in mutation order; for the ops of each collection, `checkOps` with its definition and `checkWriteOps` with its own `jsonFields` (a problem rejects and sends nothing); no op: resolve; then `connection.write(ops, { jsonFields: union, mutations })`, where `union` is the union of the `jsonFields` of the transaction's collections (the exact check for each collection ran before; the connection's own check with the union cannot refuse what they passed).
- `registryOf(connection)` makes one restorer for the connection when `restoredWritesOf(connection)` is defined, with `target: address => targets.get(address)?.collection?.()`. `register` calls `restorer.registered(address)` after it stored the target.
- The restorer: for each restored write (those of `list()` at its creation, and each one that `subscribe` gives): group its mutations by address; for each address with a registered collection, `showRestored` (one transaction for each write and collection, with the id `restored-<key>-<address>`); the addresses with no collection wait in a map by address, and `registered(address)` shows them if the write's `settled` is still pending. A write with no mutation is nothing.
- `registered.ts` gives `collection: () => made$() as unknown as Collection` (the one permitted cast).

- [ ] **Step 1: Tests** in `client/tests/queue-restore.test.ts` (the real server, one `FrameGate` for each connection, `memoryQueue` with `faulty`; the user alice; bob with no gate reads the server's rows through a live query; every wait is `untilChanged`, `whenIdle()` or a gate event):

| Test name | What it asserts |
|---|---|
| `the handler gives the queue the mutations of its transaction` | With the frames held, `notes.insert(row)` and then `notes.update(id, ...)`: the two stored entries have a `mutations` text whose parsed form is `[{ collection: 'notes/notes', type: 'insert', key, modified, original: {}, changes }]` and the update's with `original` (the row before) and `changes` (one field). No key starts with `$`. |
| `after a restart the stored insert, update and delete show before any frame comes` | Bob made the notes B and C before. Connection 1: its gate releases frames until the snapshot of the query is in (B and C are in the collection), then `gate.drop()` and the gate holds every later frame, so the connection is never ready again. Alice inserts A, changes the title of B and deletes C. `faults.kill()`, `connection.close()`. Connection 2 over the same storage, with a new gate that holds every frame: the live query of all notes has A, has B with the new title (the stored update is an upsert of its `modified` row), and has no C; `gate.delivered` is empty. |
| `after the release each restored write is applied one time and no optimistic state is left` | The same, then `gate.releaseAll()` and `await connection.queue.whenIdle()`: bob's query has A, B with the new title and no C; alice's collection equals bob's by id and title; `optimisticUpserts.size` and `optimisticDeletes.size` of alice's collection are 0; the gate's log has exactly three `write` frames. |
| `a restored write that the server refuses leaves the screen and is in the refused list` | A stored update of a note that bob deletes before the release: after `whenIdle()` the note is not in alice's query and `refused()` has one write with `not_found`. |
| `a collection that registers after the load gets its restored entries` | Connection 2 is made; `whenIdle` is not awaited; the collection is created after `faults.untilDone('load', 1)`: its query has the restored insert. |
| `a transaction of writeMutations over two collections is one entry, one frame, and shows again in both` | `createTransaction({ mutationFn: writeMutations(connection) })` with an insert into `authors` and one into `notes` that names the author: the store has one entry; after a restart both rows show; after the release the gate's log has one `write` frame with two ops in that order; bob's join shows the note with the author's name. |
| `writeMutations rejects a mutation of a collection of another connection and sends nothing` | The code `unregistered_collection`; the store has no entry. |
| `a direct connection.write is stored and sent, and is not shown after a restart` | The row comes only with the server's frames. |
| `an entry of a collection that the app does not register is sent and not shown` | A stored entry with a mutation of the address `notes/authors` while only `notes` is registered: `whenIdle()` resolves after the release, and bob sees the author row. |
| `the app can change a restored row, and both writes arrive in order` | After a restart with a stored insert of A: `notes.update(A, ...)`; after the release the log has the insert's key before the update's; bob sees the new title. |
| `an adopted entry shows in the connection that adopts it` | Two connections of alice on one storage; A inserts a note offline and is killed; B's query (frames held) gets the row. |
| `the facts of Task 1 hold with showRestored` | `client/tests/queue-facts.test.ts` imports `showRestored` from `../src/restore.ts` in place of the probe (a small adapter in the test maps a `ProbeMutation` to a `StoredMutation`). |

- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-restore.test.ts'`. Expected: FAIL in the first test: the stored `mutations` text is `[]`.
- [ ] **Step 3: Implement. Run again**, then the whole client suite and the React Native run.
- [ ] **Step 4: All checks. Commit** `feat(client): a stored change shows again after a restart; writeMutations sends a transaction as one entry`.

### Task 16: The property test (the core proof)

**Files:**
- Create: `client/tests/queue-property.test.ts`
- Modify: `client/tests/server.ts`

**Interfaces:**
- Consumes: everything of Tasks 7 to 15; `FrameGate` (`drop`, `releaseAll`, `transform`, `log`); `startServer`.
- Produces, in `client/tests/server.ts`:

```ts
export interface TestServer {
    /** Stops the server, gives its data directory a new database id (`ferrobase data new-id --data <dir>`), and starts it again on the same port. */
    restartWithNewId(): Promise<void>
}
```

The model and the run:

- Two users, alice and bob, each with one client. A client is: a `memoryQueue()` (kept over restarts), a `faulty` wrapper (new at each restart), a `FrameGate`, a connection, and the collection `notes/notes` with a mounted query of all notes.
- A pool of 6 note ids for each user. The steps, by a seeded generator (a small linear congruential generator in the file; the seed is printed in the test name and in each failure message):
  - `write`: a client inserts, updates or deletes one id of its own pool, or (1 in 6) updates or deletes an id of the other user's pool. The model of that client records the entry in creation order.
  - `cut`: the client's gate drops its socket (`gate.drop()`).
  - `hold` and `release`: the gate holds every server frame of the client (the client is offline in effect) or releases them all.
  - `lose answer`: the gate's `transform` drops the next `writeResult` and its `commit` for the client, then the socket is dropped.
  - `restart client`: `faults.stopAt(k, mode)` with `k` from 1 to 3 and a random mode; the next write runs into it (or `faults.kill()` when the step count ends); then `connection.close()`, and a new client over the same `memoryQueue()` with a new collection.
  - `restart server` and `restart server with a new database id`.
- The model of a client applies its entries in creation order to its own rows and decides each: an insert of an id that the model holds is refused, an update or a delete of an id that it does not hold is refused, a write to a row of the other user is refused, every other one is accepted. An entry that a client restart lost before its `add` was in the store (the model knows it: the step's `stopAt` was `before` at the add) is not in the model.
- At the end of a run: every gate releases; `await Promise.all([alice.queue.whenIdle(), bob.queue.whenIdle()])`. Then:
  1. The server's rows (a new client of each user, no queue, a snapshot) equal the union of the two models' rows.
  2. For each client: the ops texts of `refused()` (a multiset) equal the ops texts of the entries that the model refuses, and no key is two times in the list. In the gate logs of all sockets of the client, every `writeResult` with `ok: true` of one key has the same `seq`; each key with an `ok` is the key of a `write` frame whose ops text is an accepted entry of the model; and each accepted entry of the model has exactly one such key.
  3. Each client's collection, by id and title, equals the new client's collection, and its `optimisticUpserts` and `optimisticDeletes` are empty.
  4. Each `memoryQueue()` has no entry (a new store of a new owner loads none).
- 40 seeds, 30 steps each. One more test, `the runs made refusals, lost answers, client restarts and server restarts with a new id`: the counts over all seeds are each above 0.
- A meta-test, `a planted defect fails the property`: a storage wrapper that gives each loaded entry a new key (the defect "a new key after a restart") makes check 1 or 2 fail for a fixed seed; the test asserts that the run throws.
- A failing seed writes its frame log to `client/.vitest/queue-property-<seed>.txt`. Add that pattern to the artifact paths of the `client` and `react-native` jobs of `.github/workflows/ci.yml`.

- [ ] **Step 1: Write** `restartWithNewId` and the test file.
- [ ] **Step 2: Run** `BURI sh -c 'cd client && pnpm exec vitest run tests/queue-property.test.ts'`. Expected: the 40 seeds pass, the count test passes, the meta-test passes. A failing seed is a defect of Tasks 10 to 15: fix it at its cause in that task's file, add a unit test of the exact case to that task's test file, and record the seed. Do not change the generator to avoid the seed.
- [ ] **Step 3: All checks**, with `BURI cargo test --workspace`. **Commit** `test(client): the property of the offline queue against the real server`.

**PR group D ends here.**

### Task 17: The public API

**Files:**
- Create: `client/tests/queue-types.test.ts`
- Modify: `client/src/index.ts`, `client/package.json` (`"./sqlite-queue": "./src/sqlite-queue.ts"` in `exports`), `client/vitest.config.ts` (`typecheck.include` gets the new file), `client/src/connection.ts` (the doc comment of `ConnectOptions.queue` loses "Not public yet")

**Interfaces:**
- Produces, from `@ferrobase/client`: `indexedDbQueue`, `memoryQueue`, `writeMutations`, the constants `MAX_QUEUE_ENTRIES`, `MAX_QUEUE_BYTES`, `MAX_REFUSED`, `EXPIRY_MARGIN_MS`, `TRANSIENT_RETRY_DELAYS_MS`, `STALLED_AFTER`, `QUEUE_FORMAT`, and the types `WriteQueue`, `QueueStatus`, `RefusedWrite`, `QueueStorage`, `QueueStore`, `QueueScope`, `NewEntry`, `StoredEntry`, `StoredLimits`, `StoredMutation`, `QueueNotice`. From `@ferrobase/client/sqlite-queue`: `sqliteQueue`, `sqlQueue`, and the types `SqlDriver`, `SqlDatabase`, `SqlRunner`, `SqlValue`, `OpSqliteOpen`. `FerrobaseError`'s doc comment lists the client codes `queue_full`, `queue_storage`, `signed_out`, `discarded`, `closed`, `discard_refused`, `queue_unavailable`, `queue_format`, `queue_purged`.

- [ ] **Step 1: Tests** in `client/tests/queue-types.test.ts` (`expectTypeOf`; checked by tsc): `connect({ url, userId, queue: indexedDbQueue() }).queue` is `WriteQueue | undefined`; `status()` is `QueueStatus`; `status` and `subscribe` fit `useSyncExternalStore`'s two parameters (`(onChange: () => void) => () => void` and `() => QueueStatus`); `refused()` is `Promise<RefusedWrite[]>`; `signOut` is `(() => Promise<void>) | undefined`; `sqliteQueue` takes a function of the form of row S4.0; an object with only `open` is a `QueueStorage`. And one run-time test in `client/tests/queue-memory.test.ts`: `the package's main entry needs no browser global and no SQLite` (`await import('../src/index.ts')` in the Node suite and in the React Native run).
- [ ] **Step 2: Run** `pnpm exec tsc --noEmit` in `client/`. Expected: errors `Module '"../src/index.ts"' has no exported member 'indexedDbQueue'`.
- [ ] **Step 3: Implement. All checks. Commit** `feat(client): the offline queue is public: indexedDbQueue, sqliteQueue, memoryQueue, writeMutations`.

### Task 18: The example, the proxy mode and the browser tests

**Files:**
- Create: `e2e/offline.spec.ts`
- Modify: `e2e/proxy.ts`, `example/lib/db.ts`, `example/app/index.tsx`

**Interfaces:**
- Produces:

```ts
// e2e/proxy.ts: Proxy gets
    /** New WebSocket connections wait until `release`; other new connections go through (a reload still loads the page). The proxy reads the head of each new connection up to the empty line and looks for an `Upgrade: websocket` header. */
    holdSockets(): void
```

- `example/lib/db.ts`: `connect({ url: wsUrl, userId, queue: indexedDbQueue() })`.
- `example/app/index.tsx`, following the file's rules (logic in hooks above the JSX, an `isVisible` prop in place of `&&`):
  - `useQueue()`: `useSyncExternalStore(queue.subscribe, queue.status)`; the refused writes in state, loaded with `queue.refused()` at mount and after each `onRefused` and each dismiss.
  - `<Text testID="queue-entries">{status.entries}</Text>`, always shown.
  - `<Text testID="queue-mode">{status.mode}</Text>`.
  - For each refused write: `<View testID={`refused-row-${key}`}>` with `<Text testID={`refused-code-${key}`}>{code}</Text>` and a `Pressable` `testID={`refused-dismiss-${key}`}`.
  - A `Pressable` `testID="sign-out"` that calls `connection.signOut()` and then shows `<Text testID="signed-out">signed out</Text>`.
  - The list of notes shows its rows also before the first load ends (the rows of the queue are there with no server). Read the render: if the rows are hidden until `isReady`, show them when `notes.length > 0` too. `notes-count` keeps its rule.

- [ ] **Step 1: The proxy.** A test first, in `e2e/facts.spec.ts` (it has the proxy's tests): `holdSockets holds a WebSocket and lets a page load`: with `holdSockets()`, `page.goto` through the proxy loads the document (the `load` event), and the page's `websocket` event comes with no `framereceived`; after `release()` a frame comes. Expected before the change: a type error, `holdSockets` does not exist.
- [ ] **Step 2: `e2e/offline.spec.ts`.** The helpers `open`, `add`, `rowWithTitle`, `titles` have the form of `reconnect.spec.ts` (copy them; the page's sockets and errors are recorded the same way), with one change: `open` takes `{ wait: 'count' | 'none' }`, because a page that starts offline never shows `notes-count`. Each test uses titles with `test.info().testId`. `afterEach` asserts `errors` empty for each page. "Alice goes offline": `proxy.holdSockets(); proxy.cut()` and the wait for the close of her socket. "The release": `proxy.release()`.

| # | Test name | What it asserts |
|---|---|---|
| 1 | `offline changes show at once and reach the server in order, one time each` | Alice (through the proxy) has notes X and Y. Offline: she adds Z, makes X private (the toggle), deletes Y. Her list has Z, has X with the label "Make public", has no Y; `queue-entries` shows 3. Release. Bob's `titles` equal hers; `queue-entries` shows 0. Alice's new socket sent exactly three `write` frames, in the order insert, update, delete, each key one time. |
| 2 | `a reload with a queue that is not empty shows the changes before a socket is open` | Offline, two adds; `page.reload()`; both rows are visible, `queue-entries` shows 2, and every recorded socket of the new document has no received frame. Release: bob sees each title one time. |
| 3 | `a new page in the same context gets the queue of a page that closed` | Offline, two adds; the page closes; a new page of the same context through the proxy (`wait: 'none'`): both rows, then release and bob sees each one time. |
| 4 | `a lost answer and a reload: the new page sends the same key, and the row exists one time` | `proxy.freezeReplies()`; Alice adds a note; the wait is bob seeing it (the server applied it); `proxy.holdSockets(); proxy.cut()`; `page.reload()`; release. The `write` frame of the new document's socket has the key of the frame of the old one; its `writeResult` is `ok`; bob's list has the title one time; `queue-entries` shows 0. |
| 5 | `an offline edit of a note that another user deleted leaves the screen and shows not_found` | Alice's note N; offline she toggles it; carol (the admin of the example) deletes N on her own page; release. N is not in alice's list; one `refused-row-` with the code text `not_found`; she presses its dismiss button and the row goes; after a reload the row is still gone. |
| 6 | `a tab that closes with unsent notes: the other tab shows them and sends them` | Two pages of alice in one context, both through the proxy, both offline. Tab A adds two notes and closes. Tab B shows both titles and `queue-entries` 2; release; bob sees each one time; tab B's socket sent the two keys. |
| 7 | `sign-out deletes the queue of the origin` | Offline, one add; `sign-out`; `signed-out` is visible; `page.evaluate(() => indexedDB.databases())` has no name that starts with `ferrobase-queue-`; release; bob never gets the title: the wait is a second note that carol adds after the release and bob sees, and the first title is not in bob's list then. |
| 8 | `queue-mode shows persistent` | The mode of a normal page. |

- [ ] **Step 3: Run** `BURI sh -c 'cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test offline.spec.ts'`. Expected: FAIL in each test at `queue-entries` (the element does not exist).
- [ ] **Step 4: Implement** the proxy mode and the example. `pnpm exec tsc --noEmit` in `example/` and `e2e/`. Run again: 8 pass. Then the whole browser suite and the prebuilt run (`BURI sh -c 'cd e2e && FERROBASE_E2E_PORT=4320 pnpm exec playwright test -c playwright.prebuilt.config.ts'`): the tests of 2a still pass with the queue on in the example. A test of `reconnect.spec.ts` that expects `unknown_outcome` or `offline` for a write of the page after 60 s now sees a queued write: change that test to the new behaviour and say so in the report with the test's name; do not delete it.
- [ ] **Step 5: All checks**, with `BURI cargo test --workspace` (the build tests read `example/`). **Commit** `feat(example): the offline queue in the example app, and its browser tests`.

### Task 19: Spike S4, part 2: the queue on a device

An agent has no simulator. The agent does every part below. The owner runs one command.

**Files:**
- Create: `e2e-native/fixture/app/queue.tsx`, `e2e-native/maestro/queue-write.yaml`, `e2e-native/maestro/queue-read.yaml`
- Modify: `e2e-native/fixture/package.json` and `pnpm-lock.yaml` (`"@ferrobase/client": "link:../../client"` and `"@tanstack/db": "1.0.0-rc.1.6"`, with `pnpm add` on the Mac), `e2e-native/fixture/app/index.tsx` (a link `go-queue`), `e2e-native/run.sh`, the facts file

**Interfaces:**
- Consumes: `connect`, `sqliteQueue`, `newId`; the result of Task 4 (the owner's run passed).
- Produces: the page `queue`:
  - It reads the server's address from `process.env.FERROBASE_PUBLIC_E2E_SERVER` (`ws://127.0.0.1:<port>/ws` on iOS; `ws://10.0.2.2:<port>/ws` on Android) and makes `connect({ url, userId: '0616C696365000000000000000', queue: sqliteQueue(open) })` and a subscription of `notes/notes` with `connection.subscribe` (no TanStack DB collection: the proof is the queue on SQLite, not the restore).
  - A button `queue-add`: `connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: newId(), title: 'native ' + count, private: false, owner: userId } }])`.
  - Texts: `queue-status` (`entries:<n> mode:<mode>`), `queue-rows` (`rows:<n>`, the rows of the subscription), and a log line at each status change: `queue entries=<n> mode=<mode> socket=<status>`, and `queue rows=<n>` at each snapshot or change.
- `run.sh`, flow `queue`, three steps:
  1. `queue-write`: no server runs. `launchApp` with `clearState: true`, `go-queue`, `queue-add` two times, assert the text `entries:2 mode:persistent`, mark. Checks: the lines `queue entries=2 mode=persistent socket=connecting` or `socket=closed` (one regular expression for both), and no line `queue rows=`.
  2. The runner stops the app (`stopApp` at the start of the next flow) and starts `target/release/ferrobase serve --app example --data <a new temporary directory> --port <port> --insecure-dev-auth --dev-user 0616C696365000000000000000` in the background, and waits for its `ready` line on stdout (an event, as `client/tests/server.ts` does).
  3. `queue-read`: `launchApp` with no `clearState`, `go-queue`, assert the texts `entries:0 mode:persistent` and `rows:2`, mark. Checks: the lines `queue entries=0 mode=persistent socket=open`, `queue rows=2` and `queue titles=native 1,native 2` (the page logs the sorted titles of the subscription's rows at each change). The rows of the subscription come only from the server, so `rows=2` with these two titles proves that the server stored each write one time.
  - The runner stops the server at the end of the flow and in its exit trap. `FERROBASE_PUBLIC_E2E_SERVER` is given to `build-native` as the nonce is.

- [ ] **Step 1: The page, the flows, `run.sh`** (the step table and the check counts, as in Task 4).
- [ ] **Step 2: What an agent can run:** `pnpm exec tsc --noEmit` in `e2e-native/fixture`; the `fingerprint` and `build-native` command of Task 4, Step 3, for `ios` and `android`, with `FERROBASE_PUBLIC_E2E_SERVER=ws://127.0.0.1:4321/ws` in front of `build-native` (exit 0, only the expected warnings); `BURI cargo test -p ferrobase-build --test native`.
- [ ] **Step 3: The facts file**, row S4.2 "Not run: needs a device", with the owner's command:

```bash
cd /Users/nas/code/ferrobase-2c && (cd e2e-native/fixture && pnpm install --frozen-lockfile) && e2e-native/build-binaries.sh ios && JAVA_HOME=<JDK 17> e2e-native/run.sh ios queue
```

Proved when the last line is `ios: <n> checks ok, 0 failed` and `e2e-native/out/run-ios/result.txt` shows the steps `queue-write` and `queue-read` with each check ok. The same with `android`.
- [ ] **Step 4: STOP for the owner** with the command. When the owner reports the output, write it into row S4.2. A failure is a defect: find its cause (the adapter, the driver wrapper or the fixture), fix it in the task that owns the code with a unit test of the case, and ask for the run again.
- [ ] **Step 5: Commit** `test(native): the offline queue on a device: a page, two flows and the runner's server`.

### Task 20: The documents

**Files:**
- Modify: `README.md`, `docs/specs/2026-12-07-sync-2c-offline-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`

- [ ] **Step 1: README.** A new section "Offline writes" after "Reconnect", in task order: how to turn the queue on (web, native, tests); what changes for a write (no wait limit; the form of an app that closes its form at once); `connection.queue` (`status` with `useSyncExternalStore`, `refused`, `onRefused`, `dismiss`, `discard`, `whenIdle`) with one short example each; `writeMutations`; `signOut` and the change of user; the table of the server's answers (spec section 9) in short form; the codes (`queue_full`, `queue_storage`, `signed_out`, `discarded`, `closed`, `discard_refused`, `queue_unavailable`, `queue_format`, `queue_purged`, and `unknown_outcome` for an old sent entry); tabs; `navigator.storage.persist()` and when to call it; the known limits of spec section 16, each as one line; restoration needs `createFerrobaseCollection`. "Reconnect": the last bullet says that it holds with no queue. "Sync errors" and "Limits and flags": the new constants. "Layout" and "Documents": the new files and the spec. "Native e2e (local)": the flows `sqlite` and `queue` and the new counts of a whole run.
- [ ] **Step 2: The spec.** Status: "built", with a section "Changes made during the build" that lists each ruling of this plan that the build changed, and the facts file's results for facts 11, 13, 14, 16 to 20 and 22 in the table of section 5.
- [ ] **Step 3: The parent design**, section 5: the sentence that names `@tanstack/offline-transactions` becomes "The offline write queue is a part of the client (part 2c)", with a link to the spec. Only when the owner has answered question 1 with yes; else leave it and say so in the report.
- [ ] **Step 4:** `BURI sh -c 'cd client && pnpm exec vitest run tests/readme-rules.test.ts'` and `BURI cargo test -p ferrobase --test readme`. All checks. **Commit** `docs: offline writes in the README; the 2c spec is built`.

**PR group E ends here.**

## After the last task

The final review of the whole branch with the Review Focus above and the rulings of this plan; one fix pass; a scoped second review; then the controller pushes and opens the last pull request. The merge waits for the owner. The owner's device runs of Tasks 4 and 19 must be in the facts file before the merge of group E.
