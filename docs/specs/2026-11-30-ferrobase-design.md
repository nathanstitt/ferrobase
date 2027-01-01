# Ferrobase: overall design

Date: 2026-11-30
Status: draft for review (revised after the design interview and after the spike, both 2026-11-30)

Spike results: `spike/answers/SUMMARY.md` on the branch `spike`. Each statement below that the spike proved or changed has "(spike Qn)".

## 1. Goal

Ferrobase is a general server framework for apps that run on web and native from one codebase. It is one Rust binary, like PocketBase or TrailBase, but it also builds and hosts the app's JS bundles, so a native app can update itself from a URL that the server hosts.

The first users are new (greenfield) apps of the same kind as tinycld. tinycld does not have to move to Ferrobase.

### Guiding principles

- **One download.** One binary gives everything: server, build pipeline, CLI, docs, test server.
- **Friendly for AI agents.** A coding agent can build an app or a package, and an agent can operate an instance, with no human-only step. See section 9.
- **Zero-downtime restarts.** A binary upgrade or restart does not refuse connections. See section 8.
- **Styling.** The core does not depend on a styling system. The build supports Tailwind with uniwind through an adapter; another styling library needs its own adapter.

### Fixed decisions

| Topic | Decision |
|---|---|
| License | MIT |
| Language | Rust only, 1.98 or later (the floor comes from `mail-parser`; Rolldown needs 1.97). No Node, Deno, or Bun at build time or at run time. JavaScript that a build needs runs in QuickJS. Node is permitted only as a test tool of the app project (Playwright) |
| Deployment | One binary, self-hosted, SQLite, one instance for each org |
| Targets | Linux x64 and arm64, macOS arm64. No Windows |
| Client framework | One (onestack.dev), SPA only. No server-side rendering |
| Data to client | Query subscriptions over the Ferrobase protocol, with a TanStack DB adapter |
| Client protocol | Ferrobase's own protocol. No PocketBase compatibility |
| Transport | One WebSocket for each client for all realtime traffic, including Yjs |
| Server logic | TypeScript on QuickJS-ng (through `rquickjs`). Heavy work is in Rust primitives |
| Packages | Installable at run time, from npm and git. Full trust |
| Schema | TypeScript schema; the CLI generates SQL migrations with full down steps |
| Access rules | An expression tree (the same as queries), not raw SQL |
| FTS | SQLite FTS5 behind an engine interface, so Tantivy can be added later |
| Collaboration | Yjs, served by `yrs` in the core |
| Native OTA | One.Updates wire format with Ferrobase changes to One's native launcher, Hermes bytecode |
| Styling | Tailwind v4 with uniwind. Tailwind's compile step is the Rust `tailwind` crate; uniwind's build code runs in QuickJS |
| Native e2e | Maestro |
| Administration | An admin REST API, a CLI, and MCP. No admin UI in the core |
| Base | Ferrobase's own code. TrailBase is a reference only (it is OSL-3.0, and its JS runtime is WASM with no long-lived state) |

### Rejected options and why

- **`deno_runtime` / `deno_core`:** Deno's team joined Cloudflare (2026-10-09). Runtime development stops about 2027-10, and `rusty_v8` merges into `workerd`.
- **Node or Bun child process:** the project must be Rust only.
- **Basing on TrailBase:** OSL-3.0 makes the framework copyleft; its runtime cannot hold long-lived connections or state; its library API is not semver-versioned.
- **Zero (Rocicorp):** it needs Postgres.
- **SSR:** QuickJS has no JIT, so React server rendering is slow. SSR for some public routes can come later.
- **Raw SQL access rules:** the server must also evaluate a rule in memory against an old and a new row. One expression tree compiles to SQL and to an in-memory check, and gives the list of tables that the rule reads.
- **`@babel/standalone` in QuickJS for React Compiler:** `oxc_react_compiler` is a Rust crate. One's native build already uses Oxc with no Babel.
- **Signed OTA manifests:** one store binary serves all orgs, so no org key can be in the binary. Trust is TLS to the server that the user typed, plus asset hashes.
- **More than one Hermes compiler:** one compiler version is in each Ferrobase version, and the app store version of the app moves in step with it. The spike proved that two versions can be embedded as helper executables (Q3), but it is not necessary.
- **Plain JS for a phone with another bytecode version:** it works, but such a phone gets "update the app".
- **Tailwind's official compiler in QuickJS:** it works and is byte-identical to Node (spike Q5), but the Rust `tailwind` crate is also byte-identical and 15 times faster.
- **NativeWind:** it needs a Babel transform of each component file, which is expensive with no Node. Not tested.
- **Detox and Appium:** not compared. Maestro passed all checks and needs no Node and no special app binary (spike Q8).
- **One's Rust transforms as crates:** One's native transforms are TypeScript, not Rust (spike Q2).
- **An admin UI in the core:** the admin API covers each operation, and the app shell supplies screens for human admins.
- **Playwright on QuickJS:** the Playwright driver is a Node program in all language versions.

## 2. App model

- An **app** is a shell, like tinycld. Packages are installed onto it. An app is one project repo: the shell configuration, the base package set, and the native binary project.
- Ferrobase supplies the client shell. The app project configures it.
- Each instance serves one app. An instance serves one org, or, in shard mode (sub-project 9), many orgs in one process. Each org of a shard has its own data directory, databases, settings, JS packages, runtime pools, caches, sync state, job queues and locks. One org never sees the data, memory or state of another org. All orgs of a shard use the same binary: no org has its own Rust code. Orgs of one shard can have different server JS (Q7), with four conditions: a shard serves one app directory, and orgs differ only by their operator packages; a shard never builds, and each org opens with a build that the supervisor made with `ferrobase build --data` (orgs with equal inputs share one build); a package operation from inside an org is refused (`package_ops_supervised`), and the supervisor runs it offline; each org's pool has small fixed sizes.
- **One store binary for each app**, used by all orgs. The user types the server URL. The binary has a fixed native-module set.
- The store binary ships the bundle of the app's base package set. If the server's bundle id is the same (section 7), the app opens immediately with no download.
- The app connects to one server at a time. To change servers, the app changes bundles.

### Version skew

- The protocol carries the bundle id and the schema version.
- After an upgrade, the server refuses an old client. A web tab gets "reload". A native app gets the new bundle.
- A native binary whose fingerprint cannot take the new bundle gets "update the app from the store".

## 3. Architecture

One binary contains these parts:

1. **Data core:** SQLite, collections, migrations, access rules, auth, FTS, files, email, push notifications, backups.
2. **Sync:** the WebSocket protocol, query subscriptions, writes, RPC, channels, and the Yjs server.
3. **JS runtime:** a pool of QuickJS-ng runtimes that run package server code, with jobs and cron.
4. **Rust primitives** that JS calls: database, FTS, files, email, push, KV, Yjs documents, MIME, images, document parsing, TLS listeners.
5. **Package system:** install, upgrade, downgrade, uninstall, seed.
6. **Build pipeline:** Rolldown and Oxc crates, with One's build logic in Rust.
7. **Bundle hosting:** the web SPA and native OTA updates.
8. **Admin interface:** REST API, CLI, MCP, built-in docs.
9. **Dev and test tools:** dev mode, dev TLS, test server.

One data directory holds the databases, files, bundles, the dependency store, the Hermes compiler helpers, and backups.

## 4. Data core

### Storage

- SQLite in WAL mode. One writer task and a pool of reader connections. All writes go through the writer, so the change feed has one order.
- The writer does not wait for the disk at each commit (`synchronous = NORMAL`). A commit survives a crash of the server process. A power loss can lose the last commits. After a stop that was not clean the server writes a new database id, and each client takes snapshots (part 3a; the 3a spec, section 8.10).
- Logs are in a separate SQLite file, so they do not slow down data writes. The job table is in the main database, so that an enqueue is part of the transaction of its write (part 3a).

### Row ids

The spec is `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`, sections 4a to 4e.

- The `id` of every row, and so every user id, is a ULID: 26 characters of Crockford base 32 in upper case, the first one `0` to `7` (`^[0-7][0-9A-HJKMNP-TV-Z]{25}$`): 48 bits of time in milliseconds, then 80 random bits.
- The client makes the id: `newId()` of `@ferrobase/client`. Inside one millisecond it raises the random part by one, so the ids of one client sort in the order of creation. The server makes no id for a client's write: the write brings its own id. Server code makes an id with `newId()` of `ferrobase:server`, in the same form (part 3a).
- The server refuses another text: an insert gets `invalid_row` ("the id must be a ULID (26 characters, upper case)"), a `hello` gets `invalid_message`. A lower-case ULID is refused. An update or a delete of a row that exists is not checked again; a literal in a filter or a rule and the SQL of a migration are not checked. A relation value needs no check: its foreign key needs a row whose id passed the check.
- The storage does not change: `"id" TEXT PRIMARY KEY`, relation fields `TEXT`.
- Ids sort by creation time. An id shows its creation time to each user who sees the id: a client that gets the id of a row that it cannot read (see "Reconnect") can learn when that row was made.

### Schema and migrations

Part 1a built this section; its spec is `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`.

