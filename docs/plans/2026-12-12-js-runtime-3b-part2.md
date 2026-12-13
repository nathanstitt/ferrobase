# JS Runtime Part 3b, Plan 2 of 2: Routes, Tokens and Codes, the Test Harness, and the Caller from 1c

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**This plan is the second of two.** Plan 1 (`docs/plans/2026-12-12-js-runtime-3b.md`, Tasks 1 to 10 and 10b) gave server code the web globals, `fetch`, KV, cron, `expand` and aggregates, and the TypeScript data step of a migration. This plan adds HTTP routes below `/api/app/`, the helper of public routes (signed tokens and one-time codes), the test harness of server code, and the caller of a route from part 1c. An executor reads plan 1's sections "Rulings", "Global Constraints" and "Names that the tasks share" first: they bind here, line for line. The facts: `docs/plans/2026-12-12-js-runtime-3b-facts.md`.

**When each task runs.** Tasks 11 to 16 need no part of 1c: they run when plan 1 is merged. **Tasks 17, 18 and 19 need 1c merged into `main`** (PR #30, branch `auth-1c`), and this branch rebased or merged onto it; Task 20 comes after them. Before Task 17 starts, the executor checks the facts of section 5 of the facts file (F32 to F45) against `main` and stops at a fact that is false.

**Goal:** Server code serves HTTP routes for signed-in callers and public routes with a signed token or a one-time code, with streamed uploads and downloads; an app tests its server code with vitest against a real server that waits on events; after 1c, the caller of a route is the signed-in user, with the rules of that user's session.

**Architecture:** `routes.get/post/put/patch/delete(path, fn, options)` registers a route at load; the table of a generation gives a `RouteTable`. An axum router below `/api/app/` matches a request, finds its caller through a `RouteCaller`, streams its body into an `Incoming` of the call, and runs the call on a place of the class `Route` (`Pool::route`). The JS half builds a WinterTC `Request` and a context (`ctx.user`, `ctx.db` = `db.as(caller)`, `ctx.admin.db`), awaits the route function, and sends the head of its `Response` with a `respond` side request; a stream body goes out chunk by chunk. Tokens are HMAC-signed text; codes are rows of `_route_codes`. `ferrobase test-server` runs one server with a shifted clock and loopback-only control routes for `@ferrobase/client/testing`.

**Tech Stack:** As plan 1; in addition `subtle` 2.6.1 (constant-time compare, as 1c), `getrandom`, axum's `ConnectInfo`; TypeScript, vitest.

**Spec:** As plan 1.

## Global Constraints

Plan 1's section "Global Constraints" applies, line for line. The lines that an executor of this plan breaks most easily:

- Each Cargo command: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. No `RUSTFLAGS`. pnpm or npm, never Bun. No container.
- Test first, with the red on an assertion (a new name first gets a body that gives a wrong answer; no `todo!()`).
- **Test rules, for each task.** No sleep, no poll with a deadline, no upper bound on elapsed time; the one time bound is `HANG_GUARD`. A test waits on an event (a request that the pool saw, a gate, a count, `Pool::settled()`, `Jobs::idle()`, `Cron::idle()`, a frame, a log event, the ready line of a child process, a line on its stdout). Time moves only through `TestClock::advance`, `ShiftedClock::advance` (the harness), `TestTimer` and the held limits of the pool.
- No `unwrap()`, `expect()` or `#[allow]` on a production path; no `unsafe`; clippy `-D warnings` and `cargo fmt` at each commit.
- Targeted tests in each task; the full suites only at the end of this plan and in CI.
- No value of a record, of KV, of a header, of a token, of a code or of a body in a span or an event; a route is logged by its pattern.
- ASD-STE100 Simplified Technical English in documents, comments, messages and commit messages. No AI tool in a commit message. Do not push. An implementer dispatches no subagent.
- **[Security]** tasks are reviewed by the controller on Opus after the task, before the next task; the commit body lists each check that stops an attack and its test.

## Review Focus

Plan 1's Review Focus lines 2, 4 and 5 have their tests in this plan (Tasks 12, 13 and 14).

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 11 | `crates/ferrobase-js/src/routes.rs`; `crates/ferrobase-js/tests/route_table.rs` | `crates/ferrobase-js/src/{table.rs,pool.rs,server_module.js,lib.rs}` (`same_table` is in `pool.rs`); `client/src/server.d.ts`, `client/tests/server-types.test.ts` |
| 12 | `crates/ferrobase-js/src/route_call.rs`, `crates/ferrobase-js/src/web/route.js`; `crates/ferrobase-js/tests/route_calls.rs` | `crates/ferrobase-js/src/{call.rs,shared.rs,side.rs,pool.rs,primitives.rs,trace.rs,after.rs,jobs.rs,server_module.js,lib.rs}` |
| 13 | `crates/ferrobase/src/routes_http.rs`; `crates/ferrobase/tests/routes_http.rs`, `crates/ferrobase/tests/fixtures/routes/` | `crates/ferrobase/src/{http.rs,lib.rs,backend.rs}`, `crates/ferrobase/src/dev/session.rs`; `crates/ferrobase/tests/dev_session.rs` (H11) |
| 14 | `crates/ferrobase-js/src/tokens.rs`, `crates/ferrobase-data/src/route_codes.rs`; `crates/ferrobase-js/tests/tokens.rs`, `crates/ferrobase-data/tests/route_codes.rs` | `crates/ferrobase-js/src/{primitives.rs,pool.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/Cargo.toml`; `crates/ferrobase-data/src/{database.rs,lib.rs}`; `crates/ferrobase/src/{lib.rs,backend.rs}`; `crates/ferrobase/tests/routes_http.rs` (H13); `client/src/server.d.ts` |
| 15 | `crates/ferrobase/src/test_server.rs`, `crates/ferrobase-data/src/shifted_clock.rs`; `crates/ferrobase/tests/test_server.rs`; `client/src/testing.ts`, `client/tests/testing.test.ts`, `client/tests/fixtures/harness/server/index.ts` | `crates/ferrobase/src/{main.rs,lib.rs,http.rs}`, `crates/ferrobase-data/src/lib.rs`; `client/package.json` (the export `./testing`) |
| 16 | `crates/ferrobase/tests/route_settings.rs`; `example/server/routes.ts`, `example/server/routes.test.ts`, `example/vitest.config.ts` | `crates/ferrobase/src/{server_code_settings.rs,main.rs,lib.rs}`; `example/server/index.ts`, `example/package.json`; `client/README.md`, `README.md` |
| 17 | `crates/ferrobase/tests/routes_auth.rs` | `crates/ferrobase/src/{routes_http.rs,http.rs,lib.rs,backend.rs}`, `crates/ferrobase/src/dev/session.rs`; `crates/ferrobase-js/src/{route_call.rs,primitives.rs}`; the facts file (F55) |
| 18 | `crates/ferrobase/tests/route_keys.rs` | `crates/ferrobase-auth/src/secrets.rs` (two labels); `docs/specs/2026-12-10-auth-1c-design.md` (the table of labels, section 10); `crates/ferrobase/src/{routes_http.rs,backend.rs,lib.rs,test_server.rs}`; `crates/ferrobase-js/src/tokens.rs` (removes `FileTokenKey`); `crates/ferrobase/tests/routes_http.rs` (deletes H13) |
| 19 | `example/server/routes-auth.test.ts` | `crates/ferrobase/src/test_server.rs`; `client/src/testing.ts`, `client/tests/testing.test.ts` |
| 20 | — | `.github/workflows/ci.yml`, `README.md`, `client/README.md`, `docs/specs/2026-12-06-js-runtime-3-design.md` (new section 22; lines 31, 45, 58, 159; sections 6.4, 7.3, 13, 15.2; the 3b row of section 2), `docs/specs/2026-11-30-ferrobase-design.md` (lines 133, 276 and 306 of section 4 and 6; the 3b row of section 12), `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md` (the data step: lines 32 and 186), `crates/ferrobase/tests/readme.rs` |

## Names that the tasks share

Plan 1's table, and:

| Name | Defined in | Used in |
|---|---|---|
| `RegistrationKind::Route`, `RouteMethod`, `RoutePattern`, `RouteEntry`, `RouteTable`, `RouteLookup`, `RouteMatch`, `Registrations::routes` | Task 11 | 12, 13, 15, 17 |
| `Class::Route`, `TopTarget::Route { index }`, `CallTarget::Route { index }`, `RouteRequest`, `RouteIdentity`, `RouteBody`, `RouteResponse`, `RouteResponseBody`, `RouteLimits`, `Pool::route`, `CallError::Thrown { reason, field }` | Task 12 | 13, 15, 17 |
| `RouteCaller`, `CallerRefusal`, `NoCallers`, `RouteService`, `RouteSettings`, `routes_http::router`, `api_not_found` | Task 13 | 15, 16, 17, 19 |
| `TokenKey`, `FileTokenKey`, `Pool::attach_token_key`, `Database::{code_issue, code_redeem}`, `MAX_CODE_TRIES = 5` | Task 14 | 18 |
| `ShiftedClock`, `test_server::run`, `@ferrobase/client/testing` (`startServer`, `TestServer`) | Task 15 | 16, 19 |
| `RouteIdentity::{mark, scopes}` (and the `session` of its `user`), `AuthRouteCaller`, `MasterTokenKey` | Tasks 17, 18 | 19 |

## Pre-flight scan

Files and interfaces that more than one task of 3b touches. An executor who finds a row false stops and reports.

| # | File or interface | Tasks | Ruling |
|---|---|---|---|
| P1 | `crates/ferrobase-js/src/server_module.js` | 2, 3, 4, 6, 8, 9, 10, 10b, 11, 12, 14 | In task order. The globals move to `web::SCRIPT` (Task 4); the exports of `ferrobase:server` stay in this file (`kv`, `cron`, `routes`, `tokens`, `codes`) |
| P2 | `Place::attempt` (`shared.rs`) | 2, 3, 12 | Task 2 adds the side source; Task 12 adds the route channels of the first attempt that starts. No other task changes the loop |
| P3 | `RawRegistration` and `Registrations` (`table.rs`), `same_table` (`pool.rs:1317`) | 9, 10b, 11 | Task 9 adds `name`, `spec`, `payload`, `cron`; Task 10b adds `has_down`, `migration_steps`; Task 11 adds `method`, `path`, `public`, `stream`, `routes`. `same_table` (fact F10; the compare of two loads, in `pool.rs`) compares each new field |
| P4 | `client/src/server.d.ts` | 8, 9, 10, 11, 12, 14 | In task order; each task adds a type test |
| P5 | `crates/ferrobase/src/http.rs` (`app_router`) | 13, 15, 17 | 13 adds the `routes` parameter; 15 adds the control router of `test-server` only; 17 takes the `api` parameter of 1c and keeps one copy of `/api/{*rest}` (axum panics at two equal routes) |
| P6 | `Cargo.toml` and `Cargo.lock` | 1, 14, 17 | The crate lines of ruling 24 are 1c's; at the merge of 1c (before Task 17) keep one line for each crate |
| P7 | `CallError::Thrown` | 12 | Gets `reason` and `field`; each match in `after.rs`, `jobs.rs`, the tests adds `..` |
| P8 | `ferrobase_data::User` | 17 | Before 1c it is `{ id, role }` (F25); after, `{ id, role, session }` (F33). Tasks 11 to 16 make a `User` only through `RouteIdentity::user`, so Task 17 changes one place |
| P9 | `ShiftedClock` and the test servers (pre-flight S9) | 15; 1c | After the merge of 1c: one `ShiftedClock`, `ferrobase_data::ShiftedClock` of Task 15; 1c's `ferrobase_auth::test_support::ShiftedClock` becomes `pub use ferrobase_data::ShiftedClock`, and the type gets the method `set(ms)` that 1c's tests call to move the clock back (ruling 36). 1c's binary `ferrobase-test` stays for 1c's client tests of auth; `ferrobase test-server` is the harness of apps |

---

## Stage D: routes

### Task 11: The registration of a route, and the route table

**Files:**
- Create: `crates/ferrobase-js/src/routes.rs`; `crates/ferrobase-js/tests/route_table.rs`
- Modify: `crates/ferrobase-js/src/table.rs` (`RegistrationKind::Route`, the new raw fields, `Registrations::routes`), `pool.rs` (`same_table` compares the new fields; fact F10), `server_module.js` (`export const routes`), `lib.rs`; `client/src/server.d.ts`, `client/tests/server-types.test.ts`

**Interfaces:**
- Consumes: fact F10; `Registrations::check_mapped`; ruling 4, 32.
- Produces:

```rust
/// The methods that a route registers (ruling 32: `HEAD` is served by `Get`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RouteMethod { Get, Post, Put, Patch, Delete }
/// A path pattern below `/api/app` (ruling 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePattern { /* segments */ }
impl RoutePattern {
    /// Parses `text`: `/` then segments joined by `/`; a literal segment is 1 to 64 characters of
    /// `[A-Za-z0-9._~-]`; `:name` and a last `*name` have a name of `[a-z][A-Za-z0-9_]*`, at most 32 characters, each
    /// name once; at most 32 segments and 256 bytes; `/` alone is the root. A trailing `/` is refused.
    pub fn parse(text: &str) -> Result<RoutePattern, String>;
    /// The text as registered, for a log line and the span.
    pub fn text(&self) -> &str;
}
/// One route of the table.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteEntry { pub method: RouteMethod, pub pattern: RoutePattern, pub public: bool, pub stream: bool, pub index: usize }
/// The routes of a generation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteTable { /* … */ }
/// The answer of a lookup.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteLookup { Found(RouteMatch), MethodNotAllowed { allow: Vec<&'static str> }, NotFound, BadPath }
#[derive(Debug, Clone, PartialEq)]
pub struct RouteMatch { pub entry: RouteEntry, pub params: BTreeMap<String, String> }
impl RouteTable {
    /// The route of `method` (`HEAD` reads `Get`) and `path` (the part after `/api/app`, raw, with its percent forms).
    /// Each segment is percent-decoded before it is compared or put in a parameter; a segment that does not decode to
    /// UTF-8, or a decoded `.` or `..`, gives `BadPath`. An empty path and `/` are the root. A trailing `/` of a path
    /// that is not the root is dropped before the match.
    pub fn find(&self, method: &str, path: &str) -> RouteLookup;
}
// table.rs: RegistrationKind::Route; RawRegistration gets `method: Option<String>`, `path: Option<String>`,
// `public: Option<f64>` and `stream: Option<f64>` (1 for true, 0 for false, NaN for a value that is not a boolean, as
// `attempts` does); Registrations gets `pub routes: RouteTable`.
```

  JS: `routes.get(path, fn, options)`, `routes.post`, `routes.put`, `routes.patch`, `routes.delete`; `options` is `{ public?: boolean, stream?: boolean }`. Load only.

**Rules:**
- The load refuses (a registration error with the position): a path that does not parse (the message of `RoutePattern::parse`), an option that is not a boolean, a function that is not a function, and two routes of one method whose patterns have the same shape (the same literals in the same places, a parameter in the same places, whatever the names): `route_conflict: GET /notes/:id and GET /notes/:key`.
- The match order: at each segment a literal wins over `:name`, which wins over `*name`; the first match in that order is the route (a depth-first walk with back-tracking, so `/a/:x/c` and `/a/b/:y` both match their paths). `*name` takes the rest of the path, at least one segment, joined with `/`.
- `MethodNotAllowed` lists the methods of the paths that match, in the order `GET, HEAD, POST, PUT, PATCH, DELETE`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/route_table.rs`: RT1 `a_pattern_parses_and_each_bad_form_is_refused` (tables of 15 good and 15 bad patterns; not empty); RT2 `a_literal_wins_over_a_parameter_which_wins_over_a_rest`; RT3 `back_tracking_finds_the_route_of_each_path`; RT4 `percent_forms_are_decoded_in_parameters_and_dot_segments_are_refused` (`/files/a%2Fb` gives `a/b` in one parameter; `/files/%2e%2e` is `BadPath`; `/files/%ff` is `BadPath`); RT5 `head_reads_get_and_a_missing_method_lists_the_allowed_ones`; RT6 `a_trailing_slash_of_a_request_is_dropped`; RT7 `two_routes_of_one_shape_refuse_the_bundle_with_both_patterns`; RT8 `a_registration_after_the_load_throws_unavailable_here`; RT9 `two_loads_with_a_different_route_option_differ` (`same_table` sees `public`).
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test route_table`. Expected: assertion failures (`find` gives `NotFound` for each path; the load accepts each bundle).
- [ ] **Step 3: Implement.** `client/src/server.d.ts` gets the `routes` object with `RouteFunction = (request: Request, ctx: RouteContext) => Response | Promise<Response>` and `RouteContext { user: User | null; db: UserDb & ReadDb; admin: { db: Db }; params: Readonly<Record<string, string>>; route: string }`; for a route with no `public` option the type of `ctx.user` is `User` (an overload on the literal `{ public: true }`). A type test: `ctx.user.id` with no check is an error on a public route and passes on a private one.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test route_table --test load --test swap`, and in `client/` `pnpm exec tsc --noEmit` and `pnpm exec vitest run tests/server-types.test.ts`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: route registrations and the route table`.

### Task 12: Route calls on the shared threads **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/route_call.rs`, `crates/ferrobase-js/src/web/route.js`; `crates/ferrobase-js/tests/route_calls.rs`
- Modify: `crates/ferrobase-js/src/shared.rs` (`Class::Route`, `TopTarget::Route`, the route channels of an attempt), `call.rs` (`CallTarget::Route`), `side.rs` (`SideKind::Respond`), `pool.rs` (`PoolSettings::route_calls`; `Pool::route`), `primitives.rs` (the views of a route call), `trace.rs` (`ferrobase.route`), `server_module.js` (`runCall` of the kind `route`, `dbFor('route')`), `lib.rs`; each match on `CallError::Thrown` (P7)

**Interfaces:**
- Consumes: `RouteMatch` (Task 11); `Side`, `StreamTable`, `Incoming`, `Outgoing` (Tasks 2, 5); `Request`, `Response` (Task 5); facts F3 to F6, F9, F11, F15.
- Produces:

```rust
/// The caller of a route: the user, as the rules see it, and the scopes of an API token (`None` for a session and
/// before 1c). Task 17 adds the mark of 1c, and the user gets 1c's session values (P8).
#[derive(Debug, Clone, PartialEq)]
pub struct RouteIdentity { pub user: User, pub scopes: Option<RouteScopes> }
/// The scopes of an API token that the call needs (ruling 28; pre-flight B2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteScopes { pub read: bool, pub write: bool }
/// The body of a route request, which the HTTP side fills.
pub struct RouteBody { pub chunks: tokio::sync::mpsc::Receiver<Result<Bytes, BodyEnd>>, pub limit: u64 }
/// How a body that the HTTP side read ended early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEnd { TooLarge, Cut }
/// One route request.
pub struct RouteRequest {
    pub matched: RouteMatch,
    pub method: String,
    /// The URL of the request as the JS sees it: the origin of the server and the path and query of the request.
    pub url: String,
    /// The request headers, in order, with their names in lower case; `authorization` and `cookie` are removed.
    pub headers: Vec<(String, String)>,
    pub caller: Option<RouteIdentity>,
    /// `None` for `GET` and `HEAD` and for a request with no body.
    pub body: Option<RouteBody>,
    pub request_id: String,
}
/// The limits of a route call.
#[derive(Debug, Clone, Copy)]
pub struct RouteLimits { pub call: Duration, pub stream_call: Duration, pub wait: Duration }
/// The answer of a route call.
pub enum RouteResponse {
    Head { status: u16, headers: Vec<(String, String)>, body: RouteResponseBody },
    /// An answer of ruling 13. `message` is the text for the client: fixed for `server_error`.
    Error { status: u16, code: String, message: String, field: Option<String>, reason: Option<String> },
}
pub enum RouteResponseBody { Empty, Bytes(Bytes), Stream(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>) }
impl Pool {
    /// Runs one route call: waits at most `limits.wait` for a place of `Class::Route` (else `server_busy` 503), runs
    /// the call with the limit `limits.call` (or `limits.stream_call` for a route with `stream`), and gives the answer
    /// when the head of the `Response` comes or the call ends. A stream body goes on after this returns, on a task
    /// that holds the place. The drop of this future before the head cuts the call.
    pub async fn route(self: &Arc<Self>, request: RouteRequest, limits: RouteLimits) -> RouteResponse;
}
// shared.rs: Class::Route (index 2; the class arrays get 3 places); TopTarget::Route { index }; TopCall gets
// `pub(crate) route: Option<Arc<RouteChannels>>` (the body and the head sender; the first attempt that starts takes them).
// call.rs: CallTarget::Route { index } with the kind text `route`. PoolSettings gets `route_calls` (half of the places,
// at least 1). CallError::Thrown gets `reason: Option<String>` and `field: Option<String>`.
```

  The input of a route call: `{ request: { method, url, headers, body: <stream id> | null }, params, route: <pattern>, user: { id, role } | null }`. The JS half (`web/route.js` gives the internal builder of the `Request`) builds `request` (a `Request` whose `body` is a Rust-backed `ReadableStream`), and `ctx = { user, params, route, db, admin: { db } }`, awaits the function, checks that the result is a `Response` (else it throws a `TypeError` "a route must return a Response", which is a 500), and sends `{ op: 'respond', h, status, headers, body: 'none' | 'bytes' | 'stream' }` (the bytes of a body that is not a `ReadableStream` with it, read with `arrayBuffer()`). For `stream`, the answer is `{ stream: <outgoing id> }`, and the JS pipes the body into it with `body.write`; `runCall` returns after the last chunk.

**Rules:**
- **The views of a route call (ruling 6, changed for pre-flight B1).** `dbFor('route')` is a frozen object whose every function throws `unavailable_here` ("in a route use ctx.db, which acts for the caller, or ctx.admin.db, which has full authority"). `ctx.db` sends the new view `route` with `as` = the caller; `ctx.admin.db` sends the new view `admin` (full authority). The views `ctx` and `tx` keep their 3a meaning: `jobs.enqueue`, `can`, `authorize` and (Tasks 8 and 14) `kv`, `tokens` and `codes` send `ctx` or `tx` with `as: null` (`server_module.js:374`, `:819`), and they work in each route, also a public route with no caller. **Rust also decides** (spec 15.1 makes server code trusted, so this check stops a mistake, not an attack; the host does not trust the view text): `Outside` gets `route: Option<RouteScope>` (`RouteScope { caller: Option<RouteIdentity> }`); in a route call a request with `view: 'global'` is refused with the same `unavailable_here`; a request with `view: 'route'` must name `as` with the id of the caller, and Rust uses `RouteIdentity::user` (not the `{ id, role }` of the text) for its authority; a `route` request in a call with no caller is refused (`unavailable_here`: "a public route with no caller has no ctx.db; check the token or the code, then use ctx.admin.db"); `view: 'admin'` is full authority; `view: 'route'` or `admin` outside a route call is refused. `db.as(user)` on `ctx.admin.db` works as on the global `db`.
- **Scopes (ruling 28, pre-flight B2).** For a caller whose `scopes` is `Some(s)` with `s.write` false, Rust refuses each `write` request and each `begin` of the view `route` with `insufficient_scope`; a read passes. `ctx.admin.db` is not limited by the scopes (trusted code).
- **Transactions (pre-flight S1).** `ctx.admin.db.transaction(run, options)` sends `begin` with `view: 'admin'` and works as the global `db.transaction` of a job. `ctx.db.transaction(run)` is that transaction with `run(tx.as(caller))`: each request of its `tx` names `as` = the caller, and Rust checks it as for `route`.
- `can`, `authorize`, `kv`, `jobs.enqueue`, `log`, `fetch`, the timers, `tokens` and `codes` (Task 14) work in a route.
- The origin of the writes of a route call: `Origin { request_id, caller: the caller's user, depth: 0, chain: [] }`.
- **The place and the wait.** `Pool::route` waits for `Pool::place(Class::Route)` with the limit `limits.wait`, on the pool's timer (the held timer of a test holds it). At most `route_calls` route calls hold a place. A wait that ends gives `Error { status: 503, code: "server_busy", message: "the server is busy; send the request again" }` and the header `Retry-After: 1` (Task 13 adds the header).
- **The answer.** `Pool::route` spawns the run of the call on the current tokio runtime and waits for the first of: the head (a `oneshot` that the `respond` request fills), or the end of the call. A call that ends with no `respond` gives the `Error` of ruling 13 from its `CallError`: `Thrown` with `code` `rejected` → 400 with `reason`, `field` and the app's message; `invalid_row` → 400 with `field`; `rule_denied` → 403 ("this request is not permitted"); `not_found` → 404 with the message of the error; `invalid_token`, `token_expired` → 401; `invalid_code` → 400; `conflict` → 409 with `field`; `insufficient_scope` → 403; `server_busy`, `hook_timeout` → 503 with `retryAfter: 1`; `too_large` → 413 (pre-flight N20: the body reader of `web/body.js` throws a `FerrobaseError('too_large')` with a `TypeError` as its `cause`, so `CallError::Thrown.code` holds the code; `CallError::Thrown` holds only the code of a `FerrobaseError`, `shared.rs:79`); each other end (a throw, a time-out, out of memory, `NeverEnds`, a load failure, a thread end) → 500 `server_error` with the fixed message "the server could not answer this request" and an `error` event in the span with the mapped stack.
- A second `respond` of one call is refused with `unavailable_here`. A call that ends after its head with a stream that did not end: the receiver gets an `Err` chunk, so the client sees a cut answer (fact F53).
- **A drop of the future of `Pool::route` before the head** (the client went away) cuts the call: the spawned task holds an abort handle that the drop of a guard fires. After the head, a client that goes away makes `body.write` answer `cut`, and the call ends by itself or at its limit.
- **The span.** `Pool::route` makes `info_span!("ferrobase.route", package = "app", kind = "route", method, route = pattern, request_id, user.id, build_id, status, duration_us, outcome, reason)` (ruling 30) and gives it to the call as its trace (fact F15). `status` is recorded at the head; `outcome` at the end.
- A route call never takes a write runtime except as a server session of its own write (as a job).
- A test function (feature `test-support`): `__test.request(text)` sends `text` as a request of the database primitive with no check in JS, so that a test sees the decision of Rust alone (R3, R4).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/route_calls.rs`. A helper `route(server, method, path, caller, body) -> RouteResponse` finds the match in `server.pool.registrations().routes` and calls `Pool::route` with `RouteLimits { call: 10 s, stream_call: 10 s, wait: 0 }`; `read_all(body)` collects a body.
  - R1 `a_route_gets_its_request_and_params_and_returns_json`: `routes.get('/notes/:id', async (request, ctx) => Response.json({ id: ctx.params.id, user: ctx.user.id, url: request.url }))` gives 200, `content-type: application/json`, and the values.
  - R2 `ctx_db_reads_as_the_caller_and_admin_db_reads_all`: a note that the caller's read rule hides: `ctx.db.get` gives `null`; `ctx.admin.db.get` gives the note.
  - R3 `the_global_db_throws_in_a_route_and_rust_refuses_a_global_request`: the global `db.get` throws `unavailable_here` with "ctx.db"; a request text with `view: 'global'` that a test native sends (`__test.request(text)`) gets the same refusal from Rust (the twin: the same text in a job is served).
  - R4 `a_route_request_with_another_user_is_refused_by_rust` (`__test.request` with `view: 'route'` and the id of another user: `unavailable_here`).
  - R4b `the_role_in_a_route_request_text_is_ignored`: `__test.request` with `view: 'route'`, the caller's id and `role: 'admin'` reads a note whose read rule needs `admin`: the answer is `null` (Rust used the caller's role `member`).
  - R5 `a_public_route_with_no_caller_has_user_null_and_ctx_db_throws`.
  - R6 `each_error_code_maps_to_its_status_and_the_error_body`: a table over `rejected` 400, `invalid_row` 400, `rule_denied` 403, `not_found` 404, `invalid_token` 401, `token_expired` 401, `invalid_code` 400, `conflict` 409, `insufficient_scope` 403, `server_busy` 503 with `retryAfter` (the table is not empty).
  - R16 `enqueue_can_and_kv_work_in_a_private_and_a_public_route` (pre-flight B1): each route calls `jobs.enqueue`, `can`, `authorize` and `kv.set`; each answer is 200; one `_jobs` row and one `_kv` row for each.
  - R17 `transactions_of_ctx_db_and_admin_db_work_in_a_route` (pre-flight S1): `ctx.admin.db.transaction` writes a note the caller cannot write; `ctx.db.transaction` writes as the caller and a write that the caller's rule refuses rolls the transaction back with 403.
  - R18 `a_read_only_scope_refuses_a_write_of_ctx_db_and_passes_a_read` (pre-flight B2; a caller with `RouteScopes { read: true, write: false }`): `ctx.db.update` and `ctx.db.transaction` are 403 `insufficient_scope`; `ctx.db.get` passes; `ctx.admin.db.update` passes.
  - R7 `a_plain_throw_is_500_with_a_fixed_message_and_the_full_error_in_the_log` (`ferrobase_testlog::capture`: the event has the stack; the body has only the fixed message).
  - R8 `a_route_that_returns_a_plain_object_is_500_and_the_log_names_the_rule`.
  - R9 (Review Focus 2) `a_route_that_returns_with_a_fetch_and_a_timer_in_flight_answers_and_the_next_call_works`: the route starts a `setTimeout` of 1 h and a side request that the test server holds, returns `new Response('ok')`: the answer is 200 `ok`; the call ends (`wait_for_counts(|c| c.shared_calls == 0)`); the log has one `floating_promise` event (for the side request; the timer counts not, ruling 17); a second route call on the same thread gives 200. Each test of this task that blocks on a count of the pool is `#[tokio::test(flavor = "multi_thread")]`.
  - R10 `the_request_body_streams_in_and_the_response_streams_out`: the test feeds 5 chunks of 64 KiB into `RouteBody`; the route pipes `request.body` into `new Response(stream)` that counts bytes; the test reads the answer body chunk by chunk and sees 320 KiB in order; the head came before the test fed the last chunk (the order of two events).
  - R11 `a_body_over_its_limit_gives_413`: `RouteBody { limit: 100 KiB }` and the feeder sends `BodyEnd::TooLarge` after 100 KiB; the route calls `await request.text()` with no catch: 413 `too_large`.
  - R12 `with_each_route_place_taken_the_next_route_is_503_server_busy`: `route_calls: 1`; the first route waits at a gate (`wait_for_counts(|c| c.shared_calls == 1)`); the second gets 503 `server_busy` (`wait: 0`); after the gate opens, a third gets 200.
  - R13 `a_dropped_route_future_before_the_head_cuts_the_call`: the route waits at a gate; the test drops the future of `Pool::route`; `wait_for_counts(|c| c.shared_calls == 0)` with the gate still closed.
  - R14 `the_span_has_the_pattern_and_the_status_and_no_path_value`: the path `/notes/secret-value` of the pattern `/notes/:id`: the span has `route = "/notes/:id"`, `status = 200`; no field of the captured events holds `secret-value`.
  - R15 `a_write_of_a_route_has_the_caller_in_its_origin` (a `before` hook reads `ctx.user` of the write and stores its id).
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test route_calls`. Expected: assertion failures (`Pool::route` gives `Error 500` for each request).
- [ ] **Step 3: Implement.** Apply mutations by hand, one at a time: make Rust serve a `view: 'global'` request in a route call (R3 fails); take the role from the request text (R4b fails); skip the scope check (R18 fails); revert each.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test route_calls --test route_table --test side_requests --test web_bodies --test after --test jobs --test shared_pool`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `js: route calls on the shared threads`.

### Task 13: The HTTP layer of routes **[Security]**

**Files:**
- Create: `crates/ferrobase/src/routes_http.rs`; `crates/ferrobase/tests/routes_http.rs`
- Modify: `crates/ferrobase/src/http.rs` (`app_router` gets `routes: Router`), `lib.rs` (`serve_until` builds the route router; served with `ConnectInfo`), `backend.rs`, `crates/ferrobase/src/dev/session.rs` (the dev router mounts the route router on the current backend)

**Interfaces:**
- Consumes: `RouteTable::find`, `RouteLookup` (Task 11); `Pool::route`, `RouteRequest`, `RouteBody`, `BodyEnd`, `RouteResponse`, `RouteLimits` (Task 12); facts F26 to F28, F53, F54.
- Produces:

```rust
/// Why a bearer gives no caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerRefusal { pub code: &'static str, pub status: u16, pub message: String }
/// Who the bearer of a route request is (ruling 8). Task 17 implements it on the `Authenticator` of 1c.
pub trait RouteCaller: Send + Sync {
    /// The caller of the bearer `token`.
    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>>;
}
/// The caller of `serve` and `dev` before 1c: each bearer is refused (`invalid_token`, 401).
pub struct NoCallers;
/// The limits of the HTTP side of routes.
#[derive(Debug, Clone)]
pub struct RouteSettings { pub body_limit: u64, pub stream_limit: u64, pub limits: RouteLimits }
/// What the route router needs. `pool` gives the pool of now (`dev` changes it at a rebuild).
pub struct RouteService {
    pub pool: Box<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>,
    pub caller: Arc<dyn RouteCaller>,
    pub settings: RouteSettings,
    /// The origin of `request.url`: `http://127.0.0.1:<port>` before 1c; the public URL after Task 17.
    pub origin: String,
}
/// The router of `/api/app` and `/api/app/{*path}` for each method, and the 404 JSON of each other path below `/api/`
/// (`/api`, `/api/`, `/api/{*rest}`), until 1c brings its own (P5).
pub fn router(service: Arc<RouteService>) -> axum::Router;
```

**Rules, in the order of a request:**
1. Each answer of this router gets `X-Content-Type-Options: nosniff`, and `Cache-Control: no-store` when the route's `Response` sets none (ruling 14). An error body is `{"error": {"code", "message", "field"?, "reason"?}}` with `Content-Type: application/json`.
2. No pool, or the pool of a generation that has no routes: 404 `not_found`.
3. `RouteTable::find(method, path)`: `NotFound` → 404 `not_found`; `MethodNotAllowed` → 405 `method_not_allowed` with `Allow`; `BadPath` → 400 `invalid_request`.
4. The bearer: more than one `Authorization` header → 400 `invalid_request`; a header that is not `Bearer <token>` → 401 `invalid_token`; a private route with no header → 401 `invalid_token` with `WWW-Authenticate: Bearer`; a header on any route → `RouteCaller::caller`; a refusal → its status and code (ruling 7). `authorization` and `cookie` are not passed to the JS.
5. The body: for `GET` and `HEAD` the body is not read (`body: None`). A `Content-Length` above the limit (`body_limit`, or `stream_limit` for a `stream` route) → 413 `too_large` before the call. Else a pump task reads the body frames (`http_body_util::BodyStream`, fact F53) into the `RouteBody` channel (4 chunks), cuts each frame to chunks of at most `CHUNK_BYTES`, counts the bytes, and at the limit sends `BodyEnd::TooLarge` and stops; a client that goes away gives `BodyEnd::Cut`.
6. `Pool::route` with the `RouteLimits` of the settings. A 503 gets `Retry-After: 1`.
7. The answer: `RouteResponse::Head` → the status, the headers (a header that hyper refuses is dropped and logged at `warn` by its name), and the body (`StreamBody` of the receiver for a stream, fact F53). `HEAD` sends the head with no body. A route answer may not set `Set-Cookie` to a cookie whose name starts with `__host-fb_`, compared with no case (the 1c prefix): such a header is dropped with a `warn` event (a route must not overwrite the refresh cookie of 1c). A 503 and a 429 get `retryAfter` in the body and `Retry-After` (ruling 13).
8. `serve` serves the app router with `into_make_service_with_connect_info::<SocketAddr>()` (the throttle of Task 17 reads the peer; F39).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/routes_http.rs`. The helper `serve_routes(fixture)` starts the pool with `start_built` of `crates/ferrobase/tests/common/server_code.rs` on a new fixture app `crates/ferrobase/tests/fixtures/routes/`, builds `routes_http::router(RouteService { pool: <the Built's pool>, caller: TestCaller, … })` with a `TestCaller` that maps the bearer `t-alice` to alice and refuses each other bearer, and serves it with `axum::serve` on a `TcpListener` of 127.0.0.1 in the test (with `into_make_service_with_connect_info::<SocketAddr>()`). Requests go with `hyper_util`'s client over the real socket. H11 uses the `Harness` of `crates/ferrobase/tests/common/dev.rs` (as `dev_session.rs` does); H12 runs `serve --prebuilt` as `serve.rs` does.
  - H1 `a_private_route_with_a_good_bearer_answers_and_with_none_is_401_with_www_authenticate`.
  - H2 `an_unknown_path_is_404_json_and_a_wrong_method_is_405_with_allow_and_api_paths_never_fall_back_to_the_site` (`/api/nothing` is 404 JSON, not the `index.html` of the site).
  - H3 `a_public_route_answers_with_no_bearer_and_refuses_a_bad_bearer_with_401`.
  - H4 `head_sends_the_head_of_get_with_no_body`.
  - H5 `a_content_length_over_the_limit_is_413_before_the_call` (the fixture route writes a KV row at its start: with a `Content-Length` over the limit, no row; the twin, with a body under the limit, makes the row).
  - H6 (Review Focus 4) `a_chunked_body_over_the_limit_is_413_and_a_stream_route_reads_past_it`: 1.5 MiB with no `Content-Length` to a route without `stream: true` → 413; the same to a `stream: true` route → 200 with the byte count `1572864`; then a third request works.
  - H7 `a_streamed_download_arrives_in_chunks_before_the_route_ends`: the route writes one chunk, waits at a gate, writes a second; the client reads the first chunk while the gate is closed.
  - H8 `nosniff_and_no_store_are_set_and_a_route_cache_control_is_kept`.
  - H9 `authorization_and_cookie_do_not_reach_the_route` (the route returns its headers), and two `Authorization` headers are 400 `invalid_request`.
  - H10 `a_set_cookie_of_the_auth_prefix_is_dropped` (`__Host-fb_refresh` set and cleared, and `__HOST-FB_oauth`; a `Set-Cookie` of another name is kept).
  - H11 `a_route_of_dev_follows_the_backend_after_a_rebuild` (in `crates/ferrobase/tests/dev_session.rs`: a change of `server/index.ts` changes the answer of a route after the reload event of the dev socket).
  - H12 `serve_answers_private_routes_with_401_until_1c` (the `NoCallers` of `serve`).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test routes_http`. Expected: assertion failures (`/api/app/...` is served by the site).
- [ ] **Step 3: Implement.** Apply one mutation by hand: skip the bearer check of a private route; see H1 fail; revert.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test routes_http --test serve --test static_files --test dev_session`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `ferrobase: the HTTP layer of routes`.

