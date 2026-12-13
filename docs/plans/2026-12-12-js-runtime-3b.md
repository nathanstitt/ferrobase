# JS Runtime Part 3b, Plan 1 of 2: the Web Globals, `fetch`, KV, Cron and the Reads of a User

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**This plan is the first of two.** Part 3b has 21 tasks (11 in this plan: Tasks 1 to 10 and 10b; 10 in plan 2), which is too many for one plan. The seam: plan 1 gives server code the WinterTC globals, `fetch`, KV, cron, `expand` and aggregates for `db.as(user)`, and the TypeScript data step of a migration. Plan 2 (`docs/plans/2026-12-12-js-runtime-3b-part2.md`) adds the HTTP routes, the signed tokens and one-time codes, the test harness, and, in its last four tasks, the caller of a route from part 1c. No task of plan 1 needs part 1c. Plan 2's Tasks 11 to 16 also run before 1c merges; Tasks 17 to 20 start only after the merge of 1c (PR #30).

**Goal:** Package server code on a shared thread can use the WinterTC globals, call other servers through `fetch` inside fixed egress limits, keep small values in KV, run a job on a schedule, and read with `expand` and aggregates as a user; then (plan 2) it serves HTTP routes for its callers.

**Architecture:** The globals are a second fixed script (`crates/ferrobase-js/src/web/*.js`, joined in a fixed order at compile time) that the runtime evaluates before the module `ferrobase:server`. A call on a shared thread gets two new powers in the engine: more than one request in flight at one time (fetch, timers and body streams; the database requests keep their order), and bytes that cross with a request or an answer (no base64 text). `fetch` is `reqwest` behind a resolver that refuses each address that is not public. KV and cron are new server tables in the main database, served through writer commands with the shape of `jobs.enqueue`. The reads of `db.as(user)` get `expand` and aggregates through the query functions that a `sub` uses.

**Tech Stack:** Rust 1.100.1 (edition 2024), rquickjs =0.15.0, rusqlite 0.37, tokio 1, axum 0.8, hyper 1, `reqwest` =0.13.5 (rustls), `url` 2.5.9, `hmac` 0.13, `sha1` 0.11, `sha2` 0.11, `aes-gcm` (the version that Task 1 records), `ed25519-dalek` 3.0.0, `bytes` 1, `futures-util` 0.3, tracing 0.1; TypeScript, vitest; pnpm.

**Spec:** `docs/specs/2026-12-06-js-runtime-3-design.md` (binding): section 2.2 (the shape of 3b), section 19 (the open questions of 3b), and the 3b lines of sections 3, 6, 7.3, 7.5, 12.2, 13, 14.1 and 15.3. There is no separate 3b spec: the section "Rulings" below answers section 19 and each gap, and Task 20 writes the rulings into the spec. The facts: `docs/plans/2026-12-12-js-runtime-3b-facts.md` (cited as "fact F<n>"). Part 1c: `docs/specs/2026-12-10-auth-1c-design.md` on the branch `auth-1c` (worktree `/Users/nas/code/ferrobase-1c`, read-only). The master spec: `docs/specs/2026-11-30-ferrobase-design.md`, sections 6 and 12.

## Rulings

Each ruling closes a question of spec section 19 or a gap that the reading of the code found. The owner can change a ruling; the cost is an edit of this plan before the task that builds it. Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: this plan and the spec are the design of 3b; Task 20 adds the rulings to the spec as a new section 22, "Part 3b" — the owner asked for the plan now, and spec section 19 lists the questions that a 3b spec would answer — the owner reads the design in a plan; a wrong ruling costs a plan edit before its task.
2. Ruling (changed 2026-12-12, owner decision on pre-flight B3; it replaces "the data step moves to sub-project 4"): the TypeScript data step of a migration is in 3b (Task 10b). A data step is the file `packages/<package>/migrations/NNNN_<name>.data.ts` beside the SQL file of the same name; it default-exports `{ up(ctx), down?(ctx) }`; `ctx` has `sql` (the tagged template of spec 6.5, under the raw layer of the authorizer), `log`, `newId`, `package` and `migration`, and no record API; the build puts each data step into the server bundle through a generated entry; the runner runs the `up` of a migration right after its SQL, inside the one migration transaction, on a write runtime (a `Lease`) whose `sql` requests the writer thread serves on the migration connection; the checksum of such a migration covers both files; a start that ran a data step writes a new database id, so each client takes snapshots — spec line 58 puts the data step in 3b; the record API validates against the current schema, which a migration in the middle of a sequence does not have, so raw SQL is the honest primitive; the 3a lease already drives JS from the writer thread — a data step cannot use `db.get`/`db.create`, and each start that runs one costs a full resync of the clients.
3. Ruling: `expand` and aggregates for `db.as(user)` (spec section 3) are in 3b (Task 10), for `db.find` and a new `db.aggregate`, with full authority and with a user — a route has no raw SQL, so without them a route cannot read related records or totals — one task.
4. Ruling: a route path is `/api/app/<path>`: the package name is `app` until sub-project 4 (spec 5.1); a path has literal segments, `:name` segments and one last `*name` segment; a literal wins over `:name`, which wins over `*name`; two registrations of one method and one shape refuse the bundle (`route_conflict`) — one simple syntax that a reader can predict; the package prefix keeps `/api/auth` (1c) and later packages apart — sub-project 4 changes `app` to the package name: an edit of one constant.
5. Ruling: a route function is `async (request, ctx) => Response`, with the WinterTC `Request` and `Response`; any other return value is a server error (500) — the spec names the WinterTC objects; one shape is easy to test — an app that returns a plain object gets a 500 with a clear `error` event at the first run.
6. Ruling: in a route, `ctx.user` is the caller, `ctx.db` is `db.as(ctx.user)`, `ctx.admin.db` is the global `db`, and the global `db` of `ferrobase:server` throws `unavailable_here` in a route call ("in a route use ctx.db, which acts for the caller, or ctx.admin.db") — spec 15.3: the safe path is the short path; a shared helper that imports `db` would otherwise act with full authority by mistake — a helper that a job and a route share takes its `db` as an argument. `can`, `authorize`, `kv`, `jobs.enqueue`, `log`, `fetch` and the timers work in a route, private and public. (Changed 2026-12-12, pre-flight B1 and S1.) The requests of `ctx.db` carry a view of their own, `view: 'route'`; Rust requires its `as.id` to be the caller's id, uses `RouteIdentity::user` (not the text) as the authority, and refuses it in a call with no caller. The views `ctx` and `tx` keep their 3a meaning (so `jobs.enqueue`, `can`, `authorize`, `kv`, `tokens` and `codes`, which send `ctx` or `tx` with `as: null`, work in each route). `view: 'global'` is refused in a route. `ctx.admin.db` sends `view: 'admin'` (full authority) and has `transaction`; `ctx.db.transaction(run)` is the admin transaction with `run(tx.as(caller))`.
7. Ruling: a public route (`{ public: true }`) with no `Authorization` header has `ctx.user` null, and its `ctx.db` throws `unavailable_here`; a public route that gets a bearer checks it as a private route does, and a bearer that is refused is a 401 — no silent fall back from a bad token to "no caller" — a client that sends a stale token to a public route must drop it.
8. Ruling (changed 2026-12-12, pre-flight S10: the trait is in the crate `ferrobase`, `routes_http.rs`, Task 13; `RouteIdentity` is in `ferrobase-js`, Task 12): before 1c merges, the caller of a route comes through a trait, `RouteCaller`; `serve` and `dev` use `NoCallers` (each bearer is refused, so each private route answers 401), and tests use a test caller; Task 17 implements it on the `Authenticator` of 1c — 1c removes the dev users (fact F45), so a dev path for routes would be deleted at once — private routes do not work in `serve` between the merge of plan 2 and Task 17.
9. Ruling: a route reads its whole body (`json()`, `text()`, `arrayBuffer()`) up to 1 MiB (`--route-body-limit-mb`); a route registered with `{ stream: true }` reads `request.body` as a stream up to 1 GiB (`--route-stream-limit-mb`) and has the call limit 10 min (`--route-stream-limit-ms`); each chunk is at most 64 KiB — the spec leaves the body limits open; a small default protects the 16 MiB of a call, and uploads say so in their registration — a large upload in a route without `stream: true` gets 413.
10. Ruling: bytes cross between a call and Rust attached to a request or an answer (`native.requestBytes`), not as base64 in JSON — base64 in JS costs a third more memory of the 16 MiB and a slow pure-JS codec — one new native function and one field of `CallEvent::Request`.
11. Ruling: the requests of `fetch`, of the timers and of the body streams of one call are served at the same time (`side` requests); the requests of the database primitive of that call stay one at a time, in order — fact F2: today one waiting timer would stop each other request of the call; the writer scope and the write claims of 3a rely on the order of the database requests — `Promise.all` of two `db` reads stays serial, as in 3a.
12. Ruling: routes are a third class of calls on the shared threads, `Class::Route`, with at most half of the places at one time (`--route-calls`) and a wait for a place of at most 5 s (`--route-wait-ms`); then the answer is 503 `server_busy` — spec 7.5 asks the 3b spec for this wait; the class of `after` runs has the same share — routes alone never hold more than half of the places, so `after` runs always get the other half; when routes and `after` runs each hold their half, a job waits for a place as a row of its table (reason text corrected 2026-12-12, pre-flight N4).
13. Ruling: the error answer of a route has the body of 1c's API, `{"error": {"code", "message", "field"?, "reason"?}}`: `rejected` 400 (with `reason` and `field`), `invalid_row` 400, `rule_denied` 403, `not_found` 404, `too_large` 413, `server_busy` 503, `hook_timeout` 503, and (added 2026-12-12, pre-flight S5 and N19) `invalid_token` 401, `token_expired` 401, `invalid_code` 400, `conflict` 409 (with `field`), `insufficient_scope` 403, `rate_limited` 429; a 429 and a 503 also have `retryAfter` (seconds) in the body and the header `Retry-After`, as 1c's body has; each other throw 500 `server_error` with a fixed message (the full error goes to the log) — one error shape for each route below `/api/` (fact F40), and no detail of a server error to a client (spec 14.2) — none known.
14. Ruling: a route answer gets `X-Content-Type-Options: nosniff` always, and `Cache-Control: no-store` when the `Response` sets no `Cache-Control`; the server sends no CORS header and makes no `Content-Type` or `Origin` check on a route — a route has a bearer only and no ambient credential (no cookie), so a cross-site request cannot act for a user; one origin serves the app and the API (1c spec 11.1) — an app that wants another origin to call a route waits for a CORS option.
15. Ruling: the globals of 3b are this subset of the WinterTC minimum common API: `fetch`, `Request`, `Response`, `Headers`, `ReadableStream` (default readers, async iteration, `tee`, `pipeTo` a Rust sink only), `Blob` (in memory), `URL`, `URLSearchParams`, `AbortController`, `AbortSignal` (`abort`, `timeout`, `any`), `Event`, `EventTarget`, `DOMException`, `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval`, `queueMicrotask` (3a), `structuredClone`, `atob`, `btoa`, `crypto.subtle` (ruling 16), and those of 3a. Not in 3b: `WritableStream`, `TransformStream`, byte streams (BYOB), `CompressionStream`, `FormData`, `File`, `WebSocket`, `EventSource`, `navigator`, `performance` — the spec names a minimum; the subset covers what a route, a webhook and an API client need — each missing class is an addition later. (Accepted by the owner 2026-12-12, pre-flight S3, with ruling 16; Task 20 changes master spec line 276 and 3-design line 31 to name the subset and the deferred classes.)
16. Ruling: `crypto.subtle` has `digest` (SHA-1, SHA-256, SHA-384, SHA-512), HMAC (`importKey`, `exportKey` `raw` and `jwk`, `generateKey`, `sign`, `verify`), AES-GCM (`importKey`, `exportKey`, `generateKey`, `encrypt`, `decrypt`), Ed25519 (`importKey` `raw` public and `pkcs8` private, `sign`, `verify`, `generateKey`) and `getRandomValues`/`randomUUID` (3a); each other algorithm rejects with a `NotSupportedError` `DOMException` — webhook checks (HMAC, Ed25519), signed values and encryption at rest need these; RSA and ECDSA need large code — an app that verifies an RS256 JWT waits for an addition.
17. Ruling: the timers run on the writer's `Clock` (`Database::clock()`, milliseconds; fact F16); a timer that is still pending when its call ends is cancelled with no log event — one clock for jobs, cron and timers, which `TestClock` moves in a test; a timer that the app forgot is not a fault of the app — work in a forgotten timer is lost silently, as when a browser tab closes. (Made exact 2026-12-12, pre-flight S2.) For the end of a call (spec 7.3), a side request of the kind `Timer` is not work in flight: it makes no `Floating` end and no `floating_promise` event. A `fetch`, a `body.read` and a `body.write` in flight are work in flight: the call ends `Floating`, with the event. Task 20 records this in spec 7.3.
18. Ruling: `fetch` egress, all in Rust: schemes `http` and `https` only; each address of a host name and each IP literal is checked; refused unless the owner opens a range with `--fetch-allow-cidr`: loopback, private (RFC 1918), link-local (with 169.254.169.254), shared (100.64/10), unspecified, multicast, broadcast, documentation, benchmark (198.18/15), reserved (240/4), IPv6 unique-local, link-local, site-local, the IPv4-mapped and NAT64 forms of each, and (added 2026-12-12, pre-flight N10) 6to4 (`2002::/16`) and Teredo (`2001::/32`); an IPv4 host in a numeric form (`2130706433`, `0x7f.1`) is read by the `url` crate as its address and checked; a DNS answer with a public and a private address keeps only the public one; the connection goes to the checked address (no second lookup); the client reads no proxy from the environment (`no_proxy()`, pre-flight S14: a proxy would get the target's name and bypass each check); redirects are followed by Ferrobase, at most 20, each hop checked again, and a hop to another origin drops `Authorization`, `Cookie` and `Proxy-Authorization` (pre-flight S15); at most 8 fetches in flight for one call and 256 in the process; no cookie store; the default `User-Agent` is `ferrobase`; the time limit is the end of the call — spec 15.2: in 3a server code could not reach the network; a fetch to an inside address would let server code (or a URL that a user gave to it) reach the metadata service and the services on the host — an app that must call a service on the private network names its range in a flag.
19. Ruling: the HTTP client is `reqwest` =0.13.5 with the features of 1c (fact F43) and `stream` — one client in the workspace after the merge of 1c — a change of client is local to `fetch.rs`.
20. Ruling: KV is the table `_kv (package, key, value, expires_at, updated_at)` in the main database. A value is JSON of at most 64 KiB; a key is 1 to 512 bytes of UTF-8; `kv.get`, `kv.set(key, value, { ttl, ifAbsent })`, `kv.delete`, `kv.list({ prefix, after, limit })` (at most 1,000); inside a transaction a KV call joins it (`TxRequest::Kv`); outside it is its own small transaction with no sequence number and no `Commit`; a guard gets `unavailable_here`; an expired row is not read and the writer's trim deletes it; a KV request names `view: 'tx'` inside a transaction and `view: 'ctx'` with `as: null` outside, as `jobs.enqueue` does (pre-flight S6); Task 20 adds `kv` to the list of spec 6.4 of what works while a transaction is open — spec 19 asks whether a KV write joins a transaction: a value that changes with a record must commit with it, as an enqueue does — KV writes share the single writer with record writes.
21. Ruling: KV and the codes of plan 2 belong to one package: each row has the package column, and server code reaches only the rows of its own package (`app` until sub-project 4); no client and no raw SQL reads them (fact F19) — spec 19: "its scope (for each package)" — none known.
22. Ruling: cron is `cron.schedule(name, spec, job, { payload })` at load; `spec` has five fields (minute, hour, day of the month, month, day of the week) with `*`, lists, ranges and steps, in UTC only; the table `_cron (package, name, spec, job, payload, next_at, updated_at)` holds the next run (the `package` column added 2026-12-12, pre-flight N5, as ruling 21 has for KV); a schedule enqueues its job with the key `cron:<name>:<next_at>`; after a stop, a run that was missed is enqueued one time (not one time for each missed run), and the next run is planned from the current time; a schedule that the bundle no longer has is deleted at the start and at a swap — spec 19 asks for the syntax, the time zone and the missed runs; the common five fields; a missed run is a job of 3a, so it is at-least-once — an app that needs a local time zone computes the UTC hour; the option `timeZone` is an addition later.
23. Ruling: the helper of public routes is two objects of `ferrobase:server`: `tokens.sign({ purpose, subject, data, ttl })` and `tokens.verify(text, { purpose })` (HMAC-SHA-256, stateless, `ttl` at most 30 days), and `codes.issue({ purpose, subject, ttl, digits })` and `codes.redeem({ id, code, purpose })` (a stored keyed hash, one use, at most 5 wrong tries, `ttl` at most 1 h, 6 to 10 digits, the table `_route_codes`); before 1c the key is the file `<data>/server-code.key` (32 random bytes, mode 0600); Task 18 moves it to two HKDF labels of the master key of 1c — spec 19 asks for the storage of codes, the key and the life of a token; a token needs no table, a code must be used one time — a token cannot be revoked before its end: a use that must be revocable is a code.
24. Ruling: 3b takes the crypto and HTTP crates at the versions and workspace lines of 1c (fact F43): `hmac` 0.13, `sha1` 0.11, `sha2` 0.11 (raised from 0.10, with the call sites that 1c changes), `ed25519-dalek` 3.0.0, `reqwest` =0.13.5 — the merge of the two branches then has one line for each crate — the branch that merges second solves one conflict in `Cargo.toml` and `Cargo.lock`.
25. Ruling: the test harness starts the server as a child process of the test (one for each test file), not in the process of Node: `ferrobase test-server --app <dir> [--prebuilt <dir>]` with no data-directory option (pre-flight S18: `test-server` always makes its own temporary data directory and removes it at its end, so its control routes never reach a real database; Task 20 changes 3-design line 45 and master spec line 306, which say "in-process"; pre-flight N1) (a minimal form of the command of sub-project 8, in the release binary), which prints one JSON line with its URL; the package `@ferrobase/client/testing` starts it and gives `server.jobs.idle()`, `server.hooks.settled()`, `server.clock.advance(ms)`, `server.fetch(path, init)` and `server.stop()` — spec 19: the server is a Rust binary and no Node add-on is allowed; "in-process" of spec 2.2 is not possible without one — a test file pays one server start (about 1 s with a prebuilt web build).
26. Ruling: the control routes of the harness (`/_test/settled`, `/_test/jobs-idle`, `/_test/clock`) exist only in `test-server`, never in `serve` or `dev`, and answer only a peer on a loopback address (read from `ConnectInfo`), with a `Host` of `127.0.0.1:<port>` or `localhost:<port>` (no DNS rebinding) and `Content-Type: application/json` (no cross-site form post with no preflight); else 403 (the two header checks added 2026-12-12, pre-flight S17) — they can move the clock and wait on the pool; on a server that users reach they would be a denial of service — none known.
27. Ruling: `test-server` runs with a shifted clock (the system time plus an offset that `/_test/clock` raises) as the writer's `Clock`, so jobs, cron and timers move with it; the hook limits and the call limits stay on the real `HookTimer` — the tests of an app wait on jobs and schedules, not on limits — a test of an app cannot make a call time out on purpose with the clock.
28. Ruling (Task 17, after 1c): the caller of a route is `Authenticator::authenticate(bearer)` of 1c (fact F34) on a blocking thread; `ctx.user` is `Identity::user`, with the session values of the caller (not `User::server`); the writes of a route of an impersonation caller carry `Origin::mark` (fact F38); an API token needs the scope `read` for `GET` and `HEAD` and the scope `write` for each other method, else 403 `insufficient_scope`; (added 2026-12-12, pre-flight B2) `RouteIdentity` also carries the scopes into the call, and Rust refuses each write and each `begin` of the `route` view of a caller with no `write` scope (`insufficient_scope`, 403), so a `GET` route cannot write through `ctx.db` for a read-only token; `ctx.admin.db` stays full authority (trusted code, spec 15.1); each route request counts in the throttle class G of 1c by client address (fact F41) — the route acts for the caller, so the rules see the real session; the scopes have the meaning that they have for a `sub` and a `write` (1c spec 9.2) — an API token with only `read` cannot call a `POST` route that only reads; the app uses `GET` for it.
29. Ruling: storage-backed files wait for part 1e. 3b gives a route its upload as a stream and lets it send a download as a stream; server code can pass the bytes to `fetch` (for example to an object store) or keep small ones in a record; `files.put`, signed file URLs and thumbnails are part 1e — the spec gives files to 1e — an app that needs files before 1e streams them to an outside store.
30. Ruling: the span of a route call is `ferrobase.route` with `method`, `route` (the registered pattern, never the path or the query, which can hold ids and tokens), `status`, and the fields of spec 12.2; the log never holds a header value or a body byte — spec 12.2, item 6: no values in a span — a log reader sees which route, not which record.
31. Ruling: a route request takes the routes of the current generation when it arrives, and runs to its end on that generation; a swap does not end it — spec 7.6: a call ends on its generation — none known.
32. Ruling: `HEAD` is served by the `get` function of the path, with no body sent; `OPTIONS` and a method that the path has no function for answer 405 JSON (`method_not_allowed`) with an `Allow` header; a path that matches no route is 404 JSON (`not_found`) — the usual HTTP answers; no SPA fallback below `/api/` (1c spec 11) — none known.
33. Ruling: the new settings are flags of `serve`, `dev` and `test-server` beside the 25 of spec 13: `--route-calls`, `--route-wait-ms`, `--route-body-limit-mb`, `--route-stream-limit-mb`, `--route-stream-limit-ms`, `--fetch-allow-cidr` (repeatable), `--fetch-calls`, `--fetch-connections` — the configuration file is part 1e — none known. Task 10b adds `--migration-step-limit-ms`.
34. Ruling (new 2026-12-12, pre-flight S4): in the writer scope of a call (inside `db.transaction`), each side request is refused with `unavailable_here` except `cancel`: `timer`, `fetch`, `body.read` (of a fetch answer and of a route upload), `body.write` and `respond` — each one waits on the network or on a peer while the call holds the single writer (spec 8.6); spec 6.4's list does not change for them — a route that must stream inside a transaction reads or writes the body before or after it.
35. Ruling (new 2026-12-12, pre-flight N14): `tokens` and `codes` in a pool that has no attached key (a unit test with no key, the check of `ferrobase build`) throw `unavailable_here` ("no key is attached") — the check loads the bundle and runs no call, so nothing breaks — none known.
36. Ruling (new 2026-12-12, pre-flight S9): after the merge of 1c there is one `ShiftedClock`, in `ferrobase-data` (Task 15); 1c's `ferrobase_auth::test_support::ShiftedClock` becomes a re-export of it (its one use that moves the clock back keeps a method `set` that 1c's tests call). Two test servers stay, each for its own reader: 1c's `ferrobase-test` binary (feature `test-support`, never shipped) for 1c's client tests of auth, and 3b's `ferrobase test-server` (release, no `--data`) for app developers — 3a's spec 13 warns against two public types of one name; the two servers have different users — a later merge of the two servers is an addition.
37. Ruling (new 2026-12-12, pre-flight S20): each compare of a MAC (token, code) goes through one function `mac_eq` (`subtle::ConstantTimeEq`); no test can see a timing difference, so no test claims to; the security review of Task 14 checks with `rg` that no other compare of a MAC value exists — none known.
38. Ruling (owner, 2026-12-12, fact F48): rquickjs 0.15 has no safe path to read the bytes of an `ArrayBuffer` or of a view (`as_bytes` and `as_slice` are `unsafe fn`), and the other paths cost an extra copy or a JS number per byte. The workspace has exactly one `unsafe`: the function `js_bytes_to_vec` in `crates/ferrobase-js/src/bytes.rs`, with `#[allow(unsafe_code)]`; the lint of `ferrobase-js` is `deny` (the rest of the workspace stays `forbid`). Any other unsafe needs a new owner approval. Task 2 (and each later task) reads bytes from JS only through `js_bytes_to_vec`; Rust-to-JS buffers use `ArrayBuffer::new_copy`, which counts against the memory limit.

