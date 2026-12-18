# Sub-project 2d: where a collaborative document lives (Yjs doc vs derived file)

Status: decision record for the owner. Not approved. Date: 2026-12-17.

## 1. Purpose and the question

Part 2d adds RPC, channels and Yjs to the sync socket. Before the Yjs design starts, the owner must decide one thing: which copy of a collaborative document is the source of truth.

- **Option A.** The Yjs document is the primary store. The native file (docx, rtf, xlsx) is a derived export.
- **Option B.** The native file is the primary store (the tinycld model). The Yjs state is a cache with checkpoints.

The owner asked: "The doc still needs to sync back to an underlying file in drive, so does A save anything?"

Short answer: yes. Most tinycld defects come from the file being the **source**, not from the file **existing**. Option A keeps a file but removes it from the edit path. Section 6 gives the details. Section 4.9 lists the costs that A does not remove.

## 2. What Ferrobase plans and has today

### 2.1 The plan

| Item | Source |
|---|---|
| One WebSocket for each client. It carries queries, changes, writes, RPC, channels and Yjs updates. | `docs/specs/2026-11-30-ferrobase-design.md` §5 "Transport", line 196 |
| RPC: a client calls a package server function over the socket. A reply to a call that wrote data carries the commit sequence number. | same, §5 "RPC and channels", line 242 |
| Channels: a package defines named channels. Server code publishes. A rule checks each subscribe. | same, line 243 |
| A Rust Yjs server (`yrs`) in the core. A Yjs document is a field type on a collection. Access is the row's rule. | same, §5 "Yjs", lines 254-255 |
| Storage in SQLite: an update log with compaction. | same, line 256 |
| The server extracts text from a document for FTS. | same, line 257 |
| Awareness (cursors, presence) goes over the same socket. | same, line 258 |
| Sub-project 2 has four parts; 2d is "RPC, channels, Yjs". | same, §12 line 586; `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md` line 18 |
| No new process-wide state (a `static`, a global cache, a process-wide lock) until shards (sub-project 9). State belongs to the app object. Owner decision of 2026-12-15. | `2026-11-30-ferrobase-design.md` §12, line 594 |
| RPC calls are not queued offline. Yjs merges offline updates itself and can use the scope and deletion rules of `QueueStorage`. | `docs/specs/2026-12-07-sync-2c-offline-design.md` §15, line 530 |
| FTS 1d does not index the text of a Yjs document. An index field is a `text` field. 2d must supply that text. | `docs/specs/2026-12-07-data-core-1d-fts-design.md` line 19 |
| Scheduled backups include Yjs data. A part that keeps data outside the main database registers `BackupParts::register(name, source)`. Data inside the main database is in the copy. No Yjs part is registered now. | `docs/specs/2026-12-12-services-1e-design.md` lines 375-376, 406; `crates/ferrobase/src/backup_service.rs` line 34 |
| RPC function and channel names are `<package>.<name>`. | `docs/specs/2026-12-14-packages-4-design.md` §7 table, line 196 |
| Ruling 17: a package file cannot import a file of another package. Packages meet through collections, registries and RPC. | same, line 739 |
| Files: a `_files` row holds a content-addressed blob. A record field holds the file id. Download is `GET /api/files/<id>`. | `2026-12-12-services-1e-design.md` lines 36, 216-219 |
| WebDAV is a Rust package (`dav`), not core. | `2026-12-14-packages-4-design.md` lines 24, 437 |

### 2.2 The code today

| Fact | Source |
|---|---|
| `PROTOCOL_VERSION` is 7 and `MIN_PROTOCOL_VERSION` is 7. (The main design text at line 199 still says 6.) | `crates/ferrobase-sync/src/protocol.rs` lines 25, 33 |
| Frames are JSON text. A binary frame gets `invalid_message` ("send text frames"). | `crates/ferrobase-sync/src/server.rs` lines 4341, 4439 |
| `MAX_FRAME_BYTES` is 1 MiB. | `crates/ferrobase-sync/src/limits.rs` line 9 |
| Each connection has a token bucket: 50 messages each second, burst 200. | `limits.rs` lines 27, 30 |
| `MAX_SUBSCRIPTIONS` is 100 for each connection. Search subscriptions: at most 8. | `server.rs` line 185; `limits.rs` line 66 |
| No `yrs` dependency in any `Cargo.toml`. | `Cargo.toml`, `crates/*/Cargo.toml` |

