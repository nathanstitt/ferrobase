# JS runtime and primitives (sub-project 3), and its part 3a: design

Date: 2026-12-06
Status: draft for review
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 6. Builds on the data core (parts 1a and 1b, `crates/ferrobase-data`), on the sync server (parts 2a and 2b, `crates/ferrobase-sync`), on the production web build (part 5a, `crates/ferrobase-build`) and on the thin slice's hook runtime (`crates/ferrobase-js`).

This spec has two jobs. Section 2 gives the shape of the three parts of sub-project 3. The other sections are the full design of part 3a.

## 1. Goal

Package server code is TypeScript that runs in QuickJS sandboxes inside the server. Part 3a gives that code a place to live, a runtime pool to run in, limits, a database primitive, record hooks, jobs and a log.

After part 3a, an app can do these things in `<app>/server/`:

- change or reject a write inside its transaction (fill a secret, compute a field, refuse to remove the last owner, allocate a number);
- reject a request by the identity of the caller, before the transaction starts;
- do work one time at the end of a transaction (restate a journal entry after many line changes);
- do slow work after the commit, or in a job that survives a restart;
- read and write records with full authority, or with the rules of a given user, through one API.

The size of the need comes from a survey of the app that will move to Ferrobase (8 packages, about 200,000 lines of Go server code): in-transaction hooks that change or reject a write are in 6 of 8 packages (one has 73); record reads and writes are in 8 of 8; after hooks that start a job are in 7 of 8; raw SQL with aggregates, window functions or a recursive CTE is in 5 of 8; explicit transactions are in 5 of 8; commit-time hooks are in 2 of 8; guards by caller identity are in 5 of 8.

## 2. The parts of sub-project 3

Each part has its own spec, plan and build.

| Part | Contents | Depends on |
|---|---|---|
| 3a | Runtime pool, the server bundle, limits, the database primitive, record hooks (`guard`, `before`, `beforeCommit`, `after`), jobs, `log` (this document) | 1b, 5a |
| 3b | HTTP routes (also public routes with a token or a one-time code, upload and download), `fetch` and the other WinterTC globals, KV, cron, the test harness | 3a; 1c for the caller of a route; 1e for files |
| 3c | Registries and listeners | 3a, 3b |

These stay where they are: RPC, channels and Yjs in part 2d; files, email and push in part 1e; MIME, images and the omnidoc port in sub-project 6.

### 2.1 The shape of 3a

One directory of server code is bundled by `ferrobase build`. `serve` loads the bundle into a pool of QuickJS runtimes. The entry file registers hooks and jobs at load time. The data core calls the hooks from its write path. Server code calls the database through `db`. Sections 5 to 16 have the details.

### 2.2 The shape of 3b

- **Routes.** A route is registered at load time (`routes.get(path, fn)` and the other methods), under `/api/<package>/`. A signed-in caller is required by default. A public route says so in its registration (`{ public: true }`). In a route, `ctx.db` is `db.as(caller)`, and full authority has the longer name `ctx.admin.db`, so that the easy path is the safe path. A helper for one-time codes and signed tokens comes with public routes. Upload and download are streams in a route.
- **Globals.** `fetch`, `Request`, `Response`, `Headers`, `AbortController`, `URL`, `URLSearchParams`, timers, `crypto.subtle` and `structuredClone`. In 3a, `fetch` and the timers exist and always throw (section 6.7).
- **KV**, and **cron** (a schedule that enqueues a job of 3a).
- **The test harness.** vitest. The harness starts a server in-process with a temporary database and the app's server bundle. The test acts as a client. Helpers wait on events (`await jobs.idle()`, `await hooks.settled()`), never on time. Hook code runs in QuickJS as in production. Part 3a builds the two events in Rust (section 7.7 and 11.6); part 3b gives them to vitest.

### 2.3 The shape of 3c

- **Registries.** The core declares named extension points (search sources, quota, offboard, audit, OAuth scopes). Server code registers an implementation at load time, with the same rule as hooks: no registration after the load.
- **Listeners.** A package asks for a TCP/TLS port. Rust accepts, does TLS and splits frames. JS handles each command as one call on the pool.

## 3. Not in part 3a

- Routes, `fetch`, timers, KV, cron, the vitest harness (3b). Registries and listeners (3c).
- The package system. There is one server directory (section 5.1). Sub-project 4 loads many directories with the same loader.
- Rebuild on a file change (part 5d). Part 3a swaps the pool only when it is told (section 7.6).
- Delivery of log events to Sentry and to SQLite (part 1e).
- The TypeScript data step of a migration. The overall design gives it to sub-project 3; it needs only the database primitive, and it moves to part 3b.
- `expand` and aggregates in `db.find`. Full authority has raw SQL for them. Part 3b adds them for `db.as(user)`, because a route cannot use raw SQL.
- Auth. The caller of a write is the user of the connection, as today (`dev_users`); part 1c changes where it comes from, not what a hook sees.
- A graceful stop. A stop ends the process; section 11.5 says what jobs do then.
- A debugger. The overall design has none in v1.
- A change of the names of the spans that exist today (section 12.5).

## 4. The decisions of the owner

These decisions are binding. Each one names the section that designs its details.

| # | Decision | Section |
|---|---|---|
| 1 | Until the package system exists, server code is one directory of the app, `<app>/server/`, with one entry file, treated as one package | 5.1 |
| 2 | The server bundle accepts npm modules that are pure JavaScript, through the Rolldown pipeline of part 5a. A module that needs a Node built-in, an install script or a native addon is a build error that names the module. No Node polyfills | 5.3 |
| 3 | Server code is TypeScript. The build removes types and does no type check. Types for hooks and primitives come from the schema file, as the client types do | 5.2, 6.9 |
| 4 | A `before` hook runs inside the write transaction and holds the single writer. It gets only the database primitive on that transaction, plus pure computation; `fetch`, timers and every other primitive throw there. It can change or reject the write. Limit 100 ms by default. It has the caller when the write comes from a client | 8, 9.2 |
| 5 | Server code has full authority. Security checks are very easy to call: `db.as(user)`, `can(user, operation, record)`, `require(user, operation, record)`, all on the rule engine of client writes and queries. In a route, `ctx.db` is `db.as(caller)` and full authority is `ctx.admin.db`. In hooks and jobs, `db` has full authority. Validation runs on record writes. Raw SQL skips hooks and validation and still feeds subscriptions and FTS | 6.5, 6.6, 10, 15 |
| 6 | A `guard` hook, for a collection and an operation: it runs before the write transaction starts; it gets the caller, the new values and the old record; it can only allow or reject. It runs for client writes and for writes through `db.as(user)`, not for full-authority writes | 9.1 |
| 7 | A `beforeCommit` hook for a collection: one time at the end of a transaction, inside it; it gets the list of that collection's changes; it can write and can reject the whole transaction; the limits and restrictions of a `before` hook | 9.3 |
| 8 | Rejection is `throw reject(code, message, { field })`. The client gets it in the shape of a validation error. Every other thrown error is a server error: the write rolls back, the client gets a general message, the full error goes to the log | 6.7, 14 |
| 9 | The entry file registers hooks, guards, routes and jobs with calls at load time. No registration after the load. The server refuses a bundle that names a collection that does not exist | 6.1, 7.2 |
| 10 | Hooks on one collection and operation run in registration order; each sees the changes of the one before; the first rejection stops the rest | 9.5 |
| 11 | `after` hooks run after the commit. The client's write gets its answer at the commit. A throw or a time-out: the write stays, the error is logged, no retry. A run that the server did not start before a stop is lost | 9.4 |
| 12 | `jobs.enqueue(name, payload, { delay, key })`, JSON payload. An enqueue inside a transaction is part of it. At least one run; retries with a growing delay up to a limit (default 5), then failed and logged. `key` removes duplicates while the first waits. A core table, survives a restart. Jobs run on the pool with a limit (default: half of the pool). No order guarantee | 11 |
| 13 | `db.transaction(callback)` in a route, job or after hook holds the single writer: only database calls on `tx` and pure computation; limit 1 s by default | 6.4, 8.5 |
| 14 | Raw SQL only with full authority; `db.as(user).sql` throws | 6.5 |
| 15 | Limits, each one a setting: before hook, guard and beforeCommit 100 ms; after hook, route and job step 10 s; 128 MiB for each runtime (a runtime that reaches it is recreated); pool size is the number of CPU cores, at least 2; hook depth 8; a batch runs its hooks under one budget | 13 |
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
- Three cases are build errors. Each names the npm package and the file of the app that reaches it (the first import chain):