## Global Constraints

- Work in the worktree that the runner names (`/Users/nas/code/ferrobase-3b`, branch `js-runtime-3b`). Use absolute paths. Do not write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or `/Users/nas/code/ferrobase-1c`; the 1c worktree is read-only. Start no container.
- **The base.** The first step of Task 1 checks that `PROTOCOL_VERSION` is 6 (`crates/ferrobase-sync/src/protocol.rs`) and that `git merge-base --is-ancestor ae102ecd HEAD` is true. If not, STOP and report.
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- Use pnpm or npm only. Never use Bun. No Node, Bun or Deno in the build path or in the server.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (`todo!()` is not permitted; return an empty value, an error or `false`), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (`crates/ferrobase-js/tests/support/mod.rs`; 60 s): a wait that fails the test after it, on a failure path only. A test waits on an event: a request text that the pool saw (`Pool::wait_for_request_for_tests`), a gate that the test opens, a count of the pool (`Pool::wait_for_counts`), `Pool::settled()`, `Jobs::idle()`, a frame, a log event, a channel message. Time moves through the seams only: `TestClock::advance` for the writer's clock (timers, jobs, cron, token and code expiry), `TestTimer`, `Pool::start_with_timer` and `Pool::hold_limits_for_tests` for the deadlines and the turn limits. Each task states these rules again in its line "Test rules". `Pool::wait_for_request_for_tests`, `wait_for_requests_for_tests` and `wait_for_counts` block their thread, and `Place::run` runs on the task of its caller (fact F3): a test that blocks on them while it awaits a call of the pool is `#[tokio::test(flavor = "multi_thread")]`, as `crates/ferrobase-js/tests/after.rs` is (pre-flight N9).
- A check that passes because a step did not run is a failed check. A test that reads a list, a fixture or generated cases asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe` (the workspace has `unsafe_code = "forbid"`). Workspace lints stay: `missing_docs`, pedantic clippy. Each public item has a doc comment. Each new error variant gets its code in the `code()` function of its type, with no catch-all arm.
- SQL text is never built from a variable value. Each value is bound. An identifier in SQL text is a constant.
- A span and an event of the runtime hold names, ids, counts, codes and route patterns, never a field value, a KV value, a header value, a token, a code or a body byte.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and the test targets that the task touched (named in its last step; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support -- -D warnings` (only `-D warnings` after `--` denies the warnings). A task that touches `client/` also runs, in `client/`, `pnpm exec tsc --noEmit` and `pnpm exec vitest run <the touched test files>`, after `cargo build --release -p ferrobase` when a Rust file changed. Clippy and fmt pass at each commit.
- **Full suites only at the end of a plan and in CI.** A task runs its targeted tests. The last task of each plan runs the full Rust suite and the full vitest suite one time.
- Ids in tests are ULIDs: `test_id("name")` (Rust), `testId('name')` (TypeScript).
- TypeScript and JavaScript: no `any`, 4-space indent, single quotes, no semicolons.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. Small commits, one for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed by the controller on Opus after the task and before the next task starts. The implementer lists, in the commit message body, each check of the task that stops an attack, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

Each line names an input that the spec implies and that no proof covers. The task in brackets has its test.