Result: a Yjs design must choose base64 inside JSON or a binary frame type. A binary frame type is a protocol change (version 8). See section 7.

## 3. What tinycld does today

### 3.1 Architecture

- A custom Go broker in `tinycld/core/server/realtime/`. About 9 900 lines with tests, about 4 500 lines without tests.
- Route: `GET /api/realtime/{roomKind}/{roomID}`, a WebSocket upgrade (`register.go` lines 100, 126). A second route, `POST /api/realtime/{roomKind}/{roomID}/flush`, forces a save (`register.go` line 129).
- Credentials go in the WebSocket subprotocol: `tinycld.realtime` plus `tinycld.auth.<token>` or `tinycld.share.<token>`. Old clients can send `?token=` (`credentials.go` lines 15-20, 30-58).
- The upgrade checks the Origin header, with exceptions for native clients that send no browser Origin (`register.go` lines 233, 281-299).
- Share-link visitors connect with a share session. Each room kind decides with `AuthorizeShare` (`authorize.go` lines 19-38, 62-68).
- Room kinds: `text-doc` (`text/server/register.go` line 76), `calc` (`calc/server/realtime_authorize.go` line 18), `boards` (`boards/server/realtime.go` line 32).
- The server keeps a mirror Y.Doc for each room with `github.com/skyterra/y-crdt` (`text/server/go.mod` line 8, `calc/server/go.mod` line 9, `tinycld/core/server/go.mod` line 46).
- Client: `tinycld/core/lib/realtime/` (`client.ts`, `protocols.ts`, `use-realtime-room.ts`, `use-remote-awareness.ts`, `use-y-undo-manager.ts`).

### 3.2 Wire

Binary frames: `clientID (16 bytes) | type (1 byte) | payload` (`realtime.go` lines 40-91).

| Type | Value | Use |
|---|---|---|
| `MsgDocUpdate` | 0x01 | A Yjs update. Fanned out to the other clients. |
| `MsgAwarenessUpdate` | 0x02 | A y-protocols awareness update. Fanned out. |
| `MsgSyncRequest` | 0x03 | A joining client asks for state. A room with a server mirror answers from the mirror; a relay-only room forwards it to the longest-connected peer (`realtime.go` line 53; `authorize.go` lines 82-83). |
| `MsgSyncReply` | 0x04 | The answer. Sent only to the requester. |
| `MsgAssignID` | 0x05 | The first server frame. The prefix is the assigned id. |
| `MsgServerHello` | 0x06 | Room-kind JSON for one client (for example `readOnly`). |
| `MsgServerSlot` | 0x07 | Room-wide JSON state (for example `saveStatus`). |
| `MsgAwarenessHello` | 0x08 | The client's numeric awareness id, so a leave can name the slot. |

Limits: `DefaultMaxUpdateBytes` 256 KiB for each `MsgDocUpdate` (`authorize.go` line 46); a 1 MiB frame cap (`register.go` line 36).

### 3.3 Persistence

