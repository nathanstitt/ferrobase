# Sync, part 2d: RPC, channels and Yjs documents: design

Date: 2026-12-17
Status: Draft for the owner. The owner decisions of 2026-12-17 (section 3) are binding. Each other decision is a ruling in section 22, with its reason and its cost if it is wrong. The owner can veto a ruling.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Transport", "RPC and channels", "Yjs") and the row of 2d in section 12. Builds on part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`: the envelope, the limits, the close codes), part 2c (`docs/specs/2026-12-07-sync-2c-offline-design.md`: the offline queue, `QueueStorage`), part 1d (`docs/specs/2026-12-07-data-core-1d-fts-design.md`: FTS), part 1e (`docs/specs/2026-12-12-services-1e-design.md`: files, file references, backups), part 3b (`docs/specs/2026-12-06-js-runtime-3-design.md`: routes, jobs, limits) and sub-project 4 (`docs/specs/2026-12-14-packages-4-design.md`: the names `<package>.<name>`, ruling 17).
Decision record: `docs/specs/2026-12-17-sync-2d-yjs-storage-decision.md` (called "the record" below). The Yjs part follows its option A with the two changes of its section 9.

The mark **[hard]** shows a decision that is hard to reverse: a stored format, a wire format, or a public name.

## 1. Goal

One WebSocket for each client carries all live traffic: queries, writes, RPC calls, channel messages and collaborative documents.

- A client calls a server function of a package by name over the socket. When the call wrote data, the answer arrives after the client's live queries show the write.
- A package declares named channels. Users who may subscribe get the messages that server code or other allowed clients publish. Nothing is stored.
- A collection can have a field that holds a Yjs document. Many users edit it at the same time. Each acknowledged edit is durable in the main database. A client that was offline merges its edits when it comes back. A native file (docx, xlsx) is an export of the document, at a stable URL.

## 2. Not in part 2d

| Item | Where it goes |
|---|---|
| Shards: rooms, channels and calls across processes | Sub-project 9. In 2d all state belongs to the app object (section 21) |
| The tinycld migration tool (checkpoints and files into Ferrobase documents) | The tinycld port. 2d only proves with spike S5 that real tinycld checkpoints load (section 19) |
| Converters for Yjs layouts that core does not define | The packages that own them. 2d gives the hooks (section 15). Core gives built-in omnidoc converters for two documented layouts only (section 15.2) |
| omnidoc for thumbnails, previews and PDF | Sub-project 6 (`2026-11-30-ferrobase-design.md:303`, `:589`). 2d-3 brings omnidoc forward for the converters of section 15.2 only (ruling 40) |
| WebDAV | The `dav` Rust package (packages-4 line 24). It uses the export URL and the conditional upload of section 16 |
| Per-field access inside a document | Not planned. Section 14.3 |
| Comments | A normal collection of the package. Section 14.4 |
| Share links as a product feature (a table of links, a screen) | The package that has them (Drive). 2d gives the share credential of a socket (section 14.5) |
| Undo history on the server | Not planned. Undo is a client feature of Yjs (`UndoManager`) |
| Compression of frames | As 2a section 3: a later part measures first |

## 3. Owner decisions (binding)

1. One spec, three parts, three plans: 2d-1 RPC, 2d-2 channels, 2d-3 Yjs. One WebSocket for each client multiplexes all of them. The protocol version goes from 7 to 8. A client of version 7 is refused; Ferrobase is not live, so there are no old clients.
2. RPC: `rpc.define('<package>.<name>', handler)` with the 3b route context and the 3b limits; client `call(name, args)` with a correlation id; the answer carries the commit sequence of the call's writes; typed client stubs from `ferrobase types`; calls are not queued offline (2c section 15, line 530); HTTP routes stay for uploads, downloads and public endpoints.
3. Channels: `channels.define('<package>.<name>', { subscribe: rule, publish?: rule })`; a keyed subscribe `<package>.<name>:<key>`; server publish `channels.publish`; a client publishes only when allowed, checked, limited in size and rate for each channel, with the sender's user id stamped by the server; multiplexed with `chsub` and `chunsub` frames; at most 64 channel subscriptions for each connection (a setting). Nothing is stored.
4. Yjs storage: record option A with the two changes of its section 9. A `yjs` field type. The primary store is the main SQLite database in four internal tables (`_yjs_documents`, `_yjs_updates`, `_yjs_checkpoints`, `_yjs_versions`, record section 9.3). Small sequence rows; edits batched within a latency limit; compaction by log bytes and replay cost, also when a room never becomes idle. A version is a full encoded state plus its native source file and its assets (file references). Writes are serialized for each document: validate the update and the current access, append, advance the sequence in one transaction, acknowledge and broadcast only after the commit, rebuild the speculative memory state after a rollback.
5. Yjs wire: a binary frame type (header: frame kind, document id, sequence; then the raw Yjs bytes); chunked transfer for large states with a reassembly limit and backpressure (states can be larger than 17 MB, record section 9.2); JSON stays for queries, writes, RPC and channels. Awareness travels in binary Yjs frames, with a synthetic leave when a socket ends with no close.
6. Drive file: a derived export at a STABLE URL (a raw `_files` URL is not stable). It is refreshed after a pause, shared by all readers of one revision, checked against the document sequence, source, assets, comments and converter version, and never overwrites a newer export. The native source file and the assets stay (Calc patches the original workbook). An outside upload or a restore becomes new edits on the live document. A stale outside write fails `If-Match` with 412. An incompatible upload becomes a conflict copy or an explicit replacement with a new document id. Old offline work stays recoverable.
7. Access: the row's rules (read rule: read the document; update rule: edit it; updates of read-only connections are dropped), and a declared list of protected root keys for each `yjs` field that only server code writes (tinycld parity). No per-field ACL inside a document. Comments go in their own collection.
8. Search: the extracted text is indexed, with its own indexed sequence (debounced). The searchable text must be readable by everyone who can read the row: FTS refuses a field with a read rule (`crates/ferrobase-data/src/search.rs:173-178`).
9. Controller rulings (accepted): share-link visitors may join a room with the role of the share; idle rooms park after 30 min with a checkpoint at park; durability stays SQLite `synchronous=NORMAL` (the power-loss caveat is documented; a spike measures `FULL`); spikes before the build: crash recovery, backup restore, concurrent writes during import and export, writer latency under mixed load with normal WAL checkpointing, import of real tinycld checkpoints (fingerprints and pending updates). No process-wide state: rooms belong to the app object. Backups include the Yjs tables (main database) and the file references. 2c offline: the client merges offline Yjs updates and sends them again at reconnect (a state-vector diff). The server Yjs library is `yrs`, the version that the record tested (0.28.2), vendored.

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

