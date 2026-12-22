# Sync Part 2d-3: Yjs Documents Implementation Plan, Part 2

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

This file continues `docs/plans/2026-12-18-sync-2d-3-yjs.md`. Its header, rulings (1-30), owner questions, the owner answers at the Task 4 gate and at the short gate after Task 4d, Global Constraints, Review Focus, facts (Y1-Y18, B1-B3) and the names of Tasks 1-8 and 4g-4i hold here. Tasks 9-22 and 19b start only after Task 4's owner gate (ruling 1).

**Owner answers at the Task 4 gate (2026-12-22), as they touch this file:** the server client id per database id (ruling 9: Tasks 9, 10, 15, 17, 18, 20 change); `synchronous` = NORMAL (Task 22 documents the caveat); S5 production rows: done.

**Owner answers at the short gate after Task 4d (2026-12-22), as they touch this file:** the engine is y-octo (rulings 7, 8; Task 4i of part 1), so `ferrobase-yjs` has no yrs, and each `YDoc` of a room decodes with the production `ReadLimits` (ruling 25); an apply error poisons the document and the room reloads (ruling 27; Task 10 W16); a client delete set that names clocks of the current server id beyond the room's state is `invalid_update` (ruling 9; Task 10 W15, Task 15 J11); an `invalid_update` of a client update is "refused for good" (ruling 28; new Task 19b); the S3 and S4 bounds come from Tasks 4g and 4h (rulings 29, 30); Task 22 documents them. **Set by the controller after Tasks 4g and 4h (2026-12-22):** an `apply` update of more than the slice size (`min(yjs.maxUpdateBytes, SLICE_BYTES)`, `SLICE_BYTES` = 262,144) is applied as slices, with `partial_apply` and its `cause` for a failure after the first slice (ruling 29: Tasks 15, 17, 21, 22 change); the controlled WAL checkpoint is in Task 6 of part 1 (ruling 30; Task 22 documents it). The tasks of this file that change: 9 (`YDoc::load_with_limits`, `Limits::yjs.read_limits`), 10 (the delete-set check, the poison; W15, W16), 15 (J11 delete case), 17 (the delete check; a Rust package uses `ferrobase-yjs`), 18 (a pointer to 19b), 19 (a pointer to 19b), new 19b (refused for good; the test option of `test-server`; its own e2e server), 22 (README items; rulings 3-30). Task 8 of part 1 bounds `yjs.maxStateBytes` and `yjs.maxTransferBytes` at 128 MiB (ruling 25).

**Test layout (Global Constraints, since `9d72e487`).** Each new test file of a crate gets one `mod` line in that crate's `tests/main.rs` (one binary `integration`), and each command runs `--test integration <file>::`. Tests run in CI with nextest; `tools/test-server-part.sh` is deleted (#73), so no step names it.

## File Map (Tasks 9-22)