- **Primary store: the native file** in `drive_items.file` (docx or rtf for text, xlsx for calc). Boards are different: their source is PocketBase records, not a file (`boards/server/board_doc_state.go`).
- `SaveCoordinator` writes the file 3 s after the last edit and at least every 15 s (`save_coordinator.go` lines 42-43). Teardown waits up to 30 s (line 44).
- PocketBase stores each write under a new random name. Each save makes a new blob, deletes the old blob and emits a record event (`HANDOFF-drive-live-doc-file-writes.md` lines 15-22).
- **Crash state:** `realtime_doc_checkpoints` (`checkpoint.go` line 52). A row holds the full state as base64, an `Epoch` and a `Fingerprint` of the derived file (`checkpoint.go` lines 20-29). A state over 24 MiB is not stored (`MaxCheckpointBytes`, line 58). At eviction, a state over 4 MiB is dropped and the next open re-seeds from the file (`CompactCheckpointBytes`, line 70). An idle room writes a checkpoint after 10 min (`edit_checkpoint.go` line 22).
- **Compaction:** documents are built without garbage collection, so the state only grows. A re-seed from the file is the only compaction (`checkpoint.go` lines 64-69).
- **Parking:** a room stays in memory 30 min after it empties, then it is checkpointed and closed (`ParkIdle`, `checkpoint.go` line 74; `park.go`).
- **Versions:** text stores the Yjs state of a version as `drive_item_versions.yjs_state` (`yjs_state.bin`) when the room is live (`text/server/version_hooks.go` lines 19-24, 84).
- **Offline:** no durable client queue. After a reconnect, the client sends the diff between its doc and the server state (`client.ts` lines 367-384, `sendMissing`). An edit lives only in memory until then.
- **Access:** `Authorize` and `AuthorizeShare` run at admission. `WritePredicate` drops `MsgDocUpdate` frames of a read-only connection (`authorize.go` lines 60-78). A content validator refuses writes to the protected root keys `clientAuthors`, `clientFirstSeen` and `editEvents` (`authorize.go` lines 213-237). There is no field-level access inside a document.

### 3.4 Known problems

| # | Problem | Cause | Source |
|---|---|---|---|
| P1 | A re-seeded doc has a new client id and a new incarnation. An edit made against the old incarnation stays pending and never applies. | The file is the source; each re-seed builds a new doc from it. | `docs/plans/2026-10-04-yjs-read-only-follow-up.md` lines 24-38 |
| P2 | `Epoch` and `Fingerprint` exist only to detect P1 and a file that changed outside the room. | Same | `checkpoint.go` lines 20-29, 76-80 |
| P3 | Edits were lost when a client joined a room during teardown. Fixed with a `draining` state. | The final flush to the file was the only durable write, so a zombie room lost all edits. | `HANDOFF-cards-description-yjs-mount-race.md` lines 1-30; `room.go` lines 37-46, 232, 264 |
| P4 | Read-only mode does not stop Yjs writes. A fix that closed sockets lost edits, because replay onto a re-seeded doc fails (P1). Open. | Same as P1 | `docs/plans/2026-10-04-yjs-read-only-follow-up.md` |
| P5 | The state only grows. The only compaction is a re-seed (P1 again). | No GC, and no log of its own | `checkpoint.go` lines 64-69 |
| P6 | Each autosave writes a new blob and emits a record event to every subscriber. | The file is written on the edit path. | `HANDOFF-drive-live-doc-file-writes.md` lines 27-30 |
| P7 | Download URLs changed on each save; a copy raced the rename. Fixed with `GET /api/drive/items/{id}/file` and `realtime.FlushItem`. The churn stays. | Same as P6 | `docs/superpowers/2026-10-29-live-document-persistence-design.md` §2-3; `drive/server/endpoints_file.go` line 29; `core/server/realtime/flush_item.go` line 20 |
| P8 | Each flush converts the whole document. Image and xlsx reads were cached per room to reduce it. | Same as P6 | same design, §3.5 |

Note: the 2026-10-29 design deferred a Yjs hot store until a benchmark shows that a full-state write is cheaper than a docx write (§6 of that design). That benchmark was never run (unverified: no result found).

## 4. Option A in detail

### 4.1 Data model

- A `yjs` field type on a collection (main design §5). A Drive item collection has a `doc` field of this type and a `file` field.
- Each `yjs` field has:
  - an **update log**: rows `(collection, row id, field, seq, update bytes)`;
  - a **snapshot**: the merged state up to a sequence number;
  - `exported_seq`: the log sequence of the last export into `file`.
- The log is in the main SQLite database, or in a separate store. Recommendation: the main database first. Then the 1e backup copy includes it and no `BackupParts` registration is necessary (1e spec line 376).

### 4.2 Write path

1. A client sends a Yjs update over the sync socket.
2. The server checks the row's update rule for the connection's user.
3. The server applies the update to the in-memory doc (`yrs`), appends it to the log in one transaction, and fans it out.
4. The file is not written.