| Code | Case | How the build finds it |
|---|---|---|
| `server_node_builtin` | A module imports a Node built-in | The specifier starts with `node:`, or is in the fixed list of Node's built-in names, and no file of `node_modules` has that name |
| `server_install_script` | A bundled package has an install script | Its `package.json` has `scripts.preinstall`, `install` or `postinstall`, or `gypfile: true` |
| `server_native_addon` | A bundled package has a native addon | An import of a `.node` file, or a `binding.gyp` in the package root |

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

The module has eight exports: `hooks`, `jobs`, `db`, `can`, `require`, `reject`, `log`, `newId`. Part 3b adds `routes` and `kv`.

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
- At load, no primitive works: `db`, `can`, `require` and `jobs.enqueue` throw `unavailable_here`. So the load has the same result on each runtime.
- The server refuses the bundle when a registration names a collection that the schema does not have, an operation that does not exist, a function that is not a function, or a job name twice. The error names the collection or the job, and the source line of the call.
- Several hooks for one collection and operation are permitted (section 9.5).

### 6.2 A record

A record is a plain object with the fields of the schema as JavaScript values, as a hook sees a row today: an `int` and a `date` are numbers (safe integers), a `bool` is a boolean, a `json` field is the value that it holds, a relation is the id text. It has `id`, and a record that the database returned has `_version` (read-only; a write ignores it).

### 6.3 Reads and record writes

```ts
const note  = await db.get('notes/notes', id)                 // the record, or null
const notes = await db.find('notes/notes', {
    where: { owner: { _eq: user.id }, private: { _eq: false } },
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

- **The query shape is the client's.** `where` is the filter tree in the public spelling of the 2b revised spec (section 5): the same JSON that a `sub` frame carries. `orderBy` has 1 to 3 terms and `limit` is a row count, as in a `sub`. The server parses them with the same code as a `sub` (`ferrobase_data::Expr`, `OrderTerm`), so a value is always a bound parameter.
- `db.find` returns at most 10,000 records (`too_many_rows` above that). A larger read uses pages: order by `id`, and `where: { id: { _gt: last } }`.
- `db.create` fills `id` with `newId()` when the record has none, and returns the stored record (with defaults and hook changes). `db.update` returns the stored record. A missing record is the error `not_found`.
- `db.batch` runs its operations in one transaction, in order, as a client's `write` frame does. It returns nothing.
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
- While the transaction is open, the call holds the single writer. Only calls on `tx`, `jobs.enqueue`, `can`, `require`, `log`, `reject`, `newId` and pure computation work. The global `db`, `fetch` and the timers throw `unavailable_here` (section 8.6).
- The limit is 1 s from the start of the transaction to its commit (section 13).
- A `before`, `beforeCommit` or `after` hook and a `guard` get their database handle in the context (`ctx.db`). In a `before` and a `beforeCommit` hook it is the transaction of the write.

### 6.5 Raw SQL

```ts
const totals = await db.sql<{ account: string; total: number }>`
    SELECT account, sum(amount) AS total FROM books_lines
    WHERE entry IN (SELECT value FROM json_each(${entryIds})) GROUP BY account`
```

- `sql` is a tagged template. The text parts are the SQL text; each `${value}` is a bound parameter. The function accepts only a template call (a frozen strings array with `raw`); `db.sql('…' + x)` throws. So SQL text is never built from a variable value.
- A value is `null`, a boolean, a number, a string, or an array or a plain object. An array or object binds as its JSON text, for `json_each`. There is no way to put a table or column name in from a value.
- One statement for each call. The result is an array of row objects, keyed by column name; a statement that returns no rows gives `[]`.
- Outside a transaction, a read-only statement (`sqlite3_stmt_readonly`) runs on a reader connection; another statement runs as its own write transaction. On `tx` it runs in the transaction.
- **Raw SQL needs full authority.** `db.as(user).sql` throws `unavailable_here`, and the type of `db.as(user)` has no `sql`.
- A raw write skips validation and every hook (`guard`, `before`, `beforeCommit`, `after`). The change capture sees it, so it feeds subscriptions and FTS. The commit step gives each row that it changed the commit's `_seq` and a tombstone for a delete (`crates/ferrobase-data/src/stamp.rs`, as today), and raises `_version` by one where the statement did not raise it.
- The SQLite authorizer is on while a raw statement of server code is prepared. It refuses: schema changes (`CREATE`, `DROP`, `ALTER`), `PRAGMA`, `ATTACH`, `DETACH`, a write to a table whose name starts with `_`, and an update of the columns `_seq` and `_version`. The error is `forbidden_sql`. This is the guard that rejects DDL outside a migration, which the overall design gives to sub-project 3.
- A raw statement inside the writer is stopped at the transaction's limit by SQLite's progress handler.

### 6.6 Authority checks

```ts
// 1. The same database API, with the user's row rules and field rules on every read and write.
const visible = await db.as(user).find('notes/notes', { where: { private: { _eq: false } } })
await db.as(user).update('notes/notes', id, { title })        // throws rule_denied when a rule refuses

// 2. A question.
const showDelete = await can(user, 'delete', 'notes/notes', note)

// 3. A demand: throws the forbidden error (rule_denied) when the answer is no.
await require(user, 'update', 'notes/notes', note)
```

- `user` is an object with `id` and `role`: the caller of a context (`ctx.user`), or a record of `users`.
- `db.as(user)` reads through the read rule and the field read rules, and writes through the row rules, the field write rules and the guards, exactly as a client of that user does (section 10.2).
- `can(user, operation, collection, record)` returns a promise of `true` or `false`. `operation` is `'read'`, `'create'`, `'update'` or `'delete'`. For `'update'`, a fifth argument is the changed fields; the check then also runs the rule on the merged record and the field write rules.
- `require` has the same arguments. It returns nothing, or throws the forbidden error.
- Inside a transaction, `can` and `require` read that transaction.
- **The forbidden error** is the standard error of a refused rule: code `rule_denied`. A client write that a rule refuses gets the same code.

### 6.7 `reject`, `newId`, and the globals

- `throw reject(code, message, { field })` rejects a write from a `guard`, a `before` hook or a `beforeCommit` hook. `code` is the app's own code (`last_owner`), in `snake_case`. `field` is optional. Section 14 has the wire shape.
- `newId()` gives a ULID, as `newId` of `@ferrobase/client` does. Rust makes it.
- The globals of 3a: the base objects of QuickJS (with `Date`, `Math.random`, typed arrays, `Promise`, `eval`), `console` (its calls are log events with the context `console`), `crypto.getRandomValues`, `crypto.randomUUID`, `TextEncoder`, `TextDecoder` and `queueMicrotask`.
- `fetch`, `setTimeout`, `setInterval`, `clearTimeout` and `clearInterval` exist in 3a and throw `unavailable_here` on every call. Part 3b makes them work outside a transaction.
- No Node API exists: no `process`, `require()`, `Buffer`, `fs`.

### 6.8 Jobs and the log

```ts
await jobs.enqueue('send-notice', { noteId: note.id }, { delay: 60_000, key: `notice:${note.id}` })
log.warn('notes.notice', 'the note has no owner', { noteId: note.id })
```

Section 11 has jobs. Section 12 has the log.

### 6.9 Types

- The declarations of `ferrobase:server` are in the npm package `@ferrobase/client`, as the subpath `@ferrobase/client/server` (a declaration file, no run-time code). `example/ferrobase-server.d.ts` is removed.
- The row types are inferred from the schema files, as the client types are. `InferRow` and `InferInsert` of `@ferrobase/client/schema` give the record of each collection.
- The declarations need the list of the app's schemas. One generated file gives it: `<app>/server/ferrobase-env.d.ts`.

```ts
// Generated by ferrobase. Do not edit.
/// <reference types="@ferrobase/client/server" />
import type notes from '../packages/notes/schema'
declare module 'ferrobase:server' {
    interface Schemas { notes: typeof notes }
}
```

- `ferrobase types --app <dir>` writes the file. `serve` without `--prebuilt` writes it at start when its content differs. `ferrobase build` does not write in the app directory; it gives the warning `server_types_stale` when the file differs from what it would write.
- From `Schemas` and `coreSchema`, the declarations derive: `Address` (the union of all collection addresses), `Rec<A>` (the record of an address, with `readonly _version`), `New<A>` (`InferInsert`, with `id` optional), `Where<A>` (the filter tree, with the field names and value types of the collection) and `OrderBy<A>`.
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
interface GuardContext<A>        { user: User; values: Readonly<Partial<New<A>>>; old: Readonly<Rec<A>> | null; db: ReadDb }
interface BeforeContext<A>       { record: Rec<A>; old: Readonly<Rec<A>>; user: User | null; db: Tx }
interface BeforeCommitContext<A> { changes: Change<A>[]; user: User | null; db: Tx }
interface AfterContext<A>        { record: Readonly<Rec<A>>; old: Readonly<Rec<A>>; user: User | null; seq: number; db: Db }
interface JobContext<P>          { payload: P; job: { id: string; name: string; attempt: number }; db: Db }
interface Change<A>              { operation: Operation; id: string; record: Readonly<Rec<A>> | null; old: Readonly<Rec<A>> | null }
```