omnidoc (the owner's MIT Rust document toolkit, `github.com/nathanstitt/omnidoc`, read at main commit `7ad27e80211d028bd6afd9856107b3643bc2aec1`; the tag `v1.3.0` is the old Go library, and the Rust toolkit has no release tag yet):

| Fact | Source |
|---|---|
| Reads and writes pdf, docx, xlsx, pptx, epub, rtf, html, md, txt, csv, tsv and images; any pair converts | `README.md` "Fifteen formats" |
| Not on crates.io; each crate is version `0.0.0`; the README says to use a git dependency | `crates/omnidoc/Cargo.toml:3`, `crates/xlsx/Cargo.toml:3`, `crates/docx/Cargo.toml:3`; `README.md` "Quick start" |
| Needs Rust 1.92 or later; no `unsafe`; no native code except `ring` (through `rustls` of its HTTP loader) | `README.md` "Quick start", "Why?"; `SECURITY.md` "Protections in the code" |
| `omnidoc-xlsx` `File::edit` opens a workbook for changes; `File::save` writes each part that no edit touched with its stored bytes, so the parts and the XML that the editor does not know stay as they were | `crates/xlsx/src/edit/mod.rs:1-4`, `:63`, `:157` |
| `omnidoc-docx` is a model: `Document::open_bytes` reads, `Document::to_bytes` writes. Unknown elements are dropped | `crates/docx/src/lib.rs:1-7`, `:77-89` |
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
| Version | A checkpoint that is kept on purpose, with copies of its native source file, its assets and (optional) its export |
| Export | The native file that an exporter makes from a document, at the stable URL |
| Source | The native file that a document was imported from. Calc patches it at export |
| Asset | A file that the document refers to (an image). Its id is in a declared root map of the document |
| Protected root key | A root type of a document that only server code may change |
| Share credential | A signed token that lets a visitor with no account open one document with one role |

## 6. The parts

| # | Part | Contents | Depends on |
|---|---|---|---|
| 2d-1 | RPC | `rpc.define`; `call` and `callResult` frames; the call context; commit sequence in the answer; limits; client `call`; typed stubs in `ferrobase types`; protocol 8 envelope (`ready.limits` additions) | 2a, 3b, 4a |
| 2d-2 | Channels | `channels.define`, `channels.publish`; `chsub`, `chunsub`, `chpub`, `chready`, `chmsg`, `chgap`, `chclosed` frames; rules; limits; client `channel` | 2a, 3b, 4a. Shares the protocol 8 envelope with 2d-1 |
| 2d-3 | Yjs | Spikes S1 to S7 first (section 19), and the omnidoc items before the tasks that need them (section 21.3). Then: the `yjs` field type; the four tables; the room; binary frames; chunks; awareness; access and protected keys; share credentials; compaction; versions; exports and imports; text for FTS; the client provider and its local store | 2a, 2c, 1d, 1e, 3b, 4a. The spikes need nothing of 2d-1 or 2d-2 |

- 2d-1 and 2d-2 can run in parallel. Both add JSON frames under protocol 8. The first part that merges sets `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` to 8 and adds the `ready.limits` keys of section 18. The second part adds only its frames.
- 2d-3 starts with its spike task. Its build starts after the owner reads the spike results, because a spike can change a ruling (S1, S4 and S6 can change the storage layout).
- 2d-3 uses the RPC of 2d-1 nowhere. A package can give version and restore functions to its client with RPC, but core does not need that.

## 7. Protocol 8

### 7.1 The envelope

- JSON frames stay as in 2a section 4: one text frame, a `t` key, a strict parse.
- Binary frames are new. Each binary frame is one Yjs frame (section 12). Before a valid `hello`, a binary frame gets `error` `invalid_message`, as now (`server.rs:4439`).
- `PROTOCOL_VERSION` 8 and `MIN_PROTOCOL_VERSION` 8. A `hello` with 7 gets `unsupported_protocol` and the close 4001.
- `hello` gets one optional field, `share` (section 14.5). A `hello` has exactly one of `token` and `share`.
- `ready.limits` gets the keys of section 18.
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
  - The module imports (`kv`, `jobs`, `can`, `authorize`, `reject`, `files`, `mail`, `push`, `config`, `secrets`, `tokens`, `log`, `channels`, `yjs`) work as in a route.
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

// in a hook, a job, a route or a function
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
- `channels.publish(channel, data)`: server code of the package publishes to a channel of its own package (`channel_name_package` else). It returns when the message is in the queues of the connections. Inside `db.transaction`, the message waits for the commit and is dropped on a rollback.

### 9.2 The flow

1. `chsub`: the server checks the rate, the id, the name (`unknown_channel`), the key (1 to 128 bytes, no control character; `invalid_channel_key`), the count (`channels.maxSubscriptions`, 64; `too_many_channels`) and the `subscribe` rule (`not_allowed`). Then it sends `chready`.
2. Messages: each `chmsg` carries the `id` of the subscription. A message goes to each subscription of the channel and key on each connection, except the subscription that published it. Other connections of the same user get it.
3. `chpub`: the server checks that the id is a live channel subscription (`not_subscribed`), the size (`message_too_large`), the rate of the subscription (`rate_limited`) and the `publish` rule (`not_allowed`). It stamps `from` (the user id) and `at`. A share connection cannot subscribe or publish (`not_allowed`).
4. `chunsub` ends the subscription. It has no answer, like `unsub`, and it is free of the message rate.
5. A `row` rule that no longer passes ends the subscription with `chclosed` (`not_allowed`). A deleted row ends it with `chclosed` (`not_found`).

### 9.3 Delivery

- Channels are lossy and not stored. A connection has a queue of `channels.queueMessages` (256) messages. When it is full, the server drops the oldest messages and then sends one `chgap` with the count before the next `chmsg`.
- A slow channel consumer never closes the socket and never slows the commit feed. The commit feed keeps its own bound (2a section 10, `fell_behind`).
- A reconnect does not replay. The client sends `chsub` again for each live channel subscription.
- Order: messages of one publisher to one channel and key arrive in order. No order holds across publishers.

## 10. The `yjs` field (2d-3)

### 10.1 Schema

```ts
import { collection, defineSchema, file, text, relation, user, eq, yjs } from '@ferrobase/client/schema'

export default defineSchema({
    docs: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true }),
            body: yjs({
                protectedKeys: ['clientAuthors', 'editEvents'],
                assets: 'assets',
                text: 'body_text',
                file: 'file',
                source: 'source',
            }),
            body_text: text({ derived: true }),
            file: file({ types: ['application/vnd.openxmlformats-officedocument.wordprocessingml.document'] }),
            source: file(),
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
| `assets` | The name of a root `Y.Map` whose keys are file ids of assets. Optional |
| `text` | The name of a `text` field of the same collection with `derived: true`. The server writes the extracted text there (section 17) |
| `file` | The name of a `file` field of the same collection that holds the current export (section 16) |
| `source` | The name of a `file` field that holds the native source file (section 16.1) |

- The value of a `yjs` field in a row is the document id: a ULID text. A rule can compare it as a relation. It is never null after the insert.
- **The document id is fixed.** An insert can give it (a ULID that the client made, for offline creation, section 13.3) or leave it out; then the server makes one. An update of the field by a client is `invalid_row`. Only the explicit replacement of section 16.4 changes it.
- A `yjs` field cannot have a field rule (`yjs_field_rule`), cannot be in an index, and cannot be in a search index. Section 14 gives the access.
- A `text` field with `derived: true` is written only by the server. Clients cannot write it (`invalid_row`). It is not sent in rows (not in `snapshot`, `delta`, `change`, `keyed`), but FTS indexes it and sends its snippets. It cannot have a read rule (`search.rs:173-178`). Section 17 gives the reason.
- The insert of a row creates its `_yjs_documents` row in the same transaction. The delete of a row deletes its documents, updates, checkpoints, versions and their file references in the same transaction.

### 10.2 The four tables **[hard]**

Core tables, made by the DDL of the data core at open, as `_files` (`files/rows.rs:13-32`). Server code and rules cannot read or write them. Every statement is constant text with bound values.

```sql
CREATE TABLE IF NOT EXISTS _yjs_documents (
    id TEXT PRIMARY KEY,                -- ULID, the value of the field
    collection TEXT NOT NULL,           -- '<package>/<collection>'
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    seq INTEGER NOT NULL DEFAULT 0,     -- the document sequence
    checkpoint_seq INTEGER NOT NULL DEFAULT 0,
    log_bytes INTEGER NOT NULL DEFAULT 0,   -- bytes of _yjs_updates after checkpoint_seq
    log_rows INTEGER NOT NULL DEFAULT 0,
    text_seq INTEGER NOT NULL DEFAULT 0,    -- the seq that the derived text holds
    export_seq INTEGER,                     -- the seq of the current export, null: none
    export_inputs TEXT,                     -- the input fingerprint of the current export (section 16.2)
    replaced_by TEXT,                       -- the new document id after an explicit replacement
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
-- One live document for each field of a row; a replaced document keeps its row (section 16.4).
CREATE UNIQUE INDEX IF NOT EXISTS _yjs_documents_place
    ON _yjs_documents (collection, record, field) WHERE replaced_by IS NULL;

CREATE TABLE IF NOT EXISTS _yjs_updates (
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    data BLOB NOT NULL,                 -- the updates of one batch, merged with yrs merge_updates_v1
    PRIMARY KEY (document, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_checkpoints (
    document TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,               -- the last seq that the state covers
    state BLOB NOT NULL,                -- encode_state_as_update_v1 of the document
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_versions (
    id TEXT PRIMARY KEY,
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    state BLOB NOT NULL,                -- a full encoded state, never a yrs Snapshot (record 9.1)
    kind TEXT NOT NULL CHECK (kind IN ('manual', 'auto', 'before_import', 'before_restore', 'replaced')),
    label TEXT,
    converter TEXT,                     -- the converter version of the export of the version, if any
    created_by TEXT,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
```

- The sequence row is small (`_yjs_documents`); the full state is in its own row. The record measured 44 MB of WAL for 1,000 edits when the state and the sequence share a row, and 9.4 MB (1.6 MB with 10 edits for each commit) when they do not (record 9.3).
- `_yjs_updates` holds one row for each committed batch, not one for each client update.
- Versions keep their files through file references (section 16.3). The `_yjs_versions` row holds no file id column: the references name the version.

### 10.3 File references of internal rows

`_file_refs` gives each file one place `(collection, record, field)` (`files/rows.rs:26-32`). 2d-3 uses internal places:

| Place | Files |
|---|---|
| `('_yjs_documents', <document id>, 'asset:<file id>')` | Each asset that the `assets` map of the live document names |
| `('_yjs_versions', <version id>, 'source')`, `('_yjs_versions', <version id>, 'export')`, `('_yjs_versions', <version id>, 'asset:<n>')` | The copies of a version |

- A version holds **copies**: new `_files` rows with the same hash, so the blob is shared (the store is content-addressed, 1e). A file has only one place, so a version cannot point at the live file.
- The settle step of `refs.rs` runs on the change capture of collections. Internal places are settled by the Yjs code in its own transactions; `sweep_refs` learns the two internal collections.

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
- Park writes a checkpoint when the log has rows (owner decision 9), then frees the memory. Durability never depends on park: each acknowledged batch is already in the log.

### 11.2 The write path

For each document, one batch at a time:

1. An `update` frame arrives (whole or reassembled, section 12.4). The server checks the connection's role for the document (section 14). Read-only: the update is dropped, and the first drop for each document sends one `error` frame `read_only` (section 14.1).
2. It decodes the update (`Update::decode_v1`). A decode failure is `invalid_update`.
3. It applies the update to the room's document in a `yrs` transaction and reads the changed root types. A change of a protected root key is `protected_key`: the update is refused and the room rebuilds its state (step 7).
4. The update joins the pending batch. The batch closes after `yjs.batchWindowMs` (20 ms) from its first update, or at `yjs.batchMaxBytes` (1 MiB).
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
| `0x04` | `awareness` | both | 0 from a client; from the server, 0 | One y-protocols awareness update, at most `yjs.awarenessBytes` (16 KiB) |
| `0x05` | `chunk` | both | The `seq` of the frame that the chunks make | `inner_kind` (u8), `transfer` (u32), `index` (u32), `count` (u32), `total_bytes` (u64), then at most `yjs.chunkBytes` (256 KiB) of the inner payload |
| `0x06` | `ack` | s→c | The client counter of the update | `doc_seq` (u64): the document sequence that holds it |
| `0x07` | `chunk_ack` | both | 0 | `transfer` (u32), `index` (u32): the highest chunk received in order |
| `0x08` | `error` | s→c | The client counter of the update, or 0 | UTF-8 JSON `{"code": "...", "message": "..."}` |
| `0x09` | `close` | c→s | 0 | Empty. The connection leaves the room |
| `0x09` | `closed` | s→c | 0 | UTF-8 JSON `{"code": "...", "message": "...", "replacedBy": "<ulid>"?}`. The server removed the connection from the room |

### 12.3 Open, sync and leave

1. The client sends `state_request` with its state vector (empty for a new local document) and its last `seq`.
2. The server finds the document (`unknown_document` when no `_yjs_documents` row has the id), checks the read rule (`not_allowed`) and the count (`yjs.maxDocumentsPerConnection`, 32; `too_many_documents`). It sends `state_reply`. A replaced document gets `closed` with `replacedBy` (section 16.4).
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
- A change of the database id (a restore, 2c section 12) needs nothing more: the client sends its diff, and the server merges it. A document that is gone (`unknown_document`) or replaced keeps its local state as **recoverable** (section 13.4).

### 13.3 Offline creation

- A client can insert a row with a `yjs` field offline. It gives the document id (`newId()`) in the insert. The 2c queue holds the insert.
- The provider edits the local document at once. Its `state_request` gets `unknown_document` until the insert is applied. The provider then waits for the insert's `writeResult` and sends the request again.
- The server accepts a client document id that no `_yjs_documents` row has. A used id is `conflict` (2c section 12 handles it as any insert conflict).

### 13.4 Recoverable work

- The provider keeps the local state of a document that is gone, replaced or refused for good, under its id. The app reads the list with `connection.yjs.recoverable()` and can export it, merge it into the new document by its own logic, or discard it.
- Convergence does not mean that every offline edit stays visible: an edit inside a paragraph that another peer replaced disappears from view (record 9.1). This is CRDT behavior, not a fault. The app shows versions so that a user can find the text.

## 14. Access

### 14.1 Row rules

- Open: the read rule of the row, for the connection's user. A failure is `not_allowed`; no row is `unknown_document`.
- Edit: the update rule of the row. The room keeps the result for each connection and recomputes it after each commit that changes a table that the rule reads (as live subscriptions do, 1b). The append transaction checks it again (section 11.2, step 5).
- A connection that can read and not edit is read-only. `state_reply` says so (flag bit 0). Its updates are dropped; the first drop for each document sends `error` `read_only`. The client keeps the updates and sends them when the role changes (a new `state_reply` without the flag after a recompute). This is the fix of tinycld problem P4 (record section 3.4).
- A connection that loses the read right gets `closed` (`not_allowed`).

### 14.2 Protected root keys

- `protectedKeys` names root types that only server code changes (tinycld: `clientAuthors`, `clientFirstSeen`, `editEvents`; record section 3.3). A client update that changes one is refused whole with `protected_key` (section 11.2, step 3).
- Server code changes them with `yjs.apply` (section 15). An import may change them.

### 14.3 No ACL inside a document

A document is one unit of access. A package that needs parts with other access splits them into more `yjs` fields or more rows.

### 14.4 Comments

Comments are rows of a collection of the package, with their own rules. A comment anchors to the document with a Yjs relative position, stored as `json`. The exporter can read the comments (section 16.2 counts them as an input).

### 14.5 Share credentials

Ferrobase has no share links today. 2d-3 adds the smallest part that a share link needs:

- Server code mints a share credential: `yjs.shareToken({ document: { collection, id, field }, role: 'read' | 'edit', share: { collection, id }, expiresAt })`. It is a signed token of 3b `tokens`, bound to the package.
- `share` names a row of the package (for example a Drive share-link row). The credential holds while that row exists. A delete of the row revokes it.
- A `hello` with `share` in place of `token` makes a share connection. It has no user. `ready.user` is `null` and `ready.auth.kind` is `share`.
- A share connection can only open its one document, with its role. It cannot `sub`, `agg`, `write`, `call` or `chsub` (`not_allowed`).
- The room checks that the share row exists at open and in each append transaction, in place of the row rules. An edit role still obeys protected keys.
- Share connections count against `MAX_CONNECTIONS_PER_USER` under the key `share:<share row id>`.
- An expired token gets close 4002, as an expired access token.

## 15. Server API for documents

### 15.1 The API

```ts
import { yjs } from 'ferrobase:server'

yjs.handlers('docs/docs.body', {
    converter: 'docx-3',
    extractText: 'xmlFragment:prosemirror',
    async export({ state, source, assets, comments }) {
        return { bytes, type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document', name: 'doc.docx' }
    },
    async import({ state, file, assets }) {
        return { update, exact: false }    // new edits on the live document; exact: the file round-trips
        // or return { incompatible: 'the file has tracked changes' }
    },
    async restore({ state, version }) {
        return { update }                  // optional; else import of the version's source
    },
    dependsOn: ['docs/comments'],
})

const state = await yjs.state(target)       // full encoded state
await yjs.apply(target, update)             // server client id; may change protected keys
const v = await yjs.createVersion(target, { label: 'Before review' })
const list = await yjs.versions(target)
await yjs.restore(target, v.id)
const token = await yjs.shareToken({ ... })
```

- `target` is `{ collection, id, field }`.
- `yjs.handlers('<collection>.<field>', handlers)` registers at load, for a `yjs` field of the package. One registration for each field.
- `converter` is a text that changes when the exporter's output changes. It is part of the export inputs.
- `extractText` is one of:
  - a built-in root extractor: `text:<root>`, `xmlFragment:<root>`, `map:<root>` (a map of text cells). It walks the `yrs` document. It needs no document parser, because the text is already in the document;
  - `builtin`: the plain text of the built-in converter of section 15.2. The server maps the document to the omnidoc model and writes `txt` with omnidoc (for a sheet: the cached values, not the formulas). It runs in the converter process (section 15.3);
  - an async JS function `(state) => string`, run as a job.
- `export`, `import` and `restore` are JS hooks, or `builtin` (section 15.2). JS hooks run as jobs of 3b on the shared threads, with the job call limit (`serverCode.callLimitMs`), and get the bytes as `Uint8Array`; server code uses the `yjs` npm package in its bundle and parses an uploaded file in the JS sandbox. A Rust package can call omnidoc directly; it runs its conversion in the converter process too.
- `dependsOn` names collections whose rows the exporter reads (comments). A change of a row of such a collection whose relation points at the row of the document makes the export stale (section 16.2).
- `yjs.apply` appends through the same write path, with the server's client id, in the caller's transaction when there is one.

### 15.2 Built-in converters (omnidoc)

Core cannot read a Yjs document whose layout it does not know. So core gives converters for two documented layouts. A package that uses one of them writes `builtin` in place of its hooks:

```ts
yjs.handlers('text/docs.body', { converter: 'builtin', layout: 'richText:prosemirror', format: 'docx', extractText: 'builtin' })
yjs.handlers('calc/sheets.book', { converter: 'builtin', layout: 'sheet:workbook', format: 'xlsx', extractText: 'builtin' })
```

| Layout | Yjs shape (documented in the 2d-3 plan) | Formats | Export | Import |
|---|---|---|---|---|
| `richText:<root>` | A `Y.XmlFragment` in the y-prosemirror form, with a fixed node and mark set (paragraph, heading 1-6, list, table, image by asset id, hard break, page break; bold, italic, underline, strike, link, code) | docx (`omnidoc-docx`); rtf, html, md, txt through `omnidoc` | Patch the source in place (section 16.1) or, with no source, write a new package from the model. Images come from the assets by id | Read the file with omnidoc; map the model to a target fragment; diff the target against the live fragment; the diff is the update |
| `sheet:<root>` | A `Y.Map` of sheets; each sheet a `Y.Map` of cells keyed `A1`; each cell a map of value, formula and style id | xlsx (`omnidoc-xlsx`); csv, tsv through `omnidoc` | `File::edit(source)`, write each cell that differs from the source, `File::save` (section 16.1). With no source: `File::new` | Read with `omnidoc-xlsx`; diff the cells against the live map; the diff is the update |

- The converter version of a built-in is `builtin:<omnidoc commit>:<layout version>`. A new omnidoc commit makes each export stale, so the next read makes it again.
- An import diff reuses asset ids when the bytes of an image equal the bytes of an asset (record 9.2: 32 bytes against 2,060,024).
- A construct that omnidoc drops on import is a degradation (an omnidoc WARN event). The server logs it and lists it on the version of kind `before_import`. The upload is not refused for it.
- `exact: true` (section 16.4) is set only when the export of the new state gives a model equal to the model of the uploaded file.
- Fidelity: 2d trusts omnidoc's own round-trip tests (`crates/docx/tests/office_roundtrip.rs`, the editor tests in `crates/xlsx/src/edit/`). 2d tests only its own maps between Yjs and the omnidoc models.
- **Where omnidoc lacks a feature, the change is made in omnidoc, not worked around in Ferrobase.** omnidoc is the owner's library. Each such change is an omnidoc dependency item that comes before the 2d-3 task that needs it (section 21.3). After the omnidoc change merges, Ferrobase moves its git pin to that main commit.

### 15.3 The converter process

Each conversion of a built-in converter and each parse of an uploaded file runs in a separate, limited process, not in the server:

- The binary has a hidden command, `ferrobase convert-worker`. The server starts it for each job, with an empty environment, no open file other than its pipes, and a private temp directory.
- The worker sets its own limits first, before it reads a byte: address space `yjs.convertMemoryMb` (1,024), CPU time `yjs.convertCpuMs` (60,000), file size (the output limit). The limits come from the worker, so the server needs no `pre_exec` and no `unsafe` code.
- The worker has no network. It uses only the byte APIs of omnidoc (`open_bytes`, `open_bytes_as`), never `open_url`. On Linux it installs a seccomp filter that refuses `socket` and `connect`.
- Input and output go through the pipes, in frames with a length. The server kills the worker after `yjs.convertTimeoutMs` (120,000) of wall time. omnidoc has no cancellation, so a kill is the only stop.
- At most `yjs.convertWorkers` (2) workers run at once. A job waits for a place. A stale GET waits within `yjs.exportWaitMs`.
- A crash, a kill or a limit gives the job the error `convert_failed`. The document does not change. An upload gets 422 `convert_failed`.
- This is the model of the mail package for hostile MIME. No such process exists on `main` yet, so 2d-3 builds the worker command, and the mail package uses it too.

## 16. Exports, imports and the stable URL

### 16.1 The source and the assets

- `source` holds the native file that the document was imported from. It stays when edits happen: Calc patches the original workbook to keep drawings, themes and styles (record 9.2, `calc/server/persist.go:69-93`). The exporter gets it.
- **xlsx: patch in place.** `omnidoc-xlsx` can patch an existing workbook now: `File::edit` keeps the stored bytes of each part that no edit touched, and the XML that it does not know (`crates/xlsx/src/edit/mod.rs:1-4`). The built-in export opens the source and writes only the cells that differ. Drawings, themes and styles of the source stay.
- **docx: patch in place, after an omnidoc change.** `omnidoc-docx` cannot patch today: its reader drops unknown elements (`crates/docx/src/lib.rs:4-5`). Omnidoc item O1 (section 21.3) adds a docx editor that keeps untouched parts and unknown XML, as the xlsx editor does. The built-in docx export uses it. Until O1 merges, the docx export task does not start. The source stays in the `source` field and in each version in all cases.
- Assets are files whose ids are keys of the `assets` root map. When an append adds a key, the server attaches the file to the place `('_yjs_documents', <id>, 'asset:<file id>')` with the owner check of `attach_new` (1e ruling 11). A file that the user does not own and that is not free is refused (`invalid_update`, the refusal of 1e that does not tell why). A removed key frees the reference.
- A matching asset id keeps an import small: the record measured 2,060,024 bytes when images were embedded and 32 bytes when the importer reused the Drive references (record 9.2). The importer gets the asset map so that it can reuse ids.

### 16.2 The export

- **Inputs.** An export depends on: the document sequence, the source file id, the set of asset ids, the highest `_seq` of the rows of `dependsOn` that point at the row, and `converter`. Their SHA-256 is the input fingerprint.
- **When.** After the last append, when no append comes for `yjs.exportDelayMs` (30 s) and the fingerprint differs from `export_inputs`, the server enqueues one export job. A read of a stale export (section 16.3) also starts one.
- **One job for each revision.** The app object keeps a table of running exports by document and fingerprint. A second request for the same fingerprint waits for the same job. Readers of one revision share it.
- **Publish.** The job ends in a writer transaction that:
  1. reads the current `export_seq`. If the job's document sequence is lower, the result is dropped: a slow export never overwrites a newer one;
  2. stores the bytes as a new file and sets the row's `file` field to it (a normal row write, so subscribers see the new file id);
  3. sets `export_seq` and `export_inputs` to the job's values.
- **Current or not.** The export is **current** when its fingerprint equals the fingerprint of now. The stable URL serves only a current export, or waits for one (section 16.3).
- The row's `file` field changes only when an export is published, not on each edit (record problem P6).

### 16.3 The stable URL **[hard]**

```
GET  /api/yjs/<package>/<collection>/<record>/<field>/file
PUT  /api/yjs/<package>/<collection>/<record>/<field>/file
```

- `yjs` becomes a reserved first segment of `/api/` (packages-4 section 6.1).
- **GET.** The caller needs the read rule of the row, or a share credential of the document (in `Authorization: Share <token>`). The server:
  - serves the current export, with `ETag: "<doc id>.<export_seq>.<first 16 hex of the fingerprint>"` (a strong validator), `Cache-Control: no-cache`, and the type and name of the export;
  - when the export is stale, waits for the shared job, at most `yjs.exportWaitMs` (60 s). After that, it answers 503 `server_busy` with `Retry-After`.
  - `If-None-Match` with the current tag gives 304.
- The URL never changes while the row and field exist. It is the address that Drive, WebDAV and copies use (tinycld problem P7). A raw `/api/files/<id>` URL changes at each export.
- A reader that reads the `file` field directly (server code, another package) sees the last published export, which can be stale (record 4.9). Such code calls `yjs.export(target)`, which waits for a current one.

### 16.4 Uploads and restores

- **PUT** takes the new file as the body (limit: the `file` field's `maxBytes`, else the upload limit of 1e). `If-Match` is required (428 `precondition_required` without it). `If-Match: *` is refused (428).
- The current tag is the tag of the inputs of now: `"<doc id>.<seq>.<first 16 hex of the fingerprint of now>"`. A GET of a current export gives the same text. The server compares `If-Match` with it **in the writer transaction that commits the import**:
  - **Equal**: the server writes a version of kind `before_import`, runs the `import` handler with the current state, and appends its update as new edits on the live document. Clients keep their ids, their offline edits and their undo history (record 4.4). The source becomes the new file. The uploaded bytes become the current export only when the handler answers `{ update, exact: true }`: then they represent the accepted revision (record 9.2). Otherwise the server makes a new export after the pause.
  - **Not equal**: 412 `stale_revision`, with the current tag in `ETag`. Nothing changes.
  - **The handler answers `incompatible`**: 409 `import_incompatible`. Nothing changes.
- After a 412 or a 409 the caller chooses:
  - `PUT …/file?mode=copy`: the server calls the package's `onConflict` handler (in `yjs.handlers`), which creates a conflict copy (a new row, so a new document). Without the handler: 409 `no_conflict_handler`.
  - `PUT …/file?mode=replace` with the current tag in `If-Match`: an **explicit replacement**. The server writes a version of kind `replaced` of the old document, makes a new document from the file (the `import` handler with an empty state), sets the field to the new id, and sets `replaced_by` on the old row. Open connections of the old document get `closed` with `replacedBy`. Their providers keep their local state as recoverable (section 13.4).
- **Restore** of a version (`yjs.restore`): the server writes a version of kind `before_restore`, then runs `restore` (or `import` of the version's source when `restore` is absent) against the current state, and appends the update as new edits. It never loads the old state as the document: an older state applied to the current document does not undo later edits (record 9.1).

### 16.5 Versions

- `yjs.createVersion` encodes the full state of the room (or of the database state when no room is open), copies the source, the assets and the current export (when it is current), and writes one `_yjs_versions` row. A version stands alone: it can be read and exported without the log or the checkpoint.
- `kind: 'auto'` versions are for a package's timer (tinycld makes one after 10 min idle, record 9.4). Core does not make them.
- Retention is the package's choice: `yjs.deleteVersion(target, id)`. A row delete deletes all versions.

## 17. Search

- The `text` option names a `text` field with `derived: true`. After the last append, when no append comes for `yjs.textDelayMs` (10 s), and at park, the server runs the extractor and writes the text into the field with a normal row write. `text_seq` takes the document sequence that the text holds. The index lags edits by the delay (record 9.4).
- The text is readable by each reader of the row, because each reader of the row may open the document. FTS refuses a field with a read rule, since a match would tell what a hidden field holds (`search.rs:173-178`); a derived field has no read rule and needs none.
- The derived field is not sent in rows: a large document would else go to each list subscription. Snippets of a search are sent, as for any FTS field (1d).
- The text write is a row change: it bumps the row's `_version` and sends a `change` to subscribers of the row (with no derived field in it). The 10 s delay bounds that to about 6 changes a minute while a user types.

## 18. Settings, constants and `ready.limits`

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
| `yjs.exportDelayMs` | 30 000 | Pause before a background export |
| `yjs.exportWaitMs` | 60 000 | Longest wait of a GET for a stale export |
| `yjs.textDelayMs` | 10 000 | Pause before text extraction |
| `yjs.convertWorkers` | 2 | Converter processes at once |
| `yjs.convertMemoryMb` | 1 024 | Address space of one converter process |
| `yjs.convertCpuMs` | 60 000 | CPU time of one converter process |
| `yjs.convertTimeoutMs` | 120 000 | Wall time before the server kills a converter process |

Client constants: `CALL_WAIT_MS` (call limit + 5 s), `UPDATE_BATCH_MS` 30, `AWARENESS_MS` 100; `RATE_RETRY_MS` and the back-off of 2a.

`ready.limits` gets: `callLimitMs`, `maxCallsInFlight`, `maxChannels`, `maxChannelBytes`, `maxDocuments`, `maxUpdateBytes`, `chunkBytes`, `chunkWindow`, `maxTransferBytes`, `yjsRatePerSecond`, `yjsRateBurst`.

Durability: commits use `synchronous = NORMAL` (`database.rs:409-416`). An acknowledged Yjs batch survives a process crash. A power loss or an OS crash can roll back the last commits, also acknowledged ones. The client keeps an update until its ack, not until a durable mark, so such a loss can drop an acknowledged edit. Spike S6 measures `FULL`. The docs of 2d-3 state this.

## 19. Spikes (the first task of 2d-3)

Each spike writes its numbers into section 25 of this spec. A spike whose result breaks a ruling stops the plan for the owner.

| # | Spike | Pass when |
|---|---|---|
| S1 | Crash recovery: kill the process during append, compaction, export publish and version write, 1,000 times each at random points | Each acknowledged update is in the reloaded document; no half compaction (the checkpoint and the prune are one transaction); the room loads |
| S2 | Backup restore: copy online (`copy.rs`) during heavy appends; restore; reconnect clients with newer local state | The restored database loads; the file references of assets and versions resolve; clients merge their diffs with no loss of their own edits |
| S3 | Concurrent writes during import and export: appends while a 5 MB xlsx export and a docx import run | No append waits more than the batch window plus 50 ms beyond its baseline; a slow export never replaces a newer one; an import commits its If-Match check atomically |
| S4 | Writer latency under mixed load with normal WAL checkpointing: 100 open documents typing, row writes at 200 a second, FTS writes, one compaction of a 17 MB state | p99 append latency ≤ 100 ms; WAL size stays under the ceiling of `database.rs` (256 MiB) |
| S5 | Import of real tinycld checkpoints: `realtime_doc_checkpoints` rows of Text, Calc and Boards (base64 state, `Epoch`, `Fingerprint`) | Each loads in `yrs` 0.28.2; the fingerprint matches the file or the mismatch is reported; pending updates stay pending and apply when their dependencies come |
| S6 | `synchronous=FULL` cost on the append path, on the Linux machine and on the Mac | A number for the owner; no change unless the owner decides |
| S7 | Vendoring `yrs` 0.28.2 into `vendor/yrs` with its workspace (as `vendor/oxc_react_compiler`); GC on; `encode_state_as_update_v1` with a state vector; `merge_updates_v1`; awareness | The four record 9.1 tests pass again in Rust (reconnect after GC, full-state encoding keeps pending updates, duplicate delivery) |

## 20. Client API sketch (`@ferrobase/client`)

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
    onClose: (error) => {},
})
cursors.publish({ x, y })   // rejects with rate_limited or message_too_large
cursors.close()

// Yjs
const doc = new Y.Doc()
const awareness = new Awareness(doc)
const provider = connection.yjs.open(row.body, doc, { awareness })
provider.status            // 'loading' | 'synced' | 'offline' | 'readOnly' | 'closed'
provider.on('status', (s) => {})
provider.on('closed', ({ code, replacedBy }) => {})
await provider.synced      // the first state_reply is applied
provider.close()
const lost = await connection.yjs.recoverable()
```

- `connection.yjs.open` loads the local store first, so the document shows offline.
- The provider owns the subscription to `doc.on('update')`, the batching, the ack list, the chunks and the awareness pacing. A React hook `useYjsDocument(row.body)` wraps it.
- A web app and a native app use the same provider. Storage differs as in 2c.

## 21. What is built

### 21.1 2d-1 RPC

- `ferrobase-sync`: protocol 8; the frames `call` and `callResult`; `ErrorBody.seq`; `ready.limits` keys; the in-flight bound; the answer after the commit frames up to its `seq`.
- `ferrobase-js`: `rpc.define`, the function table of a generation, the `Rpc` call kind on the route places, the commit sequences of a call; `RpcFunction` handle.
- `ferrobase`: the call service between hub and pool; `rpc.maxInFlight`.
- `ferrobase types`: `ferrobase-rpc.ts` for each package.
- Client: `call`, `RpcMap`, `offline` and `unknown_outcome` rules, send queue pacing.
- Tests: protocol tests (each code of section 23); an e2e test that a write of a call shows in a live query before `call()` resolves; tests of the call limit and of a swap during a call.

### 21.2 2d-2 Channels

- `ferrobase-sync`: the channel table of the hub (app object); the frames; the queue and `chgap`; rule recompute for `row` rules.
- `ferrobase-js`: `channels.define`, `channels.publish` (after commit in a transaction).
- Client: `channel(...)`, resubscribe at reconnect.
- Tests: rules of the three kinds, no echo, size and rate, gap, `chclosed` after a rule change and after a delete, 64 bound.

### 21.3 2d-3 Yjs

- Spikes S1 to S7.
- `vendor/yrs` 0.28.2 with `VENDORED.md`.
- `ferrobase-data`: the `yjs` field type and its options; `derived` text fields (no wire, server write only); the four tables; internal file places; delete cascade; the append transaction without a commit sequence.
- `ferrobase-sync`: binary frames, chunks, the binary bucket, rooms, awareness, the Yjs writer task, compaction, park, access recompute, share connections.
- `ferrobase-js`: the `yjs` module (handlers, state, apply, versions, restore, shareToken, export); exports and imports as jobs; the single-flight table.
- A new crate `ferrobase-convert`: the two layouts of section 15.2 and their maps to and from the omnidoc models, the import diffs, the `convert-worker` command and its limits, the frame format of its pipes. It depends on `omnidoc`, `omnidoc-docx` and `omnidoc-xlsx` through the git pin of ruling 40.
- Omnidoc dependency items, each merged in omnidoc before the task that needs it:
  - **O1**, before the docx export task: an `omnidoc-docx` editor that patches an existing package (keeps untouched parts and unknown XML; writes only changed parts), as `omnidoc-xlsx` `File::edit` does.
  - Any other read or write feature that the maps of section 15.2 need and omnidoc lacks becomes an item O2, O3, … in the 2d-3 plan, with the same rule.
- `ferrobase`: the HTTP routes of section 16.3, the reserved name `yjs`, the settings.
- Client: the provider, the local Yjs store in IndexedDB and SQLite, recoverable work, `useYjsDocument`.
- Tests: the write path (ack after commit, rollback rebuild), protected keys, read-only drop, chunk limits and order, awareness leave on a socket cut, compaction during constant typing, the export rules (no overwrite by a slower job, shared job), If-Match 412, replace and copy, restore as forward edits, offline creation, reconnect after server restart with offline edits (the record 9.1 test end to end), backup and restore (S2 as a test).

## 22. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`. **[hard]** marks a ruling that is hard to reverse.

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
12. Ruling: a `yjs` field holds the document id (ULID), fixed for the life of the field except an explicit replacement **[hard]** — the document identity is the point of option A (record 9) — a package that wants a new document makes a new row.
13. Ruling: a client may give the document id at insert — offline creation (2c) needs it — a client can take an id that another client wanted; that is a `conflict` as for any id.
14. Ruling: a `yjs` field has no field rule and no index — access is the row's (owner decision 7) — a package splits a document to vary access.
15. Ruling: `derived` text fields are server-written and not sent in rows **[hard]** — a large text must not go to each list; FTS refuses read rules (`search.rs:173-178`) — a client that wants the text opens the document or uses snippets.
16. Ruling: the four tables of record 9.3, with export and text state as columns of `_yjs_documents` and no fifth table **[hard]** — owner decision 4 names four tables — a later need for export history needs a migration.
17. Ruling: `_yjs_updates` holds one row for each committed batch (merged updates), not each client update **[hard]** — fewer rows and less WAL (record 9.3: 10 edits a commit gave 1.6 MB against 9.4 MB) — a client's single update cannot be found again; nothing needs it.
18. Ruling: one Yjs writer task of the app commits the batches of all rooms in one transaction — the single writer of SQLite is the bottleneck; one commit for many documents divides its cost — a refusal in one batch makes the transaction more complex (it is removed before the commit).
19. Ruling: the append transaction takes no database commit sequence and sends no `commit` frame — a batch every 20 ms for each active document would flood each socket — the Yjs tables are outside the change feed, so 2a resume and deltas do not cover them; the state vector does.
20. Ruling: the update rule is checked inside the append transaction for each distinct user of the batch, in addition to the kept result — owner decision 4 ("validate … current access") — one rule query for each user and batch.
21. Ruling: compaction by `log_bytes` with a floor and a ratio, and by `log_rows`; GC on — record 9.3; a ratio keeps a 17 MB state from compacting each 1 MiB — a document with many small deletes grows (record 9.1); `maxStateBytes` stops it.
22. Ruling: a version is a full encoded state with copies of its source, assets and export, never a `yrs::Snapshot` **[hard]** — record 9.1: snapshot encoding failed with GC on — more storage for each version.
23. Ruling: file copies (new `_files` rows on the same blob) for versions — a file has one place (`files/rows.rs:26-32`) — more `_files` rows; the trash must count rows of a hash (S2 checks it).
24. Ruling: binary header of 25 bytes (kind, 16-byte ULID, u64 seq) for all kinds **[hard]** — owner decision 5; one parser — 24 bytes of overhead on each small update.
25. Ruling: chunks of 256 KiB with a window of 8 and an ack — fits in `MAX_FRAME_BYTES`; bounds memory on both sides — a 17 MB state needs about 68 chunks and 9 round trips.
26. Ruling: large client updates only as the first update after a `state_reply` — the offline diff is the only legitimate large client update — an app that pastes a huge block must let Yjs split it (it does, by transaction).
27. Ruling: binary frames have their own bucket (100/s, burst 400); awareness over the rate is dropped, not refused — typing and cursors must not use the JSON budget — a fast client loses some cursor moves.
28. Ruling: the server keeps awareness to send synthetic leaves, and a connection may change only its own awareness ids — owner decision 5; no ghost cursors; no spoofing — a little memory for each room.
29. Ruling: read-only updates are dropped with one `read_only` error, and the client keeps them — owner decision 7; tinycld problem P4 — none known.
30. Ruling: share credentials are 3b tokens bound to a package share row; a share connection opens only its document and has no queries, calls or channels **[hard]** — owner decision 9 allows share visitors; Ferrobase has no share links (section 4) — a share page that needs row data uses a public HTTP route.
31. Ruling: the stable URL is `/api/yjs/<package>/<collection>/<record>/<field>/file` with a strong ETag; `yjs` is reserved **[hard]** — owner decision 6; core must not name a package — Drive links show a long path.
32. Ruling: PUT needs `If-Match` and refuses `*`; the check runs inside the import's commit — record 9.2 ("check external writes at commit"); owner decision 6 — a client with no ETag must GET first.
33. Ruling: a conflict copy is the package's `onConflict`; core gives only 409 and the explicit replacement — core cannot know what a copy is (a new Drive item) — a package without the handler gives only replacement.
34. Ruling: core gives built-in omnidoc converters for two documented layouts, `richText` (docx, rtf, html, md) and `sheet` (xlsx, csv), and built-in text extractors (root walks of `yrs` with no parser, and `builtin` text through omnidoc's `txt` writer); JS hooks stay for other layouts and run as 3b jobs — core cannot read a layout that it does not know; Text and Calc get fast Rust converters with no JS (record 9.2: 4.2 s in Go for the workbook) — a package with another layout writes its own converter, and a change of a documented layout is a format change.
35. Ruling: the export is current only when its input fingerprint equals the fingerprint of now; a slower job never overwrites a newer `export_seq` — record 9.2 — an input that the fingerprint misses gives a stale file; `dependsOn` must be complete.
36. Ruling: the derived text is written after 10 s of no edits and at park, with `text_seq` — record 9.4; churn of row changes — search lags by 10 s.
37. Ruling: the client local Yjs store uses the scope and deletion rules of `QueueStorage`, and survives a database id change — owner decision 9; a CRDT merge is safe where a queued write is not — none known.
38. Ruling: no new close code in protocol 8; all new refusals are frames — a refused call, channel or document must not end the other traffic of the socket — none known.
39. Ruling: `yrs` 0.28.2 is vendored in `vendor/yrs` with its own workspace — owner decision 9; the record tested that version; a local fix is possible — upgrades are manual.
40. Ruling: Ferrobase depends on omnidoc (`omnidoc`, `omnidoc-docx`, `omnidoc-xlsx`) as a git dependency on `github.com/nathanstitt/omnidoc`, pinned to main commit `7ad27e80211d028bd6afd9856107b3643bc2aec1`, moved whenever an omnidoc change is needed, and moved to the v2.0 tag or a crates.io version when one is released (the same pin as the mail spec); only `ferrobase-convert` uses it; this brings omnidoc forward from sub-project 6 for converters only — the crates are `0.0.0` and have no release, so the commit is the pin; the owner keeps omnidoc, so a vendored copy adds no control — a build needs GitHub or the cargo cache, and `cargo deny` must allow the git source.
41. Ruling: each built-in conversion and each parse of an uploaded file runs in a separate `ferrobase convert-worker` process that limits itself (memory, CPU, file size), has no network, and is killed after a wall time — omnidoc parses hostile files, has no fuzz targets in Rust yet, and has no cancellation (`SECURITY.md`; `README.md`); a crash or a hang must not stop the server; the same model as the mail package — a process start for each job and a copy of the bytes through a pipe.
42. Ruling: exports patch the native source in place: xlsx with `omnidoc-xlsx` `File::edit` now; docx with an editor that omnidoc item O1 adds first; a missing omnidoc feature is always a change in omnidoc, never a workaround in Ferrobase (owner direction) — the source keeps what the model does not hold (Calc's drawings and themes, record 9.2); omnidoc is the owner's library — the docx export task waits for O1.
43. Ruling: 2d trusts omnidoc's round-trip tests and adds no fidelity spike (owner direction) — omnidoc tests its own reader and writer (`crates/docx/tests/office_roundtrip.rs`, `crates/xlsx/src/edit/`) — a fidelity defect is found in use and fixed in omnidoc.

## 23. Error codes

New codes. "JSON" means an `error` frame with the id, or the error of a `callResult`. "Binary" means a Yjs `error` (`0x08`) or `closed` (`0x09`) frame. "HTTP" means the stable URL.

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
| `unknown_document` | Binary `closed` | No document has the id |
| `too_many_documents` | Binary `closed` | `yjs.maxDocumentsPerConnection` |
| `read_only` | Binary `error` | The connection may read and not edit; updates are dropped |
| `protected_key` | Binary `error` | The update changes a protected root key |
| `invalid_update` | Binary `error` | The update does not decode, or names an asset that the user may not attach |
| `update_too_large` | Binary `error` | Over `yjs.maxUpdateBytes` outside the first diff |
| `transfer_too_large` | Binary `error` | Over `yjs.maxTransferBytes` |
| `convert_failed` | Job error; HTTP 422 for an upload | The converter process crashed, was killed, or passed a limit (section 15.3) |
| `transfer_order` | Binary `error` | A chunk out of order, a changed header, a second transfer, or a stalled one |
| `document_too_large` | Binary `error` | The state would pass `yjs.maxStateBytes` |
| `replaced` | Binary `closed` with `replacedBy` | The document was replaced |
| `slow_client` | Binary `closed` | The client did not acknowledge chunks in time |
| `precondition_required` | HTTP 428 | PUT with no `If-Match`, or with `*` |
| `stale_revision` | HTTP 412 | `If-Match` is not the current tag |
| `import_incompatible` | HTTP 409 | The importer cannot express the file as edits |
| `no_conflict_handler` | HTTP 409 | `mode=copy` and the package has no `onConflict` |
| `rpc_name_taken`, `rpc_name_package`, `channel_name_taken`, `channel_name_package`, `yjs_field_rule`, `yjs_handlers_field` | Load or schema errors | Section 8.1, 9.1, 10.1, 15 |

Codes that keep their meaning: `not_allowed`, `not_found`, `rate_limited`, `server_busy`, `timeout`, `rejected`, `server_error`, `storage`, `invalid_message`, `offline`, `unknown_outcome`, `session_ended`.

Close codes: no new code (ruling 38). 4001 for a `hello` of protocol 7. 1009 stays for a frame over `MAX_FRAME_BYTES`.

## 24. Open risks

1. **Writer contention.** Appends, compactions, exports, text writes and row writes share one writer. S4 measures it. If p99 passes 100 ms, the fallback is a separate SQLite file for the Yjs tables, registered with `BackupParts::register` (record 9.3). That needs the owner, because it splits the transaction of row and document.
2. **Power loss.** `synchronous=NORMAL` can lose acknowledged edits on a power loss or an OS crash (`database.rs:409-416`). The client drops an update at its ack. S6 gives the cost of `FULL`. A middle path: the client keeps acknowledged updates until a later durable mark (2c section 15, "a sequence number up to which commits are on disk").
3. **Conversion speed.** The built-in omnidoc converters run in a process for each job; their time on the record 9.2 workbook is not known. A JS hook in QuickJS for a 50,000-cell workbook can be much slower than Go (4.2-4.9 s, record 9.2). A stale GET waits up to `yjs.exportWaitMs`.
4. **GC does not bound size.** Record 9.1 shows growth with many client ids. `maxStateBytes` stops a document; it does not shrink one. A shrink needs a new document (an explicit replacement), which loses offline work of old clients except as recoverable.
5. **Import fidelity.** The record proved a small ProseMirror schema only. Moved images, complex formatting and general Office fidelity are not proved (record 9.2). An import with poor fidelity gives large updates and lost intent.
6. **Rule recompute cost.** Each open document and each `row` channel adds a rule recompute after relevant commits, as live subscriptions do. Many rooms on one hot table can cost much. The bounds of 32 documents and 64 channels for each connection limit it.
7. **Memory.** 1,000 rooms of large documents plus 512 MiB of reassembly can pass the memory of a small server. The settings must be lowered there; S4 measures room memory.
8. **The append without a commit sequence.** The writer today may give each transaction a sequence. The build must add a transaction kind that takes none, without a gap or a reuse in `_seq` (2a section 7).
9. **Share credential scope.** A share connection is a new kind of identity in the hub. Each new frame kind of later parts must refuse it by default.
10. **Real WebDAV clients** (record 9.4) are not tested by 2d. The `dav` package tests If-Match with real clients.
11. **omnidoc item O1.** The docx export task waits for the docx editor in omnidoc. A delay of O1 delays docx export, not the rest of 2d-3.
12. **omnidoc on hostile input.** omnidoc has no fuzz targets in Rust yet (`SECURITY.md`). The converter process contains a crash or a hang, but a parser defect can still give a wrong document. Fuzz targets for the docx and xlsx readers are an omnidoc item to add before 2d-3 ships.

## 25. Spike results

Empty until the spike task of 2d-3 runs.