The log append is the durable write. A crash loses nothing that the server acknowledged. Checkpoints, `Epoch` and `Fingerprint` are not necessary.

### 4.3 Export rules (doc to file)

- Write the file only when `exported_seq` is less than the current log sequence **and** one of these occurs:
  - a download, a WebDAV GET, a share-link read, a copy, a version snapshot, a PDF export;
  - the last editor leaves (debounced, for example 30 s).
- Do not write the file on an autosave timer.
- A stable URL (for example `GET /api/<collection>/<id>/export`) serves the current export. If the export is stale, the server builds it before it answers.
- A Ferrobase file is a `_files` row with a content-addressed blob (1e). A new export makes a new file id. Thus the stable URL must resolve the current id; a raw `/api/files/<id>` URL is not stable.

### 4.4 Import rules (file to doc)

- An outside change of the file (an upload of a new version, a WebDAV PUT) is **imported**, not re-seeded.
- The server converts the new file to a target state, computes the diff against the current doc, and applies the diff as one Yjs transaction with a server client id.
- The doc keeps its identity. Client ids, queued offline edits and the undo history of other clients stay valid. Concurrent edits merge.
- After the import, set `exported_seq` to the new sequence, because the file already matches.

### 4.5 Compaction

- Merge log rows into a snapshot when the log passes a row count or a byte size, while the doc is idle.
- `yrs` GC removes deleted content. Tombstone ids stay. This is compaction without a re-seed, so it does not change the doc identity.
- A client that comes back with a state vector older than the snapshot still syncs: the server sends the diff from the snapshot state.

### 4.6 FTS

- The server extracts plain text from the doc into a hidden `text` field with an FTS index (1d indexes `text` fields only).
- Extract on the same debounce as the log flush, not on each update.

### 4.7 Backups

- In the main database: covered by the 1e database copy.
- In a separate store: register a part with `BackupParts::register`.

### 4.8 Offline, versions, access

- **Offline:** the client keeps the doc and its pending updates in local storage (2c `QueueStorage` scope and deletion rules). On reconnect it sends the diff against the server state vector. Because there is no re-seed, the diff always applies.
- **Versions:** a version is a snapshot of the doc at a log sequence, plus an export of the file at that point if the package wants one. A restore applies the diff to the old state as a new update (forward), not a re-seed.
- **Access:** the row's rule. Read rule at subscribe; update rule for each update. The rule is checked again when the row or the rule inputs change, as for subscriptions today.

### 4.9 What A does not avoid

- **Conversion code both ways.** Export (doc to docx/xlsx) and import (docx/xlsx to doc) are both necessary. B also needs both (seed and flush). A adds the diff step on import.
- **Export cost on a stale read.** The first download after an edit waits for a full conversion.
- **A large import diff.** A whole-file upload can change most of the doc. The diff replaces content as one edit and loses the intent of each change (no "moved paragraph", only delete and insert).
- **Formats that do not round-trip.** Content that the converter cannot represent in Yjs is lost on import, and content that Yjs cannot represent in the file is lost on export. A and B have the same loss.
- **Storage of both.** The log and the snapshot, plus the last export file.
- **A stale file for direct readers.** A reader that reads the blob and not the stable URL (server code, another package) sees the last export. It must call the export path.

## 5. Option B in detail

- The native file is the source. A room seeds a new Y.Doc from the file when it opens.
- A save coordinator writes the file on a debounce (tinycld: 3 s, at most every 15 s).
- A checkpoint table keeps the full state for crash recovery, with an epoch and a file fingerprint to detect a re-seed or an outside change.
- Compaction is a re-seed from the file when the state is large and no client is connected.
- An outside change of the file makes the next open re-seed under a new epoch. Clients with the old epoch discard their state.
- Offline edits made against an old epoch cannot apply.
- FTS indexes the file text, or text extracted from the doc.
- Versions copy the file. Text also stores the Yjs state.

## 6. Pros and cons

### 6.1 Which problem comes from what

