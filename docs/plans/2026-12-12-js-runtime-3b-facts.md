# JS runtime 3b: the facts that the plan cites

Written on 2026-12-12 for `docs/plans/2026-12-12-js-runtime-3b.md` and its part 2. The base is `main` at `ae102ecd` (part 3a merged). Part 1c (auth) is PR #30, branch `auth-1c`, read at `a6684fcc` in its worktree; it is not merged. Each fact has a number. A task cites a fact as "fact F7". A fact of kind **code** was read in the tree; a fact of kind **1c** was read on the branch `auth-1c` and is true only after the merge of 1c; a fact of kind **prove** is a claim that Task 1 proves with a test before any task uses it. An executor who finds a fact false stops and reports.

## 1. The engine and the call (code)

| # | Fact | Where |
|---|---|---|
| F1 | A call on a shared thread talks to Rust only through requests: `native.request(text)` gives a promise; Rust gets `CallEvent::Request { request, text }` and answers with `RuntimeThread::answer(call, request, text)`. A request and its answer are text only. No native function moves bytes between a call and its caller | `crates/ferrobase-js/src/server_module.js:18`; `crates/ferrobase-js/src/call.rs` (`CallEvent`); `crates/ferrobase-js/src/runtime.rs:621` |
| F2 | `Place::attempt` serves the requests of one call **one at a time**: for a primitive request it awaits `self.primitive(...)` inside the `select!` arm, and it reads the next event only after that answer. Two requests of one call that are in flight at one time are served in order | `crates/ferrobase-js/src/shared.rs:1143` to `1200` |
| F3 | The future of `Place::run` runs on the task of its caller (the job runner, the `after` dispatcher), not on the shared thread. The events come on a tokio channel (`EventSink::Tokio`); no thread blocks | `crates/ferrobase-js/src/shared.rs:1057`, `1115` |
| F4 | `Place::run(TopCall) -> Result<String, CallError>`; `TopCall { target: TopTarget, input, origin, limit, job }`; `TopTarget { After { index }, Job { name } }`; `CallTarget { Hook { kind, index }, After { index }, Job { index } }` and `CallTarget::parts()` gives the kind text that `runCall` of the JS half reads | `crates/ferrobase-js/src/shared.rs:44`, `61`; `crates/ferrobase-js/src/call.rs` |
| F5 | `Class { After, Job }`; `Class::index()` gives 0 or 1, and the counts of each class are arrays of two. `PoolSettings::after_calls` is half of the places by default; jobs have no cap in the pool (the runner has its permit) | `crates/ferrobase-js/src/shared.rs:25`; `crates/ferrobase-js/src/pool.rs:41` to `95` |
| F6 | `Pool::place(self: &Arc<Self>, class: Class) -> Option<Place>` waits for a place on an event and holds no thread | `crates/ferrobase-js/src/pool.rs:627` |
| F7 | The JS half sets the globals of 3a in one list at its end: `console`, `crypto` (`getRandomValues`, `randomUUID`), `TextEncoder`, `TextDecoder`, and `fetch`, `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval` as functions that throw `unavailable_here` ("part 3a of the server has no network and no timers"). It deletes `globalThis.performance` | `crates/ferrobase-js/src/server_module.js:1157` to `1180` |
| F8 | The JS half takes `globalThis.__ferrobaseNative` and deletes it before code of the app runs; it captures each intrinsic that it uses at its start | `crates/ferrobase-js/src/server_module.js:25`, `29` to `81` |
| F9 | `runCall(kind, index, input)` is the one entry of each call: it parses the context, sets `context.db` from `dbFor(kind)` (the global `db` for `after` and `job`), runs the function, and returns `{ result, record }` | `crates/ferrobase-js/src/server_module.js:880` to `906`, `867` |
| F10 | The registration kinds are `Guard`, `Before`, `BeforeCommit`, `After`, `Job` (`RegistrationKind`, `of_name`, `function_name`); a raw registration has the fields `kind, collection, operation, job, attempts, function, position, too_long`. At most `MAX_REGISTRATIONS` (10,000). The compare of the tables of two loads, `same_table`, is in `pool.rs`, not in `table.rs` | `crates/ferrobase-js/src/table.rs:10` to `115`; `crates/ferrobase-js/src/pool.rs:1317` |
| F11 | `CallScope { Guard { user }, Hook, Outside, InTransaction { tx, key } }` is the writer scope of a call. `serve_outside(scope, outside, request) -> String` serves one request of a call on a shared thread; `Outside { database, pool, origin, ends, claim, job }` | `crates/ferrobase-js/src/primitives.rs:22`, `110`, `438` |
| F12 | A request of the database primitive is a JSON object with `op` (`get`, `find`, `write`, `check`, `sql`, `begin`, `commit`, `rollback`, `enqueue`), `name` and `view` (`global`, `ctx`, `tx`); `is_primitive(text)` is `text.starts_with('{')` | `crates/ferrobase-js/src/primitives.rs:1` to `9`, `116`, `288` to `370` |
| F13 | The answers of a call count against its memory: `took_answer(call, bytes)` and `is_over(call)`; a call whose answers pass its memory limit ends `OutOfMemory` (the M5 ruling) | `crates/ferrobase-js/src/runtime.rs:296`, `307`; `crates/ferrobase-js/src/shared.rs:1150` |
| F14 | A call that ends while work is in flight ends `CallEnd::Floating(result)` with the `warn` event `floating_promise`; a call whose promise is pending with no job and no request in flight ends `NeverEnds` at once | spec 7.3; `crates/ferrobase-js/src/call.rs` (`CallEnd`) |
| F15 | The span of a call is entered at each turn from `CallStart::trace` (`TraceContext::capture()` in the caller's span: `ferrobase.after`, `ferrobase.job`) | `crates/ferrobase-js/src/shared.rs:1124`; `crates/ferrobase-js/src/trace.rs` |

## 2. The clocks and the timers (code)

| # | Fact | Where |
|---|---|---|
| F16 | `ferrobase_data::Clock { now_ms(), sleep_until(at_ms) }`. `SystemClock` sleeps with tokio; `TestClock::advance(by)` ends each `sleep_until` whose time it reaches. `Database::clock()` gives the clock of `Options` | `crates/ferrobase-data/src/database.rs:156` to `228`, `4011` |
| F17 | `HookTimer { now() -> Instant, held() }` is the clock of the deadlines and the turn limits; it has no sleep. `FrozenTimer` (feature `test-support`) never moves | `crates/ferrobase-data/src/database.rs:267`, `301` |
| F18 | The job runner reads and waits through `Database::clock()` (`now_ms`, `sleep_until`), so a `TestClock` moves the jobs; `Jobs::idle()` resolves when no job runs and no waiting job is due at the clock's time | `crates/ferrobase-js/src/jobs.rs:139`, `161`, `347`, `363` |

## 3. The data core (code)

| # | Fact | Where |
|---|---|---|
| F19 | Raw SQL of server code cannot read or write a table whose name starts with `_` (the raw layer of the authorizer chain); the change capture ignores such a table. So a new table `_kv`, `_cron` or `_route_codes` is reached only through a primitive | spec 6.5; `crates/ferrobase-data/src/authorizer.rs`; `crates/ferrobase-data/src/raw_sql.rs` |
| F20 | The authorizer of a connection is one chain: `authorizer::install(conn, layers)` for the layers of the connection, and `authorizer::push(layer) -> Pushed` for a statement; the first refusal is `take_last_refusal()` | `crates/ferrobase-data/src/authorizer.rs:42`, `86`, `113` |
| F21 | `open_writer_connection` makes the server tables (`_writes`, `_tombstones`, `_jobs` from `jobs::JOBS_DDL`). A writer command has the shape of `WriterCommand::Enqueue { origin, job, claim, span, reply }`; `Database::enqueue_job(&Origin, NewJob, Option<Arc<WriteClaim>>) -> Result<String, DbError>` is its own small transaction with no sequence number and no `Commit` | `crates/ferrobase-data/src/database.rs:2587`, `4024`; `crates/ferrobase-data/src/jobs.rs:16` |
| F22 | `TxRequest { Get, Find, Write, Check, Sql, Enqueue(NewJob), Commit { .. }, Rollback }` and `TxReply { Record, Records, Written, Allowed, SqlRows, Done, Enqueued(String), Committed(u64), Failed(DbError) }`; an enqueue raises `Batch::jobs_added`, and `commits(feed, batch)` makes it a change of the transaction | `crates/ferrobase-data/src/session.rs:320` to `420`; `crates/ferrobase-data/src/jobs.rs:1` to `6` |
| F23 | The writer's `trim` runs at most each `TRIM_INTERVAL` (1 h) before a write batch, and `Database::trim_now()` runs it at once; `jobs::trim_failed` is one of its statements | `crates/ferrobase-data/src/database.rs:2447`, `2979`, `5462`; `crates/ferrobase-data/src/jobs.rs:273` |
| F24 | `get_record(&Authority, …)` and `find_records(&Authority, …)` are the reads of server code. `query_aggregate(&User, …)`, `query_expanded(&User, …)` and `expand_rows(&User, …)` take a `&User`, not an `Authority` | `crates/ferrobase-data/src/server_read.rs:91`, `100`; `crates/ferrobase-data/src/database.rs:4568`, `4704`, `4768` |
| F25 | `ferrobase_data::User { id, role }` on `main`. 3a's `db.as(user)` makes this `User` from `{ id, role }` | `crates/ferrobase-data/src/scalar.rs:289`; `crates/ferrobase-js/src/primitives.rs:189` |

## 4. The HTTP side and the binary (code)

| # | Fact | Where |
|---|---|---|
| F26 | `http::app_router(hub, site, ota)` is `router(hub)` (`/ws`) with one fallback: `/ota/v1` when the server serves updates, else the static site (the SPA fallback). Each path below `/api/` goes to the site today | `crates/ferrobase/src/http.rs:17` |
| F27 | `serve_until` serves `axum::serve(listener(listener), app_router(...))` with no `ConnectInfo` | `crates/ferrobase/src/lib.rs:536` |
| F28 | `ferrobase dev` builds its own router (`dev/session.rs`, `router()`): `/ws`, the dev paths below `/__ferrobase/dev/`, then the site; the backend (hub, pool) can change at a rebuild | `crates/ferrobase/src/dev/session.rs:1049` |
| F29 | `ServerCodeSettings` holds the 25 flags of spec section 13 and makes `PoolSettings` (`pool()`), `HookLimits` (`hooks()`) and `JobSettings` (`jobs()`); each count has a `MAX_…` constant and a refusal above it | `crates/ferrobase/src/server_code_settings.rs` |
| F30 | The binary has one `[[bin]]`, `ferrobase`, and the feature `test-support` for its hidden test flags; the vitest setup of `client/` runs `target/release/ferrobase` as a child process (`build`, `serve --prebuilt`) | `crates/ferrobase/Cargo.toml:8`; `client/tests/global-setup.ts` |
| F31 | The workspace has `url` 2.5.9, `bytes` 1.12.2, `http-body-util` 0.1.5, `hyper` 1, `hyper-util` 0.1.21, `data-encoding` 2.11.1, `futures-util` 0.3 and `sha2` 0.10 in `Cargo.lock`; it has no `reqwest`, `hmac`, `hkdf`, `aes-gcm`, `ed25519-dalek`, `jiff` or `chrono` | `Cargo.lock`; `Cargo.toml` |

## 4b. Migrations (code; added 2026-12-12 for Task 10b)

| # | Fact | Where |
|---|---|---|
| F56 | `serve` starts the pool before it opens the database (`backend::start_pool`), then runs the migrations in `after_open` as `database.with_writer(move \|conn\| up(conn, &migrations))`: on the writer thread, with change capture off, before a client connects | `crates/ferrobase/src/backend.rs:310`, `401` to `417`; `crates/ferrobase/src/lib.rs` (`start`) |
| F57 | `Lease` implements `HookSession::call(&mut self, HookCall, &mut dyn TxServer, Instant)`: a blocking call that serves each request of the JS through the `TxServer` on the calling thread until the end or the deadline; `Pool::lease()` takes a write runtime with no async context | `crates/ferrobase-js/src/lease.rs:34`, `164`; `crates/ferrobase-js/src/pool.rs:909` |
| F58 | `ferrobase_migrate::up(conn, packages)` runs each pending migration of a start in one transaction with foreign keys off; `PackageMigrations::from_dir` reads only `NNNN_<name>.sql` files; `MigrationFile { name, bytes }`; `checksum(bytes)` is the SHA-256 of the file bytes that the ledger `_migrations` keeps; the file format reserves its header number for a later data step (1a spec section 7) | `crates/ferrobase-migrate/src/run.rs:49` to `104`, `364`, `574`; `crates/ferrobase-migrate/src/file.rs` |

## 5. Part 1c (true after its merge)

| # | Fact | Where on `auth-1c` |
|---|---|---|
| F32 | 1c contains the merge of 3a (`git merge-base --is-ancestor ae102ecd auth-1c` is true) | — |
| F33 | `ferrobase_data::User { id, role, session: SessionValues }`, `SessionValues { kind: SessionKindValue, mfa }`, `SessionKindValue { User, ApiToken, Impersonation, Server }`. `User::server(id, role)` is the user of server code that acts as a user (ruling R-b of 1c): `db.as(user)` makes it | `crates/ferrobase-data/src/scalar.rs:289` to `341`; `crates/ferrobase-js/src/primitives.rs:191` |
| F34 | `ferrobase_sync::auth::Authenticator { authenticate(&self, token: &str) -> Result<Identity, AuthRefusal>, access_token(..), check_actor(&self, mark: &CommitMark) }`. It reads the database: the hub calls it on a blocking thread | `crates/ferrobase-sync/src/auth.rs:144`; `crates/ferrobase-auth/src/authenticator.rs:1` |
| F35 | `Identity { user: User, kind: SessionKind, mfa, scopes: Option<Scopes>, binding: Binding, expires_at, mark: Option<CommitMark> }`; `SessionKind { User, ApiToken, Impersonation }`; `Scopes { read, write, admin }`; `session_user(id, role, kind, mfa) -> User` | `crates/ferrobase-sync/src/auth.rs:9`, `46`, `52`, `82` |
| F36 | `AuthRefusal { InvalidToken, TokenExpired, SessionEnded, UserDisabled, Storage(String), Busy }` with `code()`: `invalid_token`, `token_expired`, `session_ended`, `user_disabled`, `storage`, `server_busy` | `crates/ferrobase-sync/src/auth.rs:100` |
| F37 | `serve` attaches the authenticator to the hub: `hub.attach_authenticator(Arc::new(ferrobase_auth::AuthAuthenticator::new(auth.clone())), timer)` | `crates/ferrobase/src/backend.rs:517` |
| F38 | `Origin` gets `mark: Option<CommitMark>`; `CommitMark { session, actor, user }`. A write of a user whose session kind is `impersonation` with no mark is refused with `storage` on each write path (`write`, `write_keyed`, `write_keyed_marked_with`), so server code that writes for an impersonation caller must carry the mark | `crates/ferrobase-data/src/session.rs:23` to `38`; `crates/ferrobase-data/src/database.rs:285`, `5695`; 1c spec section 21 |
| F39 | `app_router(hub, api: Router, site, ota)`; `api` is `ferrobase_auth::http::api(state)`, which nests `/api/auth` and answers 404 JSON for each other path below `/api/` (`/api/{*rest}`). The router is served with `into_make_service_with_connect_info::<SocketAddr>()` | `crates/ferrobase/src/http.rs:19`; `crates/ferrobase-auth/src/http/mod.rs:723` to `734`; `crates/ferrobase/src/lib.rs:943` |
| F40 | The error body of `/api/auth` is `{"error": {"code", "message", "retryAfter"?}}`; each answer has `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. A bearer is `Authorization: Bearer <access token or API token>` | 1c spec section 11 |
| F41 | `ferrobase_auth::throttle::{Throttle, LimitClass}` with `Throttle::check(class, &ThrottleKey)`; class `G` is each request by client address (600 in 5 minutes); `Auth::throttle()`; `ferrobase_auth::http::address::{client_address(peer, forwarded_for, trusted), limit_key(ip)}` are public | `crates/ferrobase-auth/src/throttle.rs:34`, `194`, `233`; `crates/ferrobase-auth/src/service.rs:521`; `crates/ferrobase-auth/src/http/address.rs:16`, `59` |
| F42 | Sub-keys come from the master key by HKDF-SHA-256 with one label each. `MacLabel { Code, Throttle, FileUrl, LogName }` with `text()` and `MacLabel::ALL`; `MasterKey::mac_key(label) -> &MacKey`; `MacKey::mac(parts: &[&[u8]]) -> [u8; 32]` (each part is prefixed by its length); `Auth::master() -> Arc<MasterKey>`. A rotation of the master key changes each MAC key | `crates/ferrobase-auth/src/secrets.rs:430` to `470`, `568`, `1049`; `crates/ferrobase-auth/src/service.rs:552`; 1c spec section 10 |
| F43 | 1c adds the workspace lines `hkdf = "0.13"`, `hmac = { version = "0.13", features = ["zeroize"] }`, `reqwest = { version = "=0.13.5", default-features = false, features = ["rustls", "json", "form"] }`, raises `sha2` to 0.11, and adds `ed25519-dalek` 3.0.0, `sha1` 0.11.0, `subtle` 2.6.1, `zeroize` 1.9.2 | 1c spec section 27; `Cargo.toml:88`, `89`, `112` |
| F44 | 1c adds a second binary, `ferrobase-test` (`src/test_main.rs`, feature `test-support`), which serves test routes (`/api/auth/_test/clock` with a `ShiftedClock`); the client tests of 1c run it (`client/tests/auth-server.ts`) | `crates/ferrobase/Cargo.toml:17`; `crates/ferrobase-auth/src/test_support.rs:1145` |
| F45 | `--insecure-dev-auth`, `--dev-user` and `dev_users.rs` are removed; a `hello` carries `token`, not `userId` | 1c spec sections 4 and 9.2 |

## 6. Facts that Task 1 proves

Each row names its test. Task 1 writes the result into this table ("true" or "false", with the evidence). A false row stops the plan at the task that cites it, for the owner.

| # | Claim | Test | Used by |
|---|---|---|---|
| F46 | QuickJS-ng of `rquickjs` =0.15.0 has `DOMException` and no global `structuredClone`, `URL`, `URLSearchParams`, `Headers`, `Request`, `Response`, `AbortController`, `EventTarget`, `ReadableStream`, `Blob`, `atob` or `btoa` in a context made with all intrinsics | `crates/ferrobase-js/tests/facts_3b.rs::the_engine_has_none_of_the_web_globals` | Tasks 4, 5 |
| F47 | Two requests of one call can be in flight at one time: Rust holds two resolve functions of one call, and it can answer the second before the first; each promise resolves with its own answer | `facts_3b.rs::two_requests_of_one_call_resolve_out_of_order` | Task 2 |
| F48 | A native function can copy the bytes of an `ArrayBuffer` view into Rust, and make a new `ArrayBuffer` from Rust bytes in a turn of the call; the new buffer counts against the memory limit of the runtime | `facts_3b.rs::bytes_cross_a_native_function_and_count_against_the_limit` | Task 2 |
| F49 | `reqwest` =0.13.5 with `dns_resolver(Arc<dyn Resolve>)` connects only to the addresses that the resolver gives, also for a URL with a host name; a URL with an IP literal does not call the resolver (so the client must check an IP literal itself) | `crates/ferrobase-js/tests/facts_3b.rs::a_custom_resolver_decides_each_address_but_not_an_ip_literal` (a local listener on 127.0.0.1) | Task 7 |
| F50 | `reqwest` with `redirect::Policy::none()` gives a 3xx answer to the caller with its `Location` header | `facts_3b.rs::with_no_redirect_policy_a_3xx_comes_back` | Task 7 |
| F51 | The `url` crate 2.5.9 gives the WHATWG result for the parse cases of `crates/ferrobase-js/tests/fixtures/url_cases.json` (40 cases from the WHATWG URL test data, copied with their source line; relative and absolute, IPv6, IDNA, percent forms, special schemes) | `facts_3b.rs::the_url_crate_gives_the_whatwg_result` | Task 4 |
| F52 | The newest `aes-gcm` that builds with these lines (Task 1 writes its version here), `hmac` 0.13, `sha1` 0.11, `sha2` 0.11 and `ed25519-dalek` 3.0.0 build together in the workspace with one `digest` major version, and give the published test vectors (NIST SHA, RFC 4231 HMAC, the GCM vectors of NIST SP 800-38D, RFC 8032 Ed25519) | `crates/ferrobase-js/tests/facts_3b.rs::the_crypto_crates_give_the_published_vectors` | Tasks 6, 14 |
| F53 | An axum handler can read a request body as a stream of frames with `http_body_util::BodyStream` and stop at a byte count; a response body made from a `tokio::sync::mpsc::Receiver<Result<Bytes, io::Error>>` (`http_body_util::StreamBody`) sends each chunk when it comes, and an `Err` chunk aborts the answer (the client sees a cut body, not a clean end) | `crates/ferrobase/tests/facts_3b.rs::a_body_streams_in_and_out_and_an_error_cuts_it` | Tasks 12, 13 |
| F54 | In an axum `Router`, a route `/api/app/{*path}` and the catch-all `/api/{*rest}` of 1c can be merged, and the more specific route gets `/api/app/x` (matchit's priority of a static prefix); two equal routes in one merge panic, so one copy of `/api/{*rest}` stays after the merge of 1c | `crates/ferrobase/tests/facts_3b.rs::a_package_prefix_wins_over_the_api_catch_all` | Tasks 13, 17 |

F55 is reserved: Task 17 records the 1c test helpers there.
