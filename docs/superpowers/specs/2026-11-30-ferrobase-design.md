# Ferrobase: overall design

Date: 2026-11-30
Status: draft for review

## 1. Goal

Ferrobase is a general server framework for apps that run on web and native from one codebase. It is one Rust binary, like PocketBase or TrailBase, but it also builds and hosts the app's JS bundles, so a native app can update itself from a URL that the server hosts.

The first users are new (greenfield) apps of the same kind as tinycld. tinycld does not have to move to Ferrobase.

### Fixed decisions

| Topic | Decision |
|---|---|
| License | MIT |
| Language | Rust only. No Node, Deno, or Bun at build time or at run time |
| Deployment | One binary, self-hosted, SQLite, one instance for each org |
| Client framework | One (onestack.dev), SPA only. No server-side rendering |
| Data to client | Query subscriptions over the Ferrobase protocol, with a TanStack DB adapter |
| Client protocol | Ferrobase's own protocol. No PocketBase compatibility |
| Transport | One WebSocket for each client for all realtime traffic, including Yjs |
| Server logic | TypeScript on QuickJS-ng (through `rquickjs`). Heavy work is in Rust primitives |
| Packages | Installable at run time, from npm and git. Full trust |
| Schema | TypeScript schema; the CLI generates SQL migrations with full down steps |
| FTS | SQLite FTS5 behind an engine interface, so Tantivy can be added later |
| Collaboration | Yjs, served by `yrs` in the core |
| Native OTA | One.Updates format, Hermes bytecode |
| Base | Ferrobase's own code. TrailBase is a reference only (it is OSL-3.0, and its JS runtime is WASM with no long-lived state) |

### Rejected options and why

- **`deno_runtime` / `deno_core`:** Deno's team joined Cloudflare (2026-10-09). Runtime development stops about 2027-10, and `rusty_v8` merges into `workerd`.
- **Node or Bun child process:** the project must be Rust only.
- **Basing on TrailBase:** OSL-3.0 makes the framework copyleft; its runtime cannot hold long-lived connections or state; its library API is not semver-versioned.
- **Zero (Rocicorp):** it needs Postgres.
- **SSR:** QuickJS has no JIT, so React server rendering is slow. SSR for some public routes can come later.

## 2. Architecture

One binary contains these parts:

1. **Data core:** SQLite, collections, migrations, access rules, auth, FTS, files, email, cron and jobs, backups, admin UI.
2. **Sync:** the WebSocket protocol, query subscriptions, writes, and the Yjs server.
3. **JS runtime:** a pool of QuickJS-ng runtimes that run package server code.
4. **Rust primitives** that JS calls: database, FTS, files, email, KV, Yjs documents, MIME, images, document parsing, TLS listeners.
5. **Package system:** install, upgrade, downgrade, uninstall.
6. **Build pipeline:** Rolldown and Oxc crates, with One's build plugins ported to Rust.
7. **Bundle hosting:** the web SPA and native OTA updates.

One data directory holds the databases, files, bundles, the dependency store, and backups.

## 3. Data core

### Storage

- SQLite in WAL mode. One writer task and a pool of reader connections. All writes go through the writer, so the change feed has one order.
- Logs and jobs are in a separate SQLite file, so they do not slow down data writes.

### Schema and migrations

- Each package declares its collections in a TypeScript schema file: fields, types, relations, indexes, access rules, and FTS fields.
- The CLI compares the schema with the last migration and writes a new SQL migration file. Each migration has up and down steps. Migrations are append-only and are the source of truth.
- The server generates TypeScript types for the client from the migrations.
- A package owns only its own tables. It cannot add columns to core tables or to the tables of another package. To extend a core table (for example `users`), a package makes its own table with a foreign key.

### Access rules

- One rule for each operation: list/view, create, update, delete.
- A rule is an SQL expression that can use `@user`, `@row`, and `@request`.
- For list and subscribe, the server adds the rule to the `WHERE` clause.
- All values are bound parameters. The server never builds SQL text from a value.

### Auth

- Users are in a core table, with roles.
- Methods: password (argon2), OAuth2/OIDC, email OTP, TOTP MFA, superuser impersonation.
- Tokens: short-lived signed access tokens (ed25519) and refresh tokens that the server can revoke.

### FTS

- SQLite FTS5, in the same database and the same transaction as the data. The access rule and the text match are in one SQL query.
- FTS is behind an engine interface (index, remove, query with a rule filter), so a Tantivy engine can be added later.
- Collections mark fields for FTS in the schema. The migration generator makes the FTS table and its triggers, and their down steps.

### Other services

- **Files:** local disk or S3, signed URLs for protected files, thumbnails.
- **Email:** SMTP out through `lettre`, with templates.
- **Cron and jobs:** a persistent job table, retries, a time limit for each job.
- **Backups:** SQLite online backup, to local disk or S3.
- **Admin UI:** a One web app that the binary serves.

