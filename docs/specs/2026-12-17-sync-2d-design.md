# Sync, part 2d: RPC, channels, Yjs documents and the convert service: design

Date: 2026-12-17
Status: Draft for the owner. The owner decisions of 2026-12-17 (section 3) are binding. Each other decision is a ruling in section 23, with its reason and its cost if it is wrong. The owner can veto a ruling.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Transport", "RPC and channels", "Yjs") and the row of 2d in section 12. Builds on part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`: the envelope, the limits, the close codes), part 2c (`docs/specs/2026-12-07-sync-2c-offline-design.md`: the offline queue, `QueueStorage`), part 1d (`docs/specs/2026-12-07-data-core-1d-fts-design.md`: FTS), part 1e (`docs/specs/2026-12-12-services-1e-design.md`: files, file references, backups), part 3b (`docs/specs/2026-12-06-js-runtime-3-design.md`: routes, jobs, limits) and sub-project 4 (`docs/specs/2026-12-14-packages-4-design.md`: the names `<package>.<name>`, ruling 17).
Decision record: `docs/specs/2026-12-17-sync-2d-yjs-storage-decision.md` (called "the record" below). The Yjs part follows its option A with the two changes of its section 9, as the owner ruling of decision 10 narrows them: core Yjs holds the CRDT document only, and files are the packages' concern.

The mark **[hard]** shows a decision that is hard to reverse: a stored format, a wire format, or a public name.

## 1. Goal

One WebSocket for each client carries all live traffic: queries, writes, RPC calls, channel messages and collaborative documents.

- A client calls a server function of a package by name over the socket. When the call wrote data, the answer arrives after the client's live queries show the write.
- A package declares named channels. Users who may subscribe get the messages that server code or other allowed clients publish. Nothing is stored.
- A collection can have a field that holds a Yjs document. Many users edit it at the same time. Each acknowledged edit is durable in the main database. A client that was offline merges its edits when it comes back. Packages read the document, apply edits to it and react to edits through a server API.
- A small core service, `convert`, converts files between formats and between a file and omnidoc's document model, in a limited process. Packages use it to make and read native files (docx, xlsx).

## 2. Not in part 2d

| Item | Where it goes |
|---|---|
| Shards: rooms, channels and calls across processes | Shards: one process with many orgs (sub-project 9); work across processes is not planned. In 2d all state belongs to the app object |
| The tinycld migration tool (checkpoints and files into Ferrobase documents) | The tinycld port. 2d only proves with spike S5 that real tinycld checkpoints load (section 20) |
| Files of a document: the link to a `file` field, exports, a stable file URL, uploads with `If-Match`, conflict copies, replacement, the native source, asset files | The packages (Drive, Text, Calc). Section 16 gives the reference design with the core API |
| The map between a package's Yjs layout and omnidoc's model | The package that owns the layout (section 18.4) |
| omnidoc for thumbnails, previews and PDF | Sub-project 6 (`2026-11-30-ferrobase-design.md:303`, `:589`). 2d-4 brings omnidoc forward for the `convert` service only (ruling 40) |
| WebDAV | The `dav` Rust package (packages-4 line 24). It uses the file routes of the package that owns the files |
| Per-field access inside a document | Not planned. Section 14.3 |
| Comments | A normal collection of the package. Section 14.4 |
| Share links as a product feature (a table of links, a screen) | The package that has them (Drive). 2d gives the share credential of a socket (section 14.5) |
| Undo history on the server | Not planned. Undo is a client feature of Yjs (`UndoManager`) |
| Compression of frames | As 2a section 3: a later part measures first |

## 3. Owner decisions (binding)

1. One spec and one plan for each part: 2d-1 RPC, 2d-2 channels, 2d-3 Yjs, 2d-4 convert (decision 10 added the fourth). One WebSocket for each client multiplexes RPC, channels and Yjs. The protocol version goes from 7 to 8. A client of version 7 is refused; Ferrobase is not live, so there are no old clients.
2. RPC: `rpc.define('<package>.<name>', handler)` with the 3b route context and the 3b limits; client `call(name, args)` with a correlation id; the answer carries the commit sequence of the call's writes; typed client stubs from `ferrobase types`; calls are not queued offline (2c section 15, line 530); HTTP routes stay for uploads, downloads and public endpoints.
3. Channels: `channels.define('<package>.<name>', { subscribe: rule, publish?: rule })`; a keyed subscribe `<package>.<name>:<key>`; server publish `channels.publish`; a client publishes only when allowed, checked, limited in size and rate for each channel, with the sender's user id stamped by the server; multiplexed with `chsub` and `chunsub` frames; at most 64 channel subscriptions for each connection (a setting). Nothing is stored.
4. Yjs storage: record option A with the two changes of its section 9. A `yjs` field type. The primary store is the main SQLite database in four internal tables (`_yjs_documents`, `_yjs_updates`, `_yjs_checkpoints`, `_yjs_versions`, record section 9.3). Small sequence rows; edits batched within a latency limit; compaction by log bytes and replay cost, also when a room never becomes idle. Writes are serialized for each document: validate the update and the current access, append, advance the sequence in one transaction, acknowledge and broadcast only after the commit, rebuild the speculative memory state after a rollback. (Decision 10 changes "a version is a full encoded state plus its native source file and its assets": a core version is the full encoded state only.)
5. Yjs wire: a binary frame type (header: frame kind, document id, sequence; then the raw Yjs bytes); chunked transfer for large states with a reassembly limit and backpressure (states can be larger than 17 MB, record section 9.2); JSON stays for queries, writes, RPC and channels. Awareness travels in binary Yjs frames, with a synthetic leave when a socket ends with no close.
6. **Superseded by decision 10.** (Drive file as a derived export at a stable URL, with If-Match uploads and conflict copies.) These rules now apply to the packages. Section 16 keeps them as the reference design.
7. Access: the row's rules (read rule: read the document; update rule: edit it; updates of read-only connections are dropped), and a declared list of protected root keys for each `yjs` field that only server code writes (tinycld parity). No per-field ACL inside a document. Comments go in their own collection.
8. Search: the extracted text is indexed, with its own indexed sequence (debounced). The searchable text must be readable by everyone who can read the row: FTS refuses a field with a read rule (`crates/ferrobase-data/src/search.rs:173-178`).
9. Controller rulings (accepted): share-link visitors may join a room with the role of the share; idle rooms park after 30 min with a checkpoint at park; durability stays SQLite `synchronous=NORMAL` (the power-loss caveat is documented; a spike measures `FULL`); spikes before the build: crash recovery, backup restore, concurrent writes during import and export, writer latency under mixed load with normal WAL checkpointing, import of real tinycld checkpoints (fingerprints and pending updates). No process-wide state: rooms belong to the app object. Backups include the Yjs tables (main database). 2c offline: the client merges offline Yjs updates and sends them again at reconnect (a state-vector diff). The server Yjs library is `yrs`, the version that the record tested (0.28.2), vendored.
10. **Owner ruling of 2026-12-17: "Yjs should not own files. It has nothing to do with files."** Core `yjs` keeps only the CRDT document: the field type, the tables, rooms on the sync socket, awareness, access and protected keys, share credentials, compaction, versions of the Yjs state, text for FTS by root walks of `yrs`, the client provider and local store, and a server API (read the state or the state at a sequence; apply an update as new edits with an expected-sequence check; restore a version as new edits; a debounced after-append trigger). Files, exports, stable URLs, uploads, conflict copies, replacement, native sources and asset files are package code built on that API. Converters are a separate core service, `convert` (crate `ferrobase-convert`): the omnidoc worker process, file format to file format, and file to omnidoc's model.

## 4. What exists (read in the code on `main`)

| Fact | Source |
|---|---|
| `PROTOCOL_VERSION` 7 and `MIN_PROTOCOL_VERSION` 7 | `crates/ferrobase-sync/src/protocol.rs:25`, `:33` |
| Client frames: `hello`, `sub`, `keys`, `agg`, `ping`, `unsub`, `token`, `write`; strict parse (`deny_unknown_fields`) | `protocol.rs:49-192` |
| Server frames: `ready`, `token`, `pong`, `snapshot`, `delta`, `aggSnapshot`, `aggChange`, `change`, `keyed`, `commit`, `writeResult`, `error` | `protocol.rs:636-820` |
| `writeResult` carries `seq` when ok; the error is `ErrorBody { code, message, field?, reason? }` | `protocol.rs:787-798`, `:582-593` |
| `MAX_ID_BYTES` 128 for the ids of frames | `protocol.rs:261-264` |
| A binary frame gets `error` `invalid_message` ("send text frames") | `crates/ferrobase-sync/src/server.rs:4341`, `:4435-4439` |
| The WebSocket layer refuses a message over `max_frame_bytes` (also a binary one) | `server.rs:1417-1418` |
| `MAX_FRAME_BYTES` 1 MiB; the token bucket 50 a second, burst 200 | `crates/ferrobase-sync/src/limits.rs:9`, `:27`, `:30` |
| `MAX_SUBSCRIPTIONS` 100 (aggregates count); `MAX_SEARCH_SUBSCRIPTIONS` 8 | `server.rs:185`; `limits.rs:66` |
| Close codes 1009, 1013, 4000, 4001, 4005 | `server.rs:137`, `:142`, `:146`, `:134`, `:96` |
| Close codes 4002 (auth), 4003 (session ended), 4004 (session changed) | `crates/ferrobase-sync/src/auth.rs:201-205` |
| A route call gets `ctx = { user, params, route, db, admin: { db } }`; `ctx.db` acts for the caller, `ctx.admin.db` has full authority | `crates/ferrobase-js/src/web/route.js:74-85` |
| Server code imports `kv`, `jobs`, `can`, `authorize`, `reject`, `files`, `mail`, `push`, `config`, `secrets`, `tokens`, `log` from `ferrobase:server` | `crates/ferrobase-js/src/server_module.js:1872-1896` |
| Route limits: a call limit, a stream call limit, a wait for a place | `crates/ferrobase-js/src/route_call.rs:113-122` |
| Defaults: the route call limit is `serverCode.callLimitMs` (10 s); a wait of 5 s for a place; `routes.calls` is half of the places of the shared threads | `crates/ferrobase/src/routes_http.rs:277-291`; `crates/ferrobase/src/server_code_settings.rs:85-86`, `:109-112`, `:252-256` |
| Call errors `timeout` and `server_busy` | `crates/ferrobase-js/src/shared.rs:175`; `route_call.rs:394-407` |
| Field types: `text`, `int`, `real`, `bool`, `date`, `enum`, `json`, `relation`, `file`. No `yjs` | `crates/ferrobase-data/src/schema.rs:196-220` |
| `_files` and `_file_refs`: a file has one place `(collection, record, field)`, and a place has one file | `crates/ferrobase-data/src/files/rows.rs:13-32` |
| FTS refuses a field with a read rule | `crates/ferrobase-data/src/search.rs:173-178` |
| The writer commits with `synchronous = NORMAL`: a process crash loses no commit; a power loss can lose the last commits | `crates/ferrobase-data/src/database.rs:409-416` |
| Backups copy the main database online; no backup part is registered | `crates/ferrobase-backup/src/copy.rs:1-8`; `crates/ferrobase/src/backup_service.rs:34-35` |
| `ferrobase types` writes the type files of each package | `crates/ferrobase/src/types_command.rs`; packages-4 lines 318, 868 |
| The client package is `@ferrobase/client`; a write resolves when the stream reaches its `seq` | `client/package.json`; `client/src/connection.ts` (`MAX_WRITE_WAIT_MS` at line 324) |
| A vendored crate lives in `vendor/` with its own workspace | `vendor/Cargo.toml:1-14`; `Cargo.toml:4-8` |
| No `yrs` in any `Cargo.toml`; no share links anywhere in the code | `Cargo.lock`; a search of `crates/` |
| No omnidoc dependency yet. The main design plans "document parsing (a Rust port of omnidoc)" for sub-project 6 | `2026-11-30-ferrobase-design.md:303`, `:589` |
| The toolchain is Rust 1.100.1; the TLS provider of the workspace is `ring` | `rust-toolchain.toml`; `Cargo.toml:147-148` |

tinycld Drive serves its own file routes, which section 16 takes as its example: `GET /api/drive/items/{id}/file`, `GET /api/drive/versions/{id}/file`, `POST /api/drive/export-token` and `GET /api/drive/export` (`drive/server/register.go:224-258`).