- The declarations have one context type for each kind and operation; the block shows those of an `'update'`. Section 9 has each context.
- A hook function can be `async`.

## 7. The runtime pool

The pool is in `crates/ferrobase-js`. `HookRuntime` is removed; `evaluate_pure` stays as it is.

### 7.1 Runtimes and threads

- The pool has N runtimes. N is the number of CPU cores, at least 2 (a setting).
- Each runtime has its own OS thread. The thread owns one `rquickjs` runtime and one context, and a mailbox.
- On that thread, a single-thread tokio runtime drives the QuickJS job queue and the Rust futures of the primitives (`rquickjs` with its async runtime). Each primitive returns a Promise, as the overall design says.
- A runtime runs **one top-level call at a time**: a hook session of a write batch, an `after` hook, or a job. Nested calls run on the same runtime while the top-level call waits on a write (section 8.4).
- JS memory is not shared between runtimes.

### 7.2 Loading

- A bundle is loaded as one ES module. The module `ferrobase:server` is a module that Rust declares in each context; its registration functions fill a table of that context.
- The load has its own limit (5 s, a setting; today `LOAD_LIMIT`). A top-level `await` is permitted; a load that leaves its promise pending fails.
- After the load, Rust reads the table: for each registration its kind, collection, operation or job name, its order, and the source position of the call. Rust checks the table against the schema (decision 9).
- Every runtime of a pool must give the same table. A difference refuses the bundle with `registration_differs`: the load used a random value or the clock to decide what to register.
- A bundle that fails to load, or whose table is refused, never serves a call. At start, `serve` stops with the error before it runs a migration (as today). At a swap, the old pool stays.
- The functions of the table stay in the runtime. A call names its function by index.

### 7.3 What survives between calls

- Module-level state and globals survive between the calls of one runtime. They are a cache only: another call can run on another runtime, and a runtime can be recreated at any time.
- Nothing else is isolated between two calls on one runtime. Server code is trusted (section 15).
- When a top-level call ends, the runtime must be idle: no pending QuickJS job and no primitive call in flight. Work that the call left behind (a promise that it did not await) is cancelled: its primitive calls get no answer, and the log gets a `warn` event `floating_promise` with the call's span.
- A call whose promise is pending while the runtime has no job and no primitive call in flight can never end. It fails at once as a server error ("the call awaits a promise that nothing resolves"). It does not wait for its time limit.

### 7.4 Limits and recreation

- **Time.** Each call has a deadline. The QuickJS interrupt handler stops running JS at the deadline (as `limited_runtime` does today). A call that waits in Rust is ended by its driver at the same deadline. Nested calls have their own deadline; the handler uses the earliest one that is active.
- **Memory.** Each runtime has `set_memory_limit` (128 MiB by default). An allocation beyond it throws QuickJS's out-of-memory error; the detection is the one of `Thrown::of` today.
- **Recreation.** A runtime is thrown away and made again, with a new load of the bundle, after: a time-out, an out-of-memory error, a call that could never end, and a panic in a primitive. So no later call sees the state of a call that was cut. A recreation is a `warn` event with the reason.
- A call that ends with a throw or a rejection does not recreate the runtime.
- When a recreation fails to load the bundle, the slot is empty and the next call for that slot tries again. A pool with no live runtime answers `server_busy`.

### 7.5 The queue and back-pressure

- A call that finds no free runtime waits in the pool's queue. The queue has three classes, served in this order: write sessions, `after` hooks, jobs.
- **Write sessions** (a client batch that needs hooks). The queue holds at most 1,000 waiting sessions, and a session waits at most 5 s (two settings). Beyond either limit the write fails with `server_busy`. The refusal is not stored with the write key, so a retry runs.
- **`after` hooks.** Their backlog holds at most 10,000 runs (a setting). A run beyond it is dropped: the log gets an `error` event `after_hook_dropped` with the collection, the operation and the commit number. The write that caused it is not slowed and not failed.
- **Jobs.** The job runner asks for a runtime before it claims a job (section 11.3). A job that waits is a row in the table, not an entry in memory.
- No caller waits without a limit, and no call is lost without an `error` event.

### 7.6 The swap

- `Pool::swap(bundle)` loads the bundle into N new runtimes (a new generation), checks its table (section 7.2), then makes the new generation the current one. New calls go to it.
- The old generation takes no new call. A runtime of it ends when its call ends. Each call has a time limit, so the old generation ends by itself.
- A queued call starts on the generation that is current when it starts.
- A swap whose bundle is refused changes nothing.
- **The trigger in 3a.** `serve` reloads on the signal `SIGHUP`: with `--prebuilt` it reads the directory again; without it, it builds again. It verifies the manifest, loads the server bundle into a new generation, and then replaces the static site and the pool together, so that a client never gets web files of one build id with server code of another. A build whose schema version differs from the running one is refused with the log event `schema_changed` (a schema change needs the migrations of a start; the install sequence of sub-project 4 lifts this). What a connected client with the old build id gets is not changed by 3a.

### 7.7 Events for tests

`Pool::settled()` is a future that resolves when no `after` hook run is queued or running. It is the Rust side of `hooks.settled()` of part 3b.

## 8. The write path with hooks

This section is the thread model. It names the code of `crates/ferrobase-data/src/database.rs` that changes.

### 8.1 Today

`writer_loop` runs on one OS thread. It owns the writer connection. `write_batch` opens an `IMMEDIATE` transaction, runs `apply` for each `Op`, runs `stamp`, stores the sequence number and commits. `apply` calls `run_hook`, which calls a `Hooks` object. That object is a QuickJS runtime that lives on the writer thread (`HooksFactory`), and a hook is a synchronous function with no database access.

### 8.2 The model

- **JS never runs on the writer thread.** A hook runs on a pool runtime, on that runtime's thread.
- **The writer thread drives the hook.** When `apply` reaches a hook, the writer thread sends the call to the runtime of the batch, and then serves that hook's database requests on the open transaction until the hook's result comes. Meanwhile the writer does nothing else: the transaction stays open, and every other `WriterCommand` waits in the channel, as it does today while a hook runs.
- **The lock order is: runtime first, then writer.** A write that can need a hook takes its runtime before it takes the writer. So the writer never waits for a runtime, and a full pool cannot stop the writer.

### 8.3 Types

`ferrobase-data` stays free of JS. It gets these types, and `ferrobase-js` implements the traits:

