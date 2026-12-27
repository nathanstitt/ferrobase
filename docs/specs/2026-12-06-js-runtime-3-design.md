# JS runtime and primitives (sub-project 3), and its part 3a: design

Date: 2026-12-06
Status: accepted by the owner on 2026-12-06, with the changes that section 18 records. The pool model is decided: the hybrid with a runtime for each call on the shared threads (section 7.8, decided by the owner on 2026-12-07; the first decision of that day, a context for each call, was replaced after the facts of the job queue). The rule of the writer and the disk is decided on the same day (section 8.10). Section 18.1 lists each decision of that day, with a mark that tells an owner's decision from a ruling. Part 3b is built (2026-12-13): section 22 has its rulings and the changes that its fix rounds made.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 6. Builds on the data core (parts 1a and 1b, `crates/ferrobase-data`), on the sync server (parts 2a and 2b, `crates/ferrobase-sync`), on the production web build (part 5a, `crates/ferrobase-build`) and on the thin slice's hook runtime (`crates/ferrobase-js`). Part 3a is built after the null logic work (`docs/specs/2026-12-04-null-three-valued-logic-design.md` on the branch `null-logic`), which takes protocol version 5 and `formatVersion` 4 of the compiled schema. Part 3a takes protocol version 6 (section 14.2) and does not change the format of the compiled schema.

This spec has two jobs. Section 2 gives the shape of the three parts of sub-project 3. The other sections are the full design of part 3a.

## 1. Goal

Package server code is TypeScript that runs in QuickJS sandboxes inside the server. Part 3a gives that code a place to live, a runtime pool to run in, limits, a database primitive, record hooks, jobs and a log.

After part 3a, an app can do these things in `<app>/server/`:

- change or reject a write inside its transaction (fill a secret, compute a field, refuse to remove the last owner, allocate a number);
- reject a request by the identity of the caller, before the transaction starts;
- write a filter with the builder functions of client code (`eq(note.owner, id)`);
- do work one time at the end of a transaction (restate a journal entry after many line changes);
- do slow work after the commit, or in a job that survives a restart;
- read and write records with full authority, or with the rules of a given user, through one API.

The size of the need comes from a survey of the app that will move to Ferrobase (8 packages, about 200,000 lines of Go server code): in-transaction hooks that change or reject a write are in 6 of 8 packages (one has 73); record reads and writes are in 8 of 8; after hooks that start a job are in 7 of 8; raw SQL with aggregates, window functions or a recursive CTE is in 5 of 8; explicit transactions are in 5 of 8; commit-time hooks are in 2 of 8; guards by caller identity are in 5 of 8.

## 2. The parts of sub-project 3

Each part has its own spec, plan and build.

| Part | Contents | Depends on |
|---|---|---|
| 3a | Runtime pool, the server bundle, limits, the database primitive, record hooks (`guard`, `before`, `beforeCommit`, `after`), jobs, `log` (this document) | 1b, 5a |
| 3b | **Built** (section 22). HTTP routes (also public routes with a token or a one-time code, upload and download), `fetch` and a subset of the WinterTC globals (byte streams, `DecompressionStream`, `FormData`, `File`, `WebSocket`, `EventSource`, `navigator` and `performance` are deferred; ruling 15; `WritableStream`, `TransformStream` and `CompressionStream` were added on 2026-12-25), KV, cron, the test harness, and the TypeScript data step of a migration | 3a; 1c for the caller of a route; 1e for files |
| 3c | Registries and listeners | 3a, 3b |

These stay where they are: RPC, channels and Yjs in part 2d; files, email and push in part 1e; MIME, images and the omnidoc port in sub-project 6.

### 2.1 The shape of 3a

One directory of server code is bundled by `ferrobase build`. `serve` loads the bundle into a pool of QuickJS runtimes of two kinds: write runtimes for the hooks of a write, and a runtime of its own for each other call, many of them on each shared thread. The entry file registers hooks and jobs at load time. The data core calls the hooks from its write path. Server code calls the database through `db`. Sections 5 to 16 have the details.

### 2.2 The shape of 3b

- **Routes.** A route is registered at load time (`routes.get(path, fn)` and the other methods), under `/api/<package>/`. A signed-in caller is required by default. A public route says so in its registration (`{ public: true }`). In a route, `ctx.db` is `db.as(caller)`, and full authority has the longer name `ctx.admin.db`, so that the easy path is the safe path. A helper for one-time codes and signed tokens comes with public routes. Upload and download are streams in a route.
- **Globals.** A subset of the WinterTC minimum common API (the owner accepted it on 2026-12-12; section 22, rulings 15 and 16): `fetch`, `Request`, `Response`, `Headers`, `ReadableStream`, `Blob`, `AbortController`, `AbortSignal`, `Event`, `EventTarget`, `DOMException`, `URL`, `URLSearchParams`, the timers, `structuredClone`, `atob`, `btoa` and `crypto.subtle` (digests, HMAC, AES-GCM, Ed25519). `WritableStream`, `TransformStream` and `CompressionStream` were added on 2026-12-25. Deferred, and each one an addition later: byte streams, `DecompressionStream`, `FormData`, `File`, `WebSocket`, `EventSource`, `navigator`, `performance`, and the `crypto.subtle` algorithms RSA and ECDSA. In 3a, `fetch` and the timers exist and always throw (section 6.7).
- **KV**, and **cron** (a schedule that enqueues a job of 3a).
- **The test harness.** vitest. The harness starts the server as a child process of the test (`ferrobase test-server`) with a temporary database and the app's server bundle: a Rust binary cannot run in the process of Node without a Node add-on (section 22, ruling 25). The test acts as a client. Helpers wait on events (`await jobs.idle()`, `await hooks.settled()`), never on time. Hook code runs in QuickJS as in production. Part 3a builds the two events in Rust (section 7.7 and 11.6); part 3b gives them to vitest.

### 2.3 The shape of 3c

- **Registries.** The core declares named extension points (search sources, quota, offboard, audit, OAuth scopes). Server code registers an implementation at load time, with the same rule as hooks: no registration after the load.
- **Listeners.** A package asks for a TCP/TLS port. Rust accepts, does TLS and splits frames. JS handles each command as one call on the pool.

## 3. Not in part 3a

- Routes, `fetch`, timers, KV, cron, the vitest harness (3b). Registries and listeners (3c).
- The package system. There is one server directory (section 5.1). Sub-project 4 loads many directories with the same loader.
- Rebuild on a file change (part 5d). Part 3a swaps the pool only when it is told (section 7.6).
- Delivery of log events to Sentry and to SQLite (part 1e).
- The TypeScript data step of a migration. The overall design gives it to sub-project 3; it needs only the database primitive, and it is built in part 3b (section 22, ruling 2).
- `expand` and aggregates in `db.find`. Full authority has raw SQL for them. Part 3b adds them for `db.as(user)` and for full authority, because a route cannot use raw SQL (section 22, ruling 3).
- Auth. The caller of a write is the user of the connection, as today (`dev_users`); part 1c changes where it comes from, not what a hook sees.
- A graceful stop of the calls. A stop does not wait for a job or an `after` run; section 11.5 says what jobs do then. The writer stops in order (section 8.10).
- A debugger. The overall design has none in v1.
- A change of the names of the spans that exist today (section 12.5).
- **Later: a memory limit that counts the arenas of QuickJS** (the owner accepted the known limit on 2026-12-11; section 7.4 and risk 14 of section 21 say what it is). Two ways to close it:
  - (a) A counting allocator: Ferrobase gives QuickJS its own allocator functions, and they count the real size of each block, the small-block arenas included. It needs an `unsafe` waiver, because the allocator functions of QuickJS are `unsafe extern "C"`.
  - (b) A patched `rquickjs-sys`: a change in the QuickJS build that counts the arenas in its own limit. It needs a fork of the crate, which the project must keep up to date.

## 4. The decisions of the owner

These decisions are binding. Each one names the section that designs its details. Rows 2, 4, 5, 7 and 15 hold the owner's answers of 2026-12-06 to section 18. Rows 12, 13 and 15 also hold the owner's decision of 2026-12-07 for the pool model (section 7.8).

| # | Decision | Section |
|---|---|---|
| 1 | Until the package system exists, server code is one directory of the app, `<app>/server/`, with one entry file, treated as one package | 5.1 |
| 2 | The server bundle accepts npm modules that are pure JavaScript, through the Rolldown pipeline of part 5a. A module that needs a Node built-in or a native addon is a build error that names the module. A package that has an install script and no native addon gets a warning. No Node polyfills | 5.3 |
| 3 | Server code is TypeScript. The build removes types and does no type check. Types for hooks and primitives come from the schema file, as the client types do | 5.2, 6.9 |
| 4 | A `before` hook runs inside the write transaction and holds the single writer. It gets only the database primitive on that transaction, plus pure computation; `fetch`, timers and every other primitive throw there. It can change or reject the write. Limit: 100 ms by default for the `before` hooks of one record. It has the caller when the write comes from a client | 8, 9.2 |
| 5 | Server code has full authority. Security checks are very easy to call: `db.as(user)`, `can(user, operation, collection, record)`, `authorize(user, operation, collection, record)`, all on the rule engine of client writes and queries. In a route, `ctx.db` is `db.as(caller)` and full authority is `ctx.admin.db`. In hooks and jobs, `db` has full authority. Validation runs on record writes. A filter is written with the builder functions of client code. Raw SQL skips hooks and validation and still feeds subscriptions and FTS | 6.5, 6.6, 6.10, 10, 15 |
| 6 | A `guard` hook, for a collection and an operation: it runs before the write transaction starts; it gets the caller, the new values and the old record; it can only allow or reject. It runs for client writes and for writes through `db.as(user)`, not for full-authority writes | 9.1 |
| 7 | A `beforeCommit` hook for a collection: one time at the end of a transaction, inside it; it gets the list of that collection's changes; it can write and can reject the whole transaction; the restrictions of a `before` hook, and its own limit of 100 ms for each collection | 9.3 |
| 8 | Rejection is `throw reject(code, message, { field })`. The client gets it in the shape of a validation error. Every other thrown error is a server error: the write rolls back, the client gets a general message, the full error goes to the log | 6.7, 14 |
| 9 | The entry file registers hooks, guards, routes and jobs with calls at load time. No registration after the load. The server refuses a bundle that names a collection that does not exist | 6.1, 7.2 |
| 10 | Hooks on one collection and operation run in registration order; each sees the changes of the one before; the first rejection stops the rest | 9.5 |
| 11 | `after` hooks run after the commit. The client's write gets its answer at the commit. A throw or a time-out: the write stays, the error is logged, no retry. A run that the server did not start before a stop is lost | 9.4 |
| 12 | `jobs.enqueue(name, payload, { delay, key })`, JSON payload. An enqueue inside a transaction is part of it. At least one run; retries with a growing delay up to a limit (default 5), then failed and logged. `key` removes duplicates while the first waits. A core table, survives a restart. Jobs run on the shared threads with a limit on the jobs at one time (default: 4 for each shared thread). No order guarantee | 11 |
| 13 | `db.transaction(callback)` in a route, job or after hook holds the single writer: only database calls on `tx` and pure computation; limit 1 s by default. The callback runs in the runtime of its call, on a shared thread. The hooks of its writes run on a write runtime. A loop of another call on that shared thread can end the transaction with a time-out | 6.4, 8.5 |
| 14 | Raw SQL only with full authority; `db.as(user).sql` throws | 6.5 |
| 15 | Limits, each one a setting: the `before` hooks of one record 100 ms; the `beforeCommit` hooks of one collection 100 ms; the guards of one op 100 ms; all hooks of one transaction 5 s; after hook, route and job step 10 s; 128 MiB for each write runtime (a write runtime that reaches its limit is recreated) and 16 MiB for the runtime of each call on a shared thread (a call that reaches it ends alone); 2 GiB as the total for one shared thread, which gives at most 102 calls at one time on it (updated 2026-12-26, G125: the limit of a call is the loaded size plus the call memory of 16 MiB; a place is the loaded size plus the growth cap, a quarter of the call memory, plus the call memory); the write runtimes are the CPU cores less the shared threads, at least 2; the shared threads are a quarter of the CPU cores, at least 1; JS of one call on a shared thread runs 1 s at most with no `await`; hook depth 8 | 7.1, 7.4, 8.7, 13 |
| 16 | The server bundle is an output of `ferrobase build`, in the same output directory and under the same build id as the web build. `serve` loads it at start; a new build swaps the pool with no restart | 5.4, 7.6 |
| 17 | Logging uses `tracing`, in the conventions of the omnidoc Rust port. The JS API is `log.debug/info/warn/error(context, message, extra)`. Stack traces are mapped to the TypeScript source. Sentry waits for part 1e | 12 |
| 18 | Tests of server code (3b): vitest, a server in-process, waits on events | 2.2 |
| 19 | Routes (3b): a signed-in caller by default; `{ public: true }`; a helper for one-time codes and signed tokens | 2.2 |

## 5. Server code and the server bundle

### 5.1 The directory

- Server code is the directory `<app>/server/`. Its entry file is `<app>/server/index.ts`. An app with no such file has no server code: the pool then loads an empty bundle.
- The directory is one package. Its name in logs and errors is `app`.
- The entry file can import other files of the app and npm modules. The read rule of part 5a (`crates/ferrobase-build/src/sources.rs`) applies to each file.
- Server code names a collection by its client address: `<package>/<collection>`, or `<collection>` for a core collection (`notes/notes`, `users`).
- **This replaces the thin slice's layout.** `packages/<name>/server.ts`, `defineHooks` and the table `globalThis.__ferrobaseHooks` are removed. `example/packages/notes/server.ts` moves to `example/server/index.ts`.
- The web build's guard changes with it: a web module must not import a file under `<app>/server/` (by canonical path) or the module `ferrobase:server`. `is_server_code` and `package_roots` in `crates/ferrobase-build/src/server_bundle.rs` change to that rule; the error code stays.

### 5.2 TypeScript

Oxc inside Rolldown removes the types, as today (`only_remove_type_imports`: an unused value import stays, so a wrong path in it is an error). The build does no type check. `tsc` in the app project checks the types (section 6.9).

### 5.3 npm modules

- The bundle resolves a bare import from `<app>/node_modules`, with the conditions `import` and `default`, the main fields `module` and `main`, and Rolldown's CommonJS support. The platform is neutral, as today.
- `process.env.NODE_ENV` is defined as `production`. Nothing else of `process` exists.
- "A package of the server bundle" is an npm package of which one module or more is in the bundle. The build reads its `package.json` and its directory (without its own `node_modules`).
- Two cases are build errors. Each names the npm package and the file of the app that reaches it (the first import chain):

| Code | Case | How the build finds it |
|---|---|---|
| `server_node_builtin` | Bundled code imports a Node built-in | The specifier of an `import` or a `require()` starts with `node:`, or is in the fixed list of Node's built-in names, and no file of `node_modules` has that name |
| `server_native_addon` | A package of the server bundle has a native addon | One of the five checks below. The error names the check |

- The checks for a native addon, on each package of the server bundle:
  1. bundled code imports a file whose name ends in `.node`;
  2. the directory of the package holds a file whose name ends in `.node`;
  3. the package root holds a `binding.gyp`;
  4. its `package.json` has `"gypfile": true`;
  5. its `dependencies` or `optionalDependencies` name a loader or a builder of native addons. The list is fixed, in one constant: `node-gyp-build`, `node-gyp-build-optional-packages`, `prebuild-install`, `node-pre-gyp`, `@mapbox/node-pre-gyp`, `node-gyp`, `cmake-js`, `bindings`, `node-addon-api`, `nan`.
- **An install script is a warning, not an error.** A package of the server bundle whose `package.json` has `scripts.preinstall`, `scripts.install` or `scripts.postinstall`, and that passes the five checks, gets the warning `server_install_script`. The warning names the package, the script and the text of the script, and says: "Ferrobase did not run this script. If the package needs the result of the script, it does not work on the server." The build continues. The build runs no install script (part 5a). A package with an install script and a native addon gets only the error.
- A missing export and an unresolved import are errors, in app code and in `node_modules` (as today for the server bundle).
- There are no Node polyfills and no shims.
- The module `ferrobase:server` is not in the bundle. The bundle keeps the import, and the runtime supplies the module (section 7.2).

### 5.4 The output

`ferrobase build` writes the server bundle into the output directory of the web build:

```
<out>/
    index.html, assets/, public files, build.json     (part 5a)
    server/
        index.js          one ES module, not minified, no code splitting
        index.js.map      its source map, with no `sourcesContent`
```

- `build.json` gets `formatVersion` 2 and a new key: `"server": { "entry": "server/index.js", "map": "server/index.js.map", "files": { "<path>": { "bytes", "sha256" } } }`. An app with no server code gets the same two files, from an empty entry.
- `files` (the list that the static handler serves) does not hold the server files. The handler serves only `files`, so the server code and its map are never served.
- `buildId` covers the server files too: the hash takes the path and the SHA-256 of each file of `files` and of `server.files`. One build id names the client code and the server code that go together.
- The bundle has the same bytes on each machine: paths in the bundle and in the map are relative to the app, the order is fixed, and there is no time in it. The CI check of part 5a that compares build ids between the three targets covers it.
- `read_manifest` verifies the server files as it verifies the web files. A version 1 manifest is refused with the manifest error (there is no reader of the old format).
- `ferrobase build` still loads the bundle one time to check it (section 7.2), as `build_command.rs` does today for the hook bundle.

### 5.5 `serve`

- `serve` with no `--prebuilt` builds the web output and the server bundle into `<data>/build` (today `<data>/web`) and loads both from there.
- `serve --prebuilt <dir>` loads the server bundle from that directory and builds no server code. `--app` is still required: the schema and the migrations come from the app.
- The functions that change: `build_server` in `crates/ferrobase/src/lib.rs` goes (the bundle is part of the build output); `load_web` becomes `load_build` and returns the site, the build id and the server bundle; `ferrobase_build::build_server_bundle` writes its two files into the staging directory of `build_web`, before the output swap.

## 6. The API of `ferrobase:server`

The module has eight exports: `hooks`, `jobs`, `db`, `can`, `authorize`, `reject`, `log`, `newId`. Part 3b adds `routes`, `kv`, `cron`, `tokens` and `codes` (section 22). The builder functions of a filter are not in this module: they come from `@ferrobase/client/filter` (section 6.10).

### 6.1 Registration

```ts
import { hooks, jobs } from 'ferrobase:server'

hooks.guard('mail/messages', 'create', fn)
hooks.before('boards/cards', 'create', fn)
hooks.beforeCommit('books/lines', fn)
hooks.after('drive/items', 'update', fn)
jobs.define('send-notice', fn)
jobs.define('import-step', fn, { attempts: 3 })
```

- The operation is `'create'`, `'update'` or `'delete'`.
- These calls work only while the entry module loads. A later call throws `unavailable_here`.
- At load, no primitive works: `db`, `can`, `authorize` and `jobs.enqueue` throw `unavailable_here`. So the load has the same result on each runtime.
- The server refuses the bundle when a registration names a collection that the schema does not have, an operation that does not exist, a function that is not a function, or a job name twice. The error names the collection or the job, and the source line of the call.
- Several hooks for one collection and operation are permitted (section 9.5).

### 6.2 A record

A record is a plain object with the fields of the schema as JavaScript values, as a hook sees a row today: an `int` and a `date` are numbers (safe integers), a `bool` is a boolean, a `json` field is the value that it holds, a relation is the id text. It has `id`, and a record that the database returned has `_version` (read-only; a write ignores it).

### 6.3 Reads and record writes

```ts
import { and, eq } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'

const note = fields['notes/notes']

const one   = await db.get('notes/notes', id)                 // the record, or null
const notes = await db.find('notes/notes', {
    where: and(eq(note.owner, user.id), eq(note.private, false)),
    orderBy: [{ field: 'title', direction: 'asc' }],
    limit: 50,
})
const made  = await db.create('notes/notes', { title: 'Milk', private: false, owner: user.id })
const next  = await db.update('notes/notes', id, { title: 'Bread' })
await db.delete('notes/notes', id)
await db.batch([
    { create: 'notes/notes', record: { title: 'A', private: false, owner: user.id } },
    { update: 'notes/notes', id, set: { private: true } },
    { delete: 'notes/authors', id: authorId },
])
```

- **The query shape is the client's.** `where` is a filter that the builder functions of client code make (section 6.10). The builder's result becomes the filter tree in the public spelling of the 2b revised spec (section 5): the same JSON that a `sub` frame carries. `where` also accepts that JSON. `orderBy` has 1 to 3 terms and `limit` is a row count, as in a `sub`. The server parses them with the same code as a `sub` (`ferrobase_data::Expr`, `OrderTerm`), so a value is always a bound parameter.
- `db.find` returns at most 10,000 records (`too_many_rows` above that). A larger read uses pages: order by `id`, and `where: gt(note.id, last)`.
- `db.create` fills `id` with `newId()` when the record has none, and returns the stored record (with defaults and hook changes). `db.update` returns the stored record. A missing record is the error `not_found`. For `db.as(user)`, a record that the user cannot read is also `not_found` (section 6.6).
- `db.batch` runs its operations in one transaction, in order, as a client's `write` frame does. It returns nothing and reads no record back.
- `db.create` and `db.update` with `{ record: false }` read and give no record. A committed write whose record does not fit in the call gives `written_not_sent` (README "What a write of server code gives back").
- Each record write runs the validation and the hooks of section 9. A write outside `db.transaction` is its own transaction.
- A value that is not valid for the schema is the error `invalid_row`, with `field` when one field is at fault.

### 6.4 Transactions

```ts
const number = await db.transaction(async (tx) => {
    const [row] = await tx.sql<{ next: number }>`
        UPDATE boards_projects SET next_card = next_card + 1 WHERE id = ${projectId} RETURNING next_card - 1 AS next`
    await tx.update('boards/cards', cardId, { number: row.next })
    return row.next
})
```

- `tx` has the API of `db` without `transaction`. `tx.as(user)` works.
- The callback's result is the result of `db.transaction`. A throw rolls the transaction back and is thrown again.
- While the transaction is open, the call holds the single writer. Only calls on `tx`, `jobs.enqueue`, `kv` (part 3b: a KV call joins the transaction), `can`, `authorize`, `log`, `reject`, `newId`, the builder functions of a filter and pure computation work. The global `db`, `fetch` and the timers throw `unavailable_here` (section 8.6). In part 3b the same holds for each side request of the call, except `cancel`: a timer, a `fetch`, a read or a write of a body, and the answer of a route are all refused with `unavailable_here` while the transaction is open, because each one waits on the network or on a peer while the call holds the single writer (section 22, ruling 34). A route that must stream reads or writes the body before or after the transaction.
- The limit is 1 s from the start of the transaction to its commit (section 13). The hooks of the writes on `tx` also have the hook limits; section 8.7 says how the two relate.
- A `before`, `beforeCommit` or `after` hook and a `guard` get their database handle in the context (`ctx.db`). In a `before` and a `beforeCommit` hook it is the transaction of the write.

### 6.5 Raw SQL

```ts
const totals = await db.sql<{ account: string; total: number }>`
    SELECT account, sum(amount) AS total FROM books_lines
    WHERE entry IN (SELECT value FROM json_each(${entryIds})) GROUP BY account`
```

- `sql` is a tagged template. The text parts are the SQL text; each `${value}` is a bound parameter. The function accepts only a template call (a frozen strings array with `raw`); `db.sql('…' + x)` throws. This check stops a mistake, not server code that wants to get round it: server code can make a frozen array with `raw` from any text (server code is trusted, section 15.1). The guarantee is the authorizer below: whatever the text, a statement can do only what the authorizer permits. (A ruling after the review of Task 13.)
- A value is `null`, a boolean, a number, a string, or an array or a plain object. An array or object binds as its JSON text, for `json_each`. There is no way to put a table or column name in from a value.
- One statement for each call. The result is an array of row objects, keyed by column name; a statement that returns no rows gives `[]`.
- Outside a transaction, a read-only statement (`sqlite3_stmt_readonly`) runs on a reader connection; another statement runs as its own write transaction. On `tx` it runs in the transaction.
- **Raw SQL needs full authority.** `db.as(user).sql` throws `unavailable_here`, and the type of `db.as(user)` has no `sql`.
- A raw write skips validation and every hook (`guard`, `before`, `beforeCommit`, `after`). The change capture sees it, so it feeds subscriptions and FTS. The commit step gives each row that it changed the commit's `_seq` and a tombstone for a delete (`crates/ferrobase-data/src/stamp.rs`, as today), and raises `_version` by one where the statement did not raise it.
- The SQLite authorizer is on while a raw statement of server code is prepared. It refuses: schema changes (`CREATE`, `DROP`, `ALTER`), `PRAGMA`, `ATTACH`, `DETACH`, `VACUUM` (by its keyword: SQLite asks the authorizer nothing about it), a write to a table whose name starts with `_`, a read of a table whose name starts with `_` or `sqlite_` (the server's tables, the private tables of the auth crate, SQLite's own: server code reaches an internal table only through a primitive), and an update of the columns `id`, `_seq` and `_version` in any table. The error is `forbidden_sql`. This is the guard that rejects DDL outside a migration, which the overall design gives to sub-project 3. (`id`, `VACUUM` and the reads: the final review of 3a and the ruling after it.)
- Each connection has one authorizer, a chain of layers (`ferrobase_data::authorizer`): the layers of the connection (the guard of the auth tables of part 1c is one) and, while a raw statement runs, its raw layer. An action is allowed only when each layer allows it. A raw statement pushes its layer and takes off only that layer, so the layers of the connection stay. The first refusal is kept on the thread (`take_last_refusal`), for the message of the error.
- A raw statement inside the writer is stopped at the transaction's limit by SQLite's progress handler.

### 6.5a Read SQL as a user

Plan `user-sql-read` added this section. The design is `docs/specs/2026-12-22-user-sql-read-design.md` (its section 2a
replaces older text of that file).

```ts
const rows = await ctx.db.read(async (read) => {
    const l = read.alias('l')
    const amount = read.field('books/lines', 'amount')
    const q = read.sql`
        SELECT a.code, sum(${l}.${amount}) AS total
        FROM ${read.table('books/lines')} AS ${l} JOIN ${read.table('books/accounts')} AS a ON a.id = ${l}.account
        WHERE ${l}.date <= ${asOf}
        GROUP BY a.code ORDER BY natural(a.code)`
    return read.all(q, { timeoutMs: 5000, signal })
})
```

**Where.** `read` is on each view that acts for a user outside a transaction:

- `ctx.db` of a route with a caller, of a function of `rpc.define` and of a function rule of a channel;
- `ctx.db` of a listener, from the call after `ctx.authenticate`, while `ctx.user` is not null (in the call that
  authenticates, `ctx.db` has no user yet, and `read` throws `unavailable_here`);
- `db.as(user)` (in a job, an `after` hook, a registry function as `ctx.as`) and `ctx.admin.db.as(user)`.

These places throw `unavailable_here`: full authority (`db.read`, `ctx.admin.db.read`; full authority has `db.sql`), a
guard, a `before` or `beforeCommit` hook, a data step, and a call with an open transaction (`tx.read` and
`tx.as(user).read` do not exist). While a transaction of the call is open, each request of an open read throws
`unavailable_here` too. The end of the read and the close of a stream still work.

**Types** (`client/src/server.d.ts`). `UserReadDb extends UserDb` has `read<T>(fn: (read: Read) => Promise<T>, options?:
{ holdMs?: number }): Promise<T>`. `Db.as(user)` gives `UserReadDb`; `Tx.as(user)` stays `UserDb`. `CallerDb extends
UserReadDb` adds `transaction<T>(run: (tx: UserDb) => Promise<T>, options?: WriteOptions): Promise<T>`: its `tx` acts
for the caller. The `db` of `RouteContext`, `ListenerContext`, `RpcContext` and `ChannelRuleContext` is
`CallerDb & ReadDb`: at run time each is the route view of the caller. `RegistryContext.as` is `UserReadDb | null`.
`Db`, `Tx` and the contexts of a guard and a hook have no `read`. The
other types are `Read`, `Fragment` (a brand: only the functions of `read` make one), `ReadAllOptions`,
`ReadStreamOptions` and `QueryPlanRow`.

**The session.**

- `db.read(fn, { holdMs })` opens one read snapshot on a reader connection of its own, calls `fn(read)`, and ends the
  snapshot when the promise of `fn` settles, also on a throw. The result of `fn` is the result of `db.read`.
- `holdMs` is the longest time that the read holds its snapshot: 1 to the operator setting `--read-hold-max-ms`
  (`serverCode.readHoldMaxMs`, default 600,000 ms); the default is 120,000 ms, or the maximum when it is lower. Past it the read ends, and its next
  request gets `read_expired`.
- A call has at most 4 open reads. A fifth `db.read` is `invalid_request`. The end of the call ends each read of the
  call.
- A WAL-ceiling stop round (section 8.10) ends each read at once, also a read between two statements. Its next request
  gets `server_busy`. Server code starts the read again.
- A use of `read` after `fn` settled is `invalid_request`.

**Fragments.**

- `read.sql` is a tagged template. A text part is SQL text. A `${fragment}` is joined into the text. Each other
  `${value}` is a bound value, as in `db.sql` (null, a boolean, a number, a string; an array or a plain object binds as
  its JSON text).
- `read.table('pkg/name')` is the rows of the collection that the read rule of the user allows. A field that a field
  rule hides from the user is null (also `email` of `users` for a user who is not a manager). Its columns are `id` and
  the fields of the collection; it has no `_version`. Only a collection that the package can address is accepted
  (`collection_not_a_peer`). A row that the rule hides is never a row of the result. A fragment whose rule keeps a
  correlated `exists` after the fold ends with `LIMIT -1`. Then an expression of the statement does not run on a hidden
  row, and an outer filter on it does not use an index of its table. The other fragments (the column form, the
  `json_each` form, a pure rule) have no barrier, and keep their index plans. This is a known limit: when the statement
  reads the table through an index on a column that the rule does not read, an expression can run on a hidden row, and
  its error (for example an integer overflow) can tell that the row exists. Server code has full authority, so this
  limit does not give it more access than `db` gives.
- `read.field('pkg/name', 'field')` is the quoted column name of a field of the collection. `read.alias(name)` is a quoted
  alias: `name` matches `[A-Za-z_][A-Za-z0-9_]{0,63}`, is not the name of a table, and does not start with `_`, `sqlite_`
  or `pragma_`.
- `read.join(fragments, separator)` gives the fragments with the separator between each two. The separator is a
  fragment or SQL text.
- An unknown collection, field or alias throws `invalid_request` at once in JS. Rust checks each name and each peer
  again.
- A fragment is a frozen object with no prototype, no property and no `then`. A hand-made object is not a fragment
  (`TypeError`).

**Statements.**

- `read.all(fragment, { timeoutMs, signal })` runs the statement and gives the rows (objects keyed by column name, with the
  values of `db.sql`). It has no fixed row count. The JSON of its answer is at most the memory limit of the call
  (`Outside::memory_bytes`): 16 MiB by default (`--shared-call-memory-mb`), or the `routeMemoryMb` of the package in a
  route call or an `rpc.define` call (see "The memory of a route call" below). Rust counts the bytes of the JSON text, with its escapes, before
  it copies a value; the size of the rows in the JS heap is not counted and can be larger. `SQLITE_LIMIT_LENGTH` of the
  read has the same bound. A larger answer is `too_many_rows`, with a message that names `read.stream`. One row that
  alone is larger than this bound is `too_many_rows` too.
- `read.stream(fragment, { timeoutMs, signal, batch })`, and also `` read.stream`…` ``, is an async iterator of row
  batches of one statement on one cursor, in the snapshot of the read. A batch has at most `batch` rows (1 to 1,000,
  default 500) and at most 1 MiB; one row alone can pass 1 MiB. A stop of the loop (`break`, `return()`, a throw) closes
  the statement. One stream at a time is open in a read: a second `open` is `invalid_request`.
- `read.explain(fragment)` gives the rows of `EXPLAIN QUERY PLAN` (`{ id, parent, detail }`). The statement does not run.
- `read.collections()` gives the collections that the statements of the read that ran (`all`, a stream) read so far:
  each `read.table` collection, and each collection that their rules read. It is sorted, with no duplicates. `explain`
  adds nothing.
- `timeoutMs` is the work time of one statement: the prepare and the steps of all its batches, not the wait between
  batches. It is 1 to 30,000 ms, default 30,000 ms (`HookLimits::read_statement`). Past it the statement stops with
  `hook_timeout`, reason `read_statement`.
- An abort of `signal` interrupts the statement (the side request `read.cancel`, which Rust serves at once and checks
  against the package and the user of the read). The promise rejects with `signal.reason`, as `fetch` does. A read that
  is dropped while its statement runs cancels the statement.
- A range error of an option (`timeoutMs`, `batch`, `holdMs`) is `invalid_request` before any request.

**The memory of a route call** (ruling 16 of plan `user-sql-read`, Option A).

- The manifest field `routeMemoryMb` (a whole number of MiB, at least 1) is the memory limit of the runtime of each
  call of the routes and the `rpc.define` functions of the package (a function reads with `ctx.db.read` as a route
  does). Jobs, `after` hooks, registry functions, listeners and function rules of channels keep the memory of a call
  (`--shared-call-memory-mb`). A value below the memory of a call is raised to it, so these calls never have less
  memory than another call.
- The operator sets the maximum with `--call-memory-max-mb` (`serverCode.callMemoryMaxMb`, a shard setting). The default
  is 256 MiB, clamped to the range from `--shared-call-memory-mb` to the memory of the whole places of a thread,
  `places * call memory`, where `places` is `floor(thread memory / (1.25 * call memory))`, at least 1 (80 MiB for a
  thread of 100 MiB and a call of 16 MiB). (updated 2026-12-26, G125: the limit of a call is the loaded size plus the
  call memory; a place is the loaded size plus the growth cap, a quarter of the call memory, plus the call memory. After
  a load, a thread counts the loaded size in each place, so it can have fewer places.) A given
  value out of that range stops the start, with a message that names `--call-memory-max-mb` and
  `--shared-thread-memory-mb`. A package operation that asks for more than the maximum is refused with
  `route_memory_above_maximum`. The pool cuts each value of a bundle to the maximum at each load and swap, with one
  `error` line `route_memory_cut` for each package that it cuts. The cut also uses the whole places of a thread, so a
  call never needs more places than a thread has.