omnidoc (the owner's MIT Rust document toolkit, `github.com/nathanstitt/omnidoc`, read at main commit `7ad27e80211d028bd6afd9856107b3643bc2aec1`; the tag `v1.3.0` is the old Go library, and the Rust toolkit has no release tag yet):

| Fact | Source |
|---|---|
| Reads and writes pdf, docx, xlsx, pptx, epub, rtf, html, md, txt, csv, tsv and images; any pair converts | `README.md` "Fifteen formats" |
| Not on crates.io; each crate is version `0.0.0`; the README says to use a git dependency | `crates/omnidoc/Cargo.toml:3`, `crates/xlsx/Cargo.toml:3`, `crates/docx/Cargo.toml:3`; `README.md` "Quick start" |
| Needs Rust 1.92 or later; no `unsafe`; no native code except `ring` (through `rustls` of its HTTP loader) | `README.md` "Quick start", "Why?"; `SECURITY.md` "Protections in the code" |
| `omnidoc-xlsx` `File::edit` opens a workbook for changes; `File::save` writes each part that no edit touched with its stored bytes, so the parts and the XML that the editor does not know stay as they were | `crates/xlsx/src/edit/mod.rs:1-4`, `:63`, `:157` |
| `omnidoc-docx` is a model: `Document::open_bytes` reads, `Document::to_bytes` writes. Unknown elements are dropped | `crates/docx/src/lib.rs:1-7`, `:77-89` |
| The models have no serialized form (no `serde`) | `crates/docx/Cargo.toml`, `crates/xlsx/Cargo.toml` |
| Round-trip tests: `crates/docx/tests/office_roundtrip.rs` (independently authored Word documents) and the editor tests in `crates/xlsx/src/edit/` | omnidoc repository |
| Opens bytes with no file name (`Document::open_bytes_as`, `open_reader`), for a host that receives uploads | `README.md` "Quick start" |
| Parser limits (depth limits, `MAX_NESTING` 64 for DOCX, 512 MB for each decoded PDF stream, a total limit for the parts of a DOCX archive); no fuzz targets in the Rust workspace yet | `SECURITY.md` "Protections in the code"; `crates/docx/src/lib.rs:70-73` |
| No cancellation: no token, no deadline | `README.md` "Quick start" |
| Conversions degrade and do not fail; each degradation is a `tracing` WARN event | `README.md` "Fifteen formats", "Quick start" |

## 5. Terms

| Term | Meaning |
|---|---|
| Call | One RPC: a `call` frame and its `callResult` |
| Function | A server function that `rpc.define` registers, named `<package>.<name>` |
| Channel | A name that `channels.define` registers, `<package>.<name>`. A channel subscription names a channel and a key: `<package>.<name>:<key>` |
| Document | One Yjs document. It has a stable id (a ULID) and belongs to one `yjs` field of one row |
| Room | The live state of one open document in the server: the `yrs` document, the connections that opened it, the awareness states, the pending batch |
| Document sequence | A counter for each document, one step for each committed batch of updates. It is not the database commit sequence |
| Checkpoint | A full encoded state of a document (`encode_state_as_update_v1`) and the document sequence that it covers |
| Version | A full encoded state that is kept on purpose, with its document sequence |
| Protected root key | A root type of a document that only server code may change |
| Share credential | A signed token that lets a visitor with no account open one document with one role |
| Converter process | A `ferrobase convert-worker` process that runs one conversion with limits (section 18.2) |
| Model | omnidoc's in-memory form of a docx document or an xlsx workbook, in the serialized form of section 18.3 |

## 6. The parts

| # | Part | Contents | Depends on |
|---|---|---|---|
| 2d-1 | RPC | `rpc.define`; `call` and `callResult` frames; the call context; commit sequence in the answer; limits; client `call`; typed stubs in `ferrobase types`; protocol 8 envelope (`ready.limits` additions) | 2a, 3b, 4a |
| 2d-2 | Channels | `channels.define`, `channels.publish`; `chsub`, `chunsub`, `chpub`, `chready`, `chmsg`, `chgap`, `chclosed` frames; rules; limits; client `channel` | 2a, 3b, 4a. Shares the protocol 8 envelope with 2d-1 |
| 2d-3 | Yjs | Spikes S1 to S7 first (section 20). Then: the `yjs` field type; the four tables; the room; binary frames; chunks; awareness; access and protected keys; share credentials; compaction; versions; the server API (state, apply with expected sequence, restore, after-append trigger); text for FTS; the client provider and its local store | 2a, 2c, 1d, 3b, 4a. The spikes need nothing of 2d-1, 2d-2 or 2d-4 |
| 2d-4 | Convert | The `convert` service (crate `ferrobase-convert`): the `convert-worker` process and its limits; file to file; file to model and model to file; in-place patch of a source file; plain text; the `convert` server API. Omnidoc items O1 and O2 before the tasks that need them | 3b, 4a; omnidoc at the pin of ruling 40 |

- 2d-1, 2d-2 and 2d-4 can run in parallel. 2d-1 and 2d-2 both add JSON frames under protocol 8. The first of them that merges sets `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` to 8 and adds the `ready.limits` keys of section 19. The second adds only its frames.
- 2d-3 starts with its spike task. Its build starts after the owner reads the spike results, because a spike can change a ruling (S1, S4 and S6 can change the storage layout). 2d-3 needs nothing of 2d-4.
- 2d-4 needs nothing of 2d-1 to 2d-3. Its tasks that read or write a model wait for omnidoc item O2; its docx patch task waits for O1 (section 18.5).
- The package work of section 16 (Drive, Text, Calc) comes after 2d-3 and 2d-4. It is not part of 2d.

## 7. Protocol 8

### 7.1 The envelope

- JSON frames stay as in 2a section 4: one text frame, a `t` key, a strict parse.
- Binary frames are new. Each binary frame is one Yjs frame (section 12). Before a valid `hello`, a binary frame gets `error` `invalid_message`, as now (`server.rs:4439`).
- `PROTOCOL_VERSION` 8 and `MIN_PROTOCOL_VERSION` 8. A `hello` with 7 gets `unsupported_protocol` and the close 4001.
- `hello` gets one optional field, `share` (section 14.5). A `hello` has exactly one of `token` and `share`.
- `ready.limits` gets the keys of section 19.
- The message rate (2a section 10) counts each JSON frame, as now. Binary frames have their own bucket (section 12.6).

### 7.2 The frame catalogue

Client to server, JSON:

| `t` | Fields | Part |
|---|---|---|
| `hello` | as 7, plus `share` (string, optional; not with `token`) | 2d-3 |
| `sub`, `keys`, `agg`, `unsub`, `write`, `token`, `ping` | as 7 | — |
| `call` | `id`, `name`, `args` (any JSON value; required, `null` is a value) | 2d-1 |
| `chsub` | `id`, `channel` (`<package>.<name>` or `<package>.<name>:<key>`) | 2d-2 |
| `chunsub` | `id` | 2d-2 |
| `chpub` | `id` (of the channel subscription), `data` (any JSON value) | 2d-2 |

Server to client, JSON:

| `t` | Fields | Part |
|---|---|---|
| `ready` | as 7, more `limits` keys | 2d-1/2d-2 |
| `callResult` | `id`, `ok`; when ok: `value`, and `seq` when the call committed a write; when not ok: `error` (`ErrorBody`) | 2d-1 |
| `chready` | `id` | 2d-2 |
| `chmsg` | `id`, `data`, `from` (user id, or null for server code), `at` (server ms) | 2d-2 |
| `chgap` | `id`, `dropped` (count) | 2d-2 |
| `chclosed` | `id`, `code`, `message` | 2d-2 |
| `error` | as 7. Used for refused `chsub` and `chpub` (with `id`) | — |

Binary (both ways): the Yjs frames of section 12.

Examples:

```json
{"t":"call","id":"c7","name":"crm.mergeContacts","args":{"keep":"01JF8Z1Q0Q4W7N2C1H9K3B6D5E","drop":"01JF8Z1Q0Q4W7N2C1H9K3B6D5F"}}
{"t":"callResult","id":"c7","ok":true,"value":{"merged":3},"seq":4182}
{"t":"callResult","id":"c8","ok":false,"error":{"code":"rejected","message":"the contact is locked","reason":"locked"}}
{"t":"chsub","id":"h1","channel":"boards.cursors:01JF8Z5V7S3D2K0M4N6P8R1T9W"}
{"t":"chready","id":"h1"}
{"t":"chpub","id":"h1","data":{"x":120,"y":44}}
{"t":"chmsg","id":"h1","data":{"x":120,"y":44},"from":"01JF8YZ0A1B2C3D4E5F6G7H8J9","at":1797465600000}
{"t":"chgap","id":"h1","dropped":12}
{"t":"chclosed","id":"h1","code":"not_allowed","message":"the user can no longer read the board"}
{"t":"chunsub","id":"h1"}
```

### 7.3 Ids

- The `id` of `call`, `chsub`, `chunsub` and `chpub` follows `MAX_ID_BYTES` and the id text rule of 2a section 10 (`protocol.rs:261-264`).
- `chsub` ids share the id space of `sub` and `agg`: a live id cannot be used again (`id_in_use`). A call id is its own space: an id of a call that has no answer yet cannot be used again (`id_in_use`).

## 8. RPC (2d-1)

### 8.1 Server API

```ts
import { rpc, reject, jobs, kv } from 'ferrobase:server'

export const mergeContacts = rpc.define(
    'crm.mergeContacts',
    async (args: { keep: string; drop: string }, ctx) => {
        const keep = await ctx.db.get('crm/contacts', args.keep) // acts for the caller
        if (keep === null) reject('not_found', 'no such contact')
        let merged = 0
        await ctx.db.transaction(async (tx) => {
            merged = await moveDeals(tx, args.drop, args.keep)
            await tx.delete('crm/contacts', args.drop)
        })
        await jobs.enqueue('crm.reindex', { id: args.keep })
        return { merged }
    },
)
```

- `rpc.define(name, handler, options?)` registers at load only, as `routes.get` does (`server_module.js:572-599`). A second define of a name is a load error (`rpc_name_taken`).
- The name is `<package>.<name>`. The package part must be the package of the calling module (`rpc_name_package`), because the package of each call comes from the module (packages-4 ruling 16). `<name>` matches `^[a-z][a-zA-Z0-9]{0,63}$`.
- `handler(args, ctx)`:
  - `args`: the JSON value of the frame.
  - `ctx`: `{ user, db, admin: { db }, call: { id } }`. `user` is `{ id, role }`. `ctx.db` acts for the caller and `ctx.admin.db` has full authority, as for a route (`web/route.js:74-85`). `ctx.db.transaction` is the transaction of 3b.
  - The module imports (`kv`, `jobs`, `can`, `authorize`, `reject`, `files`, `mail`, `push`, `config`, `secrets`, `tokens`, `log`, `channels`, `yjs`, `convert`) work as in a route.
- The return value is the `value` of the answer. It must be JSON (`JSON.stringify` gives text). `undefined` gives `null`.
- `reject(code, message, { field, reason })` gives `ok: false` with that `ErrorBody` (3a).
- `options`: `{ scope?: 'read' | 'write' }`, default `write`. An API token with no `write` scope cannot call a `write` function (`not_allowed`). A `read` function can still not write through `ctx.db` with a read token: the scopes of the caller hold for each write (`route_call.rs:67-74`).
- `rpc.define` returns a frozen handle `{ name }` with the type `RpcFunction<Name, Args, Result>` for the stubs (section 8.6).

### 8.2 The call on the server

1. The connection checks the rate (a JSON frame), the id and that the connection has a user. A share connection gets `not_allowed` (section 14.5).
2. It looks up the name in the function table of the current generation. None: `unknown_function`.
3. It checks the in-flight calls of the connection (`rpc.maxInFlight`, 16). Over: `too_many_calls`.
4. It runs the function as a top-level call of the class `Route` on the shared threads, with the route places and the route wait (`routes.calls`, `routes.waitMs`). No place in the wait: `server_busy`.
5. The call limit is the route call limit (`serverCode.callLimitMs`, 10 s). Over: `timeout` (`shared.rs:175`).
6. Before each write, begin and commit, the call checks the caller again, as a route does (`route_call.rs:31-33`). A caller that is gone: the call fails with `session_ended`, and the connection closes with 4003 as for any frame.
7. The call records the commit sequence of each commit that it makes through `ctx.db` and `ctx.admin.db` (also of a transaction). The answer carries the largest one as `seq`. A call with no commit has no `seq`.
8. The answer must fit in `MAX_FRAME_BYTES` as a frame. A larger one is `result_too_large`. The writes of the call stay committed, and the error then also carries `seq` (section 8.4).
9. The call runs on the generation that it started on. A swap during a call does not stop it. The 4005 close of a swap (packages-4 ruling 28) ends the socket; the answer is then lost.

### 8.3 Order and the commit sequence

- The answer goes out on the connection's queue after every `commit` frame up to its `seq`. So when the client reads `callResult` with `seq` N, its live queries already got the changes of N.
- The client resolves `call()` when it reads the answer. It does not wait more, because the order of the queue already holds.
- Writes of an `after` hook or a job that the call caused are not in `seq`. They come later, as for a `write`.
- Calls of one connection run at the same time. Their answers come in the order in which they end, not the order of the frames.

### 8.4 Errors and outcomes

| Case | The client gets |
|---|---|
| The handler returns | `ok: true`, `value`, `seq` if it wrote |
| `reject` | `ok: false`, the app's code `rejected` with `reason` (3a) |
| A write of the call is refused (`rule_denied`, `invalid_row`, …) and the handler does not catch it | `ok: false` with that code, and `seq` if an earlier commit of the call stayed |
| The handler throws another value | `ok: false`, `server_error` with a fixed message (the log has the stack) |
| Over the call limit | `ok: false`, `timeout`, and `seq` if the call committed before the limit |
| No place | `ok: false`, `server_busy` |
| The socket ends before the answer | The client rejects the call with `unknown_outcome`. It does not send it again |

- `ErrorBody` gets one optional field in protocol 8: `seq`, only in a `callResult`. The other frames do not send it.
- A call is at most once. It has no key and it is not stored, unlike a `write` (2a section 9). A function that must be safe to retry takes its own key in `args` and checks it, for example with `kv`.

### 8.5 Offline

- `call()` is not queued (2c section 15, line 530). With no open socket, `call()` rejects at once with `offline`.
- A call waits in the client's send queue for the rate, as a `write` does (2a section 10). When its wait passes `CALL_WAIT_MS` (the call limit of `ready.limits.callLimitMs` plus 5 s) the client rejects it with `unknown_outcome` if it was sent, and `offline` if not.

### 8.6 Typed stubs

- `ferrobase types` writes `ferrobase-rpc.ts` into the client directory of each package that has functions. It has a type `Rpc` that maps each name to its arguments and its result:

```ts
// generated
import type * as crm from '../server/rpc.ts'
import type { RpcMap } from '@ferrobase/client/rpc'
export type Rpc = RpcMap<typeof crm>
```

- The generator does not read handler code. It imports the types of the exported handles of `server/rpc.ts` of the package and of its required peers. `RpcMap` keeps the exports whose type is `RpcFunction<Name, Args, Result>`, keyed by `Name`.
- A function that is not exported from `server/rpc.ts` still works. Its call has `unknown` types.
- The client API: `connection.call<N extends keyof Rpc>(name: N, args: Rpc[N]['args']): Promise<Rpc[N]['result']>`.
- The types are a help, not a check: the server does not validate `args` against them. A function validates its own input (with zod, for example).

### 8.7 HTTP routes stay

Uploads, downloads, streams, webhooks and public endpoints stay HTTP routes (3b). A function has no body stream, no headers and no public mode.

## 9. Channels (2d-2)

### 9.1 Server API

```ts
import { channels } from 'ferrobase:server'

channels.define('boards.cursors', {
    subscribe: { row: 'boards/boards', can: 'read' },
    publish: { row: 'boards/boards', can: 'read' },
    maxBytes: 2048,
    publishPerSecond: 20,
})

channels.define('crm.announcements', {
    subscribe: 'signedIn',
})

// in an after hook, a job, a route, a function or a channel rule
await channels.publish('boards.cursors:' + boardId, { kind: 'reset' })
```

- `channels.define(name, options)` registers at load only. The name follows section 8.1 (`channel_name_taken`, `channel_name_package`).
- `subscribe` is required. `publish` is optional; without it, no client can publish.
- A rule is one of:

| Rule | Meaning | Key | When it is checked |
|---|---|---|---|
| `'signedIn'` | Each connection with a user | Any key, or none | At `chsub` |
| `{ row: '<package>/<collection>', can: 'read' \| 'update' }` | The key is a row id. The user passes when the row's rule for that operation passes | Required: a row id | At `chsub`, and again after each commit that changes a table that the rule reads (the same recompute as a live subscription, 1b) |
| `async (ctx) => boolean` with `ctx = { user, key, db }` | Server code decides. `db` acts for the user | Any key, or none | At `chsub` (for `subscribe`) and at the first `chpub` of the subscription (for `publish`). The result holds for the life of the subscription |

- `maxBytes` (default `channels.maxMessageBytes`, 16 KiB; at most 64 KiB) bounds the JSON text of one `data`.
- `publishPerSecond` (default `channels.publishPerSecond`, 10; at most 50) and a burst of two times it bound the client publishes of one subscription.
- `channels.publish(channel, data)`: server code of the package publishes to a channel of its own package (`channel_name_package` else). It returns when the message is in the queues of the connections. Inside `db.transaction`, the message waits for the commit and is dropped on a rollback. This holds for a publish that the transaction callback awaits; a publish that runs after the callback ended goes out at once. One transaction holds at most `channels.queueMessages` publishes; one more is `rate_limited` (plan 2d-2, ruling AG). A guard, a `before` or `beforeCommit` hook, a data step and a seed refuse it with `unavailable_here` (plan 2d-2, rulings U and W).

### 9.2 The flow

1. `chsub`: the server checks the rate, the id, the name (`unknown_channel`), the key (1 to 128 bytes, no control character; `invalid_channel_key`), the count (`channels.maxSubscriptions`, 64; `too_many_channels`) and the `subscribe` rule (`not_allowed`). Then it sends `chready`.
2. Messages: each `chmsg` carries the `id` of the subscription. A message goes to each subscription of the channel and key on each connection, except the subscription that published it. Other connections of the same user get it.
3. `chpub`: the server checks that the id is a live channel subscription (`not_subscribed`), the size (`message_too_large`), the rate of the subscription (`rate_limited`) and the `publish` rule (`not_allowed`). It stamps `from` (the user id) and `at`. A share connection cannot subscribe or publish (`not_allowed`).
4. `chunsub` ends the subscription. It has no answer, like `unsub`, and it is free of the message rate.
5. A `row` rule that no longer passes ends the subscription with `chclosed` (`not_allowed`). A deleted row ends it with `chclosed` (`not_found`). A fault of the recheck ends it with `chclosed` and the code of the fault (`server_busy`, `storage`): the client must send `chsub` again (plan 2d-2, ruling P). The recheck runs after each commit that changes the rule's collection or a collection that its read rule reads; for `can: 'update'`, also a collection that the update rule reads (plan 2d-2, ruling O).
6. A swap of the server code (a reload, or an operation) and the stop of a Rust package check each live subscription against the channel definitions now. A channel that is gone, or whose definition changed (a rule, `maxBytes`, `publishPerSecond`), ends the subscription with `chclosed` (`channel_changed`); a `chsub` that waits for its function rule gets an `error` with that code. A subscription whose channel has the same definition stays. The client can send `chsub` again, under the new rule (plan 2d-2, ruling AF). A JS function rule carries the build id of the generation that defines it: a swap to another build changes its definition, also when the code of the rule is the same, and a swap that keeps the build (a grant change) keeps it (plan 2d-2, ruling AI). A Rust function rule has no build: the stop of its package ends its subscriptions.

### 9.3 Delivery

- Channels are lossy and not stored. A connection has a queue of `channels.queueMessages` (256) messages. When it is full, the server drops the oldest messages and then sends one `chgap` with the count before the next `chmsg`.
- A slow channel consumer never closes the socket and never slows the commit feed. The commit feed keeps its own bound (2a section 10, `fell_behind`).
- A reconnect does not replay. The client sends `chsub` again for each live channel subscription.
- Order: messages of one publisher to one channel and key arrive in order. No order holds across publishers.
- Order of a call: a server function that publishes to a channel of the caller's own connection before it answers gives the `chmsg` before its `callResult`. This does not hold while a commit of the connection is queued or waits for a feed permit: then the `chmsg` waits for that commit (rulings 9 and 10 of plan 2d-2), and a `callResult` with no `seq` can go out before it. It also does not hold for a call whose caller lost its session (`session_ended`): the connection closes after the `callResult` and sends no queued `chmsg`.

## 10. The `yjs` field (2d-3)

### 10.1 Schema

```ts
import { collection, defineSchema, text, relation, user, eq, yjs } from '@ferrobase/client/schema'

export default defineSchema({
    docs: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true }),
            body: yjs({
                protectedKeys: ['clientAuthors', 'editEvents'],
                text: { field: 'body_text', from: 'xmlFragment:prosemirror' },
            }),
            body_text: text({ derived: true }),
        },
        rules: {
            read: (doc) => eq(doc.owner, user.id),
            update: (doc) => eq(doc.owner, user.id),
        },
        search: { fields: ['title', 'body_text'] },
    }),
})
```

| Option | Meaning |
|---|---|
| `protectedKeys` | Root names that only server code may change. At most 32 names |
| `text` | `field`: a `text` field of the same collection with `derived: true`; `from`: a root extractor, `text:<root>`, `xmlFragment:<root>` or `map:<root>` (a map of text cells). The server writes the extracted text there (section 17) |

- The value of a `yjs` field in a row is the document id: a ULID text. A rule can compare it as a relation. It is never null after the insert.
- **The document id is fixed for the life of the row.** An insert can give it (a ULID that the client made, for offline creation, section 13.3) or leave it out; then the server makes one. An update of the field is `invalid_row`, also from server code. A package that wants a new document makes a new row.
- A `yjs` field cannot have a field rule (`yjs_field_rule`), cannot be in an index, and cannot be in a search index. Section 14 gives the access.
- A `text` field with `derived: true` is written only by the server. Clients cannot write it (`invalid_row`). It is not sent in rows (not in `snapshot`, `delta`, `change`, `keyed`), but FTS indexes it and sends its snippets. It cannot have a read rule (`search.rs:173-178`). Section 17 gives the reason.
- The insert of a row creates its `_yjs_documents` row in the same transaction. The delete of a row deletes its documents, updates, checkpoints and versions in the same transaction.
- Core `yjs` holds no file id and no file reference (decision 10).

### 10.2 The four tables **[hard]**

Core tables, made by the DDL of the data core at open, as `_files` (`files/rows.rs:13-32`). Server code and rules cannot read or write them. Every statement is constant text with bound values.

```sql
CREATE TABLE IF NOT EXISTS _yjs_documents (
    id TEXT PRIMARY KEY,                    -- ULID, the value of the field
    collection TEXT NOT NULL,               -- '<package>/<collection>'
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    seq INTEGER NOT NULL DEFAULT 0,         -- the document sequence
    checkpoint_seq INTEGER NOT NULL DEFAULT 0,
    log_bytes INTEGER NOT NULL DEFAULT 0,   -- bytes of _yjs_updates after checkpoint_seq
    log_rows INTEGER NOT NULL DEFAULT 0,
    text_seq INTEGER NOT NULL DEFAULT 0,    -- the seq that the derived text holds
    notified_seq INTEGER NOT NULL DEFAULT 0, -- the seq up to which the after-append trigger ran (section 15.3)
    created_at INTEGER NOT NULL,
    UNIQUE (collection, record, field)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_updates (
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    data BLOB NOT NULL,                     -- the updates of one batch, merged with yrs merge_updates_v1
    PRIMARY KEY (document, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_checkpoints (
    document TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,                   -- the last seq that the state covers
    state BLOB NOT NULL,                    -- encode_state_as_update_v1 of the document
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_versions (
    id TEXT PRIMARY KEY,
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    state BLOB NOT NULL,                    -- a full encoded state, never a yrs Snapshot (record 9.1)
    kind TEXT NOT NULL CHECK (kind IN ('manual', 'auto', 'before_apply', 'before_restore')),
    label TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
```

- The sequence row is small (`_yjs_documents`); the full state is in its own row. The record measured 44 MB of WAL for 1,000 edits when the state and the sequence share a row, and 9.4 MB (1.6 MB with 10 edits for each commit) when they do not (record 9.3).
- `_yjs_updates` holds one row for each committed batch, not one for each client update.
- A package that keeps files with a version (an export, the native source) keeps them in its own collection, with the version id (section 16.5).

## 11. The room

### 11.1 Life cycle

```
closed ──first open (state request)──► loading ──checkpoint + log replay──► open
open ──last connection leaves──► idle ──30 min (yjs.parkAfterMs)──► parking ──checkpoint if log rows > 0──► closed
idle ──a connection opens──► open
any ──replay or commit fails──► broken (connections get error storage; the next open tries again)
```

- Rooms live in a table of the hub, which belongs to the app object. No `static`, no global cache (owner decision 9).
- A load reads the checkpoint and the updates after it in one read transaction and applies them to a new `yrs::Doc` with GC on.
- `yjs.maxOpenDocuments` (1,000) bounds the rooms of the server. At the bound, an open parks the idle room that was used least recently. When no room is idle, the open gets `server_busy`.
- Park writes a checkpoint when the log has rows (owner decision 9), then frees the memory. Before park, a pending after-append trigger runs (section 15.3). Durability never depends on park: each acknowledged batch is already in the log.
- Server code (`yjs.state`, `yjs.apply`, `yjs.restore`) opens a room for its call when none is open, and the room parks after the idle time as any room.

### 11.2 The write path

For each document, one batch at a time:

1. An `update` frame arrives (whole or reassembled, section 12.4), or server code calls `yjs.apply`. The server checks the connection's role for the document (section 14). Read-only: the update is dropped, and the first drop for each document sends one `error` frame `read_only` (section 14.1).
2. It decodes the update (`Update::decode_v1`). A decode failure is `invalid_update`.
3. It applies the update to the room's document in a `yrs` transaction and reads the changed root types. A change of a protected root key by a client is `protected_key`: the update is refused and the room rebuilds its state (step 7).
4. The update joins the pending batch. The batch closes after `yjs.batchWindowMs` (20 ms) from its first update, or at `yjs.batchMaxBytes` (1 MiB). An update of server code closes the batch at once and goes in its own batch.
5. **One append transaction for many documents.** One Yjs writer task of the app collects the closed batches of all rooms and commits them in one writer transaction. In it, for each batch: it checks the update rule of the row again for each distinct user of the batch; it inserts one `_yjs_updates` row with the merged updates; it advances `seq`, `log_bytes` and `log_rows`. A batch whose user lost the update right is removed from the transaction, and its connections get `not_allowed`.
6. After the commit: each sender gets an `ack` frame for each of its updates, with the new document sequence. Each other connection of the room gets one `update` frame with the merged bytes and the sequence. The ack and the broadcast never go out before the commit.
7. On a rollback or a refusal: the room drops its document and loads it again from the database, then applies the updates of the batches that were not part of the failed transaction. The client of a refused update keeps it; the client of a rolled-back update gets `error` `storage` and sends its state-vector diff again after a new state request.

- The append transaction takes no database commit sequence and sends no `commit` frame. Yjs tables are not row changes. Without this, each batch would send a `commit` frame to every socket of the server.
- The append transaction uses the single writer, as any write. Spike S4 measures its latency under mixed load.

### 11.3 Compaction

A room compacts when, after an append:

- `log_bytes` > max(`yjs.compactLogBytes` (1 MiB), `yjs.compactRatio` (0.25) × the bytes of the checkpoint), or
- `log_rows` > `yjs.compactMaxRows` (2,000).

Compaction encodes the full state of the room (GC on), writes the `_yjs_checkpoints` row with the room's sequence, deletes the update rows at or below it, and sets `checkpoint_seq`, `log_bytes`, `log_rows`, all in one transaction. It runs when the rule says so, also in a room that never becomes idle (record 9.3). It runs on the Yjs writer task, between append transactions, so the document is not changing during the encode.

- The record measured 17.3 MB of WAL for one checkpoint and prune (record 9.3). The ratio rule keeps the rate of such commits low for a large document: a 17 MB state compacts after about 4 MB of log.
- GC gives no fixed size bound (record 9.1): many clients that each insert and delete leave ids. `yjs.maxStateBytes` (128 MiB) refuses an update that makes the encoded state larger (`document_too_large`).

### 11.4 Reads

- A state request with a state vector gets the diff `encode_state_as_update_v1(sv)` from the room. A state request with `seq` S, when S ≥ `checkpoint_seq` and the log holds every batch after S, can get the log rows after S instead. The server chooses the smaller answer when it can tell without encoding twice (S5 and S7 decide the rule).
- A client whose state vector is older than the checkpoint still gets a correct diff: the diff comes from the full state, not from the log (record 9.1, first test).

## 12. The binary Yjs frame **[hard]**

### 12.1 Layout

All integers are big-endian.

```
offset  size  field
0       1     kind
1       16    document id (the 128 bits of the ULID)
17      8     seq (u64; the meaning depends on the kind)
25      ...   payload
```

- A frame shorter than 25 bytes, an unknown kind, or a document id that the connection has not opened (except for `state_request`) is `error` `invalid_message` (a JSON frame, since it names no document) and the frame is dropped. The socket stays open.
- A JSON `error` frame refers to a document by its ULID text in `id` (for example `"id":"y:01JF8Z…"`). Binary errors use kind `0x08`.

### 12.2 Kinds

| Kind | Name | Direction | `seq` | Payload |
|---|---|---|---|---|
| `0x01` | `update` | c→s | The client's counter for this document on this connection, from 1 | One Yjs v1 update, at most `yjs.maxUpdateBytes` (256 KiB) |
| `0x01` | `update` | s→c | The document sequence of the batch | The merged updates of the batch |
| `0x02` | `state_request` | c→s | The last document sequence that the client applied, or 0 | The client's state vector (v1). It opens the room for this connection |
| `0x03` | `state_reply` | s→c | The document sequence that the reply covers | `flags` (u8: bit 0 read-only; the other bits are 0 in protocol 8), `sv_len` (u32), the server's state vector, then the diff (v1 update) |
| `0x04` | `awareness` | both | 0 | One y-protocols awareness update, at most `yjs.awarenessBytes` (16 KiB) |
| `0x05` | `chunk` | both | The `seq` of the frame that the chunks make | `inner_kind` (u8), `transfer` (u32), `index` (u32), `count` (u32), `total_bytes` (u64), then at most `yjs.chunkBytes` (256 KiB) of the inner payload |
| `0x06` | `ack` | s→c | The client counter of the update | `doc_seq` (u64): the document sequence that holds it |
| `0x07` | `chunk_ack` | both | 0 | `transfer` (u32), `index` (u32): the highest chunk received in order |
| `0x08` | `error` | s→c | The client counter of the update, or 0 | UTF-8 JSON `{"code": "...", "message": "..."}` |
| `0x09` | `close` | c→s | 0 | Empty. The connection leaves the room |
| `0x09` | `closed` | s→c | 0 | UTF-8 JSON `{"code": "...", "message": "..."}`. The server removed the connection from the room |

### 12.3 Open, sync and leave

1. The client sends `state_request` with its state vector (empty for a new local document) and its last `seq`.
2. The server finds the document (`unknown_document` when no `_yjs_documents` row has the id), checks the read rule (`not_allowed`) and the count (`yjs.maxDocumentsPerConnection`, 32; `too_many_documents`). It sends `state_reply`.
3. The client applies the diff, then sends its own diff against the server's state vector as `update` frames (whole or chunked). This is the offline merge (section 13).
4. After the reply, the connection gets each committed `update` of the room, in sequence order.
5. `close`, a socket end, or an access loss removes the connection from the room. Its awareness states get a synthetic leave (section 12.5).

- Frames that the client sends for a document before its `state_reply` wait in the order of arrival. The wait holds at most `RATE_BURST` frames, as the frame queue of 2a.
- A reconnect sends `state_request` again for each open document. The `seq` lets the server answer from the log when it is shorter.

### 12.4 Chunks and backpressure

- A frame whose payload is larger than `yjs.chunkBytes` goes as `chunk` frames. Each chunk names the inner kind (`update` or `state_reply`), a transfer number of the sender, its index (from 0) and the count. `total_bytes` is the same in each chunk.
- The receiver acknowledges with `chunk_ack`. The sender keeps at most `yjs.chunkWindow` (8) chunks without an ack.
- The receiver reassembles. Limits:
  - `total_bytes` of one transfer ≤ `yjs.maxTransferBytes` (64 MiB). Over: the server sends `error` `transfer_too_large` and drops the transfer.
  - One inbound transfer for each document of a connection. A second one is `transfer_order`.
  - All reassembly buffers of the server ≤ `yjs.reassemblyBytes` (512 MiB). Over: `server_busy`; the client tries again after its back-off.
  - A chunk out of order, a changed `count` or `total_bytes`, or a transfer with no chunk for `yjs.transferIdleMs` (30 s) is `transfer_order`, and the transfer is dropped.
- An `update` from a client of more than `yjs.maxUpdateBytes` is allowed only through chunks, and only as the first update after a `state_reply` (the offline diff). Other large client updates are `update_too_large`. A client with a large local change after the open sends it as several updates, which Yjs allows.
- The server sends its own chunked frames with the same window. A connection that does not acknowledge for `yjs.transferIdleMs` is removed from the room (`closed`, `slow_client`). The socket stays.
- Each frame stays at or below `MAX_FRAME_BYTES` (1 MiB): 25 bytes of header, 21 bytes of chunk header and 256 KiB of data.

### 12.5 Awareness

- Awareness is not stored. The room keeps the latest awareness state of each awareness client id, and the connection that sent it (`yrs::sync::Awareness`).
- A client sends at most one `awareness` frame for each document each `AWARENESS_MS` (100 ms). The server keeps only the newest frame of a connection when frames come faster than `yjs.awarenessPerSecond` (20) and drops the others with no error.
- The server sends each awareness update to the other connections of the room. A read-only connection can send awareness (its cursor shows).
- A connection may change only the awareness client ids that it introduced. An update for another connection's id is dropped.
- **Synthetic leave.** When a connection leaves the room for any reason (`close`, socket end with or without a close frame, access loss), the server makes an awareness update that sets each of its client ids to null with the clock plus one, and sends it to the room.
- Awareness frames use the Yjs bucket (section 12.6) but are never refused with `rate_limited`; they are dropped.

### 12.6 Rate

- Binary frames have their own bucket for each connection: `yjs.ratePerSecond` (100) and `yjs.rateBurst` (400). A refused `update` gets `error` `rate_limited` with its counter; the client sends it again after `RATE_RETRY_MS` (2a). Chunks and chunk acks take one token each.
- The client provider merges local updates for `UPDATE_BATCH_MS` (30 ms) before it sends, so that typing costs at most about 33 frames a second for each document.

## 13. Offline and the client store

### 13.1 The store

- The client keeps each document that it opened in a local Yjs store: the merged state, plus the updates that the server has not acknowledged.
- The store has the scope of `QueueStorage` (server and user; 2c section 8) and its sign-out and change-of-user rules: a sign-out or a change of user deletes the documents of the scope.
- Web: IndexedDB, in the same database as the queue. Native: the SQLite of the queue. The store compacts its own entries on load.

### 13.2 Reconnect

- At reconnect, the provider sends `state_request` with its state vector. It sends its diff against the server's state vector (section 12.3), not the old raw updates. Because the document keeps its identity (no re-seed), the diff always applies (record 9.1).
- An update that got an `ack` is removed from the unacknowledged list. A state vector does not tell that the server holds a deletion (record 9.1), so the client tracks acks, not state vectors.
- A change of the database id (a restore, 2c section 12) needs nothing more: the client sends its diff, and the server merges it. A document that is gone (`unknown_document`) keeps its local state as **recoverable** (section 13.4).

### 13.3 Offline creation

- A client can insert a row with a `yjs` field offline. It gives the document id (`newId()`) in the insert. The 2c queue holds the insert.
- The provider edits the local document at once. Its `state_request` gets `unknown_document` until the insert is applied. The provider then waits for the insert's `writeResult` and sends the request again.
- The server accepts a client document id that no `_yjs_documents` row has. A used id is `conflict` (2c section 12 handles it as any insert conflict).

### 13.4 Recoverable work

- The provider keeps the local state of a document that is gone or refused for good, under its id. The app reads the list with `connection.yjs.recoverable()` and can export it, merge it into another document by its own logic, or discard it.
- Convergence does not mean that every offline edit stays visible: an edit inside a paragraph that another peer replaced disappears from view (record 9.1). This is CRDT behavior, not a fault. The app shows versions so that a user can find the text.

## 14. Access

### 14.1 Row rules

- Open: the read rule of the row, for the connection's user. A failure is `not_allowed`; no row is `unknown_document`.
- Edit: the update rule of the row. The room keeps the result for each connection and recomputes it after each commit that changes a table that the rule reads (as live subscriptions do, 1b). The append transaction checks it again (section 11.2, step 5).
- A connection that can read and not edit is read-only. `state_reply` says so (flag bit 0). Its updates are dropped; the first drop for each document sends `error` `read_only`. The client keeps the updates and sends them when the role changes (a new `state_reply` without the flag after a recompute). This is the fix of tinycld problem P4 (record section 3.4).
- A connection that loses the read right gets `closed` (`not_allowed`).
- Server code acts with the authority of its view: `yjs` calls through `ctx.db`'s user check the row rules of that user; calls in a job, a hook or through `ctx.admin.db` have full authority (section 15.1).

### 14.2 Protected root keys

- `protectedKeys` names root types that only server code changes (tinycld: `clientAuthors`, `clientFirstSeen`, `editEvents`; record section 3.3). A client update that changes one is refused whole with `protected_key` (section 11.2, step 3).
- Server code changes them with `yjs.apply` (section 15).

### 14.3 No ACL inside a document

A document is one unit of access. A package that needs parts with other access splits them into more `yjs` fields or more rows.

### 14.4 Comments

Comments are rows of a collection of the package, with their own rules. A comment anchors to the document with a Yjs relative position, stored as `json`.

### 14.5 Share credentials

Ferrobase has no share links today. 2d-3 adds the smallest part that a share link needs:

- Server code mints a share credential: `yjs.shareToken({ document: { collection, id, field }, role: 'read' | 'edit', share: { collection, id }, expiresAt })`. It is a signed token of 3b `tokens`, bound to the package.
- `share` names a row of the package (for example a Drive share-link row). The credential holds while that row exists. A delete of the row revokes it.
- A `hello` with `share` in place of `token` makes a share connection. It has no user. `ready.user` is `null` and `ready.auth.kind` is `share`.
- A share connection can only open its one document, with its role. It cannot `sub`, `agg`, `write`, `call` or `chsub` (`not_allowed`).
- The room checks that the share row exists at open and in each append transaction, in place of the row rules. An edit role still obeys protected keys.
- Share connections count against `MAX_CONNECTIONS_PER_USER` under the key `share:<share row id>`.
- An expired token gets close 4002, as an expired access token.
- A package that serves files to a share visitor checks the same token in its own route (section 16.3).

## 15. Server API for documents (2d-3)

### 15.1 The API

```ts
import { yjs } from 'ferrobase:server'

const target = { collection: 'docs/docs', id: row.id, field: 'body' }

const { state, seq } = await yjs.state(target)            // the current full encoded state
const old = await yjs.state(target, { seq: 120 })         // the state at a sequence, when it is kept
const { seq: next } = await yjs.apply(target, update, { expectSeq: seq, version: 'Before upload' })
const v = await yjs.createVersion(target, { label: 'Before review' })
const list = await yjs.versions(target)
await yjs.deleteVersion(target, v.id)
await yjs.restore(target, v.id, { expectSeq: next })

yjs.onAppend('docs/docs.body', async ({ target, seq, fromSeq }) => {
    // a debounced job: export a file, update asset references, make an auto version
}, { delayMs: 30_000 })

const token = await yjs.shareToken({ document: target, role: 'read', share: { collection: 'docs/links', id }, expiresAt })
```

| Function | Meaning |
|---|---|
| `yjs.state(target, { seq? })` | The full encoded state (`Uint8Array`, `encode_state_as_update_v1`) and its document sequence. With `seq`: the state at that sequence. It is available when `seq` ≥ `checkpoint_seq` (the checkpoint plus the log rows up to `seq`) or when a version has exactly that sequence; else `not_retained` |
| `yjs.apply(target, update, { expectSeq?, version? })` | Appends one Yjs update as new edits, with the server's client id, through the write path of section 11.2. With `expectSeq`: the append commits only when the document sequence equals it at the commit; else it throws `stale_revision` with the current `seq`. With `version`: a version of kind `before_apply` with that label is written in the same transaction, before the update. Returns the new sequence. Protected keys may change |
| `yjs.createVersion(target, { label?, kind? })` | Encodes the full state and writes a `_yjs_versions` row (`manual` or `auto`). Returns `{ id, seq }` |
| `yjs.versions(target)`, `yjs.deleteVersion(target, id)` | Lists (id, seq, kind, label, created_by, created_at) and deletes versions |
| `yjs.restore(target, versionId, { expectSeq? })` | Writes a version of kind `before_restore`, then appends new edits that make the content of each root type equal to its content in the version (section 15.2). `expectSeq` as for `apply` |
| `yjs.onAppend('<collection>.<field>', handler, { delayMs })` | The after-append trigger (section 15.3) |
| `yjs.shareToken(...)` | Section 14.5 |

- `target` is `{ collection, id, field }` of a `yjs` field. A field of another package is refused unless the package names the owner as a required peer (packages-4 section 7.2).
- In a route or a function, `yjs` calls check the row rules of the caller (read for `state` and `versions`; update for `apply`, `restore` and versions that write). In a job, a hook, an `onAppend` handler or a registry entry, they have full authority. A share connection never reaches server code.
- `apply` and `restore` inside `db.transaction` join that transaction: the append commits or rolls back with the rows of the transaction. This lets a package write its own rows (an export record, a version file) in the same commit as the edit.
- Server code builds updates with the `yjs` npm package in its bundle, from the state that `yjs.state` gives. A Rust package uses `yrs` directly.

### 15.2 Restore as new edits

- A restore never loads the old state as the document: an older state applied to the current document does not undo later edits (record 9.1).
- Core restore is generic: in one `yrs` transaction with the server's client id, for each root type of the version, it deletes the current content of the root and inserts a deep copy of the version's content. Clients keep their ids and their offline edits; an offline edit to content that the restore deleted disappears from view, as in record 9.1.
- A package that wants a smaller diff (a ProseMirror tree diff, a cell diff) computes the update itself and calls `yjs.apply` with `expectSeq` and `version`.

### 15.3 The after-append trigger

- `yjs.onAppend` registers one handler for a `yjs` field of the package, at load. A second one is a load error (`yjs_trigger_taken`).
- After an append, when no append comes for `delayMs` (default `yjs.appendDelayMs`, 30 s; at least 1 s), and before a park, the server enqueues one job of 3b with `{ target, seq, fromSeq }`. `fromSeq` is `notified_seq`; `seq` is the sequence at the enqueue.
- One job at a time for each document. Appends during the job make one more job after it ends.
- When the job ends with no error, the server sets `notified_seq` to its `seq`. So a restart, or a job that failed for good, still leaves the document with `seq` > `notified_seq`, and the server enqueues a job again at the next start and at each start after that, until one succeeds. The trigger is at least once.
- The handler reads the state itself (`yjs.state`). It may call `yjs.apply`; its own append does not trigger it again when the append is from the handler's job (the server sets `notified_seq` past it).

## 16. Files of a document: reference design for packages

This section is not core code. It shows how a package (Drive, Text and Calc in tinycld) builds files on the API of section 15 and the `convert` service of section 18. tinycld Drive serves the same routes today (`drive/server/register.go:224-258`). The rules come from record section 9.2 and from the owner's decision 6, which decision 10 moved here.

### 16.1 The rows

```ts
items: collection({
    fields: {
        name: text({ required: true }),
        doc: yjs({ protectedKeys: ['clientAuthors'], text: { field: 'body_text', from: 'xmlFragment:prosemirror' } }),
        body_text: text({ derived: true }),
        file: file(),                  // the last export
        source: file(),                // the native file that the document came from
        export_seq: int(),             // the document sequence of `file`
        export_inputs: text(),         // the input fingerprint of `file`
    },
    fieldRules: { file: { write: () => or() }, source: { write: () => or() }, export_seq: { write: () => or() }, export_inputs: { write: () => or() } },
}),
assets: collection({ fields: { item: relation('items', { onDelete: 'cascade' }), file: file() } }),
versions: collection({ fields: { item: relation('items', { onDelete: 'cascade' }), yjs_version: text(), file: file(), source: file() } }),
```

- Only server code writes `file`, `source`, `export_seq` and `export_inputs` (a field write rule that no user passes, as `note_count` in `example/packages/notes/schema.ts`).
- Files stay attached through the normal file references of 1e: one file in each `file` field.

### 16.2 The export

- The `onAppend` handler of the field enqueues the package's export job (or is it).
- **Inputs.** The fingerprint is a SHA-256 over the document sequence, the source file id, the asset file ids, the highest `_seq` of the comment rows of the item, and the converter version of the package. It is the package's choice which inputs count.
- **Convert.** The job reads `yjs.state`, maps the Yjs layout to omnidoc's model (package code, section 18.4), and calls `convert.write(model, { format, source })`. With `source`, the service patches the source in place (section 18.3).
- **One job for each revision.** The package keeps the running job for each fingerprint (for example in `kv` or in a job key) so that two readers of one revision share it.
- **Publish.** In one `ctx.admin.db` transaction: read `export_seq`; if the job's sequence is lower, drop the result (a slow export never overwrites a newer one); else write `file`, `export_seq` and `export_inputs`.
- The `file` field changes only at a publish, not on each edit (record problem P6).

### 16.3 The stable URL

- The package serves a route of its own, for example `routes.get('/items/:id/file', …)` at `/api/drive/items/:id/file`, as tinycld does (`drive/server/register.go:224-226`). The URL does not change while the row exists (record problem P7). A raw `/api/files/<id>` URL changes at each export.
- The route checks the row's read rule (or a share token of section 14.5), and serves the export when its fingerprint equals the fingerprint of now; else it waits for the shared job for a bounded time, then answers 503 with `Retry-After`.
- It sends `ETag: "<doc id>.<seq>.<first 16 hex of the fingerprint>"` (a strong validator) and answers `If-None-Match` with 304.

### 16.4 Uploads with `If-Match`

- `routes.put('/items/:id/file', …, { stream: true })` takes the new file. It requires `If-Match` (428 without it; `*` refused).
- It parses the sequence from the tag, then: `convert.read(bytes, { format })`; maps the model to the target Yjs layout; diffs it against `yjs.state` to make an update (reusing asset ids when image bytes match: record 9.2 measured 32 bytes against 2,060,024); and calls `yjs.apply(target, update, { expectSeq, version: 'Before upload' })` in a transaction that also sets `source` to the uploaded file.
- `stale_revision` from `yjs.apply` becomes 412 with the current tag. The check runs at the commit, so it cannot race (record 9.2, "check external writes at commit").
- A file that the package cannot express as edits gives 409. The caller then asks for a **conflict copy** (a new item, so a new document) or an **explicit replacement** (a new item that takes the old item's place; the old item and its document stay as a version or in the trash). The document id of a row never changes (ruling 12), so old offline work of the old document stays on its row or as recoverable (section 13.4).
- The uploaded bytes become the current export only when the export of the new state gives the same model (they then represent the accepted revision, record 9.2).

### 16.5 Versions with files

- The package calls `yjs.createVersion` and, in the same transaction, writes a `versions` row with the version id and copies of the files that it wants to keep (the export, the source). Calc keeps the source of each version, because it patches the original workbook (record 9.2, `calc/server/persist.go:69-93`).
- A restore is `yjs.restore` (or the package's own diff and `yjs.apply`), plus the package's own choice for `source`.
- tinycld serves a version's file at `GET /api/drive/versions/{id}/file` (`drive/server/register.go:228-230`).

### 16.6 Assets

- Asset ids live in a root map of the package's layout. The `onAppend` handler reads the map and attaches new file ids to `assets` rows of the item, and deletes the rows of ids that left the map. The owner check of 1e (`attach_new`, ruling 11) applies to the attach. Core `yjs` never reads the map.

## 17. Search

- The `text` option names a `text` field with `derived: true` and a root extractor. After the last append, when no append comes for `yjs.textDelayMs` (10 s), and at park, the server walks the root of the `yrs` document and writes the text into the field with a normal row write. `text_seq` takes the document sequence that the text holds. The index lags edits by the delay (record 9.4). No document parser runs: the text is in the document.
- The text is readable by each reader of the row, because each reader of the row may open the document. FTS refuses a field with a read rule, since a match would tell what a hidden field holds (`search.rs:173-178`); a derived field has no read rule and needs none.
- The derived field is not sent in rows: a large document would else go to each list subscription. Snippets of a search are sent, as for any FTS field (1d).
- The text write is a row change: it bumps the row's `_version` and sends a `change` to subscribers of the row (with no derived field in it). The 10 s delay bounds that to about 6 changes a minute while a user types.
- A package whose text needs a format (the cached values of a workbook) writes its own derived field from an `onAppend` handler, with `convert.text` when it has a file.

## 18. The `convert` service (2d-4)

### 18.1 What it is

A small core service in the crate `ferrobase-convert`. It converts files with omnidoc, in a limited process. It knows nothing of Yjs, rows or packages.

### 18.2 The converter process

- The binary has a hidden command, `ferrobase convert-worker`. The service starts it for each conversion, with an empty environment, no open file other than its pipes, and a private temp directory.
- The worker sets its own limits first, before it reads a byte: address space `convert.memoryMb` (1,024), CPU time `convert.cpuMs` (60,000), file size (the output limit). The limits come from the worker, so the server needs no `pre_exec` and no `unsafe` code.
- The worker has no network. It uses only the byte APIs of omnidoc (`open_bytes`, `open_bytes_as`), never `open_url`. On Linux it installs a seccomp filter that refuses `socket` and `connect`.
- Input and output go through the pipes, in frames with a length. The service kills the worker after `convert.timeoutMs` (120,000) of wall time. omnidoc has no cancellation, so a kill is the only stop.
- At most `convert.workers` (2) workers run at once. A call waits for a place, at most `convert.waitMs` (30,000); then `server_busy`.
- A crash, a kill or a limit gives `convert_failed`. A format that omnidoc cannot read or write gives `unsupported_format`.
- This is the model of the mail package for hostile MIME. No such process exists on `main` yet, so 2d-4 builds the worker command, and the mail package uses it too.

### 18.3 The API

```ts
import { convert } from 'ferrobase:server'

const pdf = await convert.file(docxBytes, { from: 'docx', to: 'pdf' })
const model = await convert.read(xlsxBytes, { format: 'xlsx' })
const bytes = await convert.write(model, { format: 'xlsx', source: sourceBytes })
const text = await convert.text(bytes, { format: 'docx' })
```

| Function | Meaning |
|---|---|
| `convert.file(bytes, { from, to })` | One omnidoc conversion between two of its formats |
| `convert.read(bytes, { format })` | A docx or xlsx file to omnidoc's model, in its serialized form (omnidoc item O2) |
| `convert.write(model, { format, source? })` | The model to a file. With `source`: an in-place patch of the source, which keeps each part and the XML that the model does not change. xlsx: `omnidoc-xlsx` `File::edit` and `File::save` (`crates/xlsx/src/edit/mod.rs:1-4`). docx: the editor of omnidoc item O1 |
| `convert.text(bytes, { format })` | Plain text through omnidoc's `txt` writer |

- Rust code (core and Rust packages) calls the same functions through `ferrobase_convert::Convert`, which the app object owns.
- The degradations of omnidoc (WARN events) come back as a list with the result, so a package can show what did not convert.
- Fidelity: 2d trusts omnidoc's own round-trip tests (`crates/docx/tests/office_roundtrip.rs`, the editor tests in `crates/xlsx/src/edit/`). 2d-4 tests only its process, its limits and its pipe format.

### 18.4 What stays in the package

- The map between the package's Yjs layout and omnidoc's model (for example ProseMirror nodes to `omnidoc-docx` paragraphs, or a map of cells to sheet cells), and the diff of an import, are package code. Core defines no Yjs layout.

### 18.5 omnidoc items

**Where omnidoc lacks a feature, the change is made in omnidoc, not worked around in Ferrobase.** omnidoc is the owner's library. Each item merges in omnidoc before the 2d-4 task that needs it. After the merge, Ferrobase moves its git pin to that main commit (ruling 40).

| Item | Change in omnidoc | Before the task |
|---|---|---|
| O1 | An `omnidoc-docx` editor that patches an existing package: it keeps untouched parts and unknown XML and writes only changed parts, as `omnidoc-xlsx` `File::edit` does. Today the docx reader drops unknown elements (`crates/docx/src/lib.rs:4-5`) | `convert.write` with a docx `source` |
| O2 | A stable serialized form (serde, JSON) of the `omnidoc-docx` document model and the `omnidoc-xlsx` workbook model, so a model can cross the pipe and reach JS. The models have none today | `convert.read`, `convert.write` |
| O3 | `omnidoc-xlsx` `File::apply_workbook`: the map of a whole `Workbook` model to the calls of the editor, for a new file and for an existing one (omnidoc #205); and the fix of `serde_f64` for `serde_json`'s `arbitrary_precision` (omnidoc #210) | `convert.write` of xlsx |
| O4 | Fuzz targets for each parser that the worker runs on hostile input, and a fuzz run of each with no open crash (omnidoc #211; risk 12) | The ship of 2d-4 |
| O5, … | Any other read or write feature that a 2d-4 task needs | That task |

## 19. Settings, constants and `ready.limits`

Keys follow the configuration registry of 1e-1. Each is a deployment value with a flag `--<kebab>`.

| Key | Default | Meaning |
|---|---|---|
| `rpc.maxInFlight` | 16 | Calls with no answer on one connection |
| (`serverCode.callLimitMs`) | 10 s | The call limit of a function (the route limit; no new key) |
| (`routes.calls`, `routes.waitMs`) | half of the shared places, 5 s | Places and the wait, shared with routes |
| `channels.maxSubscriptions` | 64 | Channel subscriptions of one connection |
| `channels.maxMessageBytes` | 16 384 | Default `maxBytes`; `define` may set up to 65 536 |
| `channels.publishPerSecond` | 10 | Default client publish rate of one subscription; burst 2 ×; `define` may set up to 50 |
| `channels.queueMessages` | 256 | The channel queue of one connection |
| `yjs.maxDocumentsPerConnection` | 32 | Open documents of one connection |
| `yjs.maxOpenDocuments` | 1 000 | Rooms in memory in the server |
| `yjs.maxUpdateBytes` | 262 144 | One client update (record section 7) |
| `yjs.chunkBytes` | 262 144 | The data of one chunk |
| `yjs.chunkWindow` | 8 | Chunks in flight with no ack |
| `yjs.maxTransferBytes` | 67 108 864 | One reassembled transfer |
| `yjs.reassemblyBytes` | 536 870 912 | All reassembly buffers of the server |
| `yjs.transferIdleMs` | 30 000 | A transfer with no progress is dropped |
| `yjs.maxStateBytes` | 134 217 728 | The encoded state of one document |
| `yjs.awarenessBytes` | 16 384 | One awareness update |
| `yjs.awarenessPerSecond` | 20 | Awareness frames of one connection for one document |
| `yjs.ratePerSecond`, `yjs.rateBurst` | 100, 400 | The binary bucket of one connection |
| `yjs.batchWindowMs` | 20 | The latency limit of a batch |
| `yjs.batchMaxBytes` | 1 048 576 | A batch closes at this size |
| `yjs.compactLogBytes` | 1 048 576 | Compaction floor |
| `yjs.compactRatio` | 0.25 | Compaction when the log passes this part of the checkpoint |
| `yjs.compactMaxRows` | 2 000 | Compaction by replay cost |
| `yjs.parkAfterMs` | 1 800 000 | Idle time before park (owner decision 9) |
| `yjs.appendDelayMs` | 30 000 | Default pause before an after-append job |
| `yjs.textDelayMs` | 10 000 | Pause before text extraction |
| `convert.workers` | 2 | Converter processes at once |
| `convert.waitMs` | 30 000 | Longest wait for a converter place |
| `convert.memoryMb` | 1 024 | Address space of one converter process |
| `convert.cpuMs` | 60 000 | CPU time of one converter process |
| `convert.timeoutMs` | 120 000 | Wall time before the service kills a converter process |

Client constants: `CALL_WAIT_MS` (call limit + 5 s), `UPDATE_BATCH_MS` 30, `AWARENESS_MS` 100; `RATE_RETRY_MS` and the back-off of 2a.

`ready.limits` gets: `callLimitMs`, `maxCallsInFlight`, `maxChannels`, `maxChannelBytes`, `maxDocuments`, `maxUpdateBytes`, `chunkBytes`, `chunkWindow`, `maxTransferBytes`, `yjsRatePerSecond`, `yjsRateBurst`.

Durability: commits use `synchronous = NORMAL` (`database.rs:409-416`). An acknowledged Yjs batch survives a process crash. A power loss or an OS crash can roll back the last commits, also acknowledged ones. The client keeps an update until its ack, not until a durable mark, so such a loss can drop an acknowledged edit. Spike S6 measures `FULL`. The docs of 2d-3 state this.

## 20. Spikes (the first task of 2d-3)

Each spike writes its numbers into section 26 of this spec. A spike whose result breaks a ruling stops the plan for the owner.

| # | Spike | Pass when |
|---|---|---|
| S1 | Crash recovery: kill the process during append, compaction, `apply` with `expectSeq`, version write and the `notified_seq` update, 1,000 times each at random points | Each acknowledged update is in the reloaded document; no half compaction (the checkpoint and the prune are one transaction); the room loads; a trigger that did not finish runs again |
| S2 | Backup restore: copy online (`copy.rs`) during heavy appends; restore; reconnect clients with newer local state | The restored database loads; clients merge their diffs with no loss of their own edits |
| S3 | Concurrent writes during the work of a package import and export: client appends while server code reads `yjs.state` of a 17 MB document and appends a 5 MB update with `expectSeq` | No client append waits more than the batch window plus 50 ms beyond its baseline; `expectSeq` refuses a stale apply atomically |
| S4 | Writer latency under mixed load with normal WAL checkpointing: 100 open documents typing, row writes at 200 a second, FTS writes, one compaction of a 17 MB state | p99 append latency ≤ 100 ms; WAL size stays under the ceiling of `database.rs` (256 MiB) |
| S5 | Import of real tinycld checkpoints: `realtime_doc_checkpoints` rows of Text, Calc and Boards (base64 state, `Epoch`, `Fingerprint`) | Each loads in `yrs` 0.28.2; the fingerprint matches the file or the mismatch is reported; pending updates stay pending and apply when their dependencies come |
| S6 | `synchronous=FULL` cost on the append path, on the Linux machine and on the Mac | A number for the owner; no change unless the owner decides |
| S7 | Vendoring `yrs` 0.28.2 into `vendor/yrs` with its workspace (as `vendor/oxc_react_compiler`); GC on; `encode_state_as_update_v1` with a state vector; `merge_updates_v1`; awareness; the generic restore of section 15.2 | The four record 9.1 tests pass again in Rust (reconnect after GC, full-state encoding keeps pending updates, duplicate delivery); a restore converges on two peers |

No spike for omnidoc fidelity: 2d trusts omnidoc's round-trip tests (ruling 43).

## 21. Client API sketch (`@ferrobase/client`)

```ts
import { connect } from '@ferrobase/client'
import type { Rpc } from '../ferrobase-rpc.ts'
import * as Y from 'yjs'
import { Awareness } from 'y-protocols/awareness'

const connection = connect<Rpc>({ url, token, queue })

// RPC
const { merged } = await connection.call('crm.mergeContacts', { keep, drop })

// Channels
const cursors = connection.channel('boards.cursors', boardId, {
    onMessage: ({ data, from, at }) => showCursor(from, data),
    onGap: (dropped) => {},
    onReady: () => {},
    onPublishError: (error) => {},   // a server refusal of a publish: rate_limited, message_too_large, not_allowed, insufficient_scope
    onClose: (error) => {},
})
cursors.publish({ x, y })   // resolves when the frame goes out; rejects at once only on a fault of the client (plan 2d-2, ruling AC)
cursors.close()

// Yjs
const doc = new Y.Doc()
const awareness = new Awareness(doc)
const provider = connection.yjs.open(row.body, doc, { awareness })
provider.status            // 'loading' | 'synced' | 'offline' | 'readOnly' | 'closed'
provider.on('status', (s) => {})
provider.on('closed', ({ code }) => {})
await provider.synced      // the first state_reply is applied
provider.close()
const lost = await connection.yjs.recoverable()
```

- `connection.yjs.open` loads the local store first, so the document shows offline.
- The provider owns the subscription to `doc.on('update')`, the batching, the ack list, the chunks and the awareness pacing. A React hook `useYjsDocument(row.body)` wraps it.
- A web app and a native app use the same provider. Storage differs as in 2c.
- The client has no file API for documents: a package gives its own routes and functions (section 16).

## 22. What is built

### 22.1 2d-1 RPC

- `ferrobase-sync`: protocol 8; the frames `call` and `callResult`; `ErrorBody.seq`; `ready.limits` keys; the in-flight bound; the answer after the commit frames up to its `seq`.
- `ferrobase-js`: `rpc.define`, the function table of a generation, the `Rpc` call kind on the route places, the commit sequences of a call; `RpcFunction` handle.
- `ferrobase`: the call service between hub and pool; `rpc.maxInFlight`.
- `ferrobase types`: `ferrobase-rpc.ts` for each package.
- Client: `call`, `RpcMap`, `offline` and `unknown_outcome` rules, send queue pacing.
- Tests: protocol tests (each code of section 24); an e2e test that a write of a call shows in a live query before `call()` resolves; tests of the call limit and of a swap during a call.

Built (plan `docs/plans/2026-12-17-sync-2d-1-rpc.md`). The plan rulings 2-18 and the rulings of the build, in short:

- The hub and the pool meet through the trait `ferrobase_sync::calls::Calls` (ruling 2). The hub finds the function and its scope before it counts the call (ruling 3).
- The recheck of a caller is the route recheck over the hello token, which the session keeps (ruling 4). A fault of the recheck is `server_busy` with the socket open. A refusal is `session_ended` and the close 4003. The answer of `session_ended` is not held for its commit frame.
- `seq` is the largest commit sequence of the call, also of raw SQL (ruling 5; `sql_unless_gone_with_seq` in `ferrobase-data`). A held answer waits for `on_commit` to pass its `seq` (ruling 6).
- `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` are 8 (ruling 7). `ready.limits` has only `callLimitMs` and `maxCallsInFlight` (ruling 8).
- The typed stub is `packages/<p>/ferrobase-rpc.ts`, at the package root, not in a client directory (ruling 9). It also holds the functions of required Rust peers as a literal type (ruling 18). The client exports `RpcMap` over a module namespace, and `callWaitMs(limits)` with `CALL_WAIT_MS_MARGIN` for `CALL_WAIT_MS`.
- Rust packages define functions with the same rules (rulings 10, 15, 16, 17): `RustPackage::functions`, `RustFunction::typed`, `RustCall::{db, admin}`, a tokio task under the call limit. `db()` writes run the guards and the hooks of server code. `admin()` has no scope rule, as `ctx.admin.db`.
- A share connection is not refused here: 2d-3 adds that (ruling 11). A call before `hello` is `not_ready`. An answer is measured as the whole `callResult` text (ruling 12). A call takes a token of the message bucket, and its id space is its own (ruling 13). A result goes from JS as JSON text, and a value that JSON cannot write is `server_error` (ruling 14).
- A `read` function needs no `read` scope. A `write` function needs the `write` scope (`not_allowed`). An error of a function is limited to the whitelist of a route; any other is `server_error`. A call refused before dispatch (a frame that is not valid, `rate_limited`, `not_ready`) is an `error` frame with the call id.

### 22.2 2d-2 Channels

- `ferrobase-sync`: the channel table of the hub (app object); the frames; the queue and `chgap`; rule recompute for `row` rules.
- `ferrobase-js`: `channels.define`, `channels.publish` (after commit in a transaction).
- Client: `channel(...)`, resubscribe at reconnect.
- Tests: rules of the three kinds, no echo, size and rate, gap, `chclosed` after a rule change and after a delete, 64 bound.

Built (plan `docs/plans/2026-12-17-sync-2d-2-channels.md`). The plan rulings 3-20 and the rulings of the build, in short:

- `ready.limits` has only the channel keys `maxChannels` and `maxChannelBytes` (ruling 3). `maxChannelBytes` is `channels.maxMessageBytes`, the bound of a channel with no `maxBytes`.
- The hub and the pool meet through two traits (ruling 4): `ferrobase_sync::channels::ChannelService` (the binary's `LiveChannels`, over the live pool and the table of Rust channels) and `ferrobase_js::channels::AppChannels` (the binary's `HubChannels`, over a `Weak<Hub>`). `channels.publish` is a primitive request of the call (`Request::Publish`, ruling 5). A publish inside `db.transaction` is held in the call's scope and handed on after `TxReply::Committed`; a rollback drops it (ruling 6). It waits only when the callback awaits it.
- `maxBytes` bounds server publishes too (ruling 7). One queue of `channels.queueMessages` for each connection; a full queue drops its oldest message and counts it for that subscription's `chgap` (ruling 8). The queue has its own arm of `serve`, after the commits arm, and a message waits behind the commits already queued for the connection (rulings 9, O).
- A row rule's key is a row id; the check is `Database::check` with `Read` or `Update` (ruling 10). The recheck runs for a commit that touches the rule's collection, a collection that its read rule reads, or (for `update`) a collection that the update rule reads (ruling O). A missing row is `chclosed` `not_found`, a failed check `not_allowed`, a fault of the check `chclosed` with `server_busy` or `storage` (ruling P). A row collection that does not exist, a bad option and an unknown option key are the load error `registration` (ruling 11, fact B4).
- A function rule runs as a top-level call of the class `Route` on the route places, with `ctx = { user, key, db }` and no admin view (rulings 12, S, T). A throw, a non-boolean, a timeout or a caller that is gone (ruling Y) refuses with a log line. A `publish` function rule runs at the first `chpub`; the later ones wait in order behind it, at most two times the rate, then `rate_limited` (rulings 13, N).
- A share connection is 2d-3's (ruling 14): 2d-2 refuses `chsub` and `chpub` before `hello` with `not_ready`. `chpub` takes a token of the message bucket; `chunsub` is free (ruling 15). The table holds `Weak` links; a publish removes a dead link (ruling 16).
- API-token scopes apply: `chsub` needs `read`, `chpub` needs `write`, else `insufficient_scope` (ruling K). Pending rule runs count toward `channels.maxSubscriptions` (ruling J). The hub has a clock that `TestClock` drives, for `at` and the publish buckets (ruling I).
- `channels.publish` works in an after hook, a job, a route, a function and a rule (ruling U: "in a hook" of 9.1 is the after hook). A guard, a `before` or `beforeCommit` hook, a data step (ruling U) and a seed (ruling W) refuse it with `unavailable_here`.
- Rust packages define and publish channels with the same rules (rulings 17-20): `RustPackage::channels`, `RustChannel`, `RustChannelRule::{SignedIn, Row, Function}`, `PackageContext::channels()` with `PackageChannels::publish(channel, key, data)`. A Rust publish goes out at once; a package publishes after `PackageDb::write` returns (ruling 18, fact B6). A Rust function rule is a tokio task under the call limit (ruling 19) and gets only `user`, `key`, `db` (a `CallerDb`) and `setting` (ruling Z). The start checks are those of JS (ruling 20); a publish to another package's name is `channel_name_package` (ruling AA).
- Client: `connection.channel(name, key, handlers)` with `onMessage`, `onGap`, `onReady`, `onPublishError` and `onClose`, and a new `chsub` with a new id at each `ready`. `publish` resolves when the frame goes out: the server answers no `chpub` that passes, so a server refusal goes to `onPublishError` and does not end the handle. `publish` rejects at once only on a fault of the client: `not_subscribed`, `offline`, `message_too_large` (over 65,536 bytes, the bound of every channel), `frame_too_large`, `invalid_message` (ruling AC).

### 22.3 2d-3 Yjs

- Spikes S1 to S7.
- `vendor/yrs` 0.28.2 with `VENDORED.md`.
- `ferrobase-data`: the `yjs` field type and its options; `derived` text fields (no wire, server write only); the four tables; delete cascade; the append transaction without a commit sequence.
- `ferrobase-sync`: binary frames, chunks, the binary bucket, rooms, awareness, the Yjs writer task, compaction, park, access recompute, share connections, root text extractors.
- `ferrobase-js`: the `yjs` module (state, apply with `expectSeq`, versions, restore, `onAppend`, `shareToken`); the trigger jobs and `notified_seq`.
- Client: the provider, the local Yjs store in IndexedDB and SQLite, recoverable work, `useYjsDocument`.
- Tests: the write path (ack after commit, rollback rebuild), protected keys, read-only drop, chunk limits and order, awareness leave on a socket cut, compaction during constant typing, `expectSeq` and `stale_revision`, `apply` inside a transaction, restore as forward edits, the trigger (debounce, one job at a time, again after a restart), offline creation, reconnect after server restart with offline edits (the record 9.1 test end to end), backup and restore (S2 as a test).
- A reference package in `example/` that exports a file and takes an upload with `If-Match` through sections 15, 16 and 18. It proves the API; it is not core.

### 22.4 2d-4 Convert

- omnidoc items O1 and O2 in omnidoc first (section 18.5), and the git pin of ruling 40.
- A new crate `ferrobase-convert`: the `convert-worker` command, its self-applied limits and seccomp filter, the pipe frame format, the place limit, the kill at the wall time; `Convert` on the app object.
- `ferrobase-js`: the `convert` module of `ferrobase:server`.
- `ferrobase`: the hidden command and the settings.
- Tests: each function on small fixtures; a worker that passes its memory limit, its CPU limit and its wall time; a hostile zip bomb; no network from the worker; the place limit and `server_busy`; xlsx patch keeps untouched parts byte for byte; docx patch after O1.

Built (plan `docs/plans/2026-12-17-sync-2d-4-convert.md`). The final omnidoc pin is `rev = "95d2972411061d3ce15209ec3fba8be15a0b155b"` (omnidoc `main`, #216) for `omnidoc`, `omnidoc-docx`, `omnidoc-xlsx` and `omnidoc-zip`. It holds O1 (#207), O2 (#204), O3 (#205, and #210 for `serde_f64`), O4 (#211) and `ErrorKind::TooLarge` (#212). The plan rulings 2-21 and the rulings of the build, in short:

- The omnidoc crates are git workspace dependencies at one full `rev`; only `ferrobase-convert` and the tests of `ferrobase` name them (rulings 2, 4). No `deny.toml` exists; a later one must allow the git source (ruling 3).
- The network filter is `seccompiler` on Linux only (ruling 5). It refuses with `EPERM` the socket calls, the three io_uring calls (a build ruling: an io_uring can open a socket around the filter) and each call of the x32 ABI.
- macOS has no enforced memory limit (it refuses each finite `RLIMIT_AS`), no network filter and no read limit; the deployment target is Linux (ruling 6).
- The worker is the first step of `main`, a hidden subcommand, before the tokio runtime (ruling 7). Its steps: the close of each descriptor above 2 (one unsafe item: `close_range`, or a loop of `close` over the listed descriptors; the owner approved it on 2026-12-19 and confirmed on 2026-12-20 that the approval covers the listing loop), the resource limits, the Landlock read limit (Linux; owner decision 2026-12-19), the network filter, the degradation collector, then the first read.
- The pipe has frames with an 8-byte length: a header of at most 64 KiB, data of at most 256 MiB in each direction (ruling 8). `RLIMIT_FSIZE` is 256 MiB and `RLIMIT_CORE` is 0 (ruling 9). `convert.cpuMs` is rounded up to whole seconds (ruling 10).
- The degradations are the WARN and ERROR events of omnidoc in the worker, at most 20 (a build ruling: the plan had 1,000, which could pass the header frame), each text cut to 256 characters, with a count entry for the rest (ruling 11).
- The map of failures (ruling 12): `unsupported_format`, `server_busy`, and `convert_failed` for each other failure, with a fixed message and a bounded log line. omnidoc's `ErrorKind::TooLarge` is `ConvertError::TooLarge`, still `convert_failed`, with the message "the file passes a size limit of the converter".
- The worker gets an empty environment with only `TMPDIR`, a private folder (mode 0700, deleted after the run) and no stderr (ruling 13). Landlock limits it to that folder and to the font folders of the system fontconfig; `convert.requireLandlock` (true) makes a kernel with no Landlock fail closed.
- `convert` is refused while the module loads, in a guard, a `before` or `beforeCommit` hook, a migration step and a transaction (ruling 14). Each call takes one of the 8 in-flight places of a JS call.
- `write` of xlsx goes through `File::apply_workbook` of O3 (ruling 15); `write` of docx through the editor of O1 (ruling 16). The model formats are `docx` and `xlsx` (ruling 17). The docx read keeps unknown XML (`keep_unknown`).
- A model is checked JSON text end to end, nested at most 512 levels (`MAX_MODEL_DEPTH`, above the 457 levels of omnidoc's 64 nested tables), checked by a scan before each parse. In JS a model is at most 8 MiB.
- The test operations of the worker exist only with `test-support` (ruling 18). Rust packages get the service through `PackageContext::with_convert` and `convert()` (ruling 19). The mail package's use is not in 2d-4 (ruling 20).
- The worker opens each input with a sheet cell budget (owner order): 128 cells for each MiB of `convert.memoryMb`, at most omnidoc's cap of 8,388,608; 131,072 cells at the default 1,024 MiB. It is the total over all sheets. It also bounds the dense grid of an xlsx model of `read`. omnidoc's default let an 11 KB hostile `.xls` take 1.5 GiB; a sheet that fills the default budget takes about 645 MiB. A size error of omnidoc's docx, xlsx or zip crates is `TooLarge` too.
- 2d-4 ships only after O4: O4 is merged with no open crash, and the pin holds it (ruling 21). Risk 12 is closed by O4.

## 23. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`. **[hard]** marks a ruling that is hard to reverse. "Withdrawn" marks a ruling that the owner ruling of decision 10 removed; its number stays so that references do not move.

1. Ruling: a function's context is the route context (`user`, `db`, `admin.db`) plus `call.id`; the other primitives are module imports as in a route — one model for server code; `web/route.js:74-85` already exists — none known.
2. Ruling: functions share the route places and wait (`routes.calls`, `routes.waitMs`) and the route call limit — one bound for all user-started calls on the shared threads — RPC traffic can starve HTTP routes; a later setting can split them.
3. Ruling: a call is at most once, with no key and no stored answer; a cut socket gives `unknown_outcome` — owner decision 2 (not queued); a stored answer needs a table — a function that must be safe to retry takes its own key.
4. Ruling: the `callResult` goes out after the `commit` frames up to its `seq`, so the client resolves at once — the queue order of the connection gives the owner's guarantee with no client wait — none known.
5. Ruling: `ErrorBody.seq` in a failed `callResult` when the call committed before it failed **[hard]** — a client must know that some writes stayed — one more optional field.
6. Ruling: typed stubs come from the types of exported handles of `server/rpc.ts`, not from code analysis — TypeScript gives the types for free; the generator stays small — a function defined in another file has untyped calls.
7. Ruling: functions have a `scope` option (`read`/`write`, default `write`) — API tokens have scopes (`route_call.rs:67-74`) — one more option.
8. Ruling: channel rules are `'signedIn'`, a row rule (`{ row, can }`) or a server function; only row rules are rechecked — row rules reuse the subscription recompute; a function result cannot be recomputed cheaply — a function rule keeps a subscription after its right ends, until resubscribe.
9. Ruling: no echo of a client publish to its own subscription; other connections of the user get it — a sender already knows its message — an app that wants the echo publishes through a function.
10. Ruling: channels drop the oldest messages of a full queue and send `chgap` — channels are not stored; a slow client must not slow the server — an app must handle gaps.
11. Ruling: `channels.publish` inside a transaction waits for its commit — a message must not tell about a write that rolled back — a message comes a little later.
12. Ruling (revised by decision 10): a `yjs` field holds the document id (ULID), fixed for the life of the row, with no replacement **[hard]** — the document identity is the point of option A (record 9); with no files in core, nothing needs a replacement — a package that wants a new document makes a new row.
13. Ruling: a client may give the document id at insert — offline creation (2c) needs it — a client can take an id that another client wanted; that is a `conflict` as for any id.
14. Ruling: a `yjs` field has no field rule and no index — access is the row's (owner decision 7) — a package splits a document to vary access.
15. Ruling: `derived` text fields are server-written and not sent in rows **[hard]** — a large text must not go to each list; FTS refuses read rules (`search.rs:173-178`) — a client that wants the text opens the document or uses snippets.
16. Ruling (revised by decision 10): the four tables of record 9.3, with the text state and the trigger state as columns of `_yjs_documents`; no file or export column **[hard]** — owner decisions 4 and 10 — a later need needs a migration.
17. Ruling: `_yjs_updates` holds one row for each committed batch (merged updates), not each client update **[hard]** — fewer rows and less WAL (record 9.3: 10 edits a commit gave 1.6 MB against 9.4 MB) — a client's single update cannot be found again; nothing needs it.
18. Ruling: one Yjs writer task of the app commits the batches of all rooms in one transaction — the single writer of SQLite is the bottleneck; one commit for many documents divides its cost — a refusal in one batch makes the transaction more complex (it is removed before the commit).
19. Ruling: the append transaction takes no database commit sequence and sends no `commit` frame — a batch every 20 ms for each active document would flood each socket — the Yjs tables are outside the change feed, so 2a resume and deltas do not cover them; the state vector does.
20. Ruling: the update rule is checked inside the append transaction for each distinct user of the batch, in addition to the kept result — owner decision 4 ("validate … current access") — one rule query for each user and batch.
21. Ruling: compaction by `log_bytes` with a floor and a ratio, and by `log_rows`; GC on — record 9.3; a ratio keeps a 17 MB state from compacting each 1 MiB — a document with many small deletes grows (record 9.1); `maxStateBytes` stops it.
22. Ruling (revised by decision 10): a core version is a full encoded state, never a `yrs::Snapshot`; files of a version are the package's **[hard]** — record 9.1: snapshot encoding failed with GC on — more storage for each version.
23. Withdrawn (decision 10): file copies for versions in core.
24. Ruling: binary header of 25 bytes (kind, 16-byte ULID, u64 seq) for all kinds **[hard]** — owner decision 5; one parser — 24 bytes of overhead on each small update.
25. Ruling: chunks of 256 KiB with a window of 8 and an ack — fits in `MAX_FRAME_BYTES`; bounds memory on both sides — a 17 MB state needs about 68 chunks and 9 round trips.
26. Ruling: large client updates only as the first update after a `state_reply` — the offline diff is the only legitimate large client update — an app that pastes a huge block must let Yjs split it (it does, by transaction).
27. Ruling: binary frames have their own bucket (100/s, burst 400); awareness over the rate is dropped, not refused — typing and cursors must not use the JSON budget — a fast client loses some cursor moves.
28. Ruling: the server keeps awareness to send synthetic leaves, and a connection may change only its own awareness ids — owner decision 5; no ghost cursors; no spoofing — a little memory for each room.
29. Ruling: read-only updates are dropped with one `read_only` error, and the client keeps them — owner decision 7; tinycld problem P4 — none known.
30. Ruling: share credentials are 3b tokens bound to a package share row; a share connection opens only its document and has no queries, calls or channels **[hard]** — owner decision 9 allows share visitors; Ferrobase has no share links (section 4) — a share page that needs row data uses a public HTTP route.
31. Withdrawn (decision 10): the core stable URL `/api/yjs/…`. A package serves its own route (section 16.3).
32. Withdrawn from core (decision 10): uploads with `If-Match`. They are the package reference design of section 16.4, built on ruling 44.
33. Withdrawn (decision 10): conflict copies and replacement in core. They are the package's (section 16.4).
34. Ruling (revised by decision 10): core `yjs` extracts text only by root walks of `yrs`; it has no converter and no Yjs layout; converters are the `convert` service, and the map between a Yjs layout and omnidoc's model is package code — "Yjs has nothing to do with files"; core cannot read a layout that it does not know — each package writes its own map.
35. Withdrawn (decision 10): export fingerprints in core. They are the package's (section 16.2).
36. Ruling: the derived text is written after 10 s of no edits and at park, with `text_seq` — record 9.4; churn of row changes — search lags by 10 s.
37. Ruling: the client local Yjs store uses the scope and deletion rules of `QueueStorage`, and survives a database id change — owner decision 9; a CRDT merge is safe where a queued write is not — none known.
38. Ruling: no new close code in protocol 8; all new refusals are frames — a refused call, channel or document must not end the other traffic of the socket — none known.
39. Ruling: `yrs` 0.28.2 is vendored in `vendor/yrs` with its own workspace — owner decision 9; the record tested that version; a local fix is possible — upgrades are manual.
40. Ruling: `ferrobase-convert` depends on omnidoc (`omnidoc`, `omnidoc-docx`, `omnidoc-xlsx`) as a git dependency on `github.com/nathanstitt/omnidoc`, pinned to main commit `7ad27e80211d028bd6afd9856107b3643bc2aec1`, moved whenever an omnidoc change is needed, and moved to the v2.0 tag or a crates.io version when one is released (the same pin as the mail spec); no other crate uses it; this brings omnidoc forward from sub-project 6 for `convert` only — the crates are `0.0.0` and have no release, so the commit is the pin; the owner keeps omnidoc, so a vendored copy adds no control — a build needs GitHub or the cargo cache, and `cargo deny` must allow the git source.
41. Ruling: each conversion of the `convert` service runs in a separate `ferrobase convert-worker` process that limits itself (memory, CPU, file size), has no network, and is killed after a wall time — omnidoc parses hostile files, has no fuzz targets in Rust yet, and has no cancellation (`SECURITY.md`; `README.md`); a crash or a hang must not stop the server; the same model as the mail package — a process start for each conversion and a copy of the bytes through a pipe.
42. Ruling: `convert.write` with a `source` patches the source in place: xlsx with `omnidoc-xlsx` `File::edit` now; docx with the editor of omnidoc item O1; a missing omnidoc feature is always a change in omnidoc, never a workaround in Ferrobase (owner direction) — the source keeps what the model does not hold (Calc's drawings and themes, record 9.2); omnidoc is the owner's library — the docx patch waits for O1.
43. Ruling: 2d trusts omnidoc's round-trip tests and adds no fidelity spike (owner direction) — omnidoc tests its own reader and writer (`crates/docx/tests/office_roundtrip.rs`, `crates/xlsx/src/edit/`) — a fidelity defect is found in use and fixed in omnidoc.
44. Ruling: `yjs.apply` and `yjs.restore` take `expectSeq`, checked at the commit; a mismatch throws `stale_revision` with the current sequence — the package's `If-Match` (record 9.2, "check external writes at commit") needs an atomic check in core — none known.
45. Ruling: the after-append trigger is one debounced 3b job for each document at a time, at least once, with `notified_seq` in `_yjs_documents` — packages must react to edits (export, assets, auto versions) without a timer of their own, also after a restart — a handler must be safe to run twice.
46. Ruling: core restore replaces the content of each root type with the version's content as new edits; a package that wants a smaller diff uses `yjs.apply` — core knows no layout, and a generic restore is always correct (record 9.1) — a generic restore shows as one large edit in the undo history of clients.
47. Ruling: the model of `convert.read` and `convert.write` is omnidoc's own model in its serialized form (O2), not a Ferrobase model — one model, kept by the owner in omnidoc — a change of omnidoc's model changes package maps; the git pin moves only on purpose.
48. Ruling: `convert` is its own part, 2d-4, with no dependency on 2d-1 to 2d-3 — decision 10 makes it a separate service — none known.

## 24. Error codes

New codes. "JSON" means an `error` frame with the id, or the error of a `callResult`. "Binary" means a Yjs `error` (`0x08`) or `closed` (`0x09`) frame. "Server" means an error that server code gets from a `yjs` or `convert` call.

| Code | Sent as | Meaning |
|---|---|---|
| `unknown_function` | JSON (`callResult`) | No function has the name |
| `too_many_calls` | JSON (`callResult`) | `rpc.maxInFlight` calls wait for an answer |
| `result_too_large` | JSON (`callResult`, with `seq` if written) | The answer does not fit in a frame |
| `id_in_use` | JSON | The id of a `call` or `chsub` is live |
| `unknown_channel` | JSON (`chsub`) | No channel has the name |
| `invalid_channel_key` | JSON (`chsub`) | The key is missing for a row rule, too long, or has a control character |
| `too_many_channels` | JSON (`chsub`) | `channels.maxSubscriptions` |
| `not_subscribed` | JSON (`chpub`) | The id is not a live channel subscription |
| `message_too_large` | JSON (`chpub`) | `data` is larger than `maxBytes` |
| `channel_changed` | JSON (`chclosed`; the `error` of a `chsub` whose function rule runs) | A swap or the stop of a Rust package took the channel away or changed its definition (9.2 step 6) |
| `unknown_document` | Binary `closed`; Server | No document has the id |
| `too_many_documents` | Binary `closed` | `yjs.maxDocumentsPerConnection` |
| `read_only` | Binary `error` | The connection may read and not edit; updates are dropped |
| `protected_key` | Binary `error` | A client update changes a protected root key |
| `invalid_update` | Binary `error`; Server | The update does not decode |
| `update_too_large` | Binary `error` | Over `yjs.maxUpdateBytes` outside the first diff |
| `transfer_too_large` | Binary `error` | Over `yjs.maxTransferBytes` |
| `transfer_order` | Binary `error` | A chunk out of order, a changed header, a second transfer, or a stalled one |
| `document_too_large` | Binary `error`; Server | The state would pass `yjs.maxStateBytes` |
| `slow_client` | Binary `closed` | The client did not acknowledge chunks in time |
| `stale_revision` | Server (`yjs.apply`, `yjs.restore`), with `seq` | The document sequence is not `expectSeq` |
| `not_retained` | Server (`yjs.state` with `seq`) | No checkpoint, log or version holds that sequence |
| `convert_failed` | Server (`convert`) | The converter process crashed, was killed, or passed a limit |
| `unsupported_format` | Server (`convert`) | omnidoc cannot read or write the format |
| `rpc_name_taken`, `rpc_name_package`, `channel_name_taken`, `channel_name_package`, `yjs_field_rule`, `yjs_trigger_taken` | Load or schema errors | Sections 8.1, 9.1, 10.1, 15.3 |

Codes that keep their meaning: `not_allowed`, `not_found`, `rate_limited`, `server_busy`, `timeout`, `rejected`, `server_error`, `storage`, `invalid_message`, `offline`, `unknown_outcome`, `session_ended`.

Removed by decision 10: `replaced`, `precondition_required`, `import_incompatible`, `no_conflict_handler`, and the HTTP form of `stale_revision`. A package that serves files chooses its own HTTP answers (section 16.4 suggests 428, 412 and 409).

Close codes: no new code (ruling 38). 4001 for a `hello` of protocol 7. 1009 stays for a frame over `MAX_FRAME_BYTES`.

## 25. Open risks

1. **Writer contention.** Appends, compactions, text writes, package writes from triggers and row writes share one writer. S4 measures it. If p99 passes 100 ms, the fallback is a separate SQLite file for the Yjs tables, registered with `BackupParts::register` (record 9.3). That needs the owner, because it splits the transaction of row and document (and the `apply` inside `db.transaction` of section 15.1).
2. **Power loss.** `synchronous=NORMAL` can lose acknowledged edits on a power loss or an OS crash (`database.rs:409-416`). The client drops an update at its ack. S6 gives the cost of `FULL`. A middle path: the client keeps acknowledged updates until a later durable mark (2c section 15, "a sequence number up to which commits are on disk").
3. **Conversion speed.** A conversion runs in a process for each call; its time on the record 9.2 workbook (4.2-4.9 s in Go) is not known for omnidoc. A package route that waits for an export can make a client wait.
4. **GC does not bound size.** Record 9.1 shows growth with many client ids. `maxStateBytes` stops a document; it does not shrink one. A shrink needs a new row, which loses offline work of old clients except as recoverable.
5. **Import fidelity is package work.** Each package writes its map from omnidoc's model to its Yjs layout and its import diff. The record proved only a small ProseMirror schema (record 9.2). The reference package of section 22.3 is the first proof.
6. **Rule recompute cost.** Each open document and each `row` channel adds a rule recompute after relevant commits, as live subscriptions do. Many rooms on one hot table can cost much. The bounds of 32 documents and 64 channels for each connection limit it.
7. **Memory.** 1,000 rooms of large documents plus 512 MiB of reassembly can pass the memory of a small server. The settings must be lowered there; S4 measures room memory.
8. **The append without a commit sequence.** The writer today may give each transaction a sequence. The build must add a transaction kind that takes none, without a gap or a reuse in `_seq` (2a section 7). An `apply` inside `db.transaction` mixes both kinds in one commit; the build must handle that.
9. **Share credential scope.** A share connection is a new kind of identity in the hub. Each new frame kind of later parts must refuse it by default.
10. **Real WebDAV clients** (record 9.4) are not tested by 2d. The `dav` package tests `If-Match` with real clients against the package routes.
11. **omnidoc items O1 and O2.** The docx patch waits for O1; `convert.read` and `convert.write` wait for O2. A delay delays 2d-4 and the package work, not 2d-1 to 2d-3.
12. **omnidoc on hostile input.** omnidoc has no fuzz targets in Rust yet (`SECURITY.md`). The converter process contains a crash or a hang, but a parser defect can still give a wrong document. Fuzz targets for the docx and xlsx readers are an omnidoc item to add before 2d-4 ships. **Closed by O4** (section 18.5; omnidoc #211, in the pin of 22.4): 25 fuzz targets, one for each parser that the worker runs; the acceptance run fixed 20 defects and ended with no open crash. A parser defect can still give a wrong document.
13. **Generic restore.** Core restore deletes and inserts each root's content. On a large document this is a large update and a large undo step for clients. A package that cares uses its own diff (ruling 46).

## 26. Spike results

The spikes ran on 2026-12-21, local time (the "Started" times of the Linux parts are in UTC: 2026-12-22T05:00:45Z to 05:32:59Z) (plan `docs/plans/2026-12-18-sync-2d-3-yjs.md`, Tasks 1-3). Each number below comes from a result file in `spike/crates/yjs-2d3/results/` (branch `sync-2d-3-spikes`). Each block names its file. `parts/` is `results/parts/`, the raw output of each run.

Two engines ran in each spike where the engine matters (owner order of 2026-12-21):
- **yrs** 0.28.2 in `vendor/yrs`, with the three approved local changes of `vendor/yrs/VENDORED.md`, through `crates/ferrobase-yjs`.
- **y-octo** 0.5.0 (with y-octo-core 0.2.0), from crates.io, in the spike workspace only. It is not vendored.

Valid timed numbers (S3, S4, S6) come only from the Linux machine: brokkr, Xeon E5-2680 v4 (24 cores), ext4 on a virtual disk (`QEMU HARDDISK`), commit `11de8418`, each run "valid" (no other build, load average at most half the cores). The Mac runs of S3, S4 and S6 had other builds on the Mac (prep rule R5). Their rows say "not valid", and this section uses no number of them. Thus spec 20 row S6 ("on the Linux machine and on the Mac") has no valid Mac number.

### S1. Crash recovery: pass

File: `s1.md` (Mac; a kill test, not timed). The store reloads in both engines.

| Operation | Runs | Failures |
|---|---|---|
| append | 1200 | 0 |
| compact | 1200 | 0 |
| apply with `expectSeq` | 1197 | 0 |
| version write | 1200 | 0 |
| `notified_seq` update | 1200 | 0 |

- Each operation has 1,000 runs with a self-kill point and 200 runs with a parent kill (plan ruling 4), each by SIGKILL.
- Mutation check: a compaction split into two transactions on purpose. S1 finds it: 120 of 1200 runs fail.
- Limit: a kill is not a power loss. S1 proves nothing about `synchronous=NORMAL`.

### S2. Backup restore and power loss: case 1 pass; cases 2 and 3 FAIL (both engines)

Files: `s2.md`, `parts/s2-mac-all.md` (Mac; not timed).

| Case | yrs | y-octo |
|---|---|---|
| 1. Restore; clients with newer state send their diffs | pass: 0 client edits lost; 11580 batches lost by the restore came back from the clients | pass: 0 lost; 10755 came back |
| 2. Restore; the lost history holds a server edit that the clients hold; then a new server edit with the fixed id | **FAIL**: 4 of 4 clients diverge from the server; 0 client edits missing | **FAIL**: the same |
| 3. Power loss (lost WAL tail: 21 acknowledged batches lost, integrity ok); then a new server edit with the fixed id | **FAIL**: 4 of 4 clients diverge | **FAIL**: the same |
| Control of case 2: a new server client id after the restore | converge | converge |
| Online copy: time / size / steps / restarts | 62.1 ms / 8.96 MiB / 6 / 4 | 58.6 ms / 8.82 MiB / 6 / 4 |

- Cause: the lost server edit and the new server edit have the same client id and the same clock. Yjs takes them as one item. The server never gets the lost edit, and the clients never get the new edit. The divergence stays. No client edit is lost.
- **Breaks plan ruling 9** (one fixed `SERVER_CLIENT_ID = 0x7fff_fffe`). The owner accepted the fixed id for the random-collision case only; S2 shows a second case.
- The fallbacks of section 25 do not repair it. Risk 1 (a separate file) does not touch client ids. Risk 2 (the client keeps acknowledged updates until a durable mark) does not help: the clients already hold the lost edit, and the server refuses it because its new edit took the same clock.
- Repair candidate: a server client id derived from the database id. The database id changes at an unclean start (`mark_open` in `database.rs`), at a restore (`ferrobase-backup` `restore.rs` calls `replace_database_id`), at `ferrobase data new-id`, and at a migration with a data step. The control row shows that a new id after the restore converges.
  - Cost: each change of the database id adds one client id to the state vector of each document that the server edits after it (risk 4).
  - The id must stay below 2^53 (Yjs and yrs). Yjs 13.6.33 makes a client id with `random.uint32`, so an id from 2^32 to 2^53 - 1 cannot collide with a JavaScript client.
  - Tasks that it changes: in this file, Task 1 (`SERVER_CLIENT_ID` becomes an argument of `YDoc`) and Task 7 (restore). In part 2: Task 9 (the room gets the id at open), Task 10 (the check of server blocks), Task 15 (`yjs.apply`, `yjs.restore`), Task 17 (the Rust package API), Task 18 (the provider cannot refuse one fixed id), and Task 20 (the restore test gets a lost server edit and an unclean stop).

### S3. An import under typing: yrs FAIL, y-octo pass

Files: `s3.md`, `parts/s3-linux-yrs.md`, `parts/s3-linux-octo.md` (Linux). Bound: the batch window (`yjs.batchWindowMs` 20 ms) plus 50 ms beyond the baseline, that is 70 ms. Three rounds of baseline and import, 30,000 appends a run. The parts apply the bound in two ways:
- **All-runs rule** (the verdict row): the largest latency of all import runs against the largest of all baseline runs + 70 ms.
- **Own-baseline rule** (spec 20 says "its baseline"): each round's import max against the same round's baseline max + 70 ms. The "stricter bound" line of each part uses the smallest baseline max.

| Row | yrs | y-octo |
|---|---|---|
| All-runs rule | **FAIL**: 77.593 ms > 4.745 ms + 70 ms (2.848 ms over) | pass: 67.284 ms <= 4.675 ms + 70 ms (7.391 ms under) |
| Own-baseline rule, round 1 | **FAIL**: 77.593 ms > 4.146 ms + 70 ms (3.447 ms over) | pass: 67.284 ms <= 4.359 ms + 70 ms (7.075 ms under) |
| Own-baseline rule, round 2 | pass: 64.699 ms <= 4.720 ms + 70 ms | pass: 55.598 ms <= 4.675 ms + 70 ms |
| Own-baseline rule, round 3 | pass: 62.636 ms <= 4.745 ms + 70 ms | pass: 51.391 ms <= 4.297 ms + 70 ms |
| Import max, yrs minus y-octo, rounds 1 / 2 / 3 | 10.309 / 9.101 / 11.245 ms slower | - |
| Stale `expectSeq` refused atomically (not timed) | pass (3 of 3) | pass (3 of 3) |

- The margins ("over", "under") and the differences are computed from the numbers of the parts.
- Round 1 is the slowest round for both engines. yrs fails only in round 1, but it is 9 to 11 ms slower than y-octo in each round. So "one round of three" is not a reason to accept it: the yrs margin is small in every round.
- Where the time goes (round 1, import line of each part):

| Step | yrs | y-octo |
|---|---|---|
| State read (encode of the 17 MB state), under the room lock | 25.7 ms | 23.3 ms |
| Apply of the 5 MB update, under the room lock | 21.6 ms | 19.1 ms |
| Lock held | 47.4 ms | 42.4 ms |
| Commit of the 5 MB update, after the lock | 27.0 ms | 21.8 ms |

- A typing append that comes during the import waits for the lock and then for the import's commit. In rounds 2 and 3 most of the yrs difference is the encode of the state under the lock: the yrs encode is 17.0 and 16.7 ms, and the y-octo encode is 8.7 and 6.9 ms. In round 1 the encode is only 2.4 ms of the 10.3 ms difference (computed) (25.7 against 23.3 ms); the lock held differs by 5.0 ms (47.4 against 42.4 ms) and the commit after the lock by 5.2 ms (27.0 against 21.8 ms). Both engines commit the same 4,919,883 bytes, so the commit difference is not engine work.
- **Breaks the pass rule of spec 20 row S3** for yrs, by both rules (no plan ruling names this bound).
- The fallback of risk 1 (a separate SQLite file for the Yjs tables) does not remove this time. The lock time is engine work, and the 5 MB commit stays on the Yjs writer in a separate file too.
- Context: in S4 the commit of a 17 MB compaction stops all writers for 117.0 to 122.3 ms in each run of both engines (once 298.9 ms). That is longer than the S3 bound, and no spec bound covers it.
- Mitigation candidates (not measured): (a) the import reads the state outside the room lock, then applies with `expectSeq` and tries again on `stale` (the cost: a retry loop under typing); (b) the import commits its 5 MB update in parts (the cost: the import is no longer one atomic append).
- Options for the owner: accept the yrs result, measure a mitigation, or choose y-octo (see "Engine choice").

### S4. Writer latency under mixed load: pass (both engines)

Files: `s4.md`, `parts/s4-linux-*-runs-{1,2,3}.md` (Linux). Load: 100 rooms typing (one batch every 20 ms in each room), row writes every 5 ms, search writes every 20 ms, one compaction of a 17 MB room. 10 s warm-up, 120 s measured, three runs.

| Row | yrs | y-octo |
|---|---|---|
| p99 / max append latency, run 1 | 8.533 / 330.688 ms | 7.505 / 148.971 ms |
| run 2 | 8.247 / 155.072 ms | 7.917 / 152.146 ms |
| run 3 | 8.417 / 649.394 ms | 7.912 / 149.262 ms |
| Writer commit p99, runs 1 / 2 / 3 | 0.745 / 0.714 / 0.710 ms | 0.753 / 0.715 / 0.727 ms |
| WAL largest, runs 1 / 2 / 3 | 17.81 / 18.64 / 17.81 MiB | 19.69 / 19.39 / 18.07 MiB |
| Compaction commit of the 17 MB room, runs 1 / 2 / 3 | 298.9 / 119.2 / 117.0 ms | 119.9 / 122.3 / 119.8 ms |
| Verdict: worst p99 <= 100 ms and WAL < 256 MiB | pass | pass |

- The spec bounds hold with a wide margin. The fallback of risk 1 is not needed.
- The max is not a bound of spec 20, but it differs by engine: yrs 330.688 / 155.072 / 649.394 ms, y-octo 148.971 / 152.146 / 149.262 ms. What the parts show:
  - In each y-octo run and in yrs run 2 the max is about 150 ms (148.971 to 155.072 ms), near the 17 MB compaction, whose commit is 117.0 to 122.3 ms. yrs runs 1 and 3 have a larger max (330.688 and 649.394 ms), shown below.
  - yrs run 1: the compaction commit took 298.9 ms. The append max is 330.688 ms; the row-write max is 297.064 ms and the search-write max is 287.665 ms. The longest append transaction is only 16.2 ms. So the long compaction commit stopped all writers.
  - yrs run 3: one append transaction took 647.2 ms. The row-write max is 646.678 ms and the search-write max is 627.611 ms, so all writers stopped together (the writer, the process or the virtual machine). The compaction commit of that run is 117.0 ms.
  - In the other runs the longest append transaction is 12.7 to 23.7 ms.
  - An append transaction stores bytes and does no engine work. The compaction encode is engine work on the Yjs writer task, before its commit: yrs 26.3 to 29.7 ms, y-octo 24.4 to 25.0 ms. It is not the long part.
  - The runs ran in engine blocks: yrs from 05:14Z to 05:21Z, then y-octo from 05:21Z to 05:28Z (the "Started" lines). So a stall of the host at one time cannot be told apart from the engine. These facts point away from engine work, but they do not prove it. Runs that alternate the engines on brokkr can settle it.
- Resident memory with the 100 rooms and the 17 MB room: 67.44 to 69.97 MiB; after the load: 111.30 to 164.02 MiB (the parts). The 100 rooms hold empty documents, so this does not measure risk 7 for many large documents.
- Not tested: the WAL never came near the 256 MiB ceiling, so S4 does not show that a Yjs-only commit does not start the stop round (`s4.md`).

### S5. Real tinycld checkpoints: yrs pass for the rows seen; y-octo FAIL

File: `s5.md` (a copy of the local tinycld development database; no production row, owner question 1).

| Kind | Rows | yrs loads | y-octo loads | Pending after load | Fingerprint |
|---|---|---|---|---|---|
| Text | 3 | 3 | 2 | 0 | 3 match |
| Boards | 2 | 2 | 2 | 0 | not compared (2) |
| Calc | 0 | - | - | - | - |

- y-octo refuses Text row 3 (`invalid_update/varint_too_large`). The tinycld Go server writes a millisecond time as an `Any` varInt of about 41 bits. y-octo reads that varInt as i32. Yjs (53 bits) and yrs (i64) read it.
- The base is small. Boards row 1 is an empty state of 2 bytes. Text rows 4 and 5 have the same size (72,692 bytes) and are probably one document at two epochs. So the rows hold about 3 distinct documents with content.
- Where both engines load, the content is equal, or equal but for a known cause: yrs `Text::diff` splits adjacent runs with the same formats; the text and the formats are the same.
- Cases that the local rows did not hold: a Calc row, a pending update after a load, a fingerprint mismatch, a Boards fingerprint, a state over `MAX_STATE_BYTES`, a content difference with no known cause (full list in `s5.md`). These need production rows (owner question 1).

### S6. The cost of `synchronous=FULL`: a number for the owner

Files: `s6.md`, `parts/s6-linux-yrs.md`, `parts/s6-linux-octo.md` (Linux). The S4 append load with no rows, NORMAL then FULL, two rounds. The values are the means of the rounds.

| | yrs NORMAL | yrs FULL | y-octo NORMAL | y-octo FULL |
|---|---|---|---|---|
| Writer commit p50 | 0.135 ms | 0.343 ms | 0.131 ms | 0.337 ms |
| Writer commit p99 | 0.293 ms | 1.209 ms | 0.259 ms | 1.151 ms |
| Append latency from the arrival, p50 | 0.184 ms | 0.604 ms | 0.174 ms | 0.590 ms |
| Append latency from the arrival, p99 | 6.906 ms | 5.344 ms | 6.714 ms | 5.090 ms |

- FULL/NORMAL of the commit time: yrs p50 x2.53, p99 x4.13; y-octo p50 x2.56, p99 x4.44.
- FULL/NORMAL of the append latency: yrs p50 x3.28, p99 x0.77; y-octo p50 x3.38, p99 x0.76. At p99 the latency is lower with FULL. A probable cause in the parts: with FULL each transaction holds more batches (yrs 167,850 and 174,947 transactions for 350,000 batches in each round, against 306,390 and 310,562 with NORMAL; y-octo 177,263 and 174,438 against 308,716 and 310,973).
- FULL round 2 had long append transactions on each engine: yrs 1 over 50 ms (longest 78.4 ms), y-octo 2 over 50 ms (longest 72.0 ms) (commit max ratio: yrs x4.52, y-octo x4.06).
- The disk is virtual. The cost of a flush on a real disk can be different.
- No valid Mac number (R5).
- The engine does not change the result. No change without the owner (spec 20, risk 2).

### S7. The engines: the record tests pass in yrs; open defects in both

File: `s7-engines.md` (Mac, release build; not timed). The record tests of Task 1 are in `crates/ferrobase-yjs/tests/record_tests.rs`; `s7-engines.md` runs the same cases (K1-K11) in both engines and across them.

| Check | yrs | y-octo |
|---|---|---|
| K1 reconnect after GC, K2 a full state keeps pending updates, K3 duplicate delivery, K4-K6 | pass | pass |
| K9 a restore converges on two peers | pass | pass |
| K9 order equals JavaScript Yjs (`XABC`) | FAIL: a yrs-made restore gives `ABCX` (both converge) | pass |
| K7 a number in a format and an embed (JS bytes) | pass (local change 1) | **FAIL**: under `arbitrary_precision` the float becomes a map |
| K8 depth: 32 and 128 load; 129 and 100,000 are `invalid_update`; no signal | pass (local change 2) | pass |
| K11 a small update with a huge count: `invalid_update` and a peak below 64 MiB | **FAIL** in 3 of 7 cases: peak 133616 KiB (17 bytes), 526976 KiB (41 bytes), 133552 KiB (4 bytes) | pass (peak at most 2624 KiB) |
| K10 awareness leave; UTF-16 offsets; cross-engine convergence | pass | pass |

- Spec 20 row S7: pass for yrs (the record 9.1 tests and the restore on two peers). The K7, K8, K11 and V2 rows are the engine checks below.

### Engine checks (tinycld clients and formats)

File: `s7-engines.md`, sections "tinycld client updates", "JavaScript yjs reads each engine's encoded state" and "API fit". tinycld sends and stores Update V1 only.

| Check | yrs | y-octo |
|---|---|---|
| Text, Calc, Boards client updates (one by one, full state, merge, reload) | pass | Calc, Boards pass; **Text FAIL** (`fontSize` 12.5 becomes a map) |
| JavaScript reads the engine's encoded state | 3 of 3 | 2 of 3 (Text differs) |
| An `Any` integer of 2^40 (41-bit varInt) | pass | **FAIL** (`invalid_update`) |
| V2 bytes are refused, not misread | **FAIL**: accepted as V1 with no error, kept as pending | pass |

### Engine choice (the owner decides)

| Evidence | yrs 0.28.2 + local changes | y-octo 0.5.0 | File |
|---|---|---|---|
| tinycld V1 client updates | pass (Text, Calc, Boards) | Text FAIL (float in a mark) | `s7-engines.md` |
| 41-bit varInt (the Go server's millisecond time) | pass; S5 loads 5 of 5 | FAIL; S5 refuses 1 of 5 real rows | `s7-engines.md`, `s5.md` |
| K11 counts | FAIL: 133616 / 526976 / 133552 KiB from 17 / 41 / 4 bytes | pass: at most 2624 KiB (`ReadLimits`, capped preallocation) | `s7-engines.md` |
| Depth (K8) | pass with local change 2 | pass (default limit 128) | `s7-engines.md` |
| `arbitrary_precision` floats (K7) | pass with local change 1 | FAIL: writes the corrupt value back; JavaScript reads it | `s7-engines.md` |
| V2 bytes | FAIL (fail-open: kept as pending) | pass (refused) | `s7-engines.md` |
| K9 restore order | converges; a yrs-made restore gives `ABCX`, JavaScript Yjs gives `XABC` (cause not tested) | converges; `XABC`, as JavaScript Yjs | `s7-engines.md` |
| S3 import under typing | FAIL by both rules: 2.848 ms over (all runs), 3.447 ms over (round 1, own baseline); 9 to 11 ms slower than y-octo in each round | pass: 7.391 ms under (all runs) | `s3.md`, parts |
| S4 worst p99 | pass: 8.533 ms | pass: 7.917 ms | `s4.md` |
| S4 max per run | 330.688 / 155.072 / 649.394 ms: a 298.9 ms compaction commit in run 1; a stall of all writers in run 3; runs in engine blocks, so the cause is not settled | 148.971 / 152.146 / 149.262 ms | `s4.md`, parts |
| S6 FULL/NORMAL commit p99 | x4.13 | x4.44 | `s6.md` |
| API fit | `ferrobase-yjs` exists; add read and observer functions | all functions in the public API; a new wrapper crate; an integration error keeps a partial apply; `subscribe` not run | `s7-engines.md` |
| `unsafe` (the engine's own `src` only; the dependencies of both engines have `unsafe`, not counted) | 72 lines | 0 (`forbid`) | `s7-engines.md` |
| Licence | MIT (manifest; the package has no licence file) | MIT (LICENSE file) | `vendor/yrs/VENDORED.md`, Task 1b report |
| Vendored | yes, hash test, 3 approved changes | no (spike workspace only) | `vendor/yrs/VENDORED.md` |

Changes that each engine still needs:
- **yrs:**
  - Local change 4: a cap on decoded counts by the remaining bytes (K11). The owner approved it on 2026-12-21 and held it until this choice. It is not written yet, and no test shows that it turns the three K11 rows green.
  - A V2 guard in our code (`ferrobase-yjs`), not in `vendor/yrs`.
  - A decision on the K9 order: the restore expectations of spec 15.2 must not depend on the order, or the restore must give the order of Yjs.
- **y-octo:**
  - Vendoring (copy, hash table, test).
  - Two new vendored changes, each an owner item: (a) read an `Any` varInt as i64 (`doc/codec/any.rs:179`, y-octo-core `varint.rs:73`); (b) read the private number map of `arbitrary_precision` as a number (`doc/codec/any.rs:640`), or build the server's `serde_json` without the feature (it is on for the whole workspace). Change (b) is the same kind of fix as yrs local change 1: unmodified yrs had the same K7 defect.
  - A new wrapper crate in place of the yrs code of `ferrobase-yjs` (ruling 8). Its `apply` must be atomic: y-octo keeps the structs that it applied before an integration error.

**No recommendation.** The evidence does not favour one engine clearly. The trade-off:
- For yrs:
  - Today it reads each local tinycld checkpoint and each client fixture correctly (the canonical read), and JavaScript reads what it writes. The base is small (about 3 distinct documents, see S5).
  - It is vendored, with a hash test and three tested local changes, and `ferrobase-yjs` already wraps it. Less new work.
- For y-octo:
  - Its decode bounds are general (`ReadLimits`, capped preallocation): K11 passes. yrs needs change 4 for the cases that K11 found, and it has no general limit for cases not found yet.
  - It refuses V2 bytes, gives the Yjs order in K9, has no `unsafe` in its own code, and is 9 to 11 ms faster in each S3 round (it passes S3; yrs fails).
  - Its S4 max is about 150 ms in each run; the yrs runs have two larger values whose cause is not settled. The facts of the S4 block (a long compaction commit, a stall of all writers, runs in engine blocks) point away from engine work, but they do not prove it.
- Against y-octo: it does not read real tinycld data today. It refuses a Text checkpoint (41-bit varInt) and corrupts a float mark. Changes (a) and (b) are narrow, but they are not written or tested, and the crate is not vendored.
- Evidence that can settle the choice: change 4 written and tested against K11; y-octo with changes (a) and (b), run again on the fixtures and S5; S4 again on brokkr with the engines in turn.
- Cost of a wrong choice: a later change of engine replaces the engine code of `ferrobase-yjs` (ruling 8 keeps it in that one crate; the spike's `Engine` trait shows the shape).

### Items for the owner (Task 4 gate)

1. **The engine.** No recommendation (see "Engine choice"). With yrs: write and test local change 4 (approved), add the V2 guard, and rule on the K9 order. With y-octo: approve vendored changes (a) and (b), or the `serde_json` change, and an atomic `apply` in the wrapper. The owner can also ask for the evidence that settles the choice first.
2. **The server client id after a restore or a power loss** (S2 cases 2 and 3; plan ruling 9 fails). Repair candidate: an id derived from the database id. It changes Tasks 1, 7, 9, 10, 15, 17, 18 and 20.
3. **Server blocks that the server lost.** After a restore, a client can validly send back blocks of a server id that the server lost. Security checklist row 7 ("new blocks of that id from a client are refused") must then refuse only the current server id. Task 10 must accept the blocks of an old server id.
4. **The 53-bit mask.** A release build of yrs masks a client id of 2^53 or more to its low 53 bits, so a client can name the server id in more than one way. The Task 10 check must compare the decoded id (`ClientID::get()`). A derived server id must stay below 2^53.
5. **S3 with yrs:** it fails by both rules (2.848 ms over all runs; 3.447 ms over its own baseline in round 1) and is 9 to 11 ms slower than y-octo in each round. Accept it, measure a mitigation (a state read outside the room lock, or an import commit in parts), or choose y-octo. Context: a 17 MB compaction commit stops all writers for 117.0 to 122.3 ms in each S4 run.
6. **The S4 max of yrs** (330.688 and 649.394 ms, against at most 152.146 ms for y-octo): not a spec bound, and its cause is not settled (see S4). S4 again on brokkr, with the engines in turn, can settle it. It needs the caller's go for brokkr.
7. **`synchronous`** (S6): keep NORMAL (the power-loss caveat of risk 2), or set FULL (commit p99 x4.13 with yrs, x4.44 with y-octo), or the middle path of risk 2. The numbers come from one host with a virtual disk; no valid Mac number exists.
8. **The fallback of risk 1:** not needed. S4 passes on both engines.
9. **S5 production rows** (owner question 1): the local rows held no Calc row, no pending update and no fingerprint mismatch. May the spike read production rows for these cases?