| Problem | Comes from the file as **source** | Comes from **writing** the file | A removes it? |
|---|---|---|---|
| P1 re-seed breaks pending edits | Yes | No | Yes. No re-seed. |
| P2 epoch and fingerprint | Yes | No | Yes. Not necessary. |
| P3 lost edits in a teardown race | Yes (the final flush was the only durable write) | Partly | Yes. Each update is durable at append. A race in the room code is still possible, but it cannot lose acknowledged edits. |
| P4 read-only pause loses edits | Yes | No | Yes. A pause refuses updates; the client keeps them and sends them later. |
| P5 no compaction except re-seed | Yes | No | Yes. Snapshot plus GC. |
| P6 blob churn and record events | No | Yes | Mostly. A file is written only when stale and needed. |
| P7 URL churn | No | Yes | Yes, with a stable export URL (B needs that URL too). |
| P8 full conversion on each save | No | Yes | Mostly. A conversion runs only on a stale read or on leave. |

### 6.2 A vs B

| Area | A: Yjs doc is the source | B: file is the source |
|---|---|---|
| Correctness, data loss | Each acknowledged update is durable. No incarnation change. | Edits can be lost on re-seed, teardown or pause (P1, P3, P4). Each fix adds state. |
| Offline | Offline edits always merge. | Offline edits fail after a re-seed. |
| Conversion work | Export and import, plus an import diff. | Seed and flush. No diff. |
| Blob and URL churn | A file write only on a stale read or on leave. Stable export URL. | A file write every 3-15 s while a user types. Stable URL only with an extra endpoint. |
| Compaction and size | Snapshot and GC. Size is bounded. | Re-seed only. Size grows until eviction. |
| Versions | A snapshot at a log sequence. Restore is a forward update. | File copy. Restore changes the file and forces a re-seed. |
| Search | Text from the doc, always current. | Text from the file, as current as the last save. |
| Backups | In the main database: no extra work. | File blobs plus checkpoints. |
| Complexity | Log, snapshot, GC, export trigger, import diff. | Save coordinator, checkpoints, epoch, fingerprint, draining, parking. tinycld shows this is about 4 500 lines and still has open defects. |
| Migration from tinycld | One-time import of each file into a new doc. Old checkpoints are discarded. | Port of the tinycld model. |
| Risk | Import diff quality for large uploads. Export latency on the first read. `yrs` GC and snapshot behavior must be proved (unverified). | Known defects (P4 is open). Each new room kind repeats the seed and fingerprint work. |

## 7. Other 2d decisions still open

| Decision | One-line recommendation |
|---|---|
| Wire format for Yjs | Add a binary frame type in protocol 8 (a type byte, a subscription id, the payload). Base64 inside JSON adds 33 % and a parse of each update. |
| Awareness and presence transport | Same socket, as an ephemeral binary frame that is not stored and not counted against the write rate in the same way as data. |
| Update size cap | 256 KiB for each update (the tinycld value), below `MAX_FRAME_BYTES`. An import diff from the server is not subject to the client cap. |
| Room lifecycle and parking | Keep the doc in memory while subscribed plus an idle time. Durability does not depend on teardown, so the room can close at once. State belongs to the app object (no process-wide state). |
| RPC shape | Reuse the 3b route handlers over the socket, with a correlation id and the commit sequence in the reply. Not queued offline (2c §15). |
| Channels | Package-declared names `<package>.<name>`, a rule check at subscribe, publish from server code only. |
| Per-field ACL inside a doc | Not in 2d. Keep a server validator for protected root keys, as tinycld does. |
| Share-link visitors | Access through the row's rule with a share-session identity, as for other reads. Read-only enforced on the server. |

## 8. Recommendation

Choose **Option A**.

- A removes the problems that come from the file as the source (P1-P5). These are the defects that lose data and that tinycld still has open (P4).
- A also removes most churn (P6-P8). B can reduce churn only with more endpoints and caches, and keeps P1-P5.
- A matches the main design (§5 "Yjs"): a field type, an SQLite update log with compaction, FTS text, the row's rule.
- A still needs a file. The file becomes an export with clear rules (section 4.3) and an import path (section 4.4).

Before the 2d spec is final, prove these items (all unverified now):