- A call of `m` bytes takes `ceil(m / call memory)` places of its shared thread. The pool and the engine of the thread
  count places with the same function (`call::places_of`). The slot choice needs that many free places, and each class
  cap counts places. So the memory limits of the calls of a thread together never pass the memory of the thread. A
  class that holds no place takes a call larger than its cap alone, so such a call never waits for ever.
- Places go in arrival order in a class. A raised call (more than one place) whose places are not free holds its
  class: each call of that class that comes after it waits until the raised call has its places or leaves its wait (its
  `wait` limit, a cancel, the end of the pool). A call that came before it does not wait for it. A call at the head of
  its class (its thread ended before it started) still goes first. So normal calls cannot take each free place one at
  a time, and a raised call does not wait for ever behind them. The wait of a call keeps its limit.
- The runtime of the call has the memory limit `m`, and the bytes that Rust holds for the call (the answers in the
  mailbox and the requests not answered) have the same limit. An idle runtime serves only a call of its own memory
  limit. A runtime kept aside holds the places of its memory.

**How Rust makes a statement.** JS sends pieces and values, never one text. Rust scans each text piece, puts a fragment
in place of each `read.table`, a quoted name in place of each `read.field` and `read.alias`, and a numbered parameter in
place of each value. It puts one space between each two pieces, so no word, string, quoted name or comment spans two
pieces: a fragment is never part of a longer token.

- The scan (`crates/ferrobase-data/src/read_scan.rs`) is not a SQL parser. It knows strings, quoted names, blobs and
  comments, and it skips comment content. A piece must end in plain text. It refuses, in this order:
  - A write word outside strings, quoted names and comments, in any ASCII case: `INSERT`, `UPDATE`, `DELETE`, `REPLACE`
    (not the function `replace(`), `PRAGMA`, `ATTACH`, `DETACH`, `VACUUM`, `CREATE`, `DROP`, `ALTER`, `ANALYZE`,
    `REINDEX`, `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `RELEASE`. The error is `forbidden_sql` with reason
    `read_only`. A column with such a bare name is written with `read.field`.
  - A NUL byte, a parameter mark outside a string (`?`, `:x`, `@x`, `$x`, `#x`), a word, a quoted name or a whole string
    that equals, in ASCII case, the name of a table, a view or a virtual table module (`PRAGMA module_list`, except
    `json_each` and `json_tree`), a word or a quoted name that starts with `_`, `sqlite_` or `pragma_`, and a string that
    starts with `sqlite_` or `pragma_`. The error is `invalid_request`; its message names the word, the index of the piece
    and the byte position. A CTE, an alias or a column with such a name is refused too.
- So bind each literal value. A literal in the text can be a word that the scan refuses.
- The read layer of the authorizer allows `SELECT`, `RECURSIVE`, a `READ` of a table that a fragment of the statement
  holds, a `READ` of `json_each` and `json_tree` (over one bound JSON value, which can hold a long list, and also over a
  column of a fragment), a `READ` with no column of
  a name that is no table or view (a CTE of the statement: `SELECT count(*) FROM c`), and a function on the allow-list (`fold` and
  `natural` are on it). It refuses each other action: a write (`forbidden_sql`, reason `read_only`), each `PRAGMA` (also
  `pragma_*` and `dbstat`), `ATTACH`, `DETACH`, each schema change, the statements of a transaction and a savepoint, and
  each other function (`forbidden_sql`). After the prepare the statement must be read-only (`sqlite3_stmt_readonly`) and
  exactly one statement. A write is refused three times: by the scan, by the read layer and by the read-only check.
- Sizes of one statement: the text pieces together at most 512 KiB, at most 65,536 pieces, the made statement at most
  2 MiB, at most 32,766 bound values (the values of the fragments too), and a `LIKE` or `GLOB` pattern at most 1,000
  bytes.
- An error of SQLite holds the message of SQLite only, never the made text, so server code can forward an error.
  `EXPLAIN` and `read.explain` show the structure of the fragments (tables, indexes, subqueries), never a row value.
  An `EXPLAIN` statement in `read.all` gives the program of the made statement, so it shows the SQL of the rules, never a
  bound value. This is accepted: server code is trusted and has full authority (`db.sql`).