- `Authority`: `Full`, or `User(User)`. It replaces the `user: &User` parameter of `apply` and of the query functions (section 10).
- `Origin`: the request id, the caller (`Option<User>`), and the depth of the hook chain.
- `HookSession` (a trait): one runtime, held for one transaction. `fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError>`. The implementation in `ferrobase-js` (`Lease`) sends the call to the runtime's mailbox and loops on a channel: a `TxRequest` from the hook goes to `tx.serve(request)` and the reply goes back; the hook's result ends the loop; `recv_timeout` ends it at the deadline.
- `TxServer`: what the writer does for a `TxRequest` on the open transaction: `get`, `find`, `create`, `update`, `delete`, `batch`, `sql`, `check` (for `can` and `require`), `enqueue`.
- `ServerCode` (a trait): what the sync server and the binary hold. `fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy>` takes a runtime when the batch can need one, and `fn guard(&self, session: &mut dyn HookSession, user: &User, ops: &[Op], old: &[Option<Row>]) -> Result<(), WriteError>` runs the guards (section 9.1). `ferrobase_js::Pool` implements it.
- `Hooks`, `NoHooks`, `HooksFactory`, `Options::hooks` and `HookError::Rejected(String)` in their present form are removed, and so is `crates/ferrobase/src/hooks.rs`.

### 8.4 One batch, step by step

A client's `write` frame (`Connection::write` in `crates/ferrobase-sync/src/server.rs`):

1. The sync server asks `ServerCode::session(ops)`. It gives a session when a collection of the ops has a `guard` or a `before` hook, or when the bundle has any `beforeCommit` hook (a foreign-key action can change another collection). Otherwise it gives none, and the batch runs with no JS, as a batch with no hook does today.
2. With a session, the guards run (section 9.1). A rejection ends the batch here.
3. `Database::write_keyed_with(authority, origin, key, ops, session)` sends `WriterCommand::Write`, which now carries the authority, the origin and the session.
4. `write_batch` is split into three functions: `begin_batch` (the transaction, the key lookup, the sequence number), `apply` (as today, for each op), and `finish_batch` (the `beforeCommit` hooks, `stamp`, the stored sequence number, the write key, the commit).
5. In `apply`, `run_hook` is replaced by `run_before_hooks`: for each `before` hook of the collection and operation, in order, `session.call(…)`. The checks around it stay in their order: the row rule, the field write rules, the type check, the hooks, then `normalize`, `check_types` again, the unchanged `id`, `check_relations`, and the statement.
6. After the commit, the writer builds the `Commit` (with its `Origin`) and calls `on_commit`, as today. The session ends and its runtime is free.

A write of server code (`db.create` in a job, on runtime R) is the same from step 3, with one difference: the session is a second handle to R itself. The JS call on R waits on the promise of `db.create`, so R's thread is free to run the hooks of that write. This is why a hook chain needs one runtime only, at any depth.

### 8.5 An explicit transaction