1. `yrs` GC and snapshot merge keep the doc identity and accept a client with an old state vector.
2. An import diff of a whole docx upload gives a correct doc and an acceptable update size.
3. The export time of a large docx and a large xlsx on a stale read.

## 9. Investigation findings, 2026-12-17

**Recommend Option A for collaborative fields, with two changes.** Preserve the original native file and any assets needed to reproduce features outside the editor's model. Give whole-file uploads and restores an explicit conflict policy. The main reason to choose A is that an editor can reconnect after the room closes or the server restarts and still refer to the same Yjs items. Drive can refresh the file independently of acknowledging edits.

These findings qualify sections 3–8. The decision remains open. The tests used Ferrobase `4ff7f57a`, tinycld core `0f72c64c`, Text `38ec152`, Calc `4c0f5c1`, Drive `0410f6e`, Yjs 13.6.33, `yrs` 0.28.2 and y-tiptap 3.0.9.

### 9.1 Reconnect, compaction and versions

The first test in section 8 passed for a text edit. A JS client started with `ABC` and inserted `!` after `B` offline. The server deleted `B`, ran GC, encoded the full state, reopened it in `yrs` and replayed an append of `D`. Both peers converged on `A!CD`, even with duplicate delivery. Re-seeding `ABC` left the incremental edit pending. Sending the old client's full missing history to that new seed duplicated the base text.

Three limits matter for sections 4.5 and 4.8.