| Task | Creates | Modifies |
|---|---|---|
| 9 | `crates/ferrobase-sync/src/rooms/{mod.rs,room.rs,open.rs}`, `crates/ferrobase-sync/tests/yjs_rooms.rs` | `crates/ferrobase-sync/src/{lib.rs,server.rs (QueuedFrame::Binary(Bytes), the binary arm, the outgoing binary queue, send_all),limits.rs (the binary bucket),test_support.rs (Client::next_binary, next_frame)}`, `crates/ferrobase-sync/tests/main.rs` (the `mod` line), `crates/ferrobase-data/src/database.rs` (the doc comment of `database_id`, fact Y18) |
| 10 | `crates/ferrobase-sync/src/rooms/{batch.rs,writer.rs,compact.rs}`, `crates/ferrobase-sync/tests/yjs_write.rs` | `crates/ferrobase-sync/src/rooms/{mod.rs,room.rs}`, `crates/ferrobase-sync/tests/main.rs`, `crates/ferrobase/src/backend.rs` (the store notice into the hub) |
| 11 | `crates/ferrobase-sync/tests/yjs_awareness.rs` | `crates/ferrobase-sync/src/rooms/room.rs`, `server.rs` (the leave at a socket end), `crates/ferrobase-sync/tests/main.rs` |
| 12 | `crates/ferrobase-sync/tests/yjs_access.rs` | `crates/ferrobase-sync/src/rooms/{mod.rs,room.rs}`, `crates/ferrobase-sync/tests/main.rs`, `crates/ferrobase-data/src/schema.rs` (`update_dependents_of`) |
| 13 | `crates/ferrobase-sync/src/rooms/share.rs`, `crates/ferrobase-sync/tests/yjs_share.rs` | `crates/ferrobase-sync/src/{server.rs (Session::share, refuse by default, Slots.shares),protocol.rs (ReadyUser nullable, auth.kind share),auth.rs}`, `crates/ferrobase-sync/tests/main.rs`, `crates/ferrobase/src/{backend.rs,routes_http.rs}` (`ShareVerifier`), `crates/ferrobase-js/src/{tokens.rs,lib.rs}` (`verify` public), `client/src/protocol.ts` |
| 14 | `crates/ferrobase-sync/src/rooms/text.rs`, `crates/ferrobase-sync/tests/yjs_text.rs` | `crates/ferrobase-sync/src/rooms/room.rs`, `crates/ferrobase-sync/tests/main.rs` |
| 15 | `crates/ferrobase-js/src/yjs.rs`, `crates/ferrobase-js/src/web/yjs.js`, `crates/ferrobase/src/yjs_service.rs`, `crates/ferrobase/tests/yjs_api.rs`, `crates/ferrobase/tests/fixtures/yjs/`, `crates/ferrobase-yjs/src/split.rs`, `crates/ferrobase-yjs/tests/split.rs` (ruling 29) | `crates/ferrobase-yjs/{src/lib.rs,tests/main.rs}`, `crates/ferrobase-js/src/{side.rs,primitives.rs,server_module.js,instance.js,pool.rs,lib.rs}`, `crates/ferrobase/src/{backend.rs,lib.rs}`, `crates/ferrobase/tests/main.rs`, `client/src/server.d.ts` |
| 16 | `crates/ferrobase/tests/yjs_trigger.rs` | `crates/ferrobase-js/src/{table.rs,engine.rs,runtime.rs,server_module.js,web/yjs.js,jobs.rs}`, `crates/ferrobase-sync/src/rooms/{room.rs,mod.rs}`, `crates/ferrobase/src/{yjs_service.rs,backend.rs}`, `crates/ferrobase/tests/main.rs` |
| 17 | `crates/ferrobase-packages/src/package_yjs.rs`, `crates/ferrobase-pkg-fbtest/src/yjs.rs`, `crates/ferrobase/tests/rust_yjs.rs` | `crates/ferrobase-packages/src/{lib.rs,rust_package.rs}`, `crates/ferrobase-pkg-fbtest/src/lib.rs`, `crates/ferrobase/src/rust_runtime.rs`, `crates/ferrobase/tests/main.rs` |
| 18 | `client/src/yjs/{index.ts,wire.ts,chunks.ts,provider.ts}`, `client/tests/yjs-wire.test.ts`, `client/tests/yjs-provider.test.ts` | `client/package.json` (peer dependencies; the `./yjs` export beside `./rpc`, `./seed`, `./sqlite-queue`, `./updates`), `client/src/connection.ts` (binary frames, `binaryType = 'arraybuffer'`, a binary send), `client/tests/fake-socket.ts` |
| 19 | `client/src/yjs/{store.ts,idb-store.ts,sql-store.ts,recoverable.ts,react.ts}`, `client/tests/yjs-store.test.ts`, `e2e/yjs.spec.ts` (or the e2e path the README names) | `client/src/{idb-queue.ts (version 2, store "yjs"),sql-storage.ts (table yjs_documents),connection.ts (connection.yjs)}`, `client/src/yjs/index.ts` |
| 19b | `e2e/yjs-server.ts` (starts `ferrobase test-server` for one spec), `e2e/fixture-yjs/**` (the fixture app: `package.json`, `tsconfig.json`, `lib/db.ts` (the token of `__ferrobaseE2eToken`), `app/_layout.tsx`, `app/doc.tsx`, `packages/docs/**` with a `docs` collection that has a `yjs` field and a seed with no `yjs` content), `e2e/yjs-refused.spec.ts` (E3), `crates/ferrobase/tests/yjs_test_server.rs` (T1-T3) | `client/src/yjs/{provider.ts (status refused, no resend, the refused_state check),store.ts,idb-store.ts,sql-store.ts (the refused value),index.ts}`, `client/src/{idb-queue.ts,sql-storage.ts}` (the `refused` value of an entry), `client/tests/{yjs-provider.test.ts (CP8, CP9),yjs-store.test.ts (CS5)}`, `crates/ferrobase/src/main.rs` (the clap field of `TestServer`), `crates/ferrobase/src/test_server.rs` (`TestServerArgs::yjs_max_structs`, its bound, into `Limits::yjs.read_limits`), `crates/ferrobase/tests/main.rs` (the `mod` line), `example/package.json` and `example/pnpm-lock.yaml` (`yjs` 13.6.33, so that the fixture's linked modules have it) |
| 20 | `crates/ferrobase/tests/yjs_durability.rs` | `crates/ferrobase/tests/main.rs` (the `mod` line) |
| 21 | `example/packages/drive-ref/**` (the reference package) | `example/package.json` (only the test script list) |
| 22 | — | `README.md`, `client/README.md`, `docs/specs/2026-12-17-sync-2d-design.md` (22.3 "Built"; the rulings of this plan), both plan files (answers of B1-B3) |
## Names that Tasks 9-22 share

| Name | Defined in | Used in |
|---|---|---|
| `rooms::{Rooms, Room, RoomState, RoomConn, OpenRefusal}`, `Room::server_id` (ruling 9), `Hub::rooms()`, `Client::{next_binary, next_frame}`, `Frame::{Json, Binary}` | Task 9 | 10-16, 20 |
| `rooms::writer::{YjsWriter, Pending}`, `Rooms::server_append(target, update, AppendOptions) -> Result<u64, ServerAppendError>`, `Rooms::store_notice` | Task 10 | 14-17 |
| `Session::share`, `ShareSession`, `ShareVerifier`, `ShareClaims`, `Slots.shares` | Task 13 | 15, 17 |
| `ferrobase_js::yjs::{AppYjs, YjsTarget, YjsCall}`, `Pool::attach_yjs`, `yjs_service::HubYjs` | Task 15 | 16, 17, 21 |
| `RegistrationKind::YjsTrigger`, `Registrations::yjs_triggers` | Task 16 | 17 |
| `@ferrobase/client/yjs` (`openDocument`, `YjsProvider`, `ProviderStatus`, `encodeFrame`, `decodeFrame`), `connection.yjs.{open, recoverable}` (`recoverable(): Promise<{ id; state; kind: 'gone' \| 'refused' }[]>`; Task 19 makes `kind` with the value `'gone'` only, Task 19b adds `'refused'`), `useYjsDocument` | Tasks 18, 19 | 19b, 21 |
| `ProviderStatus` `'refused'`, `YjsStore.markRefused(id)`, `load(id).kind` (`'live' \| 'gone' \| 'refused'`), the error `refused_state`, `ferrobase test-server --test-yjs-max-structs`, `startYjsServer` (`e2e/yjs-server.ts`), the fixture `e2e/fixture-yjs` | Task 19b | 21, 22 |

---

### Task 9: Rooms, open and sync, and the binary path of the socket

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1, 4i (the y-octo engine, `YDoc::load_with_limits`), 6, 7 (`server_client_id`, `YDoc::load(client_id, …)`), 8 (`Limits::yjs.read_limits`); rulings 9, 25; facts Y8, Y10, Y18.
- Produces:

```rust
// crates/ferrobase-sync/src/rooms/mod.rs — a field of Hub (ruling 24)
pub struct Rooms { /* Mutex<HashMap<DocumentId, Arc<Room>>>, LRU of idle rooms, limits, database, clock, reassembly budget */ }
pub enum RoomState { Loading, Open, Idle { since: Duration }, Parking, Broken }
pub enum OpenRefusal { UnknownDocument, NotAllowed, TooManyDocuments, ServerBusy, Storage }
impl Rooms {
    /// Opens the room of `document` for a connection (spec 12.3 steps 2-4): the read rule (Task 12 adds the recompute), the
    /// count, the room load; returns the state_reply payload and the role.
    pub async fn open(&self, conn: &RoomConn, document: &DocumentId, client_sv: &[u8], client_seq: u64) -> Result<(u64, Vec<u8>), OpenRefusal>;
    pub fn leave(&self, conn_id: u64, document: &DocumentId);
}
// RoomConn { id, user: Option<User>, share: Option<…> (Task 13), out: mpsc::Sender<Vec<u8>> /* binary frames */ }
// Room::server_id(&self) -> u64: server_client_id(Database::database_id()) read at the room's load (ruling 9); the YDoc of
//   the room is YDoc::load_with_limits(server_id, Limits::yjs.read_limits, …) (PRODUCTION_READ_LIMITS; ruling 25)
// server.rs: QueuedFrame::Binary(Bytes); a binary arm in serve: decode_frame, the binary bucket (yjs.ratePerSecond/rateBurst,
//   separate from the JSON bucket), state_request → Rooms::open, close → leave; an outgoing binary queue drained in the select;
//   a binary frame before hello: invalid_message (as now)
// test_support.rs: Client::next_binary() -> YjsFrame; Client::next_frame() -> Frame { Json(Value), Binary(YjsFrame) }
```

**Rules (spec 11.1, 11.4, 12.1-12.3, 12.6):** the room loads with `yjs_load` and `YDoc::load` in `Loading`, and loads again the same way after a `store_notice` of appends that a row transaction committed (ruling 31 (f); Task 10 W19), never by an apply of those rows; frames of the connection for the document that come before its `state_reply` wait in order (at most `RATE_BURST`); a load failure makes the room `Broken` (each waiting connection gets `closed` `storage`; the next open loads again); `maxOpenDocuments` parks the least recently used idle room, and with no idle room the open is `server_busy`; `idle` after the last leave, `parking` after `yjs.parkAfterMs` on the clock (Task 10 adds the checkpoint at park). A frame for a document that the connection did not open (other than `state_request`) is a JSON `error` `invalid_message`. `state_reply` payload: flags, the server's state vector, the diff from `encode_diff(client_sv)` (from the full state, spec 11.4 second bullet); chunked when over `chunkBytes` with `ChunkSender`. `closed` (kind 9) carries `{code, message}` for `unknown_document`, `not_allowed`, `too_many_documents`.

**Server client id (ruling 9, fact Y18):** the room reads `Database::database_id()` in its load and keeps `server_id = server_client_id(database_id)` until it parks; each restore of the room (Task 10 `server_append` of a restore, Task 15 `restore`) uses it, a server-code `apply` never gets it (ruling 31 (b)), and the check of client blocks (Task 10) compares with it. An unclean start, a restore and `ferrobase data new-id` change the database id before any room loads. A migration with a data step (`replace_database_id_in`) can change it in a running database (verify at the rebase whether that can happen while rooms are open, at a pool swap). The room does not reload then: a data step loses no Yjs history, so the room's old id stays valid and its clock goes on; the room takes the new id at its next load. For a room, "the current server id" of the check (Task 10) is its own `server_id`.
**Doc comment of `Database::database_id()`** (`crates/ferrobase-data/src/database.rs:8462-8468` at `4f345674`; fact Y18): it says that the id "does not change while the database exists", which is false since `mark_open`. This task corrects it: the id changes at an unclean start, a restore, `ferrobase data new-id` and a data step; a reader that keeps it (as the room does) must know that.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_rooms.rs` (and the `mod` line): **R1 `open_gets_a_state_reply`** (a row inserted with a document; the client sends `state_request` with an empty state vector; it gets `state_reply` with the full state; the twin of a client with the state gets an empty diff). **R2 `unknown_document_is_closed`**. **R3 `a_reader_without_the_read_rule_is_not_allowed`**. **R4 `the_33rd_document_is_too_many`**. **R5 `binary_frames_have_their_own_bucket`** (the JSON bucket is untouched by 300 binary frames; frame 401 in a burst is refused `rate_limited` on the test clock). **R6 `a_large_state_reply_is_chunked_with_the_window`** (a 1 MiB document; at most 8 chunks before a `chunk_ack`). **R7 `the_lru_idle_room_parks_at_the_bound`** (bound 2 in the test). **R8 `a_broken_room_loads_again`** (the store fails once by a test hook; `closed` `storage`; a second open succeeds). **R9 `a_frame_for_an_unopened_document_is_invalid_message`**. **R10 `the_room_takes_the_server_id_of_the_database_at_load`** (the room's `server_id` equals `server_client_id(database_id())`; after `TestServer::restart_unclean` the database id is new, and the next load has the new id, which differs from the old one).
- [ ] **Step 2: Wrong bodies** (`open` returns `UnknownDocument`); run `cargo test -p ferrobase-sync --features test-support --test integration yjs_rooms::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check R3, R4, R5, R9, R10. Correct the doc comment of `Database::database_id()` (see the rules above).
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-sync --features test-support` — Expected: PASS. Known-breakable: tests that expect `send text frames` for a binary frame after `hello`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync crates/ferrobase-data/src/database.rs
git commit -m "sync: Yjs rooms, open and sync over binary frames"
```

### Task 10: The write path, compaction and park **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 4i (`PRODUCTION_READ_LIMITS`, the poison, `apply_server_edit`, the `_with_limits` decode and merge), 6, 7 (`scan_update`, `has_new_blocks_of`, `has_new_deletes_of`), 9 (`Room::server_id`); rulings 9, 25, 27, 31, 32.
- Produces:

```rust
// crates/ferrobase-sync/src/rooms/writer.rs: one YjsWriter task for the hub; it collects closed batches of all rooms and calls
// Database::yjs_append once for them (ruling 13; spec 11.2 step 5)
pub struct AppendOptions { pub expect_seq: Option<u64>, pub version_label: Option<String>, pub notify_from: Option<u64>,
                           /// True for an `apply` of server code (ruling 9 check); false for a restore of the room.
                           pub check_server_id: bool,
                           /// The origin of the batch (ruling 29): `BatchSource::Users(vec![user])` for a user's call (the
                           /// store checks that user's update rule), `BatchSource::Server { notify_from }` for full authority.
                           pub source: BatchSource }
/// Each refusal or failure that the store and the room can give a server append (ruling 29: each maps to one code of
/// spec 24, which is the `cause` of a `partial_apply`).
pub enum ServerAppendError { Stale { seq: u64 }, Gone, InvalidUpdate, TooLarge, Storage,
                             NotAllowed, ServerBusy, ReadOnly, HookTimeout, ServerError }
impl Rooms {
    /// A server-code append (spec 15.1 `apply`): its own batch, closed at once.
    pub async fn server_append(&self, target: &DocTarget, update: Vec<u8>, options: AppendOptions) -> Result<u64, ServerAppendError>;
    /// The notice of appends that a row transaction committed (ruling 14): the room loads its document again with
    /// `YDoc::load*` from the store (ruling 31 (f)); it never applies the new log rows with `YDoc::apply` or
    /// `YDoc::apply_server_edit`.
    pub fn store_notice(&self, appended: &[Appended]);
}
```

**Rules (spec 11.2, 11.3, 11.1 park, 12.4 large updates):**
- An `update` (whole, or reassembled from chunks) from a read-only connection is dropped; the first drop for each document sends `error` `read_only` with the counter (Task 12 makes the role current).
- **Blocks of the server id (ruling 9).** First of all, before each other decode of the update (the decode and the changed-roots read of W4, the apply), `scan_update(update)`: the raw wire scan of Task 7, with no engine decoder, by the normative wire grammar of Task 7 (part 1, "The wire grammar that `scan_update` reads"; an unknown or refused content kind or type ref is `invalid_update`); any client-id varint of 2^53 or more (group, origin, right origin, parent id, delete set) is `invalid_update`, for each engine. Then `has_new_blocks_of(&doc.state_vector(), &scan, room.server_id)`: a client update with a block of the CURRENT server id that the room does not hold yet is `invalid_update` (refused before the apply; the room does not change). Blocks of an OLD server id are accepted (after a restore or a power loss the clients send back the lost server edits). A block of the current id that the room holds already is a duplicate and passes. Then `has_new_deletes_of(&doc.state_vector(), &scan, room.server_id)` (owner, 2026-12-22, answer 8): a client update whose delete set names clocks of the current server id beyond the room's state is `invalid_update` (refused before the apply; the room does not change); a delete of server items that the room holds passes. The checks compare the full raw values of the scan, never an engine-decoded id (ruling 9). A chunked update is scanned on the output of its reassembly, before any decode. **Where the check lives:** in the client path of the room and in the `apply` path of server code (a flag of `AppendOptions`, `check_server_id: bool`, true for `apply`), never in `Rooms::server_append` for each input: a restore update holds new blocks of the current id by design (Task 15 J10 and J11 catch both wrong places).
- **The client id of the room's document (ruling 31).** A client update goes through `YDoc::apply` (inside `apply_with_roots`): when it sets `client_required` (new blocks of the room's id that `has_new_blocks_of` did not see), the document is poisoned and the update is `invalid_update`, as for an integration error below; the flag is never reset in silence. Only a restore of the room goes through `YDoc::apply_server_edit` (ruling 31 (b)); a server-code `apply` goes through `YDoc::apply`, as a client update does (server code never gets the server id, and `check_server_id` refuses new blocks of the current id in it). Each load of the room (the first one, a reload after a poison or a refused batch, and the reload of a `store_notice`) is `YDoc::load*`, which calls `set_client`. **The `store_notice` path (ruling 31 (f)):** a restore or an `apply` inside `db.transaction` is made on a copy and written to the log by the row transaction (the copy is built inside the row transaction from the store's committed state at the transaction's view, the checkpoint and the log up to its last seq, never from the room's in-memory document, which also holds client updates of an open batch that can still be refused; Task 7 fix round 4, I1; the `apply` on the copy goes through `apply_with_roots`, and `pending: true` fails the transaction with `invalid_update`, Task 15; Task 7 fix round 3, I2-R2); after the commit, the room loads its document again from the store with `YDoc::load*`, and the pending updates of its connections are applied again, as after a refused batch; it never applies the committed rows with `YDoc::apply` or `YDoc::apply_server_edit`.
- **The apply budget (ruling 32).** Before the decode of a client update or a server append, the room takes a weight from the hub's budget (`yjs.applyBudgetBytes`, spec 19): the struct count of `scan_update` × 400 bytes, plus its delete-range count (`UpdateScan::delete_ranges`) × 48 bytes (Task 7 fix rounds 3 and 4, M3 and M-a: the scan holds 16 bytes for each delete range and the decode holds its own delete set; 48 B is an estimate of both, so an update of many ranges and few structs does not weigh near 0). The room scans each update once, with the document's own read limits: it makes one `ScannedUpdate` with `YDoc::scan(&self, bytes)` (Task 7; `ScannedUpdate::new` is private to the crate), which the server-id checks, the weight and `apply_with_roots` all read. When the weight would take the total over the budget, the request is refused at once with `server_busy` (a client update: `error` `server_busy` with its counter, and the client sends it again as for each `server_busy`; a server append: `ServerAppendError::ServerBusy`); it never waits. The weight is given back when the apply ends, with or without an error (a guard that gives it back at its drop). The `Hub` owns the budget; there is no process-wide static.
- Then decode (`invalid_update`, with the room's `ReadLimits`, ruling 25: `decode_update_with_limits`, and `merge_updates_with_limits` for the batch, Task 4i), apply with `apply_with_roots` to the room's document in memory; a protected root from a client is `protected_key` (the update is refused and the room rebuilds). An apply error after the decode (an integration error, the step budget) is `invalid_update`, and the document is poisoned (ruling 27): the room drops it, loads again from the store and applies again the pending updates of the other connections, as for a refused batch (below); the sender gets `error` `invalid_update` with its counter.
- **A pending apply is refused (Task 7 fix round 1, I2).** When `apply_with_roots` gives `pending: true` (this apply added pending content: a struct whose origin, right origin, parent or earlier clock the document does not hold, or a delete of items that it does not hold), the roots of the update are not known: a later update would let the pending part in, and its root (a protected root too) would then change with no check. The room refuses the update with `invalid_update` (no row, no broadcast) and rebuilds: it drops the document, loads again from the store and applies again the pending updates of the other connections, as for a refused batch. **This holds for a client update, for a server append and for an `apply` inside `db.transaction` alike** (Task 7 fix rounds 2 and 3, I2-R1, I2-R2): the slices of a large `apply` are in causal order (Task 15, `split_update`), and the copy apply of `TxRequest::YjsAppend` goes through `apply_with_roots` and fails the transaction with `invalid_update` on `pending: true` (Task 15, J12), so no commit leaves pending content, and a room never holds pending content after a commit. Test **W-pending `a_pending_update_is_refused_and_the_room_rebuilds`** (an update with a struct after a missing clock of another client, and one with a delete of a missing clock: `invalid_update`, no row, and a later update that fills the gap does not change a protected root; twins: the same updates with held origins and held ranges commit; the server-append twin: a server append whose struct has its origin in content that never comes is `invalid_update` with no row, and then an honest client update commits and is broadcast).
- **The cleanup commit of formatted text (Task 7 review M6).** y-octo runs a cleanup commit after a remote apply that formats text (`vendor/y-octo/src/doc/transaction/mod.rs:935`): it holds deletes only, and each peer makes the same deletes, as JavaScript Yjs does. The room does not store or broadcast the update of that cleanup commit as a server edit; the room's update subscription keeps only the update of the client apply.
- A client update over `maxUpdateBytes` is allowed only through chunks and only as the first update after a `state_reply`; else `update_too_large`.
- The pending batch closes after `batchWindowMs` from its first update (on the clock) or at `batchMaxBytes`; a server append has its own batch.
- **A server append (ruling 29).** Its batch has the `source` of `AppendOptions`: server code passes `BatchSource::Users(vec![user])` for a user's call and `BatchSource::Server { notify_from }` for a server-only edit (full authority, a restore of the room). The result maps each outcome to one variant: `AppendRefusal::NotAllowed` → `NotAllowed`, `Gone` → `Gone`, `Stale { seq }` → `Stale { seq }`; the `StoreError` or `WriteError` of the transaction by its code: `storage` → `Storage`, `server_busy` → `ServerBusy`, `read_only` → `ReadOnly`, `hook_timeout` → `HookTimeout`, any other code → `ServerError` (logged with its code); the room's checks give `InvalidUpdate` and `TooLarge` (`document_too_large`).
- The writer commits closed batches with `yjs_append`; then: each sender gets `ack` (`seq` = the client counter, payload = the new document sequence) for each of its updates; each other connection gets one `update` frame with the merged bytes and the document sequence. Nothing goes out before the commit.
- A refused batch (`NotAllowed`, `Gone`) or a failed transaction: the room drops its document, loads again from the store, and applies the updates of batches that were not part of the failed transaction; the sender of a refused batch gets `error` `not_allowed` (its client keeps the update); the senders of a rolled-back batch get `error` `storage`.
- An append that makes `encode_state` larger than `maxStateBytes` is `document_too_large` (refused before the commit).
- Compaction after an append when `log_bytes > max(compactLogBytes, compactRatio × checkpoint bytes)` or `log_rows > compactMaxRows`, on the writer task between append transactions (`yjs_compact`).
- Park: a checkpoint when `log_rows > 0`, then free the memory.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_write.rs` (two clients of one document, a `TestClock`): **W1 `ack_and_broadcast_after_the_commit`** (the store's append is held by a test gate: no ack and no broadcast come while it is held — proved by a probe; after the gate, the sender gets `ack` with seq 1 and the other gets `update` with seq 1). **W2 `a_batch_merges_updates_in_the_window`** (three updates in 20 ms of the clock make one `_yjs_updates` row and one broadcast). **W3 `a_read_only_update_is_dropped_with_one_error`**. **W4 `a_protected_root_from_a_client_is_refused`** (the twin: another root passes). **W5 `a_user_who_lost_the_right_is_refused_and_others_commit`** (Review Focus 1). **W6 `a_rollback_rebuilds_and_storage_is_sent`** (the store fails the transaction once by a hook; the room's state equals the store's; the client sends again). **W7 `update_too_large_outside_the_first_diff`** (twin: the first update after `state_reply` through chunks passes). **W8 `document_too_large`** (bound small in the test). **W9 `compaction_during_constant_typing`** (the rule fires with `compactMaxRows` 3 while the client keeps typing; acks keep their order; a new client loads the same state). **W10 `park_writes_a_checkpoint`**. **W11 `server_append_with_a_stale_expect_seq`** (`Stale { seq }`; no frame goes out). **W12 `a_client_block_of_the_current_server_id_is_invalid_update`** (a client update with a new block of `room.server_id`: `invalid_update`, no row, no broadcast, the room state does not change; twins: the same update with another id commits, and a client update that holds a block of the current id which the room has already commits). **W13 `a_client_block_of_an_old_server_id_is_accepted`** (a document that holds edits of an old server id (the database id before `restart_unclean`); a client sends a new block of the old id: it commits and is broadcast). **W14 `a_client_id_of_2_pow_53_plus_the_server_id_is_refused_before_any_engine_decode`** (a hand-made update whose group client id varint is `room.server_id + 2^53`, sent whole and through chunks: `invalid_update`, no row, no broadcast, and no engine decode ran (a test hook counts the decodes of the room: 0; yrs 0.28.2 panicked on such an id in a debug build, ruling 9); pass twin: a hand-made update whose client id is below 2^53 and is not `room.server_id` commits). **W15 `a_client_delete_beyond_the_state_of_the_server_id_is_invalid_update`** (owner answer 8: the room holds server items of `room.server_id` up to clock c; a client update whose delete set names that id with a range that ends beyond c: `invalid_update`, no row, no broadcast, the room state does not change, and no engine decode ran; pass twins: a client update that deletes a server item that the room holds (a range that ends at or below c) commits and is broadcast, and a delete beyond the state of an old server id commits). **W16 `an_integration_error_poisons_and_reloads_the_room`** (ruling 27: the room's `read_limits` has a small `max_structs` in the test, so a client update that splits a long item passes the decode and fails the step budget; the sender gets `invalid_update`; the room loads again from the store (a test hook counts the loads: 2); a pending update of the other client in the same window is applied again, committed and acked; no part of the refused update is in the store or in the room's state; the twin with the default limits commits). **W17 `a_server_append_of_a_user_who_lost_the_right_is_not_allowed`** (ruling 29: `server_append` with `source` `BatchSource::Users(vec![user])` for a user whose update rule fails (the rule's row changed before the call): `Err(ServerAppendError::NotAllowed)`, no row, no broadcast, the room state does not change; pass twin: the same call before the rule's row changes commits and is broadcast; a second twin: the same update with `BatchSource::Server { notify_from: None }` after the change commits). **W18 `a_room_edit_after_a_reload_continues`** (ruling 31: a room with a restore of its id is parked and loaded again from the store; then a server-code `apply` commits with its own client id (its blocks have the id of the server code's document, not the room's id), and a second restore commits at the next clocks of the room's id (its blocks have the room's id; a client that holds the state before shows both); a restore that deletes a map key does not panic; refuse twin, in the pending form: a client update with a block of the room's id at a clock beyond a gap, then a second client update that fills the gap, with `has_new_blocks_of` bypassed by a test hook: the second update is `invalid_update` and the room reloads (with the hook off, the first update is refused by `has_new_blocks_of` before it can wait)). **W19 `a_restore_in_a_transaction_reloads_the_room`** (ruling 31 (f): a live room with two clients; server code makes a restore inside `db.transaction`; after the commit, the room loads again from the store (a test hook counts the loads: 2); then a client edit and a server-code `apply` on the live room commit: no poison, no `invalid_update`, and both clients and a new load show the version's content plus the two edits). **W20 `an_apply_over_the_budget_is_server_busy`** (ruling 32: `applyBudgetBytes` small in the test; a test hook holds the first apply inside its decode; a second apply whose weight takes the total over the budget gets `server_busy` at once, with no row and no broadcast; after the hook lets the first go, the second, sent again, commits; pass twin: an apply whose weight is under the budget with the first held commits).
- [ ] **Step 2: Wrong bodies** (updates are applied and never committed); run `cargo test -p ferrobase-sync --features test-support --test integration yjs_write::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check W1, W3, W4, W5, W6, W7, W8, W12, W14, W15 (the delete check removed), W16 (the poison removed), W18 (`YDoc::apply` in place of `apply_server_edit` for the restore), W19 (the committed rows applied with `YDoc::apply` in place of the reload), W20 (the budget check removed), W17 (the `source` of `AppendOptions` replaced by `Server` in the batch: the refuse case commits).
- [ ] **Step 4: Run** the same and `--test integration yjs_rooms::` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync crates/ferrobase
git commit -m "sync: the Yjs write path with ack after commit, compaction and park"
```

### Task 11: Awareness

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 7, 9.

**Rules (spec 12.5):** the room keeps an `Awareness`; an `awareness` frame (at most `awarenessBytes`) goes through `apply_from` and to the other connections; a new connection gets `snapshot()` after its `state_reply`; a read-only connection may send awareness; more than `awarenessPerSecond` frames of one connection for one document: the server keeps the newest and sends it at the end of the second (on the clock), and drops the others with no error; awareness frames use the binary bucket and are never refused `rate_limited` (dropped instead); at each leave (`close`, a socket end with or without a close frame, an access loss) the room sends `leave(conn)` to the others. **The null entries do not grow (Task 4i, K10):** y-octo keeps the entry of a client that left, with the content `null`, and has no call that removes an entry; after the room sends `leave(conn)`, the `Awareness` of Task 7 drops the entries of that connection's ids (it builds its y-octo `Awareness` again from the entries that are not null), so the count of entries is at most the ids of the live connections, and `snapshot()` holds no `null` entry.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_awareness.rs`: **A1 `awareness_goes_to_the_others`**. **A2 `a_socket_cut_sends_a_synthetic_leave`** (the TCP stream of one client is dropped with no close frame; the other gets the null states with clock + 1; Review Focus 4). **A3 `another_connections_id_is_not_changed`**. **A4 `over_the_rate_only_the_newest_is_kept`**. **A5 `a_new_connection_gets_the_snapshot`**. **A6 `a_read_only_connection_sends_awareness`**. **A7 `left_entries_do_not_accumulate`** (1,000 connections join, set a state and leave, one at a time, beside one live connection: the room's awareness holds 1 entry after each leave, and the snapshot for a new connection holds the live state only).
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase-sync --features test-support --test integration yjs_awareness::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check A2, A3, A7 (the rebuild after a leave removed).
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync
git commit -m "sync: Yjs awareness with a synthetic leave"
```

### Task 12: Access recompute **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 9, 10; ruling 15; facts Y5, Y8.
- Produces: `Schema::update_dependents_of(&self, collection) -> Vec<CollectionName>` (collections whose update rule names `collection` in an `exists`); `Rooms::on_commit(&self, commit: &Commit)`, called from `Hub::on_commit` after the feeds.

**Rules (spec 14.1):** for each room whose row collection is in the commit's changes, or whose collection is in `dependents_of` or `update_dependents_of` of a changed collection, the room runs `Database::check` (Read, then Update) for each connection off the writer thread; a lost read right → `closed` `not_allowed` and a leave; a change between read-only and edit → a new `state_reply` with the new flag (and an empty diff), so the client sends its kept updates; a deleted row → `closed` `unknown_document` for each connection and the room parks.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_access.rs` (rules that read a `members` collection with `exists`): **P1 `losing_read_closes_the_room_for_the_connection`**. **P2 `gaining_edit_sends_a_state_reply_without_the_flag`** (the client's kept update is then accepted). **P3 `losing_edit_makes_the_connection_read_only`**. **P4 `a_change_of_a_table_that_the_update_rule_reads_rechecks`** (`update_dependents_of`). **P5 `a_deleted_row_closes_with_unknown_document`**. **P6 `a_commit_of_an_unrelated_collection_rechecks_nothing`** (a check counter of the test hook stays 0).
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase-sync --features test-support --test integration yjs_access::`, `cargo test -p ferrobase-data --lib schema` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check P1, P3, P4.
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync crates/ferrobase-data
git commit -m "sync: Yjs rooms recheck access after the commits that matter"
```

### Task 13: Share credentials **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 8-12; rulings 16, 17; fact Y11.
- Produces:

```rust
// crates/ferrobase-sync/src/rooms/share.rs
pub struct ShareClaims { pub document: DocTarget, pub edit: bool, pub share: (CollectionName, RowId), pub package: String, pub expires_at: i64 }
pub trait ShareVerifier: Send + Sync { fn verify(&self, token: &str) -> Result<ShareClaims, AuthRefusal>; }
pub struct ShareSession { pub claims: ShareClaims, pub expiry: Expiry }
// Hub::attach_share_verifier(Arc<dyn ShareVerifier>); Session { …, share: Option<ShareSession> } (a share connection has no User:
// Session for users is unchanged; a share connection has session = None and share = Some); Slots.shares: HashMap<String, usize>
// protocol.rs: ReadyUser becomes Option in Ready (null for share); ReadyAuth.kind "share"
// ferrobase-js: pub fn tokens::verify (made public), re-exported
```

**Rules (spec 14.5):** a `share` hello verifies the token (`invalid_token`, `token_expired` → close 4002); counts against `maxConnectionsPerUser` under `share:<share row id>`; sends `ready` with `user: null`, `auth.kind: "share"`. A share connection: each JSON frame other than `ping` and `token` is refused `not_allowed` before its own handling (ruling 16; so `sub`, `keys`, `agg`, `write`, `call`, `chsub`, `chpub`); a `state_request` for any document other than its own is `closed` `not_allowed`; the open checks that the share row exists in place of the read rule; the role is `edit` or read-only from the claims; each append batch of a share connection is `BatchSource::Share` (the store checks the row); **a share batch must bind the share to this document and its role** (Task 6 fix round 1, review M6: the store's check of `BatchSource::Share` today only finds the share row; Task 13 makes it check that the row names this document and gives the edit role, with a test and its twin); protected keys still hold; the expiry closes the socket with 4002. The binary's `ShareVerifier` verifies with the package's token key (purpose `yjs.share`) and parses the data of ruling 17.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_share.rs` (a test verifier with fixed tokens): **H1 `a_share_hello_gets_ready_with_no_user`**. **H2 `each_json_frame_of_a_share_connection_is_not_allowed`** (one case for each frame kind of protocol 8, including `call`, `chsub` and `chpub`; `ping` passes). **H3 `a_share_opens_only_its_document`**. **H4 `a_read_share_cannot_edit`** (dropped with `read_only`; the edit twin commits). **H5 `deleting_the_share_row_refuses_the_next_append`** (`not_allowed`, then `closed`). **H6 `an_expired_share_closes_4002`** (on the test clock). **H7 `share_connections_count_under_their_share_key`**. **H8 `hello_with_token_and_share_is_invalid_message`**.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase-sync --features test-support --test integration yjs_share::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check each H2 case, H3, H5, H6.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-sync --features test-support` and the client protocol tests — Expected: PASS. Known-breakable: tests that read `ready.user.id` with no check. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync crates/ferrobase crates/ferrobase-js client
git commit -m "sync: share connections open one document with one role and nothing else"
```

### Task 14: Text for search

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 5, 7, 10; ruling 23.

**Rules (spec 17):** after an append of a room whose field has `text`, when no append comes for `yjs.textDelayMs` (on the clock), and at park, the room runs `extract_text` and writes the derived field with `system_write` (one update of the row), then `yjs_mark_text(seq)`; when the text equals the stored text, only the mark moves.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/yjs_text.rs`: **X1 `text_is_written_after_the_delay`** (no write before the clock passes the delay; one after). **X2 `typing_during_the_delay_writes_once`**. **X3 `park_writes_the_text`**. **X4 `a_search_finds_the_text_and_the_row_has_no_text`** (the live search snippet has the word; the `change` frame has no `body_text`). **X5 `the_same_text_moves_only_the_mark`** (no new commit sequence).
- [ ] **Step 2: Wrong body**; run `cargo test -p ferrobase-sync --features test-support --test integration yjs_text::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check X2, X5.
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync
git commit -m "sync: the text of a Yjs document goes into its derived search field"
```

### Task 15: The `yjs` module of `ferrobase:server` **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 6, 7, 10, 13; facts Y11, Y12; rulings 9, 14, 25, 29.
- Produces:

```rust
// crates/ferrobase-js/src/yjs.rs
pub struct YjsTarget { pub collection: CollectionName, pub id: RowId, pub field: String }
/// Who calls: a user (the row rules of that user hold) or full authority (a job, a hook, ctx.admin.db, a registry entry).
pub enum YjsCaller { User(ferrobase_data::User), Full }
pub type YjsFuture<T> = Pin<Box<dyn Future<Output = Result<T, YjsCallError>> + Send>>;
/// The service that server code reaches (the binary implements it over the hub's rooms). Bytes cross as `bytes::Bytes`.
pub trait AppYjs: Send + Sync {
    fn state(&self, caller: YjsCaller, target: YjsTarget, seq: Option<u64>) -> YjsFuture<(bytes::Bytes, u64)>;
    fn apply(&self, caller: YjsCaller, target: YjsTarget, update: bytes::Bytes, expect_seq: Option<u64>, version: Option<String>) -> YjsFuture<u64>;
    fn create_version(&self, caller: YjsCaller, target: YjsTarget, label: Option<String>, kind: VersionKind) -> YjsFuture<(String, u64)>;
    fn versions(&self, caller: YjsCaller, target: YjsTarget) -> YjsFuture<Vec<VersionRow>>;
    fn delete_version(&self, caller: YjsCaller, target: YjsTarget, id: String) -> YjsFuture<bool>;
    fn restore(&self, caller: YjsCaller, target: YjsTarget, version: String, expect_seq: Option<u64>) -> YjsFuture<u64>;
}
// Pool::attach_yjs(Arc<dyn AppYjs>); SideKind::{YjsState, YjsVersions, YjsCreateVersion, YjsDeleteVersion, YjsShareToken} (side requests);
// apply and restore are primitive requests (Request::YjsApply, Request::YjsRestore) so that inside db.transaction they become
// TxRequest::YjsAppend (ruling 14); outside a transaction they call AppYjs.
// crates/ferrobase/src/yjs_service.rs: HubYjs implements AppYjs over Hub::rooms() and the database
/// The code of a failed `yjs.*` call or slice (spec 24), defined here (ruling 29). `Other` keeps a code that is not in
/// the list (it is permanent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YjsErrorCode { Storage, ServerBusy, HookTimeout, ServerError, ReadOnly,
                        NotAllowed, InvalidUpdate, DocumentTooLarge, UnknownDocument, Other(String) }
impl YjsErrorCode {
    /// The code text of spec 24 (`storage`, `server_busy`, …).
    pub fn as_str(&self) -> &str;
    /// True for `storage`, `server_busy`, `hook_timeout`, `server_error`, `read_only` (spec 15.1, the closed list); false
    /// for each other code, `Other` included.
    pub fn is_transient(&self) -> bool;
}
// crates/ferrobase/src/yjs_service.rs (HubYjs) maps the `ServerAppendError` of a slice (Task 10) to the cause:
// `NotAllowed` → `NotAllowed`, `Gone` → `UnknownDocument`, `InvalidUpdate` → `InvalidUpdate`, `TooLarge` →
// `DocumentTooLarge`, `Storage`, `ServerBusy`, `ReadOnly`, `HookTimeout`, `ServerError` → the same name (`Stale` cannot
// come after the first slice: the later slices have no `expect_seq`). ferrobase-js does not name ferrobase-sync.
// YjsCallError gets PartialApply { cause: YjsErrorCode, seq: u64, applied: u32, slices: u32 } (code `partial_apply`,
// spec 24; ruling 29); `cause` is the code of the failed slice. The end of the call limit during the slices is the
// error `timeout` of the call (not a cause; spec 15.1)
// crates/ferrobase-yjs/src/split.rs (ruling 29; built on the raw wire reader of Task 7, never on the engine decoder)
/// The largest slice size: 262,144 bytes. The slice size of the server is `min(yjs.maxUpdateBytes, SLICE_BYTES)`.
pub const SLICE_BYTES: usize = 262_144;
/// Splits an Update V1 into updates of at most `slice_bytes` each, in causal order (Task 7 fix round 2, I2-R1): each
/// struct's origin, right origin, parent id and earlier clock of its own client are in the room's state
/// (`room_state_vector`), in an earlier slice, or in the same slice; applied in order the slices give the state of the
/// whole, and no slice leaves pending content. An update of at most `slice_bytes` gives itself (one slice). A single
/// struct, or a delete set, larger than `slice_bytes` is a slice alone (not refused). `InvalidUpdate` when the whole
/// update would leave pending content on the room's state: a struct or a delete range that needs an id that is in
/// neither the update nor `room_state_vector` (also a group that starts past the room's clock of its client with no
/// Skip), or a dependency loop. `room_state_vector` is the state vector of the room's committed state (fix round 3, M1).
pub fn split_update(update: &[u8], slice_bytes: usize, room_state_vector: &[u8]) -> Result<Vec<Vec<u8>>, DocError>;
// The test-support hook that fails a slice: ferrobase-data `Options::yjs_append_fault` (`YjsAppendFault { nth }`,
// part 1 Task 6), set through the test harness of the server
```

```ts
// client/src/server.d.ts: export const yjs: { state, apply, createVersion, versions, deleteVersion, restore, shareToken, onAppend (Task 16) }
// with the types of spec 15.1; YjsTarget = { collection: string; id: string; field: string }
```

**Rules (spec 15.1, 15.2, 14.1 last bullet):** in a route or an RPC function, `yjs.*` calls check the caller's row rules (read for `state` and `versions`; update for `apply`, `restore`, `createVersion`, `deleteVersion`); in a job, a hook, a registry entry or through `ctx.admin.db`, full authority. A target field of another package is refused (`not_allowed`) unless the calling package names the owner as a required peer. `state` with `seq` uses `yjs_state_at` (`not_retained`). `apply` decodes (`invalid_update`), runs through `Rooms::server_append` (outside a transaction) or `TxRequest::YjsAppend` (inside: the update is applied to a copy of the room's state at the commit (the copy is built inside the row transaction from the store's committed state at the transaction's view: the checkpoint and the `_yjs_updates` log up to its last seq; never from the room's in-memory document, which also holds client updates of an open batch that can still be refused, so an origin that only such a batch holds is not held by the copy; Task 7 fix round 4, I1); `stale_revision` with `seq` when `expectSeq` differs; the row writes of the transaction roll back with it); protected keys may change. `restore` writes a `before_restore` version, then appends `restore_update(current, version)`. **Server client id (ruling 9):** `restore_update` runs on a document with the room's `server_id` (inside a transaction: the copy of the room's state at the commit has the same id), so a restore writes with the id of the current database id. The update that `apply` gets was made by server code with its own client ids: it goes through the checks of Task 10 (`scan_update` first, before any decode, then `has_new_blocks_of` and `has_new_deletes_of` with the room's `server_id`; `AppendOptions::check_server_id` true; a restore sets it false): a new block of the current server id, or a delete of its clocks beyond the room's state, is `invalid_update`; a block that the room holds already passes (server code that applies `state` plus an edit sends the server's blocks again). **Inside `db.transaction` (`TxRequest::YjsAppend`, ruling 14):** the `apply` primitive runs `scan_update` when the request comes, before it sends `TxRequest::YjsAppend` (a refusal throws `invalid_update` in the transaction, and the transaction rolls back as for any thrown error); `has_new_blocks_of` and `has_new_deletes_of` run where the update is applied to the copy of the room's state at the commit, with the room's `server_id`, before the decode of the apply; a refusal there fails the transaction with `invalid_update`. **The copy apply refuses pending content (Task 7 fix round 3, I2-R2):** an update of the slice size or less goes into a transaction whole, with no `split_update`, so the apply on the copy goes through `apply_with_roots` (with the request's `ScannedUpdate`), and `pending: true` (a struct or a delete range that needs an id in neither the update nor the copy) fails the transaction with `invalid_update`: its row writes roll back with it, and no pending content reaches the log. A `restore` in a transaction builds its update on that copy with the room's `server_id` and runs neither check. The server id is not given to server code. **A large `apply` in slices (ruling 29; spec 15.1, 16.4, 24):** outside a transaction, after `scan_update` of the whole update and its server-id checks, the slice size is `min(yjs.maxUpdateBytes, SLICE_BYTES)`; an update of more than the slice size is split by `split_update(update, slice size)` and each slice goes through `Rooms::server_append` in order, each its own batch, with the caller's origin in `AppendOptions::source` (Task 10): a user's call sends each slice as a batch of `BatchSource::Users(vec![that user])`, so `yjs_append` checks the user's update rule for each slice (a user who loses the right between two slices gets `partial_apply` with `cause` `not_allowed`); full authority sends `BatchSource::Server { notify_from }`; the `ServerAppendError` of a failed slice becomes the `cause` by the map of the interface above; the end of the call limit during the slices ends the call with `timeout` and keeps the committed slices (spec 15.1); the first slice has `expect_seq` and `version_label`, the later ones have neither; the result is the seq of the last slice. A failure of the first slice is the error of one `apply` (nothing is in the document); a failure of slice k > 1 stops the import and throws `partial_apply` with `cause` (the code of slice k's failure), `seq` (after slice k − 1), `applied` (k − 1) and `slices`. Inside `db.transaction` (`TxRequest::YjsAppend`) an update of more than the slice size is `update_too_large` before the request is sent. `restore` is not sliced. `split_update` (in `ferrobase-yjs`, ruling 8) reads the wire with the grammar of `scan_update` and copies the bytes of each struct unchanged: a run of structs of one client that starts in the middle of a group becomes a new group with its own start clock; a slice is closed before the struct that would take it over `slice_bytes`; a single struct larger than `slice_bytes` is a slice alone (it is not cut, and it is not refused: a large image or a long insert is valid content); the delete set goes in the last slice (a slice alone when it does not fit, also when it is larger than `slice_bytes`). Between slices the document holds the old content plus a part of the new content (spec 15.1). **Causal order (Task 7 fix round 2, I2-R1).** `split_update` orders the structs topologically before it cuts the slices: the edges are the origin, the right origin and the parent id of each struct (to the struct that holds that id) and the struct before it of the same client; a dependency in `room_state_vector` (the state vector of the room's committed state when the `apply` starts: the state at the store's last seq, never the in-memory document, which also holds client updates of an open batch that a refused batch can drop; Task 7 fix round 3, M1) has no edge. Then it cuts that order into slices by size; a struct's dependencies are in an earlier slice or in the same one, and the structs of one client in a slice are one contiguous run that starts where the earlier slice of that client ended (one group per client per slice). This is always possible within the slice size: a whole update that leaves no pending content on the room has an integration order, so its dependency graph has no loop, and any topological order can be cut at any struct (a struct over the slice size is a slice alone). A dependency in neither the update nor the room (a gap; a Skip; an origin in content that never comes), or a loop, is `invalid_update` before the first slice: the update is refused whole, as Task 10 refuses a pending client update. The committed state only grows between slices (a committed row is never removed; a refused batch rebuilds the in-memory document from the store, which can drop content that was not committed, so the in-memory state is not used), so a dependency in `room_state_vector` stays held. So no committed slice leaves pending content, a `partial_apply` keeps only causally complete slices, and a server append that `apply_with_roots` reports as pending is refused as in Task 10 (there is no server-append exception). The log replays the slices in the same order. `shareToken(...)` signs the token of ruling 17 (the share row must exist; `expiresAt` 1 s to 30 days). Bytes up to the state size cross with the side-request byte path (`requestBytes` in, the buffer or stream answer out). **From Task 6 fix round 1:** (review I6) the `TxRequest::YjsAppend` arm of `outside_request` in `crates/ferrobase-js/src/primitives.rs` gives `unavailable_here` today (`append_outside_transaction`), because a store write there goes around the room; Task 15 routes that arm through `Rooms::server_append` and removes this refusal and its test `a_yjs_append_outside_a_transaction_is_unavailable_here`. (Review M4) an append in the same transaction as the insert of its row gets `Gone` today: the `_yjs_documents` row of the new row is made by `settle` in `finish_batch`, after the requests of the transaction. Task 15 rules on this case, with a test that inserts a row and applies to its new document in one `db.transaction`. **The memory of a restore (Task 7 review M7).** `restore_update` holds about 4 times the state size (the encoded states of the two documents, a scratch copy of each), plus the deep values of the roots that differ, until it returns; the apply budget of ruling 32 does not count it, because a restore is not an apply of a client update. Task 15 either takes a weight for it from the same budget before the restore starts (4 × the current state size plus the version state size, `server_busy` when the budget has no room) or names this bound in the docs of `restore` (Task 22); it rules on one, with a test. The weight also counts the root-kind read of the restore (Task 7 fix round 2, M-a): `root_kinds` keeps about 100 bytes for each struct of a state, and the restore reads two states, so add about 100 B × the struct count of each state, plus the state bytes.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/yjs_api.rs` (an app fixture with `docs` and server code; a sync client in the same server): **J1 `state_and_apply_from_a_route`** (the route reads the state, builds an update with the `yjs` npm package in the bundle, applies it; a connected client gets the `update` frame). **J2 `a_route_for_a_user_without_the_update_rule_is_not_allowed`** (the twin with `ctx.admin.db` path passes). **J3 `expect_seq_stale_revision`**. **J4 `apply_in_a_transaction_rolls_back_with_its_rows`** (Review Focus 6). **J5 `apply_in_a_transaction_commits_with_its_rows`** (one commit sequence; the client gets the `change` of the row and the `update` of the document). **J6 `versions_and_restore_as_new_edits`** (after restore, a client with an offline edit to kept content keeps it, also inside a root whose content is equal in the version and the current document (the Task 7 rule); a `before_restore` version exists). **J7 `state_at_a_seq_and_not_retained`**. **J8 `another_packages_field_needs_the_peer`**. **J9 `share_token_opens_the_document`** (a share client with the token opens it). **J10 `a_restore_writes_with_the_server_id_of_the_database`** (the blocks of the restore's append have `server_client_id(database_id())`). **J11 `apply_with_a_new_block_of_the_server_id_is_invalid_update`** (the test makes the bytes with `server_client_id(database_id())` and gives them to a route; a second case: an update whose delete set names clocks of that id beyond the document's state (owner answer 8): `invalid_update`; twins: the full `state` plus an edit of another id commits, and an update that deletes a server item that the document holds commits). **J12 `apply_in_a_transaction_checks_the_server_id`** (inside `db.transaction` with a row write: an `apply` with a new block of the server id fails with `invalid_update` and the row write rolls back; an `apply` with a client id of `server_id + 2^53` fails with `invalid_update` before any decode; twins: the same transaction with an update of another id commits with its row, and a `restore` in a transaction commits; Task 7 fix round 3, I2-R2: inside `db.transaction` with a row write, an `apply` of an update of the slice size or less whose struct has its origin in content that never comes fails with `invalid_update`, the row write rolls back, no `_yjs_updates` row is written, and then an honest client update commits; twin: the same transaction with held origins commits with its row; Task 7 fix round 4, I1: a client update that a test gate holds in an open batch supplies an origin, and a transaction `apply` whose struct needs that origin fails with `invalid_update` and its row write rolls back; twin: after the gate lets the batch commit, the same transaction `apply` commits with its row). **J13 `a_large_apply_is_sent_as_slices`** (ruling 29: a route applies a fixed update of about 1 MiB (cells of fixed client ids) with `expectSeq`; the store gets one `_yjs_updates` row for each slice (n rows, n = the count that `split_update` gives, at least 4; each row at most 262,144 bytes); a connected client gets one `update` frame for each slice and its state equals the state of the whole update; a client update sent between two slices (held by a test gate on the second slice's append) commits between them; twins: an update of 262,144 bytes or less makes one row, and the same 1 MiB update with a stale `expectSeq` is `stale_revision` with no row). **J14 `a_failure_after_the_first_slice_is_partial_apply`** (`Options::yjs_append_fault` with `nth` = the `yjs_append` transaction of slice 2 fails it: the route gets `partial_apply` with `cause` `storage`, `seq` = the seq after slice 1, `applied` 1, `slices` n; slice 1 and the `before_apply` version are in the store and the room's state, slices 2 to n are not; an `apply` of the same update with no `expectSeq` then commits (slice 1 again as a duplicate, and slices 2 to n), and the state equals the state of the whole update; twin: a failure of slice 1 (the same hook) is the error `storage` of one `apply` and leaves no row and no version; a second case with a permanent cause: the route's user loses the update right after slice 1 (a test gate holds slice 2's append while the test changes the rule's row), so slice 2 is refused and the route gets `partial_apply` with `cause` `not_allowed`, `applied` 1; and `YjsErrorCode::is_transient()` is true for `storage`, `server_busy`, `hook_timeout`, `server_error`, `read_only` and false for `not_allowed`, `invalid_update`, `document_too_large`, `unknown_document` and `Other("some_new_code")`). **J15 `a_large_apply_in_a_transaction_is_update_too_large`** (inside `db.transaction` with a row write: `update_too_large`, the row write rolls back; twin: 262,144 bytes or less commits with its row). In `crates/ferrobase-yjs/tests/split.rs` (and the `mod` line): **L13 `split_slices_are_at_most_the_slice_size_and_give_the_whole`** (fixed updates: one client in one group; many clients, with origins of another client in a later slice; a delete set; a run that is cut in the middle of a group; for slice sizes `SLICE_BYTES` and 65,536 (a `yjs.maxUpdateBytes` below `SLICE_BYTES`): each slice is at most the slice size, `scan_update` of each slice passes, the delete set is only in the last slice, and a document that applies the slices in order has the state of one that applies the whole; an update of at most the slice size gives itself; `SLICE_BYTES` is 262,144). **L14 `a_struct_or_delete_set_over_the_slice_size_is_a_slice_alone`** (a string content of 300 KiB: one slice of more than 256 KiB, not refused, the others at most the slice size; a delete set of more than 256 KiB: the last slice alone). **L15 `a_bad_update_is_not_split`** (a truncated update and a V2 update: `invalid_update`). **L16 `slices_are_in_causal_order`** (I2-R1: an update whose struct of client A has its origin in a struct of client B that the wire order puts after it, with a slice size that puts the two in different slices: the origin struct is in the earlier slice, and a document that applies each slice in order has no pending content after each one (`apply_with_roots` gives `pending: false` for each); the same with a right origin and with a parent id; twin: the same update with an origin in the room's state vector and no struct for it in the update splits and each slice leaves no pending content; refusals: an origin in neither the update nor the room; a Skip that a later struct needs; a group that starts past the room's clock of its client with no Skip (Task 7 fix round 3, M2); a delete range in neither the update nor the room (M2); a dependency loop (two structs whose origins name each other, M2): `invalid_update`, no slice). **J16 `a_large_apply_leaves_no_pending_content`** (I2-R1: the J13 update built so that a cross-client origin crosses a slice boundary in wire order: every slice commits, `apply_with_roots` gives `pending: false` for each, and a client update sent between two slices commits; the W-pending twin of Task 10: a route `apply` whose struct has its origin in content that never comes is `invalid_update` with no row and no slice, and then an honest client update commits and is broadcast).
- [ ] **Step 2: Wrong bodies** (`HubYjs` refuses each call; `split_update` gives the whole update as one slice); run `cargo test -p ferrobase --features test-support --test integration yjs_api::`, `cargo test -p ferrobase-yjs --test integration split::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check J2, J3, J4, J8, J11, J12, J13 (no split), J14 (the `partial_apply` mapping removed; the user origin of the later slices replaced by `Server`: the `not_allowed` case commits), J15 (the size check in a transaction removed), L13 (the limit check off by one struct), L16 and J16 (wire order in place of the causal order; the check of a dependency outside the update and the room removed; the group-start check removed; the delete-range check removed; the loop check removed: each fails its own L16 case), J12 (the `pending` check of the copy apply removed: the pending case commits; the copy built from the room's in-memory document in place of the store's committed state: the open-batch case of I1 commits).
- [ ] **Step 4: Run** the same, `cargo test -p ferrobase-js --features test-support`, `cargo test -p ferrobase-yjs`, `pnpm --dir client exec tsc --noEmit` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase crates/ferrobase-yjs client
git commit -m "js: the yjs module of server code: state, apply (large updates in slices), versions, restore, share tokens"
```

### Task 16: The after-append trigger

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 10, 15; rulings 18, 19; fact Y12.
- Produces: `yjs.onAppend('<collection>.<field>', handler, { delayMs })` (JS); `RegistrationKind::YjsTrigger`; `Registrations::yjs_triggers: BTreeMap<(String /*package*/, String /*collection.field*/), YjsTriggerEntry { delay, job_name }>`; the room's trigger timer; the start scan with `yjs_pending_triggers`.

**Rules (spec 15.3):** at load: the field must be a `yjs` field of the calling package (else a load error), one trigger for each field (`yjs_trigger_taken`), `delayMs` at least 1,000 (default `yjs.appendDelayMs`). The room: after an append, when no append comes for `delayMs` (on the clock), and before a park, it enqueues the job `yjs:<collection>.<field>` of the package with payload `{ target, seq, fromSeq }` and key = the document id, unless a job of that key is `waiting` or `running`; appends during a run make one more job after it ends. The job wrapper calls the handler, then `yjs_mark_notified(seq)` when it ended with no error. A `yjs.apply` from the job's own call passes `notify_from: Some(seq)` (ruling 19). At start (after `Jobs::start_with_source`), each pending document of a field with a trigger is enqueued.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/yjs_trigger.rs` (a test clock through the harness): **G1 `the_trigger_runs_after_the_delay_once`** (three appends inside the delay make one job with `fromSeq` 0 and `seq` 3). **G2 `appends_during_a_run_make_one_more_job`**. **G3 `a_failed_handler_runs_again_and_notified_stays`**. **G4 `a_restart_enqueues_pending_documents`** (a stop before the job; the next start enqueues it). **G5 `the_handlers_own_apply_does_not_trigger_again`**. **G6 `a_second_trigger_is_a_load_error`**. **G7 `park_runs_a_pending_trigger_first`**.
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test integration yjs_trigger::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check G2, G3, G5.
- [ ] **Step 4: Run** the same and `--test integration yjs_api::` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase-sync crates/ferrobase client
git commit -m "js: yjs.onAppend, a debounced at-least-once trigger for each document"
```

### Task 17: The Yjs API of Rust packages

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 15, 16; ruling 20.
- Produces: `PackageContext::yjs() -> PackageYjs` (full authority, the package's own fields and its required peers'); methods `state`, `apply`, `create_version`, `versions`, `delete_version`, `restore`, `share_token`; `RustPackage::yjs_triggers()` (a default method giving `Vec<RustYjsTrigger { field, delay, handler }>`), whose handler runs as a tokio task under the call limit, with the same at-least-once rule.

**Rules (rulings 9, 29):** `apply` and `restore` go through the same path as Task 15: the block and delete checks with the room's `server_id`, and a restore with that id; an `apply` update of more than the slice size goes in slices (`split_update`, Task 15; full authority, so each slice is a `BatchSource::Server` batch), and a failure after the first slice is `YjsCallError::PartialApply { cause, seq, applied, slices }`. `PackageYjs` gives no server id to the package. A Rust package builds its update bytes through `ferrobase-yjs` (ruling 8: it does not name `y-octo`).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/rust_yjs.rs` (and the `mod` line) with `fbtest` (a `yjs` field in its schema): **U1 `a_rust_package_reads_and_applies`** (a connected client gets the update; the package's update has a fixed client id below 2^32). **U2 `a_rust_trigger_runs_once_after_the_delay`**. **U3 `a_field_of_a_package_that_is_not_a_peer_is_refused`**. **U4 `a_rust_apply_with_a_new_block_of_the_server_id_is_invalid_update`** (twin: U1). **U5 `a_large_rust_apply_is_sent_as_slices`** (ruling 29: the package applies a fixed update of about 1 MiB; the store gets one row for each slice, each at most 262,144 bytes, and a connected client's state equals the whole; `Options::yjs_append_fault` on slice 2's transaction gives `PartialApply` with `cause` `storage` and `applied` 1; twin: U1, one row).
- [ ] **Step 2: Wrong bodies**; run `cargo test -p ferrobase --features test-support --test integration rust_yjs::` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check U3, U4, U5 (the `PartialApply` mapping removed).
- [ ] **Step 4: Run** the same and `--test integration rust_packages::` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-packages crates/ferrobase-pkg-fbtest crates/ferrobase
git commit -m "packages: Rust packages read, edit and react to Yjs documents"
```

### Task 18: The client wire and provider

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 8-13; ruling 21. Network: `pnpm --dir client add --save-peer yjs@13.6.33 y-protocols@1.0.6` (and as dev dependencies for the tests).
- Produces:

```ts
// client/src/yjs/wire.ts: encodeFrame(frame), decodeFrame(bytes) (the layout of Task 8), chunk headers
// client/src/yjs/provider.ts
export type ProviderStatus = 'loading' | 'synced' | 'offline' | 'readOnly' | 'closed'
export interface YjsProvider { readonly status: ProviderStatus; on(event: 'status' | 'closed', fn: (…) => void): () => void; readonly synced: Promise<void>; close(): void }
// connection.yjs.open(documentId: string, doc: Y.Doc, options?: { awareness?: Awareness }): YjsProvider
export const UPDATE_BATCH_MS = 30; export const AWARENESS_MS = 100
```

**Rules (spec 12.3-12.6, 13.2, 21):** the provider subscribes to `doc.on('update')` (not its own remote updates), merges local updates for `UPDATE_BATCH_MS`, numbers them (the client counter), sends whole or chunked (the first update after a `state_reply` may be large; later local changes over `maxUpdateBytes` are split by Yjs transaction), keeps each until its `ack`, answers `chunk_ack`, paces awareness to one frame each `AWARENESS_MS`, re-sends after `rate_limited` with `RATE_RETRY_MS`, keeps dropped updates when `read_only` and sends them after a `state_reply` without the flag, and at reconnect sends `state_request` with its state vector and then its diff against the server's state vector. It refuses a doc whose `clientID` is in the server range, `clientID >= 2 ** 32` (ruling 9: the server id depends on the database id, so the client cannot know it; JavaScript Yjs makes ids below 2^32, so only an id set by hand is refused), before it sends a frame. The server refuses a new block of the current server id, or a delete of its clocks beyond the room's state, with `invalid_update` (Task 10); the provider treats it as each other `invalid_update`. In this task the provider keeps the refused update in its list of updates with no ack (spec 11.2 step 7); Task 19b makes an `invalid_update` "refused for good" (ruling 28), because that needs the local store of Task 19. `connection.ts` sets `binaryType = 'arraybuffer'`, gives binary messages to the Yjs router and arms the keepalive for them.

- [ ] **Step 1: Write the failing tests:** `client/tests/yjs-wire.test.ts`: **CW1** the frame bytes equal the Rust test X1's bytes (the same fixed frames). `client/tests/yjs-provider.test.ts` (the fake socket): **CP1 `open_sync_and_status`**; **CP2 `local_updates_batch_for_30_ms`** (fake timers of vitest); **CP3 `an_update_stays_until_its_ack`** (a reconnect before the ack sends the diff that holds it); **CP4 `read_only_keeps_updates_and_sends_them_later`**; **CP5 `a_large_first_diff_is_chunked_with_the_window`**; **CP6 `awareness_is_paced`**; **CP7 `a_client_id_in_the_server_range_is_refused`** (`clientID` 2^32 is refused and no frame goes out; the twin with 2^32 - 1 opens).
- [ ] **Step 2: Wrong bodies**; run `pnpm --dir client exec vitest run tests/yjs-wire.test.ts tests/yjs-provider.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check CP3, CP4, CP7.
- [ ] **Step 4: Run** the same, `pnpm --dir client exec tsc --noEmit`, `pnpm --dir client exec vitest run tests/connection.test.ts` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add client
git commit -m "client: the Yjs wire and provider over the sync socket"
```

### Task 19: The local store, offline creation, recoverable work and the end-to-end tests

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 18; facts Y15.
- Produces: the local store (`YjsStore { load(id), save(id, state, unacked), recoverable(), discard(id) }`) in the IndexedDB queue database (version 2, store `yjs`) and in the SQL queue file (table `yjs_documents (id TEXT PRIMARY KEY, state BLOB, unacked BLOB, recoverable INTEGER)`; Task 19b adds the column `refused` to this unreleased `CREATE TABLE` and the field `refused` to the IndexedDB entry); `connection.yjs.recoverable(): Promise<{ id: string; state: Uint8Array; kind: 'gone' | 'refused' }[]>` (in this task each entry has the kind `'gone'`; Task 19b adds `'refused'`); `useYjsDocument(documentId)` in `@ferrobase/client/yjs` (React).

**Rules (spec 13):** `open` loads the local state first (the document shows offline); the store has the scope of `QueueStorage` and is deleted with it at sign-out and at a change of user; it compacts its entries at load. Offline creation: an insert with a client id for the `yjs` field; `state_request` gets `unknown_document` until the insert's `writeResult`, then the provider sends it again. A document that is `unknown_document` after its insert was applied is kept as recoverable. A document refused for good (ruling 28) is Task 19b's.

- [ ] **Step 1: Write the failing tests:** `client/tests/yjs-store.test.ts`: **CS1 `a_document_loads_offline`** (IndexedDB through the test shim that the queue tests use, and the SQL driver of the SQL queue tests); **CS2 `sign_out_deletes_the_documents`**; **CS3 `a_gone_document_is_recoverable`**; **CS4 `offline_creation_waits_for_the_insert`**. E2E (`e2e/yjs.spec.ts`, against `ferrobase test-server` of the example or a fixture app): **E1 `reconnect_after_a_server_restart_with_offline_edits`** (record 9.1 end to end: two clients, one offline edits, the server restarts, the client reconnects; both converge and the offline edit is there); **E2 `reconnect_after_compaction`** (`yjs.compactMaxRows` 2 by flag).
- [ ] **Step 2: Wrong bodies**; run `pnpm --dir client exec vitest run tests/yjs-store.test.ts` and the e2e command that the README names for the socket — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check CS2, CS3.
- [ ] **Step 4: Run** the same and the queue tests (`tests/idb-queue.test.ts`, `tests/sql-storage.test.ts`; the version 2 upgrade) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add client e2e
git commit -m "client: the local Yjs store, offline creation, recoverable work and useYjsDocument"
```

### Task 19b: A refused update is refused for good **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 8 (`Limits::yjs.read_limits`), 10 (W16: an apply error poisons and reloads the room), 18, 19 (the local store, `recoverable`, `useYjsDocument`); rulings 25, 28; spec 13.4; `e2e/dev-server.ts` (the model of a server for one spec: the copy of a fixture app, the module links, the ready line); `client/src/testing.ts` (the ready line of `test-server`).
- Produces:

```ts
// client/src/yjs/provider.ts
export type ProviderStatus = 'loading' | 'synced' | 'offline' | 'readOnly' | 'refused' | 'closed'
// client/src/yjs/store.ts: YjsStore gets markRefused(id) (writes the entry with refused = true, the local state and the
// updates with no ack); load(id) gives { state, unacked, kind: 'live' | 'gone' | 'refused' }; recoverable() lists the
// 'gone' and the 'refused' entries, each with its kind; discard(id) removes the entry
// The entry keeps its kind in a separate value: this task edits the unreleased `CREATE TABLE yjs_documents` of Task 19
// (`client/src/sql-storage.ts`) to add the column `refused INTEGER NOT NULL DEFAULT 0` beside `recoverable`
// (recoverable = 1 and refused = 0: gone; recoverable = 1 and refused = 1: refused), and the IndexedDB entry of Task 19
// (`client/src/idb-queue.ts`, store "yjs") gets a field `refused: boolean` beside `recoverable`. The two stores are new
// in Task 19 (not released), so no upgrade step.
// connection.yjs.recoverable(): Promise<{ id: string; state: Uint8Array; kind: 'gone' | 'refused' }[]>
// client/src/yjs/provider.ts: the provider keeps each Y.Doc that holds refused state in an in-memory WeakSet<Y.Doc>
// that lives as long as the provider (never in the store). Before discard(id), open(id, doc) with such a doc succeeds:
// it loads the local state, gives the status 'refused' and sends no frame. After discard(id), open(id, doc) with a doc
// in the WeakSet throws `refused_state`. After a page reload no old doc object exists: the store entry (until discard)
// or nothing (after discard) decides.
```

```rust
// crates/ferrobase/src/test_server.rs: TestServerArgs gets `yjs_max_structs: Option<usize>`; crates/ferrobase/src/main.rs:
// the TestServer command gets `#[arg(long, hide = true, value_name = "N")] test_yjs_max_structs: Option<usize>`.
// It sets Limits::yjs.read_limits.max_structs, and so the integration step budget (32 × n), for the e2e test E3.
// Bound: 1 <= n <= PRODUCTION_READ_LIMITS.max_structs (1,000,000); out of the bound: invalid_config at the start.
```

**Rules (ruling 28; owner, 2026-12-22, answer 9; the mark until discard and the new doc: controller rulings):**
- An `error` frame `invalid_update` for an update of the provider is "refused for good" (spec 13.4), whatever its cause (a decode limit, the step budget, a server-id check). The provider then, before it does anything else for that document: (1) sends no more `update` frames and no reconnect diff of that document, on this connection and on later ones (no room reload loop); it sends `close` for the document; (2) writes the local state, with the refused edits and each later local edit, to the store with the refused value (`markRefused`), so `connection.yjs.recoverable()` lists it with the kind `refused`; (3) sets the status `refused` and emits `status`; the app shows it to the user (the docs of Task 22 say so).
- The mark holds across a page reload: `open` of a document whose entry is `refused` loads the local state, gives the status `refused` and sends no frame for it. Only `discard(id)` of the recoverable entry ends it.
- Until the discard, the recoverable entry is the only copy of the refused edits and of each edit typed after the refusal: the local document stays usable, and each edit goes into the entry, not to the server. `discard(id)` drops all of them (the README of Task 22 tells the app to export or merge first).
- The doc of a refused document (controller ruling, 2026-12-22): the provider keeps each `Y.Doc` that holds refused state in an in-memory `WeakSet<Y.Doc>` that lives as long as the provider; it does not keep them in the store. Before `discard(id)`, an open with the same doc succeeds: it loads the local state, gives the status `refused` and sends no frame (no resend). After `discard(id)`, `open(id, doc)` with a doc in the WeakSet throws `refused_state` and sends no frame; the app opens with a new `Y.Doc` (a new client id), which sends `state_request` with an empty state vector and loads the server state. So the old client id never sends its refused items again (a later update of that id would have a clock gap, spec 26 gate item 2). After a page reload no old doc object exists: the store entry (until discard) or nothing (after discard) decides. Cost if wrong: a doc that the app serializes and rebuilds keeps the old client id, and the WeakSet does not catch it; its refused items then go to the server again and are refused again (one more room reload, and the status `refused` again).
- `load(id)` tells a refused entry from a gone one by the separate `refused` value (above), never by the state bytes.
- The server: no change in the room logic (the room reloads once after the refusal, Task 10 W16). The server change of this task is the test option of `ferrobase test-server`.
- `--test-yjs-max-structs` exists, of the binaries, only in `ferrobase test-server` (ruling 25: the limits are not settings): `serve` and `dev` have no such option, so clap refuses it as an unknown argument. In `test-server`, `n` is bounded: 1 ≤ n ≤ `PRODUCTION_READ_LIMITS.max_structs`; a value out of the bound is `invalid_config` at the start (a test server can never be given a higher limit than production).
- **The e2e harness (review I2).** `e2e/playwright.config.ts` starts one `ferrobase serve` through `start-server.sh` for all specs; a low `max_structs` there would break the other specs, and `serve` has no such option. So E3 starts its own server: `e2e/yjs-server.ts` exports `startYjsServer(maxStructs: number)`, which copies `e2e/fixture-yjs` to a temp dir (mode 0700), links its modules as `e2e/dev-server.ts` does, and spawns `target/release/ferrobase test-server --app <copy> --test-yjs-max-structs <n>` with the empty PATH and the test HOME of `start-server.sh`. It reads the ready line (`{"event":"ready","url":...}`): test-server binds a free port, so there is no fixed port and no second `webServer` entry. It makes the user through the control route `/_test/user`, which answers `{"id", "token"}`; the page gets the token as `fixture-dev` does: `giveToken` (an init script that sets `globalThis.__ferrobaseE2eToken`, `e2e/dev-server.ts`), read by the fixture's `lib/db.ts` for the `hello` of its connection. For the offline step it starts `startProxy(<port of the ready line>)` of `e2e/proxy.ts` (a free port) and gives page A the URL of the proxy; `proxy.cut()` plus `proxy.holdSockets()` make page A offline (the socket closes and a new socket waits), and `proxy.release()` brings it back. Page B uses the ready-line URL with no proxy. It stops the child by the end of its stdin in `test.afterAll`, and the server removes its data dir. The spec runs in the one Playwright project of `playwright.config.ts` (one worker) and uses these URLs, not `baseURL`.
- **Where `yjs` resolves for the fixture.** `linkModules` of `e2e/dev-server.ts` links each entry of `example/node_modules` into the copy of the fixture app. `yjs` is a peer dependency of `@ferrobase/client/yjs` (Task 18) and is not in `example/package.json` today. This task adds `yjs` (the version of the client's peer range, 13.6.33) to the dependencies of `example/package.json`, with its `example/pnpm-lock.yaml` entry, so that the link finds it. (Task 21's reference package in `example/` uses it too.)
- **The fixture page.** `e2e/fixture-yjs/app/doc.tsx` opens the document of its `?id=` with `useYjsDocument`, binds a `<textarea data-testid="yjs-text">` to the `Y.Text` `body` of the document, shows the provider status in `data-testid="yjs-status"`, lists `connection.yjs.recoverable()` (id and kind) in `data-testid="yjs-recoverable"` with its text in `data-testid="yjs-recoverable-text"`, and has a button `data-testid="yjs-discard"` that calls `discard(id)` and opens the document again with a new `Y.Doc`. `e2e/fixture-yjs/packages/docs` declares the `docs` collection (a title and the `yjs` field `body`, with an open update rule for signed-in users) and a seed with one `docs` row with a title and no `yjs` content (the seed does not write the `yjs` field). `e2e/fixture-yjs/lib/db.ts` makes the connection with the token of `__ferrobaseE2eToken`, as `e2e/fixture-dev/lib/db.ts` does.
- **The `n` of E3.** E3 pastes a 1 MB text (one long item) and then makes k = 200 single-character edits at spaced places. By spec 26 "about n_chars × k / 2,048 steps", the apply of the 200 edits takes about 1,000,000 × 200 / 2,048 ≈ 97,700 steps. The step budget is 32 × n, so a refusal needs n below about 3,000; the decode of the update (the 200 inserts and the splits of the long item) needs n of about 250 or more. Window: about 250 ≤ n ≤ 3,000. E3 uses n = 1,000 (budget 32,000 steps); the paste of 1 MB, one struct, applies.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase/tests/yjs_test_server.rs` (the real binary, as `tests/test_server.rs`; a `mod` line in `tests/main.rs`): **T1 `serve_and_dev_refuse_the_test_yjs_option`** (`ferrobase serve … --test-yjs-max-structs 10` and `ferrobase dev … --test-yjs-max-structs 10` each exit with a non-zero status and an unknown-argument message, and start no server). **T2 `test_server_takes_the_test_yjs_option`** (`ferrobase test-server --app e2e/fixture-yjs --test-yjs-max-structs 10` prints its ready line. The implementer first reads in `vendor/y-octo/src/doc/read/` whether y-octo refuses at a struct count above `max_structs` or at `max_structs`, writes the line in a comment of the test, and sets the twins from it: with "above", an update of 11 structs is `invalid_update` and the twin of 10 structs commits; with "at", an update of 10 structs is `invalid_update` and the twin of 9 commits. The twin with no option commits the refused shape). **T3 `the_test_yjs_option_is_bounded`** (0 and 1,000,001 each give `invalid_config` at the start and no ready line; the twins 1 and 1,000,000 start). `client/tests/yjs-provider.test.ts`: **CP8 `an_invalid_update_is_refused_for_good`** (the fake socket answers the provider's update with `error` `invalid_update`: the status becomes `refused`; the provider sends `close` for that document and no further `update` of it, also after a later local edit and after a reconnect (the frames of the fake socket after the reconnect hold the `state_request` of another open document and no frame of this one); `connection.yjs.recoverable()` lists the document with a state that holds the refused edit and the later edit; a new provider of the same document over the same store gets the status `refused` and sends no frame; after `discard(id)` a new open with a new `Y.Doc` sends `state_request` with an empty state vector; the twin: an `error` `rate_limited` is sent again after `RATE_RETRY_MS` and does not mark the document). **CP9 `an_open_with_a_doc_that_holds_refused_state_is_refused_after_discard`** (after CP8's refusal, before `discard(id)`: `open(id, sameDoc)` succeeds, gives `refused` and the fake socket gets no frame; after `discard(id)`: `open(id, sameDoc)` throws `refused_state` and the fake socket gets no frame; the twin with a new `Y.Doc` opens and sends `state_request` with an empty state vector; a new provider object (as after a page reload) with no entry opens `sameDoc` with no throw, because its WeakSet is empty: the documented cost of the ruling). `client/tests/yjs-store.test.ts`: **CS5 `a_refused_entry_is_not_a_gone_entry`** (in the IndexedDB store and in the SQL store: `markRefused` gives `load(id).kind` `refused`, a gone entry gives `gone`, and `recoverable()` lists each with its kind; a page reload of the store (a new store object over the same storage) keeps the kinds; `discard(id)` removes the entry). E2E (`e2e/yjs-refused.spec.ts`, its own server from `startYjsServer(1000)` (the window and the value of `n`: the rule above); page A through the proxy): **E3 `a_refused_edit_is_kept_as_recoverable_work`** (page A opens the seeded document on `doc.tsx` online and pastes the 1 MB text in one edit (it commits: `yjs-status` `synced`); then page A goes offline (`proxy.cut()`, `proxy.holdSockets()`) and types 200 single characters at spaced places of the long item, so that the reconnect diff holds all of them; `proxy.release()`: the diff splits the long item; the server answers `invalid_update`; `yjs-status` shows `refused`; after a page reload the typed text is in `yjs-text`, and `yjs-recoverable` lists the document with the kind `refused` and the typed text; page A types more and the new text is in the recoverable entry; page B (a second context, the same user) opens the document and sees the pasted text and no part of the typed text, types its own edit, and it commits (B's status `synced` after a reload); page A clicks `yjs-discard`: the entry is gone from `yjs-recoverable`, a new `Y.Doc` opens, `yjs-status` shows `synced`, and `yjs-text` holds the server state with the pasted text, B's edit and no part of A's refused text).
- [ ] **Step 2: Wrong bodies** (the provider treats `invalid_update` as today; `open` takes any doc; the option is parsed and not used); run `pnpm --dir client exec vitest run tests/yjs-provider.test.ts tests/yjs-store.test.ts`, `cargo test -p ferrobase --test integration yjs_test_server::` and `pnpm --dir e2e exec playwright test yjs-refused.spec.ts` — Expected: FAIL on CP8, CP9, CS5, T2, T3 and E3 (T3: the wrong body has no bound, so 0 and 1,000,001 start).
- [ ] **Step 3: Implement.** Mutation-check CP8 (the stop of the resend removed; the mark not written), CP9 (the `refused_state` check removed), CS5 (the kind read from `recoverable` only), E3 (the mark not read at open), T1 (the option added to `serve`), T3 (the upper bound removed).
- [ ] **Step 4: Run** the same, `pnpm --dir client exec tsc --noEmit`, and `cargo test -p ferrobase --test integration serve_settings::` — Expected: PASS. Known-breakable: tests that list each `ProviderStatus` value; tests that list the options of `test-server`; `crates/ferrobase/tests/fixtures/keys.txt` is not changed (the option is no settings key). Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add client e2e crates/ferrobase example/package.json example/pnpm-lock.yaml
git commit -m "client: an update that the server refuses is refused for good and kept as recoverable work"
```

### Task 20: Durability tests: backup restore and a crash after ack

**Files:** `crates/ferrobase/tests/yjs_durability.rs`.

**Interfaces:**
- Consumes: Tasks 10, 13, 15 (a server edit is a `yjs.restore` through a route of the Task 15 fixture); ruling 9; facts Y13, Y16, Y18.

**Rules (ruling 9; spec 26, S2 cases 2 and 3):** `synchronous` stays NORMAL (owner, 2026-12-22). A "power loss" in a test is an image: the test stops the child with SIGSTOP, copies `data.sqlite`, `data.sqlite-wal` and `data.sqlite-shm` (the `open` mark is in the copy), sends SIGCONT, lets more server and client edits be acked, kills the child with SIGKILL and puts the image in place. The image lost acknowledged commits, as a power loss with NORMAL can; the next start is unclean, so `mark_open` gives a new database id (as the S2 spike did with its WAL image).

- [ ] **Step 1: Write the failing tests** (and the `mod` line): **S2 `backup_restore_then_newer_clients_merge`** (spike S2 case 1 as a test: a `ferrobase serve` child; appends; `ferrobase backup` online; more appends acked; stop; `ferrobase backup restore`; start; the client with newer local state reconnects and sends its diff; each of its own edits is in the document; Review Focus 2). **S2b `a_restore_gives_a_new_server_id_and_a_lost_server_edit_converges`** (S2 case 2: after the backup a server edit (a restore of a version) is acked to the client; `ferrobase backup restore`; start: the database id and the server id are new; a new server edit; the client reconnects and sends its diff with the lost server edit of the old id: the server accepts it; the server's state and the client's state have equal content, and the client has the new server edit). **S3 `a_power_loss_gives_a_new_server_id_and_converges`** (S2 case 3 with the image of the rules: a server edit and client edits after the image are acked; after the image is put in place and the child starts, the server id is new; a new server edit; the client reconnects: equal content, and no acked client edit is lost). **S1 `an_acked_update_survives_a_kill`** (the child is killed with SIGKILL after the client read the `ack`; after a restart the update is in the state). **S1b `an_unacked_update_is_sent_again`** (the kill comes while the store's append is held by a test gate of the child, so no ack was sent; after the restart the client sends it again and gets its ack once).
- [ ] **Step 2:** Run `cargo test -p ferrobase --features test-support --test integration yjs_durability::` — a pass at once is mutation-checked: in S1 the implementer moves the ack before the commit in the room (a scratch change), sees S1 fail, and puts it back; in S2b and S3 the implementer makes the room keep the server id of the first load (a scratch change: `server_client_id` of a fixed value), sees S2b and S3 fail on the content check, and puts it back.
- [ ] **Step 3: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase/tests/yjs_durability.rs crates/ferrobase/tests/main.rs
git commit -m "test: Yjs edits survive a kill after their ack, a backup restore and a lost WAL tail"
```

### Task 21: The reference package (after 2d-4 merges)

**Files:** `example/packages/drive-ref/**`.

**Interfaces:**
- Consumes: Tasks 15, 16, 19; the `convert` module of 2d-4 (`convert.read`, `convert.write`, `convert.text`); ruling 22.

**Rules (spec 16, a reference, not core):** a package `drive-ref` with the `items` collection of spec 16.1 (a `yjs` field with a ProseMirror-like layout of `paragraph` nodes only, `body_text`, `file`, `source`, `export_seq`, `export_inputs`, field write rules that no user passes), an `onAppend` handler that exports a docx through `convert.write` and publishes it by the rule of spec 16.2 (a slow export never overwrites a newer one), the route `GET /items/:id/file` with `ETag` and `If-None-Match` (spec 16.3), and `PUT /items/:id/file` with `If-Match` (428 without; 412 on `stale_revision`; the upload maps paragraphs to an update that `yjs.apply` takes with `expectSeq` and `version: 'Before upload'`) (spec 16.4). The upload calls `yjs.apply` outside `db.transaction` (a large update goes in slices, ruling 29), then sets `source` in its own write; on `partial_apply` with a transient `cause` (`storage`, `server_busy`, `hook_timeout`, `server_error`, `read_only`) it calls `yjs.apply` again with the same update and no `expectSeq`, and answers success with the new tag when that commits, else 503 with the current tag and no change of `source`; with a permanent `cause` it does not call again and answers with the error of the cause (`not_allowed` 403, `unknown_document` 404, `document_too_large` 413, `invalid_update` 422, any other cause 500) and no change of `source` (spec 16.4, "A partial import"). A `timeout` of the handler's call limit during the slices is not a cause: the call ends, the committed slices stay, and the next `PUT` finishes the import (spec 16.4, "The call limit during a large upload"). A test route `GET /items/:id/seq` returns the `seq` of `yjs.state` (F6). Its map is the smallest that the tests need; it is not a product.

- [ ] **Step 1: Write the failing tests** in `example/packages/drive-ref/server/drive-ref.test.ts` (vitest with `startServer`): **F1** an edit, the clock past the delay, `GET` gives a docx whose text (`convert.text`) is the edit; **F2** `GET` with the `ETag` gives 304; **F3** `PUT` with the current tag changes the document and a connected provider sees it; **F4** `PUT` with an old tag is 412 with the current tag; **F5** `PUT` with no `If-Match` is 428; **F6** (ruling 29) `PUT` of a fixed docx whose update is more than 1 MiB, with the current tag: the document gets it as more than one append: the document sequence of `yjs.state` (read in the package's test route `GET /items/:id/seq`, which returns the `seq` of `yjs.state`) grows by more than 1 between before and after the `PUT`, with no other writer (the slice sizes are proved by Task 15 J13 and L13, not here), a connected provider's text equals the upload, `source` is the uploaded file, and the version `Before upload` exists; twin: the same `PUT` with an old tag is 412 and the sequence does not grow; **F7** (ruling 29) the partial path of the upload: the test server cannot fail a slice on order, so the upload handler takes its `yjs` module as an argument, and the test calls it with a test double whose first `apply` throws `partial_apply`: (a) `cause` `storage`, `applied` 1: the handler calls `apply` again with the same update and no `expectSeq` and answers success with the new tag; when the second call throws too, it answers 503 with the current tag and writes no `source`; (b) `cause` `not_allowed` (permanent): the handler does not call `apply` again (the double counts the calls: 1), answers 403, and writes no `source`; (c) `cause` `hook_timeout` (transient) and a second call that throws `partial_apply` again: two calls, 503; (d) a `cause` that is not in the list (`some_new_code`): one call, 500, no `source`. (The real partial outcome of the server is proved by Task 15 J14 and Task 17 U5.)
- [ ] **Step 2:** Run `pnpm --dir example run test:server` with a release binary — Expected: FAIL.
- [ ] **Step 3: Implement** the package.
- [ ] **Step 4: Run** the same — Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add example
git commit -m "example: a reference package that exports and uploads a Yjs document as docx"
```

### Task 22: Docs and the full suites

- [ ] **Step 1:** `README.md`: "Sync protocol" (the binary frame, its kinds, chunks, the binary bucket, the `hello` `share` field), "Collaborative documents" (the `yjs` field and `derived` text, rooms, offline, versions, restore, access, share credentials, the durability caveat of spec 19 with the S6 number: `synchronous` = NORMAL (owner, 2026-12-22), so a power loss can lose the last acknowledged commits (not a crash of the process); the next start gives a new database id and a new server client id, and the clients that hold the lost edits send them again; after a restore by hand of the files of a cleanly stopped database, the operator runs `ferrobase data new-id`, also for Yjs documents, because such a restore keeps the database id and thus the server client id (ruling 9)), "The exports of `ferrobase:server`" (`yjs`), "Limits and flags" (each `yjs.*` key and flag; the fixed decode limits of ruling 25 and the integration step budget, with what they refuse: a document of more than 1,000,000 structs, and an update that splits long items, for example 1,000 edits in a 100 MB item), "Sync errors" (each Yjs code of spec 24, with the `invalid_update` cases of ruling 9 and the delete-set case, and `partial_apply`), large `apply` updates (ruling 29: an update over the slice size, `min(yjs.maxUpdateBytes, 262,144)`, is applied as slices, so client edits commit between them; a single struct or a delete set larger than the slice size is a slice alone, not refused and not bounded by 256 KiB, and it can stall typing; the delete set comes in the last slice, so between slices and after a `partial_apply` the document holds the old content plus a part of the new, which other users see and an `onAppend` export can publish; the import is not atomic; only the first slice has the `expectSeq` check; `partial_apply`, its `cause` and the closed list of spec 15.1 (transient: `storage`, `server_busy`, `hook_timeout`, `server_error`, `read_only`; permanent: `not_allowed`, `invalid_update`, `document_too_large`, `unknown_document`, any other code), how to finish or undo a partial import, and that the end of the call limit during the slices is `timeout` with the committed slices kept; inside `db.transaction` such an update is `update_too_large`; a `restore` is one append and is not sliced, and a large restore was not measured: it can stall typing as a one-update import did), the WAL checkpoint (ruling 30: no checkpoint in a writer commit; the checkpoint task, `PASSIVE` from 1,000 frames and `RESTART` from 4,000, with the 5 s busy wait of the store's connections; the writer waits behind a `RESTART` (at a large compaction, a wait of about 100 ms was measured); a long reader can hold a `RESTART` and the writer behind it up to 5 s; the S4 bounds), the Rust package part (`PackageContext::yjs`, `yjs_triggers`), the engine (y-octo 0.5.0 and y-octo-core 0.2.0, vendored with patches (a) and (b); a wide integer is written back as a float64; ruling 26). `client/README.md`: `@ferrobase/client/yjs`, the provider, `useYjsDocument`, `recoverable`, a document refused for good (the status `refused`, the mark, `discard`; ruling 28), the peer dependencies.
- [ ] **Step 2:** The spec: under 22.3 "Built (plans `docs/plans/2026-12-18-sync-2d-3-yjs.md` and `-part2.md`)" and rulings 3-30 of this plan in one short list.
- [ ] **Step 3:** Both plan files: the answers of B1-B3.
- [ ] **Step 4: Run** the full suites on the Linux machine (the controller): `CARGO_BUILD_WARNINGS=deny cargo test --workspace --features ferrobase/test-support,ferrobase-sync/test-support,ferrobase-js/test-support,ferrobase-data/test-support,ferrobase-yjs/test-support,ferrobase-packages/test-support`, `pnpm --dir client test`, the e2e suite, the example's server tests, and the last commands. Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add README.md client/README.md docs
git commit -m "docs: Yjs documents (2d-3)"
```

## Self-review

- **Spec coverage:** section 20 spikes S1-S7 (Tasks 1-3), the stop of section 6 (Task 4), and the S3 and S4 mitigations of section 26 (Tasks 4g, 4h); the engine of section 26 (Task 4i); 10.1 field and `derived` (Task 5), document rows (Task 6); 10.2 tables (Task 6); 11.1 life cycle (Tasks 9, 10); 11.2 write path (Tasks 6, 10); 11.3 compaction (Tasks 6, 10); 11.4 reads (Task 9); 12.1-12.4 frame, kinds, open, chunks (Tasks 8, 9, 10); 12.5 awareness (Tasks 7, 11); 12.6 rate (Task 9); 13 offline and the client store (Tasks 18, 19; 13.4 refused for good: Task 19b); 14.1 access (Tasks 9, 10, 12); 14.2 protected keys (Tasks 7, 10); 14.3, 14.4 no code (none needed); 14.5 share (Task 13, Task 15 `shareToken`); 15 server API, restore, trigger (Tasks 15, 16; Rust: Task 17); 16 reference design (Task 21); 17 search (Tasks 5, 14); 19 settings and `ready.limits` (Task 8); 21 client (Tasks 18, 19); 22.3 tests (each line has a test: W1/W6, W4, W3, X4-X7, A2, W9, J3, J4/J5, J6, G1-G4, CS4, E1, S2); 24 codes (each code has a test in Tasks 8-15); 25 risks 1, 2 (Task 4 gate), 4 (W8), 6 (P6), 8 (A1, A7, J5), 9 (H2).
- **Placeholders:** none in the steps. The e2e path of Task 19 is "the path the README names"; the implementer names it from the README at the rebase.
- **Type consistency:** `AppendBatch`, `BatchSource`, `Appended`, `AppendRefusal` (Task 6) are used in Tasks 10, 13, 15 with the same fields; `AppendOptions` (with `source: BatchSource`) and `ServerAppendError` (with `NotAllowed`, `ServerBusy`, `ReadOnly`, `HookTimeout`, `ServerError`) (Task 10) in Tasks 15-17; `YjsErrorCode` with `is_transient()` and `YjsCallError::PartialApply` (Task 15, JS crate) in Tasks 17, 21; `split_update` and `SLICE_BYTES` (Task 15, `ferrobase-yjs`) in Task 17; `Options::yjs_append_fault` and `YjsAppendFault` (Task 6) in Tasks 10, 15, 17; `YjsTarget` (Task 15, JS crate) and `DocTarget` (Task 6, data crate) differ by design (the binary maps them).
- **Review Focus:** each line of part 1's list has its tests (A4, W5; K1-K3, E1, E2, S2, S2b, S3; X4-X7, R6; A2; H2-H5; J4; K13, K14, W16, CP8, CP9, CS5, E3).
- **Owner answers at the Task 4 gate (2026-12-22):** ruling 9 (server client id per database id) has its tests: L6-L10 (Task 7), R10 (Task 9), W12-W14 (Task 10), J10-J12 (Task 15), U4 (Task 17), CP7 (Task 18), S2b, S3 (Task 20). `synchronous` = NORMAL: no code change; the caveat is in the README (Task 22). S5 production rows: done.
- **Owner answers at the short gate after Task 4d (2026-12-22)** (the answer numbers of part 1; part 1 maps them to the spec 26 items): 1 and 5, the engine y-octo with no yrs: Task 4i (V1-V4, K1-K15 on y-octo). 2, `ReadLimits`: N1, K12, K13 (Task 4i), X11 (Task 8, with the 128 MiB bound of `yjs.maxStateBytes` and `yjs.maxTransferBytes`), T1-T3 (Task 19b, the test option). 3, no (c) and no (d): V3, N2, N3 (Task 4i), L11 (Task 7). 4, the poison: K14 (Task 4i), W16 (Task 10). 6, S3 slices: Task 4g. 7, S4 controlled checkpoint: Task 4h. 8, the delete set: L12 (Task 7), W15 (Task 10), J11 (Task 15). 9, refused for good: CP8, CP9, CS5, E3 (Task 19b). 10, the `scan_update` rulings: L10 (Task 7). Spec 26 gate item 5 (the K11 proof gap): moot; K12 (Task 4i) proves the y-octo bound.