- Each package declares its collections in `packages/<package>/schema.ts`: fields, types, relations, indexes and access rules. Field rules came in part 1b; FTS fields come in part 1d.
- The schema builder is real code at `@ferrobase/client/schema`, not a virtual module. The app, `tsc` and the server read the same file.
- The server bundles `schema.ts` and evaluates it in a pure QuickJS context, with no clock, random source or I/O. Rust validates the compiled JSON and uses only that.
- The table of a collection is `<package>_<collection>`, and every table is `STRICT`. A core table has no prefix, for example `users`.
- An `int` is a JavaScript safe integer (±(2^53 − 1)) and a `date` is in the range of a JavaScript `Date` (±8.64 × 10^15 ms). The table's `CHECK`, the server's write check, the client's check and the check of a default use the same ranges, so a change between `int` and `date` is a cast.
- A client addresses a collection as `<package>/<collection>`, or `<collection>` for a core collection.
- `ferrobase migrate generate` reads the current shape and the wanted shape from SQLite and writes the next migration. Migrations are append-only and are the source of truth for the database. There is no snapshot file.
- The generator never prompts. A change that is ambiguous or loses data needs a decision flag (`--rename`, `--allow-drop`, `--backfill`, `--allow-cast`, `--allow-lossy`); without it, the command writes nothing and exits with code 3.
- When SQLite `ALTER` cannot do a change, the generator writes the table-rebuild sequence.
- A migration is SQL with up and down steps. All pending migrations of a start run in one transaction, with foreign keys off and a `foreign_key_check` before the commit.
- The server stores a SHA-256 checksum of each applied migration file and refuses to start when an applied file changed, is gone, or a new file sorts before it.
- After the migrations, the server compares the tables with the schema and refuses to start when they disagree.
- A cascaded delete and a `setNull` update reach subscribers as normal changes in the same commit.
- A `setNull` relation with `drain: true` is the one exception: a delete of a row that more rows point to than `writes.drainChunkRows` (1000) is accepted and answered, then the server nulls the rows in separate commits of at most that number of rows, and deletes the row in the last commit. The delete is then not one transaction (README, "A delete that nulls very many rows: `drain`").
- Client types are inferred from the TypeScript schema directly. There are no generated type files for the client. Server code has one generated declaration file, `<app>/server/ferrobase-env.d.ts`, which lists the app's schemas, with a companion module of field references for filters; the row types are still inferred (part 3a).
- A package owns only its own tables. The runner refuses a package migration that changes a core table. To extend a core table (for example `users`), a package makes its own table with a foreign key.
- A package can reference (foreign key) core tables and its own tables. References to the tables of packages in its `peerVersions` wait for sub-project 4.
- The TypeScript data step of a migration is built (part 3b): a `.data.ts` file beside the SQL file, run inside the migration transaction (`docs/specs/2026-12-06-js-runtime-3-design.md`, section 22, ruling 2). The guard that rejects DDL outside a migration is built in part 3a (the authorizer of raw SQL).

### Access rules

Part 1b built this section; its spec is `docs/specs/2026-12-01-data-core-1b-rules-design.md`.

- One row rule for each operation: read (list, view and subscribe), create, update, delete. A missing rule denies.
- A rule is an expression tree, the same form as a query filter. It reads the row, `user.id`, `user.role` (read at `hello`, kept for the connection), literals and `inList` (at most 100 values). Part 1c added `session.mfa` and `session.kind` (`{"_session": "mfa"}`); it dropped `@request`, which they replace.
- `exists(other, ...)` reads another collection of the same package or a core collection: equalities joined by `and`, at most 8, and at most 4 `exists` in a rule. `exists` across packages waits for sub-project 4; `exists` inside `exists` and conditions other than equalities wait for a later part.
- **Field rules:** a field can have a read rule (a user who fails it gets the row without the field) and a write rule (checked when a write changes the field). A field rule reads only the user and the row, and cannot name a field that has a read rule. A unique index cannot hold a field with a read rule. A client filter sees a hidden field as null.
- The server compiles a rule to SQL (snapshots, and write checks with `exists`, as an `EXISTS` subquery) and to an in-memory check (change events and write checks without `exists`).
- A subscription to a collection whose read rule has `exists` is recomputed by query after each commit that changes the collection or one of its dependencies, and holds at most 10 000 rows (`too_many_rows`). Incremental maintenance waits for a later part.
- Operators are limited to those that give the same result in SQLite and in the in-memory check. Differential tests compare the two.
- All values are bound parameters. The server never builds SQL text from a value.

### Validation

- The server validates each record-API write against the schema, in this order: the row rule, the field write rules, the types and required fields, then the hook. A field write rule passes a field whose value is unchanged, so a client can send back a row that it read.
- A `guard` hook (part 3a) runs before the transaction of the write, and so before the row rule.

### Change capture

- The SQLite preupdate hook on the writer connection captures each change, with the old and the new row. Raw SQL writes are captured too, so they feed subscriptions and FTS.

### Auth

Part 1c built this section; its spec is `docs/specs/2026-12-10-auth-1c-design.md`, and the crate is `ferrobase-auth`.

- Users are in the core table `users`, with a role (`user.role`), the flag `superuser`, `disabled`, an email and an optional username. The secrets (password hashes, sessions, TOTP, tokens, keys) are in 18 private tables, which server code and rules cannot read or write. The last enabled superuser cannot be removed (a trigger, on each write path).
- Methods: a password (Argon2id, 19 MiB, at most `auth.hashConcurrency` hashes at a time), an email OTP code, and a provider: a generic OIDC issuer (Google, Microsoft with one tenant, Apple) and GitHub. A provider links by (issuer, subject) only and never makes a user. TOTP with recovery codes is the second factor; the org setting `requireMfa` makes it necessary. Superuser impersonation, with a record of each commit.
- Tokens: access tokens of 10 minutes (EdDSA JWT) and refresh tokens that change at each use; a reuse ends the session. On web the refresh token is an HttpOnly `__Host-` cookie; on native it is in the OS key store through `react-native-keychain`.
- The WebSocket `hello` carries an access token or an API token; a `hello` with no token is refused. A client renews its token over the open socket with a `token` frame. The end of a session (a sign-out, a disable, a delete, a reset, a reuse) closes its sockets with 4003, and a change of the role or of the session's MFA closes them with 4004.
- Flows: invite, first-run setup, password reset, email verification, email change. Mails go through the `Mailer` interface; in 1c the mailer captures them to a file (SMTP is part 1e).
- Personal API tokens with scopes. Rules read `session.mfa` and `session.kind`.
- Rate limits on auth endpoints, in memory, by account, client address and target address; the second-factor counter is in the database.
- First-run setup uses a one-time token that the server prints to stderr. `ferrobase auth` changes users, sessions, keys and settings, also while the server runs, through the control socket of the data directory.
- The master key seals each secret at rest; `rotate-master-key` runs while the server runs.
- Later: passkeys, the OAuth-provider role, SMTP (part 1e), and a superuser bypass of the rules (sub-project 7).

### FTS

Built (part 1d, `docs/specs/2026-12-07-data-core-1d-fts-design.md`).

- SQLite FTS5, in the same database and the same transaction as the data. The access rule, the filter and the text match are in one SQL query. Triggers keep the index equal to the rows for every write, also raw SQL.
- FTS is behind the engine interface `SearchEngine` (`ferrobase_data::search`): `objects` (the SQL objects of an index), `names` (the names and the fill, check and drop statements), `index` (for an engine that does not use triggers; FTS5 does nothing there), `condition` (the match for all rows or for given ids) and `snippet`. Only the file of the FTS5 engine knows the words of FTS5, so a Tantivy engine can be added later.
- A collection declares `search` in its schema: its text fields (no field with a read rule), the analyzer (`words`, `english` or `trigram`) and a prefix index. The migration generator makes the FTS table, the system column `_doc` and the triggers, fills the index in the migration, and writes the down steps. `ferrobase data reindex` checks and repairs an index.
- No relevance rank: `bm25` reads counts over rows that the user cannot read. A search is ordered by fields, and each answer has a budget of 5 000 000 operations (`too_many_rows` with the limit `search`).

### Other services

- **Files:** local disk or S3, signed URLs for protected files, thumbnails. Files are content-addressed and immutable. The local disk and the signed URLs are built (part 1e-2); the S3 store and the thumbnails are built (part 1e-5); the design is in section 6 of `docs/specs/2026-12-12-services-1e-design.md`.
- **Email:** SMTP out through `lettre`, with templates. Built in part 1e-3; the design is in section 7 of `docs/specs/2026-12-12-services-1e-design.md`.
- **Push notifications:** APNs and FCM from Rust, with a core device-token table.
- **Cron and jobs:** a persistent job table, retries, a time limit for each job. They are built in sub-project 3: jobs in part 3a, cron in part 3b.
- **Backups:** SQLite online backup, to local disk or S3. The backup before a migration is database-only. Scheduled backups include files and Yjs data.
- **TLS:** built-in ACME for HTTPS and for listener certificates.
- **Configuration:** a TOML file and env, with one key for each setting (spec `docs/specs/2026-12-12-services-1e-design.md`, section 5).
- **Secrets:** in the database, encrypted with a key from env (spec `docs/specs/2026-12-12-services-1e-design.md`, section 5.5).

## 5. Sync protocol

### Transport