- A streamed route body: the `fn` of `db.read` stays pending while a `ReadableStream` pulls the batches of `read.stream`,
  one batch for each pull, and it ends after the last batch or at the `cancel` of the stream (README, "Read SQL as a
  user"; test `user_read_api::a_route_streams_its_body_from_read_stream`).

**`fold` and `natural`.** Each connection has these SQL functions (`db.sql` too): `fold(text)` is the full Unicode case
folding (statuses C and F, no locale; `ß` gives `ss`). `natural(text)` is `fold`, then each run of ASCII digits without
its leading zeros, written as a two-digit count and the digits (a run of more than 99 digits keeps its first 99; a run of
only zeros is `00`). So `A-2` gives `a-012` and `A-10` gives `a-0210`, and `ORDER BY natural(x)` puts `A-2` before
`A-10`. NULL gives NULL, an integer is read as its decimal text, and a blob as UTF-8 text. A real number fails the
statement, because Rust, SQLite and JS write a real as different text: `CAST` it to text first. The client exports the
same two functions from `@ferrobase/client/text`; compare two keys by their UTF-8 bytes.

**Statistics.** The server runs `PRAGMA optimize` (mask `0x10002`, `analysis_limit = 1000`) on the writer after the
migrations at each open, and once a day before a write batch. A day with no write runs none. The run writes only
`sqlite_stat1` (no change row, no commit) and logs `sql_optimize`. When the run analyzed a table, each reader takes the
new statistics before its next plan. A read as a user that is open keeps the statistics of its start for its life: its
reader goes back to the pool only at its end, and a pooled reader of older statistics is then closed.

### 6.6 Authority checks

```ts
// 1. The same database API, with the user's row rules and field rules on every read and write.
const note = fields['notes/notes']
const visible = await db.as(user).find('notes/notes', { where: eq(note.private, false) })
await db.as(user).update('notes/notes', id, { title })        // throws rule_denied when a rule refuses

// 2. A question.
const showDelete = await can(user, 'delete', 'notes/notes', record)

// 3. A demand: throws the forbidden error (rule_denied) when the answer is no.
await authorize(user, 'update', 'notes/notes', record)
```

- `user` is an object with `id` and `role`: the caller of a context (`ctx.user`), or a record of `users`.
- `db.as(user)` reads through the read rule and the field read rules, and writes through the row rules, the field write rules and the guards, exactly as a client of that user does (section 10.2).
- `can(user, operation, collection, record)` returns a promise of `true` or `false`. `operation` is `'read'`, `'create'`, `'update'` or `'delete'`. For `'update'`, a fifth argument is the changed fields.
- **Which record the check uses.** For `'create'`, `record` is the candidate record, and the check prepares it as the write does (defaults, normalization). For `'read'`, `'update'` and `'delete'`, the check uses only `record.id`. It reads the STORED record with that id (with full authority, on the same connection or transaction) and runs the rule on the stored record. For `'update'`, it also makes the merged record from the stored record and the fifth argument, as the write does, and runs the rule on the merged record and the field write rules. When no record has that id, the answer is `false`, the same answer as a refusal. A record with no `id`, or with an `id` that is not a ULID, is the error `invalid_row`.
- The reason: the caller's copy of a record can be wrong. A record that `db.as(user)` read has no hidden fields, and code can change a field of a copy before the check. A rule that ran on such a copy could give `true` where the write gives `rule_denied`. So the check reads the values that the write will read, and `can` and the write always agree. A caller cannot make a check pass with false field values.
- `authorize(user, operation, collection, record)` has the same arguments, also the fifth, and reads the same record. It returns a promise of nothing, or throws the forbidden error.
- Inside a transaction, `can` and `authorize` read that transaction.
- **No existence oracle.** A write of a user (a client write, and a write of `db.as(user)` or `tx.as(user)`) that updates or deletes a record that exists, but that the user cannot read, fails with `not_found`. The user cannot read the record when the read rule refuses it or when the collection has no read rule. The result is the same as for a record that does not exist: the same code, the same message form (the message names the collection and the id that the caller sent), the same answer stored with the write key, no change, no commit, no `before` hook, and a guard gets `old: null`. The read rule runs on the stored record at the step where the write reads it, before the guards in a transaction and before the update or delete rule. Only the time of the answer can differ (the read rule can run a query).
- **What can still tell that an unreadable record exists** (open, for the owner): a unique index (a write that sets a taken value gets `conflict`; its message names the fields and no record); an insert with the id of a record that the user cannot read (`conflict`); a delete that a `restrict` relation from a record that the user cannot read blocks (`conflict`); the relation check of a write that names a record that the user cannot read (it passes, where a missing record gives `invalid_row`).
- **A record that the user can read** and whose update or delete rule (or a field write rule) refuses the write fails with `rule_denied`, as before: the user knows that the record exists, so the refusal tells nothing new.
- `can` gives `false` for a record that the user cannot read, as for a record that does not exist, and `authorize` throws the forbidden error for both. So the check and the write agree, and neither tells the user that the record exists.
- **The forbidden error** is the standard error of a refused rule: code `rule_denied`. A client write that a rule refuses gets the same code.

### 6.7 `reject`, `newId`, and the globals

- `throw reject(code, message, { field })` rejects a write from a `guard`, a `before` hook or a `beforeCommit` hook. `code` is the app's own code (`last_owner`), in `snake_case`. `field` is optional. Section 14 has the wire shape.
- `newId()` gives a ULID, as `newId` of `@ferrobase/client` does. Rust makes it.
- The globals of 3a: the base objects of QuickJS (with `Date`, `Math.random`, typed arrays, `Promise`, `eval`), `console` (its calls are log events with the context `console`), `crypto.getRandomValues`, `crypto.randomUUID`, `TextEncoder`, `TextDecoder` and `queueMicrotask`.
- `fetch`, `setTimeout`, `setInterval`, `clearTimeout` and `clearInterval` exist in 3a and throw `unavailable_here` on every call. Part 3b makes them work outside a transaction.
- No Node API exists: no `process`, `require()`, `Buffer`, `fs`.
- **Server JS local time is UTC** (section 22.1, ruling 39). The binary execs itself with `TZ=UTC` at start when `TZ` is not exactly `UTC`, so on every host the local `Date` methods equal the UTC ones and `getTimezoneOffset()` is 0. This covers seeds, hooks, jobs, routes, functions, listeners and data steps. Client code (the web client, Hermes on the device) keeps the zone of the device. Cron schedules are UTC (ruling 22). The targets are Linux and macOS; on another system the binary does not start unless `TZ=UTC` is set.

### 6.8 Jobs and the log

```ts
await jobs.enqueue('send-notice', { noteId: note.id }, { delay: 60_000, key: `notice:${note.id}` })
log.warn('notes.notice', 'the note has no owner', { noteId: note.id })
```

Section 11 has jobs. Section 12 has the log.

### 6.9 Types

- The declarations of `ferrobase:server` are in the npm package `@ferrobase/client`, as the subpath `@ferrobase/client/server` (a declaration file, no run-time code). `example/ferrobase-server.d.ts` is removed.
- The row types are inferred from the schema files, as the client types are. `InferRow` and `InferInsert` of `@ferrobase/client/schema` give the record of each collection.
- The declarations need the list of the app's schemas. One generated declaration file gives it: `<app>/server/ferrobase-env.d.ts`. It has a companion module with the field references of each collection, `<app>/server/ferrobase-fields.ts` (section 6.10).

```ts
// Generated by ferrobase. Do not edit.
/// <reference types="@ferrobase/client/server" />
import type notes from '../packages/notes/schema'
declare module 'ferrobase:server' {
    interface Schemas { notes: typeof notes }
}
```

- `ferrobase types --app <dir>` writes the two files. `serve` without `--prebuilt` writes them at start, before it builds, when their content differs. `ferrobase build` does not write in the app directory. For the declaration file it gives the warning `server_types_stale` when the file differs from what it would write. For the companion module it fails with the error `server_fields_stale` when server code imports the module and the module is absent or differs: the module is code of the bundle. The error names the command `ferrobase types`.
- From `Schemas` and `coreSchema`, the declarations derive: `Address` (the union of all collection addresses), `Rec<A>` (the record of an address, with `readonly _version`), `New<A>` (`InferInsert`, with `id` optional), `Fields<A>` (the field references of the collection), `Where<A>` (a `Filter<A>` of the builder functions, or the filter JSON with the field names and value types of the collection) and `OrderBy<A>`.
- The main declarations:

```ts
type Operation = 'create' | 'update' | 'delete'
interface User { readonly id: string; readonly role: string }

interface ReadDb {
    get<A extends Address>(collection: A, id: string): Promise<Rec<A> | null>
    find<A extends Address>(collection: A, query?: { where?: Where<A>; orderBy?: OrderBy<A>; limit?: number }): Promise<Rec<A>[]>
}
interface UserDb extends ReadDb {
    create<A extends Address>(collection: A, record: New<A>): Promise<Rec<A>>
    update<A extends Address>(collection: A, id: string, set: Partial<New<A>>): Promise<Rec<A>>
    delete<A extends Address>(collection: A, id: string): Promise<void>
    batch(operations: BatchOperation[]): Promise<void>
}
interface Tx extends UserDb {
    as(user: User): UserDb
    sql<R = Record<string, unknown>>(text: TemplateStringsArray, ...values: SqlValue[]): Promise<R[]>
}
interface Db extends Tx {
    transaction<T>(run: (tx: Tx) => Promise<T>): Promise<T>
}

// The contexts of an 'update'. A 'create' has no `old`; a 'delete' has a read-only `record` and no `values`.
// `user` is the user who caused the write; `authority` says how it ran (section 9, ruling 40 of section 22.1); `origin`
// says where it came from (section 9, ruling 41 of section 22.1).
type HookAuthority = 'user' | 'full'
type HookOrigin = 'client' | 'server' | 'hook'
interface GuardContext<A>        { user: User; authority: 'user'; origin: HookOrigin; values: Readonly<Partial<New<A>>>; old: Readonly<Rec<A>> | null; db: ReadDb }
interface BeforeContext<A>       { record: Rec<A>; old: Readonly<Rec<A>>; user: User | null; authority: HookAuthority; origin: HookOrigin; db: Tx }
interface BeforeCommitContext<A> { changes: Change<A>[]; user: User | null; authority: HookAuthority; origin: Exclude<HookOrigin, 'hook'>; db: Tx }
interface AfterContext<A>        { record: Readonly<Rec<A>>; old: Readonly<Rec<A>>; user: User | null; authority: HookAuthority; origin: Exclude<HookOrigin, 'hook'>; seq: number; db: Db }
interface JobContext<P>          { payload: P; job: { id: string; name: string; attempt: number }; db: Db }
interface Change<A>              { operation: Operation; id: string; record: Readonly<Rec<A>> | null; old: Readonly<Rec<A>> | null }
```

- The declarations have one context type for each kind and operation; the block shows those of an `'update'`. Section 9 has each context.
- A hook function can be `async`.

### 6.10 Filters

```ts
import { and, eq, gt, inList, isNull, ne, not, or } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'

const note = fields['notes/notes']

await db.find('notes/notes', { where: eq(note.owner, user.id) })
await db.find('notes/notes', { where: and(eq(note.private, false), inList(note.author, authorIds)) })
await db.find('notes/notes', { where: or(isNull(note.author), ne(note.author, authorId)) })
await db.find('notes/notes', { where: { owner: { _eq: user.id } } })      // the filter JSON stays accepted
```

- **The functions are those of client code.** `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`, `isNull` and `inList` are the functions that a rule of a schema file calls. They move from `client/src/schema.ts` into a new module that imports nothing, `client/src/filter.ts`, with their operand types, their brand sets (`madeOperands`, `madeExpressions`) and the function that writes an expression in the public spelling. The npm package gets the subpath `@ferrobase/client/filter`. `@ferrobase/client/schema` exports the same functions again from that module. So a schema file does not change, and there is one implementation. `user` and `exists` stay in the schema module: they are for rules only.
- **The builder is on top of the filter JSON.** `db.find` writes the builder's result as the public filter JSON and sends that. The server has one reader. A `where` that is a plain object is sent as it is.
- **In the server bundle.** Server code imports the functions from `@ferrobase/client/filter`. Rolldown bundles that module as it bundles each pure npm module (section 5.3). The schema module does not go into the server bundle. The build fails with `server_imports_schema` when a module of the server bundle imports a value from `@ferrobase/client/schema` or from a schema file (`packages/<package>/schema.ts`). An `import type` is permitted: the build removes it (section 5.2).
- **Field references.** A field reference comes from a generated accessor. `ferrobase types` writes the companion module of the declaration file, `<app>/server/ferrobase-fields.ts`, from the compiled schemas. The module holds only the address and the field names of each collection, also of the core collections. It imports no schema file for a value.

```ts
// Generated by ferrobase. Do not edit.
import { fieldRefs } from '@ferrobase/client/filter'
import type { Address, Fields } from 'ferrobase:server'

export const fields = {
    'notes/authors': fieldRefs('notes/authors', ['id', 'name', 'user']),
    'notes/notes': fieldRefs('notes/notes', ['id', 'title', 'private', 'owner', 'author']),
    users: fieldRefs('users', ['id', 'role']),
} as unknown as { readonly [A in Address]: Fields<A> }
```

- `fieldRefs(address, names)` is a new function of the filter module. It makes one frozen `{ field }` operand for each name, with the brand that the row of a rule has, and it records the address of each operand. A `json` field has no accessor: it takes no operator.
- **Type safety.** The types come from the schema files, through the generated declaration file:
  - `Fields<A>` has one property for each field of the collection, of the type `FieldRef<K, V>`: `K` is the kind of the field (`ordered` or `equality`) and `V` is its value type, as the row of a rule has them. A field that the collection does not have is an error of `tsc`. An ordering (`gt`) on a `bool` or on a relation is an error.
  - A comparison gets typed forms: with a field reference of the value type `V` on one side, the other side is a `V` that is not null, or a field reference of `V`. `inList` takes a list of `V`.
  - The result type of the builder functions gets a type parameter for the collection of its field references: `Filter<A>`. `Where<A>` accepts a `Filter<A>`, so a filter on the fields of another collection is an error.
  - The build makes no type check (section 5.2). At run time, `db.find` refuses a filter that has a field reference of another collection, and an object that the filter module did not make. The server checks the JSON against the schema, as it checks the `where` of a `sub`. The error is `invalid_expression`.
- **What a filter of server code can hold** is what the `where` of a `sub` can hold: a comparison of a field with a literal or with a field of the same record, `inList`, `isNull`, `and`, `or` and `not`. A value of the calling user (`_user`) and `_exists` are for rules only (2b revised spec, section 5); the filter module has no function for them, and the JSON form with them is refused. Server code has the user as a value: in `eq(note.owner, user.id)`, `user.id` is a string.
- **Null: three-valued logic.** The rules of `docs/specs/2026-12-04-null-three-valued-logic-design.md` apply to each filter of server code, in the two forms, with full authority and with `db.as(user)`. The engine is the one of a `sub` and of a rule.
  - A comparison with a null operand is unknown, and a filter matches a record only when its result is true. So `not(eq(note.author, id))` does not match a note whose `author` is null. The form that matches it is `or(isNull(note.author), ne(note.author, id))`.
  - `isNull(x)` and `not(isNull(x))` are the only tests for null.
  - A null literal is refused in each place of section 3.4 of that spec: in `eq`, `ne`, `lt`, `lte`, `gt` and `gte`, and in the list of `inList`. The message has the hint of that spec: `use isNull(x), or not(isNull(x))`.
  - Server code gets the rule of a schema rule (refuse), not the rule of a client's live query (fold a null literal to a constant). Reason: a variable of server code that is null by an error then throws. A fold gives no record for it, or each record under a `not`, with no error.
  - The refusal is made by the `db` call that takes the filter, not by the builder function: the same functions make the filter of a client's aggregate, where a null folds. The code is `invalid_expression`. The filter JSON gets the same refusal from the server's reader.
  - The types refuse it before the run: the value operand of a comparison is not null. A variable whose type has null needs a branch: `id === null ? isNull(note.author) : eq(note.author, id)`.

## 7. The runtime pool

The pool is in `crates/ferrobase-js`. `HookRuntime` is removed; `evaluate_pure` stays as it is.

### 7.1 Runtimes and threads

- The pool has two kinds of OS thread, each with its own mailbox: write threads and shared threads. Each `rquickjs` runtime has one context, made with all intrinsics, so each has `DOMException`, which `ferrobase:server` needs (only the first full context of a runtime gets it; facts file, section 12, fact 1b). JS memory is not shared between runtimes.
- **Write runtimes.** W runtimes (a setting; the CPU cores less the shared threads, at least 2). A write runtime has its own thread and lives for many calls. It runs one top-level call at a time: the hook session of a write batch or of an explicit transaction. Nested hook calls run on the same runtime while the outer call waits on a write (section 8.4).
- **Shared threads, and a runtime for each call.** S threads (a setting; a quarter of the CPU cores, at least 1). Each call on a shared thread gets a runtime of its own, with its own heap, memory limit, job queue, interrupt handler, globals and load of the bundle; when the call ends, the runtime is dropped or kept idle for a later call (section 7.3; the default of 2 idle runtimes for each thread is from g105). A shared thread holds many such runtimes at one time, up to its places (section 7.5). The calls take turns on the one thread: a call gives the thread up at each `await` of a primitive.
- **Which call runs where** is fixed by the kind of the call. A write session runs on a write runtime. An `after` run and a job run on a shared thread, and so does a route of part 3b. Server code does not choose.
- **One call runs at a time on a thread, and Rust knows which.** The thread gives the answer of one primitive call to the runtime of that call, and runs the job queue of that runtime until it is empty, before it gives the next answer. On a shared thread the queue of a runtime holds only the jobs of its one call, so the JS between two answers belongs to one call. A turn is the JS of one call between two waits. A job that throws does not end the turn: the thread runs the queue again until it is empty or the interrupt fired (the engine's `idle()` returns at the first job that throws; facts file, section 13.1, J9).
- **Why not a context for each call in one runtime** (the first decision of 2026-12-07). One runtime has one job queue. A call that the interrupt stops can leave a job there; no function removes it, and it runs in the turn of the next call, on that call's clock (facts file, section 12, fact 3, and section 13). A runtime for each call has no such queue: the drop of the runtime frees its jobs, and no job of them runs.
- On each thread, a single-thread tokio runtime runs the Rust futures of the thread. Each primitive returns a Promise, as the overall design says. No future of a call is spawned into a JS runtime.
- **Words.** A **call runtime** is the runtime of one call on a shared thread. A **place** is the right to run one call on a shared thread. A **server session** is a write runtime that the write or the transaction of a call on a shared thread holds for its guards and hooks (section 8.4).

### 7.2 Loading

- A bundle is loaded as one ES module. The module `ferrobase:server` is a module that Rust declares in the context of each runtime; its registration functions fill a table of that runtime.
- The load has its own limit (5 s, a setting; today `LOAD_LIMIT`). A top-level `await` is permitted; a load that leaves its promise pending fails.
- **What the load limit counts** (owner decision, 2026-12-22; ruling 14 of the plan of hook limits that count CPU time). The limit starts when the entry module of the first package starts, after the glue `ferrobase:runtime` settled. The start of the runtime and the glue are our code, not the app's, so they do not count. The limit counts the CPU time of the runtime thread, not the wall time: the time in which the thread waits for the OS scheduler does not count. A wall backstop of two times the limit (10 s with the default) counts from the same point, so that a load that waits off the CPU still ends. The interrupt handler reads the two ends, and the engine reads them again after each evaluation of a module and after each drain of the jobs (a long native call does not stop at the interrupt). A load past one of them fails with `LoadError::Timeout` (code `timeout`). A thread CPU clock that cannot be read counts wall time against the CPU limit (fail closed). A load on the real clock (the start of a thread, a recreation) reads the real thread CPU clock, not the clock of the pool's timer. The load of a call runtime is also ended by the deadline of its call. The reason: under load, the OS scheduler and the start of the runtime used the limit, and a good bundle failed its load (the test `a_load_in_a_native_loop_past_the_limit_abandons_the_thread` failed in a loaded full run).
- After the load, Rust reads the table: for each registration its kind, collection, operation or job name, its order, and the source position of the call. Rust checks the table against the schema (decision 9 of section 4).
- At its start, each write runtime loads the bundle, and each shared thread loads it one time in a runtime that it then drops (the load gives the table of the thread and proves that the bundle loads there). Every such load of a pool must give the same table. A difference refuses the bundle with `registration_differs`: the load used a random value or the clock to decide what to register.
- A bundle that fails to load, or whose table is refused, never serves a call. At start, `serve` stops with the error before it runs a migration (as today). At a swap, the old pool stays.
- The functions of the table stay in the runtime. A call names its function by index.
- **The load of a call runtime.** A call on a shared thread loads the bundle into its new runtime before its function runs. The load is inside the time of the call and has the load limit too. A top-level `await` is permitted; a load that leaves its promise pending fails the call at once. The table of the call runtime must be the table of the pool: Rust compares the number of registrations and a hash of them. A load that throws or that runs out of time fails its call as a server error, with a `warn` event `call_load_failed`. A load whose table differs fails its call with the `error` event `registration_differs`. An out-of-memory error at a load is the memory rule of section 7.4. Each of them ends only its call.

### 7.3 What survives between calls

- **Module-level state and globals are a cache only.** A call can find them empty at any time, and code must give the same result with an empty cache. On a write runtime they last between the calls of that runtime, until it is recreated. On a shared thread a call gets an idle runtime of an earlier call that ended clean, with no load, when its thread keeps one of the memory of the call; else it starts with a new runtime. So the module state at the start of a call can be empty or can hold the values of an earlier call of any package and any user, and it must never hold a secret or the data of a user. A runtime that uses more than half of the memory limit of a call at its end is not kept idle: it is dropped, so that the next call does not start near the limit. (g105, owner ruling 2 of 2026-12-23: the default of the idle runtimes is 2 for each shared thread. It was 0 until the measurement of a real bundle with zod, plan `docs/plans/2026-12-23-g105-after-burst.md`. The README part "An idle runtime" has the full contract.)
- A hook never sees the module state of the job or the `after` run whose write it serves: the hook runs on a write runtime (section 8.4).
- Two calls that run at one time on a shared thread share no JS object, no heap, no memory limit and no job queue. They share the thread (section 7.4). On a write runtime, nothing is isolated between two calls that run one after the other. Server code is trusted (section 15).
- **The end of a call.** When the promise of a top-level call settles, the call must be idle: no JS job of its runtime waits, and no primitive call of it is in flight. Work that the call left behind (a promise that it did not await) is cancelled: its primitive calls get no answer, its JS never runs again, and the log gets a `warn` event `floating_promise` with the call's span. On a shared thread the runtime of the call is dropped (section 7.4, the drop of a runtime). On a write runtime the runtime is recreated. (Part 3b, ruling 17: a timer that still waits at the end of a call is not work in flight. It is cancelled with no `Floating` end and no `floating_promise` event, because a timer that the app forgot is not a fault of the app, and the work in it is lost as when a browser tab closes. A `fetch`, a read of a body and a write of a body that are still in flight are work in flight: the call ends `Floating`, with the event.)
- **A cut call runs no JS after the cut.** On a shared thread this is a fact of the engine: the runtime of the call is dropped, and a runtime drops with the jobs of its queue and runs none of them (facts file, section 13.1, J15). On a write runtime the runtime is recreated, and the JS that a cut call left can still be in the runtime while another call of it lives: a job in the one job queue (a call that the interrupt stopped inside its turn), or a reaction that a waiting call hung on a promise of module state (it runs when another call settles that promise, in that call's turn, filed under that call). So on a write runtime, each end of a call that recreates the runtime (a time-out, also a cut of a call that waits; out of memory; a call that could never end; work left behind) ends each other call of that runtime too (the parents end with the outcome `timeout`, the nested calls first), and the runtime is recreated before any JS runs on it (Task 12B fix round 1 and Task 12 fix round 1, rulings: the writer fails the write of a hook that timed out with `hook_timeout` in any case, so the parent's own result is not used). A primitive call is filed under the call whose turn runs: on a write runtime the JS of an earlier call (a function saved in a global, a callback of a registry) runs as the call of that turn, so the host must not trust a view of `db` that the text of a request names (a note for Task 13).
- **The end value of a call is read inside its turn.** The engine reads a thrown value (its `toString`, its `name`, `message` and `stack`, which can be getters of server code) while the limits of the turn are armed and `running()` names the call. A reading that loops ends the call by its limit; a reading that throws gives a fixed text ("the script threw a value with no text").
- **`FinalizationRegistry` and `WeakRef`** stay available to server code. On a shared thread a callback of a registry is a job of the runtime of its call: it runs in a turn of that call or never, and a callback that did not run when its call ended never runs. On a write runtime the runtime serves many calls: a callback (and a reaction on a promise of module state) that a call left when it ended clean can run in a turn of a later call of that runtime, as that call; nothing is isolated between the calls of a write runtime (section 15).
- **An out-of-memory error in a promise reaction** rejects a promise that has no handler at that moment; the call then ends as out of memory, also when the rejection is handled later. A call that catches the `null` form itself (a `try`/`catch`, or a handler that it attached before the rejection) is not changed (Task 12 fix round 1).
- A call whose promise is pending while its runtime has no job and none of its primitive calls is in flight can never end. It fails at once as a server error ("the call awaits a promise that nothing resolves"). It does not wait for its time limit. On a shared thread this is judged for each call: other calls that wait do not hide it.
- **What an app author can see differently on the two kinds:**

| Subject | In a guard or a hook (write runtime) | In an `after` hook, a job, a route of 3b (a call runtime on a shared thread) |
|---|---|---|
| Module state | Lasts between the calls of the runtime (a cache) | A cache only: it can hold values of an earlier call (g105) |
| Cost of a call | No load | An idle runtime when the thread keeps one; else a new runtime and one load of the bundle (g105) |
| A loop of other code | Never holds this call | Holds this call up to the turn limit |
| The memory limit | 128 MiB for the runtime; the limit of other code never ends this call | 16 MiB for this call; the limit of other code never ends this call |
| JS with no `await` | Up to the hook limits (100 ms) | Up to the turn limit (1 s), inside the call limit (10 s) |
| A record write with hooks | Runs on the same runtime, on the open transaction | Waits for a write runtime; can throw `server_busy` |
| The hooks of that write | See the module state of the caller's runtime | Never see the caller's module state |
| `db.transaction` | Not applicable (the hook is in a transaction) | Works; a loop of another call on the thread can make it time out (section 8.5) |
| `fetch`, timers (3b) | Throw | Work outside a transaction |

### 7.4 Limits and recreation

> **Note (2026-12-24):** the plan `docs/plans/2026-12-23-g88-durable-after-hooks.md` supersedes the time limits of this
> section. The limit of a route call, an `after` run, a job run, a function call and a channel function rule is the CPU
> time of the call (`--call-limit-ms`, 10 s), with a wall backstop (`--call-wall-limit-ms`, by default three times the
> limit). Listener and registry calls use their own limits in the same way. The turn limit of a shared thread
> (`--shared-turn-limit-ms`) is CPU time of the turn, with a wall backstop of three times the limit. The bullet "What
> starts a shared thread again" is superseded too: an `after` run whose thread ends is not lost (`after_hook_lost` is
> gone). It is a failed attempt, and it runs again (see the note at 9.4). Where this section and the plan differ, the
> plan applies.

- **Time, JS that runs.** Each call has a deadline. Each runtime has its own QuickJS interrupt handler, and the handler reads one end. On a write runtime that is the earliest deadline of the active (nested) calls. On a shared thread it is the end of the one call of the runtime: the earlier of the call's deadline and the start of the turn plus the turn limit (1 s, a setting). The engine polls only the handler of the runtime that runs, so a call whose deadline passes while another call runs does not stop that call. A turn that reaches the turn limit fails its call with the outcome `timeout` and the reason `turn`. The turn limit stays with a runtime for each call: the calls of a shared thread share the thread, and a loop holds the others. The engine reads its own flag to know that the handler fired: server code can throw an `InternalError` that it cannot catch (facts file, section 13.1, J8).
- **Time, a call that waits.** The caller's side ends a call that waits at its deadline. The JS of that call never runs again.
- **Time, a native call (G137).** QuickJS calls the interrupt handler once for each 10,000 polls, and it polls rarely or never inside its natives, so a loop of native calls could run far past its CPU budget. So the natives check the limits themselves: `State::budget_check` asks the same function as the handler, on the runtime thread. It runs before and after `utf8Encode`, `utf8Decode`, `utf8Length`, `formDecode`, `formEncode`, `crypto.subtle`, `compress`, the copy of the bytes of a request and `parseWritten`, and at each MiB of a digest or an HMAC. `ferrobase:runtime` puts wrappers on `JSON.stringify` and `JSON.parse` that check before and after (their `toString` shows JS source). The `stringify` wrapper gives the native a replacer that changes nothing when the app gives no replacer function and no array, so that the engine polls inside one long stringify. A check that finds a limit passed throws `InternalError: interrupted`, which QuickJS does not let JS catch. After a CPU budget passes: (1) a stringify with no replacer or with a function replacer ends in 10,000 more keys at most; (2) a stringify with an array replacer runs to its end (one call; its output must fit in the memory of the call); (3) one parse runs to its end. A database read on the writer has no check in it: its CPU time counts after the serve, so one read can pass the budget by its full time, and each read that the call sent in the same turn can run. The read limits bound what a read gives (10,000 rows; for `db.get` and `db.find` a quarter of the memory of the call, or `maxBytes`; for `db.sql` 16 MiB), not the rows that it examines: the wall end of the hook or of the transaction, and the CPU limit of the transaction, stop a long statement. Measured with `examples/json_stringify_cost.rs` (release, Apple Silicon Mac, native and wrapper): stringify of a batch of 500 records 1.11 ms and 1.18 ms; of 100,000 small objects 31.0 ms and 34.8 ms; of 1,000,000 integers 54.1 ms and 67.1 ms; parse of 1 MiB 10.3 ms and 10.2 ms; of 2.4 MB 23.7 ms and 23.5 ms. So a parse costs about 10 ms for each MB of JSON with many objects, about 170 ms at most for the 16 MiB of a call on a shared thread.
- **Memory.** Each runtime has `set_memory_limit`: 128 MiB for a write runtime, and 16 MiB for the runtime of a call on a shared thread (two settings). The limit of a call runtime is the limit of one call: an allocation beyond it throws QuickJS's out-of-memory error in that call, and no other runtime of the thread is touched. The limit is never passed (the allocation that fails leaves the heap some tens of KiB below it). The limit counts the live bytes that QuickJS asked for, so it is the same on every OS: QuickJS allocates through the Rust allocator (the `rust-alloc` feature of `rquickjs`), whose usable size of a block is the size asked for. With the allocator functions of QuickJS, the count is the usable size of the C allocator (`malloc_size` on macOS), and on macOS a large block that the process freed and that the allocator gave again for a smaller request counted megabytes that the runtime never asked for (the ruling after review 6 of 3a). The thrown value has two forms (facts file, section 13.5). `InternalError: out of memory` cannot be caught by server code. `null` (QuickJS throws it when no memory is left for the error object) is an ordinary value: a `catch` of server code, or a promise of the engine (`Promise.all`, a `then` reaction), can catch it. Which form comes depends on the heap at the failure, on Linux and on macOS. The engine reads each form that reaches it as out of memory, and a call that throws `null` itself ends as out of memory too. A call that catches the `null` form goes on, under the same limit, and can end with its own result; the limit, the deadline and the turn limit still bound it, and its runtime is dropped at its end as for each call (the owner, 2026-12-09). The JS stack limit (1 MiB) is the same on the two kinds: one call runs at a time on a thread.
  - **The GC before out of memory (G149).** The engine runs a full GC at a safe point: each `JSON.stringify` and `JSON.parse` (thus each request and answer), and each native that grows with its input. It runs when the count passed half the way from the count after the last GC (or at the start of the call) to the limit, when that half is at least 1 MiB. **Gap:** a synchronous stretch of JS with none of these has only the GC of QuickJS, at 1.5 times its count after its last GC. It can still end out of memory while it holds garbage. The owner decision on closing the gap is open.
  - **Known limit: the arenas of QuickJS are not counted** (the owner accepted it, 2026-12-11). The limit counts the live bytes that QuickJS asked for. QuickJS takes its small blocks from arenas of 4 KiB, and the arena is not counted, only the blocks that live in it. A script that keeps one small object in each arena can hold several times the limit in real memory. A probe held about 112 MB under a limit of 16 MiB. The outer bound is the memory setting of the process (the operating system or the container). The risk is in section 21, risk 14, and the two ways to close it are in section 3.
- **The total of a shared thread.** A shared thread has a total (2 GiB, a setting). Its places are `floor(total / (1.25 × call memory))`, at least 1: at most 102 with the defaults (updated 2026-12-26, G125). After a load, each place also counts the loaded size, so the thread can have fewer places. (updated 2026-12-26, G148: the load of each runtime has its own memory limit, the most loaded size, `--loaded-memory-max-mb`, 64 MiB, in place of the call memory. A start refuses a total below one place at this size. A shard counts this size for each runtime, and its default for an org is 60 MiB, `shard.org.loadedMemoryMaxMb`.) So the heaps of the call runtimes of one thread cannot be more than the total. The default comes from the measurement (facts file, section 13.4): a waiting call holds about 0.3 MiB of resident memory with a small bundle and 1.5 MiB with a bundle of 153 KB, so 128 waiting calls hold 35 to 190 MiB, and 2 GiB is the case in which each call fills its heap. A call above the places waits for one (section 7.5).
- **What ends only the call, on a shared thread:** a time-out (a wait, a turn, or a load), an out-of-memory error, a load that fails, a call that could never end, work left behind. The runtime of the call is dropped. No other call is touched. A job that reaches the memory limit counts one failed attempt with the stored error `out_of_memory`; an `after` run that reaches it fails as an `after` run that throws (section 9.4). No job counts an attempt for the memory of another call.
- **What recreates a runtime.** A recreation throws the runtime away and makes it again, with a new load of the bundle. On a write runtime, each of these recreates it: a time-out, an out-of-memory error, a call that could never end, work left behind, a panic in a primitive, a thread that ended. So no later call sees the state of a call that was cut. A recreation is a `warn` event `runtime_recreated` with `kind` (`write` or `shared`), `reason`, and `calls` (the number of calls that it ended).
- **What starts a shared thread again.** A panic in a primitive, and a thread that ended or that was abandoned. The Rust state of a thread is not trusted after a panic, so the thread ends with each of its call runtimes. This is a `runtime_recreated` event with the kind `shared`. Each call that has started on the thread ends with the outcome `recreated` and the reason (`panic`, `thread_ended` or `thread_abandoned`), also when it is not the cause. A job counts one failed attempt. An `after` run is lost, with an `error` event `after_hook_lost`. A call that has a place and whose JS did not start is not failed: it starts on a thread that lives. An open transaction of an ended call rolls back (the call's handle is dropped). A write of an ended call that is in the writer's queue goes on to its commit; nobody reads its answer.
- **The drop of a runtime.** The drop of a runtime that still has a JS value held by Rust aborts the process (facts file, section 12, the drop order). With a runtime for each call, that drop comes at the end of each call. So each drop of a runtime (the end of a call on a shared thread, a recreation, a swap, the stop) has these steps: the engine removes the resolve and reject functions of the call from its map and drops each other JS value that it holds; it drops the context; when the job queue is empty it runs the GC and reads the object count of the runtime. The count is 0: it drops the runtime. The count is not 0: it does **not** drop the runtime. It keeps it aside, counts it, and logs the `error` event `runtime_kept` with the kind, the object count and the number of kept runtimes. A kept runtime is never dropped; its memory is lost until the process ends, and on a shared thread it holds the places of its memory (the engine counts them with `note_kept`), so the total of the thread stays true. When the job queue is not empty (a call that was stopped inside a turn), the count is not 0 because of the jobs, and the engine drops the runtime: the drop frees the jobs (facts file, section 13.6).
- **The bound on kept runtimes.** A kept runtime is a defect of the engine, never of server code. One start of the server (one `EngineCounts`) keeps 8 at most (a constant: 8 write runtimes are 1 GiB). When a ninth would be kept, the log gets the `error` event `kept_runtimes_full`, and the server makes an orderly stop with a failure status, so that its supervisor starts it again. It does not drop the runtime and does not abort.
- **A thread that does not come back.** A native loop of the engine does not poll the interrupt handler (the known open class; an engine patch can close it, and the owner holds that patch back, so this spec does not depend on it). A watchdog of the pool sees a turn that runs past its end plus a grace (2 s). For a load, the end is the wall backstop of the load limit (section 7.2), so a load in a native loop that never polls is abandoned at two times the load limit plus the grace, counted from the start of its entry module. The thread is abandoned: it is not joined, it is counted, and the log gets the `error` event `runtime_thread_abandoned`. The call that ran gets the outcome `abandoned`. On a shared thread each call runtime lives on its thread, so each one is lost with the thread: the other started calls end with the outcome `recreated` and the reason `thread_abandoned`. A new thread starts in the slot. An abandoned thread holds one core and the heaps of its runtimes (on a shared thread, up to its total) until the process ends; part 3a has no cap on their number.
  - **Known limit: a legal native call that is long.** The watchdog cannot tell a native loop that never ends from a bounded native call that is only long: a large sort, a regular expression or JSON work on a heap of 16 MiB can run past the turn end plus the grace (1 s plus 2 s with the defaults). The watchdog then abandons the whole shared thread, though the call would end, and each other started call of the thread (at most 102 with the defaults; updated 2026-12-26, G125) ends with `recreated` and the reason `thread_abandoned`. Such a thread ends later by itself and frees its runtimes. Only a patch of the engine (an interrupt poll in its native loops) or a runtime in a separate process closes this; the owner decides. `EngineCounts::abandoned()` and `PoolCounts::abandoned` count each thread that was ever abandoned (since the start of the server, and of the pool); a thread that ends later by itself stays counted. They do not say how many abandoned threads still run.
- A call that ends with a throw or a rejection recreates nothing.
- When a recreation fails to load the bundle, the slot is empty and the next call for that slot tries again. On a write runtime, the next session that takes the slot loads it again before it gets its lease, so the load is not in the writer and not in a hook limit (G92). With no live write runtime, a write session gets `server_busy`. With no live shared thread, a job stays in its table and an `after` run stays in the backlog. A shared slot has at most one load at a time. While calls wait for a place, the pool itself loads the empty slot again one load limit (5 s) after each failed load, so that the calls that wait never wait for ever; each failed load is one `error` event `runtime_start_failed`, not one for each call that waits. With no call that waits, the slot stays empty until the next call.
- **The log budget** (1 MiB of log text) is for each top-level call, on the two kinds. A nested hook call uses the budget of its top-level call. The event `log_budget_spent` comes one time for each call.

### 7.5 The queues and back-pressure

- **The write runtimes** have one queue, served in arrival order. It holds two kinds of session: the session of a client batch that needs hooks, and a server session (section 8.4).
  - Client sessions: at most 1,000 wait, each for 5 s at most (two settings). Beyond either limit the write fails with `server_busy`. The refusal is not stored with the write key, so a retry runs.
  - Server sessions: at most half of the write runtimes (at least 1, and always below the write runtimes, so 0 for 1 write runtime; a setting, section 13) are held by server sessions at one time. 0 server sessions is allowed only for a bundle with no job and no `after` hook: the start, and a reload, refuse such a bundle with 0 server sessions (review 8 of 3a, item 3). A server session beyond that number waits, and it joins the arrival order when one of its kind ends. A server session waits until the earlier of 5 s and the end of its call; then its database call throws `server_busy` in JS. Waiting server sessions do not count in the 1,000: the places of the shared threads bound their number.
  - **The 5 s is wall time.** It counts all that holds the write runtimes: the hooks, and the time that the sessions before it wait for the writer and for the disk (section 8.10). A `server_busy` is not proof that a hook is slow or that the pool is too small.
  - **A slot takes a new session only when its runtime is loaded** (G92). A runtime that is made again (section 7.4) loads after the end of its call, and its slot takes no session until that load ends. A lease that ends at its wall end frees its slot while the engine still runs the cut call; the slot takes no session until the engine ends that call. The wait is in this queue, before the writer, and not in a hook limit. A free slot that is not settled yet counts as room: a client session waits for it also when the queue limit is reached. The queue gives the lowest slot whose runtime is ready, then a dead slot (a new thread), then a slot whose new load failed (the take loads it again first).
- **The shared threads** have places: `floor(total / (1.25 × call memory))` for each thread, at least 1 (at most 102 with the defaults, updated 2026-12-26, G125; the loaded size can lower it further; section 7.4), times the number of shared threads. A place is one call runtime. A runtime that is kept aside (section 7.4) holds a place for good. An idle runtime that is kept for the next call (section 7.3) is inside the places of its thread, and it is dropped when a new call needs its place. A call takes a place on the thread with the fewest calls. A call that finds no free place waits for one: a job as a row of its table, an `after` run in its backlog, and a route of part 3b up to a wait limit that the 3b spec sets, after which it gets `server_busy`. Part 3a has no call that gets `server_busy` for a place. A shared thread starts its waiting route, `stream` route, registry and listener calls before its waiting `after` runs and jobs (g105; before g105 there was no order between the classes). While a started call of a shared thread holds the writer in a transaction, the thread starts no new call, at most for the transaction limit, and one waiting call starts between two holds (G107 of g105). A call whose thread ended before it started its JS goes back to the head of its own class: it is counted at the head before its place on the ended thread is freed, so no other call of its class takes a place before it; a call of the other class does not wait for it. The limit of a call (section 7.4) starts when the call first has a place, at its first attempt; the wait for that first place is not in the limit. From then on the limit covers each later attempt and each wait for a new place: a thread that ends before it starts the call does not give the call more time. For an `after` run and a job (not a seed) this first limit is only the bound of the wait for the start: at its start on its thread the run gets its limit again from there (g105). A call whose bound is past when its start comes runs no JS. A call waits for a place on an event of the pool, and needs no OS thread of its own while it waits or runs. Each class has its own largest number of calls at one time: `after` runs, 2 for each shared thread, at most half of the places, at least 1 (a setting; half of the places before g105); jobs, the job concurrency (section 11.3).
  - **`after` hooks.** Their backlog holds at most 10,000 runs (a setting). A run beyond it is dropped: the log gets an `error` event `after_hook_dropped` with the collection, the operation and the commit number. The write that caused it is not slowed and not failed.
  - **Jobs.** The job runner takes a place before it claims a job (section 11.3). A job that waits is a row in the table, not an entry in memory.
- A write session never waits for a place, and a call on a shared thread never takes a write runtime except as a server session. So calls that wait on the network cannot hold the hooks out, and a constant load of writes cannot starve the other calls.
- No caller waits without a limit, and no call is lost without an `error` event. Section 8.9 has the wait for the writer.

### 7.6 The swap

- `Pool::swap(bundle)` loads the bundle into new runtimes (a new generation), checks its table (section 7.2), then makes the new generation the current one. New calls go to it. A generation has write runtimes and shared threads.
- The old generation takes no new call. A write runtime of it ends when its call ends. An old shared thread ends when its last call ends and its generation has no hold (below). Each call and each lease has a time limit, so the old generation ends by itself.
- A server session of a call of an old generation takes a write runtime of the current generation: the hooks of a write are those of the current code, as for a client write that arrives at that time.
- A queued call starts on the generation that is current when it starts. A job resolves its name in the table of the generation of its place.
- **An `after` run keeps the generation of its commit to its end** (the ruling after review 6 of 3a; it replaces the rule that a waiting run took the hooks of the generation of its place). The generation of a commit is the generation of the write runtime whose session served the write (`Commit::generation`; the writer holds the session until the listener has the commit); a write with no session takes the generation that is current at the commit. The runs of a commit run the `after` hooks of that generation, on a shared thread of that generation, old or current: never one run old and one new. While a write lease of a generation lives, or a run of it waits in the backlog, the generation has a hold, and an old shared thread of it ends only when it has no call and its generation has no hold. When each thread of an old generation ended (a panic, the watchdog), its runs that wait are lost with `after_hook_lost` and the reason `thread_ended`; an old generation is never started again.
- An old shared thread that ends before its last call (a panic, the watchdog) ends its started calls as a current thread does, and is not started again; its jobs that did not start go to the current generation, and its `after` runs that did not start are lost (above).
- A swap whose bundle is refused changes nothing.
- `PoolCounts::old_write` and `PoolCounts::old_shared` count the live runtimes of old generations.
- **The trigger in 3a.** `serve` reloads on the signal `SIGHUP`: with `--prebuilt` it reads the directory again; without it, it builds again. It verifies the manifest, loads the server bundle into a new generation, and then replaces the static site and the pool together, so that a client never gets web files of one build id with server code of another. A build whose schema version differs from the running one is refused with the log event `schema_changed` (a schema change needs the migrations of a start; the install sequence of sub-project 4 lifts this). What a connected client with the old build id gets is not changed by 3a. A reload build goes to its own directory, `<data>/build/reloads/<n>`, and the directory of a reload build is deleted when another build replaced it and no request holds its web files any more (the site owns the directory; review 7 of 3a, item 4); a refused build's directory is deleted at once. One reload runs at a time; a `SIGHUP` while one runs is kept as one more reload (plan 2, E6). The handler of `SIGHUP` is the first step of the binary, before it reads its arguments and sets up its log: a `SIGHUP` never ends the process; one that comes before `serve` is ready is kept, and its reload runs after the ready line; each other command ignores it with the `info` event `sighup_ignored` (review 7 of 3a, item 7). The log events: `reload_requested` (info), `reloaded` (info, with `build_id`), `reload_failed` (error, with `code`: `app`, `build`, `verify` or the code of the refused bundle), `schema_changed` (error); each end event has `started_seq` and `ended_seq` from one counter.

### 7.7 Events for tests

`Pool::settled()` is a future that resolves when no `after` hook run is queued or running. It is the Rust side of `hooks.settled()` of part 3b.

### 7.8 The pool model: how it was decided

**The decision (2026-12-07, the owner).** The hybrid. Write sessions run on write runtimes that take one call at a time (model (a) below). Each other call gets a runtime of its own, and many such runtimes live on one shared OS thread, one running at a time (the threads of model (b) below, with a runtime for each call and not one runtime for all). Sections 7.1 to 7.5 and 8.2 to 8.6 hold the design. The memory limit of a call on a shared thread is 16 MiB, and a shared thread has a total. The owner accepts these results:

1. Criterion 2 below holds for the write sessions of clients only. It does not hold for the callback of `db.transaction` in a call on a shared thread: a loop of another call on that thread can end that transaction with a time-out (section 8.5). A single record write of server code runs its hooks on a write runtime, so a fault on the shared thread of its caller does not end its transaction; the caller can end before it reads the answer.
2. A loop of one call holds the other calls of its shared thread up to the turn limit. The memory limit of a call ends only that call.
3. Module-level state is empty at the start of each call on a shared thread, and each such call pays a new runtime and a load of the bundle. The cost of that load for a real app bundle is not measured; the task that builds the shared threads measures it (section 21, risk 10). (Changed by g105: with the default of 2 idle runtimes for each thread, a call can get an idle runtime with the module state of an earlier call and pay no load.)
4. A waiting call costs more memory than a context would: 139 to 144 MiB of resident memory for 512 waiting calls with a small bundle, and 758 to 773 MiB with a bundle of 153 KB (facts file, section 13.4).

**How the decision changed on that day.** The first decision was option D of the facts file, section 9.6: a context for each call in one shared runtime. The facts of the engine then showed that a call that is stopped leaves its jobs in the one queue of the runtime, that they run in the turn of the next call, and that only the first context of a runtime has `DOMException` (facts file, sections 12 and 13). Five remedies were examined (facts file, section 13.2), and the owner chose a runtime for each call.

**The criteria below, with a runtime for each call.** Criterion 1 is true by the construction: each native function belongs to one runtime, and a runtime has one call; the tests of the engine hold it (section 16.1). Criterion 2 is true for client write sessions, as before; in addition, the memory limit of a call on a shared thread no longer ends another call. Criteria 3 and 4 were measured for a context for each call (`hctx6+2` below: 1.03 times and 99 %), not for a runtime for each call. The set-up of a runtime with its context costs 1.01 to 1.19 times the set-up of a context (facts file, section 13.3), and the end of a call no longer needs a GC of a heap that all calls share. The harness was not run with a runtime for each call; the task that builds the shared threads measures the cost of a call with real bundles.

The rest of this section is the record of the measurement. It was written before the decision, and it keeps the words of that time.

The owner did not fix the rule "one top-level call at a time on a runtime". The first task of the 3a plan measured two models before the pool was built.

**The two models.**

- **(a) One call at a time on each runtime** (section 7.1). A call holds its runtime from its start to its end, also while it waits.
- **(b) Many calls at one time on one runtime.** Each top-level call is an async function on the one thread of its runtime. The calls take turns at each `await`. This is the "async with tokio" of the overall design. The pool still has N runtimes, for the CPU cores, and each runtime has a largest number of calls (a setting).

**The reason.** In part 3b, a route that waits 10 s on `fetch` holds a full runtime in model (a). Eight such routes on a pool of 8 stop all hooks and jobs: each write that needs a hook waits 5 s and then gets `server_busy`.

**What the measurement compares.** The task builds a small form of each model in `crates/ferrobase-js`: enough to load the fixture bundle, to run a `before` hook that makes one `db.get`, and to run a test-only kind of call, the "slow call", which awaits a Rust future that ends after 10 s (it stands for a `fetch` of 3b). The two pools have 8 runtimes. Each run has S slow calls that wait: 0, 8, 64 and 512. Model (a) is also measured with a share of the runtimes that only write sessions can take (a quarter, at least 1). The numbers go into this section. No test asserts them.

| # | Subject | What the task records, for each model and each S |
|---|---|---|
| 1 | Hooks while slow calls wait | 16 connections send writes with one `before` hook for 30 s: the writes for each second, the median and the 99th percentile of the time from the `write` frame to the `writeResult`, and the number of `server_busy` answers |
| 2 | Hooks with no slow call | The same numbers at S = 0, with a hook that only computes (1 ms): the cost when calls share one thread |
| 3 | Memory | The resident memory of the process with the pool at rest, and with S slow calls that wait. For model (a) also the memory and the number of threads of the pool that holds S slow calls with no `server_busy` (8 + S runtimes) |
| 4 | Isolation: what a cut call takes down | Four cuts, each with 64 other calls in flight (write sessions, slow calls, jobs): JS that loops for ever; a call that waits beyond its limit; a call that reaches the memory limit; a call that can never end. For each cut: the number and the kinds of the other calls that fail, if the open transaction of another call rolls back, and the time until the pool serves hooks at the rate of before |
| 5 | The complexity of cancel | The cancel path of each model as a list of states, each state with a test. The tests prove: a cut call makes no database request, no enqueue and no log event after the cut; a cut call in the writer scope frees the writer after one statement at most. For model (b) also: how Rust knows the top-level call of each primitive call, for a handle of the call (`ctx.db`, `tx`) and for a global (`db`, `log`, and `fetch` of 3b). The candidates are an own context for each call in one runtime, and handles only |
| 6 | The cost of one hook call | Risk 4 of section 21, for each model |

**The criteria.** Model (b) is chosen only when each of these is true:

1. Rust knows the top-level call of each primitive call, also of a global. Without that, the writer scope (section 8.6), the span of a log event (section 12.2) and the cancel of one call are not possible for each call.
2. A cut call ends no write transaction of another call.
3. With 512 slow calls that wait, the 99th percentile of the hook time in model (b) is at most two times its value at S = 0, with no `server_busy`. And model (a) cannot do the same, or needs more than two times the memory of model (b) for it.
4. At S = 0, model (b) does at least 90 % of the writes for each second of model (a).

In each other case model (a) stays. Then the share for write sessions becomes a setting of the pool when subject 1 shows that it keeps the hook time below two times its value at S = 0, and the 3b spec says how many slow routes can wait (a larger pool, or a limit for routes).

The task writes the numbers and the result into this section, the owner confirms it, and row 3 of section 18 gets its status.

**The numbers (measured 2026-12-06).** All tables, the method and the noise are in `docs/plans/2026-12-06-js-runtime-3a-facts.md`. Medians of 5 runs, release build, Apple M4 Pro with 14 cores. The machine was busy (load 3.6 to 12), and the 99th percentiles are noisy. The cause found later: the writer of the harness waited for the disk (`synchronous = FULL`), and other disk work stretched its WAL checkpoints (facts file, section 10). So the writes/s and the p99 of this table are disk-in figures. Model (b) was measured in two forms: (ii) handles only, and (i) an own context for each call.

| Number | a (8 runtimes) | a, share 2 | b (ii) | b (i), a new load for each call | a, 8 + S runtimes (`a_big`) |
|---|---|---|---|---|---|
| Writes/s at S = 0 (subject 1) | 9456 | 8910 | 8965 | 3430 | – |
| p99 ms at S = 0 | 8.26 | 16.22 | 16.11 | 23.45 | – |
| p99 ms, `server_busy` at S = 512 | 3.89 †, 22 | 2.78 †, 0 | 16.13, 0 | 56.20, 0 | 7.53, 0 |
| Slow calls that ended in 30 s at S = 512 (the most: about 1536) | 8 (0.27/s) | 6 (0.20/s) | 1536 (51.2/s) | 1184 (39.5/s) | 1495 (49.8/s) |
| RSS MiB, threads with 512 waiting slow calls (subject 3) | 7.73, 14 (only 8 wait) | – | 11.14, 14 | 44.73, 14 | 136, 526 |
| Other calls that fail when a call loops for ever (subject 4) | – | – | 18 (0–19) writes roll back ‡ | 18 (0–19) writes roll back ‡ | 0 (73 runtimes) |
| Other calls that fail at the memory limit (subject 4) | – | – | 2 writes roll back, 3 slow calls, 2 jobs | the same | 0 (73 runtimes) |
| µs for each empty hook call in a batch (subject 6) | 6.84 | – | 7.19 | 97.85 | – |

† Not "while 512 slow calls wait". With write sessions served first (section 7.5), 16 connections that write all the time kept the write queue full, and no slow call started after the first batch ended at 10 s. The same 8 and 6 slow calls ended at S = 8 and S = 64. Jobs and `after` runs take the same path in the queue (not measured).

‡ A race: in some runs a hook's 100 ms deadline on the same runtime stopped the loop early, and fewer writes failed. When the loop runs to its limit, 19 writes roll back in each run (facts file, section 9.4).

**The second session (measured 2026-12-07): the hybrid and a fair queue.** The facts file, sections 9 and 10, has all tables, with the lowest and highest of 5 runs. The writer of the harness ran with `synchronous = OFF` for every subject, because commits that waited for the disk gave two states of the machine in a first session (withdrawn); the runs were interleaved. So the writes/s and the p99 of this table cannot be compared with the table above; the counts can. `h6+2`: 6 write runtimes of model (a) for write sessions, and 2 shared runtimes of model (b) for each other call, with handles only; `hctx6+2`: the same with a context for each call on the shared runtimes. `a_fair`: model (a) with the share for write sessions, and a quarter of the runtimes that serve the other calls first. Medians of 5 runs.

| Number | a | a, share 2 | a_fair | b (ii) | h6+2 | hctx6+2 |
|---|---|---|---|---|---|---|
| Writes/s at S = 0 | 29345 | 29236 | 29280 | 28867 | 29476 | 29166 |
| p99 ms at S = 0 | 0.74 | 0.74 | 0.75 | 0.74 | 0.72 | 0.75 |
| p99 ms, `server_busy` at S = 512 | 0.83 †, 23 | 0.80 †, 0 | 0.74 †, 0 | 0.79, 0 | 0.73, 0 | 0.77, 0 |
| Slow calls that ended in a 25 s window at S = 512 (the most: 1024) | 8 | 6 | 8 | 1024 | 1024 | 1024 |
| Short calls of 10 ms ended in 25 s at S = 512; writes/s at that time | – | – | – | 1,162,741; 24284 | 924,672; 28834 | 281,060; 27258 |
| RSS MiB, threads with 512 waiting slow calls | 7.77, 14 (only 8 wait) | – | – | 11.34, 14 | 11.48, 14 | 46.11, 14 |
| Other calls that fail when a call loops to its limit | – | – | – | 19 writes roll back | 0; the calls of its shared runtime wait until the loop ends (2 s) | – |
| Other calls that fail at the memory limit | – | – | – | 2 writes roll back, 3 slow calls, 2 jobs | 0 writes; 16 slow calls and 8 jobs (the calls of its shared runtime) | – |

† Not "while 512 slow calls wait". In `a` and `a_share`, no slow call started after the first ones ended at 10 s. In `a_fair`, 8 ended (measured); by reading, the 6 that started before the writes and 2 that 2 runtimes took at 10 s: under write load it runs at most the share (2) at one time, so its rate is 2 for each length of a call.

Subject 5: model (a) has 6 cancel states, model (b) has 7; each state has a test. With handles only, a global of a cut call runs after the cut, and a global `db` of another call joins the transaction of a hook.

**The result (the owner decides).** Criterion 1: false for (ii), true for (i). Criterion 2: false for (ii) and (i). A loop holds the one thread of a shared runtime (a property of the model); at the memory limit the other calls fail because the runtime is recreated (section 7.4), and the limit and the heap belong to the whole runtime, not to a context. Criterion 3: true for (ii): model (a) with 8 runtimes or with the share starves the slow calls, and model (a) that serves them needs 12 times the memory; false for (i) as measured (2.4 times, a disk-in figure). Criterion 4: true for (ii) (95 %), false for (i) as measured (36 %, a disk-in figure). The (i) numbers measure a new load of the bundle for each call; a pool of contexts on each runtime was not measured. Criterion 2 is false for each measured form of model (b), and section 7.8 asks that each criterion be true; the owner decides whether that rejects model (b) (option E of the facts file, section 9.6). Model (a) with the queue of section 7.5 starves calls that are not write sessions under constant write load. The data does not show whether the share for write sessions keeps the hook p99 below two times its value at S = 0 while slow calls wait. **The hybrid (measured 2026-12-07, second session).** Write sessions on runtimes of model (a), each other call on shared runtimes of model (b). With handles only on the shared runtimes (`h6+2`): criterion 1 false on the shared runtimes (tested there: a global of a cut call still runs after the cut), but a global `db` there never joins a hook's transaction (tested); criterion 2 true for client write sessions (0 failed writes for each cut, and tests); criterion 3 true (p99 1.01 times, 0 `server_busy`, the most slow calls ended); criterion 4 true (100 %). With a context for each call on the shared runtimes (`hctx6+2`): criteria 1, 3 and 4 measured true (1.03 times; 99 %), criterion 2 true by reading (the same runtime loop; its subject 4 was not run). Its costs: 46.11 MiB for 512 waiting calls against 11.48, and about 124 µs more thread time for each call on a shared runtime (3.3 times fewer short calls). That cost is for a new context and the harness's script of about 50 lines, compiled for each call, not for an app module; the product cost needs its own measurement in the task that builds the shared pool. Criterion 2 holds only while no transaction of a call on a shared runtime runs on that runtime: a record write with hooks from a slow call, a job or an `after` run must take a write runtime for its hooks (section 8.4 changes), and `db.transaction` there is refused or accepted at risk. A loop on a shared runtime holds each call on that runtime until its limit; the memory limit ends each call on it. Model (a) with a fair queue (`a_fair`) does not starve the other calls to zero, but under write load it runs at most its share of them at one time, and a slow call still holds a whole runtime. In this session, model (b) also met criteria 3 and 4 (1.07 times; 98 %), and a loop that runs to its limit rolled back 19 writes of other calls. A finding: the product writer waits for the disk (`synchronous = FULL`), and a wait of the writer holds the places of the write sessions, so a `server_busy` after the 5 s of section 7.5 can come from the disk and not from JS (facts file, section 10). The effect depends on the model (by reading): in model (a) and in the write runtimes of a hybrid a place is a whole runtime, in model (b) one of 8 × 128 places. So with the disk in, `server_busy` would rank model (b) best, then model (a) and a hybrid with 8 write runtimes, then `h6+2` (6 write runtimes) worst; the one `server_busy` from the disk that was measured (10, first session) came from `h6+2`. The criteria 3 and 4 above for the hybrid hold with the disk out of the writer; with the disk in, the hybrid's answer to criterion 3 is not measured: in a session of 10 runs with `synchronous = FULL`, no run of `b` or of a hybrid had `server_busy`, and `b` had the lower p99 (facts file, section 9.7). For options C and D, the number of write runtimes must be chosen with the disk in mind. The facts file, section 9, has the options and what each changes in the plan. When this paragraph was written, the model, the queue and the default of `PoolSettings::write_share` were open. The decision at the top of this section closed them: option D, arrival order on the write runtimes, and no `write_share` (the write runtimes are the share).

**What each section assumed, and what changed under model (b).** This table was the plan for model (b). Sections 7.1 to 7.5 and 8.2 to 8.6 now hold the text for the hybrid. The API of section 6, the hooks of section 9, the database primitive of section 10, the job table and the errors of section 14 are the same in the two models.

| Section | Under model (a), the working assumption | Under model (b) |
|---|---|---|
| 7.1 | One top-level call for each runtime | Many top-level calls for each runtime, up to a setting (`--runtime-calls`). The pool gives a new call to the runtime with the fewest calls. One thread for each runtime stays |
| 7.3 | "Idle at the end of a call" and `floating_promise` are facts of the runtime | They are facts of one call, so they need criterion 1. Module-level state is seen by calls that run at the same time, not only one after the other |
| 7.4 | A cut call loses its runtime. No other call is on it | A recreation ends each call on the runtime. Each one fails as a server error: a client write is not stored, so its retry runs; an `after` run is lost with an `error` event; a job run counts as an attempt. A call that waits at its deadline is cancelled with no recreation when subject 5 proves that cancel; else the runtime is recreated. JS that runs beyond a deadline stops each call of the runtime until the interrupt |
| 7.5 | A call waits for a free runtime | A call waits for a free place on a runtime. The classes, the limits and the codes stay |
| 7.6 | The old generation ends when its calls end | The same |
| 8.2, 8.4 | Lock order: runtime, then writer. A hook chain uses the runtime of its write | Lock order: a place on a runtime, then writer. A hook chain runs on the runtime of its write, between the turns of the other calls |
| 8.6 | Rust knows the writer scope of each runtime | Rust knows the writer scope of each call (criterion 1) |
| 8.7 | A time-out recreates the runtime of the hook | As 7.4. Criterion 2 decides if a write session can share a runtime with other calls |
| 11.3 | Job permits: half of the runtimes | Job permits: a number of calls |
| 12.2 | The thread of the runtime runs inside the span of its one call | The span is entered at each turn of a call (criterion 1) |
| 13 | Pool size | Pool size, and calls for each runtime |
| 15.2 | No call sees the memory of another runtime | The same. Calls on one runtime share its memory limit |
| 16.1 | The tests of the limits use one call | The tests of subject 4 and subject 5 stay as tests of the pool |

## 8. The write path with hooks

This section is the thread model. It names the code of `crates/ferrobase-data/src/database.rs` that changes.

### 8.1 Today

`writer_loop` runs on one OS thread. It owns the writer connection. `write_batch` opens an `IMMEDIATE` transaction, runs `apply` for each `Op`, runs `stamp`, stores the sequence number and commits. `apply` calls `run_hook`, which calls a `Hooks` object. That object is a QuickJS runtime that lives on the writer thread (`HooksFactory`), and a hook is a synchronous function with no database access.

### 8.2 The model

- **JS never runs on the writer thread.** A hook runs on a pool runtime, on that runtime's thread.
- **The writer thread drives the hook.** When `apply` reaches a hook, the writer thread sends the call to the runtime of the batch, and then serves that hook's database requests on the open transaction until the hook's result comes. Meanwhile the writer does nothing else: the transaction stays open, and every other `WriterCommand` waits in the channel, as it does today while a hook runs.
- **The lock order is: a place on a shared thread, then a write runtime, then the writer.** A write that can need a hook takes its write runtime before it takes the writer. `db.transaction` in a call on a shared thread takes its write runtime before its command goes to the writer, and never later. So the writer never waits for a runtime, and a write runtime never waits for a place. A full pool cannot stop the writer, and the order has no cycle.
- **Why there is no deadlock.** A call on a write runtime is a guard or a hook. It never asks for a place: an `after` run goes to a backlog through a listener that never waits (section 9.4), and an enqueue is a row. The writer never asks for a runtime: each session comes with its command. Each holder of the writer has its session already, so it ends by itself: a batch after 5 s of hook time at most, a transaction after 1 s. The one way to make a deadlock is a session that is taken after its command holds the writer; the rule above forbids it, and a test holds the rule (section 16.1).

### 8.3 Types

`ferrobase-data` stays free of JS. It gets these types, and `ferrobase-js` implements the traits:

- `Authority`: `Full`, or `User(User)`. It replaces the `user: &User` parameter of `apply` and of the query functions (section 10).
- `Origin`: the request id, the caller (`Option<User>`), and the depth of the hook chain.
- `HookSession` (a trait): one write runtime, held for one transaction. `fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: HookDeadline) -> HookOutcome`. `HookDeadline` has `cpu: Option<Duration>` (the CPU budget of the call) and `wall: Instant` (its wall end). `HookOutcome` has `reply: Result<HookReply, HookError>` and `cpu: Duration` (the CPU time that the call used, section 8.7). `HookError::Timeout(TimeoutKind)` tells which end came: `Cpu` or `Wall`. The implementation in `ferrobase-js` (`Lease`) sends the call to the runtime's mailbox and loops on a channel: a `TxRequest` from the hook goes to `tx.serve(request)` and the reply goes back; the hook's result ends the loop; `recv_timeout` ends it at the wall end. (Changed 2026-12-22: the deadline was one `Instant` of wall time, and the result had no CPU time.)
- `TxServer`: what the writer does for a `TxRequest` on the open transaction: `get`, `find`, `create`, `update`, `delete`, `batch`, `sql`, `check` (for `can` and `authorize`), `enqueue`.
- `ServerCode` (a trait): what the sync server and the binary hold. `fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy>` takes a runtime when the batch can need one, and `fn guard(&self, session: &mut dyn HookSession, user: &User, ops: &[Op], old: &[Option<Row>]) -> Result<(), WriteError>` runs the guards (section 9.1). `ferrobase_js::Pool` implements it. The traits say nothing about the kind of a runtime. `ferrobase_js::Pool` also gives a session to its own primitives (`Pool::server_session`): the write runtime of a write or a transaction that a call on a shared thread makes.
- `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks` and `HookError::Rejected(String)` in their present form are removed, and so is `crates/ferrobase/src/hooks.rs`.

### 8.4 One batch, step by step

A client's `write` frame (`Connection::write` in `crates/ferrobase-sync/src/server.rs`):

1. The sync server asks `ServerCode::session(ops)`. It gives a session when a collection of the ops has a `guard` or a `before` hook, or when the bundle has any `beforeCommit` hook (a foreign-key action can change another collection). Otherwise it gives none, and the batch runs with no JS, as a batch with no hook does today.
2. With a session, the guards run (section 9.1). A rejection ends the batch here.
3. `Database::write_keyed_with(authority, origin, key, ops, session)` sends `WriterCommand::Write`, which now carries the authority, the origin and the session.
4. `write_batch` is split into three functions: `begin_batch` (the transaction, the key lookup, the sequence number), `apply` (as today, for each op), and `finish_batch` (the `beforeCommit` hooks, `stamp`, the stored sequence number, the write key, the commit).
5. In `apply`, `run_hook` is replaced by `run_before_hooks`: for each `before` hook of the collection and operation, in order, `session.call(…)`. The checks around it stay in their order: the row rule, the field write rules, the type check, the hooks, then `normalize`, `check_types` again, the unchanged `id`, `check_relations`, and the statement.
6. After the commit, the writer builds the `Commit` (with its `Origin`) and calls `on_commit`, as today. The session ends and its runtime is free.

A write of server code outside a transaction (`db.create` in a job or an `after` hook) is the same from step 1, with these differences. The caller is a call on a shared thread. The pool gives the write a **server session**: a write runtime, taken from the queue of section 7.5, only when a client batch with the same ops would get a session (step 1). For `db.as(user)`, the guards run on that write runtime (step 2). The JS of the caller waits on the promise of the write and runs no part of the transaction. A write that needs no session goes to the writer with none. When no write runtime is free in time, the database call throws `server_busy`.

A hook chain uses one runtime at any depth: the write runtime of its session. A write that a hook makes runs its hooks on the same write runtime, one level deeper, while the outer hook waits. A hook chain never runs on the runtime of a call on a shared thread.

### 8.5 An explicit transaction

`db.transaction` sends a new command, `WriterCommand::Transaction`, with the origin, the session and a channel of `TxRequest`s. The session is a server session (section 8.4). The call takes it before the command goes to the writer, when the bundle has a guard, a `before` hook or a `beforeCommit` hook; else the transaction has a session of no hooks, which holds no runtime. The callback runs in the runtime of its call, on its shared thread. The call waits for "begun" until its own end at most; when its end comes first, its handle is dropped and the writer rolls back when it reaches the command. The writer runs `begin_batch`, answers "begun", and serves the requests of the channel: a record write runs `apply`, with its hooks through the session. A `commit` request runs `finish_batch`. A `rollback` request, a closed channel or the limit rolls back. A `commit` that comes after the end of the 1 s is refused as every other request after the end: `hook_timeout` with the reason `db_transaction`, the transaction rolls back, and a later request gets `transaction_closed`. A `rollback` after the end answers as asked (`Done`): the transaction rolls back. The 1 s limit counts from "begun". The hooks of a record write on `tx` run under the hook limits of section 8.7, inside the 1 s.

**What another call can do to it.** The callback shares its thread with the other calls of its shared thread. A turn of another call can hold the callback for the turn limit (1 s) at most; then the transaction rolls back (the limit of `db.transaction`) and the call fails; a job runs again. A thread that ends (section 7.4) ends the call, and the dropped handle rolls the transaction back. The memory of another call cannot end it: each call has its own heap. No write session of a client is touched, and the writer is held for the 1 s of `db.transaction` at most.

### 8.6 The writer scope

A **call** is in the writer scope while a transaction of it is open: during a `before` or `beforeCommit` hook, and inside a `db.transaction` callback. Rust knows the scope of each call: on a write runtime the call is the one session of the runtime; on a shared thread it is the one call of the runtime. Two calls on one shared thread have each their own scope: one can be inside `db.transaction` while the global `db` of the other works. In the scope, a primitive that is not on the list of section 6.4 throws `unavailable_here` before it does anything. The message names the primitive and says why ("fetch is not available while a transaction is open: the call holds the single writer").

### 8.7 Time limits, time-outs and rollback

The hooks of one transaction have three limits of CPU time and one limit of wall time. Each is a setting.

| Limit | Default | What it covers | Counts |
|---|---|---|---|
| The record limit | 100 ms | The `before` hooks of one op, together: the hook chain of one record. An op is an op of a client batch or of `db.batch`, one record write of server code, or one record write on `tx` | CPU time |
| The commit limit | 100 ms | The `beforeCommit` hooks of one collection in one transaction, together | CPU time |
| The transaction limit for hooks | 5 s | All `before` and `beforeCommit` hooks of one transaction, together | CPU time |
| The wall limit for hooks | The transaction limit for hooks (5 s) | All outermost `before` and `beforeCommit` hook calls of one transaction, together: the backstop of the three limits above | Wall time |

- **What the CPU limits count** (owner decision, 2026-12-22). The CPU time of a hook call is the CPU time of the runtime thread in the turns of the call and of its nested calls, plus the CPU time of the writer thread while it serves the database requests of the call. A serve is charged one time, to the outermost call, when its answer goes back. A serve that contains nested serves charges its own time less the time that the nested serves charged. A write that a hook makes, and the hooks of that write, count inside the limit of the hook that made it; they get no limit of their own. The time of the batch's own statements is not counted. The thread CPU clock is `clock_gettime(CLOCK_THREAD_CPUTIME_ID)` (through `nix`, on Linux and macOS). The reason: before this change each limit counted the wall time of a call, from the send to the result. On a loaded server, the time in which the runtime thread waits for the OS scheduler counted too. A trivial hook (its JS ran in less than 0.1 ms) got `hook_timeout` at a load of 131, and a batch of 500 rows at a load of 20 could lose 6 s to the scheduler. A write failed for no fault of its hook.
- **The wall limit for hooks** counts the wall time of each outermost hook call, from the send to the result, for all the outermost calls of one transaction together. Its own count is the reason that a hook that blocks or waits still ends. The default is the transaction limit for hooks, and it follows a given `--transaction-hook-limit-ms` when `--hook-wall-limit-ms` is not given. So the longest hold of the writer does not grow (a writer hold stops each write of the instance). A given value below the transaction limit for hooks refuses the start, with a message that names the two flags.
- The deadline of a hook call has two ends, and the call ends at the first. The CPU budget is the smallest rest of its CPU limits: the record limit (less the CPU time of the earlier hooks and guards of the op) or the commit limit, and the transaction limit for hooks. The wall end is the earliest of the rest of the wall limit for hooks and the end of `db.transaction` when there is one. The wall end of an op is set at the first hook call of the op.
- **How the engine checks the CPU budget.** The engine holds, for the outermost call of the chain, an end on the thread CPU clock of the runtime thread, less each charge of a serve. CPU time cannot pass wall time on one thread, so the interrupt handler reads the CPU clock only when the wall time since its last read reaches the rest of the budget. A short hook reads the CPU clock only at the edges of its turns. The engine checks the two ends at the start of each turn (before any JS) and at the end of each turn (before it sends the requests of the turn).
- **A reload of a write runtime** that a call needs (the runtime was recreated) runs before the call, and the engine reads the start CPU of the call after it. So a reload does not use the CPU budget of the hook. The reload is inside the wall time of the call: a load time-out inside a hook call ends it with the limit `hook_wall`.
- **A statement that runs past its end** (G93, 2026-12-23). The end of `db.transaction` and the wall end of a hook stop a statement that runs, not only the next request: a find, an aggregate, a check, and the SQL of a record write (also a cascade). Each request of server code that the writer serves runs under SQLite's progress handler of its end. The ends nest (a request of a hook inside a request of a transaction, a raw statement inside a request): the writer keeps a stack of the active ends, and the drop of an inner end puts back the handler of the end below it. A request whose handler stopped a statement is the fatal `hook_timeout` with the limit of its end, whatever error the statement gave, and the transaction rolls back. So a statement near its end can fail where it passed before. The op SQL of a client batch with no hook, a system write, the DDL of a migration and the commit have no such end, so they run with no handler.
- **Raw SQL in a hook.** The progress handler stops a statement at the wall end of the hook scope, not at the CPU budget. The CPU time of the writer for the statement is charged when the serve answers, so the next turn ends the hook. One long statement can run past the CPU budget, inside the wall end.
- **Fail closed.** A thread CPU clock that cannot be read counts the wall time of that call against its CPU budget, as before this change. A zero budget, or a wall end that is past, refuses the call before it starts. A wall end too far for an `Instant` becomes a far time; a CPU budget that was given never becomes "no limit".
- **A held clock.** A test clock whose limits are held (`FrozenTimer`, `--test-held-limits`) gives a constant CPU time, so no CPU limit ends, and no wall limit ends by real time.
- **What stays wall time.** The limit of `db.transaction` (1 s from "begun" to the commit, with the JS of the app and the waits inside), the call limit (it counts awaits by design), the turn limit (a bound of fairness on a shared thread, which drives the watchdog), the wall backstop of the load limit (section 7.2), the data step of a migration, the waits in the queues, and the end of the call for the guards of `db.as(user)`. None of them is a limit of one hook call.
- **A batch of 500 rows passes.** An import of 500 inserts with one `before` hook runs 500 hook calls on one runtime. Each record has its own 100 ms. Together they have 5 s of CPU time and 5 s of wall time: 10 ms for each record as a mean. The limit of one record does not shrink with the size of the batch. The time in which the threads wait for the OS scheduler counts only in the wall limit for hooks.
- **`db.transaction` and its 1 s.** The 1 s is the wall time from "begun" to the commit. It counts all: the JS of the callback, the statements and the hooks. The hook limits apply inside it, so in an explicit transaction the 1 s usually ends first. The reason for the two sizes: in an explicit transaction, JS of the app runs between the statements while the writer is held; in a batch, the writer runs the ops one after the other with no JS between them but the hooks. So a large import is a `db.batch` (or a client batch), not a `db.transaction`. An import that needs an explicit transaction is a chain of job steps, or has a larger `--transaction-limit-ms`.
- **Ruling (G112, 2026-12-25): the limit of `db.transaction` counts CPU time, with a wall backstop.** It replaces what sections 8.5 and 8.7 say about "1 s from begun to the commit". `--transaction-limit-ms` (1 s) is now CPU time: of the writer thread since "begun" (it waits for the requests off the CPU), and of the JS turns of the call that holds the transaction. The new `--transaction-wall-limit-ms` (3 s, or the CPU limit when that is larger) bounds the wall time that one transaction holds the writer; the hold of starts (G107) lasts to it too. The CPU end has the limit `db_transaction`, the wall end `db_transaction_wall`. With no CPU clock, wall time counts. A raw write and a user read outside a transaction keep the wall limit `db_transaction`. Some CPU time is not in the CPU limit, and the wall backstop bounds it: the JS of the hooks of its writes (it counts in the hook limits), the turns of the holding call between the writer's "begun" and the arrival of that answer, and a turn that runs while a request of the same call is already at the writer (it is added at the end of the turn, so that request does not see it).
- When a limit ends, `session.call` returns `HookError::Timeout(TimeoutKind)`: `Cpu` when the CPU budget was used up, `Wall` when the wall end came. The writer maps `Cpu` to the CPU limit of the deadline and `Wall` to the wall limit of the deadline. It rolls the transaction back, answers `hook_timeout`, and goes to the next command. It does not wait for the JS to stop. The interrupt handler stops JS that still runs, and the write runtime of the hook is recreated (section 7.4). Hooks run only on write runtimes, so no other call is ended. A database request that comes late from that hook finds its transaction closed and gets an error. The `error` event has the field `limit`: `record`, `commit`, `transaction`, `db_transaction` or `hook_wall` (and `guard` or `guard_batch` for the guards, section 8.9). The client sees `hook_timeout` for each of them, and its retry rules do not change. Server code that catches the error of a database call in a hook sees the same name in `reason`.
- A hook call that ends with its result after it used more CPU time than its budget is accepted (the engine checks the budget at the end of each turn, also when the call settled, so the excess is only the time from that check to the end of the call). The next call that shares the used-up limit has no budget and is refused before it starts: the next hook or guard of the same op for the record limit, the next `beforeCommit` hook of the same collection for the commit limit, and each later call of the transaction when the transaction limit for hooks is used up. The next op gets a full record limit, within the rest of the transaction limit for hooks.
**What holds the single writer, and for how long in the worst case** (default settings):

| Holder | Longest hold |
|---|---|
| A client batch, a `db.batch`, or one record write | 5 s of wall time of hooks (the wall limit for hooks), plus the time of the batch's own statements. The change of 2026-12-22 to CPU time does not change this row |
| A `db.transaction` | 1 s from "begun" to the commit, with all inside, also when another call holds the thread of its callback |
| A raw write outside a transaction | 1 s: the progress handler stops the statement at the limit of `db.transaction` |
| An enqueue outside a transaction, a job claim | One small statement |

To each row, add the time in which the progress handler stops one SQLite statement, and the time that the commit waits for the disk (section 8.10). Section 8.9 has the back-pressure that follows.

- When the CPU time of the hooks of one transaction goes above one fifth of the transaction limit for hooks (1 s), the log gets one `warn` event `hooks_slow` with the collections, the number of hook calls and the CPU time, so that the operator finds the hook before it reaches the limit.
- A hook that throws, returns a wrong value, or reaches the memory limit fails the transaction the same way, with the codes of section 14.
- A Rust panic in the hook path fails only its batch, as `run_hook` does today.

### 8.8 Re-entrancy and depth

- A record write inside a hook runs `apply` again, on the same transaction, through `TxServer`. Its hooks run through the same session, one level deeper.
- The depth is a field of `Origin`. A client write and a job start at 0. A write made by a hook has the depth of that hook plus 1. An `after` hook has the depth of the commit that caused it plus 1, so a loop through `after` hooks is also bounded.
- A write at a depth above 8 fails with a server error that names the chain of collections. The transaction rolls back.

### 8.9 Guards, and the back-pressure of a held writer

- **Guards.** The guards of one op have 100 ms of CPU time together (`--guard-limit-ms`, limit `guard`). The guards of one batch together have a CPU limit of the size of the transaction limit for hooks (5 s), with its own count (limit `guard_batch`): a sum of the CPU time of the guard calls, as for the hooks. Before 2026-12-22 the two counted wall time, and the limit of the batch was a wall end from the first guard. The CPU time of a guard is counted as in section 8.7. The wall time of the guards of one batch has the wall limit for hooks (5 s), with its own count (limit `hook_wall`). In a guard of `db.as(user)` the end of the call is a further wall end (limit `guard_batch`). Guards run before the transaction: they hold the write runtime of the batch and not the writer.
- **Back-pressure.** While a transaction holds the writer, each other `WriterCommand` waits in the channel, in order, as today. These limits stop the wait from growing without an end:
  - A write that can need a hook takes its write runtime first (section 8.2) and holds it while it waits for the writer. So at most W sessions wait for the writer (W is the number of write runtimes). The next session waits in the queue of the write runtimes, for 5 s at most, and then gets `server_busy` (section 7.5). The refusal is not stored, so the client's retry runs.
  - A write of server code (in an `after` hook or a job) that needs a session waits for a write runtime first (5 s at most, then `server_busy` in JS), and then for the writer inside the limit of its call (10 s). At most half of the write runtimes serve such writes at one time, so client writes always have write runtimes. When the limit of the call ends first, the call fails as a time-out. A job then runs again later (section 11.4).
  - **No write commits after the end of its call** (a ruling, 2026-12-10). It applies to each write of a call on a shared thread: a record write outside a transaction (`db.create`, `db.update`, `db.delete`, `db.batch`, and those of `db.as(user)`), a raw write of `db.sql` outside a transaction, and each request of `db.transaction`, its commit too. (A write that a hook makes is part of the transaction of its hook; the hook limits end it with that transaction. The start of `db.transaction` commits nothing: a transaction whose call ended rolls back when its handle is dropped. Plan 2 adds the enqueue outside a transaction, which takes the same rule.) Each such write has a claim (`WriteClaim`) that the writer takes when it begins the write and again at its commit step, the last step before SQLite's `COMMIT`.
    - At the limit of the call: a write that the writer has not begun does not run: no hook, no row, no commit. A write that the writer has begun runs to its answer, and the end of the call waits for that answer; the hook limits of section 8.7, and the limit of `db.transaction` for its requests, bound the wait. The call then ends with its time-out, after the answer. So a write of a call that timed out either committed before the end or did not run. A request of `db.transaction` that the writer has not begun ends the transaction, which rolls back.
    - When the future of the call is dropped (its caller drops it: a stop of the server or of the job runner): the drop cannot wait. A write that the writer has not begun does not run, and a write that the writer has begun rolls back at its commit step. **The limit of the rule:** a drop that comes after the writer passed the commit step of a write does not stop it. Only SQLite's `COMMIT` of that write is left, and the write was decided before the drop. A drop cannot wait for it, because a drop is not async, and a block of the thread that drops would hold a thread of the async runtime. For a job this is the at-least-once case below: the job runs again, and its write keys (plan 2, Task 2B) give the stored answer.
    - A thread end or a pool stop does not drop the future: a write that waits for the writer gets its answer first, and the call ends after it.
  - **A job is at-least-once.** A job step that ends at its limit after a write committed runs again, and the write runs again with it. Each write of a job run gets a write key from the job id and the write's order number in the run, so that a write that committed in an earlier run of the job is not made two times (owner decision, 2026-12-10; plan 2, Task 2B "Job write keys").
  - A client write that needs no hook takes no runtime. It waits in the channel with no limit of its own, as today; part 3a does not change that. The commands before it bound its wait: W sessions at most, and the writes with no hook, which hold the writer for their statements only.
- **The worst case.** A client that can send batches whose hooks use the full 5 s holds the writer for 5 s for each batch. For that time the server commits no other write. With defaults, a write session that waits behind W such batches gets `server_busy` after 5 s in the queue. The cure is the setting: a smaller transaction limit for hooks gives a shorter hold and fails the large batch earlier.

### 8.10 The writer and the disk

The owner decided this section on 2026-12-07. The measurement is in the facts file, section 11. The owner's decisions and the rulings are rows W1 to W10 of section 18.1.

- **The setting.** The writer connection of the server runs with `synchronous = NORMAL`, in WAL mode. SQLite's automatic checkpoint stays as it is: in line, in a commit of the writer, at 1,000 pages of the WAL (SQLite's default). There is no checkpoint thread, and `wal_autocheckpoint` is not made larger. Linux is the production system. macOS is not, and part 3a does no `fullfsync` work.
- **What "durable" means.** A commit whose answer went out, and whose `seq` was published, survives a crash of the server process. A power loss or a crash of the operating system can lose the last commits: those after the last sync of the WAL. SQLite syncs the WAL before each checkpoint, so in the usual case the loss is at most about 1,000 pages of commits, and at most the WAL ceiling (below). The database is not damaged: SQLite gives the state of an earlier commit. All the rows of one transaction are lost together or kept together: the record changes, the write key, the tombstones and the job rows. So after such a loss a published `seq` has rolled back, and a later commit can take the same number with other changes.
- **The sync contract after a stop that was not clean.** Reconnect by sequence number is correct only while the numbers grow (the 2a spec, `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`, section 8). So after a stop that was not clean, the server writes a new database id before it accepts a connection. It uses the function behind `ferrobase data new-id` (`replace_database_id`). The id is a part of the session fingerprint. What a client sees is the existing path of the 2a spec for another database, with no new message: `ready.resumed` is false; the client sends each `sub` with no `since`; each gets a snapshot, and the client replaces the rows of that subscription; a key subscription sends its values again. A change that a client got from a lost commit goes away with the snapshot. A write whose `writeResult` the client got is not sent again: when its commit was lost, the write is lost, and the owner accepts that. A write with no answer is sent again with its key; when the key was lost with its commit, the write runs again.
- **How the server knows that a stop was not clean.** The table `_meta` gets the row `open`. `Database::open` does these steps on the writer connection, before any other work:
  1. The connection starts with `synchronous = FULL`.
  2. In one transaction: when the row `open` is there, the last stop was not clean, and the transaction replaces the database id; then the transaction writes the row `open`. The log gets the `warn` event `unclean_stop` when the id was replaced.
  3. The commit of that transaction waits for the disk. So the row is on the disk before the first commit of this run is published.
  4. The connection changes to `synchronous = NORMAL`.
- **An orderly stop** removes the row: after its last command, the writer sets `synchronous = FULL`, deletes the row `open`, commits, and closes the connection. A drop of the `Database` is an orderly stop. `serve` makes an orderly stop on `SIGTERM` and on `SIGINT`: it stops the listener, closes the database, and ends the process. It does not wait for a call of server code (section 3). (The merge with 2c, 2026-12-11: before the database closes, `serve` closes each sync socket with 1001, "the server stops", as the final stop of `dev` does, with a bound of 30 s. A write on the way then gets its real answer or none, never the `server_busy` of a closed writer, which would make a queued write with a later write on the wire end as overtaken.) A stop in any other way (a kill, a panic of the writer thread, a power loss) leaves the row.
- **Each failure of the mark goes to the safe side.** A delete of the row that did not reach the disk gives a resync that was not necessary. The write of the row cannot be lost after a publish, because step 3 comes first. The server cannot tell a crash of the process (which loses no commit) from a power loss, so each of them gives a new id and a full resync of each client.
- **Tests** open the database with `Durability::Off` (`synchronous = OFF`), so that their commit rate does not depend on the disk. The mark works in the same way there.
- **A long read and the WAL.** A read on a reader connection holds its view of the database from its first statement to its end. While a read holds an old view, a checkpoint cannot go past it, the WAL cannot start again at its beginning, and the WAL file grows with each commit (measured: gigabytes in 20 s at the full write rate, when the WAL never starts again).
  - **The ceiling** is a size of the WAL file: 256 MiB (a setting, `--wal-ceiling-mb`). The writer sets `journal_size_limit` to the ceiling, so SQLite cuts the file back when the WAL starts again. A file above the ceiling then means a WAL above the ceiling now. The writer reads the size of the file after each commit.
  - **A stop round.** When the file is above the ceiling, the writer stops each read that runs on a reader connection at that moment, with SQLite's interrupt. The log gets the `warn` event `reads_stopped` with the number of reads and the size. The next round comes when the file has grown by one more quarter of the ceiling. The writer cannot know which read holds the WAL, so it stops them all; a short read costs little to send again. A read that is between two statements at a round is not stopped by that round.
  - **Which reads.** The reads on reader connections: the snapshot and the delta of a `sub` and of a key subscription, an aggregate, the `old` records for the guards of a batch, and the reads of server code outside a transaction (`db.get`, `db.find`, a read-only `db.sql`, `can`, `authorize`). A read of a hook or of `db.transaction` is on the writer connection and is never stopped by this rule.
  - **The error** of a stopped read is `server_busy`, with the message "the server stopped this read; send it again".
  - **The retry.** A client sends a `sub`, a `keys` frame or an `agg` again when it gets `server_busy`, with the wait that it has for `rate_limited` (1 s, doubled each time), and with no error for the app. After 5 answers of `server_busy` in a row for one frame, the app gets the error (the bound that the client has for `storage`). In server code the database call throws `server_busy`: a job fails and runs again by its retry rule; a guard that does not catch it fails closed, the write gets `server_error`, and nothing is stored with its key, so the app can send the write again (the client does not, section 14.2). When the read of the `old` records of a client batch is stopped, the write gets `server_busy`, which is not stored.
- **The wait for a write runtime is wall time.** The 5 s of section 7.5 count the time that the sessions before a write wait for the writer, and so the time that the writer waits for the disk at a commit or at a checkpoint. On the measured machine no commit took more than 100 ms in any variant (facts file, section 11). The storage of a production system is not known, so a `server_busy` there can come from the disk.

## 9. The hooks

### 9.1 `guard`

- **When.** Before the transaction of the write starts, for each op of the batch whose collection and operation have a guard. For a client batch and for a write through `db.as(user)` outside a transaction.
- **Context.** `user` (never null), `authority` (always `user`: a guard runs only for a user's op), `origin` (that of the write of the op: `client` for a client batch, `server` for a `db.as(user)` write of server code, `hook` for a `tx.as(user)` op that a hook makes; ruling 41 of section 22.1), `values` (for `create`: the record as sent; for `update`: the fields to set; for `delete`: absent), `old` (for `update` and `delete`: the stored record; null when the record does not exist yet or is made by an earlier op of the same batch), and `db` (the caller's view: `get` and `find` of `db.as(user)`; it has no write).
- **Result.** It returns nothing to allow. It throws `reject(…)` to reject. Any other return value and any other throw fail the batch as a server error: a guard fails closed.
- **It cannot change the write.** `values` and `old` are frozen.
- `old` is read on a reader connection before the transaction (`Database::stored_rows(user, ids)`). The read rule of the caller decides whether there is an `old`: for a record that the caller cannot read, `old` is null, as for a record that does not exist. A record that the caller can read is given with every field (full authority: no field read rule applies). The record can change before the transaction reads it again. So a guard is a check of the request against the caller (reject a forged sender); a rule of the data (the last owner) belongs in a `before` hook.
- A guard runs before the row rule. For a record that the user cannot read, `old` is null, as for a record that does not exist (section 6.6, "No existence oracle"). So a guard cannot tell the user that such a record exists. A user who can read the record but cannot write it can learn from a guard's message what the rule would say; the user knows that the record exists already.
- For `tx.as(user)` inside a transaction there is no "before the transaction": the guard runs before its op, inside the transaction. Its CPU time counts in the record limit of that op, and it has the deadline of the op (section 8.7).
- **Limits.** Section 8.9.
- Not for full-authority writes, and not for raw SQL.
- **A repeat of a write key.** A repeat whose key has a stored answer gets that answer: no guard and no hook runs. A repeat that comes while the first attempt of the key is in the writer (sent again on a new socket, or by a second client) finds no stored answer yet, so its guards run again; a guard reads only, so this changes nothing. In the writer the key is decided one time: the first attempt commits, and the repeat gets the stored answer with no `before` hook and no second commit (a ruling, 2026-12-10).

### 9.2 `before`

- **When.** Inside the transaction, after the rules and the type check of the op, before its statement (section 8.4, step 5). For client writes, `db.as(user)` writes and full-authority record writes. Not for raw SQL, and not for a row that a foreign-key action deletes or sets to null (SQLite does those inside one statement).
- **Context.** `record`, `old`, `user`, `authority`, `origin`, and `db` (the transaction, full authority). `origin` is that of the write of the op: `client` for a client batch, `server` for a write of server code at depth 0 and for a write of an `after` run, `hook` for a write that a guard, a `before` or a `beforeCommit` hook makes inside the transaction, whatever the outer write was (ruling 41 of section 22.1). `user` is the user who caused the write: the caller of a client write, and the caller of a route or a function of `rpc.define` also for a write of `ctx.admin.db` and for the writes of the hooks of such a write. It is null only for a write that no user caused: a job, a cron run, the CLI, a seed, a migration, a public route with no caller, and the writes of an `after` hook. `authority` is how the op runs: `user` when the rules of a user ran for it (a client write, `ctx.db`, `db.as(user)`, `tx.as(user)`), `full` when no rule ran (a full-authority `db`, `ctx.admin.db`, and a write of a hook's own `db`, whose hooks keep the caller as `user`). For an op of `as(user)`, `user` stays the caller of the write, not the user of `as` (ruling 40 of section 22.1). So an op of `db.as(u)` in a job or an `after` hook has the authority `user` and `user` null: a hook must not assume that `user` is set when `authority` is `user`.
- **Result.** A `create` or `update` hook changes `record` in place. It returns nothing. Any return value other than `undefined` is a server error, so that `return { ...record }` is found at the first run and not lost. A `delete` hook can only reject.
- A `json` field of a hook row is parsed at its first read, and the hook answers only the fields that it set, changed or deleted; a `json` field that it did not change keeps its stored text (README "The rows of a hook").
- A change of `id` is refused, as today. The changed record passes the type check again. The field write rules do not apply to a hook's changes: a hook is full-trust code.
- **Restrictions.** The writer scope (section 8.6).

```ts
hooks.before('boards/cards', 'create', async ({ record, db }) => {
    const [row] = await db.sql<{ n: number }>`
        UPDATE boards_projects SET next_card = next_card + 1 WHERE id = ${record.project} RETURNING next_card - 1 AS n`
    record.number = row.n
})

hooks.before('boards/members', 'delete', async ({ record, db }) => {
    const member = fields['boards/members']
    const owners = await db.find('boards/members', { where: and(eq(member.project, record.project), eq(member.role, 'owner')), limit: 2 })
    if (record.role === 'owner' && owners.length === 1) throw reject('last_owner', 'A project needs one owner')
})
```

### 9.3 `beforeCommit`

- **When.** One time for each transaction, in `finish_batch`, after the last op and before `stamp`.
- **Context.** `changes`: one entry for each record of the collection that the transaction changed: `{ operation, id, record, old }` (`record` is null for a delete, `old` is null for a create). The list is the capture's view (`to_changes`): one entry for each record, with the record before the transaction and after it. It includes rows that a foreign-key action changed. It does not include a row that only raw SQL changed. Also `user` (as for a `before` hook), `authority` and `db` (the transaction). `authority` is the authority of the transaction (of its depth-0 write), not of each record: the write or the `db.transaction` at depth 0 that began the transaction gives one value for the transaction, not one for each change. A record that a hook wrote with full authority in a client transaction still shows `user`. A transaction of `ctx.db` of a route is `user`; one of a full-authority `db` is `full`, also when its writes use `tx.as(user)`. `origin` is that of the depth-0 write too, one value for the transaction, so it is `client` or `server` and never `hook`.
- **Result.** It can write through `db`. It can throw `reject(…)`: the whole transaction rolls back.
- **Order.** The server walks the `beforeCommit` hooks one time, in registration order. At a hook's turn, the hook runs when its collection has changes so far, with all of them. A hook never runs twice in one transaction.
- **Late changes.** When a hook changes a collection whose own `beforeCommit` hook had its turn already, that hook would miss the change. The transaction then fails with a server error that names both hooks ("register the hook of books/entries after the hook of books/lines"). A hook's writes to its own collection during its own run are not late. When a collection has two `beforeCommit` hooks, a write of the second hook to that collection is late: the first hook had its turn and would miss the change. The error is the same late-change error; the remedy is to register the hook that writes first, or to merge the two hooks.
- **Limits and restrictions.** The writer scope, as a `before` hook. The `beforeCommit` hooks of one collection have the commit limit (100 ms), and their time counts in the transaction limit for hooks (section 8.7). A write that the hook makes, and the `before` hooks of that write, count inside the commit limit.

```ts
hooks.beforeCommit('books/lines', async ({ changes, db }) => {
    const entries = [...new Set(changes.map((c) => (c.record ?? c.old).entry))]
    for (const entry of entries) {
        const [sum] = await db.sql<{ debit: number; credit: number }>`
            SELECT sum(debit) AS debit, sum(credit) AS credit FROM books_lines WHERE entry = ${entry}`
        if (sum.debit !== sum.credit) throw reject('unbalanced', 'The entry does not balance')
        await db.update('books/entries', entry, { total: sum.debit })
    }
})
```

### 9.4 `after`

> **Note (2026-12-24):** the plan `docs/plans/2026-12-23-g88-durable-after-hooks.md` supersedes this section. The
> commit stores one row of `_jobs` (kind `after`) for each run, in its own transaction, and an after runner runs the rows
> with the attempts, the delays and the retention of jobs. A run happens at least one time; a run that fails runs again,
> and after the last attempt it stays `failed`. There is no in-memory backlog, and no run is dropped:
> `--after-hook-backlog` is a warning level only. A run finds its hook by a fingerprint of its function, and runs on the
> current generation. Where this section and the plan differ, the plan applies.

- **When.** After the commit. The writer calls `on_commit`; a second listener beside the sync hub's puts one run in the pool's backlog for each change of the commit whose collection and operation have an `after` hook. The listener never waits (the rule of `Options::on_commit`). The client's `writeResult` does not wait for the runs.
- The runs start at once, each one a top-level call on a shared thread with the 10 s limit. Runs can run at the same time, on one thread or on more. There is no order between the runs of one commit, and none between the runs of different commits; `seq` in the context tells the commit.
- **Context.** `record` (for a delete: the deleted record), `old` (for an update), `user` and `authority` (those of the commit, as for `beforeCommit`: the authority of the transaction (of its depth-0 write), not of each record, so a record that a hook wrote with full authority in a client transaction still shows `user`), `origin` (that of the commit's depth-0 write: `client` or `server`, never `hook`), `seq` (the commit's number) and `db` (full authority, outside any transaction). The writes of an `after` run have no caller: their hooks get `user` null and, for a write of its `db`, `authority` `full`. An `after` run is a new transaction of server code: the hooks of its writes get `origin` `server`, also though the depth of the run is greater than 0.
- A throw, a time-out, the memory limit of its runtime, or the end of its thread: the write stays, the error is logged with the hook's span (for a thread that started again and for an abandoned thread: the `error` event `after_hook_lost`, with the collection, the operation, `seq` and the reason), and there is no retry.
- A record write of an `after` hook that has hooks takes a server session (section 8.4), and `db.transaction` works there (section 8.5).
- The runs are in memory only. A run that the server did not start before it stops is lost. Work that must survive is a job, enqueued in a `before` or `beforeCommit` hook, so that the job exists exactly when the write commits.
- Changes by raw SQL only fire no `after` hook. Rows that a foreign-key action changed do.

### 9.5 Order

Several hooks of one kind on one collection and operation run in registration order (the order of the calls while the entry module loads). Each `before` hook sees the record as the hook before it left it. The first rejection or error stops the rest. Between kinds the order is fixed: guards, then for each op the `before` hooks, then the `beforeCommit` hooks, then the commit, then the `after` hooks.

## 10. The database primitive in Rust

### 10.1 Where it lives

The JS functions of `db` are thin: they check their arguments and send one request. The work is in `ferrobase-data`. `ferrobase-js` uses the public API of `ferrobase-data` and has no SQLite dependency, as today.

### 10.2 One code path for rules

- A write of `db.as(user)` becomes the same `Op` values as a client's write, with `Authority::User(user)`, and runs the same `apply`. A full-authority write runs the same `apply` with `Authority::Full`.
- In `apply`, the rule steps move into three functions: `authorize_insert`, `authorize_update` and `authorize_delete`. They hold the calls of `allow` and `check_field_writes` that `apply` has today, in the same order. With `Authority::Full` they do nothing. The validation steps (`apply_defaults`, `normalize`, `check_types`, `check_new_id`, `check_relations`) run for both.
- `can` and `authorize` call the same three functions (and `rule_passes` on the read rule for `'read'`), through `TxServer::check` in a transaction or `Database::check` on a reader. They run no other rule code. For `'read'`, `'update'` and `'delete'` they run the rules on the stored record of `record.id`, never on the caller's copy (section 6.6).
- A read of `db.as(user)` calls the query functions that a `sub` calls (`Database::query_ordered` and the others), with the user: the read rule and the field read rules (`project_row`) apply. With `Authority::Full` the condition has no rule and no field is hidden.
- So there is no second rule engine and no copy of a rule check. A differential test (section 16) holds this in place.

### 10.3 Reads inside and outside a transaction

The query functions today take a reader connection (`with_reader`). Their bodies already work on a `&Connection` (`select_rows`, `read_window`). Part 3a gives each a form that takes the connection, so that `TxServer` can run it on the open transaction. Outside a transaction, a read of server code runs on a reader connection on tokio's blocking pool, as the sync server's reads do (`blocking`).

### 10.4 The change feed

- A transaction of server code commits through `finish_batch`, so it gets a sequence number, `_seq` stamps, tombstones and one `Commit` for the sync hub, exactly as a client batch.
- **An enqueue is a change.** A transaction that enqueued a job has a net change, also when it changed no record: it commits, it takes a sequence number, and it publishes a `Commit` (with no record change when there is none). Without this rule, a transaction that only enqueues would roll back and lose the job. An enqueue outside a transaction is its own small transaction on `_jobs` only and takes no sequence number (section 11.2).
- **No change, no commit.** A transaction with no net change makes no commit: it rolls back, and it gets no sequence number, no stamp, no tombstone and no `Commit`. Its answer is the current sequence number. A transaction has no net change when it changed no row, and also when its changes cancel out: each row that it made it also removed, and each other row that it changed has at the end the values that it had at the start (only `_version` and `_seq` would differ, and the rollback keeps them as they were). This applies to a client batch, a write of server code, `db.transaction` and a raw statement outside a transaction. A keyed batch with no net change (also an empty one) keeps the contract of the write key (2a spec, section 9): after the rollback, the writer stores the key with its payload hash and the current sequence number, in its own small transaction, as for a stored refusal. That write touches only `_writes`: it makes no commit and takes no sequence number. A resend of the key gets the stored answer and does not run again; the key with another payload is `key_reused`. The stored records of such a batch are read again after the rollback (a record that the batch made and removed is not in the answer).
- **The records of `db.transaction` with no net change.** A request inside `db.transaction` answers at once, with the record as the open transaction holds it (`db.update` and `db.create` return it; `tx.get` reads it). When the commit then finds no net change, the transaction rolls back, so no answer given inside it is ever stored: an intermediate value is gone, and `_version` is the stored one, not the raised one. A record that the caller got can show values that are never stored, also for the last request on a row: a later write that the caller does not see (a `beforeCommit` hook, a `before` hook of a later op, `tx.sql`) can set the row back to its start values. Then the commit has no net change, and the caller's last record shows a value that the row never had in a committed state. `Committed` gives the current sequence number. Code that needs the stored record after such a commit reads it again.
- The check runs at the commit. When the ops leave no net change, no `beforeCommit` hook runs. When the ops leave a change, the hooks run; when the hooks' writes cancel the change, the transaction makes no commit either.
- `Commit` gets the `Origin`. Each `Change` gets a flag that tells whether a record write (or a foreign-key action of one) touched the row, or only raw SQL. The writer sets a mark on the capture (`crates/ferrobase-data/src/capture.rs`) while a raw statement runs. `beforeCommit` and `after` hooks skip a change with only raw SQL.
- Server code has no write key, with one exception: each write of a job run has a key (section 11.4). That key is the SHA-256 of `j<job id>-<number>` or `j<job id>-k-<key>`, as a write key of 43 characters, and its user column is the empty text, which no user id can be, so a job key is never a client key. It uses the lookup, the stored refusal and the trim of the client keys. Its row also stores the answer of the write (`_writes.answer`), and its payload hash holds the authority of the write (an own key holds a fixed hash: it is checked by the key only).

## 11. Jobs

### 11.1 The table

Jobs are in the main database, so that an enqueue is part of the write's transaction. `open_writer_connection` makes the table, beside `_writes` and `_tombstones`. Its name starts with `_`, so the change capture ignores it.

```sql
CREATE TABLE IF NOT EXISTS _jobs (
    id TEXT PRIMARY KEY,            -- a ULID
    name TEXT NOT NULL,
    payload TEXT NOT NULL,          -- JSON, at most 256 KiB
    key TEXT,                       -- the dedupe key, or null
    state TEXT NOT NULL CHECK (state IN ('waiting', 'running', 'failed', 'replaced')),
    attempts INTEGER NOT NULL,      -- the runs that started
    run_at INTEGER NOT NULL,        -- ms: not before this time
    origin TEXT,                    -- the request id of the enqueue
    error TEXT,                     -- the last error, mapped, at most 8 KiB
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS _jobs_due ON _jobs (state, run_at);
CREATE UNIQUE INDEX IF NOT EXISTS _jobs_key ON _jobs (name, key) WHERE key IS NOT NULL AND state = 'waiting';
```

States: `waiting` (also between retries), `running`, `failed`, `replaced`. A job that ends well is deleted. A failed or replaced job is kept for 7 days (a setting) and then removed by the writer's trim.

**`replaced`.** A key means "at most one job waiting" for its name. While a keyed job runs, an enqueue with its name and key makes a waiting twin (section 11.2). When the running job then must wait again (a retry, or the recovery after a stop, section 11.5), the twin already waits: the running row ends as `replaced`, a final state, with the error of its own last attempt (for the recovery: `server_stopped: the server stopped during the attempt`) and a last line `replaced_by: <twin id>`, and the `warn` event `job_replaced` (`job_id`, `by`). The twin runs in its place. The start of the runner never fails on this.

### 11.2 Enqueue

- `jobs.enqueue(name, payload, { delay, key })` returns the job's id. `name` must be a defined job, else the error `unknown_job`. `payload` must be JSON. `delay` is in milliseconds (default 0).
- Inside a transaction (a `before` hook, a `beforeCommit` hook, `db.transaction`), the insert is a `TxRequest` on that transaction. The job exists exactly when the transaction commits.
- Outside a transaction it is its own small write transaction.
- **`key`.** The insert is `INSERT OR IGNORE`, and the unique index refuses the second row. A second enqueue with the same name and key while the first waits does nothing and returns the id of the first. When the first runs already, the second makes a new waiting row: the running job may have read the state before the change.
- After a commit that added a job, the writer wakes the runner.
- **Another package.** `{ package }` enqueues a job of another installed package: the row is of that package, so the run and the `key` are too. Rust checks the pair (package, job) on each path (else `unknown_job`), and logs `job_enqueued_cross`.

### 11.3 The runner and the claim

- One runner task runs in the server. One server holds the data directory (the lock of `lock_data_dir`), so there is one runner for a database.
- The runner takes a job permit (at most 4 for each shared thread at one time, at least 1; a setting), then a place on a shared thread, then claims one job. A job does not hold a runtime; the permit bounds the load of jobs on the writer and on the places of the shared threads. The claim is a new writer command, `WriterCommand::Jobs`, in its own transaction:

```sql
UPDATE _jobs SET state = 'running', attempts = attempts + 1, updated_at = ?now
WHERE id = (SELECT id FROM _jobs WHERE state = 'waiting' AND run_at <= ?now
    AND (package || char(0) || name) NOT IN (SELECT value FROM json_each(?full)) ORDER BY run_at, id LIMIT 1)
RETURNING id, name, payload, attempts, origin
```

- The writer is single, so one claim gives a job to one run. With no due job, the runner gives the place and the permit back and waits for an event: the wake of an enqueue, or the `run_at` of the next waiting job. It reads the time and waits through the `Clock` of `Options`, which gets a `sleep_until`; a test clock ends that wait when the test moves the time.
- `jobs.define(name, run, { concurrency })` (1 to 1,000; no value is no cap) caps the runs of one (package, name) at one time. `?full` is the JSON array of the full names; the runner counts them from the claim to the end of the row. The wait of an idle runner uses the `run_at` of the next job of a free name. A full name with a large backlog costs a read of its due rows for each claim.
- A claimed job whose name the current bundle does not define is set to `failed` with the error `unknown_job`, and logged at `error`.
- A claim that fails (a storage error) makes the runner wait on the clock: 1 s after the first failure, twice as long after each next one, at most 60 s, and 0 again after a claim that works. Each wait logs one `error` event `job_claim_failed` with `backoff_ms`; the runner never loops on a failing claim.
- Order is not guaranteed.

### 11.4 A run, a retry, a failure

- A run is one call of the job's function, a top-level call with the 10 s limit ("a job step"). Long work is a chain of steps: a step does a part and enqueues the next step, with its progress in the payload. A step that writes its progress and enqueues the next step in one `db.transaction` moves forward exactly one time.
- A run that ends well deletes the row.
- When the writer refuses the end of a run (other than in read-only mode, which is waited out), the row stays `running` until the next start (section 11.5), and the runner logs `job_end_failed` and keeps the run (`Jobs::unended`).
- A run that throws, times out (the call limit, or the turn limit of section 7.4), reaches the memory limit of its own runtime, or is ended because its thread started again or was abandoned (section 7.4) is a failure. For the memory limit the stored error is `out_of_memory`; for a thread that started again it is `runtime_recreated: <reason>`; for an abandoned thread it is `runtime_thread_abandoned`. The error is logged at `warn` with the mapped stack. If `attempts` is below the limit (default 5; `jobs.define` can set it), the row goes back to `waiting` with `run_at = now + min(10 s × 2^(attempts − 1), 1 h)`: 10 s, 20 s, 40 s, 80 s. Else the row becomes `failed`, and the log gets an `error` event `job_failed`.
- **At least one run.** A job's function can run more than one time for one enqueue (a failure after a part of the work, a stop of the server). A job can also run again though its own code has no fault: another call on its runtime can end it, and that run counts as an attempt. It must be safe to run again.
- **The write keys of a run.** Each write of a job run has a write key, so that a run again gets the stored answer of each write that committed, and that write does nothing (no guard, no hook, no commit). One write is a record write outside a transaction (`db.create`, `db.update`, `db.delete`, `db.batch`, and the same of `db.as(user)`) or one `db.transaction`. The key is the job id and the order number of the write in the attempt: the writes count from 0 in the order in which their requests come, and a read takes no number. A write that a hook makes is part of the write of its hook; a raw write of `db.sql` outside a transaction and an enqueue outside a transaction have no key (an enqueue has its own `key`). A decided refusal (a guard's `rejected`, for example) is stored with the key, and a run again gets it again.
- **The stored answer is the answer of the first run.** The key stores the answer as it was at the commit (`_writes.answer`): the records of a record write, and the result of the callback of a `db.transaction`. A run again gets that answer, also when a record was changed or deleted later: `db.create` and `db.update` return the record as the first run got it, never `undefined`. The run again sees what the first run saw. So in a job run the result of the callback of `db.transaction` must be JSON (else a `TypeError` before the commit), and a run again gets its JSON value.
- **What a key holds.** An order number holds the authority of the write (full, or the user of `db.as(user)`) and its ops: the same ops with another authority are another write. The key of `db.transaction` holds no ops, because what a transaction writes can depend on what it reads. It is looked up at the begin, before the callback runs: when it holds an answer, the callback does not run again (so no guard and no hook of its writes runs again), and `db.transaction` returns the stored result. The commit looks it up again.
- **The ids of a run.** In a job run, `newId()` and the id of a `db.create` (or a create of `db.batch`) with no id are not random: each is a ULID whose time part is the time part of the job id (the time of the enqueue) and whose random part comes from the job id and a label of the place of the id (`job_ulid`): the order number k of its write and the index of the id within that write (`w:<k>:<i>`); for a write with its own key, the key and the index (`o:<key>:<i>`); in a `db.transaction`, the label of the transaction and a count; for a `newId()` outside a transaction, the next order number and a count (`n:<k>:<n>`). A replayed write or transaction takes its order number as the first run did (a replayed transaction does not run its callback, and its number still counts), and a write with its own key takes no number, so unchanged code makes the same ids in each run and never diverges. Outside a job run, and after a divergence, the ids are random.
- **A run that goes another way (a divergence).** A run again can make another write at a place than the first run made: its writes depend on what it reads, and the data changed. An example: a job deletes each row of a `find` and fails after the first delete. The run again finds one row less, so its write 0 is the delete of another row than the stored write 0. When the write at an order number differs from the stored one (another kind, other ops, another authority, a transaction at the place of a record write), the run stops its replay: that write and each later write of the run go out as new writes; each one that commits replaces the key of its order number in the same commit, so that the key matches the last run that committed (G130); the first such commit also removes the keys that earlier runs stored at the places above the divergence, and moves their created ids into its key. A replaced key also stores, in order, the ids that the server made for the creates of its write, and a run again takes them at that place for its creates with no id; a create above that number gets a random id; a `newId()` call does not take them. The server logs the `warn` event `job_replay_diverged` with the job id and the place. A write with the job's own key keeps its key after a divergence: an own key does not depend on the order of the writes, and it is checked by the key only. From the answer that reports the divergence on, the ids of the run are random again: a later `newId()` is random, and so is the id of a later create with no id. **Create-as-update (the ruling of 2026-12-10, which the owner accepted; extended by G130).** A create keeps its id, whether the run or the app made it. When a row with that id exists and a create of a stored write of this job made that id in the same collection (`_writes.created`, the `[collection, id]` of each create of a job key: an earlier run of this job made it; reviews 4 and 5 of 3a), the create becomes an update of that row with the values of the create; the update rule of the authority of the write applies, and the server logs the `warn` event `job_create_as_update` with the job id, the collection and the place of the op in its write. So a job such as `const a = newId(); await db.create(address, { id: a, … })` ends with one row that has the values of its last run, not a `conflict` at each run again. When no row has the id, the create goes out with it. A create of an id that no stored create of this job made in that collection stays a create (a row with that id that another writer made is not overwritten: the create fails with the error that the id exists). The answer of an update or of a find never counts, also when it holds the id. The rule is for a record write after a divergence and for a write inside a `db.transaction` that runs again or runs after a divergence. A job never fails because of a key that does not match: after a divergence the run is as safe as a run with no keys, and no worse. The writes before the divergence replayed. An id that the job gave itself (a `newId()` before the divergence) stays as given.
- **The job's own key.** A write whose place depends on the time or on chance (a write that only some runs make) gives its own key: `{ key }` in the last argument of the write (`db.create(address, record, { key })`, `db.update(address, id, set, { key })`, `db.delete(address, id, { key })`, `db.batch(ops, { key })`, `db.transaction(fn, { key })`). Such a write takes no order number. An own key is checked by the key only, with no payload hash: a write with a stored own key gets the stored answer, whatever its values are, and a divergence does not drop it. The key is a write key (16 to 64 characters of `[A-Za-z0-9_-]`), else a `TypeError`. Outside a job run (a hook, an `after` run), and on a write inside a transaction, `key` is a `TypeError`.
- A job retries after 1 h at most, so the retention of the write keys (`DEFAULT_WRITE_KEY_RETENTION`) covers each run again.
- A job has full authority and no caller. A job that acts for a user reads the user and uses `db.as(user)`.
- A job starts a new hook chain at depth 0.

### 11.5 A pool swap and a server stop

- **Swap.** A running job ends on its old generation (an old shared thread ends when its last call ends). A retry and every waiting job run on the generation that is current then.
- **Stop.** The process ends. A row that was `running` stays `running` on disk. At the next start, before the runner starts, the writer sets each `running` row to `waiting` with `run_at = now`. Its `attempts` stays as it is: the run that the stop cut counts, so a job that stops the server is not run for ever. A row at the limit becomes `failed`.

### 11.6 Events for tests

`Jobs::idle()` is a future that resolves when no job runs and no waiting job is due at the clock's time. It is the Rust side of `jobs.idle()` of part 3b. It resolves also after a refused end: `/_test/jobs-idle`, `/_test/jobs-drain` and a fresh seed read `Jobs::unended` and fail (`job_end_failed`, `seed_job_failed`).

## 12. Logging

### 12.1 What the crates use today

- Every crate logs through the `tracing` crate (0.1, a workspace dependency), at about 140 places. No crate uses `log`, `println!` or `eprintln!` for a log line.
- Spans exist for a connection, a `sub`, a `write`, an aggregate, a migration run, a build step and a hook call (`debug_span!("hook", collection, hook, duration_us, outcome)` in `crates/ferrobase-js/src/lib.rs`). A span's result fields are declared empty and recorded at the end.
- The writer thread and the blocking pool take the caller's span on (`WriterCommand` carries a `Span`; `blocking` uses `span.in_scope`).
- Only the binary installs a subscriber (`init_tracing` in `crates/ferrobase/src/main.rs`): `tracing_subscriber::fmt()` to stderr, a filter from `RUST_LOG`, a line when a span closes.
- A hook's `console.log` is one `info` event with the target `ferrobase::hook`.

So Ferrobase is on `tracing` already. The omnidoc Rust port has these conventions (its `README.md`, `docs/DEPENDENCIES.md`, `crates/omnidoc-cli/src/log.rs`, `crates/render/src/trace.rs`, `crates/testlog`): a library crate only emits events and spans, and the binary installs the subscriber; each call that does work opens a span named `<product>.<operation>` with fields; a worker thread carries the dispatcher and the span of its caller (`TraceContext`); the subscriber is global, because a scoped one can lose the events of a thread that reaches a call site first; the command line has a text format and a JSON format (`--log-format json`, with the current span and the span list); a test-support crate collects the events of a closure.

### 12.2 What changes

1. **The JS `log` API makes `tracing` events.** `log.debug/info/warn/error(context, message, extra)` is one event at that level, with the target `ferrobase::server_code` and three fields: `context` (a short dotted text that stays the same for one call site, such as `notes.notice`), `message`, and `extra` (the JSON text of the third argument, at most 8 KiB; longer text is cut and the event gets `extra_cut = true`). `tracing` has no field names at run time, so `extra` is one field. A log call never changes the result of the call that makes it, as the `CONSOLE` glue ensures today. `RUST_LOG=ferrobase::server_code=debug` sets the level for server code alone.
2. **Each call runs in a span.** The span is `ferrobase.guard`, `ferrobase.before`, `ferrobase.before_commit`, `ferrobase.after` or `ferrobase.job` (part 3b adds `ferrobase.route`), at level `info` for a job and `debug` for a hook. It replaces the `hook` span. Its fields:

| Field | Value |
|---|---|
| `package` | `app` in 3a |
| `kind` | `guard`, `before`, `before_commit`, `after`, `job` |
| `collection`, `operation` | for a hook |
| `job`, `job.id`, `attempt` | for a job |
| `request_id` | below |
| `user.id` | the caller, when there is one (the name of the connection span's field) |
| `seq` | for an `after` hook |
| `depth` | the depth of the hook chain |
| `build_id` | the build of the code that runs |
| `duration_us`, `outcome` | recorded at the end: `ok`, `rejected`, `error`, `timeout`, `out_of_memory`, `recreated`, `abandoned` |
| `reason` | for `timeout`: `call`, `turn`, `load`, or `cpu` (a hook call that used up its CPU budget, section 8.7; 2026-12-22); for `recreated`: `thread_abandoned`, `thread_ended` or `panic` (a call on a shared thread whose thread ended) |

3. **The request id.** The server makes a ULID for each entry: a client's `write` frame (also recorded on the `write` span) and a job run. The hooks of a batch and the `after` hooks of its commit have the id of the write. A job run has its own id, and its span has `enqueued_by`: the request id that `_jobs.origin` holds.
4. **Threads.** A call message to a runtime carries a `TraceContext` (the caller's dispatcher and span), as in omnidoc. The runtime thread enters the `TraceContext` and the span of a call at each turn of that call, and leaves them at the end of the turn. So an event of server code has the span of its call, and above it the `write` and `connection` spans, and two calls that take turns on one shared thread never log in the span of the other. `TraceContext` is a small type in `ferrobase-js`.
5. **Levels of the runtime's own events.** A rejection: `debug` (it is a normal answer). A throw in server code, a time-out, the memory limit, a dropped `after` run, a lost `after` run (`after_hook_lost`), an abandoned thread (`runtime_thread_abandoned`), a call runtime whose table differs (`registration_differs`), a runtime that is kept aside (`runtime_kept`, `kept_runtimes_full`), a job that failed for good: `error`. A failed job attempt, a recreated runtime (with `kind` and `calls`), `floating_promise`, `hooks_slow`, a full queue (`runtime_queue_full`: at most one event in each 10 s of the pool's timer, with `refused`, the count of the writes refused since the event before; a count that waits is logged at the end of its period, or when the pool stops), a failed load of a call runtime (`call_load_failed`), `unclean_stop`, `reads_stopped`: `warn`. A swap and a load: `info`.
6. **No values of records.** A span and an event of the runtime hold names, ids, counts and codes, never a field value, as the `hook` span today. What an app puts in `extra` is the app's choice.
7. **JSON output.** `serve --log-format text|json` (default `text`). JSON is one object for each event, with the current span and the span list, as `omnidoc-cli` writes it. `tracing-subscriber` gets its `json` feature. The filter lets the spans of Ferrobase pass, so an event has their fields. As in the text format, the end of a span is one object with the fields that the span records at its end (`duration_us`, `outcome`, `reason`); in JSON this is so for each span of Ferrobase, also one below the level of `RUST_LOG` (review 6 of 3a, item 1).
8. **Tests.** A test-support module collects events with their fields and spans, in the way of `omnidoc-testlog` (also its second dispatcher, so that a call site is not set to "never" by a thread with no subscriber).

### 12.3 Stack traces

- An error of server code is logged with its stack. Rust maps each frame of the QuickJS stack through `server/index.js.map` to the TypeScript file, line and column, relative to the app. A frame with no mapping stays as it is.
- The pool reads the map one time for each generation. A map larger than 16 MiB does not stop the start: the stacks of that generation stay unmapped, and one `warn` event `source_map_too_large` names the size (the ruling after review 5 of 3a). The same is true for a map with more than 4 tokens for each byte of its bundle; the event names the count (review 6 of 3a, item 3). The map reader is the crate that Rolldown already brings (`oxc_sourcemap`), when its lookup is enough; the plan's first task checks that.
- The positions of registration errors (section 6.1) and the stored `error` of a job use the same mapping.

### 12.4 Not in 3a

Sentry and the log table in SQLite (part 1e). They are layers on the same subscriber; the events and fields above are what they will get.

### 12.5 Names of the spans that exist

The spans of today have short names (`write`, `connection`, `web_build`). Part 3a does not rename them. The new spans use `ferrobase.<kind>`. Part 3b adds `ferrobase.route`: its fields are `method`, `route` (the registered pattern, never the path or the query, which can hold ids and tokens), `status`, and the fields of section 12.2. The log never holds a header value or a body byte (section 22, ruling 30).

## 13. Limits and settings

Each limit is a field of a new `ServerCodeSettings` in `Settings` (`crates/ferrobase/src/lib.rs`) and a flag of `serve`. The configuration file of part 1e-1 reads the same names: each flag is also the key `serverCode.<name>` (`--write-runtimes` is `serverCode.writeRuntimes`). The type is not named `RuntimeSettings`: `ferrobase_js::RuntimeSettings` (the limits of one runtime) has that name, and two public types with one name in two crates are a source of wrong imports.

| Setting | Default | Flag |
|---|---|---|
| Write runtimes | CPU cores less the shared threads, at least 2 | `--write-runtimes` |
| Shared threads | A quarter of the CPU cores, at least 1 | `--shared-threads` |
| Memory of one write runtime | 128 MiB | `--runtime-memory-mb` |
| Memory of the runtime of one call on a shared thread | 16 MiB (the owner, 2026-12-07; owner decision, 2026-12-10) | `--shared-call-memory-mb` |
| Most loaded size of one runtime (the load of the server code of all packages) | 64 MiB (added 2026-12-26, G148) | `--loaded-memory-max-mb` |
| Total memory of the call runtimes of one shared thread; the places of a thread are `floor(total / (1.25 × call memory))`, at least 1, and the loaded size can lower the number further | 2 GiB (owner decision, 2026-12-10), which gives at most 102 places (updated 2026-12-26, G125) | `--shared-thread-memory-mb` |
| JS of one call with no `await`, on a shared thread (the turn limit) | 1 s | `--shared-turn-limit-ms` |
| Idle runtimes kept on one shared thread | 2 (owner ruling 2 of g105, 2026-12-23; 0 by the owner decision of 2026-12-10 before it) | `--shared-idle-runtimes` |
| Write runtimes that server sessions hold at one time | half of the write runtimes, at least 1, and always below the write runtimes (0 for 1 write runtime; 0 refuses a bundle with jobs or `after` hooks) | `--server-sessions` |
| `after` runs at one time | 2 for each shared thread, at most half of the places, at least 1 (g105; half of the places before it) | `--after-hook-concurrency` |
| Load of the bundle in one runtime, also in the runtime of a call: CPU time of the runtime thread from the start of the entry module, with a wall backstop of two times the limit (section 7.2) | 5 s | `--runtime-load-limit-ms` |
| `before` hooks of one record, together (the record limit), CPU time | 100 ms | `--hook-limit-ms` |
| `beforeCommit` hooks of one collection in one transaction, together (the commit limit), CPU time | 100 ms | `--before-commit-limit-ms` |
| All `before` and `beforeCommit` hooks of one transaction (the transaction limit for hooks), CPU time; also all guards of one batch, with their own count | 5 s | `--transaction-hook-limit-ms` |
| Wall time of all outermost `before` and `beforeCommit` hook calls of one transaction (the wall limit for hooks, section 8.7); also of all guards of one batch, with its own count. A given value below `--transaction-hook-limit-ms` refuses the start | The value of `--transaction-hook-limit-ms` (5 s) (owner decision, 2026-12-22) | `--hook-wall-limit-ms` |
| Guards of one op, together, CPU time | 100 ms | `--guard-limit-ms` |
| `after` hook, job step, route that is not a `stream` route (3b) | 10 s | `--call-limit-ms` |
| `db.transaction` | 1 s | `--transaction-limit-ms` |
| Hook depth | 8 | `--hook-depth` |
| Waiting write sessions | 1,000 | `--runtime-queue-limit` |
| Wait of a write session | 5 s | `--runtime-queue-wait-ms` |
| Backlog of `after` runs | 10,000 | `--after-hook-backlog` |
| Jobs at one time | 4 for each shared thread, at least 1 | `--job-concurrency` |
| Job attempts | 5 | `--job-attempts` |
| Retry delay: first, and largest | 10 s, 1 h (a first delay above the largest is refused at start) | `--job-retry-base-ms`, `--job-retry-max-ms` |
| Failed jobs kept | 7 days | `--failed-job-retention-days` |
| One call of the data step of a migration, `up` or `down` (3b) | 10 min | `--migration-step-limit-ms` |
| Route calls at one time (3b) | Half of the places of the shared threads | `--route-calls` |
| Wait of a route call for a place (3b) | 5 s; at most 1 min | `--route-wait-ms` |
| Body of a route that is not a `stream` route (3b) | 1 MiB; at most 256 MiB | `--route-body-limit-mb` |
| Body of a `stream` route (3b) | 1 GiB; at most 1 TiB | `--route-stream-limit-mb` |
| Call of a `stream` route (3b) | 10 min; at most 1 day | `--route-stream-limit-ms` |
| Ranges of addresses that `fetch` may reach though they are not public (3b; repeatable) | none | `--fetch-allow-cidr` |
| Fetches in flight for one call (3b) | 8; at most 1,000 | `--fetch-calls` |
| Fetch connections in the process (3b) | 256; at most 100,000 | `--fetch-connections` |

Constants: 8 runtimes kept aside for one start of the server, one `EngineCounts` (section 7.4); 10,000 records for one `db.find`; 256 KiB for a job payload; 8 KiB for `extra` and for a stored job error; one fifth of the transaction limit for hooks for the event `hooks_slow`.

The table has 35 flags: the 25 of part 3a, `--migration-step-limit-ms` (Task 10b of part 3b), `--hook-wall-limit-ms` (2026-12-22), the five route flags and the three `fetch` flags (ruling 33). The route flags and the `fetch` flags are also flags of `ferrobase dev` and `ferrobase test-server`. `--runtime-pool-size` does not exist. A total that is smaller than the memory of one call is refused at the start. Each count has a largest value. A given value above it is refused at the start with the name of its flag (review 6 of 3a, item 2); a default that follows other values is clamped to it (review 7 of 3a, item 5): write runtimes 1,024; shared threads 256; idle runtimes 1,024; `after` runs at one time 1,000,000; waiting write sessions 1,000,000; backlog of `after` runs 10,000,000; jobs at one time 100,000; job attempts 100 (the largest `attempts` of `jobs.define`). The write runtimes that server sessions hold must be fewer than the write runtimes, so that one write runtime always stays free for the writes of clients (review 6 of 3a, item 4). The default follows that rule, so `--write-runtimes 1` gives 0 server sessions. 0 server sessions is allowed, but only for a bundle with no job and no `after` hook: their writes with hooks would all get `server_busy`, so the start and a reload refuse such a bundle with 0 server sessions, with a message that names `--write-runtimes` and `--server-sessions` (review 8 of 3a, item 3). A given `--server-sessions` at or above `--write-runtimes` is refused, with a message that names the two flags; `PoolSettings` refuses the same settings (the ruling of review 7 of 3a, item 6). On a machine with 2 cores the defaults give 2 write runtimes and 1 shared thread: 3 threads. `ferrobase build` checks a bundle with 1 write runtime and 1 shared thread: two loads, so `registration_differs` has two tables to compare.

Section 8.7 says how the hook limits and the limit of `db.transaction` relate.

**The writer** has one more setting, a field of `Settings` beside the retention settings and not of `ServerCodeSettings` (section 8.10):

| Setting | Default | Flag |
|---|---|---|
| The ceiling of the WAL file, above which the writer stops the reads that run | 256 MiB | `--wal-ceiling-mb` |

## 14. Errors and codes

### 14.1 In JS

A primitive throws a `FerrobaseError`: an `Error` with `code`, `message`, and `field` and `reason` when they apply. The codes of a database call are those of `WriteError::code` and `QueryError::code` (`not_found`, `invalid_row`, `conflict`, `rule_denied`, `unknown_collection`, `invalid_expression`, `invalid_order`, `too_many_rows`, `storage`). New codes for server code:

| Code | Meaning |
|---|---|
| `rejected` | Made by `reject(code, message, { field })`; `reason` holds the app's code |
| `unavailable_here` | The primitive does not work in this place: at load, in the writer scope, `sql` on `db.as(user)`, a registration after the load |
| `forbidden_sql` | The authorizer refused a raw statement |
| `unknown_job` | `jobs.enqueue` with a name that is not defined |
| `transaction_closed` | A call on a `tx` after its transaction ended |
| `server_busy` | A record write or `db.transaction` of a job, an `after` hook or a route needed a write runtime for its hooks, and none was free in time (section 7.5); or the writer stopped a read of the call to free the WAL (section 8.10). An uncaught `server_busy` fails the call: a job runs again later |
| `limit_exceeded` (3b) | A per-call limit of a web global: more than 1,024 timers in flight, more than 8 fetches open (read each body to its end or cancel it before the next fetch), more than 16 outgoing body streams. The call goes on; the primitive that hit the limit throws |
| `invalid_token`, `token_expired`, `invalid_code` (3b) | `tokens.verify` and `codes.redeem` refuse their input. An input that is not a text gets the same code, not a `TypeError`. A route maps them to 401 and 400 (ruling 13) |
| `insufficient_scope`, `session_ended` (3b) | In a route call that acts for an API token or a session: a write of a token without the scope `write` (403), and a write, `begin` or commit after the session ended or the caller lost its right (401). Section 22, ruling 28 |
| `route_conflict`, `migration_step_shape` (3b, build) | Errors of `ferrobase build`, not of a call: two routes of one method and one shape; a `.data.ts` file whose default export is not an object with a function `up` (and optionally `down`), or that has no SQL file of the same name beside it |

`fetch` itself rejects with a `TypeError` (as the web standard says), and the refusal is in its `cause`: `egress_refused`, `network`, `scheme_refused`, `credentials_refused`, `upload_cut`, `redirect_refused`, `too_many_redirects` and the others of `crates/ferrobase-js/src/fetch.rs`. `unavailable_here` and `limit_exceeded` stay `FerrobaseError` values. `egress_refused` and `network` differ, so server code can learn whether an inside DNS name resolves to a private address (ruling 18; the review of Task 7 found this small probe, and the 3b ledger accepted it with no change).

### 14.2 What a client sees

`ErrorBody` (`crates/ferrobase-sync/src/protocol.rs`) gets two optional keys, `field` and `reason`. The protocol version becomes 6. It follows version 5, which the null logic work takes (`docs/specs/2026-12-04-null-three-valued-logic-design.md`, section 6). There is no reader for version 5: an older client gets `unsupported_protocol`.

```json
{ "t": "writeResult", "id": "w1", "ok": false,
  "error": { "code": "rejected", "reason": "last_owner", "message": "A project needs one owner", "field": "role" } }
```

| What happened in a guard, a `before` hook or a `beforeCommit` hook | `code` for the client | `message` | Stored with the write key |
|---|---|---|---|
| `throw reject(code, message, { field })` | `rejected`, with `reason` and `field` | the app's message | yes |
| An uncaught forbidden error (`authorize`, or a write of `db.as(user)`) | `rule_denied` | "this write is not permitted" | yes |
| Any other throw, a wrong return value, a depth above 8, a late change (9.3), the memory limit | `server_error` | "the server could not do this write" | no |
| A hook limit ended: the record limit, the commit limit, the transaction limit for hooks, the wall limit for hooks, or a guard limit (sections 8.7, 8.9) | `hook_timeout`, with the name of the limit in `reason` (2026-12-24) | "the server could not do this write in time". A read as a user, and a read request of an explicit transaction, say "the server could not do this read in time" | no |
| No write runtime in time (7.5), or the read of the `old` records was stopped (8.10) | `server_busy` | "the server is busy; send the write again" | no |

- **The shape of a validation error.** An `invalid_row` of the server also gets `field` when one field is at fault (`WriteError::InvalidRow` gets an optional field name; today the name is only in the message). So a rejection and a validation error have one shape: `code`, `message`, `field`. The client's `FerrobaseError` gets `field` and `reason`, and a form puts an error with a `field` on that field. A `conflict` of a unique index (`WriteError::Taken`) has `field` when the index has one field; for an index on several fields it has no `field`, and the message lists the fields. Its message names no record and no value.
- **The client's retry of a write.** A refusal that is not stored and that load can clear, `server_busy`, makes the client send the write again with its key, with the wait of `rate_limited` (1 s, doubled each time), 5 times at most in a row; then the app gets the error. `server_error` is not stored either, but the client does not send the write again: a hook that throws throws again, and retries would only delay the app's error (a ruling, 2026-12-10). `hook_timeout` is not stored, and the client does not send the write again either: the hook limits count CPU time, so the same write passes the same limit again (a ruling, 2026-12-24). An HTTP answer of `hook_timeout` is 503 with no `Retry-After`. The app can send it again with a new write.
- **No detail for a server error.** The client's message is fixed text. The full error, with the mapped stack, is an `error` event in the hook's span (section 12). This changes the thin slice, which sent the thrown message to the client.
- The code `hook_rejected` is removed. `WriteError::HookRejected` and `HookPanicked` become `Rejected { reason, message, field }` and `ServerError`. `STORED_CODES` gets `rejected` in the place of `hook_rejected`; `is_decided` is false for `ServerError`, `HookTimeout` and the new `Busy`.
- An `after` hook and a job have no client: their errors go to the log only.
- **A read that the writer stopped** (section 8.10) answers its `sub`, `keys` or `agg` frame with an `error` frame whose code is `server_busy`. The client sends the frame again; the app sees an error only after 5 such answers in a row for one frame.

## 15. Security

### 15.1 The trust model

Package code is **trusted with the data and bounded in resources**. It has full authority over the database: the sandbox does not protect the data from the code that the owner of the instance installed. The sandbox protects the server from that code's mistakes: a loop, a leak, a slow call.

### 15.2 What server code can and cannot reach in 3a and 3b

| Can | Cannot |
|---|---|
| Every collection, through records or raw SQL | The file system |
| The job table, through `jobs.enqueue` only | A process, the environment, a signal |
| The log | A socket (no socket API exists) |
| The network, only through `fetch`, inside the egress limits of section 22, ruling 18 (3b) | An address in a refused range (loopback, private, link-local, metadata and the other special ranges) unless the owner opens it with `--fetch-allow-cidr` |
| The rows of `_kv` and `_route_codes` of its own package, only through `kv`, `tokens` and `codes` (3b) | The rows of those tables by raw SQL |
| The clock and a random source | The schema (no DDL, no `PRAGMA`, no `ATTACH`) |
| Its own memory, up to the limit | The tables of the server (`_meta`, `_writes`, `_tombstones`, `_jobs`, `_migrations`, and in 3b `_kv`, `_cron`, `_route_codes`) by raw write, and the columns `_seq` and `_version` |
| | The memory of another runtime, the JS objects of another call, and Rust memory |
| | The writer for longer than its limits |

Two calls on one shared thread share the thread and its total of memory (the places), and nothing of JS: each has its own runtime and heap. This is a limit of resources, not of data: server code is trusted (section 15.1).


- The only way out of the sandbox is a primitive, and each primitive is a Rust function with its own checks.
- A build never runs code of `node_modules` on the host (part 5a); the server bundle does not change that. The build runs no install script; a package that has one gets a warning, and a package with a native addon is refused (section 5.3).
- The server bundle and its source map are never served (section 5.4). A web module cannot import server code (section 5.1).
- A value never becomes SQL text: `where` is a filter of the builder functions or the filter JSON, the server parses it to the filter tree with bound values (section 6.10), and `sql` is a template with bound values (section 6.5).

### 15.3 The checks: the safe path is the short path

Full authority is the default in hooks and jobs, because that code acts for the system: it allocates numbers, restates totals, cleans up. When code acts **for a person**, it says so in one word, and the rules of that person then apply to everything it does.

```ts
// Acts for the caller. Every read and write obeys the caller's rules. One name, no rule copied.
const mine = await db.as(user).find('drive/items', { where: eq(fields['drive/items'].folder, folderId) })
await db.as(user).update('drive/items', id, { name })

// The same work with full authority needs a check by hand, and a second check for the write.
// It is longer, and it is wrong when a rule changes:
const item = await db.get('drive/items', id)
if (!item || item.owner !== user.id) throw reject('forbidden', 'Not yours')    // a copy of the rule: do not do this

// When full authority is needed for the work, but the caller must be permitted, one line:
await authorize(user, 'update', 'drive/items', item)
await db.sql`UPDATE drive_items SET size = ${size} WHERE id = ${item.id}`

// A choice in the code, with no throw:
const canShare = await can(user, 'update', 'drive/items', item)
```

- `db.as(user)` cannot grant more than the user has: it is the client's own code path (section 10.2).
- `authorize` throws the same error that a refused client write gets, so a caller cannot tell the two apart.
- A guard fails closed (section 9.1). A hook that returns a wrong value fails the write (section 9.2).
- In a route (3b) the order is reversed, because a route always acts for its caller: `ctx.db` is `db.as(caller)`, and full authority is the longer `ctx.admin.db`.
- `db.as(user)` takes the role that the `user` object holds. Code that reads a user from `users` gets the current role; a `ctx.user` has the role of its connection, as rules have today.

## 16. Proof

Rules for every test of 3a: no test asserts an upper bound on elapsed time; no test polls with a deadline; a test waits on an event (`Pool::settled()`, `Jobs::idle()`, a commit, a log event, a gate that the test opens). No test sleeps. Time limits are tested with small settings and with code that never ends, or with an injected timer that only the test moves (`HookTimer`, `start_with_timer`, a test clock), so the result does not depend on the speed of the machine. A check that passes because a step did not run is a failed check.

### 16.1 Rust tests of the pool (`crates/ferrobase-js`)

- Load: a good bundle; a throw at load; a registration for a collection that does not exist, with the mapped source line; a registration after the load; a primitive at load; two runtimes with different tables.
- The engine facts (section 21, risk 9; facts file, sections 12 and 13): Rust holds the resolve function of a promise and resumes one call at a time; `idle()` returns at a job that throws; a runtime drops with the jobs of its queue and runs none; a clean call leaves no object after the drop of its context, and a leftover is seen in the object count; the memory limit of one runtime does not touch another runtime of the thread; the first context of each runtime has `DOMException`.
- The engine with a runtime for each call: a job that a stopped call left never runs, in no other call; the guard at the end of a call keeps a runtime with a leftover value and logs `runtime_kept`, and the process does not abort (the abort itself is tested in a child process); the memory limit of a call ends only that call, for the two forms of the thrown value; a call above the places of its thread waits; the interrupt of one call does not stop another call.
- Isolation: module-level state stays on one write runtime and is not seen on another; a recreated runtime has fresh state; a call on a shared thread starts with empty module state; two calls at one time on one shared thread do not see the globals of the other.
- Limits: `for (;;) {}` in each kind of hook gives its time-out and a recreated write runtime; `for (;;) {}` in a job gives the time-out of the turn limit, and no recreation; `await new Promise(() => {})` fails at once as a call that can never end, also while another call waits on the same shared thread; a hook that fills memory gives the memory error and a recreated runtime; a job that fills memory ends alone, and a call that waits on the same shared thread goes on; a call whose deadline passes does not stop the call that runs; the next call on the pool works.
- The queues: with every write runtime held by a gate, a write session beyond the queue limit gets `server_busy` at once; client sessions and server sessions get a write runtime in arrival order; server sessions hold at most their number of write runtimes, and those that wait do not count in the queue limit; `after` runs take at most their share of the places; an `after` run beyond the backlog is dropped with its `error` event.
- Server sessions: a hooked write of a job runs its hooks on a write runtime and never sees the module state of the job; a write with no hooked collection takes no write runtime; no write runtime in time throws `server_busy` in the job; a transaction of a job takes its write runtime before the writer (the lock order of section 8.2); two calls on one shared thread have each their own writer scope.
- The watchdog: a native loop on a shared thread abandons the thread, answers each call of the thread (the call that ran: `abandoned`; the others: `recreated` with `thread_abandoned`), and a new thread serves the next call.
- The swap: a call that a gate holds ends on the old generation while a new call runs the new code; a refused bundle changes nothing.
- The source map: a throw three calls deep in a TypeScript fixture is logged with the right files and lines.
- The pool model: the tests of subject 4 and subject 5 of section 7.8, for the hybrid: a loop and the memory limit on a shared thread end no write session; a write session gets its runtime while each place is taken; a cut call runs no JS and makes no request after the cut; a cut call in the writer scope frees the writer after one statement at most, for a hook and for a `db.transaction` of a job.

### 16.2 Rust tests of the write path (`crates/ferrobase-data`, `crates/ferrobase-sync`)

- The existing tests of `apply` and `write_batch` pass with `Authority::User` and a session of no hooks.
- With a scripted `HookSession` (no JS): the order of rule, type check, hook and statement; a `Timeout` in the middle of a batch rolls back and the writer serves the next command; depth 9 fails; a late change of `beforeCommit` fails.
- **The hook limits**, each with small settings and a scripted hook that never ends, so that the event names the limit: the record limit (`limit = record`); the commit limit (`limit = commit`); the transaction limit for hooks, with a record limit that is larger (`limit = transaction`); the limit of `db.transaction`, with hook limits that are larger (`limit = db_transaction`); the guard limits. A batch of 500 inserts with one `before` hook on each row passes with the default settings, and each record gets a new record limit (the scripted session reads the deadline of each call). The event `hooks_slow`.
- **Back-pressure:** with a gate that holds one transaction in a hook, N write sessions wait for the writer, the next session beyond the queue limit gets `server_busy`, a write with no hook commits after the gate opens, and no refusal is stored with a write key.
- **Filters:** for generated filters, the builder form and the JSON form give the same records through `db.find`, and the same records as a `sub` with that `where`. Each row of the table in section 2 of the null logic spec gives no match through `db.find`, with full authority and with `db.as(user)`. A null literal in each comparison and in the list of `inList` is refused with `invalid_expression` and the hint, in the two forms. A filter with a field reference of another collection is refused. `tsc` on a fixture refuses: a field that does not exist, `gt` on a `bool`, a null value operand, and a filter of another collection.
- **A reject in the middle of a batch:** ops 1 to 3 of 5 pass, the hook of op 4 rejects: no row of the batch is stored, no `Commit` is sent, the refusal is stored with the write key, and the same key gives the same answer with no hook call.
- **A differential test of authority:** for generated rules, users and rows, `db.as(user)` (through the JS API) and a client `write` frame give the same result for each op, and `can` gives the answer that the write then proves.
- Raw SQL: a write feeds a subscription; it fires no hook; the authorizer refuses each forbidden statement; `db.sql` with a string argument throws.
- **The writer and the disk** (section 8.10): the server's writer has `synchronous = NORMAL` and the default automatic checkpoint; a database that was closed in order keeps its id at the next open; a database that was not closed in order gets a new id, and a client that reconnects gets `resumed: false` and snapshots; `serve` keeps the id over a `SIGTERM` and changes it over a kill; a read that holds the WAL above a small ceiling is stopped with `server_busy`, and the WAL file goes back below the ceiling; a client sends a stopped `sub` again and its load ends well. The facts of SQLite that the ceiling uses each have a test.

### 16.3 An app with real hooks

- `example/server/index.ts` gets real server code for the notes app: a `before` hook that trims the title and rejects an empty one with `field: 'title'`; a guard that rejects a note whose `author` is not the caller's author row; a `beforeCommit` hook that keeps a note count on the author; an `after` hook that logs; a job. The Playwright tests of the example show the field error on the form.
- A fixture app for the Rust tests (`crates/ferrobase-js/tests/fixtures/boards`) has the cases of the survey: fill a secret on create; compute a field from another; refuse to remove the last owner; reject a folder move that makes a cycle (a recursive CTE); allocate a card number for each project; refuse to delete a posted entry; restate an entry in `beforeCommit`; enqueue a job in a `before` hook. Each case has a test that goes through the sync server with a real client frame.
- A fixture with an npm module that is pure JavaScript. A fixture with a Node built-in, and one fixture for each of the five checks for a native addon (section 5.3): each fails the build, and the error names the module and the check. A fixture with a package that has only a `postinstall` script: the build passes, and the warning names the package and the script.
- A fixture whose server code imports a value from a schema file fails the build with `server_imports_schema`. A fixture with a stale `ferrobase-fields.ts` fails with `server_fields_stale`. The server bundle of the example holds no code of `@ferrobase/client/schema` (a test reads the source map's list of sources).

### 16.4 Fault tests

| Fault | What the test proves |
|---|---|
| A hook that never ends | `hook_timeout`; the transaction is rolled back; the writer serves the next write; the write runtime is recreated |
| A loop in a job | The job fails with `timeout` (the turn limit); the other calls of its runtime end well; a client write with a hook commits while the loop runs |
| A job that uses all memory of its runtime (16 MiB) | That job: `out_of_memory`, one attempt. Each other job and `after` run on the thread goes on and ends as it would alone. No client write fails |
| A native loop in a job | The thread is abandoned; the job counts an attempt; the other calls of the thread end as `recreated` (a job: one attempt; an `after` run: `after_hook_lost`); a new thread serves the next call; a client write commits |
| A recreation while a job has a transaction open | The transaction rolls back; the writer serves the next write; the job runs again |
| A stop that was not clean | The next start writes a new database id; a client that reconnects takes snapshots (section 8.10) |
| A hook that uses all memory | `server_error`; the same three facts |
| A reject in the middle of a batch | Section 16.2 |
| A stop between the commit and an `after` hook | A gate holds the `after` backlog; the test commits, drops the server and opens the database again: the row is there; the `after` run never happens; a job that the same transaction enqueued runs one time |
| A stop while a job runs | A gate holds the job inside a database call; the test drops the server and opens again: the job runs again with `attempts` 2 |
| A job that fails 5 times | With a test clock: five runs at the stated delays, then `failed`, the `error` event, and no sixth run |
| Two enqueues with one key | One row while the first waits; a second row when the first runs |
| A random script of enqueues, failures, stops and clock moves (a property test) | Each enqueued job whose transaction committed ends as done or `failed`; no job of a rolled-back transaction runs; no job runs more than its attempt limit |

### 16.5 Logging

A test collects the events of one client write with a `before` hook that calls `log.info`: the event has `context`, `message` and `extra`, and is inside `ferrobase.before`, `write` and `connection`, with the fields of section 12.2.

## 17. Changes to the overall design

The owner accepted each change on 2026-12-06. The edits are made in `docs/specs/2026-11-30-ferrobase-design.md`. This section is the record of what changed, and where.

| # | The overall design said | It says now | Where |
|---|---|---|---|
| 1 | Logs and jobs are in a separate SQLite file | Logs are in a separate file. The job table is in the main database, so that an enqueue is part of the transaction of its write | Section 4, "Storage" |
| 2 | Jobs belong to the data core and to part 1e | Jobs are in part 3a, and cron is in part 3b | Section 3 (parts 1 and 3); section 4, "Other services"; section 12, the row of 1e |
| 3 | Jobs and cron are declared in the manifest | They are registered by calls while the server entry loads | Section 6, "Extension points" |
| 4 | The server makes no id | A client's write brings its own id. Server code makes an id with `newId()` | Section 4, "Row ids" |
| 5 | There are no generated type files | None for the client. Server code has one generated declaration file, with a companion module of field references | Section 4, "Schema and migrations" |
| 6 | Validation starts with the row rule | A `guard` hook runs before the transaction, and so before the row rule | Section 4, "Validation" |
| 7 | The WinterTC globals, with no exception | They come in part 3b. `fetch` and the timers throw while a transaction is open | Section 6, "Package server code" |
| 8 | Each package's server code is one module | Until sub-project 4 there is one directory, `<app>/server/`, treated as one package | Section 6, "Runtime pool" |
| 9 | (Part 5a) `ferrobase build` and `serve --prebuilt` write and load the web output only | They write and load the server bundle too, under the same build id | Section 6, "Package server code". Sections 5.4 and 5.5 of this spec replace the sentences of the 5a spec |
| 10 | (The thin slice) a thrown message goes to the client as `hook_rejected` | A rejection is `reject(…)` with the code `rejected`. A plain throw sends no detail. `hook_rejected` is removed | Section 6, "Extension points" |
| 11 | `log` sends warnings and errors to Sentry; logs go to stderr and to SQLite | Sentry and the log table in SQLite wait for part 1e. Part 3a writes `tracing` events to stderr | Section 6, "Logging, debugging, and tests"; section 10, "Operations" |
| 12 | A listener connection is pinned to one runtime and keeps its state in JS memory | The same text, marked as a question for part 3c (section 20) | Section 6, "Extension points" |

The owner's answers to section 18 changed four more places of the overall design:

| # | The overall design said | It says now | Where |
|---|---|---|---|
| 13 | A batch runs its hooks under one time budget for the batch | A limit for each record (100 ms) and a larger limit for all hooks of the transaction (5 s) | Section 6, "Extension points" |
| 14 | A dependency with an install script does not work, and the build gives an error | The error is for a Node built-in and a native addon. An install script alone is a warning. npm modules that are pure JavaScript are confirmed | Section 6, "Package server code" |
| 15 | Async with tokio (no word about the calls on one runtime) | One call or many calls at a time on a runtime: the first task of part 3a measures, and the owner chooses | Section 6, "Runtime pool" |
| 16 | The database primitive has the same query shape as the client | The same, and a filter uses the builder functions of client code | Section 6, "Primitives" |

The owner's decisions of 2026-12-07 change two more places. The last task of plan 2 makes these edits with the others:

| # | The overall design said | It says now | Where |
|---|---|---|---|
| 17 | (Row 15) one call or many calls at a time on a runtime: the owner chooses | Two kinds of runtime: write runtimes run the hooks of one write at a time; each other call gets its own runtime, and many such runtimes take turns on a shared thread | Section 6, "Runtime pool" |
| 18 | SQLite in WAL mode, with no word about the wait for the disk | The writer does not wait for the disk at each commit (`synchronous = NORMAL`). A power loss can lose the last commits; after a stop that was not clean the server writes a new database id, and each client takes snapshots | Section 4, "Storage" |

Not edited: the protocol version of the overall design (4). The null logic work changes it to 5, and part 3a changes it to 6 when it is built. "No debugger in v1" has no conflict: mapped stack traces are what the design asks for.

## 18. Decisions of this spec

The dialogue did not fix these. The owner answered each one on 2026-12-06. Each has the reason and the cost if it is wrong. The status is one of: **accepted** (as it was written), **changed** (the row has the new text, and what it replaced), **open** (until the first task of the plan). In the column "Reason", a decision with a number and no section is a row of section 4.

| # | Decision | Reason | Cost if wrong | Status |
|---|---|---|---|---|
| 1 | **JS never runs on the writer thread.** The writer drives a hook on a pool runtime and serves its database requests on the open transaction (section 8.2) | A runtime on the writer thread cannot be shared with jobs and routes, and async hooks would need a promise loop inside the writer | The core of 3a: a change moves `HookSession`, `TxServer` and the pool's mailbox | Accepted 2026-12-06 |
| 2 | **Lock order: a place on a shared thread, then a write runtime, then the writer; a hook chain uses one write runtime** (sections 8.2, 8.4) | The writer never waits for a runtime, so a full pool cannot stop writes, and depth 8 needs no 8 runtimes | A deadlock class comes back; a redesign of the session | Changed 2026-12-07. It replaced: runtime, then writer; the session of a server write was the caller's own runtime |
| 3 | **The pool is a hybrid: write runtimes (one top-level call at a time, one OS thread each) for write sessions, and for each other call a runtime of its own; many such runtimes take turns on one shared OS thread** (sections 7.1 to 7.5, 7.8) | The measurement of section 7.8: model (b) ends write transactions of other calls; model (a) starves the other calls or needs a thread for each waiting call. The facts of the job queue (facts file, section 13): calls cannot share one runtime | A loop of a call on a shared thread holds the other calls of the thread up to the turn limit; each such call pays a new runtime and a load of the bundle (not measured for a real bundle); more memory for each waiting call; two kinds of runtime to build and to test | Decided 2026-12-07 by the owner, in two steps: first a context for each call in a shared runtime, then, after the facts of the job queue, a runtime for each call (section 7.8). The record of the measurement (2026-12-06 and 2026-12-07): model (b) fails criterion 2 of section 7.8; model (a) with the queue of 7.5 starves the calls that are not write sessions under write load; model (a) with a fair queue runs at most a quarter of them at one time; the hybrid (write sessions on model (a) runtimes, other calls on shared model (b) runtimes) passes criteria 2, 3 and 4 with a writer that does not wait for the disk (criterion 3 with the disk in is not measured), and criterion 1 only with a context for each call on the shared runtimes, on the condition that a transaction of a shared call does not run on its shared runtime (section 7.8; facts file, sections 9 and 10). It replaced: "one top-level call at a time on a runtime" as a fixed rule, and then the open choice between model (a) and model (b) |
| 4 | **A time-out, the memory limit or a stuck call recreates the runtime** (section 7.4) | QuickJS cannot cancel a suspended async function; a new runtime leaves no state behind | A user who can cause slow hooks causes reloads; the cost is one load of the bundle each time | Accepted 2026-12-06 for a write runtime. Changed 2026-12-07 for a call on a shared thread: a time-out, the memory limit or a stuck call ends only its call (its runtime is dropped); only a panic in a primitive or a thread that ended or was abandoned ends the other calls of the thread (section 7.4) |
| 5 | **Three hook limits: 100 ms for the `before` hooks of each record; 100 ms for the `beforeCommit` hooks of each collection; 5 s for all hooks of the transaction. Each is CPU time: the runtime thread in the turns of the hooks, and the writer thread in the serves of their database calls. A wall limit for hooks (5 s by default, never below the transaction limit for hooks) is the backstop. The guards have 100 ms of CPU time for each op and 5 s for the batch, and the wall limit for hooks for the batch. `db.transaction` keeps its 1 s of wall time from "begun" to the commit, with the hook limits inside it** (sections 8.7, 8.9) | A batch of 500 rows with a hook on each row must pass; one slow record must still fail fast; the writer must have a known longest hold; a write must not fail because the OS scheduler holds the thread of its hook | One transaction can hold the writer for 5 s of wall time of hooks, and other writes then wait or get `server_busy`; the cure is a setting | Changed 2026-12-06. It replaced: one budget of 100 ms for all `before` and `beforeCommit` hooks of a transaction. Changed 2026-12-22 (owner decision; section 18.2). It replaced: each limit is wall time with the database calls of the hooks |
| 6 | **The global `db` throws while a transaction of the call is open; a hook uses `ctx.db`, a callback uses `tx`. `can`, `authorize` and `jobs.enqueue` join the transaction** (sections 6.4, 8.6) | A global `db` that joins without a word makes a write of another async branch part of a transaction; one that goes to a reader waits on its own writer | More typing (a helper takes `db` as a parameter); a later change to a joining `db` is compatible | Accepted 2026-12-06 |
| 7 | **A `before` hook changes `record` in place and returns nothing; a return value is an error** (section 9.2) | One way to change a record; a forgotten `return` cannot lose a change | Code in the style of the thin slice (`return { ...row }`) must be rewritten | Accepted 2026-12-06 |
| 8 | **`can` and `authorize` take the collection as an argument: `can(user, operation, collection, record)`** (section 6.6). The owner's first form had no collection | A plain record does not tell its collection, and a hidden mark is lost by a spread (`{ ...note }`) | One more argument at each call; a change later is a rename in app code | Accepted 2026-12-06 |
| 9 | **The check that throws is named `authorize(user, operation, collection, record)`. `can(user, operation, collection, record)` stays** (section 6.6) | An import named `require` can collide with CommonJS tools (TypeScript's TS2441 with CommonJS output, a bundler's `require` detection). `authorize` has no such collision, and the plan needs no proof of the name | A rename before any app code exists | Changed 2026-12-06. It replaced: the name `require` |
| 10 | **Namespaces for registration: `hooks.guard/before/beforeCommit/after` and `jobs.define/enqueue`** (section 6.1), in the place of a bare `job(…)` | Few names, one form; 3b adds `routes.*` in the same form | A rename | Accepted 2026-12-06 |
| 11 | **Collections are named by the client address (`notes/notes`)** (section 5.1) | One name for a collection on the client and on the server; no rule for short names is needed before sub-project 4 | Sub-project 4 may want short names inside a package: an addition | Accepted 2026-12-06 |
| 12 | **Server code writes a filter with the builder functions of client code (`eq(note.owner, id)`, `and`, `or`, `not`, `isNull`, `inList`), on top of the public filter JSON. The JSON form stays accepted. The functions come from `@ferrobase/client/filter`; the field references come from a generated module; the schema module stays out of the server bundle; the three-valued null logic applies, and a null literal is refused** (section 6.10) | One way to write a filter on the client and on the server, with the types of the schema; the JSON stays the one public format | A generated module to keep current (`build` fails when it is stale); the builder functions move to a new module of the client package | Changed 2026-12-06. It replaced: `where` is only the filter JSON |
| 13 | **`guard` details: it gets `old` from a reader before the transaction, runs before the row rule, and runs inside the transaction for `tx.as(user)`** (section 9.1) | A rule check before the guard is not possible outside the transaction: a rule with `exists` reads the earlier ops of the batch | A guard can see a record that the caller cannot write; a guard is not a data rule (the record can change before the transaction) | Accepted 2026-12-06 |
| 14 | **`beforeCommit`: one walk in registration order, each hook at most one time, a late change is an error** (section 9.3) | No loop, and a wrong order is found at the first run | An app with two hooks that feed each other must merge them | Accepted 2026-12-06 |
| 15 | **Foreign-key actions and raw SQL:** a cascaded row fires no `before` hook but is in `beforeCommit` and `after`; a row that only raw SQL changed fires no hook at all (sections 9.2 to 9.4) | SQLite does a cascade inside one statement; decision 5 says raw SQL skips hooks | An `after` hook that keeps an index misses raw writes; the app must do that work beside its raw SQL | Accepted 2026-12-06 |
| 16 | **`after` runs are dropped, with an `error` event, beyond a backlog of 10,000. An `after` run is also lost when its shared thread ends (`after_hook_lost`)** (sections 7.4, 7.5) | Decision 11: a write never waits for `after` hooks | Lost runs under a burst or beside a faulty call; work that must not be lost is a job | Accepted 2026-12-06; the second sentence added 2026-12-07 |
| 17 | **The job table is in the main database, with no lease time:** a `running` row at start is waiting again, and the cut run counts as an attempt (sections 11.1, 11.5) | One server holds the data directory; an enqueue must commit with its write | Job writes share the single writer with data writes | Accepted 2026-12-06 |
| 18 | **`key` is unique for each job name, only among waiting jobs; a done job is deleted; a failed job is kept 7 days** (sections 11.1, 11.2) | "While the first waits" in decision 12; the log has the history | No list of done jobs for an admin screen (sub-project 7 can add a table) | Accepted 2026-12-06 |
| 19 | **Retry delays 10 s × 2^(n − 1), at most 1 h, with no random part** (section 11.4) | One server, so no herd; tests are exact | Retries against an outside service are in step; a random part is a small addition | Accepted 2026-12-06 |
| 20 | **Protocol version 6: `field` and `reason` in `writeResult.error`; `hook_rejected` removed; `server_error`, `server_busy` and `rejected` added** (section 14.2) | Decision 8: a rejection has the shape of a validation error, and that shape had no `field` | The client adapter changes in 3a; an optional key under version 5 is the other choice | Accepted 2026-12-06. The number was 5. The null logic work takes 5, and this version follows it |
| 21 | **The build fails only for a package of the server bundle that has a native addon (five checks), and for bundled code that imports a Node built-in. A package that has an install script and none of those gets a warning that names the package and the script** (section 5.3) | An install script that only prints a text, or that builds an optional part, does not stop a pure package | A package that needs the result of its script fails at run time, after a warning | Changed 2026-12-06. It replaced: each install script fails the build |
| 22 | **The swap trigger in 3a is `SIGHUP`, and a build with another schema version is refused** (section 7.6) | Part 5d owns the file watch, and sub-project 7 the admin API; a signal needs neither | A second trigger later; none is removed | Accepted 2026-12-06 |
| 23 | **`<data>/web` becomes `<data>/build`, and `build.json` gets format version 2 with a `server` key** (sections 5.4, 5.5) | Decision 16: one output, one build id | A change of server code alone changes the build id, so web clients reload after it | Accepted 2026-12-06 |
| 24 | **Raw SQL of server code runs under an authorizer** (section 6.5): no DDL, no `PRAGMA`, no write to a `_` table, `_seq` or `_version` | The overall design asks for the DDL guard; a raw write to `_seq` would break reconnect | A statement that an app needs is refused; the list can shrink | Accepted 2026-12-06 |
| 25 | **One generated declaration file, `server/ferrobase-env.d.ts`, with its companion module `server/ferrobase-fields.ts`, and the command `ferrobase types`** (sections 6.9, 6.10) | The types of `db` need the list of schemas; the row types stay inferred; the field references need the field names with no import of a schema file | Two files to keep current; `build` warns for the first and fails for the second when it is stale | Accepted 2026-12-06. Row 12 added the companion module |

### 18.1 The decisions of 2026-12-07: the hybrid, and the writer

The column "Who" tells who decided. **Owner**: the owner's own decision; it is binding. **Ruling**: the owner did not answer this question; it has the recommendation of the design draft (Q rows), or a design that the plan writer made for an owner's decision (W and X rows). The owner can change a ruling; the cost is an edit of this spec and of the plan before the task that builds it. Rows 2, 3, 4 and 16 above hold the same decisions in short.

| # | Question | Decision | Section | Who | Cost if wrong |
|---|---|---|---|---|---|
| A | The pool model | The hybrid with a runtime for each call on the shared threads (design E of the facts file, section 13.2). It replaced, on the same day, the hybrid with a context for each call (option D of the facts file, section 9.6): a stopped call left its jobs in the one queue of the shared runtime | 7.1, 7.8 | Owner | Row 3 above. A real bundle can need more memory for each runtime than the measured 0.3 to 1.5 MiB; then fewer calls wait on a thread. The way back is a drain of the queue (design A), with the same engine interface |
| A2 | The memory limit of a call on a shared thread | 16 MiB, a setting. The write runtimes keep 128 MiB | 7.4, 13 | Owner | A job that needs more memory fails with `out_of_memory` until the setting is raised |
| A3 | A total for each shared thread | Yes: the calls at one time on a thread times the limit of a call stay under a total, and a call above it waits | 7.4, 7.5 | Owner | None known for the rule |
| A4 | The size of the total, and what "waits" means | 2 GiB for each thread, a setting: 128 places. The reason: the worst case of one thread is then 2 GiB, and the measured memory of 128 waiting calls is 35 to 190 MiB. A job waits as a row, an `after` run in its backlog; no call of 3a gets `server_busy` for a place; a route of 3b gets it after a wait that the 3b spec sets. No setting for a count of calls beside the total | 7.4, 7.5, 13 | Ruling | 128 calls for each thread are half of the 256 of the first decision: with S shared threads only 128 × S slow calls wait at one time. On a machine with little memory, 2 GiB for each thread is too much when many calls fill their heaps at one time. The cure is the setting. Owner decision, 2026-12-10: the default stays 2 GiB. Updated 2026-12-26, G125: a place is the loaded size plus the growth cap plus the call memory, so a thread has at most 102 places with the defaults, and the loaded size can lower the number further. The numbers 128 in this row are those of the ruling |
| A5 | The guard at the drop of a runtime | The engine drops its JS values and the context, and reads the object count when the queue is empty. Not 0: the runtime is kept aside, counted and logged (`runtime_kept`), never dropped; on a shared thread it holds a place. A stopped call with jobs in its queue is dropped with no read | 7.4 | Ruling | A leftover in a stopped call that left a job aborts the process: the count cannot tell it from the jobs. The tests of the engine hold that a stopped call leaves no value |
| A6 | The bound on kept runtimes | 8 for one start of the server (`EngineCounts`), a constant. At the bound: the event `kept_runtimes_full` and an orderly stop with a failure status | 7.4 | Ruling | A defect of the engine that leaves a value at each call stops the server after 8 calls, again after each start. Without the bound the process would lose memory with no end |
| A7 | A panic in a primitive on a shared thread | As before: the thread ends with each of its call runtimes, and each started call ends `recreated` with the reason `panic` | 7.4 | Ruling | One defect in a primitive ends at most 102 calls (updated 2026-12-26, G125). To end only the call of the panic, the Rust state of the thread must be proved good after a panic |
| A8 | `FinalizationRegistry` and `WeakRef` in server code | They stay. A callback is a job of the runtime of its own call | 7.3 | Ruling | None known: a clean call with a registry leaves no object (facts file, section 13.1, J16) |
| A9 | The criteria of section 7.8 with a runtime for each call | 1: true by the construction, with tests. 2: true for client write sessions (measured for the hybrid), and the memory limit of a call ends no other call (measured: facts file, section 13.5). 3 and 4: measured for a context for each call (1.03 times; 99 %), not measured for a runtime for each call; the set-up ratio is 1.01 to 1.19 | 7.8 | Ruling (the reading of the measurements) | The cost of a call with a real bundle is higher than the ratio says; Task 12C of the plan measures it and stops for the owner |
| Q1 | Which call runs where, and who says so | Fixed by the kind of the call, in Rust: a write session on a write runtime; an `after` run, a job and a route on a shared thread. The app declares nothing | 7.1 | Ruling | A job that needs the isolation of a write runtime cannot get it until an option of `jobs.define` is added |
| Q2 | Where jobs and `after` runs go | The shared threads | 7.1, 9.4, 11.3 | Owner | A job or an `after` run waits behind a loop of another call up to the turn limit, and ends when its thread ends |
| Q3 | `db.transaction` in a call on a shared thread | Permitted. Its hooks run on a leased write runtime. Criterion 2 of section 7.8 then holds for client write sessions only | 8.5 | Owner | Under a call that loops, the transactions of other calls on its shared thread roll back, and the writer is held up to 1 s each time |
| Q4 | A record write with hooks from a call on a shared thread | It takes a server session: a write runtime for its guards and hooks, only when a client batch of the same ops would take a session. `db.transaction` takes its session before its command goes to the writer | 8.4, 8.5 | Ruling | Each hooked write of a job waits for a write runtime; a hook does not see the module state of the job |
| Q5 | The queue of the write runtimes for server sessions | One queue in arrival order; at most half of the write runtimes for server sessions; those that wait do not count in the 1,000; a wait until 5 s or the end of the call, then `server_busy` in JS | 7.5 | Ruling | With a cap that is too small, jobs with hooked writes are slow; with one that is too large, client writes wait. The two values are settings |
| Q6 | Deadlock and starvation | The lock order of section 8.2; the wait for "begun" ends with the call | 8.2, 8.5 | Ruling | A deadlock stops each write that needs a hook; a test holds the order |
| Q7 | A new runtime for each call, or runtimes that are used again | A new runtime and a new load for each call (the owner). Reuse stays behind the same setting, now for idle runtimes (`--shared-idle-runtimes`), default 0: a runtime of a call that ended clean, with its context, serves the next call with no load; an idle runtime is inside the places of its thread and is dropped when a call needs its place (a ruling: the reuse of the first decision, moved from a context to a runtime). A real app bundle is measured before reuse becomes a default. Changed by g105 (owner ruling 2, 2026-12-23): after that measurement the default is 2 idle runtimes for each shared thread | 7.3, 7.5, 13 | Owner; Ruling for the idle runtimes | Each call on a shared thread can cost milliseconds of load for a real bundle (measured for a made bundle of 153 KB: 4.7 ms on macOS, 19 ms on the Linux machine) |
| Q8 | The promise about module state | One promise for all code: a cache only, which a call can find empty at any time | 7.3 | Ruling | An app that keeps a counter in a module variable works in a hook and not in a job; the words forbid that app |
| Q9 | How Rust knows which call runs; JS of a cut call | Rust resumes one call at a time: it holds the resolve function of each primitive's promise. A cut call runs no JS after the cut: its runtime is dropped with its jobs. The first form of this row (a context for each call) was false for the engine: a job that a stopped call left ran in the next turn (section 21, risk 9). With a runtime for each call, Rust also knows the call of each native function with no look-up: a runtime has one call | 7.1, 7.3 | Owner (with Q14) | The fallback of the first form (spawned futures with refused primitives) is not used: it does not stop the JS of a cut call (facts file, section 13.2, design D) |
| Q10 | The load of the runtime of a call | Inside the time of the call and under the load limit; a failed load fails only its call; the table is compared by count and hash | 7.2 | Ruling | A bundle whose load depends on the clock passes the start and fails calls later; the event names the cause |
| Q11 | One runtime loop or two | One engine with a kind (`Write`, `Shared`) | 7.1 | Ruling | A defect of the engine reaches the two kinds; the limit tests run on the two |
| Q12 | The memory limit on a shared thread | It ends only the call that reaches it, with `out_of_memory`. No runtime is recreated, and no other call gets `recreated`. A job counts one attempt only for its own memory. An `after` run that reaches the limit fails as one that throws; no other `after` run is lost. (The first form recreated the shared runtime and ended each started call.) **Changed 2026-12-09:** the limit throws `null` when no memory is left for its error object, and `null` can be caught; a call that catches it goes on under the same limit and can end with its own result, not `out_of_memory`. Memory stays bounded by the limit, time by the deadline and the turn limit, and the runtime is dropped at the end of the call (facts file, section 13.5) | 7.4, 11.4 | Owner (with A and A2); the change: Owner, 2026-12-09 | A job that fills its 16 MiB at each attempt reaches `failed` after its attempts; no other job pays. A job that catches the `null` form can succeed at an attempt that reached the limit |
| Q13 | The size of the memory limits on a shared thread | Row A2 (16 MiB for a call) and row A4 (2 GiB for a thread). The admission rule is the places. With 0 idle runtimes (row Q7), the three defaults are an owner decision, 2026-12-10 | 7.4, 13 | Owner; Ruling; owner decision, 2026-12-10 | Rows A2 and A4 |
| Q14 | The interrupt handler with many calls on one thread | Each runtime has its own handler. It reads only the end of its own call: the deadline, and on a shared thread the turn limit of 1 s. The turn limit stays, because a loop holds the thread | 7.4 | Owner | A job that computes for more than 1 s with no `await` fails; the setting raises the limit |
| Q15 | The JS stack | No change: 1 MiB on the two kinds | 7.4 | Ruling | None known |
| Q16 | The log budget | For each top-level call | 7.4 | Ruling | None known |
| Q17 | How many runtimes of each kind | Two settings for the counts (write runtimes, shared threads); the calls for each shared thread come from the two memory settings (row A4); no pool size and no `write_share` | 13 | Ruling | Defaults that are wrong for a small machine; each value is a setting |
| Q18 | The places of each class, and job concurrency | No order between the classes; `after` runs take at most half of the places; job concurrency 4 for each shared thread. Changed by g105: route, registry and listener calls start before `after` runs and jobs on a thread, and the default of `after` runs is 2 for each shared thread, at most half of the places | 7.5, 11.3 | Ruling | A job queue that grows; a setting |
| Q19 | An abandoned shared thread | A watchdog of the pool; the call that ran is `abandoned`; each other started call of the thread is `recreated` (its runtime lives on the lost thread); a new thread in the slot; no cap on abandoned threads. The engine patch that would close the class is on hold, and nothing here depends on it | 7.4 | Ruling | A bundle with a native loop in a job takes one core for each run, up to the attempt limit |
| Q20 | A shared thread that ends while calls wait on it | It fails only a call that has started; a call with a place and no JS run starts again on a live thread | 7.4 | Ruling | Without the rule, calls fail that did nothing |
| Q21 | The writes of a call that a recreation ends | No new mechanism: a queued write commits; a server session ends with its batch; an open transaction rolls back when its handle drops | 7.4 | Ruling | A transaction that stays open holds the writer until its 1 s limit |
| Q22 | What the owner of a call learns | The outcomes `recreated` and `abandoned`, with `reason`; `runtime_recreated` gets `kind` and `calls` | 12.2 | Ruling | An operator cannot tell a faulty job from a job beside one |
| Q23 | Order | No new guarantee; the runs of different commits have no order | 9.4 | Ruling | An app that needs `after` runs in commit order has none |
| Q24 | What an app author sees differently on the two kinds | The table of section 7.3 | 7.3 | Ruling | None: it states the other rows |
| Q25 | The swap | An old shared thread ends when its last call ends; a server session takes a write runtime of the current generation | 7.6 | Ruling | A job of the old code runs hooks of the new code for one write |
| Q26 | Parts 3b and 3c | A route holds a place; for listeners only "state held in Rust" needs no third kind of runtime | 19, 20 | Ruling | Part 3c needs a runtime that is pinned to a connection |
| W1 | The writer and the disk | `synchronous = NORMAL`; the automatic checkpoint in line (SQLite's default); no checkpoint thread; no larger `wal_autocheckpoint` | 8.10 | Owner | A power loss loses the last commits (accepted) |
| W2 | After a stop that was not clean | A new database id, so each client takes snapshots | 8.10 | Owner | A full resync of each client after each such stop |
| W3 | The production system | Linux. macOS is not: no `fullfsync` work | 8.10 | Owner | None for Linux |
| W4 | A long read | The server may stop a read that holds the WAL above a ceiling | 8.10 | Owner | A read that must be sent again |
| W5 | How the server knows that a stop was not clean | The row `open` of `_meta`, written with a wait for the disk at open and removed at an orderly stop. A crash of the process counts as not clean | 8.10 | Ruling | A resync after each crash of the process, though it lost nothing. A check of the boot id of the operating system could spare it: an addition |
| W6 | The stop of `serve` | An orderly stop of the writer on `SIGTERM` and `SIGINT`; no wait for calls | 8.10 | Ruling | Without it, each restart is a full resync |
| W7 | The measure and the size of the ceiling | The size of the WAL file, read after each commit; 256 MiB; `journal_size_limit` equals the ceiling | 8.10, 13 | Ruling | Reads stopped too often, or a WAL that is too large; a setting. The facts of SQLite behind it have a test first |
| W8 | Which reads a round stops | Each read that runs on a reader connection; the next round after one more quarter of the ceiling | 8.10 | Ruling | Short reads are sent again with no need |
| W9 | The error of a stopped read, and the retry | `server_busy`; the client sends the frame again as for `rate_limited`, 5 times at most | 8.10, 14.2 | Ruling | An app sees `server_busy` for a read that is always long under write load |
| X1 | A transaction that only enqueues a job | The enqueue counts as a change: the transaction commits, takes a sequence number and publishes a `Commit` | 10.4 | Ruling | One sequence number and one empty `commit` frame for each such transaction |
| X2 | Two public types named `RuntimeSettings` | The type of the binary is `ServerCodeSettings`; `ferrobase_js::RuntimeSettings` keeps its name (it is built and in use) | 13 | Ruling | A rename |
| X3 | How a call names an `after` hook or a job | `CallTarget` in `ferrobase-js`; `HookKind` of the data core keeps its three kinds | 8.3 | Ruling | A rename |

### 18.2 The decisions of 2026-12-22: hook limits that count CPU time

Plan: `docs/plans/2026-12-22-hook-limit-cpu.md`. The problem: each hook limit counted the wall time of a hook call, so on a loaded server the time in which a thread waits for the OS scheduler counted, and a write failed with `hook_timeout` for no fault of its hook (section 8.7). The columns are those of section 18.1.

| # | Question | Decision | Section | Who | Cost if wrong |
|---|---|---|---|---|---|
| C1 | Which limits count CPU time | The record limit, the commit limit, the transaction limit for hooks, the guards of one op, and the guards of one batch (now a sum of CPU time, as for the hooks). The limit of `db.transaction`, the call limit, the turn limit, the data step of a migration, the waits in the queues and the end of the call for the guards of `db.as(user)` stay wall time | 8.7, 8.9 | Owner | One more limit to move later, with the same mechanism |
| C2 | What the CPU time of a hook call counts | The runtime thread in the turns of the call and of its nested calls, plus the writer thread while it serves the database requests of the call. Each serve is charged one time, to the outermost call, when its answer goes back; a serve that contains nested serves charges its own time less theirs | 8.7 | Owner | A hook with many cheap requests gets a little more or less than its share; the wall limit bounds it |
| C3 | The backstop | The wall limit for hooks, `--hook-wall-limit-ms` / `serverCode.hookWallLimitMs`: the wall time of all outermost hook calls of one transaction, and with its own count of all guards of one batch. The default is the transaction limit for hooks (it follows a given `--transaction-hook-limit-ms`), so the longest hold of the writer stays 5 s: a writer hold stops each write of the instance. A given value below the transaction limit for hooks refuses the start, with a message that names the two flags | 8.7, 13 | Owner | One number |
| C4 | The error | The client gets `hook_timeout` for each limit, and its retry rules do not change (changed 2026-12-24: the client does not send the write again, and the `reason` of the error names the limit). The log field `limit` and the JS `reason` name the limit; the wall limit is `hook_wall` | 8.7, 14.2 | Owner | A name |
| C5 | The load limit | It starts at the entry module of the first package, after the glue settled, and counts the CPU time of the runtime thread. A wall backstop of two times the limit counts from the same point; it is also the end that the watchdog reads. The error stays `LoadError::Timeout`, code `timeout` | 7.2, 7.4, 13 | Owner | One more wall backstop number; loads do not hold the writer |
| C6 | A thread CPU clock that cannot be read | That call counts wall time against its CPU budget, as before (fail closed). A held test clock gives a constant CPU time, so no CPU limit ends | 8.7 | Ruling | None known: the limit still ends |
| C7 | Raw SQL in a hook | The progress handler stops a statement at the wall end of the hook scope, not at the CPU budget. The CPU time of the writer is charged when the serve answers, so the next turn ends the hook | 8.7 | Ruling | One long statement can run past the CPU budget, inside the wall limit |
| C8 | A reload of a write runtime before a hook call | The start CPU of the call is read after the reload, so the reload does not use the budget. A load time-out of the reload inside a hook call names `hook_wall` | 8.7 | Ruling | A log name |
| C9 | A hook call that ends `Ok` past its CPU budget | Accepted; the next call that shares the used-up limit (the same op, or the transaction when its limit for hooks is used up) has no budget and is refused. The next op gets a full record limit | 8.7 | Ruling | Less than a millisecond over a limit |
| C10 | A charge whose answer is dropped (a `Floating` end, an end at a limit while a serve runs) | The engine's budget does not see the charge; the call has ended then. The lease adds each charge that it sent for the call and its nested calls to the runtime CPU time of the engine, so the CPU time of the call (`HookOutcome::cpu`) and the sums of the transaction count it. A call that the lease cuts at its wall end counts its wall time (fail closed) | 8.7 | Ruling | None |
| C11 | `eval_for_tests` | Keeps a wall end only: it is a seam of tests, not a path of production | 7.2 | Ruling | None for production |
| C12 | `hooks_slow` | Reads the sum of the CPU time | 8.7 | Ruling | An operator who looks for scheduler delays does not see them in this event |

## 19. Open questions for part 3b

Part 3b is built, and section 22 answers each question below (the rulings of its plan). The text of this section is the record of what 3a left open.

Decided: decisions 18 and 19 of section 4, and the shape of section 2.2. Part 3a leaves these for the 3b spec:

- The route API: the path syntax, the request and response objects (WinterTC `Request` and `Response`, or a smaller form), streams for upload and download, and the body limits.
- How a route gets its caller before part 1c exists.
- The one-time code and signed-token helper: the storage of codes, the key of the signature, the life of a token.
- Closed by the hybrid (section 7.8): a route runs on a shared thread and holds a place, not a runtime. Open for 3b: the largest number of routes at one time (a share of the places, as `after` runs and jobs have).
- `expand` and aggregates in `db.find` for `db.as(user)`.
- KV: its scope (for each package), its limits, and whether a KV write can join a transaction.
- Cron: the schedule syntax, the time zone, and the rule for a run that the server missed while it was stopped.
- The TypeScript data step of a migration.
- The vitest harness: how a test process starts the server in-process with no Node add-on (the server is a Rust binary), and how `jobs.idle()` and `hooks.settled()` cross to the test.

## 20. Open questions for part 3c

Decided: registries and listeners are part 3c, and both register at load time as hooks do.

- **Listeners against the pool of 3a** (row 12 of section 17). A connection's state in JS memory is lost when its runtime is recreated for the fault of another call. The choices: runtimes that only listeners use; state of a connection held in Rust and passed to each call; or the accepted rule "a recreated runtime closes its connections". With a runtime for each call, no state of a connection lasts in JS memory between two commands. Of the three choices, only "the state of a connection is held in Rust and passed to each call" needs no third kind of runtime.
- A call that is sent to a named runtime (the connection's), which the pool of 3a does not have.
- The drain of the old generation at a swap: 30 s for listener connections, against "the old generation ends when its calls end".
- The registries: the list of extension points, and the call form of each (a registry call is a new kind of top-level call, with a span and a limit).

## 21. Risks, and what the plan's first task must find out

1. **The pool model** (section 7.8). The first task of the plan measures model (a) and model (b), writes the numbers into section 7.8, and the owner chooses. No other task of the pool starts before that.
   - *What the task found (2026-12-06):* model (b) fails criterion 2 in each measured form, and criterion 1 with handles only; model (a) with the queue of 7.5 starves the calls that are not write sessions under write load (8 slow calls in 30 s, against 1536 for (b)). Open: the owner's decision (section 7.8).
   - *Decided 2026-12-07:* the hybrid; first with a context for each call, and then, after risk 9, with a runtime for each call on the shared threads (section 7.8).
2. **`rquickjs` 0.15 with its async runtime on one thread for each runtime.** The same task proves: an `async` hook that awaits a Rust future; a nested call on the same context while the first waits; the interrupt handler with two active deadlines; the memory limit with pending promises; the drop of a runtime that has pending promises. If the async runtime cannot do a nested call, the fallback is the sync API with a job loop that Ferrobase drives (`Runtime::execute_pending_job`), with the same model.
   - *What the task found:* the five proofs pass with the async runtime; no fallback. The out-of-memory error at 16 MiB is `null`. New: the futures of a runtime have one waker, so a cut call that polled last takes the wake-up of the others with it; a driver task (`AsyncRuntime::drive`) cures it. New: the memory limit and the heap belong to the whole runtime, not to a context.
3. **An ES module with a module that Rust declares** (`ferrobase:server`) in `rquickjs`, and the read of the registration table after the load.
   - *What the task found:* confirmed with `Module::declare_def`, without the feature `loader`. Rolldown 1.3.2 keeps the import with `external: Some(ResolvedExternal::Bool(true))`.
4. **The cost of a hook call across threads.** Each call and each database request of a hook crosses two channels. The first task measures an empty `before` hook for each of 500 inserts and one `db.get` inside a hook, for each pool model, and puts the numbers in the spec. The numbers also show how much of the transaction limit for hooks (5 s) a batch of 500 rows uses. No test asserts them.
   - *What the task found:* an empty hook costs about 7 µs for each record in models (a) and (b); 500 rows use 0.08 % of 5 s. A hook with one `db.get` adds less than the noise of one commit (about 60 µs).
5. **The SQLite authorizer and the progress handler** on the writer connection, beside the preupdate hook: `rusqlite` features, and their cost when no raw statement runs.
   - *What the task found:* the three hooks work on one connection with the feature `preupdate_hook`; the cost is +2.3 % for 10,000 inserts. The DDL action is not always the first action of a statement. A stopped statement leaves its transaction open, so the writer rolls back by itself.
6. **Stack frames of QuickJS** for an ES module: the file name and the positions that the source map needs.
   - *What the task found:* the frame is `    at name (server/index.js:8:15)`, with lines and columns from 1. `oxc_sourcemap` maps it with no new crate; the `sources` of the map are relative to the map, so the build sets `sourcemap_path_transform`.
7. **Same bytes of the server bundle on each machine**, with `node_modules` in it.
   - *What the task found:* not part of the first task; Task 3 of the plan proves it.
8. **The move of the builder functions** into `client/src/filter.ts`: the brand sets must stay one set when the server bundle holds `@ferrobase/client/filter` and a schema file holds `@ferrobase/client/schema`, and the typed forms of the comparisons must not break a rule of a schema file (`eq(user.role, 'admin')`).
   - *What the task found:* not part of the first task; Task 2 of the plan proves it.
9. **The engine for a context for each call.** Three facts are not proved: an ES module loads in a second context of one runtime with its own module state; Rust can hold the resolve function of a promise and so resume one call at a time; a dropped context with pending promises frees its memory and runs no JS. Task 12A of the plan proves them before any code of the pool, and stops for the owner when one is false.
   - *What the task found (2026-12-07, corrected in its fix round):* on macOS and on Linux, facts 1 and 2 are true, and so is the fact of the turn limit (an interrupt in one context leaves the other contexts usable). Fact 3 is true only in part: a dropped context with no job in the queue runs no JS and frees its memory; a job left in the queue by a stopped call runs at the start of the next turn, also when its context is dropped, under that turn's interrupt. So "a cut call runs no JS after the cut" does not hold for the engine as it is: Task 12B waits for the owner's decision on the remedy. Also, a second `AsyncContext::full` context of a runtime has no global `DOMException`, so `ferrobase:server` does not load in it; a context of `custom` intrinsics has it (a choice for the owner or Task 12B). The drop order: every `Persistent` is dropped before the runtime, and no JS value is held in Rust state that a value of the same runtime owns without a removal path; else the drop of the runtime aborts the process, in release builds too (facts file, section 12).
   - *The remedy (2026-12-07, the owner):* a runtime for each call on the shared threads. Five remedies were probed on macOS and on Linux (facts file, section 13): a drain of the queue works only with a bound and with `unsafe` calls of the engine; a recreation of the shared runtime ends each other call on it; the engine has no function that removes a job; the fallback of Q9 does not stop the JS of a cut call; a runtime for each call has no shared queue, and it also gives each call its own memory limit and `DOMException`. Its costs are in the facts file, sections 13.3 and 13.4. The abort at a leftover value stays a risk, at the end of each call now; the guard of section 7.4 keeps such a runtime and does not drop it.
10. **The load of a call runtime for a real bundle.** The measured costs are for a script of about 50 lines (about 0.1 ms for a context) and for made modules (facts file, section 13.3: 0.4 ms for a small module and 4.7 ms for one of 153 KB on macOS; 1.5 ms and 19 ms on the Linux machine). The task that builds the shared threads (Task 12C of the plan) measures the example bundle and one bundle with npm modules, with the real engine. The result decides the default of the idle runtimes and of the total of a shared thread; until then those defaults are provisional.
   - *What the task found (2026-12-10, facts file, section 14):* with the engine, a call with a new runtime takes 2.0 ms (the example bundle, which has no server code yet), 2.2 ms (a bundle with two npm modules) and 18 ms (a made module of 170 KB) on the Linux machine (median of 20 runs; 0.6, 1.5 and 6.5 ms on macOS under a high load); a call on an idle runtime takes 66 to 139 µs (18 to 43 µs on macOS). A loaded call runtime uses 0.2 to 1.4 MiB of its 16 MiB; a call that waits holds 0.3 to 1.5 MiB of resident memory. No real app bundle exists yet: plan 2, Task 8 measures the example app's server code. The defaults (0 idle runtimes, 2 GiB for a thread, 16 MiB for a call) are an owner decision, 2026-12-10.
11. **An abandoned shared thread** holds each call of the thread until the watchdog acts, and then one core and the heaps of its call runtimes for the life of the process. Each call that had started on it ends. The engine patch that would close the class is on hold; the design does not depend on it.12. **The writer and the disk** (section 8.10). The measurement is from one Linux machine with a fast sync of its RAID controller, a small database and short runs. The storage of a production system is not known: there, a commit or a checkpoint can take longer, and then the 5 s wait for a write runtime can end with `server_busy` though no hook is slow. The ceiling of the WAL uses facts of SQLite (`journal_size_limit`, the interrupt of a read) that Task 11W of the plan proves first.
13. **A leftover JS value at the drop of a runtime** aborts the process. The guard of section 7.4 sees it by the object count only when the job queue is empty. A leftover in a call that was stopped with a job in its queue is not seen; the tests of Task 12B prove that a stopped call leaves no value.
14. **The memory limit does not count the small-block arenas of QuickJS** (section 7.4, "Known limit"). A script that keeps one small object in each 4 KiB arena holds several times the limit in real memory: about 112 MB under a limit of 16 MiB in a probe. The owner accepted this on 2026-12-11. A shared thread with its total of 2 GiB can then hold more resident memory than its total says. The memory setting of the process stays the outer bound. The two ways to close the limit are in section 3 (a counting allocator with an `unsafe` waiver, or a patched `rquickjs-sys`).
15. **A stop that is not clean gives a new database id** (section 8.10). The orderly stop runs for `SIGTERM`, `SIGINT`, the drop of the `Database`, and a panic of the main thread of `serve` (the wait on the writer holds no `Database`, so the unwind drops it in order). It does not run after a panic of the writer thread, a kill or a power loss: the mark `open` stays, and the next start gives the database a new id. Each client then takes new snapshots, and a commit that only the lost WAL held is gone. A panic of the writer thread also stops the server (`writer_died`), so that its supervisor starts it again.
16. **The key bytes of `crypto.subtle` are outside the memory limit of a call** (part 3b, ruling 16 and the review of Task 6). A `CryptoKey` keeps its bytes in Rust, in a table of the runtime, and the memory limit of QuickJS does not count them. The table has at most 1,024 live keys and 4 MiB of key bytes for the life of the runtime. The garbage collector frees a key (a `FinalizationRegistry` with a slot and a generation as the id), and the bytes are zeroed when it frees them. So a call can hold up to 4 MiB of Rust memory that its 16 MiB limit does not show. The raw bytes of an import also pass through the QuickJS heap, which QuickJS never wipes.

## 22. Part 3b: the rulings, and what the build changed

Date: 2026-12-13. Plan: `docs/plans/2026-12-12-js-runtime-3b.md` (Tasks 1 to 10b) and `docs/plans/2026-12-12-js-runtime-3b-part2.md` (Tasks 11 to 20); facts: `docs/plans/2026-12-12-js-runtime-3b-facts.md`. This section answers each question of section 19. Each item below is a ruling of the plan, in the form "Ruling (3b plan, 2026-12-12): what, and why". A line "Built as:" says where the build changed a ruling in a fix round. Where the plan names no change, the build follows the ruling.

### 22.1 The rulings

1. **Ruling (3b plan, 2026-12-12): this section is the 3b design.** The owner asked for the plan before the spec. The plan and this section are the design of 3b; this section is the record.
2. **Ruling (3b plan, changed 2026-12-12, owner decision on B3): the TypeScript data step of a migration is in 3b.** A data step is the file `packages/<package>/migrations/NNNN_<name>.data.ts` beside the SQL file of the same name. It default-exports `{ up(ctx), down?(ctx) }`. `ctx` has `sql` (the tagged template of section 6.5, under the raw layer of the authorizer), `log`, `newId`, `package` and `migration`, and no record API: the record API validates against the current schema, which a migration in the middle of a sequence does not have. The build puts each data step into the server bundle through a generated entry. The runner runs `up` right after the SQL of its migration, inside the one migration transaction, on a write runtime. The checksum of such a migration covers both files. A start that ran a data step writes a new database id, so each client takes new snapshots. The SQL file format does not change. *Built as:* the new database id is written inside the migration transaction, also for `migrate down` (a second transaction left a crash window); `--migration-step-limit-ms` (10 min) sets a deadline on the database clock, and each `sql` statement of the step gets it through the progress handler, so a runaway statement ends the step and rolls the migration back; a timer in a data step throws `unavailable_here`; a `.data.ts` file that has no SQL file of its name, or a wrong default export, is the build error `migration_step_shape`.
3. **Ruling (3b plan): `expand` and aggregates are built for server code.** `db.find` takes `expand`, and `db.aggregate` is new, both with full authority and as a user (`db.as(user)`). A route has no raw SQL, so it needs them. *Built as:* a forward link gives a record, or `null` (a missing link and a hidden target look the same); a back-relation gives a list; a node that a cap cut gives no key; the reserved field name is refused (`ExpandError::ReservedField`). The build indexes the related rows by key one time for each node, so 10,000 roots take 22 ms in a release build (a linear search per row took 385 ms).
4. **Ruling (3b plan): a route path is `/api/app/<path>`.** The name `app` is the package name until sub-project 4. A path has literal segments, `:name` segments and one last `*name` segment. A literal wins over `:name`, which wins over `*name`. Two registrations of one method and one shape refuse the bundle (`route_conflict`). *Built as:* the matcher works on the decoded path, segment by segment: a segment that contains `/`, `\` or NUL after decoding, or that is `.` or `..`, gets 400 before any match, for every route. A pattern cannot contain `.` or `..` as a segment.
5. **Ruling (3b plan): a route function is `async (request, ctx) => Response`** with the WinterTC `Request` and `Response`. Any other result is a 500.
6. **Ruling (3b plan, changed on the pre-flight B1 and S1): in a route, `ctx.user` is the caller, `ctx.db` is `db.as(ctx.user)`, `ctx.admin.db` is the global `db`.** The global `db` of `ferrobase:server` throws `unavailable_here` in a route call, with a message that names `ctx.db` and `ctx.admin.db`. `can`, `authorize`, `kv`, `jobs.enqueue`, `log`, `fetch` and the timers work in a route, private and public. The requests of `ctx.db` use the view `route`; Rust takes the caller from `RouteIdentity`, never from the text of the request, and refuses the view in a call with no caller. `view: 'global'` is refused in a route. `ctx.admin.db` uses the view `admin` (full authority) and has `transaction`. `ctx.db.transaction(run)` is the admin transaction, and `run` gets `tx.as(caller)`.
7. **Ruling (3b plan): a public route has `ctx.user` `null` with no `Authorization` header, and its `ctx.db` throws `unavailable_here`.** A public route that gets a bearer checks it like a private route does, and a bearer that is refused is a 401. There is no fall back from a bad token to "no caller".
8. **Ruling (3b plan, changed on the pre-flight S10): before 1c, the caller comes through the trait `RouteCaller`.** After the merge of 1c (Task 17, ruling 28) the trait is built on the `Authenticator` of 1c. `NoCallers` stays for tests of the trait.
9. **Ruling (3b plan): a route reads its whole body up to 1 MiB (`--route-body-limit-mb`).** A route registered with `{ stream: true }` reads `request.body` as a stream up to 1 GiB (`--route-stream-limit-mb`), with the call limit 10 min (`--route-stream-limit-ms`), in chunks of at most 64 KiB. A larger body in a route without `stream: true` gets 413. *Built as (Task 13 fix rounds):* a route that is not a `stream` route reads its whole body before it takes a place, under a 60 s body deadline (408); the bytes that wait for a place count against a cap over all requests (503 past it). A `stream` route has an idle limit of 30 s between two frames of the body (the call is cut). Stream route calls (`Class::StreamRoute`) may hold at most a quarter of the route places. After an early 413 the server drains the body up to 2 MiB or 5 s, then closes the connection, so a client reads the 413 and not a reset. The first head of a request has a read limit of 30 s on the listeners of `serve` and `dev`.
10. **Ruling (3b plan): bytes cross between a call and Rust attached to a request or an answer (`native.requestBytes`)**, not as base64 in JSON.
11. **Ruling (3b plan): the side requests of one call (`fetch`, timers, body streams) are served at the same time.** The requests of the database primitive of that call stay one at a time, in order, because the writer scope and the write claims of 3a rely on that order. `Promise.all` of two `db` reads stays serial.
12. **Ruling (3b plan, text corrected on the pre-flight N4): routes are a third class of calls on the shared threads, `Class::Route`,** with at most half of the places at one time (`--route-calls`) and a wait for a place of at most 5 s (`--route-wait-ms`). Then the answer is 503 `server_busy`. Routes alone never hold more than half of the places, so `after` runs always get the other half. When routes and `after` runs each hold their half, a job waits for a place as a row of its table.
13. **Ruling (3b plan, extended on the pre-flight S5 and N19): the error answer of a route has the body of 1c's API,** `{"error": {"code", "message", "field"?, "reason"?}}`: `rejected` 400, `invalid_row` 400, `rule_denied` 403, `not_found` 404, `too_large` 413, `server_busy` 503, `hook_timeout` 503, `invalid_token` 401, `token_expired` 401, `invalid_code` 400, `conflict` 409, `insufficient_scope` 403, `rate_limited` 429. A 429 and a 503 also have `retryAfter` and the header `Retry-After`, except a 503 of `hook_timeout` (2026-12-24: a repeat passes the same CPU limit again). Each other throw is 500 `server_error` with a fixed message; the full error goes to the log. `session_ended` is 401 (ruling 28).
14. **Ruling (3b plan): a route answer gets `X-Content-Type-Options: nosniff`, and `Cache-Control: no-store` when the `Response` sets no `Cache-Control`.** The server sends no CORS header and makes no `Content-Type` or `Origin` check on a route, because a route has a bearer only and no cookie. An app that wants another origin to call a route waits for a CORS option. *Built as:* a `Set-Cookie` whose name starts with `__Host-fb_` (the cookies of 1c: the refresh cookie `__Host-fb_refresh` and the sign-in flow cookie), with no regard to case, is dropped, also when the cookie has no name (`=__Host-fb_refresh=x`). A test compares the prefix with the constants of 1c.
15. **Ruling (3b plan, accepted by the owner on 2026-12-12, pre-flight S3): the globals are this subset of the WinterTC minimum common API:** `fetch`, `Request`, `Response`, `Headers`, `ReadableStream` (default readers, async iteration, `tee`, `pipeTo`, `pipeThrough`), `WritableStream` and `TransformStream` (added on 2026-12-25; no `size()` in a queuing strategy), `CompressionStream` (added on 2026-12-25: `deflate-raw`, `deflate`, `gzip`, at most 16 open in a call; no `DecompressionStream`), `Blob` (in memory), `URL`, `URLSearchParams`, `AbortController`, `AbortSignal` (`abort`, `timeout`, `any`), `Event`, `EventTarget`, `DOMException`, `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval`, `queueMicrotask`, `structuredClone`, `atob`, `btoa`, `crypto.subtle`, and the globals of 3a. **Deferred, each one an addition later:** byte streams (BYOB), `DecompressionStream`, `FormData`, `File`, `WebSocket`, `EventSource`, `navigator`, `performance`. *Built as:* `AbortSignal.any` takes an array only; `structuredClone` copies a class instance as a plain object (JS cannot see a private field), and does not clone `Float16Array`; a throwing event listener, or a listener or timer callback that returns a rejected promise, ends the call with that error even inside a `try` around `dispatchEvent` (the server analogue of an uncaught error); a call keeps at most 1,024 timers in flight (`limit_exceeded`); `atob` and `btoa` come from `base64.js`, not from the engine.
16. **Ruling (3b plan): `crypto.subtle` has `digest`** (SHA-1, SHA-256, SHA-384, SHA-512), **HMAC** (`importKey`, `exportKey` `raw` and `jwk`, `generateKey`, `sign`, `verify`), **AES-GCM**, **Ed25519** (`importKey` `raw` public and `pkcs8` private, `sign`, `verify`, `generateKey`), and `getRandomValues` and `randomUUID` (3a). Each other algorithm rejects with a `NotSupportedError`. RSA and ECDSA need large code. *Built as:* a `CryptoKey` holds an id that app code cannot forge or read (risk 16 of section 21 says what that costs in memory).
17. **Ruling (3b plan, made exact on the pre-flight S2): the timers run on the writer's `Clock`** (`Database::clock()`, in milliseconds), so `TestClock` moves them in a test. A timer that still waits at the end of its call is cancelled with no log event. Section 7.3 has the rule for the end of a call.
18. **Ruling (3b plan, extended on the pre-flight N10, S14 and S15): `fetch` egress is checked in Rust.** Only `http` and `https`. Each address of a host name and each IP literal is checked. A range is refused unless the owner opens it with `--fetch-allow-cidr`: loopback, private (RFC 1918), link-local (with 169.254.169.254), shared (100.64/10), unspecified, multicast, broadcast, documentation, benchmark, reserved, IPv6 unique-local, link-local and site-local, the IPv4-mapped and NAT64 forms of each, 6to4 and Teredo. An IPv4 host in a numeric form (`2130706433`, `0x7f.1`) is read by the `url` crate as its address and checked. A DNS answer with a public and a private address keeps only the public one. The connection goes to the checked address, with no second lookup. The client reads no proxy from the environment. Redirects are followed by Ferrobase, at most 20, each hop checked again; a hop to another origin drops `Authorization`, `Cookie` and `Proxy-Authorization`. At most 8 fetches in flight for one call and 256 in the process. No cookie store; the default `User-Agent` is `ferrobase`; the time limit is the end of the call. *Built as:* `--fetch-allow-cidr` refuses `0.0.0.0/0` and `::/0`, and the start logs a warning for a range that covers loopback, link-local or metadata addresses; a URL with a user name or a password is refused (`credentials_refused`); a call and the process keep a fetch permit until the response body is read to its end, cancelled or dropped, and a fetch past the per-call cap rejects at once with `limit_exceeded`; a call has at most 16 outgoing body streams. **Known limit:** the code `egress_refused` (the host has no address that server code may reach) differs from `network` (the host did not answer), so server code can find out whether an inside DNS name resolves to a private address. The 3b ledger accepted this small probe.
19. **Ruling (3b plan): the HTTP client is `reqwest` =0.13.5** with the features of 1c and `stream`: one client in the workspace after the merge of 1c.
20. **Ruling (3b plan, changed on the pre-flight S6): KV is the table `_kv (package, key, value, expires_at, updated_at)`.** A value is JSON of at most 64 KiB; a key is 1 to 512 bytes of UTF-8. The functions are `kv.get`, `kv.set(key, value, { ttl, ifAbsent })`, `kv.delete` and `kv.list({ prefix, after, limit })` (at most 1,000). Inside a transaction a KV call joins it (`TxRequest::Kv`); outside it is its own small transaction with no sequence number and no `Commit`. A guard gets `unavailable_here`. An expired row is not read, and the trim of the writer deletes it. This answers the question of section 19: a KV write joins a transaction, so a value that changes with a record commits with it. Section 6.4 lists `kv` among the calls that work while a transaction is open. *Built as:* `kv.list` stops adding rows when its answer reaches 4 MiB of keys and values (at least one row) and returns `{ rows, more }` with the last key as the cursor `after`, so the app pages.
21. **Ruling (3b plan): KV and the codes belong to one package.** Each row has the column `package` (`app` until sub-project 4), and server code reaches only the rows of its own package. No client and no raw SQL reads them.
22. **Ruling (3b plan, changed on the pre-flight N5): cron is `cron.schedule(name, spec, job, { payload })` at load.** `spec` has five fields (minute, hour, day of the month, month, day of the week) with `*`, lists, ranges and steps, in UTC only. The table `_cron (package, name, spec, job, payload, next_at, updated_at)` holds the next run. A schedule enqueues its job with the key `cron:<name>:<next_at>`. After a stop, a run that was missed is enqueued one time, and the next run is planned from the current time. A schedule that the bundle no longer has is deleted at the start and at a swap. A run is a job of 3a, so it is at-least-once. The option `timeZone` is an addition later. *Built as:* the search for the next run covers 400 years (so 29 February of 2096 to 2103 works); a schedule that never matches loads with a warning and is planned again at each start.
23. **Ruling (3b plan): the helpers of public routes are `tokens.sign({ purpose, subject, data, ttl })` and `tokens.verify(text, { purpose })`** (HMAC-SHA-256, stateless, `ttl` at most 30 days), and **`codes.issue({ purpose, subject, ttl, digits })` and `codes.redeem({ id, code, purpose })`** (a stored keyed hash, one use, at most 5 wrong tries, `ttl` at most 1 h, 6 to 10 digits, the table `_route_codes`). A token cannot be revoked before its end: a use that must be revocable is a code. *Built as:* an input that is not a text gets `invalid_token` or `invalid_code`, not a `TypeError`; `tokens.sign` refuses a token over 4,096 bytes (what `verify` accepts); each compare of a MAC goes through one function, `mac_eq` (ruling 37). *Extended (package-sessions plan, 2026-12-23; 1c spec, section 22b):* `codes.issue({ purpose, subject, ttl, digits?, proof: 'email', mail: { subject, text } })` makes an email-proof code. `subject` must be an email (`invalid_email`), and the server stores its normal form. `ttl` is at most 15 minutes. The mail is plain text only (an `html` is refused). `mail.text` holds `{code}` one time, as a word of its own (a space, a tab, a line feed, a carriage return, or the start or end of the text on each side), so no URL holds the code; `mail.subject` is one line of 1 to 512 bytes; else `TypeError` (Rust checks again: `invalid_request`). Rust makes the code, stores it with `proof = 'email'` (the column `proof` of `_route_codes`), and mails it through the app mail. The answer is `{ id }` only: server code never sees the code, and no log line or event holds it. It works only in a route call (`unavailable_here` in RPC, a job, a hook, a transaction, or with no server). It counts in class K (5 for one email in the window, 30 for one client address in 15 minutes); over a limit it is `rate_limited` and no mail goes. A `codes.redeem` of such a code in a route call puts `(package, email)` in the proof slot of that attempt: another request, an `after()` task, a job, a hook and a retry attempt each have an empty slot. In a route call each `codes.redeem` checks class T by the client address first, and a wrong code of an email-proof code counts there. The proof is for **`ctx.auth.users.ensure({ email, role, name? })`** (a user for the proved email, with the role `role`; `{ user: { id, role, name, email }, created }`) and **`ctx.auth.sessions.start(userId, { reason, ttlMs?, demo? })`** (a session of the kind `package`; with `demo: true` no proof, for a user with the demo marker of the package; the session answer for the body of the route; Rust sets the refresh cookie of a browser start). Any package may call them, with no capability. Both work only in a route call outside a transaction, a hook, a guard and `after()`, and are refused in RPC, jobs, cron, listeners and seeds (`unavailable_here`). `start` also needs a `POST`, `PUT`, `PATCH` or `DELETE` request and comes one time for each call (`conflict`). **`ctx.session`** of a route call and of a function of `rpc.define` is `{ kind, package, reason }` (frozen; `package` and `reason` null for a kind that is not `package`), or `null` in a public route with no caller. `ctx.user.session` of a hook caller has `package` and `reason` too.
24. **Ruling (3b plan): the crypto and HTTP crates are at the versions of 1c:** `hmac` 0.13, `sha1` 0.11, `sha2` 0.11, `ed25519-dalek` 3.0.0, `reqwest` =0.13.5.
25. **Ruling (3b plan, changed on the pre-flight S18 and N1): the test harness starts the server as a child process of the test,** one for each test file: `ferrobase test-server --app <dir> [--prebuilt <dir>]`, with no data-directory option. The command prints one JSON line with its URL. `@ferrobase/client/testing` starts it and gives `server.jobs.idle()`, `server.hooks.settled()`, `server.clock.advance(ms)`, `server.fetch(path, init)`, `server.signIn({ role })` and `server.stop()`. The server is a Rust binary, and no Node add-on is allowed, so "in-process" is not possible. *Built as:* the temporary data directory has mode 0700 and its files 0600; the client sends `SIGTERM` at exit, and the server removes its directory.
26. **Ruling (3b plan, extended on the pre-flight S17): the control routes of the harness** (`/_test/settled`, `/_test/jobs-idle`, `/_test/clock`, and later `/_test/user`) exist only in `test-server`. They answer only a peer on a loopback address, with a `Host` of `127.0.0.1:<port>` or `localhost:<port>` and `Content-Type: application/json`. Otherwise the answer is 403. `serve` and `dev` have no control route.
27. **Ruling (3b plan): `test-server` runs with a shifted clock** (the system time plus an offset that `/_test/clock` raises) as the writer's `Clock`. The hook limits and the call limits stay on the real `HookTimer`. *Built as:* in `test-server`, `Date.now()` and `new Date()` in server code read the same clock, so app time follows the test clock. `serve` and `dev` are not changed.
28. **Ruling (3b plan, after 1c; extended on the pre-flight B2): the caller of a route is `Authenticator::authenticate(bearer)` of 1c.** `ctx.user` is `Identity::user` with the session values of the caller. An API token needs the scope `read` for `GET` and `HEAD` and the scope `write` for each other method (403 `insufficient_scope`). `RouteIdentity` carries the scopes, and Rust refuses each write and each `begin` of a caller with no `write` scope. `ctx.admin.db` stays full authority. Each route request counts by client address in the throttle. *Built as (final review, I2):* a class of its own, R (3,000 requests in 5 minutes), so that route traffic never spends the budget of class G (600 in 5 minutes) that sign-in and refresh of 1c use. *Built as:* a request with a bearer over plain HTTP from a peer that is not loopback and not in `--lan` is refused before JS (403 `insecure_transport`), as sign-in is (`PlainHttpPeers`); `can` and `authorize` given `ctx.user` use the identity of the caller (session kind, MFA, impersonation actor), the same identity that `ctx.db` uses; before each write, each `begin` and each commit of a route call, Rust checks the caller again as a socket does for each frame (session alive, actor still a superuser, user not disabled, current role) and refuses with `session_ended`. So a route call that outlives its 600 s access token refuses later writes.
29. **Ruling (3b plan): files wait for part 1e.** A route gets its upload as a stream and can send a download as a stream. `files.put`, signed file URLs and thumbnails are part 1e.
30. **Ruling (3b plan): the span of a route call is `ferrobase.route`** with `method`, `route`, `status` and the fields of section 12.2. The log never holds a header value or a body byte.
31. **Ruling (3b plan): a route request takes the routes of the current generation when it arrives, and runs to its end on that generation.** *Built as:* `RouteMatch` carries its generation and a hold on it, and a place runs the call on that generation only. When it cannot, the request gets 503 `server_busy`; it never runs on another table (a swap between the match and the place once ran a private route as a public one).
32. **Ruling (3b plan): `HEAD` is served by the `get` function of the path, with no body sent.** `OPTIONS` and a method that the path has no function for answer 405 JSON (`method_not_allowed`) with an `Allow` header. A path that matches no route is 404 JSON (`not_found`). There is no SPA fallback below `/api/`. A `HEAD` of a streamed answer sends no length. `ferrobase dev` answers 503 `server_busy` on a path below `/api/app` while no backend runs.
33. **Ruling (3b plan): the new settings are flags of `serve`, `dev` and `test-server`:** `--route-calls`, `--route-wait-ms`, `--route-body-limit-mb`, `--route-stream-limit-mb`, `--route-stream-limit-ms`, `--fetch-allow-cidr` (repeatable), `--fetch-calls`, `--fetch-connections`. Task 10b adds `--migration-step-limit-ms`. Section 13 has the table, with 34 flags in all. The largest values: `--route-wait-ms` 1 min, `--route-body-limit-mb` 256, `--fetch-calls` 1,000, `--fetch-connections` 100,000.
34. **Ruling (3b plan, new on the pre-flight S4): in the writer scope of a call (inside `db.transaction`), each side request except `cancel` is refused with `unavailable_here`:** `timer`, `fetch`, `body.read`, `body.write` and `respond`. Each one waits on the network or on a peer while the call holds the single writer. Section 6.4 says this.
35. **Ruling (3b plan, new on the pre-flight N14): `tokens` and `codes` in a pool that has no attached key throw `unavailable_here`** ("no key is attached"). A unit test with no key, and the check of `ferrobase build`, load the bundle and run no call.
36. **Ruling (3b plan, new on the pre-flight S9): there is one `ShiftedClock`, in `ferrobase-data`.** The `ShiftedClock` of `ferrobase_auth::test_support` is a re-export of it. Two test servers stay, each for its own reader: the binary `ferrobase-test` of 1c (feature `test-support`, never shipped) for the client tests of auth, and `ferrobase test-server` (release) for app developers.
37. **Ruling (3b plan, new on the pre-flight S20): each compare of a MAC goes through one function, `mac_eq`** (`subtle::ConstantTimeEq`, in `ferrobase-data`). No test can see a timing difference, so no test claims to. The security review of Task 14 checked with `rg` that no other compare of a MAC exists.
38. **Ruling (owner, 2026-12-12, fact F48): the workspace has exactly one `unsafe`:** the function `js_bytes_to_vec` in `crates/ferrobase-js/src/bytes.rs`, with `#[allow(unsafe_code)]`. The lint `unsafe_code` is `deny` in `ferrobase-js` and `forbid` in the rest of the workspace. rquickjs 0.15 has no safe path to read the bytes of an `ArrayBuffer` or of a view. Any other `unsafe` needs a new approval of the owner. `tools/check-lint-table.sh` (a CI step) checks that the copy of `[workspace.lints]` in `crates/ferrobase-js/Cargo.toml` differs from the workspace table in this one lint only.
39. **Ruling (owner, 2026-12-22, lane js-utc): server JS local time is UTC on every host** (section 6.7). Cause: in a zone with an offset, QuickJS (rquickjs-sys 0.15.0) gives wrong instants. `set_date_fields` in `quickjs.c` does `tv += getTimezoneOffset(ti) * 60000`, where `ti` is the local time taken as UTC, so it reads the offset at a time that is wrong by the offset itself. The `Date` constructor with fields, the parse of text with no zone and the local setters all use it; the local getters and `getTimezoneOffset()` of a known instant are right. Under Auckland, `new Date(2027, 8, 26, 0, 0)`, `setHours(0)` and `new Date('2027-09-26T00:00:00')` gave `2027-09-25T11:00:00.000Z`. *Built as:* `ferrobase::utc_zone::exec_on_utc`, called in both mains directly after the convert-worker check, before any thread starts and before any descriptor is opened. When `TZ` is not exactly `UTC`, it execs the running binary (`/proc/self/exe` on Linux, `current_exe()` elsewhere) with the same arguments (`arg0` kept), the inherited environment plus `TZ=UTC` and the inherited descriptors; the pid stays, so a `LISTEN_PID` check still names the process. An exec error (for example when `/proc` is not mounted) ends the process with code 1, with a message that says to set `TZ=UTC` in the environment to skip the step. On Linux the exec of `/proc/self/exe` names the process `exe`, so the new image sets its name again to the file name of its binary (`prctl(PR_SET_NAME)` through `nix`, cut to 15 bytes; a failure is ignored), and `ps`, `pgrep ferrobase` and the journal keep the name `ferrobase`. On a system other than unix there is no exec in place, so the binary does not start unless `TZ=UTC` is set. The convert worker runs no JS and keeps its empty environment, so it is not started again. No `unsafe` (`setenv`, `tzset`). Rejected: a JS override of `Date` (it cannot make `Date.parse` of local forms or `toString` exact). In-process tests run QuickJS with no exec, so `.cargo/config.toml` sets `TZ=UTC` for cargo. Cost: one exec at each start where `TZ` is not `UTC`.
40. **Ruling (owner, 2026-12-23): a hook context carries `user`, the calling user, and `authority`, `'user' | 'full'`, which says how the write ran** (sections 6.9 and 9.1 to 9.4). Cause: the declarations said that `user` is null for a full-authority write, but a write of `ctx.admin.db` in a route or a function of `rpc.define` gave its hooks the caller as `user`, so a hook could not tell a write of the caller's rules from one of full authority. `user` is null only in a job, a cron run, the CLI, a seed, a migration and a public route with no caller, and for the writes of an `after` run. A guard has the authority `user` always. A `before` hook has the authority of its op. A `beforeCommit` and an `after` hook have the authority of the transaction (of its depth-0 write), not of each record: that of the write or the explicit transaction at depth 0 that began the transaction (`Commit::authority`), one value for each transaction. A record that a hook wrote with full authority in a client transaction still shows `user`. An op of `tx.as(user)` or `db.as(user)` is `user`, and `user` stays the caller of its origin. So an op of `db.as(u)` in a job or an `after` hook has the authority `user` and `user` null: a hook must not assume that `user` is set when `authority` is `user`. The seat context does not change. The JS runtime refuses a call whose authority it does not know (fail closed). The Rust packages have no hook with a user context, so the rule has no Rust side.
41. **Ruling (owner, 2026-12-23): a hook context carries `origin`, `'client' | 'server' | 'hook'`, which says where the write came from** (sections 6.9 and 9.1 to 9.4). Cause: a package that computes a field (an invoice total) wants its hooks to know whether a client, server code or another hook made the write. `client` is a client batch at depth 0 (the sync write path, and `records/write` of the HTTP data API with its dry run, which a remote CLI `record write` uses). `server` is a write of server code at depth 0 (a route's `ctx.db` and `ctx.admin.db`, an RPC, a job, a cron run, a seed, a migration, the local CLI, a registry, a listener, a channel) and each write of an `after` run, which is a new transaction. `hook` is a write that a guard, a `before` or a `beforeCommit` hook makes inside the transaction (a nested write), whatever the outer write was. A guard and a `before` hook have the origin of the write of their op. A `beforeCommit` and an `after` hook have one value for each transaction, that of its depth-0 write (`Commit::origin`), so never `hook`. The origin of a write carries the value (`Origin::source`, the enum `WriteSource`); each place that makes an origin sets it, and it is not read from the depth, since an `after` run has a depth greater than 0 and is `server`. `client` is set only by the write path of a client batch (`Origin::client`). It changes no rule check and no audit row: a field that clients must not write stays protected by `fieldRules`, which do not check a hook's change to `record`, a write of full authority, or the writes of a hook's `db`. The JS runtime refuses a call whose origin it does not know (fail closed). The seat context does not change.

### 22.2 Rules that the build added for all code of the part

- **A request from JS to Rust holds no value that app code can change.** Each request (`sideRequest`, `subtle`, `fetch`, KV, routes, and the database primitive) is built from objects with a null prototype and primitive values, and serialized with a `JSON.stringify` that the module captured before app code ran. Key ids go as number arguments outside the JSON. A deep copy with a depth cap of 64 protects the requests of the database primitive (a deeper value, or a cycle, is `invalid_row`). Without this rule an app could change `Object.prototype.toJSON`, or `Array.prototype.toJSON`, and read or rewrite the request of the module.
- **Options that server code gives are read as own data properties** (`ownOption`), so `Object.prototype.payload` and `Object.prototype.orderBy` have no effect.
- **A body that ends in an error is cut for each consumer.** A body writer that fails, a caught rejection, or a call that ends in error after its answer began, makes a cut answer or upload (the connection is aborted), never a clean end that looks complete.
- **Bytes that Rust gives to JS count against the memory limit of the call** (`ArrayBuffer::new_copy`).

### 22.3 What the part proves, and what it does not

Proved by tests: each ruling above has Rust or client tests, written first for each fix of a review (the test failed before the fix). `fetch` is proved against local servers. The harness is proved against the example app, in `serve` and in `test-server`.

Not proved: a real public network for `fetch` (CI uses local servers); TLS of `fetch` against a public certificate chain; a load test of routes; time zones of cron (ruling 22); files (ruling 29).

### 22.4 Limits that the docs state

- **`ferrobase migrate down` needs a full build** of the app, (the data step of a `down` is in the server bundle), and it uses the default of `--migration-step-limit-ms`.
- **`ferrobase dev` does not watch a new `.data.ts` file.** A change of an existing data step is seen; a new file needs a restart of `dev`.
- **`server.d.ts` does not declare `Request` and `Response`.** The TypeScript library of the app must have them (`"lib": ["DOM"]`), or the app declares them. The classes that are deferred (ruling 15) compile with the DOM library and throw at run time.
- **Each route request, public or private, counts in the throttle class R** (3,000 requests in 5 minutes for one client address). Class G of 1c (600 in 5 minutes) stays for sign-in and refresh only.
- **A public route refuses each `Authorization` header that is not a `Bearer`** (401, before the JS runs): a sender with HTTP Basic cannot call it.
- **A `codes.issue` with no `proof` has no cap for one `subject`.** An app that issues codes on request limits that itself, for example with a counter in `kv`. An email-proof code (`proof: 'email'`, ruling 23) has the caps of class K: 5 for one email in `auth.throttle.windowMinutes`, and 30 for one client address in 15 minutes.
- **A master key rotation makes each token and each code invalid** (`invalid_token`, `invalid_code`).

## 23. The client address and the limit helper (TinyCld G19, 2026-12-23)

Date: 2026-12-23. Design: `docs/plans/2026-12-23-client-addr-frames-design.md`, section "PR 1 — G19" (R1 to R11). Plan: `docs/plans/2026-12-23-client-addr-frames-1.md` (Tasks 1 to 7, rulings 1 to 13). Each item is in the form "what — why — cost if wrong". A line "Built as:" says where the build adds a detail.

### 23.1 The rulings of the design, as built

1. **R1. `ctx.client` of a route and of an RPC function is `{ address, network } | null`, frozen.** `address` is the canonical text of the address (an IPv4 address in IPv6 form is the IPv4 address). `network` is `limit_key(address)`: `a.b.c.d/32` for IPv4, the `/64` for IPv6. — TinyCld needs a key for an abuse limit that a client cannot change. — Cost if wrong: a package keys on the wrong unit. *Built as:* `route.js` `clientOf` makes `ObjectFreeze({ __proto__: null, address, network })`.
2. **R2. One rule, one computation.** `RouteCaller::client_address(peer, forwarded_for)` computes the address one time for each request, in `admit_request`, with `client_address` and the trusted proxies of the auth guard. The same value goes to the class-R limit (`RouteCaller::admit(client)`) and to `ctx.client`. — Two computations can disagree, and a limit then counts another address than the one the code sees. — Cost if wrong: one more trait method. *Built as:* `request_client` in `routes_http.rs` is the one place that reads `X-Forwarded-For` for `admit`; the files, thumbnails, help values and push routes call it too.
3. **R3. No socket peer gives `null`.** A request or a socket with no peer address gives `null`: mostly a direct pool call in a Rust test. A route and an RPC function start only from HTTP or the sync socket. The `ctx` of a job, a hook or a cron task has no `client` key. Every HTTP request has a peer. In shard mode the peer is `127.0.0.1:0`, the shard trusts `127.0.0.1/32`, and the supervisor writes one `X-Forwarded-For`: a shard route gets the real client. Without a trusted proxy, a server behind a proxy sees the proxy's address. — An invented address is worse than none. — Cost if wrong: code must check for `null`.
4. **R4 (plan ruling 11). A JS route never sees the address headers.** `x-forwarded-for`, `forwarded`, `x-real-ip`, `true-client-ip` and `cf-connecting-ip` are removed from the headers of a JS route, as `authorization` and `cookie` are: in `forwarded()` and again in `route_holding`. `X-Forwarded-Host` and `X-Forwarded-Proto` stay (no address). — An untrusted peer can write each of them; TinyCld's rule is that a package never reads `X-Forwarded-For` itself. — Cost if wrong: a package that wants the raw chain cannot get it (none is known).
5. **R5. RPC.** The ferrobase crate computes the address of a sync socket at the upgrade, with `RouteCaller::client_address`, and gives it to `upgrade_on(hub, client, request)`; each `CallRequest` carries `client: Option<IpAddr>`. The data API call (`data_http/call.rs`) uses the value that `admit_request` gave. `RpcRequest` carries it to the JS input, and `RustCall` to a Rust function. — One rule for every entry. — Cost if wrong: one field through three structs. *Built as:* `ferrobase_sync::server::router` (the crate's own endpoint, for tests) passes `None`.
6. **R6. `kv.limit({ key, max, windowMs })` gives `Promise<{ allowed, remaining, retryAfterMs }>`; `ctx.limit` of a route and of an RPC function is the same function object.** A fixed window: the first counted hit starts a window of `windowMs`; a hit counts while the count is below `max`; a refused hit does not count. Allowed: `remaining = max - count`, `retryAfterMs = 0`. Refused: `remaining = 0`, `retryAfterMs = window end - now`, at least 1. — A generic helper; the caller makes the key (`` `forms:${ctx.client.network}` ``). — Cost if wrong: a burst at the edge of two windows can pass `2 × max`.
7. **R7. Atomic, one statement.** `KvOp::Limit { package, key, max, window_ms }` is one upsert with `RETURNING` under the single writer: its own `BEGIN IMMEDIATE` transaction outside a transaction, the open transaction of the writer inside one. In a transaction a hit is part of it, and a rollback takes the hit back. — No read-then-write race. — Cost if wrong: in a transaction, a failed write takes its hit back (the docs say: call an abuse limit outside `db.transaction`).
8. **R8. Own table.** `_kv_limits (package, key, count, window_end, PRIMARY KEY (package, key)) STRICT, WITHOUT ROWID`, with an index on `window_end`. It is created where `_kv` is, and trimmed where `_kv` is: the trim deletes each row whose window ended. — A counter must not show in `kv.list` or be overwritten by `kv.set`. — Cost if wrong: one more internal table.
9. **R9. Bounds.** `key`: 1 to 512 bytes of UTF-8. `max`: a whole number from 1 to 1,000,000. `windowMs`: a whole number from 1 ms to 30 days. A wrong value is a `TypeError` in JS before any request; Rust checks again and refuses with `invalid_row`. — Bounded rows and windows. — Cost if wrong: a caller with a larger need makes two keys.
10. **R10. Concurrency.** N parallel hits on one key with max M give exactly M `allowed`: from Rust (threads on the data core) and from JS (parallel calls on the pool, and parallel route requests through the real binary).
11. **R11. Testing.** `ferrobase test-server --trusted-proxy <CIDR>` repeats, as the key `http.trustedProxy` of `serve`. `startServer({ trustProxy: true })` passes `--trusted-proxy 127.0.0.1/32`. `TestServer.fetchFrom(address, path, init)` and `SignedIn.fetchFrom(...)` send `X-Forwarded-For: <address>`. Without `trustProxy` they throw an `Error` and send nothing; an `address` that is not an IP address is a `TypeError` (no header injection). An IPv6 zone has no meaning: the server drops it.

### 23.2 The rulings of the plan

1. **The hub gets the address from its caller.** `ferrobase-sync` cannot call `client_address`, because `ferrobase-auth` depends on `ferrobase-sync`. — The crate graph. — Cost if wrong: none; the hub stores no proxy list.
2. **`ferrobase_js::ClientAddress { address: IpAddr, network: IpNet }`** is built only by the ferrobase crate (`routes_http::client_of`). — `ferrobase-js` does not depend on `ferrobase-auth`. — Cost if wrong: none.
3. **`admit_request` gives back the client** (`Result<IpAddr, Box<Response>>`), and `request_client` is the one reader of the header. — One computation. — Cost if wrong: none.
4. **A refused hit reads `window_end` with one `SELECT`** in the same writer transaction, because an upsert whose `DO UPDATE … WHERE` is false gives no row. — The write stays one statement. — Cost if wrong: one more read on a refusal.
5. **`kv.limit` throws `TypeError` for a bad key too**, unlike `kv.set` (`invalid_row`). — R9. — Cost if wrong: two error kinds in one module.
6. **`ctx.limit` is the same function object as `kv.limit`** (`P.kv = kvOf(P)` in `bind`). — One function, one set of checks. — Cost if wrong: none.
7. **`_kv_limits` goes with the package.** An uninstall deletes the counters of the package (`BY_PACKAGE`). A counter is not data for the seed snapshot: a database with only counters counts as empty. — Counters are state of the package, not data. — Cost if wrong: none.
8. **`app_router` takes `SyncSocket { hub, caller }`.** — An eighth parameter trips `too_many_arguments`. — Cost if wrong: none.
9. **R10 from JS is proved twice:** parallel calls on the pool and parallel route requests through the real binary.
10. **The header-lines test** (`the_bearer_is_parsed_in_one_place`) stays: the new filter is a separate `.filter(…)` line that does not name `authorization`. — The test pins the one parser of the bearer. — Cost if wrong: none.
11. **R4 covers every address header** (see 23.1, item 4).
12. **Rust package routes get the same address.** Before `RustRoutes::answer` and `TopLevel::serve` (top-level and shared paths), the server inserts `ClientAddress` from the value that `admit_request` gave into the request extensions. A Rust package reads `request.extensions().get::<ClientAddress>()` and must never read `X-Forwarded-For` or another address header itself. Its raw headers are not filtered, because a Rust package is compiled-in code. — One rule for all packages. — Cost if wrong: a Rust package that reads the header itself trusts a spoofed value; the docs forbid it. *Built as:* `outer_route::without_outer_route` keeps the `ClientAddress` extension.
13. **`kv.limit` in a transaction.** `_kv_limits` has no quota: a row lives at most one window (30 days at most) and the trim deletes it; class R bounds the hits of one address. The docs say to call an abuse limit outside `db.transaction`, because a rollback takes the hit back. — Cost if wrong: the table can grow under a spray of IPv6 `/64` keys, for at most 30 days.

### 23.3 What the tests prove

- **One address for the limit and for `ctx.client`.** `routes_auth::a_spoofed_forwarded_for_from_an_untrusted_peer_changes_neither_ctx_client_nor_the_limit_key`: with no trusted proxy, one request from the loopback peer with `X-Forwarded-For: 203.0.113.9` gives `ctx.client` `127.0.0.1` with `127.0.0.1/32`, and counts in class R for `127.0.0.1` and not for `203.0.113.9`. Also `ctx_client_of_a_route_is_the_peer_and_a_spoofed_header_has_no_effect`, `a_forwarded_for_header_of_an_untrusted_peer_does_not_change_the_counted_address`, `a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client` and `the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client`.
- **The form of the address.** `ctx_client_behind_a_trusted_proxy_is_the_forwarded_client` (an IPv6 client gives its `/64`; a peer `::ffff:192.0.2.7` gives `192.0.2.7/32`), `ctx_client_has_the_address_and_the_network_and_is_frozen`, `ctx_client_is_null_for_a_request_with_no_client`.
- **No address header reaches a JS route.** `the_forwarded_headers_never_reach_a_route`, `forwarded_drops_the_bearer_the_cookie_and_the_forwarded_chain`, `the_pool_drops_the_forwarded_chain_too`.
- **Rust packages.** `a_rust_package_route_reads_the_client_address_behind_a_trusted_proxy`, `a_rust_call_gives_the_client_it_was_given`.
- **RPC.** `the_client_of_a_call_is_the_peer_unless_a_trusted_proxy_forwards_it` (socket and data API), `an_rpc_call_gives_ctx_client_or_null`, `a_socket_call_with_no_peer_gives_ctx_client_null`, `ctx_has_the_route_fields_and_the_call_id`.
- **The counter.** `a_limit_allows_max_hits_in_a_window_and_refuses_the_next_without_counting_it`, `a_limit_window_starts_again_at_its_end`, `a_lower_max_on_a_full_window_refuses_and_does_not_count`, `a_limit_hit_in_a_transaction_counts_only_when_it_commits`, `a_limit_is_not_a_kv_row`, `a_limit_survives_a_reopen`, `the_trim_deletes_ended_windows_and_keeps_live_ones`, `limits_of_two_packages_and_two_keys_are_apart`, `limit_values_out_of_range_are_invalid_row_and_the_bounds_pass`, `raw_sql_cannot_read_or_write_kv_limits`, `uninstall_removes_only_the_core_rows_of_the_package`.
- **Concurrency.** `parallel_hits_on_one_key_allow_exactly_max` (Rust threads), `parallel_kv_limit_calls_allow_exactly_max` (the pool), and the client test `parallel requests from one address pass exactly max` (the real binary).
- **Server code.** `kv_limit_counts_in_a_job_and_refuses_after_max`, `kv_limit_in_db_transaction_rolls_back_with_it`, `kv_limit_input_out_of_range_is_a_type_error_before_any_request`, `kv_limit_in_a_guard_is_unavailable_here`, `kv_limit_at_load_is_unavailable_here`, `kv_limit_of_a_gone_caller_is_refused_and_does_not_count`, `ctx_limit_is_kv_limit_in_a_route`, `ctx_limit_is_kv_limit_in_an_rpc_function`.
- **The harness.** `test_server_takes_the_trusted_proxy_flag_as_the_key`, and the client tests `a limited route gives 200 five times then 429, and another address still passes`, `fetchFrom without trustProxy throws and sends nothing` and `fetchFrom rejects a text that is no IP address`.

Not proved: a real reverse proxy in front of `serve` (the tests use the loopback address as the trusted proxy); a shard route with a real supervisor (the shard tests check the fixed peer and the trusted range).