### Task 14: Signed tokens and one-time codes **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/tokens.rs`, `crates/ferrobase-data/src/route_codes.rs`; `crates/ferrobase-js/tests/tokens.rs`, `crates/ferrobase-data/tests/route_codes.rs`
- Modify: `crates/ferrobase-js/src/{primitives.rs,pool.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/Cargo.toml` (`hmac`, `sha2`, `subtle`, `data-encoding`); `crates/ferrobase-data/src/{database.rs,lib.rs}`; `crates/ferrobase/src/{lib.rs,backend.rs}` (`serve` and `dev` attach `FileTokenKey::open_or_create(<data>)`; Task 15 attaches it in `test-server`); `crates/ferrobase/tests/routes_http.rs` (H13); `client/src/server.d.ts`

**Interfaces:**
- Consumes: ruling 23; fact F21 (the writer command shape); `Database::clock()`.
- Produces:

```rust
// ferrobase-js
/// The keys of tokens and codes (ruling 23). Each MAC takes parts, each prefixed by its length.
pub trait TokenKey: Send + Sync {
    fn token_mac(&self, parts: &[&[u8]]) -> [u8; 32];
    fn code_mac(&self, parts: &[&[u8]]) -> [u8; 32];
}
/// The key of `<data>/server-code.key` (before 1c): 32 random bytes, made at the first start with mode 0600; a file
/// that another user can read, or that does not hold 32 bytes, is refused. Two HMAC-SHA-256 keys come from it with the
/// fixed labels `ferrobase/route-token` and `ferrobase/route-code`.
pub struct FileTokenKey { /* … */ }
impl FileTokenKey { pub fn open_or_create(data: &Path) -> std::io::Result<FileTokenKey>; }
impl Pool { pub fn attach_token_key(&self, key: Arc<dyn TokenKey>); }
// ferrobase-data
pub const MAX_CODE_TRIES: i64 = 5;
/// The answer of a redeem.
#[derive(Debug, Clone, PartialEq)]
pub enum Redeemed { Subject(String), Invalid }
impl Database {
    /// Stores a code: `mac` is the keyed hash of the code, never the code. Its own small transaction on
    /// `_route_codes`, with the claim of its request.
    pub fn code_issue(&self, package: &str, id: &str, purpose: &str, subject: &str, mac: [u8; 32], expires_at: i64, claim: Option<Arc<WriteClaim>>) -> Result<(), DbError>;
    /// In one writer transaction: reads the row of `(package, id)`; when it is live (not used, not expired, fewer than
    /// `MAX_CODE_TRIES` wrong tries) and its purpose is `purpose`, compares `mac` with the stored one in constant time;
    /// a match sets `used_at` and gives the subject; a mismatch raises `tries` and gives `Invalid`. Each other case
    /// gives `Invalid` and changes nothing.
    pub fn code_redeem(&self, package: &str, id: &str, purpose: &str, mac: [u8; 32], claim: Option<Arc<WriteClaim>>) -> Result<Redeemed, DbError>;
}
```

  JS: `tokens.sign({ purpose, subject, data, ttl })` → the token text; `tokens.verify(text, { purpose })` → `{ subject, data, expiresAt }`, or throws a `FerrobaseError` `invalid_token` or `token_expired`; `codes.issue({ purpose, subject, ttl, digits })` → `{ id, code }`; `codes.redeem({ id, code, purpose })` → the subject, or throws `invalid_code`. Each is a request of the database primitive (not a side request: served in order), with `view: 'tx'` while a transaction is open and `view: 'ctx'` with `as: null` else (pre-flight S6): `{ op: 'token.sign' | 'token.verify' | 'code.issue' | 'code.redeem', name, view, as: null, … }`; the MACs and the random digits are made in Rust.

