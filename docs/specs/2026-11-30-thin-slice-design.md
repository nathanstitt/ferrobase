# Thin slice (sub-project 0.5): design

Date: 2026-11-30
Status: draft for review
Parent: `docs/specs/2026-11-30-ferrobase-design.md` (the overall design). Spike results: `spike/answers/SUMMARY.md`.

## 1. Goal

One `ferrobase` binary serves one example app from end to end, on macOS and on Linux: a browser shows a list from a query subscription, a write from one browser appears in a second browser, a TypeScript hook changes or rejects the write, and an access rule hides a row from a user who must not see it.

The slice proves that the parts of sub-projects 1, 2, 3 and 5 fit together, and it proves a Linux build, which the spike did not. It is not throwaway code: each crate is the start of its sub-project. It has only the smallest form of each part.

## 2. What the slice contains

| Part | In the slice | Sub-project that completes it |
|---|---|---|
| Storage | SQLite in WAL mode, one writer thread, reader connections | 1 |
| Migrations | SQL files of a package, applied at start, with a ledger table | 1 |
| Schema | One `schema.json` for each package, written by hand: fields and rules | 1 (TypeScript schema, migration generator) |
| Access rules | An expression tree, compiled to SQL and to an in-memory check, with a differential test | 1 |
| Change capture | The SQLite preupdate hook on the writer | 1 |
| Sync protocol | One WebSocket, JSON messages: hello, subscribe, unsubscribe, write | 2 |
| Subscriptions | A `where` tree on one collection; insert, update and delete events from the old and new row | 2 |
| Write settle | The reply carries the commit sequence number; a `commit` message marks each sequence number in the stream | 2 |
| Client | `@ferrobase/client`: a connection and a TanStack DB collection with on-demand sync | 2 |
| Server logic | One QuickJS runtime; `beforeCreate` and `beforeUpdate` hooks in TypeScript, with a time limit | 3 |
| Build | The web SPA of a One app and the server-code bundle, with Rolldown, no Node | 5 |
| Hosting | The binary serves the SPA and the WebSocket on one port | 5 |
| Linux | CI builds and tests on Linux x64, Linux arm64 and macOS arm64; a CI job builds the Hermes compiler on Linux | 5 |

## 3. Not in the slice

- Auth. The `hello` message carries a user id that the server does not verify. The server refuses to start in this mode unless the flag `--insecure-dev-auth` is given.
- Field rules, validation beyond field types, rules that read other tables (`exists`).
- `orderBy`, `limit`, cursors and gap fill in subscriptions. Reconnect with a diff: the client subscribes again and gets a new snapshot.
- RPC, channels, Yjs, files, email, jobs, FTS, push.
- The runtime pool, async hooks, "after" hooks, routes, listeners.
- The package system: the example app's one package is read from the app directory at start.
- Native bundles, Hermes bytecode in the build, OTA, styling (the example app uses plain `StyleSheet`), React Compiler, dev mode.
- The admin API, the CLI beyond `serve` and `build`, MCP.
- TLS.

## 4. Repository layout

```
Cargo.toml                    # workspace
rust-toolchain.toml           # 1.100.1
crates/
    ferrobase-data/           # expression tree, schema, database, migrations, record writes, change feed
    ferrobase-js/             # QuickJS runtime and hooks
    ferrobase-sync/           # protocol types, subscription matching, WebSocket server
    ferrobase-build/          # web SPA build and server-code bundle
    ferrobase/                # the binary: CLI, HTTP server, start-up
client/                       # @ferrobase/client (TypeScript)
example/                      # the example One app
    package.json, vite.config.ts, app/
    packages/notes/           # the one package
        schema.json
        migrations/0001_notes.sql
        server.ts             # hooks
e2e/                          # Playwright tests against the binary
.github/workflows/ci.yml
spike/                        # sub-project 0, unchanged
```

Crate boundaries: `ferrobase-data` knows nothing about the network or JS. `ferrobase-js` knows nothing about SQLite. `ferrobase-sync` uses `ferrobase-data` and takes hooks as a trait object. `ferrobase-build` is independent of the three. The binary connects them.

## 5. Data

### Schema file

```json
{
    "collections": {
        "notes": {
            "fields": { "id": "text", "title": "text", "private": "bool", "owner": "text" },
            "rules": {
                "read": { "or": [{ "eq": [{ "field": "private" }, { "value": false }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
            }
        }
    }
}
```