## 4. Sync protocol

### Transport

- One WebSocket for each client. It carries queries, changes, writes, and Yjs updates, multiplexed by channel.
- File upload and download use plain HTTP.
- Auth: the client sends its access token in the first message.

### Queries

- The client sends a structured query: one collection, a `where` expression tree, `orderBy`, `limit`, and a cursor. This matches TanStack DB on-demand sync (`loadSubset`).
- Joins and related rows stay on the client.
- The server converts the tree to SQL with bound values and adds the access rule.

### Subscriptions

- The server sends the matching rows, then keeps the query open.
- Each committed write has a sequence number.
- After a commit, the server finds the subscriptions on the changed collection. For each one, it checks the rule and the filter against the old row and the new row:

| Old row matches | New row matches | Event |
|---|---|---|
| no | yes | insert |
| yes | yes | update |
| yes | no | delete |

- For a query with `limit`: when a row leaves, the server sends the next row to fill the gap.

### Rules that read other tables

A rule can read other tables (for example, "the user is a member of this project"). A change to one of those tables can make rows in another collection visible or not visible.

- The server records which tables each rule reads.
- A change to one of those tables makes the server run each affected subscription again and send only the difference.

### Writes

- The client sends a batch of operations, with ids that the client makes, in one transaction.
- The TanStack DB adapter shows the change at once (optimistic). The server reply confirms or reverts it.

### Reconnect

- The client sends its last sequence number.
- The server sends the missed changes from a short change log. If the gap is older than the log, the server sends a new snapshot.

### Yjs

- A Rust Yjs server (`yrs`) in the core.
- Document state is stored in SQLite.
- Access rules apply to each document.
- Awareness (cursors, presence) goes over the same WebSocket.

### Later

- An offline write queue in the client adapter.

## 5. JS runtime

### Runtime pool

- A pool of QuickJS-ng runtimes, about one for each CPU core. Each runtime loads the server code of all packages as ES modules.
- Async through `rquickjs` with tokio. Each Rust primitive returns a Promise.
- Each call has a time limit, enforced by the QuickJS interrupt handler.
- Each runtime has a memory limit. A runtime that hits it is recreated.
- JS memory is not shared between runtimes. Shared state goes in SQLite or in the KV primitive.
- On install, upgrade, or uninstall: the server builds a new pool, sends new calls to it, and drops the old pool when its calls finish. No restart.

### Package server code

- The build pipeline bundles each package's server code into one ES module. The runtime does no npm resolution.
- Globals: the WinterTC minimum common API (`fetch`, `URL`, `TextEncoder`/`TextDecoder`, `crypto.getRandomValues`, `crypto.subtle`, timers, `Request`/`Response`, `AbortController`). No Node APIs.

### Extension points

- **Record hooks:** before and after create, update, and delete.
  - A "before" hook runs inside the write transaction. It can change or reject the write. It holds the single writer, so it has a short time limit (default 100 ms).
  - Slow work goes in an "after" hook or a job.
- **Routes:** HTTP handlers under `/api/<package>/`, with the caller's auth.
- **Jobs and cron:** declared in the manifest. Persistent, with retries.
- **Registries:** the core declares named extension points (search sources, quota, offboard, audit, OAuth scopes). Packages implement them. The core never names a package.
- **Listeners:** a package can ask for a TCP/TLS port (for example IMAP on 993). Rust accepts the connection, does TLS, and splits lines or frames. JS handles each command.

### Primitives

- **Database:** the same query shape as the client, raw SQL with bound values, batches, transactions.
- **FTS, files, email, KV, Yjs documents.**
- **MIME** (`mail-parser`, `mail-builder`), **images**, **document parsing** (a Rust port of omnidoc).

### Logging and tests

- A `log` API that writes structured logs and sends warnings and errors to Sentry.
- A test harness that starts the server in-process with a temporary database, so a package can test its hooks and routes.

## 6. Package system

### Manifest

A TypeScript default export.

- Required: `name`, `version`, `description`.
- Optional: schema, client routes, nav, settings screens, help topics, server entry (hooks, routes, jobs, registries, listeners), `peerVersions`.

### Sources

All in Rust, with no npm or git CLI.

- **npm:** read the registry metadata, pick a version by semver, download the tarball, check its `sha512` integrity. Private registries use a token.
- **git:** clone a tag with `gix`. Private repos use a token or an SSH key.
- **Local path:** for development, with file watch and rebuild.

### Dependencies

- A package's own npm dependencies are resolved in Rust into a content-addressed store on disk. The build pipeline reads from this store.
- `peerVersions` ranges (on Ferrobase and on other packages) are checked by a solver (`pubgrub` crate) before any change.

### Install or upgrade

1. Download and resolve.
2. Check the manifest and the version ranges.
3. Back up the database.
4. Run the migrations in one transaction.
5. Build the web and native bundles.
6. Start a new JS runtime pool and send calls to it.
7. Publish the native OTA update.