- **Convergence does not guarantee a visible edit.** After one peer replaced a paragraph, both peers showed the replacement. The other peer's offline edit to the deleted paragraph disappeared from view. Applying an older state to the current document also failed to undo later edits. Imports and restores need new edits to the live document's content.
- **A checkpoint must stand alone.** A [`yrs::Snapshot`](https://docs.rs/yrs/0.28.2/yrs/struct.Snapshot.html) holds a state vector and a deletion set. Historical encoding from that marker failed with GC enabled. Store a full encoded update for each retained version, with its source file and asset references. [Full state encoding](https://docs.rs/yrs/0.28.2/yrs/trait.ReadTxn.html#method.encode_state_as_update_v1) preserved pending updates in the test. A plain diff omitted them. A deletion changed the content without advancing the state vector, so track acknowledgments separately.
- **GC gives no fixed size bound.** After 100, 1,000 and 10,000 distinct client IDs each inserted and deleted one character, the visibly empty document occupied 1,502, 16,750 and 169,750 bytes respectively. [Merging binary updates alone skips GC](https://docs.yjs.dev/api/document-updates).

### 9.2 Drive imports and exports

The other two tests in section 8 used synthetic documents on macOS arm64. The tinycld Go converters read inputs from memory. Export includes extracting editor content and serializing it. The timings exclude cold room loading, blob storage, network, previews and queue delay.

| Workload | Native file bytes | Full Yjs v1 bytes | Encode full state | Export |
|---|---:|---:|---:|---:|
| DOCX, 300 paragraphs, 49 page breaks, 10 cached JPEGs, 6 runs | 1,551,666 | 114,455 | 0.075–0.095 ms | 3.10–4.03 ms |
| XLSX, 50,000 long string cells, one changed cell, 4 runs | 5,109,888 | 17,231,848 | 23.7–27.0 ms | 4.17–4.85 s |

**Import size depends on asset identity.** A five-character change to the exported DOCX produced a 2,060,024-byte update when the parser replaced Drive image references with embedded data URLs. Reusing the ten matching Drive references reduced it to 32 bytes. The edited tree matched the target and the update replayed on a second peer. This test used a small ProseMirror schema and matched images by position and bytes. Moved images, complex formatting and general Office fidelity remain unverified.

- **Keep the native source.** Calc patches the original workbook to preserve drawings, themes and style details. It also loads comments separately (`calc/server/persist.go:69–93,737–746`). Conversely, DOCX cannot preserve all Text authorship metadata (`text/server/register.go:132–137`). A version needs all inputs required for its export.
- **Refresh expensive exports after a pause.** Share work across readers of the same revision. Check the document sequence, source, assets, comments and converter version before publishing a result. A slow export must never overwrite a newer one. Mark an upload current only if its bytes represent the accepted revision.
- **Check external writes at commit.** Use a strong [`If-Match` validator](https://www.rfc-editor.org/rfc/rfc9110#section-13.1.1) or equivalent locking. Reject stale conditional writes with HTTP 412. Preserve an incompatible upload as a conflict copy or an explicit replacement with a new document ID. Keep old offline work recoverable.
- **Plan for large reconnects.** The workbook exceeded tinycld's 4 MiB eviction threshold before any edit. Support transfers larger than the proposed 256 KiB update cap and the [1 MiB inbound message limit](../../crates/ferrobase-sync/src/server.rs#L1417) with bounded chunks, reassembly limits and backpressure.

### 9.3 SQLite storage and acknowledgment

Start in the main database so row lifetime, access checks and updates share a transaction and the [database backup](../../crates/ferrobase-backup/src/copy.rs) includes the Yjs tables. Keep source files and assets attached through [file references](../../crates/ferrobase-data/src/files/refs.rs). Reconsider a separate store if measurements show unacceptable writer contention or backup cost.

| Proposed internal table | Contents |
|---|---|
| `_yjs_documents` | Stable document ID, owning collection, row and field, current sequence |
| `_yjs_updates` | Binary updates keyed by document ID and sequence |
| `_yjs_checkpoints` | Full encoded state and the last sequence it covers |
| `_yjs_versions` | Independently recoverable versions and their file and asset references |

An isolated single-writer test used Ferrobase's `rusqlite` 0.37.0 and bundled SQLite 3.50.2 with WAL and `synchronous=NORMAL`. The 1,000 spreadsheet edits totaled 63,023 bytes. Automatic WAL checkpointing was disabled to measure WAL growth before Yjs compaction.

| Layout | Edits per commit | WAL bytes |
|---|---:|---:|
| Current sequence and full state in one row | 1 | 44,219,992 |
| Separate sequence and checkpoint rows | 1 | 9,393,632 |
| Separate sequence and checkpoint rows | 10 | 1,639,792 |

Installing a checkpoint through edit 900 and pruning only that prefix in one transaction added 17.3 MB of WAL. Reopening and applying the remaining 100 edits reproduced all 50,000 cells in both separate layouts. Keep the sequence row small. Batch waiting edits within a latency limit. Base compaction on log bytes and replay cost, even if a room never becomes idle.

Serialize writes per document. Validate the update and current access, append the bytes and advance the sequence atomically. Acknowledge and broadcast only after commit. Rebuild speculative in-memory state on rollback. [Ferrobase's default](../../crates/ferrobase-data/src/database.rs#L413) protects committed edits against process failure. A power loss or OS crash can roll back recent commits under [SQLite WAL with `synchronous=NORMAL`](https://www.sqlite.org/pragma.html#pragma_synchronous). Measure `FULL` if acknowledgments must cover those failures.

### 9.4 Corrections and remaining checks

- **P3 and P4.** The teardown incident affected a record-backed board. Option A still needs room lifecycle tests. Current tinycld checkpoints on read-only entry, keeps sockets open and defers saves (`core/server/realtime/lifecycle.go:18–30`). Edits during the pause can still exist only in memory. Eight lifecycle, checkpoint and teardown tests passed. The ten-minute idle timer triggers optional Drive version creation (`drive/server/auto_versions.go:18–52`).
- **Migration.** A failed flush can leave a checkpoint ahead of the file (`core/server/realtime/park.go:181–188`). Both synthetic Go states survived a round trip through `yrs` with matching JS cell maps and XML. Validate real checkpoints, fingerprints and pending updates before discarding anything.
- **Search.** Debounced indexing lags edits. Track the indexed sequence separately. [FTS rejects fields with a read rule](../../crates/ferrobase-data/src/search.rs#L167), so the searchable text must be readable by everyone who can read the row.
- **Before finalizing 2d**, test rollback and crash recovery, backup restore, concurrent writes during import and export, real WebDAV clients, and writer latency under mixed workloads with normal WAL checkpointing.