`db.transaction` sends a new command, `WriterCommand::Transaction`, with the origin, the session (the caller's own runtime) and a channel of `TxRequest`s. The writer runs `begin_batch`, answers "begun", and serves the requests of the channel: a record write runs `apply`, with its hooks through the session. A `commit` request runs `finish_batch`. A `rollback` request, a closed channel or the limit rolls back. The 1 s limit counts from "begun".

### 8.6 The writer scope

A runtime is in the writer scope while a transaction of its call is open: during a `before` or `beforeCommit` hook, and inside a `db.transaction` callback. Rust knows the scope of each runtime. In the scope, a primitive that is not on the list of section 6.4 throws `unavailable_here` before it does anything. The message names the primitive and says why ("fetch is not available while a transaction is open: the call holds the single writer").

### 8.7 Time-outs and rollback

- All `before` and `beforeCommit` hooks of one transaction share one budget (100 ms by default). The budget counts the wall time of each outermost hook call, from the send to the result; the database requests that the hook makes are inside that time. The time of the batch's own statements is not counted.
- When the budget ends, `session.call` returns `HookError::Timeout`. The writer rolls the transaction back, answers `hook_timeout`, and goes to the next command. It does not wait for the JS to stop. The interrupt handler stops JS that still runs, and the runtime is recreated (section 7.4). A database request that comes late from that hook finds its transaction closed and gets an error.
- So the writer is held by a hook for the budget at most, plus one SQLite statement that the progress handler stops.
- A hook that throws, returns a wrong value, or reaches the memory limit fails the transaction the same way, with the codes of section 14.
- A Rust panic in the hook path fails only its batch, as `run_hook` does today.

### 8.8 Re-entrancy and depth

- A record write inside a hook runs `apply` again, on the same transaction, through `TxServer`. Its hooks run through the same session, one level deeper.
- The depth is a field of `Origin`. A client write and a job start at 0. A write made by a hook has the depth of that hook plus 1. An `after` hook has the depth of the commit that caused it plus 1, so a loop through `after` hooks is also bounded.
- A write at a depth above 8 fails with a server error that names the chain of collections. The transaction rolls back.

### 8.9 A batch and its budget

A batch of 500 inserts with one `before` hook runs 500 hook calls on one runtime, under the one budget of section 8.7. The budget does not grow with the size of the batch. The guards of the batch have their own budget of the same size, outside the transaction.

## 9. The hooks

### 9.1 `guard`

- **When.** Before the transaction of the write starts, for each op of the batch whose collection and operation have a guard. For a client batch and for a write through `db.as(user)` outside a transaction.
- **Context.** `user` (never null), `values` (for `create`: the record as sent; for `update`: the fields to set; for `delete`: absent), `old` (for `update` and `delete`: the stored record; null when the record does not exist yet or is made by an earlier op of the same batch), and `db` (the caller's view: `get` and `find` of `db.as(user)`; it has no write).
- **Result.** It returns nothing to allow. It throws `reject(…)` to reject. Any other return value and any other throw fail the batch as a server error: a guard fails closed.
- **It cannot change the write.** `values` and `old` are frozen.
- `old` is read on a reader connection, with full authority, before the transaction. The record can change before the transaction reads it again. So a guard is a check of the request against the caller (reject a forged sender); a rule of the data (the last owner) belongs in a `before` hook.
- A guard runs before the row rule. A user who cannot write the record can so learn from a guard's message that the record exists; an update of a missing record already tells that (`not_found`).
- For `tx.as(user)` inside a transaction there is no "before the transaction": the guard runs before its op, inside the transaction, on the hook budget.
- Not for full-authority writes, and not for raw SQL.

### 9.2 `before`

- **When.** Inside the transaction, after the rules and the type check of the op, before its statement (section 8.4, step 5). For client writes, `db.as(user)` writes and full-authority record writes. Not for raw SQL, and not for a row that a foreign-key action deletes or sets to null (SQLite does those inside one statement).
- **Context.** `record`, `old`, `user` (the caller, or null for a full-authority write of server code), and `db` (the transaction, full authority).
- **Result.** A `create` or `update` hook changes `record` in place. It returns nothing. Any return value other than `undefined` is a server error, so that `return { ...record }` is found at the first run and not lost. A `delete` hook can only reject.
- A change of `id` is refused, as today. The changed record passes the type check again. The field write rules do not apply to a hook's changes: a hook is full-trust code.
- **Restrictions.** The writer scope (section 8.6).

```ts
hooks.before('boards/cards', 'create', async ({ record, db }) => {
    const [row] = await db.sql<{ n: number }>`
        UPDATE boards_projects SET next_card = next_card + 1 WHERE id = ${record.project} RETURNING next_card - 1 AS n`
    record.number = row.n
})

hooks.before('boards/members', 'delete', async ({ record, db }) => {
    const owners = await db.find('boards/members', { where: { project: { _eq: record.project }, role: { _eq: 'owner' } }, limit: 2 })
    if (record.role === 'owner' && owners.length === 1) throw reject('last_owner', 'A project needs one owner')
})
```

### 9.3 `beforeCommit`

- **When.** One time for each transaction, in `finish_batch`, after the last op and before `stamp`.
- **Context.** `changes`: one entry for each record of the collection that the transaction changed: `{ operation, id, record, old }` (`record` is null for a delete, `old` is null for a create). The list is the capture's view (`to_changes`): one entry for each record, with the record before the transaction and after it. It includes rows that a foreign-key action changed. It does not include a row that only raw SQL changed. Also `user` and `db` (the transaction).
- **Result.** It can write through `db`. It can throw `reject(…)`: the whole transaction rolls back.
- **Order.** The server walks the `beforeCommit` hooks one time, in registration order. At a hook's turn, the hook runs when its collection has changes so far, with all of them. A hook never runs twice in one transaction.
- **Late changes.** When a hook changes a collection whose own `beforeCommit` hook had its turn already, that hook would miss the change. The transaction then fails with a server error that names both hooks ("register the hook of books/entries after the hook of books/lines"). A hook's writes to its own collection are not late.
- **Limits and restrictions.** Those of a `before` hook: the same budget, the writer scope.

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

- **When.** After the commit. The writer calls `on_commit`; a second listener beside the sync hub's puts one run in the pool's backlog for each change of the commit whose collection and operation have an `after` hook. The listener never waits (the rule of `Options::on_commit`). The client's `writeResult` does not wait for the runs.
- The runs start at once, on the pool, each one a top-level call with the 10 s limit. Runs of one commit can run at the same time on different runtimes; there is no order between them.
- **Context.** `record` (for a delete: the deleted record), `old` (for an update), `user`, `seq` (the commit's number) and `db` (full authority, outside any transaction).
- A throw or a time-out: the write stays, the error is logged with the hook's span, and there is no retry.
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
- `can` and `require` call the same three functions (and `rule_passes` on the read rule for `'read'`), through `TxServer::check` in a transaction or `Database::check` on a reader. They run no other rule code.
- A read of `db.as(user)` calls the query functions that a `sub` calls (`Database::query_ordered` and the others), with the user: the read rule and the field read rules (`project_row`) apply. With `Authority::Full` the condition has no rule and no field is hidden.
- So there is no second rule engine and no copy of a rule check. A differential test (section 16) holds this in place.

### 10.3 Reads inside and outside a transaction

The query functions today take a reader connection (`with_reader`). Their bodies already work on a `&Connection` (`select_rows`, `read_window`). Part 3a gives each a form that takes the connection, so that `TxServer` can run it on the open transaction. Outside a transaction, a read of server code runs on a reader connection on tokio's blocking pool, as the sync server's reads do (`blocking`).

### 10.4 The change feed

- A transaction of server code commits through `finish_batch`, so it gets a sequence number, `_seq` stamps, tombstones and one `Commit` for the sync hub, exactly as a client batch.
- `Commit` gets the `Origin`. Each `Change` gets a flag that tells whether a record write (or a foreign-key action of one) touched the row, or only raw SQL. The writer sets a mark on the capture (`crates/ferrobase-data/src/capture.rs`) while a raw statement runs. `beforeCommit` and `after` hooks skip a change with only raw SQL.
- Server code has no write key.

## 11. Jobs

### 11.1 The table

Jobs are in the main database, so that an enqueue is part of the write's transaction. `open_writer_connection` makes the table, beside `_writes` and `_tombstones`. Its name starts with `_`, so the change capture ignores it.

```sql
CREATE TABLE IF NOT EXISTS _jobs (
    id TEXT PRIMARY KEY,            -- a ULID
    name TEXT NOT NULL,
    payload TEXT NOT NULL,          -- JSON, at most 256 KiB
    key TEXT,                       -- the dedupe key, or null
    state TEXT NOT NULL CHECK (state IN ('waiting', 'running', 'failed')),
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

States: `waiting` (also between retries), `running`, `failed`. A job that ends well is deleted. A failed job is kept for 7 days (a setting) and then removed by the writer's trim.

### 11.2 Enqueue

- `jobs.enqueue(name, payload, { delay, key })` returns the job's id. `name` must be a defined job, else the error `unknown_job`. `payload` must be JSON. `delay` is in milliseconds (default 0).
- Inside a transaction (a `before` hook, a `beforeCommit` hook, `db.transaction`), the insert is a `TxRequest` on that transaction. The job exists exactly when the transaction commits.
- Outside a transaction it is its own small write transaction.
- **`key`.** The insert is `INSERT OR IGNORE`, and the unique index refuses the second row. A second enqueue with the same name and key while the first waits does nothing and returns the id of the first. When the first runs already, the second makes a new waiting row: the running job may have read the state before the change.
- After a commit that added a job, the writer wakes the runner.

### 11.3 The runner and the claim

- One runner task runs in the server. One server holds the data directory (the lock of `lock_data_dir`), so there is one runner for a database.
- The runner takes a job permit (at most half of the pool at one time, at least 1; a setting), then a runtime from the pool (class "jobs"), then claims one job. The claim is a new writer command, `WriterCommand::Jobs`, in its own transaction:

```sql
UPDATE _jobs SET state = 'running', attempts = attempts + 1, updated_at = ?now
WHERE id = (SELECT id FROM _jobs WHERE state = 'waiting' AND run_at <= ?now ORDER BY run_at, id LIMIT 1)
RETURNING id, name, payload, attempts, origin
```

- The writer is single, so one claim gives a job to one run. With no due job, the runner gives the runtime back and waits for an event: the wake of an enqueue, or the `run_at` of the next waiting job. It reads the time and waits through the `Clock` of `Options`, which gets a `sleep_until`; a test clock ends that wait when the test moves the time.
- A claimed job whose name the current bundle does not define is set to `failed` with the error `unknown_job`, and logged at `error`.
- Order is not guaranteed.

### 11.4 A run, a retry, a failure

- A run is one call of the job's function, a top-level call with the 10 s limit ("a job step"). Long work is a chain of steps: a step does a part and enqueues the next step, with its progress in the payload. A step that writes its progress and enqueues the next step in one `db.transaction` moves forward exactly one time.
- A run that ends well deletes the row.
- A run that throws, times out or reaches the memory limit is a failure. The error is logged at `warn` with the mapped stack. If `attempts` is below the limit (default 5; `jobs.define` can set it), the row goes back to `waiting` with `run_at = now + min(10 s × 2^(attempts − 1), 1 h)`: 10 s, 20 s, 40 s, 80 s. Else the row becomes `failed`, and the log gets an `error` event `job_failed`.
- **At least one run.** A job's function can run more than one time for one enqueue (a failure after a part of the work, a stop of the server). It must be safe to run again.
- A job has full authority and no caller. A job that acts for a user reads the user and uses `db.as(user)`.
- A job starts a new hook chain at depth 0.

### 11.5 A pool swap and a server stop

- **Swap.** A running job ends on its old generation. A retry and every waiting job run on the generation that is current then.
- **Stop.** The process ends. A row that was `running` stays `running` on disk. At the next start, before the runner starts, the writer sets each `running` row to `waiting` with `run_at = now`. Its `attempts` stays as it is: the run that the stop cut counts, so a job that stops the server is not run for ever. A row at the limit becomes `failed`.

### 11.6 Events for tests

`Jobs::idle()` is a future that resolves when no job runs and no waiting job is due at the clock's time. It is the Rust side of `jobs.idle()` of part 3b.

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
| `duration_us`, `outcome` | recorded at the end: `ok`, `rejected`, `error`, `timeout`, `out_of_memory` |

3. **The request id.** The server makes a ULID for each entry: a client's `write` frame (also recorded on the `write` span) and a job run. The hooks of a batch and the `after` hooks of its commit have the id of the write. A job run has its own id, and its span has `enqueued_by`: the request id that `_jobs.origin` holds.
4. **Threads.** A call message to a runtime carries a `TraceContext` (the caller's dispatcher and span), as in omnidoc. The runtime thread runs the call inside it, so an event of server code has the span of the hook, and above it the `write` and `connection` spans. `TraceContext` is a small type in `ferrobase-js`.
5. **Levels of the runtime's own events.** A rejection: `debug` (it is a normal answer). A throw in server code, a time-out, the memory limit, a dropped `after` run, a job that failed for good: `error`. A failed job attempt, a recreated runtime, `floating_promise`, a full queue: `warn`. A swap and a load: `info`.
6. **No values of records.** A span and an event of the runtime hold names, ids, counts and codes, never a field value, as the `hook` span today. What an app puts in `extra` is the app's choice.
7. **JSON output.** `serve --log-format text|json` (default `text`). JSON is one object for each event, with the current span and the span list, as `omnidoc-cli` writes it. `tracing-subscriber` gets its `json` feature. The filter lets spans pass, so an event has their fields.
8. **Tests.** A test-support module collects events with their fields and spans, in the way of `omnidoc-testlog` (also its second dispatcher, so that a call site is not set to "never" by a thread with no subscriber).

### 12.3 Stack traces

- An error of server code is logged with its stack. Rust maps each frame of the QuickJS stack through `server/index.js.map` to the TypeScript file, line and column, relative to the app. A frame with no mapping stays as it is.
- The pool reads the map one time for each generation. The map reader is the crate that Rolldown already brings (`oxc_sourcemap`), when its lookup is enough; the plan's first task checks that.
- The positions of registration errors (section 6.1) and the stored `error` of a job use the same mapping.

### 12.4 Not in 3a

Sentry and the log table in SQLite (part 1e). They are layers on the same subscriber; the events and fields above are what they will get.

### 12.5 Names of the spans that exist

The spans of today have short names (`write`, `connection`, `web_build`). Part 3a does not rename them. The new spans use `ferrobase.<kind>`.

## 13. Limits and settings

Each limit is a field of a new `RuntimeSettings` in `Settings` (`crates/ferrobase/src/lib.rs`) and a flag of `serve`. The configuration file of part 1e will read the same names.

| Setting | Default | Flag |
|---|---|---|
| Pool size | CPU cores, at least 2 | `--runtime-pool-size` |
| Memory of one runtime | 128 MiB | `--runtime-memory-mb` |
| Load of the bundle in one runtime | 5 s | `--runtime-load-limit-ms` |
| `before` and `beforeCommit` hooks of one transaction, together | 100 ms | `--hook-limit-ms` |
| Guards of one batch, together | 100 ms | `--guard-limit-ms` |
| `after` hook, job step (and route, 3b) | 10 s | `--call-limit-ms` |
| `db.transaction` | 1 s | `--transaction-limit-ms` |
| Hook depth | 8 | `--hook-depth` |
| Waiting write sessions | 1,000 | `--runtime-queue-limit` |
| Wait of a write session | 5 s | `--runtime-queue-wait-ms` |
| Backlog of `after` runs | 10,000 | `--after-hook-backlog` |
| Jobs at one time | half of the pool, at least 1 | `--job-concurrency` |
| Job attempts | 5 | `--job-attempts` |
| Retry delay: first, and largest | 10 s, 1 h | `--job-retry-base-ms`, `--job-retry-max-ms` |
| Failed jobs kept | 7 days | `--failed-job-retention-days` |

Constants: 10,000 records for one `db.find`; 256 KiB for a job payload; 8 KiB for `extra` and for a stored job error.

## 14. Errors and codes

### 14.1 In JS

A primitive throws a `FerrobaseError`: an `Error` with `code`, `message`, and `field` and `reason` when they apply. The codes of a database call are those of `WriteError::code` and `QueryError::code` (`not_found`, `invalid_row`, `conflict`, `rule_denied`, `unknown_collection`, `too_many_rows`, `storage`). New codes for server code:

| Code | Meaning |
|---|---|
| `rejected` | Made by `reject(code, message, { field })`; `reason` holds the app's code |
| `unavailable_here` | The primitive does not work in this place: at load, in the writer scope, `sql` on `db.as(user)`, a registration after the load |
| `forbidden_sql` | The authorizer refused a raw statement |
| `unknown_job` | `jobs.enqueue` with a name that is not defined |
| `transaction_closed` | A call on a `tx` after its transaction ended |

### 14.2 What a client sees

`ErrorBody` (`crates/ferrobase-sync/src/protocol.rs`) gets two optional keys, `field` and `reason`. The protocol version becomes 5.

```json
{ "t": "writeResult", "id": "w1", "ok": false,
  "error": { "code": "rejected", "reason": "last_owner", "message": "A project needs one owner", "field": "role" } }
```

| What happened in a guard, a `before` hook or a `beforeCommit` hook | `code` for the client | `message` | Stored with the write key |
|---|---|---|---|
| `throw reject(code, message, { field })` | `rejected`, with `reason` and `field` | the app's message | yes |
| An uncaught forbidden error (`require`, or a write of `db.as(user)`) | `rule_denied` | "this write is not permitted" | yes |
| Any other throw, a wrong return value, a depth above 8, a late change (9.3), the memory limit | `server_error` | "the server could not do this write" | no |
| The budget ended | `hook_timeout` | "the server could not do this write in time" | no |
| No runtime in time (7.5) | `server_busy` | "the server is busy; send the write again" | no |

- **The shape of a validation error.** An `invalid_row` of the server also gets `field` when one field is at fault (`WriteError::InvalidRow` gets an optional field name; today the name is only in the message). So a rejection and a validation error have one shape: `code`, `message`, `field`. The client's `FerrobaseError` gets `field` and `reason`, and a form puts an error with a `field` on that field.
- **No detail for a server error.** The client's message is fixed text. The full error, with the mapped stack, is an `error` event in the hook's span (section 12). This changes the thin slice, which sent the thrown message to the client.
- The code `hook_rejected` is removed. `WriteError::HookRejected` and `HookPanicked` become `Rejected { reason, message, field }` and `ServerError`. `STORED_CODES` gets `rejected` in the place of `hook_rejected`; `is_decided` is false for `ServerError`, `HookTimeout` and the new `Busy`.
- An `after` hook and a job have no client: their errors go to the log only.

## 15. Security

### 15.1 The trust model

Package code is **trusted with the data and bounded in resources**. It has full authority over the database: the sandbox does not protect the data from the code that the owner of the instance installed. The sandbox protects the server from that code's mistakes: a loop, a leak, a slow call.

### 15.2 What server code can and cannot reach in 3a

| Can | Cannot |
|---|---|
| Every collection, through records or raw SQL | The file system |
| The job table, through `jobs.enqueue` only | A process, the environment, a signal |
| The log | The network (`fetch` throws in 3a; no socket API exists) |
| The clock and a random source | The schema (no DDL, no `PRAGMA`, no `ATTACH`) |
| Its own memory, up to the limit | The tables of the server (`_meta`, `_writes`, `_tombstones`, `_jobs`, `_migrations`) by raw write, and the columns `_seq` and `_version` |
| | The memory of another runtime, and Rust memory |
| | The writer for longer than its limits |

- The only way out of the sandbox is a primitive, and each primitive is a Rust function with its own checks.
- A build never runs code of `node_modules` on the host (part 5a); the server bundle does not change that. A package with an install script is refused (section 5.3).
- The server bundle and its source map are never served (section 5.4). A web module cannot import server code (section 5.1).
- A value never becomes SQL text: `where` is the parsed filter tree, and `sql` is a template with bound values (section 6.5).

### 15.3 The checks: the safe path is the short path

Full authority is the default in hooks and jobs, because that code acts for the system: it allocates numbers, restates totals, cleans up. When code acts **for a person**, it says so in one word, and the rules of that person then apply to everything it does.

```ts
// Acts for the caller. Every read and write obeys the caller's rules. One name, no rule copied.
const mine = await db.as(user).find('drive/items', { where: { folder: { _eq: folderId } } })
await db.as(user).update('drive/items', id, { name })

// The same work with full authority needs a check by hand, and a second check for the write.
// It is longer, and it is wrong when a rule changes:
const item = await db.get('drive/items', id)
if (!item || item.owner !== user.id) throw reject('forbidden', 'Not yours')    // a copy of the rule: do not do this

// When full authority is needed for the work, but the caller must be permitted, one line:
await require(user, 'update', 'drive/items', item)
await db.sql`UPDATE drive_items SET size = ${size} WHERE id = ${item.id}`

// A choice in the code, with no throw:
const canShare = await can(user, 'update', 'drive/items', item)
```

- `db.as(user)` cannot grant more than the user has: it is the client's own code path (section 10.2).
- `require` throws the same error that a refused client write gets, so a caller cannot tell the two apart.
- A guard fails closed (section 9.1). A hook that returns a wrong value fails the write (section 9.2).
- In a route (3b) the order is reversed, because a route always acts for its caller: `ctx.db` is `db.as(caller)`, and full authority is the longer `ctx.admin.db`.
- `db.as(user)` takes the role that the `user` object holds. Code that reads a user from `users` gets the current role; a `ctx.user` has the role of its connection, as rules have today.

## 16. Proof

Rules for every test of 3a: no test asserts an upper bound on elapsed time; no test polls with a deadline; a test waits on an event (`Pool::settled()`, `Jobs::idle()`, a commit, a log event, a gate that the test opens). Time limits are tested with small settings and with code that never ends, so the result does not depend on the speed of the machine.

### 16.1 Rust tests of the pool (`crates/ferrobase-js`)

- Load: a good bundle; a throw at load; a registration for a collection that does not exist, with the mapped source line; a registration after the load; a primitive at load; two runtimes with different tables.
- Isolation: module-level state stays on one runtime and is not seen on another; a recreated runtime has fresh state.
- Limits: `for (;;) {}` in each kind of call gives its time-out and a recreated runtime; `await new Promise(() => {})` fails at once as a call that can never end; a hook that fills memory gives the memory error and a recreated runtime; the next call on the pool works.
- The queue: with every runtime held by a gate, a write session beyond the queue limit gets `server_busy` at once; an `after` run beyond the backlog is dropped with its `error` event; the order of the three classes.
- The swap: a call that a gate holds ends on the old generation while a new call runs the new code; a refused bundle changes nothing.
- The source map: a throw three calls deep in a TypeScript fixture is logged with the right files and lines.

### 16.2 Rust tests of the write path (`crates/ferrobase-data`, `crates/ferrobase-sync`)

- The existing tests of `apply` and `write_batch` pass with `Authority::User` and a session of no hooks.
- With a scripted `HookSession` (no JS): the order of rule, type check, hook and statement; the budget over a batch; a `Timeout` in the middle of a batch rolls back and the writer serves the next command; depth 9 fails; a late change of `beforeCommit` fails.
- **A reject in the middle of a batch:** ops 1 to 3 of 5 pass, the hook of op 4 rejects: no row of the batch is stored, no `Commit` is sent, the refusal is stored with the write key, and the same key gives the same answer with no hook call.
- **A differential test of authority:** for generated rules, users and rows, `db.as(user)` (through the JS API) and a client `write` frame give the same result for each op, and `can` gives the answer that the write then proves.
- Raw SQL: a write feeds a subscription; it fires no hook; the authorizer refuses each forbidden statement; `db.sql` with a string argument throws.

### 16.3 An app with real hooks

- `example/server/index.ts` gets real server code for the notes app: a `before` hook that trims the title and rejects an empty one with `field: 'title'`; a guard that rejects a note whose `author` is not the caller's author row; a `beforeCommit` hook that keeps a note count on the author; an `after` hook that logs; a job. The Playwright tests of the example show the field error on the form.
- A fixture app for the Rust tests (`crates/ferrobase-js/tests/fixtures/boards`) has the cases of the survey: fill a secret on create; compute a field from another; refuse to remove the last owner; reject a folder move that makes a cycle (a recursive CTE); allocate a card number for each project; refuse to delete a posted entry; restate an entry in `beforeCommit`; enqueue a job in a `before` hook. Each case has a test that goes through the sync server with a real client frame.
- A fixture with an npm module that is pure JavaScript, and three fixtures that fail the build: a Node built-in, an install script, a native addon. Each error names the module.

### 16.4 Fault tests

| Fault | What the test proves |
|---|---|
| A hook that never ends | `hook_timeout`; the transaction is rolled back; the writer serves the next write; the runtime is recreated |
| A hook that uses all memory | `server_error`; the same three facts |
| A reject in the middle of a batch | Section 16.2 |
| A stop between the commit and an `after` hook | A gate holds the `after` backlog; the test commits, drops the server and opens the database again: the row is there; the `after` run never happens; a job that the same transaction enqueued runs one time |
| A stop while a job runs | A gate holds the job inside a database call; the test drops the server and opens again: the job runs again with `attempts` 2 |
| A job that fails 5 times | With a test clock: five runs at the stated delays, then `failed`, the `error` event, and no sixth run |
| Two enqueues with one key | One row while the first waits; a second row when the first runs |
| A random script of enqueues, failures, stops and clock moves (a property test) | Each enqueued job whose transaction committed ends as done or `failed`; no job of a rolled-back transaction runs; no job runs more than its attempt limit |

### 16.5 Logging

A test collects the events of one client write with a `before` hook that calls `log.info`: the event has `context`, `message` and `extra`, and is inside `ferrobase.before`, `write` and `connection`, with the fields of section 12.2.

## 17. Conflicts with the overall design

Each item is a place where the overall design, or an earlier spec, says something else than the decisions of section 4 or this design. The overall design needs an edit for each when this spec is accepted.

1. **Jobs in a separate SQLite file** (section 4, "Storage": "Logs and jobs are in a separate SQLite file"). Decision 12 makes an enqueue part of the write's transaction. That needs the job table in the main database (section 11.1). Logs can stay in a separate file.
2. **Jobs belong to part 1e** (section 12, the row of 1e lists "jobs"; section 3 lists "cron and jobs" under the data core). Decision 12 puts jobs in 3a, and cron in 3b.
3. **Jobs and cron "declared in the manifest"** (section 6 and section 7). Decision 9 registers them with calls at load time. The manifest names only the server entry.
4. **"The server makes no id"** (section 4, "Row ids"). Server code makes records, so it needs ids: `newId()` in `ferrobase:server`, and `db.create` fills a missing `id`. The rule stays for a client's write.
5. **"There are no generated type files"** (section 4). Decision 3 needs the list of schemas for the types of `db`: one generated declaration file (section 6.9). The row types are still inferred.
6. **The validation order** (section 4, "Validation": the row rule first). A guard (decision 6) runs before the transaction, so before the row rule.
7. **The globals** (section 6: the WinterTC list, with no exception). Decisions 4 and 13 make `fetch` and the timers throw while a transaction is open, and part 3a has them only as functions that throw. `crypto.subtle`, `URL`, `Request`, `Response` and `AbortController` come in 3b.
8. **One module for each package** (section 6: "bundles each package's server code", "loads the server code of all packages"), and the thin slice's `packages/<name>/server.ts`. Decision 1 has one directory, `<app>/server/`, until sub-project 4.
9. **Part 5a: `serve --prebuilt` "covers the web output only"**, and "`ferrobase build` … builds and loads the schemas and the server code to check them (it does not write those)". Decision 16 writes the server bundle into the output and puts it under the build id; `build.json` gets format version 2.
10. **The thin slice's hook errors.** A thrown message went to the client as `hook_rejected`. Decision 8 sends no detail of a plain throw; the code is removed (section 14.2).
11. **`log` "sends warnings and errors to Sentry"** (section 6), and "structured logs to stderr and to SQLite" (section 10). Decision 17 defers both to part 1e. This is a delay, not a change.
12. **Listeners: "a connection is pinned to one runtime and keeps its state in JS memory"** (section 6). In the pool of 3a, a runtime is recreated after a time-out or at the memory limit of any call, and jobs and hooks share the runtimes. A pinned connection can so lose its state because of another call. Part 3c must decide (section 20).
13. **"No debugger in v1":** no conflict. Mapped stack traces are what the design asks for.

## 18. Decisions of this spec that the owner must confirm

The dialogue did not fix these. Each has the reason and the cost if it is wrong.

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| 1 | **JS never runs on the writer thread.** The writer drives a hook on a pool runtime and serves its database requests on the open transaction (section 8.2) | A runtime on the writer thread cannot be shared with jobs and routes, and async hooks would need a promise loop inside the writer | The core of 3a: a change moves `HookSession`, `TxServer` and the pool's mailbox |
| 2 | **Lock order runtime, then writer; a hook chain uses one runtime** (sections 8.2, 8.4) | The writer never waits for a runtime, so a full pool cannot stop writes, and depth 8 needs no 8 runtimes | A deadlock class comes back; a redesign of the session |
| 3 | **One top-level call at a time on a runtime; one OS thread for each runtime** (section 7.1) | Simple limits and isolation; a call that is cut can be thrown away with its runtime | A slow call (10 s) holds a runtime: with many slow routes in 3b the pool must grow or change to many calls on one runtime |
| 4 | **A time-out, the memory limit or a stuck call recreates the runtime** (section 7.4) | QuickJS cannot cancel a suspended async function; a new runtime leaves no state behind | A user who can cause slow hooks causes reloads; the cost is one load of the bundle each time |
| 5 | **One budget of 100 ms for all `before` and `beforeCommit` hooks of a transaction, as wall time with their database calls; guards have a second budget; `db.transaction` has both the 1 s limit and the hook budget** (sections 8.7, 8.9) | The overall design says "one time budget for the batch"; the writer is held for the whole of it | A large batch with a slow hook fails with `hook_timeout`; the cure is a setting |
| 6 | **The global `db` throws while a transaction of the call is open; a hook uses `ctx.db`, a callback uses `tx`. `can`, `require` and `jobs.enqueue` join the transaction** (sections 6.4, 8.6) | A global `db` that joins without a word makes a write of another async branch part of a transaction; one that goes to a reader waits on its own writer | More typing (a helper takes `db` as a parameter); a later change to a joining `db` is compatible |
| 7 | **A `before` hook changes `record` in place and returns nothing; a return value is an error** (section 9.2) | One way to change a record; a forgotten `return` cannot lose a change | Code in the style of the thin slice (`return { ...row }`) must be rewritten |
| 8 | **`can` and `require` take the collection as an argument: `can(user, operation, collection, record)`** (section 6.6). The owner's form has no collection | A plain record does not tell its collection, and a hidden mark is lost by a spread (`{ ...note }`) | One more argument at each call; a change later is a rename in app code |
| 9 | **The name `require`.** An import named `require` can collide with CommonJS tools (TypeScript's TS2441 with CommonJS output, a bundler's `require` detection). The plan's first task proves `import { require } from 'ferrobase:server'` through Rolldown and `tsc`. If it fails, the export is `requireAccess` | The owner chose the name | A rename before any app code exists |
| 10 | **Namespaces for registration: `hooks.guard/before/beforeCommit/after` and `jobs.define/enqueue`** (section 6.1), in the place of a bare `job(…)` | Few names, one form; 3b adds `routes.*` in the same form | A rename |
| 11 | **Collections are named by the client address (`notes/notes`)** (section 5.1) | One name for a collection on the client and on the server; no rule for short names is needed before sub-project 4 | Sub-project 4 may want short names inside a package: an addition |
| 12 | **`where` is the public filter JSON (`{ owner: { _eq: id } }`), not the builder functions of the schema** (section 6.3) | It is the one public filter format of the 2b spec; the schema module stays out of the server bundle; values are data | Less pleasant than `eq(note.owner, id)`; a builder can be added on top |
| 13 | **`guard` details: it gets `old` from a reader before the transaction, runs before the row rule, and runs inside the transaction for `tx.as(user)`** (section 9.1) | A rule check before the guard is not possible outside the transaction: a rule with `exists` reads the earlier ops of the batch | A guard can see a record that the caller cannot write; a guard is not a data rule (the record can change before the transaction) |
| 14 | **`beforeCommit`: one walk in registration order, each hook at most one time, a late change is an error** (section 9.3) | No loop, and a wrong order is found at the first run | An app with two hooks that feed each other must merge them |
| 15 | **Foreign-key actions and raw SQL:** a cascaded row fires no `before` hook but is in `beforeCommit` and `after`; a row that only raw SQL changed fires no hook at all (sections 9.2 to 9.4) | SQLite does a cascade inside one statement; decision 5 says raw SQL skips hooks | An `after` hook that keeps an index misses raw writes; the app must do that work beside its raw SQL |
| 16 | **`after` runs are dropped, with an `error` event, beyond a backlog of 10,000** (section 7.5) | Decision 11: a write never waits for `after` hooks | Lost runs under a burst; work that must not be lost is a job |
| 17 | **The job table is in the main database, with no lease time:** a `running` row at start is waiting again, and the cut run counts as an attempt (sections 11.1, 11.5) | One server holds the data directory; an enqueue must commit with its write | Job writes share the single writer with data writes |
| 18 | **`key` is unique for each job name, only among waiting jobs; a done job is deleted; a failed job is kept 7 days** (sections 11.1, 11.2) | "While the first waits" in decision 12; the log has the history | No list of done jobs for an admin screen (sub-project 7 can add a table) |
| 19 | **Retry delays 10 s × 2^(n − 1), at most 1 h, with no random part** (section 11.4) | One server, so no herd; tests are exact | Retries against an outside service are in step; a random part is a small addition |
| 20 | **Protocol version 5: `field` and `reason` in `writeResult.error`; `hook_rejected` removed; `server_error`, `server_busy` and `rejected` added** (section 14.2) | Decision 8: a rejection has the shape of a validation error, and that shape had no `field` | The client adapter changes in 3a; an optional key under version 4 is the other choice |
| 21 | **A build with a package that has an install script fails, also when the script only prints a text** (section 5.3) | Decision 2, read to the letter | Some pure packages are refused; an allow list is a later addition |
| 22 | **The swap trigger in 3a is `SIGHUP`, and a build with another schema version is refused** (section 7.6) | Part 5d owns the file watch, and sub-project 7 the admin API; a signal needs neither | A second trigger later; none is removed |
| 23 | **`<data>/web` becomes `<data>/build`, and `build.json` gets format version 2 with a `server` key** (sections 5.4, 5.5) | Decision 16: one output, one build id | A web-only change of server code changes the build id, so web clients reload after it |
| 24 | **Raw SQL of server code runs under an authorizer** (section 6.5): no DDL, no `PRAGMA`, no write to a `_` table, `_seq` or `_version` | The overall design asks for the DDL guard; a raw write to `_seq` would break reconnect | A statement that an app needs is refused; the list can shrink |
| 25 | **One generated file, `server/ferrobase-env.d.ts`, and the command `ferrobase types`** (section 6.9) | The types of `db` need the list of schemas; the row types stay inferred | A file to keep current; `build` warns when it is stale |

## 19. Open questions for part 3b

Decided: decisions 18 and 19 of section 4, and the shape of section 2.2. Part 3a leaves these for the 3b spec:

- The route API: the path syntax, the request and response objects (WinterTC `Request` and `Response`, or a smaller form), streams for upload and download, and the body limits.
- How a route gets its caller before part 1c exists.
- The one-time code and signed-token helper: the storage of codes, the key of the signature, the life of a token.
- Whether `fetch` in a call changes the rule "one top-level call at a time on a runtime" (decision 3 of section 18): many routes that wait on the network would each hold a runtime.
- `expand` and aggregates in `db.find` for `db.as(user)`.
- KV: its scope (for each package), its limits, and whether a KV write can join a transaction.
- Cron: the schedule syntax, the time zone, and the rule for a run that the server missed while it was stopped.
- The TypeScript data step of a migration.
- The vitest harness: how a test process starts the server in-process with no Node add-on (the server is a Rust binary), and how `jobs.idle()` and `hooks.settled()` cross to the test.

## 20. Open questions for part 3c

Decided: registries and listeners are part 3c, and both register at load time as hooks do.

- **Listeners against the pool of 3a** (conflict 12 of section 17). A connection's state in JS memory is lost when its runtime is recreated for the fault of another call. The choices: runtimes that only listeners use; state of a connection held in Rust and passed to each call; or the accepted rule "a recreated runtime closes its connections".
- A call that is sent to a named runtime (the connection's), which the pool of 3a does not have.
- The drain of the old generation at a swap: 30 s for listener connections, against "the old generation ends when its calls end".
- The registries: the list of extension points, and the call form of each (a registry call is a new kind of top-level call, with a span and a limit).

## 21. Risks, and what the plan's first task must find out

1. **`rquickjs` 0.15 with its async runtime on one thread for each runtime.** The first task proves: an `async` hook that awaits a Rust future; a nested call on the same context while the first waits; the interrupt handler with two active deadlines; the memory limit with pending promises; the drop of a runtime that has pending promises. If the async runtime cannot do a nested call, the fallback is the sync API with a job loop that Ferrobase drives (`Runtime::execute_pending_job`), with the same model.
2. **An ES module with a module that Rust declares** (`ferrobase:server`) in `rquickjs`, and the read of the registration table after the load.
3. **`import { require }`** through Rolldown and `tsc` (decision 9 of section 18).
4. **The cost of a hook call across threads.** Each call and each database request of a hook crosses two channels. The first task measures an empty `before` hook for each of 500 inserts and one `db.get` inside a hook, and puts the numbers in the spec. No test asserts them.
5. **The SQLite authorizer and the progress handler** on the writer connection, beside the preupdate hook: `rusqlite` features, and their cost when no raw statement runs.
6. **Stack frames of QuickJS** for an ES module: the file name and the positions that the source map needs.
7. **Same bytes of the server bundle on each machine**, with `node_modules` in it.