If a step from 1 to 5 fails, users see no change: the migration transaction rolls back, and the old bundles and pool stay in use.

### Downgrade

Run the down steps of each migration after the target version, in reverse order. Data in a dropped column is lost. The backup from step 3 permits recovery.

### Uninstall

1. Back up the database.
2. In one transaction, drop each object that the package owns (tables, indexes, FTS tables, triggers), from the server's record of the package schema.
3. In the same transaction, remove core rows that point to the package's rows (audit log, search index, files, jobs, Yjs documents).
4. Rebuild the bundles and the JS runtime pool.

Uninstall does not replay the down steps, because a drop of the owned objects is more reliable.

## 7. Build pipeline and OTA

### Inputs

The Ferrobase client shell, the client code of the installed packages, and the dependency store.

### Steps

1. Generate the route tree and the package registry from the manifests.
2. Bundle with Rolldown (Rust crate), with Oxc for TS/JSX transforms and minify.
3. Resolve platform files (`.web`, `.native`, `.ios`, `.android`).
4. Run React Compiler: `@babel/standalone` with `babel-plugin-react-compiler`, in QuickJS, on package and app source only (not on dependencies). Replace this with a Rust port when one is ready.
5. Strip Flow from `react-native` (the method comes from the spike).
6. Hash and copy assets (images, fonts).
7. Compile native bundles to Hermes bytecode.
8. Output a web SPA with code splitting, and one native bundle each for iOS and Android.

A cache keyed on the content hash of each module transform makes a rebuild do only the changed modules.

### Port of One's build

One's build plugins are TypeScript Vite plugins that call Rolldown and Oxc. Ferrobase ports their logic (routes, platform resolution, env, assets) to Rust. Rolldown's Rust API is not stable, so Ferrobase pins one Rolldown version and updates on purpose. Each One release must be checked for plugin changes.

### Hermes bytecode

Hermes bytecode is a firm requirement.

- The Hermes compiler is built from source (through the `cmake` crate) and linked into the binary through FFI.
- The bytecode version must match the Hermes runtime in the app binary exactly. A mismatch makes the app fail at start.
- The server selects the compiler by the runtime version of the target app binary. To support more than one app version at the same time, the binary links more than one Hermes compiler version.
- Plain JS output is the fallback only if the FFI build fails in the spike.

### OTA

- Format: One.Updates.
- **Runtime version:** a fingerprint of the native modules in the app binary. A JS update goes only to binaries with the same fingerprint.
- If a package needs a native module that the binary does not have, the server does not publish the update. The admin UI shows that a new app-store binary is necessary.
- Channels (production, staging).
- The last N updates are kept for rollback.
- Each update manifest is signed (ed25519). The app holds the public key.

### Out of scope

Building the native app binary (Xcode, Gradle).

## 8. Errors and operations

### Errors

- Each install, upgrade, downgrade, and uninstall step logs its result. A failure leaves the last good state.
- A JS call that hits its time or memory limit returns an error to the caller. The log entry has the package name.
- A build failure keeps the old bundles. The admin UI shows the build log.

### Operations

- One binary and one data directory.
- Structured logs to stderr and to SQLite.
- Sentry for warnings and errors.
- A health endpoint and Prometheus metrics.

## 9. Testing

- Rust unit and integration tests in each sub-project.
- A protocol test suite that runs the TanStack DB adapter against a real server.
- An example app with two packages. It is the end-to-end test for install, upgrade, downgrade, uninstall, build, and OTA.

## 10. Sub-projects

Each sub-project gets its own spec, plan, and build.

| # | Sub-project | Depends on |
|---|---|---|
| 0 | Spike (code that is discarded) | none |
| 1 | Data core, with FTS5 | none |
| 2 | Sync protocol, client adapter, Yjs | 1 |
| 3 | JS runtime and primitives | 1 |
| 4 | Package system | 1, 3 |
| 5 | Build pipeline and OTA | 0; 4 for the rebuild trigger only |
| 6 | Heavy primitives (MIME, images, omnidoc port), and the Tantivy engine if necessary | 3 |

Sub-project 5 can start after the spike and run in parallel with 1 to 4.

### Spike (sub-project 0)

A Rust binary that builds a small One app with no Node. It must answer these questions:

1. Can the Rolldown and Oxc crates, with a minimal port of One's plugins, build a working web SPA?
2. Can they build a native bundle that runs in a real app? How is Flow in `react-native` stripped without Babel?
3. Does the Hermes compiler build from source and link through FFI? Does its bytecode run in an app built with the same React Native version? What is the state of Hermes V1 / Static Hermes?
4. How long does React Compiler through `@babel/standalone` in QuickJS take for an app of tinycld's size, cold and with the cache?
5. Is a Rust port of React Compiler available?
6. What is the binary size, and the start time?

If question 1, 2, or 3 fails, this design changes before sub-project 5 starts.