- Field types: `text`, `int`, `real`, `bool`. Each collection has a `text` primary key `id`, made by the client.
- Each collection's table has one column that is not a field: `_version` (integer, +1 on each write). The package's migration declares it (`_version INTEGER NOT NULL DEFAULT 1`); the server does not add it. (Later, spec 2b section 11.4: an insert of an id that the server remembers as deleted starts above the deleted row's version.)
- A rule that is absent denies the operation.
- At start, after the migrations, the server checks each collection of the schema: it must have a table, a column for each field, and `_version`. If one is missing, the server stops with an error that names the collection and the column.

### Expression tree

| Node | JSON | Meaning |
|---|---|---|
| Field | `{ "field": "title" }` | A column of the row |
| User | `{ "user": "id" }` | A value of the calling user |
| Value | `{ "value": 1 }` | A literal: string, number, boolean or null |
| Compare | `{ "eq": [a, b] }`, `ne`, `lt`, `lte`, `gt`, `gte` | Comparison |
| Logic | `{ "and": [..] }`, `{ "or": [..] }`, `{ "not": x }` | Logic |

- The same tree is a rule and a subscription filter. A filter cannot use `user`.
- `to_sql` gives SQL text with `?` placeholders and a list of bound values. No value goes into SQL text.
- `eval` checks a row in memory.
- Parity rules, so that SQLite and the in-memory check agree:
  - `eq` and `ne` are null-safe: null is equal to null and to nothing else (SQL `IS` and `IS NOT`).
  - `lt`, `lte`, `gt`, `gte` with null on either side are false.
  - Operands of different kinds (text against number) are never equal and never ordered. SQL text carries a `typeof` guard for this, because SQLite would convert a number to text for a text column.
  - An integer and a real compare as numbers. A boolean is 0 or 1.
  - Text compares by bytes (SQLite's `BINARY` collation).
  - Each comparison gives true or false, never SQL `NULL`.
- A differential test makes random trees and random rows, and compares `eval` with the SQLite result.

### Writes and the change feed

- All writes go through one writer thread. A write is a batch of operations in one transaction.
- For each operation, in this order: the rule for the operation (create: on the new row; update: on the old row and on the new row; delete: on the old row), the type check, the hook, then the SQL statement.
- The preupdate hook records each changed row (old and new). At commit, the writer gives the batch the next sequence number and sends the changes, in order, to the change feed.
- A failed operation rolls back the whole batch. The sequence number does not move.

## 6. Sync protocol

> Note: part 2a changes this protocol: a protocol version in `hello`, `resume` and `ready.session`, ordered subscriptions (`orderBy`, `limit`, `until`), `since` and the `delta` message, write keys, `ping` and `pong`, and connection limits. See [spec 2a, section 5](2026-12-02-sync-2a-queries-reconnect-design.md#5-wire-protocol). This section describes the protocol of the thin slice.

JSON text frames on one WebSocket at `/ws`.

Client to server:

| Message | Fields |
|---|---|
| `hello` | `userId` |
| `sub` | `id`, `collection`, `where` (a tree, or null) |
| `unsub` | `id` |
| `write` | `id`, `ops`: each `{ "op": "insert", "collection", "row" }`, `{ "op": "update", "collection", "id", "set" }` or `{ "op": "delete", "collection", "id" }` |

Server to client:

| Message | Fields |
|---|---|
| `ready` | `seq` (the current sequence number) |
| `snapshot` | `sub`, `rows`, `seq` |
| `change` | `sub`, `seq`, `event` (`insert`, `update`, `delete`), `row` (for insert and update), `id` (for delete) |
| `commit` | `seq`. Sent to each connection after the changes of that commit, also when the connection got no change |
| `writeResult` | `id`, `ok`, `seq` (when ok), `error` `{ code, message }` (when not ok) |
| `error` | `code`, `message`, `id` (the message that failed, if any) |

Error codes: `invalid_message`, `not_ready`, `unknown_user`, `unknown_collection`, `invalid_expression`, `rule_denied`, `invalid_row`, `hook_rejected`, `hook_timeout`, `not_found`, `conflict`, `storage`, `too_many_rows`, `too_many_subscriptions`. `too_many_rows` is an `error` with a subscription's id: a subscription to a collection whose read rule has `exists` has more than 10 000 rows, so the server refuses it or ends it (data core 1b). `too_many_subscriptions` is an `error` with a `sub`'s id: the connection holds 100 live subscriptions already, so the server refuses that `sub` and changes nothing else; an `unsub` frees a slot. Part 2a adds the server codes `unsupported_protocol`, `invalid_order`, `key_reused`, `rate_limited` and `too_many_connections`, and the client code `unsupported_order` ([spec 2a, section 13](2026-12-02-sync-2a-queries-reconnect-design.md#13-error-codes-and-close-codes)). The client adds codes of its own:

| Code | Meaning |
|---|---|
| `offline` | A write while the connection is closed, or a write that was not sent when the connection closed |
| `unknown_outcome` | A write that was sent and had no `writeResult` when the connection closed. The server may or may not have stored it |
| `handler_failed` | A subscription handler of the app threw. The client reports it and continues |
| `unsupported_expression` | A `where` that the client cannot translate to a tree |
| `kind_mismatch` | A `where` of a live query that compares values of two kinds (text, number, boolean). TanStack DB and the server do not agree on such a comparison, so the client does not send it (added 2026-12-06; README, "Kinds") |
| `invalid_row` | Also from the client: a row value that is not a string, a finite number, a boolean or null. The client does not send that write |

- A `hello` with a user id that is not in `users` gets an `error` with `unknown_user`; the connection stays open and not ready. A second `hello` on a ready connection gets `invalid_message`.
- A `write` frame that does not parse, but has a string `id`, gets a `writeResult` with `ok: false`: `invalid_row` when a row value is not a scalar, else `invalid_message`. Another frame that does not parse gets an `error` with `invalid_message`, and with the frame's `id` when it has a string `id`. A frame or a write operation with a key that its message does not have does not parse.
- A `sub` whose `where` does not parse as a filter tree gets an `error` with `invalid_expression` and the sub's id (data core 1b; it was `invalid_message`).
- A subscription sees a row if the `read` rule and its `where` both match.
- For each changed row and each subscription on that collection, the server checks the old row and the new row: no→yes is `insert`, yes→yes is `update`, yes→no is `delete`.
- Ordering: a `snapshot` carries the sequence number at which it was read. The server sends no `change` to a subscription for a sequence number at or below its snapshot's.
- A write settles on the client when a `commit` with a sequence number at or above the `writeResult`'s arrives.
- The server holds at most 1024 commits for each connection. When a connection does not read and falls further behind, the server closes it and the writes continue; the client reconnects and gets new snapshots.

## 7. Client

`@ferrobase/client`:

- `connect({ url, userId })` gives a connection that sends `hello`, reconnects, and subscribes again after a reconnect.
- `ferrobaseCollection({ connection, collection, getKey })` gives TanStack DB collection options with on-demand sync: each `loadSubset` becomes a `sub`; insert, update and delete handlers send a `write` and resolve when the write is settled.
- When the server answers `hello` with `unknown_user`, the client rejects every pending write and subscription load with that code, reports it once, closes, and does not reconnect. Later writes reject with `unknown_user`.
- A rejected write throws an error with the server's `code` and `message`; TanStack DB then reverts the optimistic change.
- When the connection closes, each pending write ends in one of three ways:
  - The server committed it (a `writeResult` with `ok: true` came): it resolves after the reconnect, when the new snapshots are in.
  - It was sent and no `writeResult` came: it rejects with `unknown_outcome`.
  - It was not sent: it rejects with `offline`.

## 8. Server logic

`example/packages/notes/server.ts`:

```ts
import { defineHooks } from 'ferrobase:server'

export default defineHooks({
    notes: {
        beforeCreate(row) {
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
```

- The build bundles the file into one script. `ferrobase:server` is a module that the build supplies.
- A hook is a synchronous function: it gets the row (for update: the new row and the old row) and returns the row to store, or throws to reject.
- The rule for the operation runs before the hook, on the row that the client sent. The hook's result is stored with a type check and no second rule check: a hook is full-trust server code.
- A hook runs inside the write transaction, on the writer thread. Its time limit is 100 ms, enforced by the QuickJS interrupt handler. A hook that passes the limit fails the write with `hook_timeout`.
- The runtime has no `fetch`, timers or other globals in the slice; only `console.log`, which writes to the server log.

## 9. Build and hosting

- `ferrobase build --app <dir> --out <dir>` builds the web SPA and the server bundle. It loads the server bundle once to check it, as `serve` does, and does not write it to `<dir>`. `ferrobase serve --app <dir> --data <dir> --port <n> --insecure-dev-auth` builds both, applies migrations, and serves.
- `serve` locks the data directory (an OS lock on `<data>/lock`) before it reads or writes anything there. A second `serve` with the same `--data` stops with an error that names the directory. The lock ends with the process.
- An import that does not resolve fails the build, in the web SPA and in the server bundle. A missing export fails the server bundle. In the web SPA, a missing export fails the build when app code imports it; when a dependency (`node_modules`) imports it, it is a warning and the import is `undefined`.
- The WebSocket at `/ws` refuses an upgrade with an `Origin` header whose host is not `localhost`, `127.0.0.1` or `[::1]`. Browsers do not apply the same-origin policy to WebSockets, and the slice has no auth.
- The web build is the spike's web build (`spike/crates/spike-build/src/web.rs`), moved into `ferrobase-build` and cleaned: the One entry with the route map, platform file resolution, the `react-native-web` alias, env defines, One's server-code removal, assets with absolute URLs, one `index.html`.
- The server serves the built files, falls back to `index.html` for a path with no file extension, and answers 404 for a missing file.
- No Node, Bun or Deno runs in `ferrobase build` or `ferrobase serve`. The example app's `node_modules` is installed with pnpm before the build; the dependency store in Rust is sub-project 4.

## 10. Example app

A One app with one screen:

- A list of notes from a live query (`useLiveQuery`) on the `notes` collection.
- A form with a title input, a "private" switch and an "Add" button.
- A delete button on each of the user's own notes.
- An error text for a rejected write.
- The user id comes from the URL query (`?user=alice`); it is the slice's stand-in for auth.

## 11. Testing

- **Rust unit tests** in each crate.
- **Differential test** of the expression tree against SQLite (`proptest`).
- **Protocol tests** in `ferrobase-sync`: a WebSocket client in Rust against the real server with a temporary database.
- **Client tests** (`vitest`): the TanStack DB collection against a real `ferrobase` process.
- **End-to-end** (`e2e/`, Playwright, two browser contexts):
  1. A note that Alice adds appears on Bob's page with no reload.
  2. A private note of Alice does not appear on Bob's page; when Alice makes it public, it appears; when she makes it private again, it leaves.
  3. A note with an empty title is rejected: the error shows, and the optimistic row leaves Alice's list.
  4. The title is stored trimmed.
  5. Bob cannot delete Alice's note (the protocol test covers the rule; the UI has no button).
- **No-Node check**: the e2e start script runs `ferrobase serve` with a `PATH` that has no Node, Bun, Deno, npm or pnpm.
- **CI** (GitHub Actions): Linux x64, Linux arm64 and macOS arm64 run the Rust tests, build the release binary, and run the client tests and the e2e tests. One more job builds the Hermes compiler from source on Linux x64 and Linux arm64 and compiles a small JS file to bytecode version 99.

## 12. Decisions made in this spec

These were not in the overall design. Each one is for the slice and can change in its sub-project.

| Topic | Decision | Reason |
|---|---|---|
| HTTP and WebSocket | `axum` on `tokio` | The common choice; Rolldown already needs `tokio` |
| SQLite binding | `rusqlite` with the bundled SQLite and the preupdate-hook feature | The preupdate hook needs a compile flag that a system SQLite may not have |
| Wire format | JSON text frames | Easy to read in tests and for an agent; a binary format can come with sub-project 2. Part 2a keeps JSON: the tests, the logs and an agent read the frames, and no measurement shows that the encoding costs more than the queries. A later part measures frame sizes and CPU first (spec 2a, section 14) |
| Schema in the slice | `schema.json` written by hand | The TypeScript schema and the migration generator are sub-project 1 |
| Hooks | Synchronous | Async hooks need the runtime's promise loop inside the writer; it is sub-project 3's first design question |
| JS style | 4-space indent, single quotes, no semicolons | The same as tinycld |
| CI | GitHub Actions | It has Linux arm64 runners. The repository has no remote yet; the workflow file is written and is first run when a remote exists |

## 13. Open risks

- **Linux.** The spike has no Linux evidence. If a C or C++ dependency (QuickJS, SQLite, Rolldown's dependencies) does not build on Linux arm64, the slice stops at its first task.
- **The preupdate hook** runs inside SQLite's write path. The slice only copies values there. A slow copy for a large batch is a measurement for sub-project 1.
- **One hook runtime on the writer thread** blocks all writes for up to 100 ms per hook call. This is the overall design's choice; the slice measures the cost of an empty hook.
- **TanStack DB's on-demand API** is new. If it cannot express "resolve when the stream reaches sequence number N", the settle rule changes.