1. **A `fetch` to a host name whose DNS answer is a private address, or that changes between two lookups.** The fetch fails with a `TypeError` whose `cause.code` is `egress_refused`; no connection to the address is made (the test's listener on 127.0.0.1 sees no connection); a redirect from an opened test server to `http://[::1]/` is refused the same way. [Task 7, tests W3 and W5]
2. **A route that returns its `Response` and leaves a `fetch` or a timer in flight.** The answer goes out; the work in flight is cut; the next route call on the same thread works. [Task 12, test R9]
3. **A KV key or value at its limit and one byte over.** 512 bytes of key and 64 KiB of value pass; one byte more is `invalid_row` with `field: 'key'` or `field: 'value'`, and nothing is stored. A value that JSON cannot write (`undefined`, a function, a cycle, `NaN`) is `invalid_row`, never stored as `null`. [Task 8, test V6]
4. **A body that is larger than its limit and has no `Content-Length`.** A chunked upload to a route without `stream: true` is cut at 1 MiB with 413; a route with `stream: true` reads to 1 GiB; the call ends clean in each case. [Task 13, test H6]
5. **A code that is redeemed two times at one time.** Two `codes.redeem` of one code in two calls that run together: exactly one gets the subject, the other gets `invalid_code`. [Task 14, test T6]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-js/tests/facts_3b.rs`, `crates/ferrobase-js/tests/fixtures/url_cases.json`, `crates/ferrobase/tests/facts_3b.rs` | `Cargo.toml` (the crate lines of ruling 24), `crates/ferrobase-js/Cargo.toml`, `crates/ferrobase/Cargo.toml` (dev-dependencies), each call site of `sha2` that the raise breaks; the facts file (section 6) |
| 2 | `crates/ferrobase-js/src/side.rs`; `crates/ferrobase-js/tests/side_requests.rs` | `crates/ferrobase-js/src/{call.rs,runtime.rs,shared.rs,engine.rs,lease.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/Cargo.toml` (`bytes`, `futures-util`) |
| 3 | `crates/ferrobase-js/src/timers.rs`, `crates/ferrobase-js/src/web/timers.js`; `crates/ferrobase-js/tests/timers.rs` | `crates/ferrobase-js/src/{side.rs,call.rs,shared.rs,runtime.rs,server_module.js}` |
| 4 | `crates/ferrobase-js/src/web/{prelude.js,dom.js,url.js,clone.js,base64.js}`, `crates/ferrobase-js/src/web_natives.rs`; `crates/ferrobase-js/tests/web_globals.rs` | `crates/ferrobase-js/src/{runtime.rs,server_module.js,lib.rs}` |
| 5 | `crates/ferrobase-js/src/web/{streams.js,blob.js,body.js,request.js}`; `crates/ferrobase-js/tests/web_bodies.rs` | `crates/ferrobase-js/src/{side.rs,runtime.rs}` |
| 6 | `crates/ferrobase-js/src/web_crypto.rs`, `crates/ferrobase-js/src/web/subtle.js`; `crates/ferrobase-js/tests/subtle.rs` | `crates/ferrobase-js/src/{runtime.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/Cargo.toml` |
| 7 | `crates/ferrobase-js/src/{fetch.rs,egress.rs}`, `crates/ferrobase-js/src/web/fetch.js`; `crates/ferrobase-js/tests/fetch.rs` | `crates/ferrobase-js/src/{side.rs,pool.rs,lib.rs}`, `crates/ferrobase-js/Cargo.toml` (`reqwest`, `ipnet`, `url`; `axum` as a dev-dependency) |
| 8 | `crates/ferrobase-data/src/kv.rs`; `crates/ferrobase-data/tests/kv.rs`; `crates/ferrobase-js/tests/kv.rs` | `crates/ferrobase-data/src/{database.rs,session.rs,tx.rs,lib.rs}`; `crates/ferrobase-js/src/{primitives.rs,lease.rs,server_module.js}`; `client/src/server.d.ts`, `client/tests/server-types.test.ts` |
| 9 | `crates/ferrobase-data/src/cron.rs`, `crates/ferrobase-js/src/{cron.rs,cron_spec.rs}`; `crates/ferrobase-data/tests/cron_table.rs`, `crates/ferrobase-js/tests/cron.rs` | `crates/ferrobase-js/src/{table.rs,pool.rs,server_module.js,lib.rs}` (`same_table` is in `pool.rs`); `crates/ferrobase-data/src/{database.rs,lib.rs}`; `crates/ferrobase/src/{backend.rs,lib.rs}`; `client/src/server.d.ts` |
| 10 | `crates/ferrobase-js/tests/reads_of_a_user.rs` | `crates/ferrobase-data/src/{server_read.rs,database.rs,session.rs,tx.rs}`; `crates/ferrobase-js/src/{primitives.rs,lease.rs,server_module.js}`; `client/src/server.d.ts`, `client/tests/server-types.test.ts` |
| 10b | `crates/ferrobase-migrate/src/data_step.rs`, `crates/ferrobase-js/src/migration_step.rs`; `crates/ferrobase/tests/data_step.rs`, `crates/ferrobase/tests/fixtures/data-step/`, `crates/ferrobase-build/tests/fixture-server-data-step-shape/` (and test D7 in `crates/ferrobase-build/tests/server_module.rs`) | `crates/ferrobase-migrate/src/{run.rs,lib.rs}` (the callback, the checksum); `crates/ferrobase-build/src/server_module.rs` (the generated entry); `crates/ferrobase-js/src/{call.rs,lease.rs,table.rs,pool.rs,server_module.js,lib.rs}`; `crates/ferrobase-data/src/raw_sql.rs` (`run_unstamped`); `crates/ferrobase/src/{backend.rs,migrate.rs,server_code_settings.rs,main.rs}`; `client/src/server.d.ts` |
| 11 to 20 | Plan 2 | Plan 2 |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `CallEvent::Request { request, text, bytes: Option<Bytes> }`, `RuntimeThread::answer_bytes(call, request, text, bytes)`, `native.requestBytes(text, view)` | Task 2 | 3, 5, 7, 12 |
| `SideKind`, `side_kind(text) -> Option<SideKind>`, `Side` (the in-flight side requests of one attempt), `SideContext { database, pool, ends, streams, fetches }` | Task 2 | 3, 5, 7, 12 |
| `CallStart::clock`, `native.nowMs()` | Task 3 | 4, 9, 12 |
| `StreamTable`, `Incoming`, `Outgoing`, `StreamError` (`pub(crate)`); `pub const CHUNK_BYTES: usize = 64 * 1024` (public, re-exported from `ferrobase_js`: Task 13 in the crate `ferrobase` uses it) | Task 5 (the table), Task 2 (the field) | 7, 12, 13 |
| `web::SCRIPT` (the joined text of `src/web/*.js`) | Task 4 | 5, 6, 7 |
| `Egress`, `EgressSettings { allow: Vec<IpNet>, per_call, connections }`, `egress_refused` | Task 7 | 12, 16 |
| `NewKv`/`KvOp`, `TxRequest::Kv(KvOp)`, `TxReply::Kv(KvAnswer)`, `Database::kv`, `MAX_KV_KEY_BYTES = 512`, `MAX_KV_VALUE_BYTES = 64 * 1024`, `MAX_KV_LIST = 1000` | Task 8 | 9, 12, 14 |
| `CronSpec::parse(&str) -> Result<CronSpec, CronError>`, `CronSpec::next_after(ms) -> Option<i64>`, `RegistrationKind::Cron`, `Registrations::cron`, `Cron` (the scheduler), `Cron::start`, `Cron::planned_for_tests` | Task 9 | 15, 16 |
| `db.aggregate`, the `expand` option of `db.find`, `Database::aggregate_records`, `Database::expand_records`, `TxRequest::Aggregate`, `TxRequest::Find::expand` | Task 10 | 12, 16 |
| `NNNN_<name>.data.ts`, `DataStep` (callback of `ferrobase_migrate::up_with`), `RegistrationKind::MigrationStep`, `CallTarget::MigrationStep { index }`, `Lease::call_target`, `raw_sql::run_unstamped`, `--migration-step-limit-ms` | Task 10b | 16, 20 |
| `RegistrationKind::Route`, `RoutePattern`, `RouteTable`, `RouteMatch`, `Registrations::routes` | Task 11 | 12, 13, 17 |
| `Class::Route`, `TopTarget::Route { index }`, `CallTarget::Route { index }`, `RouteRequest`, `RouteResponse`, `RouteLimits`, `Pool::route(self: &Arc<Self>, request: RouteRequest, limits: RouteLimits) -> RouteResponse`, `RouteIdentity` (in `ferrobase-js`) | Task 12 | 13, 15, 17, 19 |
| `RouteCaller`, `CallerRefusal`, `NoCallers` (in the crate `ferrobase`), `routes_http::router(Arc<RouteService>) -> Router`, `RouteService`, `RouteSettings` | Task 13 | 15, 16, 17 |
| `TokenKey` (trait), `FileTokenKey`, `tokens.sign/verify`, `codes.issue/redeem`, `_route_codes` | Task 14 | 18 |
| `ferrobase test-server`, `ShiftedClock`, `@ferrobase/client/testing` (`startServer`) | Task 15 | 16, 19 |

## Where each part of the spec is

| Spec text | Task |
|---|---|
| 2.2 "Routes": registration, `/api/<package>/`, a signed-in caller by default, `{ public: true }`, `ctx.db`, `ctx.admin.db` | 11, 12, 13; the caller from 1c: 17 |
| 2.2 "a helper for one-time codes and signed tokens" | 14; the key from 1c: 18 |
| 2.2 "Upload and download are streams in a route" | 5 (streams), 12 (body channels), 13 (HTTP) |
| 2.2 "Globals", 6.7 (3b makes `fetch` and the timers work outside a transaction), 7.3 (the table: they throw on a write runtime) | 2 to 7 |
| 2.2 "KV", 6 (`kv` is an export of `ferrobase:server`) | 8 |
| 2.2 "cron" | 9 |
| 2.2 "The test harness", 7.7, 11.6 | 15; with users after 1c: 19 |
| 3 (`expand` and aggregates for `db.as(user)`) | 10 |
| 3 (the TypeScript data step of a migration) | 10b (ruling 2) |
| 7.5 (the wait limit of a route for a place) | 12 |
| 8.6 (the writer scope: `fetch` and the timers throw) | 2, 3, 7 |
| 12.2 (`ferrobase.route`) | 12 |
| 13 (route settings) | 16 |
| 14.1 (`server_busy` of a route) | 12, 13 |
| 15.2 (the network), 15.3 (in a route `ctx.db` is the caller) | 7, 12 |
| 19 (each open question) | Rulings 2 to 37 |

---

## Stage A: the facts

### Task 1: The facts of 3b, and the crates of ruling 24

**Files:**
- Create: `crates/ferrobase-js/tests/facts_3b.rs`, `crates/ferrobase-js/tests/fixtures/url_cases.json`, `crates/ferrobase/tests/facts_3b.rs`
- Modify: `Cargo.toml` (workspace lines), `crates/ferrobase-js/Cargo.toml`, `crates/ferrobase/Cargo.toml` (dev-dependencies only), each call site of `sha2` that the raise to 0.11 breaks, `docs/plans/2026-12-12-js-runtime-3b-facts.md` (section 6)

**Interfaces:**
- Consumes: `RuntimeThread::eval_for_tests`, `RuntimeThread::start_kind` (feature `test-support`); rquickjs `Function`, `ArrayBuffer`, `TypedArray`; facts F1, F31, F43.
- Produces: the workspace lines `hmac = { version = "0.13", features = ["zeroize"] }`, `sha1 = "0.11"`, `sha2 = "0.11"`, `ed25519-dalek = "3.0.0"`, `aes-gcm = "<the version that builds>"`, `reqwest = { version = "=0.13.5", default-features = false, features = ["rustls", "json", "form", "stream"] }`, `ipnet = "2.12.3"`, `subtle = "2.6.1"` (1c's line; Task 14 uses it); the results of facts F46 to F54.

**Test rules:** as in "Global Constraints". The facts tests are tests: they assert. A fact that is false is a failing assertion that the task records and then turns into the assertion of what is true, with a row in the facts file.

- [ ] **Step 1: Check the base.** Run `grep -n "pub const PROTOCOL_VERSION" crates/ferrobase-sync/src/protocol.rs` (expected: 6) and `git merge-base --is-ancestor ae102ecd HEAD && echo ok`. Else STOP and report.
- [ ] **Step 2: Add the crate lines** of "Produces" to `[workspace.dependencies]`, copied from 1c's `Cargo.toml` where 1c has the line (fact F43). Raise `sha2` to 0.11 and fix each call site that does not build (the API of `digest` 0.11: `finalize()` gives an `Array`, use `.as_slice()` or `<[u8; 32]>::from`); do not change a hash value. Pick the newest `aes-gcm` that builds with these lines and write its version into the line. Run `cargo build --workspace`, then the tests of the hashes of each crate that uses `sha2` (`cargo test -p ferrobase-data --test write_keys`, `cargo test -p ferrobase-build --test output --test fingerprint`, `cargo test -p ferrobase-migrate`, `cargo test -p ferrobase-sync --lib`, `cargo test -p ferrobase-react-compiler`): the hashes are the same.
- [ ] **Step 3: Write the facts tests**, one for each row F46 to F54 of the facts file, with the test name of that row. The engine tests use a shared runtime thread with a small bundle; the HTTP tests use a local `tokio::net::TcpListener` on 127.0.0.1 and a hand-written HTTP answer. For F49:

```rust
/// Fact F49: the resolver decides each address of a host name; an IP literal does not reach it.
#[tokio::test]
async fn a_custom_resolver_decides_each_address_but_not_an_ip_literal() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let client = reqwest::Client::builder()
        .dns_resolver(Arc::new(Recording { asked: asked.clone(), answer: "127.0.0.1".parse().unwrap() }))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let served = tokio::spawn(answer_once(listener, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"));
    let by_name = client.get(format!("http://example.invalid:{port}/")).send().await.unwrap();
    assert_eq!(by_name.status(), 204);
    assert_eq!(asked.lock().unwrap().as_slice(), ["example.invalid"]);
    served.await.unwrap();
    // A new listener on a new free port: no second bind of the same port, which another process could take between.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = tokio::spawn(answer_once(listener, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"));
    client.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1, "an IP literal does not reach the resolver");
    served.await.unwrap();
}
```

  For F51, `url_cases.json` holds 40 cases from the WHATWG URL test data (`urltestdata.json`, each with its line number in a field `source`), with `input`, `base` and the expected `href` (or `failure: true`). The test asserts that the file has 40 cases and that the `url` crate gives each expected `href` or failure.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test facts_3b` and `cargo test -p ferrobase --features test-support --test facts_3b`. Expected: each test passes, or fails on its assertion. For each failure: read the reason, record the true fact in the facts file (section 6, the row's result column, with the evidence), change the assertion to the true fact, and name each task that cites the fact. When a false fact changes a design of this plan (F47, F48, F49, F53 or F54), STOP and report to the owner with the facts file.
- [ ] **Step 5: Write the results** into the column "Used by" of section 6 as "true (test …)" or "false: <what is true>".
- [ ] **Step 6: fmt, clippy, commit** `facts: the engine, the HTTP client and the crypto crates of 3b`.

---

## Stage B: the engine of a call, and the web globals

### Task 2: More than one request in flight, and the bytes of a request

**Files:**
- Create: `crates/ferrobase-js/src/side.rs`; `crates/ferrobase-js/tests/side_requests.rs`
- Modify: `crates/ferrobase-js/src/call.rs` (`CallEvent::Request` gets `bytes`), `runtime.rs` (`native.requestBytes`, `answer_bytes`, the memory count of bytes), `shared.rs` (`Place::attempt` serves side requests at the same time), `engine.rs`, `lease.rs` (a write runtime refuses a side request), `server_module.js`, `lib.rs`, `crates/ferrobase-js/Cargo.toml` (`bytes.workspace = true` or `bytes = "1"`, `futures-util.workspace = true`: the crate has neither today)

**Interfaces:**
- Consumes: facts F1, F2, F3, F11 to F14, F47, F48 (bytes from JS: `js_bytes_to_vec`, ruling 38); `Place::attempt`, `CutOnDrop`, `serve_outside`, `RuntimeThread::{answer, cut, call_over}`.
- Produces:

```rust
// call.rs
pub enum CallEvent {
    Started,
    /// A request of the JS. `bytes` is the one buffer that `native.requestBytes` attached; `None` for `native.request`.
    Request { request: u64, text: String, bytes: Option<bytes::Bytes> },
    Ended(CallEnd),
}
// runtime.rs
impl RuntimeThread {
    /// Answers `request` of `call` with `text` and one buffer, which the JS gets as a new `ArrayBuffer`.
    pub fn answer_bytes(&self, call: u64, request: u64, text: String, bytes: Option<bytes::Bytes>) -> Result<(), ThreadGone>;
}
// side.rs
/// The kinds of request that are served at the same time as each other request of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SideKind { Timer, Fetch, BodyRead, BodyWrite, Respond, Cancel }
/// True when `text` is a side request: a JSON object whose `op` is `timer`, `fetch`, `body.read`, `body.write`,
/// `respond` or `cancel`. Task 2 serves only `cancel` and refuses the others with `unavailable_here`; Tasks 3, 5, 7
/// and 12 add their kinds.
pub(crate) fn side_kind(text: &str) -> Option<SideKind>;
/// What a side request may use: the database (for its clock), the pool, the end of the call, the streams and the fetch
/// count of the call.
pub(crate) struct SideContext { pub(crate) database: Option<Arc<Database>>, pub(crate) pool: Weak<Pool>, pub(crate) ends: Instant, pub(crate) streams: StreamTable, pub(crate) fetches: Arc<tokio::sync::Semaphore> }
/// The side requests of one attempt that are in flight, by the handle `h` that the JS gave each one.
pub(crate) struct Side { /* FuturesUnordered of (request, handle, future) */ }
impl Side {
    pub(crate) fn start(&mut self, request: u64, text: &str, bytes: Option<Bytes>, context: &SideContext);
    /// The next answer: (request, text, bytes).
    pub(crate) async fn next(&mut self) -> Option<(u64, String, Option<Bytes>)>;
    /// Drops each future in flight (at the end of the attempt).
    pub(crate) fn clear(&mut self);
}
// StreamTable, Incoming, Outgoing: declared here as empty types with `StreamTable::default()`; Task 5 fills them.
```

JS: `native.requestBytes(text, view) -> Promise<[string, ArrayBuffer | null]>` (`view` an `ArrayBuffer`, a typed array or a `DataView`, or `undefined`). Each side request text has `op` and `h` (a number that the JS half makes, unique in the call). `{ op: 'cancel', h }` ends the side request with the handle `h`: its own promise gets `{ "cancelled": true }`, and the cancel gets `{ "done": true }`.

**Rules:**
- In `Place::attempt`, the `select!` loop gets a third source, `side.next()`. A request for which `side_kind` gives a kind goes to `side.start(...)` and the loop goes on at once; its answer goes out through `answer_bytes` when it comes. A request of the database primitive is served as in 3a: the loop awaits it before it takes the next event (fact F2), but `side.next()` stays in the `select!` of that wait, so a side answer is not held by a database request. At the end of the attempt (each `return`), `side.clear()` drops each side future before the cut: no side answer reaches a call after its end.
- The bytes of an answer count with `took_answer(call, bytes)` (fact F13), and the bytes of a request count against the call's memory where the engine copies them out of JS. An answer whose bytes pass the limit ends the call `OutOfMemory`.
- On a write runtime (a guard or a hook), each side request is refused with `unavailable_here`: "fetch, the timers and the body streams do not work in a guard or a hook: the hook holds a write runtime". In the writer scope of a call on a shared thread (`CallScope::InTransaction`), each side request but `cancel` is refused with `unavailable_here` and the message of spec 8.6 ("<name> is not available while a transaction is open: the call holds the single writer") (ruling 34: `timer`, `fetch`, `body.read`, `body.write` and `respond` each wait on the network or on a peer).
- A call that awaits only side requests is not `NeverEnds` (a side request is a request in flight, fact F14).
- **The end of a call (ruling 17).** When the promise of the call settles, a side request of the kind `Timer` that is in flight does not count as work in flight: the call does not end `Floating` for it, and no `floating_promise` event is logged. Each other side request in flight (`Fetch`, `BodyRead`, `BodyWrite`) counts: the call ends `Floating`, with the event, as in 3a. `side.clear()` drops each of them.
- **The state before the code (for a red on an assertion).** The first commit of this task's names answers each side request at once in the loop with a refusal (`unavailable_here`, "not built"), not through the serial path of the database primitive, so that S1 fails on its order assertion and not by the hang guard.
- `CallEvent::Request` with `bytes` is the one shape: each existing match on it adds `..` or the field.
- Test functions (feature `test-support`), added to `__test` of the JS half: `__test.side(op)` sends the side request `{ op, h }` and gives its answer text; `__test.echoBytes(view)` sends `{ "op": "test.echo", "h" }` with the bytes of `view`, and the test server of the pool answers with the same bytes (the kind `test.echo` is a side kind only in a build with the feature). Task 5 adds `__test.incoming(chunks)` and `__test.outgoing()` in the same way.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/side_requests.rs` (helpers: `tests/support/mod.rs` `Driver`, `Gate`, `HANG_GUARD`; a job function through `Pool::run_for_tests`; a test-only side kind is not needed: the test uses `cancel` and the `__test.wait` request):
  - S1 `a_side_request_is_answered_while_a_database_request_waits`: the collection `notes/authors` has a `before` hook that waits at the gate `hold` (`Pool::gate_hooks_for_tests("hold")`). A job starts `db.create('notes/authors', …)` with no `await`, then sends a side `cancel` of an unknown handle (`__test.side('cancel')`) and awaits it, then calls `__test.mark('cancel-answered')`, then awaits the create and calls `__test.mark('write-answered')`. The test waits for the request `mark:cancel-answered` (`Pool::wait_for_request_for_tests`) while the gate is closed, then opens the gate. Assert the order of the two marks in `Pool::requests_for_tests()`: `mark:cancel-answered` before `mark:write-answered`, and that the cancel answer is `{ "done": true }`. Before the change, the stub's answer is the refusal, so the answer assertion fails.
  - S2 `bytes_go_out_with_a_request_and_come_back_with_an_answer`: a test side kind is served by the test server of the pool (`__test.echoBytes(view)`, a new test native that sends `requestBytes('{"op":"test.echo"}', view)` and the test server answers with the same bytes): 100,000 bytes go out and come back equal; the answer is an `ArrayBuffer`.
  - S3 `answer_bytes_over_the_memory_limit_end_the_call_out_of_memory`: `shared_call_memory_bytes: 16 MiB`; the test server answers an echo with 17 MiB: the call ends `CallError::OutOfMemory`; the next call on the thread works.
  - S4 `a_side_request_in_a_hook_is_unavailable_here`: a `before` hook calls `native`-backed `cancel` through a test export of the JS half (`__test.side('cancel')`): the write fails with `server_error`, and the `error` event holds `unavailable_here` and "a guard or a hook".
  - S5 `each_side_request_but_cancel_in_db_transaction_is_unavailable_here`: inside `db.transaction` a job sends `__test.side(op)` for `timer`, `fetch`, `body.read`, `body.write` and `respond`; each thrown error has `code === 'unavailable_here'` and the message names "the single writer"; `__test.side('cancel')` is answered. The twin: the same `timer` request outside the transaction is not refused with that message (it gets `unavailable_here` with the text "Task 3 adds the timers" in this task, and Task 3 changes the twin).
  - S6 `no_side_answer_reaches_a_call_after_its_end`: a job sends a side request (`test.echo`) that the test server holds, then returns; the call ends `Floating` and the log has one `floating_promise` event; the test then lets the test server answer: `RuntimeThread::answer_bytes` gives no error and no JS runs (a mark that the answer's handler would make is absent; its twin, with the call still waiting, sees the mark).
  - Each test of this task that blocks on a count or a request of the pool is `#[tokio::test(flavor = "multi_thread")]` (Global Constraints).
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test side_requests`. Expected: S1 to S6 fail on their assertions (the new names exist with bodies that refuse each request).
- [ ] **Step 3: Implement** the event field, the native function, `answer_bytes`, `Side`, the third source of the loop, the refusals, and the memory count.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test side_requests --test shared_pool --test shared_threads --test primitives --test engine --test after --test jobs`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: side requests of a call run at the same time, and bytes cross with a request`.

### Task 3: The timers

**Files:**
- Create: `crates/ferrobase-js/src/timers.rs`, `crates/ferrobase-js/src/web/timers.js`; `crates/ferrobase-js/tests/timers.rs`
- Modify: `crates/ferrobase-js/src/side.rs` (`SideKind::Timer`), `call.rs` (`CallStart::clock`), `shared.rs` (`Place::attempt` sets `clock`), `runtime.rs` (`native.nowMs`; the evaluation of `web/timers.js`), `server_module.js` (the timer globals of fact F7 go: `web/timers.js` sets them; until Task 4 makes the web script, the runtime evaluates `web/timers.js` through `include_str!`: see the rules)

**Interfaces:**
- Consumes: `Side`, `SideContext` (Task 2); `Clock::sleep_until`, `Database::clock()` (fact F16).
- Produces: the globals `setTimeout(fn, ms, ...args)`, `setInterval`, `clearTimeout`, `clearInterval`; the side request `{ op: 'timer', h, at }` (answered `{ "fired": true }` when `clock.now_ms() >= at`); the field `CallStart::clock: Option<Arc<dyn ferrobase_data::Clock>>` (`Place::attempt` sets it from the attached database; `None` on a write runtime and before an attach) and the native `native.nowMs()` (the clock's `now_ms()`, or `Date.now()` of the engine when `clock` is `None`).

**Rules:**
- The JS half reads the time of a timer from `native.nowMs()`, not from `Date.now()`, so a `TestClock` moves the timers. `ms` is `Number(ms)`; `NaN`, a negative value and a value below 0 count as 0; a value above 2^31 − 1 counts as 1 (the rule of Node's timers, which server code from npm expects; the HTML rule converts through WebIDL `long`, pre-flight N22). A timer id is a positive integer, unique in the call.
- `setInterval` sends one `timer` request for each period. A callback that throws is reported as an uncaught error of the call (the call ends with that throw, as a rejection with no handler does in 3a).
- In a guard, a hook and the writer scope, each of the four functions throws `unavailable_here` (Task 2's rule), also `clearTimeout`. At load they throw `unavailable_here` (spec 6.1).
- A timer that is pending at the end of its call is dropped by `side.clear()`, with no `Floating` end and no log event (ruling 17; Task 2's rule of the end of a call).
- Until Task 4, the runtime evaluates `web/timers.js` as a plain script right before the module text (one `include_str!`); Task 4 replaces that with `web::SCRIPT`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/timers.rs` (a pool attached to a database with a `TestClock` at 0; a job through `Pool::run_for_tests`; the test moves the clock only after `Pool::wait_for_request_for_tests("\"op\":\"timer\"")`):
  - M1 `a_timeout_fires_when_the_clock_reaches_it`: the job awaits `new Promise((r) => setTimeout(r, 1000))` and returns `'done'`; the test sees the timer request, advances the clock by 999 ms (the call has not ended: `wait_for_counts(|c| c.shared_calls == 1)`), then by 1 ms: the call gives `"done"`.
  - M2 `clear_timeout_stops_a_timer`: two timers of 10 ms; the first clears the second; after the advance the job returns the list of fired ids: only the first.
  - M3 `an_interval_fires_each_period_until_it_is_cleared`: an interval of 100 ms clears itself at its third run; the test advances 100 ms three times, each after it sees the next timer request; the job returns 3.
  - M4 `the_order_of_timers_with_one_end_is_the_order_of_their_creation`.
  - M5 `a_pending_timer_at_the_end_of_a_call_is_dropped_with_no_event`: the job sets a timer of 1 s and returns; the call gives its result; the log has no `floating_promise` event for it (`ferrobase_testlog::capture`); a later advance runs no JS (the twin with an awaited timer runs).
  - M6 `timers_throw_at_load_in_a_hook_and_in_a_transaction` (three bundles; each error has `code === 'unavailable_here'`).
  - M7 `ms_that_is_nan_negative_or_too_large_counts_as_the_rule_says`: `NaN` and `-5` fire at an advance of 0; `2 ** 31` fires at 1 ms.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test timers`. Expected: the assertions fail (the globals still throw `unavailable_here`).
- [ ] **Step 3: Implement.** Change the twin of Task 2's S5 to expect a timer that works outside the transaction.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test timers --test side_requests --test primitives`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: timers on the clock of the database`.

### Task 4: The web script: URL, URLSearchParams, events, abort, structuredClone, atob and btoa

**Files:**
- Create: `crates/ferrobase-js/src/web/{prelude.js,dom.js,url.js,clone.js,base64.js}`, `crates/ferrobase-js/src/web_natives.rs`; `crates/ferrobase-js/tests/web_globals.rs`
- Modify: `crates/ferrobase-js/src/runtime.rs` (evaluate `web::SCRIPT` before the module), `server_module.js` (no global of the web script is set twice), `lib.rs` (`mod web` with `pub(crate) const SCRIPT: &str = concat!(include_str!("web/prelude.js"), …)`)

**Interfaces:**
- Consumes: facts F7, F8, F46, F51; `web/timers.js` (Task 3).
- Produces: `web::SCRIPT`, in this fixed order: `prelude.js`, `dom.js`, `timers.js`, `url.js`, `clone.js`, `base64.js` (Tasks 5, 6 and 7 add `streams.js`, `blob.js`, `body.js`, `request.js`, `subtle.js`, `fetch.js` after them); the natives `native.urlParse(input, base)` (`{ href, protocol, username, password, host, hostname, port, pathname, search, hash, origin }` or `null`), `native.urlSet(href, part, value)`, `native.formDecode(text)`, `native.formEncode(pairs)`.

**Rules:**
- `prelude.js` reads `globalThis.__ferrobaseNative` (it does not delete it; `server_module.js` deletes it, fact F8) and captures the intrinsics that the web script uses, in the style of `server_module.js` (`uncurry`, captured `Reflect` and prototype methods), so that server code that changes a prototype cannot change a global of the web script.
- `dom.js`: `DOMException` stays the engine's (fact F46 confirms the engine has it); `Event`, `EventTarget` (`addEventListener` with `once` and `signal`, `removeEventListener`, `dispatchEvent`), `AbortSignal` (`aborted`, `reason`, `throwIfAborted`, `onabort`, `AbortSignal.abort`, `AbortSignal.timeout(ms)` on the timers of Task 3, `AbortSignal.any`), `AbortController`. `AbortSignal.timeout` rejects with a `TimeoutError` `DOMException`.
- `url.js`: `URL` (each part a getter and a setter through `native.urlSet`; `URL.canParse`, `URL.parse`, `searchParams` live), `URLSearchParams` (from a string, a sequence of pairs, or a record; `append`, `delete`, `get`, `getAll`, `has`, `set`, `sort`, `toString`, iteration, `size`). The parse is the `url` crate (fact F51).
- `clone.js`: `structuredClone(value)` for the types of the HTML algorithm that the engine has: primitives, `Boolean`/`Number`/`String` objects, `Date`, `RegExp`, `ArrayBuffer`, each typed array and `DataView`, `Map`, `Set`, `Array`, plain objects, `Error` types, and cycles; a function, a symbol, a `WeakMap`, a `Promise` and a class instance with private state throw a `DataCloneError` `DOMException`. The `transfer` option throws `DataCloneError` (no transfer in 3b).
- `base64.js`: `atob` and `btoa` with the forgiving base64 of the HTML spec; a character above 0xFF in `btoa` throws an `InvalidCharacterError` `DOMException`.
- Each global is set as a writable, configurable, non-enumerable property, as fact F7's list does.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/web_globals.rs` (each test runs a job that returns a JSON result; one table test for each global):
  - G1 `url_gives_the_whatwg_parts_for_the_fixture`: the 40 cases of `url_cases.json` run in JS through `new URL(input, base)`; the result has 40 entries and each `href` (or the `TypeError`) is the expected one.
  - G2 `url_setters_and_search_params_stay_in_step`: set `pathname`, `search`, `hash`, `port`; `searchParams.append` changes `search`; `URL.canParse('nope')` is false.
  - G3 `url_search_params_parse_and_serialize_form_text`: `'a=1&a=2&b=%20x+y'` gives `getAll('a') == ['1','2']`, `get('b') == ' x y'`; `toString()` of `{ q: 'a b&c' }` is `q=a+b%26c`.
  - G4 `event_target_calls_listeners_in_order_once_and_after_removal_not_at_all`: three listeners, one with `once: true` and one removed after the first dispatch; two dispatches give the calls `a, b, c, a, c`.
  - G5 `abort_controller_aborts_with_a_reason_and_signal_any_follows_the_first`.
  - G6 `abort_signal_timeout_aborts_when_the_clock_reaches_it` (a `TestClock` advance after the timer request is seen).
  - G7 `structured_clone_copies_cycles_maps_dates_and_buffers_and_refuses_a_function`.
  - G8 `atob_and_btoa_follow_the_forgiving_rule`: `atob(' YQ== ')` is `'a'`; `atob('a')` throws `InvalidCharacterError`; `btoa('Ā')` throws.
  - G9 `a_changed_prototype_does_not_change_a_global`: server code sets `Array.prototype.push = null` and `String.prototype.slice = null` at load; `new URL('https://a.example/x?y=1').searchParams.get('y')` is still `'1'`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test web_globals`. Expected: each test fails on its assertion (`URL` is not defined: the job throws a `ReferenceError`, which the assertion on the result reads).
- [ ] **Step 3: Implement** the files, `web_natives.rs` and the order of evaluation.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test web_globals --test timers --test load --test primitives`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: the web script with URL, events, abort, structuredClone, atob and btoa`.

### Task 5: Streams, Blob, Headers, Request and Response

**Files:**
- Create: `crates/ferrobase-js/src/web/{streams.js,blob.js,body.js,request.js}`; `crates/ferrobase-js/tests/web_bodies.rs`
- Modify: `crates/ferrobase-js/src/side.rs` (`StreamTable`, `body.read`, `body.write`), `runtime.rs` (the order of `web::SCRIPT`)

**Interfaces:**
- Consumes: `Side`, `SideContext`, `native.requestBytes` (Task 2); `web::SCRIPT` (Task 4).
- Produces:

```rust
/// The largest chunk of a body that crosses one request or one answer.
pub const CHUNK_BYTES: usize = 64 * 1024; // re-exported from `lib.rs`: Task 13 (crate `ferrobase`) cuts frames with it
/// The body streams of one call, by their id (a number that Rust makes).
#[derive(Default, Clone)]
pub(crate) struct StreamTable { /* Arc<Mutex<…>> */ }
/// A stream whose bytes come from Rust (a route's request body, a fetch answer): the JS reads it with `body.read`.
pub(crate) struct Incoming { pub(crate) chunks: tokio::sync::mpsc::Receiver<Result<Bytes, StreamError>>, pub(crate) limit: u64, pub(crate) seen: u64 }
/// A stream whose bytes go to Rust (a route's answer body, a fetch request body): the JS writes it with `body.write`.
pub(crate) struct Outgoing { pub(crate) chunks: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>> }
impl StreamTable {
    pub(crate) fn add_incoming(&self, stream: Incoming) -> u64;
    pub(crate) fn add_outgoing(&self, stream: Outgoing) -> u64;
}
/// Why an incoming stream ended early: `too_large` (the limit), `cut` (the peer went away), `aborted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamError { TooLarge { limit: u64 }, Cut, Aborted }
```

  Side requests: `{ op: 'body.read', h, stream }` → `{ "done": false }` with one chunk of at most `CHUNK_BYTES` as bytes, or `{ "done": true }`, or `{ "error": { "code": "too_large" | "cut" | "aborted" } }`; `{ op: 'body.write', h, stream, end }` with one chunk → `{ "done": true }` when the receiver took it (the bounded channel of 4 chunks gives back-pressure), or `{ "error": { "code": "cut" } }` when the receiver is gone.

**Rules:**
- `streams.js`: `ReadableStream` with an underlying source (`start`, `pull`, `cancel`), a high-water mark in chunks, `getReader()` (a default reader: `read`, `releaseLock`, `cancel`, `closed`), `locked`, `cancel`, `tee`, `[Symbol.asyncIterator]` and `values({ preventCancel })`, and `ReadableStream.from(iterable)`. A Rust-backed stream is a `ReadableStream` whose `pull` sends `body.read`. No byte stream mode, no `pipeThrough`; `pipeTo` takes only an `Outgoing` sink of Rust (an internal function of the web script), else it throws a `TypeError` ("WritableStream is not in this server").
- `blob.js`: `Blob` (parts of strings, buffers, views and blobs; `size`, `type`, `slice`, `arrayBuffer`, `text`, `bytes`, `stream`). In memory only.
- `body.js`: the body mixin for `Request` and `Response`: `body` (a `ReadableStream` or `null`), `bodyUsed`, `arrayBuffer`, `bytes`, `blob`, `json`, `text`. A body is used one time: a second read throws `TypeError`. `formData()` throws `TypeError` ("FormData is not in this server"; ruling 15). The `Headers` class is here: a guard (`immutable`, `request`, `response`, `none`), lowercase names, `append` joins with `, `, `getSetCookie`, iteration in name order; a name or a value that is not valid throws `TypeError`.
- `request.js`: `Request(input, init)` (`method` in upper case for the six standard methods, `url`, `headers`, `body`, `signal`, `redirect`, `clone`), `Response(body, init)` (`status` 200 to 599 else `RangeError`, `statusText`, `headers`, `ok`, `redirected`, `type`, `url`, `clone`), `Response.json(data, init)`, `Response.redirect(url, status)`, `Response.error()`. A body init can be a string, an `ArrayBuffer`, a view, a `Blob`, `URLSearchParams` (with its content type) or a `ReadableStream`. `clone()` of a body uses `tee`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/web_bodies.rs` (a pure-JS test of each class runs in a job; the Rust-backed streams use a test kind of the pool's test server that makes an `Incoming` of given chunks, `__test.incoming([...])`, and an `Outgoing` whose chunks the test reads, `__test.outgoing()`):
  - B1 `a_readable_stream_reads_its_chunks_in_order_and_ends`.
  - B2 `tee_gives_two_readers_the_same_chunks`.
  - B3 `an_incoming_stream_reads_rust_chunks_and_stops_at_its_limit`: three chunks of 40 KiB with a limit of 100 KiB: two reads give 80 KiB, the third read rejects with a `FerrobaseError` whose `code` is `too_large` and whose `cause` is a `TypeError` (pre-flight N20: so that the end of a route call carries the code, Task 12).
  - B4 `an_outgoing_stream_writes_with_back_pressure`: the JS writes 10 chunks; the test reads them one at a time and sees the order; the JS's fifth write waits until the test reads the first (the request of the fifth write is seen before its answer: `Pool::requests_for_tests`).
  - B5 `headers_are_case_insensitive_and_join_repeated_values`.
  - B6 `a_body_is_read_one_time`.
  - B7 `response_json_sets_its_content_type_and_status_range_is_checked`.
  - B8 `request_and_response_clone_their_bodies`.
  - B9 `form_data_throws_a_type_error_that_names_the_server`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test web_bodies`. Expected: each test fails on its assertion.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test web_bodies --test web_globals --test side_requests`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: streams, Blob, Headers, Request and Response`.

### Task 6: `crypto.subtle`

**Files:**
- Create: `crates/ferrobase-js/src/web_crypto.rs` (not `subtle.rs`: Task 14 adds the crate `subtle` to this crate), `crates/ferrobase-js/src/web/subtle.js`; `crates/ferrobase-js/tests/subtle.rs`
- Modify: `crates/ferrobase-js/src/runtime.rs` (the natives), `server_module.js` (the `crypto` object of 3a gets `subtle`), `crates/ferrobase-js/Cargo.toml` (`hmac`, `sha1`, `sha2`, `aes-gcm`, `ed25519-dalek`)

**Interfaces:**
- Consumes: fact F52; `web::SCRIPT`.
- Produces: `crypto.subtle` with the methods and the algorithms of ruling 16; `CryptoKey` (`type`, `extractable`, `algorithm`, `usages`); the natives `native.subtle(op, json, view) -> [string, ArrayBuffer | null]` (synchronous: each operation is small and bounded by its input size, which the call's memory bounds); the methods return promises.

**Rules:**
- The key material of a `CryptoKey` stays in Rust: the JS object holds an id of a key table of the runtime, and the bytes go out only through `exportKey` of an extractable key. The key table belongs to the call runtime and is dropped with it.
- Each algorithm name is matched without case. Each other algorithm (and `deriveKey`, `deriveBits`, `wrapKey`, `unwrapKey`) rejects with a `NotSupportedError` `DOMException` that names the algorithm.
- HMAC `verify` compares in constant time (the `verify_slice` of `hmac`). AES-GCM takes `iv` of 12 bytes (else `OperationError`), `additionalData`, and `tagLength` 128 only. A decrypt with a wrong tag rejects with `OperationError`.
- A usage that the key does not have rejects with `InvalidAccessError`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/subtle.rs`: the published vectors of fact F52 through JS (SHA-1/256/384/512 of `"abc"`; RFC 4231 cases 1 and 2; one NIST GCM vector; RFC 8032 test 1), one test for each; C5 `a_wrong_tag_rejects_with_operation_error`; C6 `an_unknown_algorithm_rejects_with_not_supported_error`; C7 `a_key_that_is_not_extractable_cannot_be_exported`; C8 `a_usage_that_the_key_lacks_rejects_with_invalid_access_error`; C9 `generate_key_then_sign_and_verify_round_trips`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test subtle`. Expected: assertion failures (`crypto.subtle` is undefined).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test subtle --test web_globals`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: crypto.subtle for digests, HMAC, AES-GCM and Ed25519`.

### Task 7: `fetch`, with the egress limits **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/fetch.rs`, `crates/ferrobase-js/src/egress.rs`, `crates/ferrobase-js/src/web/fetch.js`; `crates/ferrobase-js/tests/fetch.rs`
- Modify: `crates/ferrobase-js/src/side.rs` (`SideKind::Fetch`), `pool.rs` (`PoolSettings::egress`), `lib.rs`, `crates/ferrobase-js/Cargo.toml` (`reqwest`, `ipnet`, `url`)

**Interfaces:**
- Consumes: facts F49, F50, F53; `Side`, `StreamTable`, `Incoming`, `Outgoing` (Tasks 2, 5); `Request`, `Response`, `AbortSignal` (Tasks 4, 5).
- Produces:

```rust
/// The limits of `fetch` (ruling 18).
#[derive(Debug, Clone)]
pub struct EgressSettings {
    /// The ranges that are open though they are not public (`--fetch-allow-cidr`). Empty by default.
    pub allow: Vec<ipnet::IpNet>,
    /// The fetches in flight for one call: 8.
    pub per_call: usize,
    /// The connections in the process: 256.
    pub connections: usize,
}
/// The HTTP client of server code, with its resolver and its limits; one for each pool.
pub(crate) struct Egress { /* reqwest::Client, the settings, a Semaphore of connections */ }
impl Egress {
    pub(crate) fn new(settings: &EgressSettings) -> Result<Egress, PoolError>;
    /// True when `ip` may be reached: a public address, or one in `allow`.
    pub(crate) fn allowed(&self, ip: std::net::IpAddr) -> bool;
}
/// The code of a refused address in the `cause` of the `TypeError` of `fetch`.
pub(crate) const EGRESS_REFUSED: &str = "egress_refused";
// PoolSettings gets `pub egress: EgressSettings` (Default: no range, 8, 256).
```

  The side request `{ op: 'fetch', h, method, url, headers: [[name, value]], body: 'none' | 'bytes' | <outgoing stream id>, redirect: 'follow' | 'manual' | 'error' }` with the body bytes attached → `{ status, statusText, headers, url, redirected, body: <incoming stream id> | null }`, or `{ "error": { "code", "message" } }`.

**Rules:**
- `egress.rs` holds the one function that decides an address (`allowed`) with the list of ruling 18, for IPv4 and IPv6, with the IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible and NAT64 (`64:ff9b::/96`) forms read as their IPv4 address. A table test covers each range, one address inside and one just outside.
- The resolver of the client (`reqwest::dns::Resolve`) resolves with tokio's `lookup_host`, drops each address that `allowed` refuses, and fails when none is left (`egress_refused`, with the host name and no address in the message). An IP literal in the URL is checked before the request (fact F49).
- The client has `redirect::Policy::none()` (fact F50). `fetch.rs` follows a redirect itself: at most 20; each hop is a new request through the same checks; a `303`, and a `301`/`302` of a `POST`, become a `GET` with no body; a hop to another origin drops `Authorization`; `redirect: 'manual'` gives the 3xx answer, `redirect: 'error'` rejects with a `TypeError`. A stream body that a redirect would send again rejects with a `TypeError`.
- Only `http:` and `https:` URLs; `data:`, `blob:`, `file:` and each other scheme reject with a `TypeError` (`cause.code` `scheme_refused`).
- A fetch takes one permit of the call (`SideContext::fetches`, `per_call`) and one of the process (`connections`); the ninth fetch of a call waits for a permit. The request ends at the end of the call (its future is dropped by `side.clear()`) and at an abort of its `signal` (the JS sends `cancel` with the handle of the fetch; the promise rejects with the signal's reason, an `AbortError` `DOMException` by default).
- The answer body is an `Incoming` with no byte limit of its own: the JS reads it in chunks, and each chunk counts against the call's memory (fact F13). The request body is bytes (with the request) or an `Outgoing` that the JS writes.
- No cookie store; the default `User-Agent: ferrobase` when the request has none; `Host`, `Connection`, `Content-Length`, `Transfer-Encoding`, `Upgrade` and `Proxy-*` headers of the JS are dropped (forbidden request headers of the Fetch standard that a server needs to drop).
- A `fetch` in a guard, a hook or the writer scope throws `unavailable_here` (Task 2). At load it throws `unavailable_here`.
- The log: one `debug` event `fetch` with the method, the scheme, the host name, the status and the time; never the path, the query, a header or the body.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/fetch.rs`. The tests run a local HTTP server (axum on 127.0.0.1) and open its range with `EgressSettings { allow: vec!["127.0.0.1/32".parse().unwrap()], .. }`, except the tests of a refusal, which use the default settings:
  - W1 `egress_allows_public_addresses_and_refuses_each_listed_range` (a table of 40 addresses or more over `Egress::allowed`, with `2002::/16` and `2001::/32` (6to4, Teredo); the list is not empty).
  - W1b `a_dns_answer_with_a_public_and_a_private_address_keeps_only_the_public_one` (a unit test of the resolver's filter).
  - W2 `a_fetch_gets_status_headers_and_body`: `GET /hello` gives 200, a header, and `await res.text() === 'hello'`; a `POST` with a JSON body is echoed.
  - W3 (Review Focus 1) `a_fetch_to_a_host_whose_address_is_private_is_refused_and_no_connection_is_made`: default settings; a test resolver hook (`Egress::with_resolver_for_tests`) maps `inside.example` to 127.0.0.1 where a listener counts its accepts; `fetch('http://inside.example:<port>/')` rejects with a `TypeError` whose `cause.code` is `egress_refused`; the listener counted 0 accepts; the twin with the range open counts 1.
  - W4 `an_ip_literal_of_a_private_range_is_refused` (`http://127.0.0.1:<port>/`, `http://[::1]:<port>/`, `http://[::ffff:127.0.0.1]:<port>/`, `http://169.254.169.254/`, and the numeric forms `http://2130706433:<port>/` and `http://0x7f.1:<port>/`).
  - W5 (Review Focus 1) `a_redirect_to_a_private_address_is_refused`: the test server is on 127.0.0.1 with `allow: 127.0.0.1/32` (only `127.0.0.1` is up on the loopback of macOS) and answers `302 Location: http://[::1]:<port>/`, where a counting listener on `[::1]` waits; the fetch rejects with `egress_refused`; the listener counted 0 accepts. (If the machine has no IPv6 loopback, the test fails with that message: it is not skipped.)
  - W6 `redirects_follow_at_most_twenty_and_manual_gives_the_3xx`, and a redirect to `file:///etc/passwd` rejects with `scheme_refused`.
  - W13 `a_proxy_of_the_environment_is_not_used`: in a child process (`support::in_child`) with `HTTP_PROXY` and `HTTPS_PROXY` set to a counting listener, a fetch of `http://inside.example/` (mapped to 127.0.0.1) rejects with `egress_refused`, and the proxy counted 0 accepts.
  - W14 `a_redirect_to_another_origin_drops_the_credentials`: the server on port A answers `302` to the same server on port B; the request at B has no `Authorization`, `Cookie` or `Proxy-Authorization`; the twin, a redirect to the same origin, keeps `Authorization`.
  - W7 `the_ninth_fetch_of_a_call_waits_for_a_permit`: the test server holds each request at a gate; the job starts 9 fetches; the server sees 8 requests (`wait_for` on its count); the test opens one gate; then the ninth arrives.
  - W8 `an_abort_rejects_with_abort_error_and_closes_the_request`: the server holds the request; the job aborts after the server saw it; the promise rejects with `AbortError`; the server sees its connection close.
  - W9 `a_response_body_streams_in_chunks_and_counts_against_the_call_memory`: a 20 MiB answer read with `arrayBuffer()` ends the call `OutOfMemory` (16 MiB); read in chunks with a reader that drops each chunk, it ends with the byte count.
  - W10 `fetch_is_unavailable_in_a_hook_and_in_db_transaction`.
  - W11 `a_scheme_that_is_not_http_is_refused` (`file:///etc/passwd`, `data:text/plain,x`).
  - W12 `forbidden_request_headers_are_dropped`: the server reads the request: no `Proxy-Authorization`, `Host` is the URL's host.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test fetch`. Expected: assertion failures (`fetch` throws `unavailable_here`).
- [ ] **Step 3: Implement.** The client is built with `no_proxy()` (ruling 18). Apply three mutations by hand, one at a time: make `allowed` return true for loopback (W3, W4 and W5 fail); remove `no_proxy()` (W13 fails); keep `Authorization` on each hop (W14 fails); revert each. Write the results in the commit message body.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test fetch --test side_requests --test web_bodies`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: fetch, with the egress limits` (the body lists each check and its test).

---

## Stage C: KV, cron, and the reads of a user

### Task 8: KV **[Security]**

**Files:**
- Create: `crates/ferrobase-data/src/kv.rs`; `crates/ferrobase-data/tests/kv.rs`; `crates/ferrobase-js/tests/kv.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`open_writer_connection` makes `_kv`; `WriterCommand::Kv`; the trim), `session.rs` (`TxRequest::Kv`, `TxReply::Kv`), `tx.rs`, `lib.rs`; `crates/ferrobase-js/src/primitives.rs` (the route of a `kv` request), `lease.rs` (a guard refuses it), `server_module.js` (`export const kv`); `client/src/server.d.ts`, `client/tests/server-types.test.ts`

**Interfaces:**
- Consumes: facts F19, F21, F22, F23; `CallScope`, `serve_outside`, `hook_request`; the strict JSON writer of the JS half (3a, Task 13: `recordValue`).
- Produces:

```rust
pub const MAX_KV_KEY_BYTES: usize = 512;
pub const MAX_KV_VALUE_BYTES: usize = 64 * 1024;
pub const MAX_KV_LIST: usize = 1000;
/// One KV operation of the package `package` (ruling 21).
#[derive(Debug, Clone, PartialEq)]
pub enum KvOp {
    Get { package: String, key: String },
    /// `value` is JSON text; `ttl_ms` 1 to 30 days, or none; `if_absent`: set only when no live row has the key.
    Set { package: String, key: String, value: String, ttl_ms: Option<i64>, if_absent: bool },
    Delete { package: String, key: String },
    /// Keys that start with `prefix` and sort after `after`, in key order, at most `limit` (1 to `MAX_KV_LIST`).
    List { package: String, prefix: String, after: Option<String>, limit: usize },
}
#[derive(Debug, Clone, PartialEq)]
pub enum KvAnswer { Value(Option<String>), Set(bool), Deleted(bool), Keys(Vec<(String, String)>) }
// TxRequest::Kv(KvOp); TxReply::Kv(KvAnswer)
impl Database {
    /// One KV operation outside a transaction: a read on a reader connection; a write in its own small transaction on
    /// `_kv` only, with no sequence number and no `Commit`, with the claim of its request.
    pub fn kv(&self, op: KvOp, claim: Option<Arc<WriteClaim>>) -> Result<KvAnswer, DbError>;
}
```

  JS (`ferrobase:server`): `kv.get(key)`, `kv.set(key, value, { ttl, ifAbsent })` (gives `true` when it set), `kv.delete(key)` (gives `true` when a row was deleted), `kv.list({ prefix, after, limit })` (gives `[{ key, value }]`). The request is `{ op: 'kv', name, view, as: null, kind, key, value, ttl, ifAbsent, prefix, after, limit }`, with `view: 'tx'` while a transaction of the call is open and `view: 'ctx'` else, as `jobs.enqueue` sends (`server_module.js:374`; 3a's `parse` refuses a request with no view); the package is not in the request (a `package` field that the text has is ignored): Rust adds `app` (a constant `APP_PACKAGE` of `primitives.rs`, which sub-project 4 replaces with the package of the call).

**Rules:**
- The table: `CREATE TABLE IF NOT EXISTS _kv (package TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, expires_at INTEGER, updated_at INTEGER NOT NULL, PRIMARY KEY (package, key)) STRICT, WITHOUT ROWID;` and `CREATE INDEX IF NOT EXISTS _kv_expires ON _kv (expires_at) WHERE expires_at IS NOT NULL;`
- A row with `expires_at <= now` (the writer's clock) is not live: a get gives `null`, a list skips it, `ifAbsent` treats it as absent, and a set replaces it. The writer's trim deletes the rows that are not live (one statement in `trim`, fact F23).
- The checks, in the JS half and again in Rust: the key is a string of 1 to 512 bytes of UTF-8 with no lone surrogate (`invalid_row`, `field: 'key'`); the value passes the strict JSON writer and is at most 64 KiB as UTF-8 (`invalid_row`, `field: 'value'`); `ttl` is a finite number from 1 to 30 days in ms (else `TypeError`); `limit` is a whole number from 1 to 1,000 (else `TypeError`); `prefix` and `after` are strings of at most 512 bytes.
- A list with `prefix` uses `key >= ?prefix AND key < ?upper` where `upper` is the prefix with its last code point raised (computed in Rust; a prefix of only U+10FFFF code points has no upper bound and uses `key >= ?prefix` with a check in Rust). No `LIKE`.
- Where it runs: in a `before` or `beforeCommit` hook and in `db.transaction`, a KV request is a `TxRequest::Kv` on the open transaction, and a set or a delete counts as a change of the transaction (as an enqueue does: `Batch::kv_written`, and `commits` reads it). In a call on a shared thread outside a transaction, `Database::kv`. In a guard: `unavailable_here` ("a guard reads the request; it cannot read or change KV"). At load: `unavailable_here`.
- No client frame reads `_kv` (it is not a collection); raw SQL cannot read or write it (fact F19); a test holds each of the two.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase-data/tests/kv.rs`:
  - `a_value_set_outside_a_transaction_is_read_back_and_takes_no_seq`.
  - `if_absent_sets_only_once_and_an_expired_row_counts_as_absent` (a `TestClock`).
  - `a_ttl_hides_the_row_at_its_end_and_the_trim_deletes_it`.
  - `list_gives_keys_with_the_prefix_in_order_after_the_cursor_and_skips_expired_rows`.
  - `a_kv_set_in_a_transaction_exists_exactly_when_it_commits` (`TxHandle::request(Kv(Set))` then drop: no row; with `Commit`: one row).
  - `a_transaction_that_only_sets_kv_commits` (the rule of `commits`).
  - `raw_sql_cannot_read_or_write_kv` (`db.sql` on `_kv` is `forbidden_sql` for a `SELECT` and an `INSERT`).
  - `the_rows_of_one_package_are_not_seen_by_another` (two packages through `Database::kv`: each sees only its own key, by `get` and by `list`).
  - `no_client_frame_reads_kv` (a sync client's `sub` of `_kv` is `unknown_collection`).

  `crates/ferrobase-js/tests/kv.rs`:
  - V1 `kv_set_get_delete_and_list_work_in_a_job`, and a request text with a `package` field of another package (`__test.request`) still reads the rows of `app` only.
  - V2 `kv_in_a_before_hook_joins_the_write_and_rolls_back_with_a_reject`.
  - V3 `kv_in_a_guard_is_unavailable_here`.
  - V4 `kv_at_load_is_unavailable_here`.
  - V5 `kv_in_db_transaction_commits_with_the_records`.
  - V6 (Review Focus 3) `a_key_or_value_at_its_limit_passes_and_one_byte_more_is_invalid_row`:

```rust
#[tokio::test]
async fn a_key_or_value_at_its_limit_passes_and_one_byte_more_is_invalid_row() {
    let server = server_with(SCHEMA, r"
        import { jobs, kv } from 'ferrobase:server'
        jobs.define('j', async () => {
            const out = []
            const tryIt = async (key, value) => {
                try { await kv.set(key, value); out.push('ok') } catch (e) { out.push(`${e.code}:${e.field}`) }
            }
            await tryIt('k'.repeat(512), 1)
            await tryIt('k'.repeat(513), 1)
            await tryIt('v', 'x'.repeat(64 * 1024 - 2))
            await tryIt('w', 'x'.repeat(64 * 1024 - 1))
            for (const bad of [undefined, () => 1, NaN]) await tryIt('b', bad)
            const cyclic = {}; cyclic.self = cyclic
            await tryIt('c', cyclic)
            return out
        })
    ");
    let out = server.pool.run_for_tests("j", "{}").await.unwrap();
    assert_eq!(out, r#"["ok","invalid_row:key","ok","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value"]"#);
    assert_eq!(server.kv_rows().len(), 2, "only the two that passed are stored");
}
```

  - V7 `kv_options_of_the_wrong_type_are_type_errors` (`ttl: -1`, `ttl: '5'`, `limit: 1001`, `limit: 0`).
- [ ] **Step 2: Run** `cargo test -p ferrobase-data --test kv` and `cargo test -p ferrobase-js --features test-support --test kv`. Expected: assertion failures (the names exist; `Database::kv` gives `Err(storage)`; `kv` of the JS half throws `unavailable_here`).
- [ ] **Step 3: Implement.** Add `kv` to `client/src/server.d.ts` (`export const kv: { get<T = unknown>(key: string): Promise<T | null>; set(key: string, value: unknown, options?: { readonly ttl?: number; readonly ifAbsent?: boolean }): Promise<boolean>; delete(key: string): Promise<boolean>; list<T = unknown>(options?: { readonly prefix?: string; readonly after?: string; readonly limit?: number }): Promise<{ key: string; value: T }[]> }`) and a type test in `client/tests/server-types.test.ts`.
- [ ] **Step 4: Run** (after one mutation by hand: let `list` skip the package filter; see `the_rows_of_one_package_are_not_seen_by_another` fail; revert) `cargo test -p ferrobase-data --test kv --test transaction --test jobs_table` and `cargo test -p ferrobase-js --features test-support --test kv --test primitives`, and in `client/` `pnpm exec tsc --noEmit` and `pnpm exec vitest run tests/server-types.test.ts`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data, js: KV of a package` (the body lists each check of ruling 20 and 21 and its test).

### Task 9: Cron

**Files:**
- Create: `crates/ferrobase-data/src/cron.rs`, `crates/ferrobase-js/src/cron.rs`, `crates/ferrobase-js/src/cron_spec.rs`; `crates/ferrobase-data/tests/cron_table.rs`, `crates/ferrobase-js/tests/cron.rs`
- Modify: `crates/ferrobase-js/src/table.rs` (`RegistrationKind::Cron`, `Registrations::cron`), `pool.rs` (the table of a swap), `server_module.js` (`export const cron`), `lib.rs`; `crates/ferrobase-data/src/database.rs` (`_cron`; `WriterCommand::Cron`), `lib.rs`; `crates/ferrobase/src/backend.rs` and `lib.rs` (start the scheduler after the job runner); `client/src/server.d.ts`

**Interfaces:**
- Consumes: facts F10, F16, F18, F21; `Database::enqueue_job`, `NewJob`; `Jobs`; `Pool::swap`, `Pool::registrations`.
- Produces:

```rust
// ferrobase-js, cron_spec.rs
/// A five-field schedule in UTC (ruling 22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSpec { /* the allowed minutes, hours, days of the month, months, days of the week */ }
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CronError(pub String);
impl CronSpec {
    /// Parses `text`: five fields with `*`, `n`, `a-b`, `a,b`, `*/s`, `a-b/s`; months 1-12 or `jan`-`dec`; days of the
    /// week 0-7 (0 and 7 are Sunday) or `sun`-`sat`. When both day fields are not `*`, a day matches either (the rule
    /// of cron).
    pub fn parse(text: &str) -> Result<CronSpec, CronError>;
    /// The first minute strictly after `after_ms` (ms since the epoch, UTC) that the schedule matches, in ms; `None`
    /// when no such minute exists in the next 5 years (`0 0 30 2 *`).
    pub fn next_after(&self, after_ms: i64) -> Option<i64>;
}
// ferrobase-js, table.rs: RegistrationKind::Cron; RawRegistration gets `name: Option<String>` (the schedule name;
// `job` keeps the job name), `spec: Option<String>` and `payload: Option<String>`; `same_table` (`pool.rs:1317`)
// compares the three; Registration gets `cron: Option<CronEntry>`.
#[derive(Debug, Clone, PartialEq)]
pub struct CronEntry { pub name: String, pub spec: CronSpec, pub spec_text: String, pub job: String, pub payload: String }
// Registrations gets `pub cron: BTreeMap<String, CronEntry>`.
// ferrobase-data, cron.rs
pub(crate) const CRON_DDL: &str; // `_cron (package TEXT NOT NULL, name TEXT NOT NULL, spec TEXT NOT NULL, job TEXT NOT NULL, payload TEXT NOT NULL, next_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (package, name)) STRICT` (ruling 22)
/// One schedule as the table holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct CronRow { pub package: String, pub name: String, pub spec: String, pub job: String, pub payload: String, pub next_at: i64 }
impl Database {
    /// Makes the rows of `package` hold exactly `schedules` (by name): a new name gets `next_at` from `first`; a name
    /// whose spec, job or payload changed gets a new `next_at` from `first`; a name that `schedules` does not have is
    /// deleted. The rows of another package do not change.
    pub fn cron_sync(&self, package: &str, schedules: Vec<(CronRow, i64)>) -> Result<Vec<CronRow>, DbError>;
    /// In one transaction: enqueues the job of `name` with the key `cron:<name>:<due>` and sets `next_at` to `next`,
    /// only when the row still has `next_at == due` (a swap between can have changed it). Gives true when it enqueued.
    pub fn cron_fire(&self, package: &str, name: &str, due: i64, next: i64, origin: &Origin) -> Result<bool, DbError>;
}
// ferrobase-js, cron.rs
/// The scheduler: one task that waits on the clock for the earliest `next_at`, fires each due schedule, and syncs
/// the table at a swap.
pub struct Cron { /* … */ }
impl Cron {
    pub fn start(pool: Arc<Pool>, database: Arc<Database>) -> Result<Arc<Cron>, DbError>;
    /// The `next_at` of each schedule, for tests.
    #[cfg(feature = "test-support")]
    pub fn planned_for_tests(&self) -> impl Future<Output = Vec<(String, i64)>> + Send + 'static;
    /// Resolves after the scheduler handled each schedule due at the clock's time (for tests and the harness).
    pub fn idle(&self) -> impl Future<Output = ()> + Send + 'static;
}
```

  JS: `cron.schedule(name, spec, job, { payload })` at load only; `name` matches the job name rule (`[a-z][a-z0-9_.:-]*`, at most 64 bytes); `job` names a job of `jobs.define` (checked after the load against `Registrations::jobs`; an unknown job refuses the bundle with a registration error that names the position).

**Rules:**
- The load refuses: a spec that does not parse (the message of `CronError` with the position), a name twice, a payload that is not JSON or is above `MAX_JOB_PAYLOAD`, a job that is not defined.
- At the start (after the job runner) and after each swap, `Cron` calls `cron_sync` with the table of the current generation and `first = next_after(now)`. Then for each row with `next_at <= now` (a run missed while the server was stopped), it fires one time with `next = next_after(now)` (ruling 22: one catch-up, not one for each missed minute).
- The scheduler waits with `clock.sleep_until(min next_at)` and also wakes at a swap (a `Notify`). At a fire it computes `next = next_after(due)`; when `next <= now` (the server was slow), `next = next_after(now)`.
- The key of the enqueued job is `cron:<name>:<due>`, so two fires of one due time (a restart between the enqueue and the end of its transaction is not possible: it is one transaction) never make two waiting jobs.
- A fire is a writer command in one transaction: the enqueue (with `origin.request_id` a new ULID and no caller) and the update of `next_at`. The job runner wakes as for each enqueue.
- `Cron::idle()` resolves when no row has `next_at <= now` and no fire is in flight.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase-js/tests/cron.rs`, parser part (no pool):
  - K1 `the_parser_takes_the_five_field_forms_and_refuses_each_bad_form` (a table of 30 good and 20 bad texts; the lists are not empty).
  - K2 `next_after_gives_the_next_minute_of_each_form` (a table: `*/15 * * * *`, `0 3 * * *`, `0 0 1 * *`, `0 9 * * 1-5`, `0 0 29 2 *` over a leap year, the `day of month OR day of week` rule, the last minute of a year).
  - K3 `a_schedule_that_never_matches_gives_none` (`0 0 30 2 *`, `0 0 31 4 *`).

  Pool part (a `TestClock` at 2026-01-01T00:00:00Z; `Jobs` and `Cron` started; the job writes a row so that a test sees each run):
  - K4 `a_schedule_enqueues_its_job_at_each_due_minute`: `*/5 * * * *`; the test advances 5 min, awaits `cron.idle()` then `jobs.idle()`: one row; again: two rows; each job has the payload.
  - K5 `a_run_missed_during_a_stop_runs_once_at_the_start`: the test fires at 00:05, then drops `Cron`, `Jobs` and the pool and keeps the `Database` (a stop of the server code); it moves the clock to 03:00 and starts the pool, `Jobs` and `Cron` again on the same database: exactly one more run after `cron.idle()` and `jobs.idle()` (not 35), and `planned_for_tests` gives 03:05.
  - K6 `a_swap_that_changes_a_spec_plans_from_now_and_a_dropped_schedule_is_deleted`.
  - K7 `a_bundle_with_a_bad_spec_an_unknown_job_or_a_name_twice_is_refused_with_the_position`.
  - K7b `two_loads_with_another_schedule_name_differ` (`same_table` sees `name`).
  - K8 `cron_schedule_after_the_load_throws_unavailable_here`.

  `crates/ferrobase-data/tests/cron_table.rs`: `cron_fire_enqueues_once_for_a_due_time` (two `cron_fire` with the same `due`: the second gives false; `_jobs` has one row with the key `cron:<name>:<due>`); `cron_sync_keeps_next_at_of_an_unchanged_schedule`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test cron` and `cargo test -p ferrobase-data --test cron_table`. Expected: assertion failures.
- [ ] **Step 3: Implement.** `client/src/server.d.ts` gets `export const cron: { schedule<P>(name: string, spec: string, job: string, options?: { readonly payload?: P }): void }`.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test cron --test jobs --test swap --test load`, `cargo test -p ferrobase-data --test cron_table`, `cargo test -p ferrobase --features test-support --test serve`, and in `client/` `pnpm exec tsc --noEmit`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data, js: cron schedules that enqueue jobs`.

### Task 10: `expand` and aggregates for `db.find`, with full authority and as a user

**Files:**
- Create: `crates/ferrobase-js/tests/reads_of_a_user.rs`
- Modify: `crates/ferrobase-data/src/server_read.rs` (`aggregate_records`, `expand_records`), `database.rs` (the bodies of `query_aggregate` and `expand_rows` take an `&Authority` inside, as `query_ordered` does; the public `&User` functions stay, decision D4 of 3a), `session.rs` (`TxRequest::Find` gets `expand: Option<ExpandPlan>`; a new `TxRequest::Aggregate { authority, collection, filter, query }` and `TxReply::Groups(AggregateSnapshot)`), `tx.rs` (their service on the open transaction); `crates/ferrobase-js/src/primitives.rs` (the `find` request gets `expand`; a new `aggregate` request), `lease.rs` (the two in a hook), `server_module.js` (`db.aggregate`); `client/src/server.d.ts`, `client/tests/server-types.test.ts`

**Interfaces:**
- Consumes: fact F24; `ExpandPlan`, `ExpandLimits`, `AggregateQuery`, `AggregateSnapshot`; the `where` reader of 3a.
- Produces:

```rust
impl Database {
    /// The groups of an aggregate of `collection` for `authority`: with a user, the read rule and the field read rules
    /// apply as for an `agg` frame; with full authority, none.
    pub fn aggregate_records(&self, authority: &Authority, collection: &CollectionName, filter: Option<&Expr>, query: &AggregateQuery) -> Result<AggregateSnapshot, QueryError>;
    /// The related rows of `rows` along `plan`, for `authority`, with `ExpandLimits::default()` and no `only` filter
    /// (the two other arguments of `expand_rows`, fact F24).
    pub fn expand_records(&self, authority: &Authority, collection: &CollectionName, rows: &[Row], plan: &ExpandPlan) -> Result<Vec<NodeRows>, QueryError>;
}
// session.rs: TxRequest::Find { …, expand: Option<ExpandPlan> }; TxRequest::Aggregate { authority: Authority,
// collection: CollectionName, filter: Option<Expr>, query: AggregateQuery }; TxReply::Groups(AggregateSnapshot).
// A `find` with `expand` in a transaction answers `TxReply::Records` with the key `expand` in each record.
```

  JS: `db.find(address, { where, orderBy, limit, expand })`, where `expand` is the expand JSON of a `sub` (2b-2); each record gets the key `expand` with the related records by path, as the client adapter files them. `db.aggregate(address, { where, groupBy, measures })` with the `agg` frame's JSON shape gives `[{ group, values }]`. `ctx.db` of a route and `db.as(user)` have both; `tx` has both on the open transaction (the reads run on the writer's connection, fact F24's bodies take a connection).

**Rules:**
- The JSON shapes and the limits are those of the frames (`MAX_GROUPS`, `MAX_EXPAND_PATHS`, the expand limits of `ExpandLimits::default()`); an error has the code of the frame (`invalid_aggregate`, `invalid_expand`, `too_many_rows`).
- A related record that the user cannot read is absent from `expand`, as for a `sub` with expand.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/reads_of_a_user.rs`: E1 `find_with_expand_gives_the_related_records_by_path`; E2 `a_user_does_not_see_a_related_record_that_its_rule_hides`; E3 `aggregate_gives_the_groups_of_an_agg_frame_for_the_same_user` (the same query through a sync client's `agg` frame and through `db.as(user).aggregate`: equal groups); E4 `aggregate_with_full_authority_counts_each_row`; E5 `expand_and_aggregate_work_inside_db_transaction_on_the_open_writes`; E6 `a_bad_expand_or_aggregate_has_the_code_of_its_frame`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test reads_of_a_user`. Expected: assertion failures (`expand` is ignored; `db.aggregate` is not a function).
- [ ] **Step 3: Implement**, and the types in `client/src/server.d.ts` (the `expand` key on `Rec<A>` as `Record<string, unknown>` and the result type of `aggregate`).
- [ ] **Step 4: Run** `cargo test -p ferrobase-data --test aggregate --test expand_query --test server_read --test transaction` (the existing tests of the frames and of the reads of server code), `cargo test -p ferrobase-js --features test-support --test reads_of_a_user --test primitives`, and in `client/` `pnpm exec tsc --noEmit` and `pnpm exec vitest run tests/server-types.test.ts`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `data, js: expand and aggregates for the reads of server code`.

### Task 10b: The TypeScript data step of a migration

Added 2026-12-12 by the owner's decision on pre-flight B3 (ruling 2). It runs after Task 10 and before plan 2.

**Files:**
- Create: `crates/ferrobase-migrate/src/data_step.rs`, `crates/ferrobase-js/src/migration_step.rs`; `crates/ferrobase/tests/data_step.rs`, `crates/ferrobase/tests/fixtures/data-step/` (an app with the notes package and two migrations: `0002_titles.sql` adds a column `slug`, and `0002_titles.data.ts` fills it from `title`)
- Modify: `crates/ferrobase-migrate/src/run.rs` (`PackageMigrations::from_dir` reads `NNNN_<name>.data.ts` beside its SQL file; `up_with` and `down_with` take a `DataStep`; the checksum), `lib.rs`; `crates/ferrobase-build/src/server_module.rs` (the generated entry); `crates/ferrobase-js/src/table.rs` (`RegistrationKind::MigrationStep`), `call.rs` (`CallTarget::MigrationStep { index }`), `lease.rs` (`Lease::call_target`), `pool.rs` (`same_table` compares the new fields), `server_module.js` (the hidden registration function and the `ctx` of a step), `lib.rs`; `crates/ferrobase-data/src/raw_sql.rs` (`run_unstamped`); `crates/ferrobase/src/backend.rs` (`after_open` gives the pool to the runner; a new database id after a step), `migrate.rs` (`migrate down` and `migrate status` know data steps), `server_code_settings.rs`, `main.rs` (`--migration-step-limit-ms`); `client/src/server.d.ts` (the type `DataStep`)

**Interfaces:**
- Consumes: facts F56 to F58; `Pool::lease()`, `Lease`, `HookSession::call`'s body (3a, Task 12), `TxServer`; the raw layer of the authorizer (fact F20); `replace_database_id`; `build_server_module` (3a, Task 3).
- Produces:

```rust
// ferrobase-migrate
/// The runner of the data steps (ruling 2): it runs the `up` (or `down`) of the data step of `package`/`migration`
/// on `conn`, inside the open migration transaction. `Err` is the message of the failure; the runner then rolls the
/// whole start back.
pub trait DataStep {
    fn run(&mut self, conn: &rusqlite::Connection, package: &PackageName, migration: &str, direction: Direction) -> Result<(), String>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction { Up, Down }
/// `up` and `down` with a runner of data steps. `up` and `down` stay and refuse a pending migration that has a data
/// step (`RunError::NeedsDataStep { package, file }`), so a path that has no pool never skips one.
pub fn up_with(conn: &mut Connection, packages: &[PackageMigrations], steps: &mut dyn DataStep) -> Result<Vec<Applied>, RunError>;
pub fn down_with(conn: &mut Connection, package: &PackageMigrations, to: Option<&str>, steps: &mut dyn DataStep) -> Result<Vec<Applied>, RunError>;
// MigrationFile gets `data: Option<Vec<u8>>` (the bytes of the `.data.ts` file); `checksum` of such a migration is the
// SHA-256 of the SQL bytes, one 0 byte, and the bytes of the data step.
// Applied gets `data_step: bool`.
// ferrobase-js
// RegistrationKind::MigrationStep (raw fields: `job` holds `<package>/<file stem>`, `function` the `up`, a new
// `has_down: bool`); Registrations gets `pub migration_steps: BTreeMap<String, (usize, Option<usize>)>` (the index of
// `up` and of `down`). CallTarget::MigrationStep { index } with the kind text `migrationStep`.
impl Lease {
    /// One top-level call of `target` with the context `input`, served by `tx` on the calling thread until its end or
    /// `deadline` (the body of `HookSession::call`, for a target that is not a hook).
    pub fn call_target(&mut self, target: CallTarget, input: String, tx: &mut dyn TxServer, deadline: Instant) -> Result<String, HookError>;
}
/// The `DataStep` of a pool: it takes a lease (`Pool::lease`), calls the step, and serves only `TxRequest::Sql` on the
/// migration connection (`raw_sql::run_unstamped`); each other request gets `unavailable_here` ("a data step has
/// only sql: the record API checks the current schema, which this migration does not have yet").
pub struct PoolDataSteps { pub pool: Arc<Pool>, pub limit: Duration }
impl ferrobase_migrate::DataStep for PoolDataSteps { /* … */ }
// ferrobase-data, raw_sql.rs
/// One statement of server code on `conn` under the raw layer of the authorizer (no DDL, no `_` table, no `PRAGMA`),
/// with no change capture, no `_seq` stamp and no `_version` raise (a migration writes as the migration SQL does).
pub fn run_unstamped(conn: &Connection, text: &str, values: &[SqlValue]) -> Result<Vec<SqlRow>, DbError>;
```

  The module of a data step (TypeScript):

```ts
import type { DataStep } from 'ferrobase:server'
export default {
    async up({ sql, log }) {
        const rows = await sql<{ id: string; title: string }>`SELECT id, title FROM notes_notes WHERE slug IS NULL`
        for (const row of rows) await sql`UPDATE notes_notes SET slug = ${slugOf(row.title)} WHERE id = ${row.id}`
        log.info('migrate.titles', 'slugs filled', { count: rows.length })
    },
} satisfies DataStep
```

**Rules:**
- **The file.** `packages/<package>/migrations/NNNN_<name>.data.ts` belongs to `NNNN_<name>.sql`; a `.data.ts` with no SQL file of the same stem is `RunError::BadName`. A data step of the core package does not exist. The data step can import other files and npm modules under the rules of the server bundle (3a, spec 5.3), and not a schema file (`server_imports_schema`).
- **The build.** `build_server_module` makes the bundle from a generated entry: it imports `server/index.ts` (when it exists), then each data step file in package and file order, and for each it calls the hidden function `__registerMigrationStep('<package>/<stem>', step.up, step.down)` of `ferrobase:server` at load. The function is not in `client/src/server.d.ts`, and a call of it after the load throws `unavailable_here`. The build fails with `migration_step_shape` when the default export of a data step has no function `up`. The bundle bytes and the build id cover the data steps (spec 5.4).
- **The run.** At a start, `after_open` calls `up_with` with `PoolDataSteps` of the start's pool (the pool starts before the database opens, fact F56). The runner runs the SQL of each pending migration in order, and right after the SQL of a migration with a data step, its `up`, on the same connection, in the same one transaction, with foreign keys off (the procedure of spec 1a). A step that throws, times out (`--migration-step-limit-ms`, default 600,000) or runs out of memory fails the start: the transaction rolls back, and the error names the package, the file and the mapped message. The writer thread waits on the lease (fact F57): no client is connected yet.
- **What a step can do.** `ctx = { sql, log, newId, package, migration }`. `sql` is the tagged template of spec 6.5, served on the migration connection under the raw layer (no DDL: DDL is the SQL file's work; no `_` table). `db`, `kv`, `jobs.enqueue`, `fetch`, the timers, `tokens` and `codes` throw `unavailable_here` (a step runs on a write runtime: no side request, Task 2). 
- **The clients.** A start that ran one data step or more writes a new database id (`replace_database_id`) before the server accepts a connection, so each client takes new snapshots (ruling 2; the writes of a step are not stamped).
- **Down.** `migrate down` through a migration with a data step needs its `down`; with no `down` it stops at that migration with the error of a file with no down section. `migrate down` starts a pool with one write runtime and one shared thread from a build of the server code (as `ferrobase build` checks a bundle) and calls `down_with`; the `down` of the step runs before the SQL down section of its migration.
- **Changes.** The checksum covers the data step: a change of an applied data step stops the start as a change of an applied SQL file does.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/data_step.rs` (the fixture `data-step`; the start through the helpers of `crates/ferrobase/tests/serve.rs`; the reads through `Database::read_for_tests`):
  - D1 `a_data_step_fills_a_column_in_the_migration_transaction`: after the start each note has its `slug`; `_migrations` has `0002_titles.sql`.
  - D2 `a_data_step_that_throws_rolls_the_whole_start_back`: a step that throws after one update: the start fails with the package, the file and the message; the column `slug` does not exist (the SQL of the migration rolled back too); `_migrations` has no row of `0002`.
  - D3 `a_data_step_has_sql_only_and_no_ddl`: `db.get`, `kv.get` and `fetch` each throw `unavailable_here`; a `CREATE TABLE` through `sql` is `forbidden_sql`.
  - D4 `a_start_that_ran_a_data_step_has_a_new_database_id_and_a_start_with_none_keeps_it` (the twin: a second start with nothing pending keeps the id).
  - D5 `a_changed_data_step_of_an_applied_migration_stops_the_start`.
  - D6 `migrate_down_runs_the_down_of_the_step_and_stops_at_a_step_with_no_down`.
  - D7 `a_data_step_with_no_up_fails_the_build_with_migration_step_shape` (in `crates/ferrobase-build/tests/server_module.rs`).
  - D8 `a_data_step_past_its_limit_fails_the_start_with_the_limit` (`--migration-step-limit-ms` small; a step that never ends: `for (;;) {}`).
  - D9 `up_without_a_runner_refuses_a_pending_data_step` (`crates/ferrobase-migrate`, a unit test: `RunError::NeedsDataStep`).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test data_step`, `cargo test -p ferrobase-build --test server_module`, `cargo test -p ferrobase-migrate`. Expected: assertion failures (the `.data.ts` file is ignored; the `slug` column stays null).
- [ ] **Step 3: Implement.** Add the type `DataStep` (`{ up(ctx: DataStepContext): Promise<void> | void; down?(ctx: DataStepContext): Promise<void> | void }`) to `client/src/server.d.ts`, with a type test.
- [ ] **Step 4: Run** the commands of Step 2, `cargo test -p ferrobase --features test-support --test migrate --test serve`, `cargo test -p ferrobase-js --features test-support --test load`, and in `client/` `pnpm exec tsc --noEmit`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `migrate, js: the TypeScript data step of a migration`.

## After the last task of plan 1

1. Run the full suites one time: `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support` and, in `client/`, `pnpm exec vitest run` (after `cargo build --release -p ferrobase`). Each failure is fixed at its root cause in the task that owns the code.
2. Check the seam of plan 2: a bundle can use `fetch`, the timers, the web globals, `kv`, `cron` and `db.aggregate` in a job, and a start runs a pending data step; `routes` is not an export of `ferrobase:server` yet (an import of it is a load error that names it).

## Self-review record

Checked on 2026-12-12 against the spec (sections 2.2, 3, 6, 7.3, 7.5, 12.2, 13, 15, 19) and against the code at `ae102ecd`:
- Each item of spec 2.2 and each question of spec 19 has a task or a ruling ("Where each part of the spec is").
- Each name that a later task uses is in "Names that the tasks share", and the signatures in the tasks match it.
- The Review Focus lines each name the test that holds them (Tasks 7, 8 of this plan; 12, 13, 14 of plan 2).
- No step is a placeholder; each test list names its tests and what each asserts.

Revised on 2026-12-12 after the pre-flight review (`.superpowers/sdd/2026-12-12-js-runtime-3b/preflight.md`): Task 10b is new (the owner's decision on B3); rulings 2, 6, 8, 12, 13, 15, 17, 18, 20, 22, 25, 26 and 28 say what changed; rulings 34 to 37 are new; the facts file gets F56 to F58.