**Rules:**
- **A token** is `fb1.<payload>.<mac>`: `payload` is base64url (no padding) of the JSON `{"p":purpose,"s":subject,"d":data,"e":expires_at_ms}`; `mac` is base64url of `token_mac(["ferrobase-route-token", package, payload_text])`. Verify: split in three, recompute the MAC, compare in constant time through the one function `mac_eq` (`subtle::ConstantTimeEq`; ruling 37: each compare of a MAC in the crate goes through it), then parse, then compare the purpose, then the expiry against the writer's clock. Each failure but the expiry is `invalid_token` with one fixed message (no hint of which check failed). Limits: `purpose` 1 to 64 bytes of `[a-z0-9_.:-]`; `subject` 1 to 256 bytes; `data` JSON of at most 2 KiB; `ttl` 1 s to 30 days (else `TypeError`); a token text of more than 4 KiB is `invalid_token` before any work.
- **A code**: `digits` 6 to 10 (default 6); each digit from one random byte with rejection sampling (`digit_of(byte) -> Option<u8>`: a byte from 250 to 255 is rejected and a new byte is read; else `byte % 10`; no modulo bias), the bytes from a `ByteSource` trait whose production form is `getrandom` and whose test form gives scripted bytes; `id` a ULID; `ttl` 1 s to 1 h; the row stores `code_mac(["ferrobase-route-code", package, id, code])`. Redeem: the same MAC of the given code, then `code_redeem`. A code that is not all digits of the right count is `invalid_code` with no database read. The writer serializes two redeems of one code, so one wins (Review Focus 5).
- The table: `_route_codes (package TEXT NOT NULL, id TEXT NOT NULL, purpose TEXT NOT NULL, subject TEXT NOT NULL, mac BLOB NOT NULL, expires_at INTEGER NOT NULL, tries INTEGER NOT NULL, used_at INTEGER, created_at INTEGER NOT NULL, PRIMARY KEY (package, id)) STRICT`; the trim deletes rows that expired or were used more than 1 day ago.
- `codes.issue` and `codes.redeem` work outside a transaction only; in the writer scope, in a guard and in a hook they throw `unavailable_here` (a code is not part of a record write; an orphan code expires). `tokens.sign` and `tokens.verify` work in each call kind but a guard and the load.
- A code, a token and a MAC never go into a span, an event or an error message.
- With no key attached (`Pool::attach_token_key` was not called), each of the four throws `unavailable_here` ("no key is attached"; ruling 35).

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase-js/tests/tokens.rs` (a `TestClock`; a key of fixed bytes through a test `TokenKey`):
  - T1 `a_signed_token_verifies_with_its_purpose_subject_and_data`.
  - T2 `a_token_of_another_purpose_or_with_one_changed_byte_is_invalid_token` (each of the three parts changed; the message is the same text in each case).
  - T3 `a_token_expires_at_its_ttl_on_the_clock` (advance `ttl - 1 ms`: valid; 1 ms more: `token_expired`).
  - T4 `a_code_redeems_once_and_a_second_redeem_is_invalid_code`.
  - T5 `five_wrong_codes_end_a_code_and_the_right_code_then_is_invalid` (the sixth try, with the right code, is `invalid_code`).
  - T6 (Review Focus 5) `two_redeems_of_one_code_at_one_time_give_exactly_one_subject`: two route calls on two places redeem the same code; both requests are held at the writer by a gated `with_writer` job of the test until both are in the writer's channel (`Pool::wait_for_requests_for_tests("\"op\":\"code.redeem\"", 2)`), then the gate opens: one answer is the subject, the other `invalid_code`.
  - T7 `an_expired_code_is_invalid_code`.
  - T8 `the_digit_sampler_rejects_250_to_255_and_maps_each_digit_from_25_bytes` (a unit test of `digit_of` over each byte 0 to 255, no randomness: the bytes 250 to 255 give `None`, and each digit 0 to 9 comes from exactly 25 bytes; and a code made from a scripted `ByteSource` of `[255, 3, 250, 7, …]` skips the rejected bytes). A mutation of the sampler to `byte % 10` with no rejection fails it.
  - T11 `tokens_and_codes_with_no_key_are_unavailable_here`.
  - T9 `no_code_token_or_mac_is_in_the_log` (`ferrobase_testlog::capture` over T1 and T4; the texts are absent from each field).
  - T10 `codes_in_a_transaction_or_a_hook_are_unavailable_here`.

  `crates/ferrobase-data/tests/route_codes.rs`: `a_redeem_compares_the_mac_and_raises_tries`, `the_rows_of_one_package_are_not_redeemed_by_another`, `the_trim_deletes_expired_and_used_codes`, `raw_sql_cannot_read_route_codes`.

  `crates/ferrobase/tests/routes_http.rs` (add): H13 `the_key_file_is_made_with_mode_0600_and_a_file_that_others_can_read_stops_the_start`.
- [ ] **Step 2: Run** `cargo test -p ferrobase-js --features test-support --test tokens`, `cargo test -p ferrobase-data --test route_codes`, `cargo test -p ferrobase --features test-support --test routes_http -- the_key_file`. Expected: assertion failures.
- [ ] **Step 3: Implement**, with the types in `client/src/server.d.ts`.
- [ ] **Step 4: Run** the three commands of Step 2 again, and `pnpm exec tsc --noEmit` in `client/`. Expected: all pass. Apply mutations by hand, one at a time: drop the purpose check (T2 fails); sample with `byte % 10` and no rejection (T8 fails); revert each. No test claims to see a timing difference (ruling 37): the commit body says that `rg` finds no compare of a MAC value outside `mac_eq`.
- [ ] **Step 5: fmt, clippy, commit** `js, data: signed tokens and one-time codes for public routes`.

### Task 15: The test harness **[Security]**

**Files:**
- Create: `crates/ferrobase/src/test_server.rs`, `crates/ferrobase-data/src/shifted_clock.rs`; `crates/ferrobase/tests/test_server.rs`; `client/src/testing.ts`, `client/tests/testing.test.ts`, `client/tests/fixtures/harness/server/index.ts`
- Modify: `crates/ferrobase/src/main.rs` (the command `test-server`), `lib.rs`, `http.rs` (the control router is merged only by `test_server::run`), `backend.rs` (`test-server` attaches `FileTokenKey` of its temporary data directory, pre-flight N13); `crates/ferrobase-data/src/lib.rs`; `client/package.json` (`"./testing": "./src/testing.ts"`)

**Interfaces:**
- Consumes: `serve_until` and its `Ends` (fact F27); `Pool::settled()`, `Jobs::idle()`, `Cron::idle()`; rulings 25 to 27.
- Produces:

```rust
// ferrobase-data
/// A clock that is the system time plus an offset that only grows (ruling 27). `advance` ends each `sleep_until`
/// whose time it reaches; the system time ends the others.
pub struct ShiftedClock { /* AtomicI64 offset, watch::Sender<i64> */ }
impl ShiftedClock { pub fn new() -> ShiftedClock; pub fn advance(&self, by_ms: i64) -> i64; }
impl Clock for ShiftedClock { /* now_ms = system + offset; sleep_until waits for the earlier of the system time and an advance */ }
// ferrobase
/// `ferrobase test-server --app <dir> [--prebuilt <dir>]`: `serve` on 127.0.0.1 with a free port, a temporary data
/// directory that it makes and removes at its end (there is no option for a data directory: pre-flight S18, ruling
/// 25), the `ShiftedClock`, and the control router. It prints one ready line `{"event":"ready","url":…,"buildId":…}`
/// and stops at the end of its stdin or at SIGTERM.
pub async fn run(args: TestServerArgs) -> anyhow::Result<()>;
/// The guard of each control route (ruling 26): the peer of `ConnectInfo` is a loopback address, `Host` is
/// `127.0.0.1:<port>` or `localhost:<port>`, and `Content-Type` is `application/json`; else 403 `forbidden`.
fn control_guard(peer: SocketAddr, headers: &HeaderMap, port: u16) -> Result<(), StatusCode>;
```

  Control routes (only in `test-server`, behind `control_guard`; each is `POST` with a JSON body): `/_test/settled` → waits for `Pool::settled()`, answers `{}`; `/_test/jobs-idle` → waits until `Cron::idle()` and `Jobs::idle()` both hold (it loops: a job can add a job, a cron fire adds a job), answers `{}`; `/_test/clock` `{ "advanceMs": n }` (n ≥ 0) → `{ "now": ms }`.

  TypeScript (`@ferrobase/client/testing`):

```ts
export interface TestServer {
    readonly url: string
    fetch(path: string, init?: RequestInit): Promise<Response>
    readonly jobs: { idle(): Promise<void> }
    readonly hooks: { settled(): Promise<void> }
    readonly clock: { advance(ms: number): Promise<number> }
    stop(): Promise<void>
}
/** Starts `ferrobase test-server` for `app`; the binary is `FERROBASE_BIN`, else `ferrobase` on the PATH. */
export function startServer(options: { app: string; prebuilt?: string }): Promise<TestServer>
```

**Rules:**
- `test-server` is a command of the release binary (ruling 25). `serve` and `dev` never merge the control router; a test holds it (`/_test/clock` on `serve` is 404 JSON).
- The loopback check reads `ConnectInfo<SocketAddr>` of the request (not a header): `ip.is_loopback()`, and an IPv4-mapped loopback. The `Host` check stops a page of another site whose name resolves to 127.0.0.1 (DNS rebinding); the `Content-Type` check stops a cross-site form post, which a browser sends with no preflight.
- `startServer` sends `Content-Type: application/json` and the URL's host on each control request.
- `startServer` spawns the binary with `stdin` a pipe, reads stdout until the ready line (an event; no time bound but the test runner's own), and `stop()` closes stdin and waits for the exit of the child. A child that exits before its ready line rejects with its stderr.
- `fetch(path)` resolves `path` against `url`.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase/tests/test_server.rs` (runs the binary `ferrobase` of the test build with `--features test-support` through `env!("CARGO_BIN_EXE_ferrobase")`):
  - X1 `test_server_prints_its_ready_line_and_stops_at_the_end_of_stdin_and_removes_its_data`.
  - X2 `the_clock_route_moves_a_delayed_job_to_its_run` (a fixture app whose public route enqueues a job with `delay: 60_000` that writes a KV row; after `/_test/clock {advanceMs: 60000}` and `/_test/jobs-idle`, a second public route reads the row).
  - X3 `settled_waits_for_the_after_hook_of_a_write`.
  - X4 `the_control_routes_are_not_on_serve` (`serve` answers 404 JSON for each of the three).
  - X5 `the_loopback_check_refuses_each_other_peer` (a unit test of `control_guard` over a table of addresses, inside `test_server.rs` as `#[cfg(test)]`).
  - X5b `the_control_router_refuses_a_peer_that_is_not_loopback_and_a_bad_host_or_content_type`: the real control router, served in the test with axum's `MockConnectInfo` of `203.0.113.7:4000`: each of the three routes answers 403; with a loopback `MockConnectInfo`, a `Host: evil.example:<port>` is 403, a `Content-Type: text/plain` is 403, and the twin with each header right answers 200.
  - X7 `test_server_has_no_data_option` (`ferrobase test-server --data /tmp/x` fails with an unknown argument).
  - X6 `the_shifted_clock_ends_a_sleep_at_an_advance` (`crates/ferrobase-data`, a unit test).

  `client/tests/testing.test.ts` (with `client/tests/fixtures/harness/server/index.ts` copied over the server code of the example copy of `global-setup.ts`, then `ferrobase types`): `startServer gives a url and a public route answers`; `jobs.idle waits for a delayed job after clock.advance`; `hooks.settled waits for an after hook`; `stop ends the child`.
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test test_server` and `cargo test -p ferrobase-data --lib shifted_clock`, then `cargo build --release -p ferrobase` and in `client/` `pnpm exec vitest run tests/testing.test.ts`. Expected: assertion failures (`test-server` is an unknown command: the ready line never comes, and X1 fails on the exit status that it reads).
- [ ] **Step 3: Implement.** Apply one mutation by hand: merge the control router with no `control_guard` layer; see X5b fail; revert.
- [ ] **Step 4: Run** the commands of Step 2 again and `pnpm exec tsc --noEmit` in `client/`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `ferrobase, client: test-server and @ferrobase/client/testing`.

### Task 16: The route settings, the example app, and the documents of the routes

**Files:**
- Create: `crates/ferrobase/tests/route_settings.rs`; `example/server/routes.ts`, `example/server/routes.test.ts`, `example/vitest.config.ts`
- Modify: `crates/ferrobase/src/server_code_settings.rs` (the flags of ruling 33, with their largest values), `main.rs` (the flags on `serve`, `dev` and `test-server`), `lib.rs`; `example/server/index.ts` (imports `./routes`), `example/package.json` (`vitest` as a dev dependency, a `test:server` script); `client/README.md` (a section "Server code: routes, globals, KV, cron, tests"), `README.md` (one paragraph and the new flags)

**Interfaces:**
- Consumes: `RouteSettings`, `EgressSettings`, `PoolSettings::route_calls`; `startServer` (Task 15).
- Produces: `ServerCodeSettings` fields `route_calls`, `route_wait`, `route_body_limit_mb`, `route_stream_limit_mb`, `route_stream_limit`, `fetch_allow_cidr: Vec<IpNet>`, `fetch_calls`, `fetch_connections`; their flags; `ServerCodeSettings::routes() -> RouteSettings` and `egress() -> EgressSettings`.

**Rules:**
- Defaults: `--route-calls` half of the places (at most 1,000,000), `--route-wait-ms` 5,000, `--route-body-limit-mb` 1, `--route-stream-limit-mb` 1,024, `--route-stream-limit-ms` 600,000, `--fetch-calls` 8 (1 to 1,000), `--fetch-connections` 256 (1 to 100,000), `--fetch-allow-cidr` none (each a CIDR; a bad one refuses the start and names the flag). The `info` event `server_code_settings` gets each value.
- The example app gets: a private route `GET /notes/count` (`ctx.db.aggregate` of the caller's notes); a public route `POST /share` that makes a signed token for a note (`tokens.sign`, purpose `share`, ttl 1 day) and `GET /shared/:token` that verifies it and reads the note with `ctx.admin.db`; a `cron.schedule('digest', '0 6 * * *', 'note-digest', …)`; a KV counter of shares; the job `note-digest` writes the KV row `digest:last` with the time of its run, and a public route `GET /digest/last` reads it (pre-flight S12: `TestServer` gives no access to the child's output). `example/server/routes.test.ts` tests the public routes and the cron through `startServer` (the private route waits for Task 19).
- The README of `client/` says (pre-flight N11, N17): a token can be used again and again until its end (ruling 23); the `data` of a token is readable by its holder (base64, not encrypted: put no secret in it); before Task 17 a public route has no rate limit, and `codes.issue` has no cap for one subject, so an app that issues codes on request must limit it (for example with a KV counter); the app's TypeScript has the DOM types, so `FormData`, `WritableStream` and the other classes of ruling 15 that are not there compile and throw at run time.
- `--migration-step-limit-ms` (Task 10b) is in the README's list of flags.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase/tests/route_settings.rs`: one test for each flag (its default in the event, its given value, a value above its largest refused with the name of the flag, a bad CIDR refused). `example/server/routes.test.ts`: `a shared note opens with its token and not with a changed token`; `the digest runs at 06:00` (`clock.advance` to 06:00, `jobs.idle()`, then `GET /digest/last` gives the time of the run).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test route_settings`; `cargo build --release -p ferrobase`; in `example/`, `pnpm exec vitest run server/routes.test.ts`. Expected: assertion failures.
- [ ] **Step 3: Implement**, then the two README sections. The README of `client/` lists each global of ruling 15 and each one that is not there, the limits of `fetch` and of route bodies, and the harness.
- [ ] **Step 4: Run** the commands of Step 2, `cargo test -p ferrobase --features test-support --test readme --test settings`, and in `example/` `pnpm exec tsc --noEmit`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `ferrobase, example: route settings, an example of routes, and the documents`.

---

## Stage E: the caller from 1c (only after 1c is merged)

**Before Task 17:** merge `main` (with 1c) into `js-runtime-3b`. Solve P5, P6, P8 and P9 of the pre-flight scan in that merge commit, with these rulings: one copy of each crate line (1c's); one `/api/{*rest}` 404 route (1c's; Task 13's `api_not_found` goes); `RouteIdentity::user` gets the `session` field of 1c's `User` (fact F33) with `SessionKindValue::User` and `mfa: false` in each test caller until Task 17; one `ShiftedClock` (`ferrobase_data::ShiftedClock`, with a method `set(ms)` for 1c's tests; 1c's type becomes a `pub use` of it; ruling 36), and the run of 1c's client tests of auth through its `ferrobase-test` binary stays as it is. Run the targeted tests of Tasks 11 to 16 after the merge. Check facts F32 to F45 against the merged code; a false fact stops the work and is reported.

### Task 17: The caller of a route from the `Authenticator` of 1c **[Security]** (needs 1c)

**Files:**
- Create: `crates/ferrobase/tests/routes_auth.rs`
- Modify: `crates/ferrobase/src/routes_http.rs` (`AuthRouteCaller`, the scope check, the throttle), `http.rs`, `lib.rs`, `backend.rs` (`serve` uses `AuthRouteCaller`; the origin of `request.url` is the public URL), `crates/ferrobase/src/dev/session.rs`; `crates/ferrobase-js/src/route_call.rs` (`RouteIdentity` gets `mark`; `AuthRouteCaller` fills `scopes` from `Identity::scopes`, so Task 12's check of the writes of `ctx.db` holds for an API token: pre-flight B2), `primitives.rs` (the origin of a route's writes carries the mark); the facts file (F55)

**Interfaces:**
- Consumes: facts F33 to F42; `RouteCaller`, `RouteIdentity` (Tasks 12, 13).
- Produces:

```rust
// ferrobase-js
pub struct RouteIdentity {
    /// The caller with its session values (fact F33): never `User::server`.
    pub user: User,
    /// The `read` and `write` scopes of an API token (from `Identity::scopes`); `None` for a session.
    pub scopes: Option<RouteScopes>,
    /// The impersonation mark of the caller's session (fact F38); `None` else.
    pub mark: Option<CommitMark>,
}
// ferrobase
/// The caller of a route from 1c's authenticator, on a blocking thread (fact F34).
pub struct AuthRouteCaller { pub authenticator: Arc<dyn ferrobase_sync::auth::Authenticator> }
```

**Rules:**
- `AuthRouteCaller::caller` runs `authenticate(token)` with `spawn_blocking`. A refusal maps by `AuthRefusal::code()` (fact F36): `invalid_token` and `token_expired` → 401; `session_ended` → 401; `user_disabled` → 403; `server_busy` → 503; `storage` → 500 with a fixed message.
- **Scopes (ruling 28).** An identity with `scopes: Some(s)` needs `s.read` for `GET` and `HEAD` and `s.write` for each other method, else 403 `insufficient_scope`. `s.admin` adds nothing on a route. The scopes also go into the call (`RouteIdentity::scopes`), where Task 12 refuses each write and `begin` of `ctx.db` with no `write` scope.
- **The user of the rules.** `RouteIdentity::user` is `Identity::user` (its session values are the caller's; fact F35). `ctx.db` and `db.as(ctx.user)` in a route use it (Task 12's rule: Rust takes the user of the identity, not the text); a `db.as(other)` on `ctx.admin.db` makes `User::server` (fact F33) as in 3a.
- **The mark.** The `Origin` of each write of a route call of an impersonation caller has `mark` = `Identity::mark` (fact F38), also the writes of `ctx.admin.db` in that call (they act in the call of that caller); its jobs and `after` runs get it through the origin, as in 1c's merge of 3a.
- **The throttle (ruling 28).** Each request below `/api/app/` counts in class `G` of 1c by `limit_key(client_address(peer, forwarded_for, trusted_proxies))` (fact F41) before the bearer is read; a refusal is 429 `rate_limited` with `Retry-After` and `retryAfter` in the body (ruling 13, as 1c's body has it; fact F40).
- `request.url` uses the public URL of 1c (`--public-url`) as its origin.
- Record in the facts file, as F55, the exact name of the 1c test helper that makes a user and an access token (read it in `crates/ferrobase-auth/src/test_support.rs`) and of the helper that makes an API token with scopes; the tests below use them.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/routes_auth.rs` (a server with 1c's auth and the fixture app of Task 13): A1 `a_signed_in_caller_reaches_a_private_route_as_itself_with_its_role_and_session`; A2 `an_expired_token_is_401_token_expired`; A3 `a_token_of_an_ended_session_is_401_session_ended`; A4 `a_disabled_user_is_403_user_disabled`; A5 `an_api_token_with_read_calls_get_and_gets_403_insufficient_scope_on_post`; A6 `a_write_of_an_impersonation_caller_has_its_mark` (one row of the marks table of 1c with the commit's `seq`); A7 `a_rule_on_session_mfa_sees_the_session_of_the_caller` (a read rule that needs `session.mfa`: refused for a session with no second factor through `ctx.db`, allowed through `ctx.admin.db`); A8 `the_throttle_answers_429_after_the_limit_of_class_g` (1c's settings with a small class G limit); A9 `a_public_route_with_a_refused_bearer_is_401`; A10 `request_url_has_the_public_url`; A11 `a_read_token_on_a_get_route_that_writes_through_ctx_db_is_403` (pre-flight B2: no row is written; the twin with a `write` token writes it).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test routes_auth`. Expected: assertion failures (`NoCallers` refuses each token: A1 gets 401).
- [ ] **Step 3: Implement.** Apply mutations by hand, one at a time: give the scope check of the method `true` for each method (A5 fails); fill `RouteIdentity::scopes` with `None` for an API token (A11 fails); drop the mark from the origin (A6 fails); revert each.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test routes_auth --test routes_http` and `cargo test -p ferrobase-js --features test-support --test route_calls`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `ferrobase: the caller of a route from the authenticator of 1c`.

### Task 18: The keys of tokens and codes from the master key of 1c **[Security]** (needs 1c)

**Files:**
- Create: `crates/ferrobase/tests/route_keys.rs`
- Modify: `crates/ferrobase-auth/src/secrets.rs` (`MacLabel::RouteToken` `ferrobase/1/mac/route-token` and `MacLabel::RouteCode` `ferrobase/1/mac/route-code`, appended at the end of `ALL` (the arrays of MAC keys take their size from `ALL`, `secrets.rs:583`, `836`), and in `index` and `text`), `docs/specs/2026-12-10-auth-1c-design.md` (the table of labels, section 10, two rows); `crates/ferrobase/src/{routes_http.rs,backend.rs,lib.rs,test_server.rs}` (`MasterTokenKey`); `crates/ferrobase-js/src/tokens.rs` (`FileTokenKey` goes); `crates/ferrobase/tests/routes_http.rs` (H13 goes: K3 replaces it, pre-flight S11)

**Interfaces:**
- Consumes: fact F42; `TokenKey` (Task 14).
- Produces: `pub struct MasterTokenKey(Arc<ferrobase_auth::service::Auth>)` with `TokenKey` on `auth.master().mac_key(MacLabel::RouteToken | RouteCode).mac(parts)`, read at each use so that a rotation applies at once.

**Rules:**
- `serve`, `dev` and `test-server` attach `MasterTokenKey`. `FileTokenKey` and the file `<data>/server-code.key` are removed (no upgrade path: nothing is live). The note of ruling 23 holds: a rotation of the master key makes each token and each live code invalid.
- The CLI path of 1c that works with no server (`rotate-master-key` with no server) needs no change: the route keys are not stored.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/route_keys.rs`: K1 `a_token_signed_by_a_route_verifies_after_a_restart` (the same master key); K2 `a_master_key_rotation_makes_old_tokens_and_codes_invalid`; K3 `no_server_code_key_file_is_made`; K4 `the_two_labels_are_in_the_label_table_and_differ_from_each_other_label` (a unit test in `ferrobase-auth`).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test route_keys` and `cargo test -p ferrobase-auth --lib secrets`. Expected: assertion failures (K3: the file exists).
- [ ] **Step 3: Implement.** Delete H13 of `crates/ferrobase/tests/routes_http.rs` (the key file no longer exists). Apply one mutation by hand: derive both keys from the label `RouteToken`; see K4 fail; revert.
- [ ] **Step 4: Run** the commands of Step 2, `cargo test -p ferrobase --features test-support --test routes_http` and `cargo test -p ferrobase-js --features test-support --test tokens`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `auth, ferrobase: the keys of route tokens and codes come from the master key`.

### Task 19: A signed-in user in the harness, and the private route of the example (needs 1c)

**Files:**
- Create: `example/server/routes-auth.test.ts`
- Modify: `crates/ferrobase/src/test_server.rs` (the control route `/_test/user`), `crates/ferrobase/tests/test_server.rs`; `client/src/testing.ts` (`server.signIn`), `client/tests/testing.test.ts`

**Interfaces:**
- Consumes: the 1c helper of fact F55; `startServer` (Task 15).
- Produces: the control route `POST /_test/user` `{ "role": "member", "superuser"?: false }` → `{ "id", "token" }` (a new user and an access token of a new session of it, made with 1c's functions; only in `test-server`, behind the `control_guard` of Task 15, as the other control routes; `test-server` has only its own temporary database, so a superuser that it makes exists only there, ruling 25); `TestServer.signIn(options?: { role?: string }): Promise<{ id: string; token: string; fetch(path: string, init?: RequestInit): Promise<Response> }>` (its `fetch` sends `Authorization: Bearer <token>`).

**Rules:**
- The control route uses the auth functions of 1c (a system write of `users` and a session row), never a raw SQL write; it is a test route of the release binary's `test-server` only (Task 15's rule).

- [ ] **Step 1: Write the failing tests:** X8 `the_user_route_makes_a_user_whose_token_reaches_a_private_route`, X9 `the_user_route_is_not_on_serve`, and X5b of Task 15 extended to `/_test/user` (a peer that is not loopback gets 403) (`crates/ferrobase/tests/test_server.rs`); `signIn gives a fetch that reaches a private route as that user` (`client/tests/testing.test.ts`); `the count route counts only the notes of the caller` (`example/server/routes-auth.test.ts`: two users, notes of each made through `ctx.db` routes, each count is its own).
- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test test_server`; `cargo build --release -p ferrobase`; `pnpm exec vitest run tests/testing.test.ts` in `client/`; `pnpm exec vitest run server/routes-auth.test.ts` in `example/`. Expected: assertion failures (404 for `/_test/user`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the commands of Step 2 and `pnpm exec tsc --noEmit` in `client/` and `example/`. Expected: all pass.
- [ ] **Step 5: fmt, clippy, commit** `ferrobase, client: signed-in users in the test harness`.

### Task 20: CI, the documents, the spec record, and the full suites

**Files:**
- Modify: `.github/workflows/ci.yml` (the job of `client/` runs `tests/testing.test.ts`; the job of `example/` runs `pnpm run test:server` after the release build), `README.md`, `client/README.md` (the private routes and `signIn`), `crates/ferrobase/tests/readme.rs` (the flags of ruling 33 and `--migration-step-limit-ms` are in the README), `docs/specs/2026-12-06-js-runtime-3-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`, `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`

- [ ] **Step 1:** Make each edit of this list. Each one states what 3b built, and the ruling that it follows.
  - The 3-design spec: a new section 22 "Part 3b" with each ruling of plan 1 as "Ruling (3b plan, 2026-12-12)", and the change where an executor changed a ruling in a fix round; section 2's 3b row gets "built"; section 19 points to section 22; line 31 and section 2.2 "Globals" name the WinterTC subset of rulings 15 and 16 and the classes that are deferred (owner decision on pre-flight S3); line 45 says that the harness runs the server as a child process (ruling 25; pre-flight N1); line 58 says that the data step is built in 3b (Task 10b; ruling 2); line 159 says that 3b adds `routes`, `kv`, `cron`, `tokens` and `codes` (pre-flight N2); section 6.4's list of what works while a transaction is open gets `kv` (ruling 20), and a sentence that the side requests but `cancel` throw there (ruling 34); section 7.3's "end of a call" gets the timer rule of ruling 17 (pre-flight S2); section 13 gets the flags of ruling 33 and `--migration-step-limit-ms`, and its count of flags (pre-flight N3); section 15.2 says that the network is reached only by `fetch`, inside the egress limits of ruling 18 (pre-flight N3).
  - The master spec: line 276 names the WinterTC subset and the deferred classes (owner decision on pre-flight S3); line 306 says that the test harness starts the server as a child process (ruling 25); line 133 says that the data step is built (part 3b); section 12, the 3b row: built, with what is proved and what is not.
  - The 1a spec: lines 32 and 186 say that the data step is a `.data.ts` file beside the SQL file (part 3b, Task 10b); the SQL file format does not change.
- [ ] **Step 2: Run the full suites one time:** `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support`; `cargo build --release -p ferrobase`; in `client/` `pnpm exec vitest run` and `pnpm exec tsc --noEmit`; in `example/` `pnpm exec tsc --noEmit` and `pnpm run test:server`; the Playwright suite of `e2e/` with `FERROBASE_E2E_PORT=4300`. Each failure is fixed at its root cause in the task that owns the code.
- [ ] **Step 3: fmt, clippy, commit** `docs, ci: part 3b`.

## After the last task

1. The branch has one commit for each task at least, and no push.
2. Report to the owner: what is proved (the tests of each task), and what is not: a real public network for `fetch` (CI uses local servers), TLS of `fetch` against a public certificate chain (one test, when the CI has network, is not part of this plan), a load test of routes, time zones of cron (ruling 22), files (ruling 29).

## Self-review record

Checked on 2026-12-12:
- Spec 2.2 and 19: each item has a task or a ruling (plan 1, "Where each part of the spec is").
- The tasks that need 1c are 17, 18 and 19 (and 20 after them); no task from 11 to 16 names a type of 1c; the merge step before Task 17 has the three rulings of P5, P6 and P8.
- The names of "Names that the tasks share" match the signatures of the tasks; `RouteIdentity` has `user` and `scopes` before Task 17 and also `mark` after, and the merge step says how the test callers change.
- Each [Security] task names its mutation and its test (Tasks 7, 8, 12, 13, 14, 15, 17, 18).

Revised on 2026-12-12 after the pre-flight review (`.superpowers/sdd/2026-12-12-js-runtime-3b/preflight.md`): B1, B2, B3 (owner), S1 to S22 (S3 by the owner) and the notes are applied; each changed or new ruling of plan 1 says so in its text (rulings 2, 6, 8, 12, 13, 15, 17, 18, 20, 22, 25, 26, 28, and the new 34 to 37).