- One WebSocket for each client. It carries queries, changes, writes, RPC, channels, and Yjs updates, multiplexed by channel.
- File upload and download use plain HTTP.
- Auth: the client sends its access token (or an API token) in the first message, `hello.token` (part 1c). `ready` names the user and the session (`ready.user`, `ready.auth`). A `token` frame renews the token on an open socket. The close codes are 4002 (the token is not valid: refresh and connect again), 4003 (the session ended) and 4004 (the role or the session's MFA changed: connect again). The bundle id and the schema version in the first message wait for a later part.
- The first message also carries the protocol version. A server serves one version (now 6) and refuses another version with a stable error code (`unsupported_protocol`, part 2a).

### Queries

- The client sends a structured query: one collection, a `where` expression tree, `orderBy`, `limit`, `offset`, and a cursor. This matches TanStack DB on-demand sync (`loadSubset`).
- Ordered and limited queries are built (part 2a): `orderBy` on up to 3 fields and `limit` up to 1000. The server serves an ordered query as a window: every matching row from the start of the order up to a fixed end value of the first order field. The adapter folds a cursor and an `offset` into this form.
- Related rows are built (part 2b-2, revised by the keys spec of 2026-12-04, Part B), with the pbtsdb names `fetchRelations` and `alwaysFetchRelations`: forward relations and back-relations (`x_via_y`), to a depth of 3. The client owns the membership: it files the link values of the rows that it holds into key sets and keeps the related rows live through key subscriptions (a `sub` with `keys`, changed by `keys` frames and answered by `keyed`), one for each target collection, field and set of paths. The server keeps no membership. `expand` on a `sub` is only a prefetch: the server sends the related rows of an answer's rows (`expanded`), under each collection's own read rule and field rules, at most 1000 children of one parent, and forgets them. The adapter files each row into its own TanStack DB collection, and the lazy loads of a join or an include go to the same key subscriptions, with no limit of 100 keys. A subscription with `expand` resumes with a delta, as any other.
- Counts and aggregates are a separate live aggregate query (part 2b-1, built): count, sum, avg, min and max; one collection; a `where`; at most 2 `groupBy` fields. The read rule applies, and a field that has a read rule cannot be aggregated. The result is a small live collection. The server runs a dirty aggregate again at most once every 250 ms, so a count can lag a list for a moment.
- The protocol version is 6: a `where` and a rule are JSON in the spelling of Hasura (`{"owner": {"_eq": {"_user": "id"}}}`), see the 2b revised spec, section 5; version 4 adds key subscriptions (sections 8 and 9 of that spec); version 5 reads a `where` with three values for null; version 6 adds search (part 1d), `ready.time` (part 2c), and the token of `hello`, `ready.user`, `ready.auth`, the `token` frame and the close codes 4002 to 4004 (part 1c). No release spoke 6 before these parts, so they share the one number (ruling R-a of part 1c). The compiled schema's `formatVersion` is 5 for the same reason: `search` (1d), and `_in` with a user value first and `{"_session": …}` (1c).
- Full-text search is built (part 1d): a `sub` can have `search` (a text, and optional `prefix`, `fields` and `snippets`) beside its `where`, `orderBy` and `limit`; the answer has the matching rows that the user may read, live, with no rank and no count.
- The server converts the tree to SQL with bound values and adds the access rules, also for expanded rows.
- Owner note (2026-12-01): a client can request related rows, as `expand` does in PocketBase and pbtsdb. The adapter copies each expanded row into its own TanStack DB collection, as pbtsdb does. The server applies the access rules to the expanded rows too. (Part 2b-2 built this: see the related-rows item above.)
- Owner note (2026-12-01): support counts and aggregates if possible. Find what TanStack DB supports. (Part 2b-1 built the live aggregate query above.)

### Subscriptions

- The server sends the matching rows, then keeps the query open.
- Each committed write has a sequence number. Each row has a version.
- After a commit, the server finds the subscriptions on the changed collection. For each one, it checks the rule and the filter in memory against the old row and the new row:

| Old row matches | New row matches | Event |
|---|---|---|
| no | yes | insert |
| yes | yes | update |
| yes | no | delete |

- Field read rules apply to each event.
- The server sends no fill row when a row leaves a window. TanStack DB holds each served page as a range up to an end value, and it loads the next page and repairs a window by itself. A window that dropped or added rows by count would leave a hole in such a range (part 2a).

### Rules that read other tables

A rule can read other tables (for example, "the user is a member of this project"). A change to one of those tables can make rows in another collection visible or not visible.

- The expression tree gives the tables that each rule reads.
- A change to one of those tables makes the server run each affected subscription again and send only the difference.

### Writes

- The client sends a batch of operations, with ids that the client makes (ULIDs, see "Row ids"), in one transaction.
- Each batch carries a write key that the client makes. The server stores the key with the commit, in the same transaction, for 7 days by default. A batch that the client sends again with the same key is not applied again: the answer is the stored one (part 2a).
- The TanStack DB adapter shows the change at once (optimistic).
- The server reply carries the commit sequence number. The adapter drops the optimistic state when the stream reaches that number. A rejected write reverts.

### RPC and channels

- **RPC:** a client calls a package server function over the WebSocket. A reply to a call that wrote data carries the commit sequence number.
- **Channels:** a package defines named channels. The server code publishes; a subscribe is checked against a rule.

### Reconnect

- There is no change log. The client keeps one number for each subscription: the last commit sequence number that it applied. After a reconnect it sends that number (part 2a).
- Each row has a system column `_seq`: the number of the commit that last changed it. A delete leaves a tombstone (the collection, the id and the number; no field). The trim removes old tombstones and raises the horizon: the number below which a reconnect is not complete.
- The server answers with a delta (the rows changed after the number, and deletes) when the session is the same (database, schema, user and role), the number is at or above the horizon and not above the current number, the read rule of the collection has no `exists`, and the delta has at most 10 000 entries. Else it sends a full snapshot. A subscription with `expand` and a key subscription also resume with a delta (keys spec, section 12).
- Owner note (2026-12-01): Ferrobase can also send the change events that a client missed during a disconnect. Examine this during planning and propose strategies. (Part 2a sends the missed changes as a delta of the current state. A replay of the events themselves is not built.)
- The accepted cost: the server cannot know which rows the client held, so the delta has a delete for each row that changed and does not match now, and for each row that was deleted. A client can learn that a row with such an id exists or existed; no field is sent.

### Yjs

- A Rust Yjs server (`yrs`) in the core.
- A Yjs document is a field type on a collection. Access is the row's rule.
- Storage in SQLite: an update log with compaction.
- The server extracts text from a document for FTS.
- Awareness (cursors, presence) goes over the same WebSocket.

### Perhaps Later

- An offline write queue in the client adapter, with local persistence. Part 2c built it (`docs/specs/2026-12-07-sync-2c-offline-design.md`). It does not use `@tanstack/offline-transactions` (section 4 of that spec). Each entry of the queue keeps the write key of part 2a, so a write that is sent again is applied one time.
- Owner note (2026-12-01): examine the offline write queue during planning. If it is easy to do, build it. (Part 2c built it: PR #21.)

## 6. JS runtime

### Runtime pool

- A pool of QuickJS-ng runtimes. Each runtime loads the server code of all packages as ES modules. Until sub-project 4 there is one directory of server code, `<app>/server/`, treated as one package (part 3a).
- Async through `rquickjs` with tokio. Each Rust primitive returns a Promise. There are two kinds of runtime (part 3a; the 3a spec, sections 7.3 and 7.8). Write runtimes run the hooks of one write at a time. Each other call (an `after` hook, a job) gets its own runtime, and many such runtimes take turns on a shared thread.
- Each call has a time limit, enforced by the QuickJS interrupt handler.
- Each runtime has a memory limit. A write runtime that hits it is recreated; the runtime of one call on a shared thread is dropped with its call.
- JS memory is not shared between runtimes. Shared state goes in SQLite or in the KV primitive.
- On install, upgrade, or uninstall: the server builds a new pool, sends new calls to it, and drops the old pool when its calls finish. No restart.

### Package server code

- The build pipeline bundles each package's server code into one ES module. A package can use npm modules that are pure JavaScript (sub-project 3 confirmed this).
- Owner note (2026-12-01): a package should be able to load npm modules. If this is too difficult, a package can have no dependencies. (Sub-project 3 made pure JavaScript npm modules work.)
- `ferrobase build` writes the server bundle into the build output, under the same build id as the web build, and `serve --prebuilt` loads it from there (part 3a; part 5a wrote and loaded the web output only).
- Globals: a subset of the WinterTC minimum common API (the owner accepted the subset on 2026-12-12): `fetch`, `Request`, `Response`, `Headers`, `ReadableStream`, `Blob`, `URL`, `URLSearchParams`, `AbortController`, `AbortSignal`, `Event`, `EventTarget`, `DOMException`, `TextEncoder`/`TextDecoder`, timers, `structuredClone`, `atob`, `btoa`, `crypto.getRandomValues` and `crypto.subtle` (digests, HMAC, AES-GCM and Ed25519 only). `WritableStream`, `TransformStream` and `CompressionStream` are there too (2026-12-25). Not built, and each one an addition later: byte streams, `DecompressionStream`, `FormData`, `File`, `WebSocket`, `EventSource`, `navigator`, `performance`, and the `crypto.subtle` algorithms RSA and ECDSA. No Node APIs. The globals are built in part 3b (the list and its details: `docs/specs/2026-12-06-js-runtime-3-design.md`, section 22, rulings 15 and 16). `fetch` and the timers always throw while a transaction is open.
- A server dependency that needs Node built-ins or native addons does not work: the build gives a clear error. A dependency that has an install script and no native addon gets a build warning; the build runs no install script. There are no Node polyfills.

### Extension points

- **Record hooks:** before and after create, update, and delete.
  - A "before" hook runs inside the write transaction. It can change or reject the write. It holds the single writer, so it has a short time limit (default 100 ms).
  - Slow work goes in an "after" hook or a job.
  - A write made inside a hook fires hooks too, with a depth limit of 8.
  - A batch runs hooks for each record under a time limit for each record (default 100 ms) and a larger limit for all hooks of the transaction (default 5 s).
  - A hook rejects a write with `reject(code, message, { field })`; the client gets the code `rejected`. A plain throw is a server error: the client gets no detail, and the full error goes to the log. The thin slice's code `hook_rejected` is removed (part 3a).
- **Routes:** HTTP handlers under `/api/<package>/`, with the caller's auth.
- **RPC functions and channels:** see section 5.
- **Jobs and cron:** registered by calls while the server entry loads, as hooks and routes are; not declared in the manifest. Persistent, with retries.
- **Registries:** the core declares named extension points (search sources, quota, offboard, audit, OAuth scopes). Packages implement them. The core never names a package. Part 3c builds the mechanism: the binary gives the catalogue, with the registries of each Rust package of the server. Each named registry comes with its core consumer.
  - **Audit** (`docs/specs/2026-12-22-audit-core-design.md`): the first product registry. A package registers a collection of its own and the fields to record: JS with `registries.provide('ferrobase.audit', …)`, Rust with `PackageDecl.audit`. Each change of a record of that collection writes one row of the core collection `audit` in the same transaction: the time, the operation, the record, the actor and the old and new values of the registered fields. A user reads the rows of a record while that user can read the record; a superuser reads all rows. Clients read the rows through sync and aggregates. A core timer trims old rows.
- **Listeners:** a package can ask for a TCP/TLS port (for example IMAP on 993). Rust accepts the connection, does TLS, and splits the bytes into frames. JS handles each frame. Part 3c-2 builds the plain listeners on loopback (`docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, sections 8 and 18); the TLS listeners (3c-3) are not built.
  - Rust splits the bytes into frames of three forms: a line, a count of bytes, or the lines up to a terminator line.
  - Each frame is one call on a shared thread. The state of a connection is JSON that Rust keeps and gives to each call (part 3c).
  - At a swap, an idle connection of the old generation closes at once, and a busy one when its call ends (the call limit, 10 s). Clients reconnect.

### Primitives

- **Database:** the same query shape as the client, with the same builder functions for a filter (`eq`, `and`, `isNull`), raw SQL with bound values, batches, transactions.
  - Raw SQL writes skip record hooks and validation. They feed subscriptions and FTS.
- **FTS, files, email, push, KV, Yjs documents.**
- **MIME** (`mail-parser`, `mail-builder`), **images**, **document parsing** (a Rust port of omnidoc).

### Logging, debugging, and tests

- A `log` API that writes structured logs and sends warnings and errors to Sentry. Part 3a writes `tracing` events to stderr; Sentry and the log table in SQLite are built in part 1e-4 (spec `docs/specs/2026-12-12-services-1e-design.md`, section 8).
- Logs show source-mapped stack traces. There is no debugger in v1.
- A test harness that starts the server as a child process of the test (`ferrobase test-server`), with a temporary database, so a package can test its hooks and routes. The server is a Rust binary, and no Node add-on is allowed, so it cannot run in the process of Node (part 3b, ruling 25).

## 7. Package system

### Manifest

A TypeScript default export.

- Required: `name`, `version`, `description`.
- Optional: schema, client routes, nav, settings screens, help topics, server entry (hooks, routes, RPC, channels, jobs, registries, listeners), seed entry, native modules, `peerVersions`.

### Sources

All in Rust, with no npm or git CLI.

- **npm:** read the registry metadata, pick a version by semver, download the tarball, check its `sha512` integrity. Private registries use a token.
- **git:** clone a tag with `gix`. Private repos use a token or an SSH key.
- **Local path:** for development, with file watch and rebuild.

### Dependencies

- A package's own npm dependencies are resolved in Rust into a content-addressed store on disk. The build pipeline reads from this store.
- The instance records a lockfile: exact versions and integrity values.
- The Ferrobase version pins the framework dependencies (React, React Native, One). Packages declare them as peers.
- `peerVersions` ranges (on Ferrobase and on other packages) are checked by a solver (`pubgrub` crate) before any change.

### Install or upgrade

1. Download and resolve.
2. Check the manifest and the version ranges.
3. Build the web and native bundles.
4. Load the new server code in a scratch pool, as a trial.
5. Back up the database.
6. Run the migrations in one transaction.
7. Replace the JS runtime pool.
8. Publish the bundles and the native OTA update.

If a step from 1 to 6 fails, users see no change: the migration transaction rolls back, and the old bundles and pool stay in use. If step 7 fails after the trial in step 4 passed, the server restores the backup from step 5.

### Downgrade

Run the down steps of each migration after the target version, in reverse order. Data in a dropped column is lost. The backup permits recovery.

### Uninstall

1. Refuse if an installed package depends on this one.
2. Back up the database.
3. In one transaction, drop each object that the package owns (tables, indexes, FTS tables, triggers), from the server's record of the package schema.
4. In the same transaction, remove core rows that point to the package's rows (audit log, search index, files, jobs, Yjs documents). The rows of the audit log go by the address range of the package, so the rows of a collection that an earlier version dropped go too. A package migration that drops or renames a collection also removes the audit rows of that collection, in its own transaction.
5. Rebuild the bundles and the JS runtime pool.

Uninstall does not replay the down steps, because a drop of the owned objects is more reliable.

### Seed data

- A package declares a seed entry in its manifest. It is TypeScript that runs in the runtime, in package-dependency order, through the record API (hooks and validation apply).
- The random source and the clock are fixed, so each run gives the same ids and data.
- The server seeds one time and saves a database snapshot, keyed by a hash of the migrations and the seed code. Dev start and each test restore from the snapshot (a file copy).
- `ferrobase seed` and `ferrobase dev --seed` work only on an empty database. A non-dev instance needs an explicit flag.

## 8. Build pipeline and OTA

### Inputs

The Ferrobase client shell, the client code of the installed packages, and the dependency store.

### Steps

1. Generate the route tree and the package registry from the manifests.
2. Bundle with Rolldown (Rust crate), with Oxc for TS/JSX transforms and minify.
3. Resolve platform files (`.web`, `.native`, `.ios`, `.android`).
4. Run React Compiler through the `oxc_react_compiler` crate, on package and app source only (not on dependencies). Built for web and native in one change (decision of 2026-12-06). The crate `ferrobase-react-compiler` holds the compiler, with a text-in, text-out interface. The step runs first in the `transform` hook, before Rolldown removes TypeScript and JSX (web) and before the view-config codegen, the Flow strip and the worklets transform (native). It reads each `.ts`, `.tsx`, `.js` and `.jsx` file of app code or of a linked package, and no file of `node_modules` or with a `@flow` pragma. It is on by default; `--no-react-compiler` or `"ferrobase": { "reactCompiler": false }` turns it off. `--cache <dir>` (and `<data>/cache` for `serve`) keeps the result of each file. A reference test compares the output with the Babel plugin on a corpus, by class. The compiler is vendored in `vendor/oxc_react_compiler` from the Oxc tag `crates_v0.158.0`, with two recorded local changes (`vendor/oxc_react_compiler/VENDORED.md`): three functions that read the compiler's process-wide counters, and `rename_variables` walks each inner function once (it walked a function nested N deep 2^(N-1) times; the output does not change). Thus the build links one Oxc version, that of Rolldown, until Oxc publishes the crate again.
5. Run the React Native transforms with Rust crates (spike Q2). Part 5b built them:
   - Flow strip of `react-native` and `@react-native` with SWC's Flow parser. It removes imports as Babel does: on 451 files of React Native's `Libraries/`, the import lists equal Babel's (`crates/ferrobase-build/tests/flow_strip.rs`).
   - Worklets (Reanimated) with a worklets crate. TypeScript is stripped before it. The step runs only when `react-native-worklets` is installed, with its version.
   - View-config codegen with the `swc_react_native_codegen` crate, before the Flow strip, with a Babel snapshot test (spike 2 Q1). Of the 247 specs in `example`, 213 give Babel's output, 1 is unchanged by both, and 33 are refused by both.
   - Three in-memory transforms that replace One's in-place patches of `node_modules`, each with an anchor check, plus a drift check against One's patch list (spike 2 Q2): react-native-maps (native and web), react-native-gesture-handler 3.0.0 and later (native), react-native-web (web). A missing anchor is the error `stale_patch`. The build writes nothing into `node_modules`.
6. Compile styles (see Styling).
7. Hash and copy assets (images, fonts). Native (part 5b): iOS gets `assets/<path>` with the scales 1, 2 and 3; Android gets `drawable-<density>/<name>.<ext>` for an image and `raw/<name>.<ext>` for another type, with Android's resource name rules.
8. For native: lower block scoping on the final chunk with SWC, including Rolldown's own runtime. Hermes gives a loop one binding, and a bundle without this step stops at start (spike Q2). Built in part 5b.
9. Compile native bundles to Hermes bytecode (built in part 5b; see "Hermes bytecode").
10. Output a web SPA with code splitting, and native bundles for iOS and Android. A native bundle is one chunk (part 5b). Its output directory holds `bundle.hbc` (or `bundle.js` with `--plain-js`), the assets and `native.json`.

The build depends on both Oxc (inside Rolldown, and for React Compiler) and SWC (Flow, worklets, block scoping). They do not share an AST.

App code must not build with missing exports shimmed: a wrong import must be a build error, not a warning (spike Q2).

The production build has no module cache: a build of 300 modules takes about 15 ms, and a cache at the one seam of the `rolldown` crate saves about 23 % of that (part 5a spec, section 6). Web dev mode (part 5d) gets an in-process incremental rebuild instead.

### Styling

- The build supports Tailwind v4 with uniwind on web and native (spike Q5).
- **Tailwind's compile step** (class names in, CSS out) is the Rust `tailwind` crate. It is a third-party port; in the spike its output was byte-identical to the official compiler for 2,520 class names. Its scanner port finds the class names.
- **uniwind's build code** is TypeScript and runs in QuickJS, from uniwind's own source, bundled by Rolldown. Rust supplies file access, the CSS parse (Lightning CSS) and the class scan.
- **uniwind's resolver rules** (`react-native` gives uniwind's components) are Rolldown resolve hooks.
- This set is the **uniwind adapter**. uniwind itself supports only Vite for web and Metro for native, so Ferrobase owns and tests the adapter. Another styling library needs its own adapter; there is no general plugin interface in v1.
- **Native (part 5b, built):** the CSS entry becomes uniwind's native style module, byte-equal to the module of uniwind 1.14.0's Metro transformer for iOS and for Android. Tailwind compiles with the version of uniwind's own `@tailwindcss/node` dependency. uniwind's native processor gets the CSS AST in the form of its own Lightning CSS npm package (1.30.1), not the crate's form. uniwind's resolver rules for native are ported. uniwind's build code gets a `Function` constructor whose bodies run in a second sandbox with no host functions. Other CSS files are empty modules on native.
- Proved on the iOS simulator and the Android emulator (part 5b): themes (light, dark, two own themes, system), dark mode, platform variants (`ios:`, `android:`), `active:`, `disabled:` and a breakpoint.
- Not yet proved: Tailwind plugins, a large app.
- Each uniwind and Tailwind release needs a check that compares the adapter's output with uniwind's own.

### Dev mode

- `ferrobase dev`: file watch, incremental rebuild, and full reload on web and native. This is the v1 minimum.
- Web: proved with the `rolldown_dev` crate, which has the incremental rebuild; file save to new text on the page takes 0.2 s to 0.3 s (spike Q7). Built in part 5d (`docs/specs/2026-12-07-build-5d-web-dev-design.md`): full reload, stylesheet update, the error overlay and the backend restart (stage 1), and React Fast Refresh (stage 2). The file watcher is Ferrobase's own change source (one watcher for the modules, the styles, the config files and the server code, and a seam for tests), not the watcher of `rolldown_dev`, which is off. Routes are lazy compiles in dev mode: a route compiles when a page first opens it.
- React Fast Refresh on web: built in part 5d, stage 2. The dev engine gives HMR patches when it is driven from Rust (spike Q7). The Ferrobase dev client (a shell and a runtime, two plain JavaScript files in the binary) gets them on its own WebSocket, the dev socket, and the runtime applies them with the rules of Fast Refresh: a component change keeps the state of the page, with React Compiler on. The page runs the app's `react-refresh` from a refresh script before the entry. `--no-fast-refresh` gives a full reload for each JavaScript change.
- Native dev mode: proved and built in part 5e (`docs/specs/2026-12-10-native-dev-5e-design.md`). `ferrobase dev --native ios` (or `android`) serves a stock React Native debug binary: the bundle comes from the dev server at the stock React Native paths (`/status`, `/<entry>.bundle`, `/symbolicate`, `/message`, `/hot`), with no Metro protocol and no change to the binary. The bundle is an ESM chunk of Rolldown's dev engine that a lowering step makes into text for Hermes (the engine's dev mode builds only ESM). A native client uses the dev socket of part 5d with its own shell, and a change of the app's code is a hot update with React Fast Refresh (the state of the app stays); a build error is a LogBox entry. A phone on the LAN needs `--lan <address>` with one `--device <IP>` for each phone: the guard of each listener admits only those peers. A debug binary reports its fingerprint in `hello`; the server compares it with `debug_fingerprint` and warns when it differs, and never refuses it. No OTA from dev: `ferrobase dev` serves no `/ota/v1`, and a release binary that connects to it keeps its embedded bundle. Not built: the debugger, Hermes bytecode in dev, lazy routes on native, an Expo dev client, a tunnel. The proof is three layers: Rust tests in the process (the three CI targets), the device flows of `e2e-native/run-dev.sh` on the simulator and the emulator (a local command, with a device lock), and a checklist for real phones (`docs/checklists/5e-real-phones.md`).

### Build resources

- One build at a time, at low priority, with a memory limit.
- The docs state a minimum server size, from a measurement with a large app. The spike's 5-screen app needs about 400 MB (spike Q9).
- The Hermes bytecode step is about 10 times slower than the rest of a build (3.4 s against 0.4 s). It runs one time for each (platform, fingerprint) and is cached.
- The release build of Ferrobase uses a size profile (LTO) and `strip`: 17 MB against 50 MB in the spike.

### Port of One's build

One's build plugins are TypeScript Vite plugins that call Rolldown and Oxc; its native transforms are TypeScript too. Ferrobase ports the logic to Rust. The spike ported the main path in about 1,600 lines (spike Q1, Q2). The full list:

- Routes (`import.meta.glob` is a Vite feature, not in the `rolldown` crate), platform file resolution, env values, assets, the SPA HTML.
- Vite's `process.env` define fallback for a client build.
- Native resolve conditions as Metro has them (`react-native`, `require`). Other conditions select a package's web build with no error.
- One's native entry and prelude.
- One's `one:ios-sdk` resolver; without it the iOS bundle is larger. Not built in part 5b.
- One's in-place patches of some packages in `node_modules` (part 5b: three, in memory; see step 5).
- Not yet ported: CSS other than Tailwind, `.env` files, tsconfig paths, source maps (part 5a has them for web; native bundles have none), route preloads, `use dom`.

Rolldown's Rust API is usable but not stable, so Ferrobase pins one Rolldown version and updates on purpose. **A Rolldown upgrade can break native apps at start with no build error** (it happened in the spike with One's own build), so each upgrade needs the native e2e check. Each One release must be checked for plugin changes.

### Hermes bytecode

Hermes bytecode is a firm requirement.

- A phone app can only read the bytecode version of the Hermes runtime inside that app. A wrong version is a fatal error at start ("Wrong bytecode version. Expected 99 but got 98"), so the server must never send one (spike Q3).
- **One Hermes compiler version is in each Ferrobase version.** The app store version of the app is raised in step with a Hermes upgrade.
- The compiler is built from source (CMake and Ninja, about 30 s) for each server target and embedded in the Ferrobase binary as a helper executable. The server writes it to the data directory and runs it. It is still one download.
- Built in part 5b: `tools/build-hermesc.sh` builds Hermes `hermes-v260318099.0.4` (a pinned commit) into `target/hermesc/hermesc` and checks that it writes bytecode 99. `crates/ferrobase/build.rs` embeds that file, or the file that `FERROBASE_HERMESC` names. `ferrobase build-native` writes the compiler to a temporary directory for the command and runs it with a bare file name in the directory of the JS file, so no absolute path enters the bytecode. A binary without a compiler refuses bytecode and names the script; `--plain-js` needs no compiler. A time limit or a cancel kills the compiler, and the last output stays. CI built the compiler on Linux x64, Linux arm64 and macOS arm64, and the three compilers write byte-equal bytecode for the generated app of 300 routes.
- The client reports its version: `HermesInternal.getRuntimeProperties()['Bytecode Version']`. It is part of the fingerprint.
- A phone with another bytecode version gets "update the app from the store". There is no plain JS fallback in production. The test server can serve plain JS.

### OTA

- Wire format: One.Updates (`manifest.json` plus assets named by SHA-256).
- **Runtime version:** a fingerprint of the native modules and the Hermes bytecode version of the app binary. The Ferrobase CLI computes it, and the app binary build writes it as the One.Updates `runtimeVersion`. The fingerprint is computed for each platform. It covers the native modules and their native files, the app's native config (also files that One's config cannot express, such as Android's network security config) and the bytecode version.
- Built in part 5b: `ferrobase fingerprint --app <dir> --platform <ios|android>`. The value is the first 20 hex characters of a SHA-256 over sorted input lines: the platform; the bytecode version; React Native's version and its Hermes engine's version; the native app name (`ferrobase.nativeAppName`, or the package name), which the binary starts; each `vite.config.*` file; each package that React Native links for the platform (the app's `dependencies`, `peerDependencies` and `devDependencies`, and One's `bundledNativePackages`), with a hash of its native directories and root build files; the app's `op-sqlite` key in `package.json`, and its `c_sources/` files when that key sets tokenizers (on Android also `c_sources/tokenizers.h`); each pnpm patch of React Native or of a package with native code, also from the pnpm workspace root above the app; and the files that `package.json` lists in `"ferrobase": {"nativeFiles": {"ios": […], "android": […]}}` (the place for Android's network security config). No line holds an absolute path, a time or a fact of the machine. Known gap: a package's own `react-native.config.js` is not read.
- **Bundle id:** a hash of the build inputs (package set, versions, the Ferrobase build-pipeline version, platform, fingerprint). Two builds on different machines with the same inputs have the same id. The id must not depend on the build directory or the machine. Built in part 5c: the bundle id names a build and stays in the manifest's `metadata.bundleId` for logs; the app does not compare it. The manifest `id` is the **update id**, a hash of the runtime version and of the path and SHA-256 of each file that the phone downloads (the bytecode too). The launcher computes it again from each manifest and refuses another id, so one id names one content, also across servers. Equal update ids mean no download.
- Built in part 5b: the bundle id is the first 20 hex characters of a SHA-256 over the pipeline version, the crate version, the platform, minify, the Hermes tag (or `plain-js`), the fingerprint (or "no fingerprint"), the SHA-256 of the plain JS of the bundle, and the path and SHA-256 of each asset file. The bytecode is not an input, so the id does not depend on the host's compiler. `build-native` writes the id and the fingerprint into `native.json`. Proved: the same id for the same app in two directories (test), and on Linux x64, Linux arm64 and macOS arm64 (CI job `native-id-agree`). The binary's embedded manifest gets this id as its `id` (e2e fixture). The bundle registers the app under `"ferrobase": {"nativeAppName"}` of `package.json`, which must equal One's `native.app.name`; without the key the package name is used and the build warns.
- **Update URL:** the app sets it at run time from the server URL that the user typed. One.Updates has no run-time URL; the method is a small patch of One's two native launchers, which read the URL from a file that the app writes (spike Q6). An upstream option in One would replace the patch.
- **Update selection: the connected server's bundle wins.** One.Updates takes a bundle only if it is newer than the running one. Ferrobase replaces that rule: the app runs the bundle that its server names, also when it is older (a change of server, a roll back). This is a second change to One's launcher; spike 2 built it as a patch of One's two launchers, about 35 lines each [simulator and emulator], and it also passed on a real iPhone (spike 2 Q7).
- **Bundles for each fingerprint:** the server builds the native bundle of each platform of `serve --native` at start, before it listens, and releases it to its update store (`<data>/ota`); no request starts a build (part 5c, decision 14). Other bundles enter the store with `ferrobase ota publish`.
- Packages declare their native modules in the manifest. A binary that lacks one gets "update the app". The admin API reports that a new store binary is necessary.
- Channels (production, staging), in the URL path.
- The last N updates are kept for rollback.
- No manifest signing. In production, trust is public HTTPS to the server, plus the asset hashes.
- **Development transport: plain HTTP on the local network.** The app gets `http://<LAN address of the dev machine>:<port>` (an IP address), so the phone needs no certificate and no setting. Accepted cost: on a hostile network a device can send another manifest in development (spike 2 Q7).
- iOS: ATS permits this with `NSAllowsLocalNetworking = true` (`NSAllowsArbitraryLoads` stays false). It permits local IP addresses and `.local` names. A public name or a public IP over HTTP is refused [the refusals: simulator only]. The binary needs `NSLocalNetworkUsageDescription`, and the user allows local network access once.
- Android: the debug build type has a network security config with `cleartextTrafficPermitted="true"`. The release build type has clear text off [emulator only; the decision waits for a run on a real Android phone].
- Dev TLS with a private CA is an opt-in: a CA profile plus the full-trust switch on iOS; a user-CA install plus a binary that trusts user CAs on Android.
- **Refusal:** a server with no bundle for (bytecode version, fingerprint) answers 426 (`update_app`), and the app shows "Update the app". A server whose channel has no release for the platform answers 404 (`no_update`), and the app shows "This server has no app for this device"; One's own code answers `none` to a 404, so the patch makes it a refusal too. Built in part 5c: a patch of One's native `check()` and `fetch()` gives the status and the body to JS (`E_UPDATES_REFUSED`). The app downloads nothing and keeps its bundle.
- A failed check looks like "no server" to JS. The client logs the error code and tries again at the next start. iOS stops a request after 30 s, Android after 120 s, so the manifest answer must be fast (static, cached) (spike 2 Q3).
- An update bundle is built by Ferrobase, not by One. It gets the same transforms as the bundle in the binary (view-config codegen, the in-memory patches). The native e2e flows run on an update bundle before it is published (spike 2 Q1, Q2).
- The bundle in the app binary gets its calculated bundle id in the embedded manifest, so that a server can name it.
- Each app builds its own development binary. Ferrobase does not ship a "dev client" binary.
- Ferrobase carries patches of One's native code (the run-time URL, the server's bundle wins, the `stage()` hash fix, `check()`). Each One release needs them applied again. A later decision can replace the patches with a fork or an own build.
- Accepted risk: App Store review of an app that downloads code after install and changes its update server.

### Out of scope

Building the native app binary (Xcode, Gradle).

## 9. Admin interface and agents

Agents in scope for v1: (a) a coding agent that builds an app or a package, and (b) an agent that operates an instance. Later: (c) an agent that acts for an end user on their data, with the OAuth-provider role.

### Admin API

- A REST API covers every operation: packages, builds and their logs, backups, users, configuration, OTA state, and jobs.
- The API has a generated OpenAPI document.
- Each error has a stable code, the failing input, and a fix hint.
- Each operation that changes state has a `dryRun` that returns the plan (solver result, migrations to run, data that will be lost).
- Long operations (install, build) return an operation id, with a status endpoint and a log endpoint.
- API tokens have scopes.
- A superuser token can read any collection and run read-only SQL.
- An introspection endpoint returns the live schema, rules, installed packages, registries, and routes.

### CLI

- The CLI wraps the same API. It is never interactive and has `--json` output.
- `ferrobase new app|package` writes a working project.
- `ferrobase check` runs the schema, rule, manifest, and type checks in one command, with all errors in one JSON result.
- `ferrobase docs <topic>` prints the built-in docs. The server also serves `llms.txt` over HTTP.

### MCP

- An MCP endpoint, generated from the same admin API definitions.

## 10. Errors and operations

### Errors

- Each install, upgrade, downgrade, and uninstall step logs its result. A failure leaves the last good state.
- A JS call that hits its time or memory limit returns an error to the caller. The log entry has the package name.
- A build failure keeps the old bundles. The admin API gives the build log.

### Zero-downtime restart

- The old process passes its listening socket file descriptors to the new process through a Unix socket. There is no systemd dependency. No connection is refused.
- HTTP requests in flight finish on the old process.
- WebSocket and listener connections close and reconnect automatically. The client resubscribes and gets the difference.
- Writes wait for less than 1 second while the writer moves to the new process.
- Core migrations run in the new process after it takes the writer.
- If the new process fails its health check, the old process continues.

### Binary upgrade

- Before start, a new binary checks each installed package's `peerVersions`. It refuses to start on a conflict.
- Core migrations use the same engine as package migrations.
- A self-update command downloads and starts the new binary through the zero-downtime restart.

### Operations

- One binary and one data directory.
- Structured logs to stderr and to SQLite (built in part 1e-4; spec `docs/specs/2026-12-12-services-1e-design.md`, section 8).
- Sentry for warnings and errors (built in part 1e-4; same section).
- A health endpoint and Prometheus metrics.

## 11. Testing

### Framework tests

- Rust unit and integration tests in each sub-project.
- A differential test of the in-memory rule check against SQLite.
- A protocol test suite that runs the TanStack DB adapter against a real server.
- An example app with two packages. It is the end-to-end test for install, upgrade, downgrade, uninstall, build, and OTA.

### Test server for apps

Built: plan `docs/plans/2026-12-22-test-e2e.md`. The API is in `client/README.md` ("Tests") and `playwright/README.md`.

- `ferrobase test-server` builds the web bundle one time into a private temporary directory (or takes `--prebuilt`), selects free ports, starts on a private temporary data directory from the seed snapshot, and removes everything on exit. It prints one ready line: the URL, the build id, the listener ports, the seed facts (`day`, `startMs`, `utcOffsetMinutes`, `env`, `key`), the control token, and the setup token while the database has no superuser. It stops at the end of its stdin, at SIGTERM and at SIGINT.
- Its clock starts at the instant of the seed clock of the restored snapshot. With no seed, it starts at the real time. Auth reads the same clock: the control clock moves the end of sessions, tokens and links. The web client judges the end of an access token on the server clock (the offset from the token's issue time). The test server does not touch the browser clock; by default the fixture sets the browser clock of the contexts of `signInPage` and `newContext` to the server time.
- `--set <key>=<value>` gives settings, except `mail.*`, `push.*`, `tls.*`, `http.publicUrl` and `listeners.*`, which test-server sets itself. A leading `{origin}` in a link template of `auth.urls.*` is the origin of the server. The auth throttles are held by default (`--set test.throttles=on` counts them).
- **Control routes** (test-server only, loopback, JSON, own host, and the control token of the ready line in a header): settled, jobs idle, clock (advance, now), user, session (also as a browser cookie, or as a single-use claim code), reset to the snapshot, captured mail and dropped mail, captured push, stats (open sockets, dropped mails), record read and record write with full authority. The claim route `/_test/claim` takes no control token, so a browser never sends it. `serve` and `dev` answer each `/_test/` path as a path that does not exist. The test server sends no mail and no push.
- A reset keeps the process, the URL, the HTTP port and the listener ports. It closes the instance (sync sockets close with 1012), opens a new instance on a new private data directory from the snapshot, with the same build, and deletes the old directory.
- `ferrobase test e2e [--app <dir>] [-- <playwright args>]` builds the web bundle one time and runs the app project's Playwright (`node_modules/.bin/playwright test`) with `FERROBASE_BIN`, `FERROBASE_APP` and `FERROBASE_PREBUILT` in env. It starts no server. Node is a tool of the app project; the Ferrobase binary does not contain or need it. The same specs also run under `playwright test` alone: the global setup of the fixture then builds the bundle one time.

### Web e2e

- Owner note (2026-12-01): the e2e tool is Flashwright (https://flashwright.dev), not Playwright, unless Flashwright is too flaky. (Owner decision, 2026-12-22: adopt Flashwright unless a large obstacle comes up.)
- `ferrobase test e2e` runs Playwright with the binary, the app and the build in env (see "Test server for apps").
- `@ferrobase/playwright` gives a worker-scoped `server` (one test-server for each worker, own copy of the snapshot, shared build), a reset of the server before each test (option `reset`: `'test'` by default, `'file'`, `'never'`), extra servers inside a test, a sign-in of a browser context with no form, fresh contexts and the browser log. It works under stock Playwright and under Flashwright with `isolation: 'recycled'`. Guard specs prove which states `'recycled'` does not carry from one test to the next.
- The suites of `e2e/` run under Flashwright (npm alias `flashwright-test`, exact pin). No source file imports Flashwright by name. To go back to stock Playwright, change the `@playwright/test` line of `e2e/package.json` and of `playwright/package.json`, the image check `tools/check-playwright-image.sh`, and the one `isolation` option of `e2e/playwright.storage.config.ts` (the steps are in `playwright/README.md`). `e2e/stock/` runs the fixture specs under stock Playwright in CI.

### Native e2e

- In scope. The tool is Maestro: YAML flows, no Node, no special app binary; 10 of 10 runs passed on each platform in the spike, and 2 iOS simulators ran in parallel (spike Q8).
- `ferrobase test native` clears leftover system dialogs before a run and keeps a screenshot of each failure. Where a value differs by platform (permissions), a flow has one file for each platform.
- Style checks on native are screenshots; Maestro asserts that an element is visible, not what it looks like.
- The test server listens on an address that a simulator and an emulator can reach.
- The app accepts a deep link that sets the server URL and skips the "connect to server" screen. The URL scheme comes from the app configuration. iOS shows a system dialog for it, which the flow must accept.
- The test server serves the native bundle for the test binary's fingerprint.
- The control endpoints work the same as for web tests.
- The app project builds a debug binary one time with its own tools. `ferrobase test native` only installs and starts it. Ferrobase does not call Xcode or Gradle.
- Built in part 5b: a local runner, `e2e-native/run.sh`. It is not `ferrobase test native` and not a CI job, and it has no test server. It builds the bundle with `build-native` and no Node on `PATH`. It puts the bundle into a copy of the release binary of the fixture app (`e2e-native/fixture`; `e2e-native/build-binaries.sh` builds the binary one time with Xcode or Gradle). Then it runs Maestro flows on the iOS simulator and the Android emulator, and reads the app's log. It stops when the binary is stale (its runtime version is not the current fingerprint). It proves that a bundle of `build-native` starts and runs in a release binary: codegen components, gesture-handler, uniwind styles, assets, One's dependency patches and deep links. With React Compiler (the flows `memo` and `worklet`), a whole run is 24 steps and 210 checks; one run passed on each platform. The earlier run of 21 steps and 180 checks, before React Compiler, passed two times on each platform. Not proved: a real phone, the stale check with a real stale binary, the Android path that finds an app that died by a crash (only an app that `am force-stop` stopped was tried), and a crash during a flow that a restart hides (the app can crash and start again before the step's mark line, and then the step can pass).

### Dev TLS

- The spike confirmed the need: an Android release binary refuses plain HTTP (spike Q6).
- Built in part 5e (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 14). Ferrobase makes one local CA for each user of the machine, and a server certificate at each start, in Rust (`rcgen`) on first use. No external tool is necessary. The CA is ECDSA P-256, valid for 730 days, in a private directory (`ca.pem`, `ca.key`; mode 0700 and 0600). It has critical name constraints (`localhost`, `.local`, the loopback, private and link-local ranges), `serverAuth` as its only extended key usage, and path length 0, so a leaked key can make a trusted server only for a local name. The server certificate is for `localhost`, `127.0.0.1`, `::1`, `10.0.2.2` and the LAN address, lives 90 days and is kept in memory only.
- `ferrobase dev --tls` serves HTTPS and WSS beside each HTTP listener (`--tls-port`, 8443 by default); `ferrobase test-server` has no TLS yet: it serves plain HTTP on `127.0.0.1` and refuses `--set tls.*`. Native e2e can add TLS to it with the same code. The bundle of a debug binary stays on plain HTTP (a stock Android binary uses `https` only for a host that ends in `:443`).
- `ferrobase dev trust` installs the checked CA certificate (one certificate, encoded again, in a private file) in the host trust store (macOS: `security add-trusted-cert -p ssl`, so for TLS only; Linux: it prints the commands and runs none), and only in the iOS simulators and the Android emulators or devices that the user names (`--udid`, `--serial`; `--all-booted` takes every booted one). `--remove` takes it out and deletes the CA directory.
- The app scaffold writes the Android debug network security configuration that trusts user CAs, and the debug iOS settings (sub-project 7; part 5e has the overlay in the e2e fixture and in the README, and its check command moves to sub-project 7).
- The scaffold's debug binary also permits plain HTTP to local addresses, so work is possible before the CA is installed. Release binaries never permit it.
- A real phone on the LAN uses the same CA, installed by hand from the URL that `ferrobase dev` prints. The URL is plain HTTP, so `ferrobase dev` also prints the SHA-256 fingerprint of the CA, and the user compares it with the fingerprint that the phone shows before turning on trust. No tunnel service in v1.

## 12. Sub-projects

Each sub-project gets its own spec, plan, and build.

| # | Sub-project | Depends on |
|---|---|---|
| 0 | Spike (code that is discarded) | done, 2026-11-30 |
| 0.5 | Thin slice through 1, 2, 3, and 5: one collection, one subscription, one hook, one built bundle. It includes a Linux build in CI | 0 |
| 1 | Data core, with FTS5, in five parts (below) | 0.5 |
| 2 | Sync protocol, client adapter, Yjs, in four parts (below) | 1 |
| 3 | JS runtime and primitives | 1 |
| 4 | Package system and seed data | 1, 3 |
| 5 | Build pipeline, dev mode, and OTA | 0.5; 4 for the rebuild trigger only |
| 6 | Heavy primitives (MIME, images, omnidoc port), and the Tantivy engine if necessary | 3 |
| 7 | Admin API, CLI, MCP, and built-in docs | 1; grows with each sub-project |
| 8 | Test server, Playwright fixture, dev TLS, native e2e. "Test server for apps" and "Web e2e" (section 11) built: plan `docs/plans/2026-12-22-test-e2e.md` (branch `test-e2e`, PR #142). Dev TLS built in part 5e. Native e2e: the local runner of part 5b only; `ferrobase test native` is not built | 4, 5 |
| 9 | Shards: many orgs in one process. An org object holds all state of one org (data directory, database pool, settings, JS packages, runtime pools, caches, sync state, job queues, backup locks); a supervisor outside the core (the router, 9-2) chooses the org of each connection and names it with a trusted header or preamble. Org isolation is a security boundary, and tests prove it: no JS runtime serves two orgs, and no cache, static or lock is shared between orgs. No Rust code for each org. Server JS of each org's own (its own server code, not only its own package set) is a goal if the design makes it feasible; it can come in a later part. 9-0 (no process-wide org state; the scan; the two-app test) built: plan `docs/plans/2026-12-18-shards-9-0-isolation.md`. 9-1 (shard mode: the `ferrobase shard` command, its three sockets, open, close, read-only, snapshot and events) built: plan `docs/plans/2026-12-18-shards-9-1-shard-mode.md`. 9-2 (the router `ferrobase-router`: the org list, placement, open, park, crash, host routing, builds, package operations, per-shard uids and the root helper) built: plan `docs/plans/2026-12-18-shards-9-2-router.md`. 9-3 (TLS and ACME, custom host names, mail routing, moves and upgrades) built: plan `docs/plans/2026-12-18-shards-9-3-router-tls-mail-moves.md` | 1, 3, 4 |

Until sub-project 9 is built, new code adds no process-wide state (a `static`, a global cache, a process-wide lock): state belongs to the app object, so that it can move to the org object. Decided by the owner on 2026-12-15.

Sub-project 5 can start after the thin slice and run in parallel with 1 to 4. It has five parts. Each part has its own spec, plan and build.

| Part | Contents | Depends on | State |
|---|---|---|---|
| 5a | Production web build: `ferrobase build`, `serve --prebuilt`, route code splitting, assets, plain CSS, Tailwind with uniwind, env values, source maps | thin slice | built |
| 5b | Native bundles: `ferrobase build-native`, React Native transforms, Hermes bytecode, assets, the fingerprint (`ferrobase fingerprint`), uniwind on native, a local native e2e runner | 5a, and a native spike | built (the bundle ran in a release binary on an iOS simulator and an Android emulator: 21 Maestro flows, 3 runs each; equal bundle ids on the three CI targets) |
| 5c | OTA updates: serving bundles for each (platform, fingerprint), run-time update URL, "the connected server's bundle wins", the `check()` patch, channels, rollback | 5b | built (spec `docs/specs/2026-12-07-build-5c-ota-design.md`). Proved: the update id, the manifest and the store by Rust tests; `serve --native` and the `/ota/v1` handler by Rust tests against the binary; the launcher patch by host vectors of its pure functions in Swift and Kotlin; the client module by vitest; the whole path on an iOS simulator and an Android emulator (`e2e-native/run.sh <platform> ota`, 19 steps); the fingerprint and the bytecode of the e2e fixture equal on macOS arm64 and Linux x86_64. Not proved: a real phone (the owner's checklist), a native crash as a test step, `serve --native` on a device, a One upgrade |
| 5d | Web dev mode: `ferrobase dev`, file watch, incremental rebuild with the module cache, React Fast Refresh | 5a | |
| 5e | Native dev mode: dev server for phones, dev TLS, Fast Refresh on native | 5b, 5d | built, except the tasks that wait for other parts (spec `docs/specs/2026-12-10-native-dev-5e-design.md`). Proved: the bundle, the shell, Fast Refresh, the styles, the maps, the guard of the LAN listener, dev TLS and `dev trust` by Rust tests; the debug binary on the iOS simulator and the Android emulator by `e2e-native/run-dev.sh` (8 flows) and the TLS install by `e2e-native/trust-check.sh`. Not proved: a real phone on the LAN, the local network prompt of iOS, and the host install of `dev trust` (the checklist `docs/checklists/5e-real-phones.md` is the owner's). Waits for part 1c: the sign-in of a phone (Task 35), and `--lan` itself, which `dev` refuses until `--insecure-dev-auth` is gone |

Part 5b did not build: One's `one:ios-sdk` resolver, source maps of native bundles, native dev mode and uniwind's dev mode (part 5e), the Android network config by build type, serving bundles and the `check()` patch (part 5c). The native e2e runner is a local command (`e2e-native/run.sh`), not a CI job and not `ferrobase test native`.

Part 1c added one native module to the set of part 5b: `react-native-keychain` (11.0.0), the OS key store of the refresh token (ruling R-h of part 1c; `expo-secure-store` needs Expo, which One's native projects do not have). The fixture `e2e-native/fixture` links it, so its fingerprint changed (at plan Task 18 of 1c: iOS `34d796fff5f5cee655ec`, Android `659717362a2a6477f898`), and each app needs a new store binary one time.

Sub-project 2 is built in four parts (2b is built in two plans). Each part has its own spec, plan and build.

| Part | Contents | Depends on | State |
|---|---|---|---|
| 2a | Protocol version, ordered and limited queries, reconnect by sequence number, idempotent writes, connection and frame limits, TanStack DB 1.0 | 1b | built |
| 2b | Expand and aggregates, in two plans: 2b-1 aggregates, 2b-2 expand | 2a | built (2b-1 aggregates; 2b-2 expand) |
| 2c | Offline write queue and local persistence | 2a | built (PR #21, merge a74dff4c; spec `docs/specs/2026-12-07-sync-2c-offline-design.md`) |
| 2d | RPC, channels, Yjs | 2a, sub-project 3 | |

Sub-project 1 is built in five parts. Each part has its own spec, plan and build.

| Part | Contents | Depends on | State |
|---|---|---|---|
| 1a | Schema file, field types, relations, indexes, migration generator, migration runner, core `users` table | thin slice | built |
| 1b | Full rules and validation: `inList`, `user.role`, `exists` on other tables, field read and write rules (`@request` moved to 1c, which dropped it for `session.mfa` and `session.kind`) | 1a | built |
| 1c | Auth: password, tokens, refresh, flows, MFA, OAuth, API tokens, first-run setup | 1a, 1b | built (`docs/specs/2026-12-10-auth-1c-design.md`; not proved: real Safari, `Linking` and a deep link on a simulator or a phone, a real provider) |
| 1d | FTS5 behind the engine interface | 1a | built |
| 1e | Other services: files, email, push, backups, ACME, configuration, secrets, and the delivery of logs to SQLite and to Sentry (jobs are in part 3a, cron is in part 3b). Spec `docs/specs/2026-12-12-services-1e-design.md`: eight sub-parts, 1e-1 configuration and secrets, 1e-2 files, 1e-3 email, 1e-4 log delivery, 1e-5 S3 and thumbnails, 1e-6 backups, 1e-7 push, 1e-8 TLS (1e-1 to 1e-8 built) | 1a, 1c; 3a and 3b for the primitives of server code and for cron | design; plan of 1e-1: `docs/plans/2026-12-12-services-1e-config.md`; plan of 1e-2: `docs/plans/2026-12-13-services-1e-files.md`; plan of 1e-3: `docs/plans/2026-12-13-services-1e-email.md`; plan of 1e-4: `docs/plans/2026-12-14-services-1e-logs.md`; plan of 1e-5: `docs/plans/2026-12-14-services-1e-s3.md`; plan of 1e-6: `docs/plans/2026-12-14-services-1e-backups.md`; plan of 1e-7: `docs/plans/2026-12-14-services-1e-push.md`; plan of 1e-8: `docs/plans/2026-12-14-services-1e-tls.md` |

Sub-project 3 is built in three parts. Each part has its own spec, plan and build. The spec of the shape of all three and of part 3a is `docs/specs/2026-12-06-js-runtime-3-design.md`.

| Part | Contents | Depends on | State |
|---|---|---|---|
| 3a | Runtime pool, the server bundle, limits, the database primitive, record hooks (`guard`, `before`, `beforeCommit`, `after`), jobs, `log` | 1b, 5a | |
| 3b | HTTP routes (also public routes with a token or a one-time code, upload and download), `fetch` and a subset of the WinterTC globals, KV, cron, the test harness, the TypeScript data step of a migration | 3a; 1c for the caller of a route; 1e for files | built (`docs/specs/2026-12-06-js-runtime-3-design.md`, section 22; plans `docs/plans/2026-12-12-js-runtime-3b.md` and `docs/plans/2026-12-12-js-runtime-3b-part2.md`). Proved: the rulings of section 22.1, by Rust and client tests, and the routes, the harness and the cron example against the example app. Not proved: a real public network for `fetch` (CI uses local servers), TLS of `fetch` against a public certificate chain, a load test of routes, time zones of cron (UTC only), files (part 1e) |
| 3c | Registries and listeners | 3a, 3b | 3c-1, registries: built (`docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, sections 6 and 17; plan `docs/plans/2026-12-14-js-3c1-registries.md`). 3c-2, listeners on loopback: built (sections 8 and 18 of the same spec; plan `docs/plans/2026-12-18-js-3c2-listeners.md`). 3c-3, TLS listeners: deferred by the owner on 2026-12-14 until an app needs a custom protocol |

### Spike results (sub-project 0)

The spike built a small One app with a Rust tool and no Node, and ran it on web, an iOS simulator and an Android emulator. The answers are in `spike/answers/` on the branch `spike`.

| # | Question | Result |
|---|---|---|
| 1 | Web SPA with Rolldown and Oxc | Yes |
| 2 | Native bundle that runs in a real app | Yes, with SWC and third-party crates for the transforms |
| 3 | Hermes compiler as an embedded helper | Yes, on macOS |
| 4 | React Compiler in Rust at tinycld's size | Yes for speed and for agreement with Babel in two samples |
| 5 | Tailwind v4 with uniwind | Yes for a small case, with a Ferrobase adapter |
| 6 | Run-time update URL | Yes, with a patch of One's launchers |
| 7 | Fast Refresh from Rust | Full reload on web works; the rest is open |
| 8 | Native e2e tool | Maestro |
| 9 | Binary size and start time | 17 MB with a size profile; start below 10 ms |

For question 4: a test proves the source maps through the React Compiler step. A full run of a large app with the output of the compiler is still not proved.

### Not proved by the spike

Sub-project 5 must prove these, the first ones before its plan is written:

1. **Linux.** Nothing was built or run on Linux: the Rust build with its C and C++ parts, the Hermes compiler (no ready binary for Linux arm64), and a run. Part 5b: CI builds the Hermes compiler and the native bundles on Linux x64 and arm64, with the same bundle ids and byte-equal bytecode as macOS. Still not proved: a Linux build that runs on a device.
2. **Native dev mode**, and the Fast Refresh client.
3. **A large app** through the whole build, and tinycld-size memory use.
4. **uniwind** themes, its web CSS step, variants and dark mode on native; Tailwind plugins. Part 5b proved themes, variants and dark mode on native on a simulator and an emulator. Still not proved: Tailwind plugins.
5. **Updates:** the "connected server's bundle wins" rule, the bundle id comparison, roll back, channels. One update run in the spike failed with no known cause.
6. **Real phones**, and App Store review. Part 5b ran its bundle only on an iOS simulator and an Android emulator, not on a phone.
7. View-config codegen, source maps, `.env` files, One's dependency patches without One's build. Part 5b: the codegen and the patches are built; codegen components render on the simulator and the emulator. Still not proved: react-native-maps on a device (not in the e2e fixture), the gesture-handler patch in a release binary (gesture-handler 3.5.0 calls the patched function only in a development build), native source maps (not built).
8. **The e2e runner's stale check** with a real stale binary (part 5b: not run).
