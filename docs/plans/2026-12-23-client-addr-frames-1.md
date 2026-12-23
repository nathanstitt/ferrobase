# Client address and limit helper (TinyCld G19) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A route and an RPC function get `ctx.client` (`{ address, network } | null`, from the one rule of the server), packages get an atomic fixed-window counter `kv.limit` (also `ctx.limit`), and `@ferrobase/client/testing` can send requests "from" an address (`startServer({ trustProxy: true })`, `fetchFrom`).

**Architecture:** `RouteCaller` gets `client_address(peer, forwarded_for)`; `admit_request` computes the client ONE time and gives it back, so the class-R limit and `ctx.client` use the same value. The ferrobase crate turns the address into `ferrobase_js::ClientAddress { address, network: limit_key(address) }` and passes it through `RouteRequest`, `RpcRequest` and `RustCall` into the JS input; the sync hub gets the address from the upgrade (`upgrade_on(hub, client, request)`) and puts it on each `CallRequest`. The counter is a new `KvOp::Limit` applied by one upsert under the single writer on a new table `_kv_limits`.

**Tech Stack:** Rust (edition 2024, axum, rusqlite, QuickJS through rquickjs), JavaScript (the runtime files of `ferrobase-js`), TypeScript (`client/`, vitest, tsc).

**Spec:** `docs/plans/2026-12-23-client-addr-frames-design.md`, section "PR 1 — G19" (R1-R11) and "Security checklist". PR 2 (G11, G73) is not in this plan.

**Base:** branch `client-addr-frames` at dd38c3345 (origin/main after PR #124). Line numbers below are from that commit.

## Global Constraints

- TDD: each new behavior gets its test first, and the test is red **on an assertion** before the code that makes it green. When a test needs a new signature to compile, the step before it adds the signature with a placeholder body (named in the step), so the red is an assertion, not a compile error.
- Use the exact test names of this plan.
- No sleep and no time bound in a test, except `HANG_GUARD` as a failure path. Clocks are `TestClock`/held timers that the test moves. No fixed ports (`127.0.0.1:0`). No real network (only loopback).
- No `unwrap`, `expect` or `unreachable!` on production paths. No `unsafe`.
- SQL text is a constant; every value is bound.
- No new process-wide state (no `static` with interior mutability, no global map).
- Each task and thread starts through the `ferrobase_spawn` helpers (`ferrobase_log::spawn*`, `ferrobase_spawn::spawn_scoped`), never `tokio::spawn`/`std::thread::spawn` (`clippy.toml`).
- Implementers edit files with Edit/Write only. Stage named paths only (`git add <path>…`, never `-A` or `.`). Each commit compiles and its tests pass. Never `git stash`.
- A test that lists keys, tables or headers compares sets (or sorted lists), not raw order, unless the order is the behavior.
- Node: no bare `npx`. Run `source ~/.nvm/nvm.sh && nvm use 26 && <cmd>`; in `client/`, first `pnpm install --frozen-lockfile`, then `pnpm exec …` or `pnpm <script>`.
- Every cargo command carries this env in the same command line (written `<CARGO_ENV>` below; type it out in full each time):
  `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-client-addr-frames/target CARGO_BUILD_JOBS=6 FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1`
- Locally run only the task's own tests, `cargo fmt --all --check`, and `cargo clippy -p <changed crate> --all-targets -- -D warnings` for each changed crate. When a shared type changes (marked in the task), run `cargo clippy --workspace --all-targets -- -D warnings`. CI runs the full suite.
- Each task has a mutation step: break the new code as named, see the named test go red, restore, see it green.
- Test files: the integration binaries are `--test integration` in `ferrobase`, `ferrobase-js`, `ferrobase-data`, `ferrobase-sync`, `ferrobase-packages`; a test is `<file module>::<test name>`. Example: `<CARGO_ENV> cargo test -p ferrobase --test integration routes_auth::the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client -- --exact`. `cargo test` takes one name filter before `--`; two or more filters go after it (`… --test integration -- kv:: uninstall::`).
- Error text and docs follow the house style (ASD-STE100 Simplified Technical English).

## Rulings of this plan (where the design leaves a mechanic open, or the code needs a change)

1. **The hub gets the address from its caller.** `ferrobase-sync` cannot call `client_address`: `ferrobase-auth` depends on `ferrobase-sync` (`crates/ferrobase-auth/Cargo.toml:25`). So the ferrobase crate computes the address with `RouteCaller::client_address` (the same rule and the same trusted proxies as the routes) and calls `upgrade_on(hub, client: Option<IpAddr>, request)`. The hub stores no proxy list. `ferrobase_sync::server::router` (the crate's own endpoint, used by tests and `backend.rs` tests) passes `None`.
2. **`ClientAddress`** is a new public struct in `crates/ferrobase-js/src/route_call.rs`: `pub struct ClientAddress { pub address: IpAddr, pub network: ipnet::IpNet }` (`Debug, Clone, Copy, PartialEq, Eq`), re-exported from `ferrobase_js`. Only the ferrobase crate builds one, with `routes_http::client_of(ip: IpAddr) -> ClientAddress` (`address: ip.to_canonical(), network: limit_key(ip)`). The JS input is `"client": null` or `{"address": address.to_string(), "network": network.to_string()}`. JS freezes it: `ObjectFreeze({ __proto__: null, address, network })`.
3. **`admit_request` returns the client:** `pub(crate) fn admit_request(…, peer: IpAddr) -> Result<IpAddr, Box<Response>>` (a `Response` is large; `data_http` already boxes it). The helper `pub(crate) fn request_client(caller: &dyn RouteCaller, headers: &HeaderMap, peer: IpAddr) -> IpAddr` (= `caller.client_address(peer, forwarded_for(headers).as_deref())`) is the one place that reads the header; every other `admit` caller (`thumbs_http.rs:358`, `files_http.rs:317/384/504/758`, `help_values.rs:153`, `push_http.rs:98`) calls `caller.admit(request_client(caller, headers, peer))`.
4. **The refused hit needs one read.** An upsert whose `DO UPDATE … WHERE` is false returns no row, so a refused hit reads `window_end` with one `SELECT` in the same writer transaction. The write is still one statement under the single writer (R7 holds).
5. **`kv.limit` throws `TypeError` for a bad key too** (R9), unlike `kv.set` (`FerrobaseError('invalid_row')`, `server_module.js:966-971`). Rust checks again and refuses with `invalid_row`.
6. **`ctx.limit` is the same function object as `kv.limit`:** `packageContext` gets `kv: null`; `bind` sets `P.kv = kvOf(P)` and exports `kv: P.kv`; `runRoute` and `runRpc` set `limit: entry.P.kv.limit`.
7. **`_kv_limits` goes with the package.** A package uninstall deletes its counters (`BY_PACKAGE`, `crates/ferrobase-data/src/uninstall.rs:93-98`). A counter is not data for the seed snapshot (`seed_snapshot.rs:95` `DATA_TABLES` stays as it is): a database with only counters counts as empty.
8. **`app_router` takes `SyncSocket`:** `pub struct SyncSocket { pub hub: Arc<Hub>, pub caller: Arc<dyn RouteCaller> }` replaces its first parameter (it has 7; an 8th trips `too_many_arguments`). Callers: `instance.rs:498` (`AuthRouteCaller::of(&mail)`), the tests `http.rs:133` and `tls_service.rs:348` (`NoCallers`).
9. **R10 from JS** is proven twice: parallel calls on the pool (`crates/ferrobase-js/tests/kv.rs`) and parallel route requests through the real binary (client test, Task 6).
10. **R4 and the header-lines test.** `routes_http.rs:1261-1265` (`the_bearer_is_parsed_in_one_place`) pins the exact source lines that name `authorization`. Add the new filter as a separate `.filter(…)` line that does not name `authorization`, and do not change the line `if headers.contains_key(AUTHORIZATION) && !plain_http.allows(peer, tls, headers.contains_key(ORIGIN)) {` in `admit_request`.
11. **R4 covers every address header (controller, after the fact pass).** The JS route filters (`forwarded()` and the `route_holding` filter) drop `x-forwarded-for`, `forwarded`, `x-real-ip`, `true-client-ip` and `cf-connecting-ip`: each carries an address that an untrusted peer can write. `X-Forwarded-Host` and `X-Forwarded-Proto` stay (no address). Cost if wrong: a package that wanted one of them cannot read it. Tests of Task 2 check all five names.
12. **Rust package routes get the same address (controller).** Before `RustRoutes::answer` (and `TopLevel::serve`), the ferrobase crate inserts `ferrobase_js::ClientAddress` (from `client_of` of the value that `admit_request` returned) into the request extensions, so a Rust package reads the server's address and never computes its own. Rust packages are compiled-in code; their raw headers stay. Task 2 adds this, with one test that a Rust route reads the extension behind a trusted proxy.
13. **`kv.limit` in a transaction (controller).** No quota on `_kv_limits`: a row lives at most one window (≤ 30 days) and is trimmed with `_kv`; class R bounds hits per address. The docs say: for an abuse limit, call `kv.limit` outside `db.transaction`, because a rollback takes the hit back.

## Review Focus

1. An IPv4 address in IPv6 form (`::ffff:192.0.2.7`) as peer or in `X-Forwarded-For`: `ctx.client.address` is `192.0.2.7`, `network` `192.0.2.7/32` — Task 2 `ctx_client_behind_a_trusted_proxy_is_the_forwarded_client`.
2. A spoofed `X-Forwarded-For` from an untrusted peer on each path (route, socket upgrade, data API call): no effect — Tasks 1, 2, 5.
3. A limit key reused with another `max` (lowered): the stored count above the new max refuses at once and does not grow — Task 3 `a_lower_max_on_a_full_window_refuses_and_does_not_count`.
4. A counted hit inside a transaction that only did `kv.limit`: the transaction must commit it (else the hit is lost); a refused hit must not make a commit — Task 3 `a_limit_hit_in_a_transaction_counts_only_when_it_commits`.
5. A caller whose session ended calls `kv.limit` (a write): refused `session_ended`, no count — Task 4 `kv_limit_of_a_gone_caller_is_refused_and_does_not_count`.

## Security checklist (from the design; every brief carries it, every review checks it)

1. Trust: the client address comes only from `client_address` with the configured trusted proxies; an `X-Forwarded-For` from an untrusted peer has no effect (test with a spoofed header). One computation per request.
2. Scope and authority: `ctx.client` is read-only and frozen; `kv.limit` touches only the calling package's rows; the frame callback's `admin` is full authority but its only effect is one header of one page document. (The frame callback is PR 2.)
3. A frame callback cannot weaken another page: matching is per pattern, sub-paths do not match, exact files and assets never call it, other directives never change. (PR 2.)
4. Fail closed: every error path of the frame call gives `'none'` + DENY; an invalid origin gives `'none'`. (PR 2.)
5. Limits: key bytes, max, window, origin count and length, call time and place wait are bounded; the frame call counts in class R.
6. Races: the counter is one statement under the single writer; tested with parallel hits.
7. Durability: counters survive a restart (a table); ended windows are trimmed.
8. Header injection: an origin is checked by a strict parser before it enters a header value. (PR 2; in this PR `fetchFrom` accepts only an IP address.)
9. No new process-wide state; tasks start with ferrobase_spawn helpers; no unwrap/expect on production paths; SQL text is constant.

## Facts checked (2026-12-23, dd38c3345)

- `client_address`, `limit_key`, `is_trusted`: `crates/ferrobase-auth/src/http/address.rs:10,24,67`; `forwarded_for`: `guard.rs:193`.
- `RouteCaller` `routes_http.rs:97` (`admit` :104), `NoCallers` :124, `AuthRouteCaller` :134 (`trusted_proxies` :141, `admit` :214), `forwarded()` :812, `admit_request` :823 (returns `Option<Response>`), `handle` :856, `serve` :892, `RouteRequest` built :935. Implementors: `NoCallers`, `AuthRouteCaller`, `DevCallers` (`dev/session.rs:929`), `OneToken` (`data_http/mod.rs:588`), `Throttled` (`rust_runtime.rs:1782`), `TestCaller` (`tests/routes_http.rs:38`), `Throttled` (`tests/files_upload.rs:42`). Other `admit_request` callers: `rust_runtime.rs:411` (`TopLevel::refusal`), `data_http/mod.rs:347` (`checked`).
- `RouteRequest` `crates/ferrobase-js/src/route_call.rs:144`; `route_holding` :576 filters headers again :597 and builds the input :610. Other constructions: `crates/ferrobase-js/tests/{route_calls.rs:138, tokens.rs:173, capabilities.rs:172, convert.rs:178, package_config.rs:203, packages_primitives.rs:279}`.
- `route.js`: `callerContext` :79, `runRpc` :91, `runRoute` :113. `server_module.js`: `packageContext` :137, `MAX_KV_TTL` :869, `kvOf` :875, `kvRequest` :954, `kvKey` :966, `kvSet` :988, `inCallOnly` :1672, `runCall` :2036, `bind` :2118.
- RPC: `RpcRequest` `crates/ferrobase-js/src/rpc.rs:120`, `Pool::rpc` :227, input :240; constructions `calls_service.rs:210`, `crates/ferrobase-js/tests/channels.rs:671,779`, `tests/rpc.rs:141`. `call_rust` `calls_service.rs:148` (`RustCall::new` :164), `call_js` :200. `RustCall::new` `crates/ferrobase-packages/src/package_rpc.rs:240` (6 params); other callers `channel_service.rs:178`, `crates/ferrobase-packages/tests/rust_packages.rs:752`.
- `CallRequest` `crates/ferrobase-sync/src/calls.rs:27` (Debug :47); built `server.rs:3253` (`Connection::call`) and `crates/ferrobase/src/data_http/call.rs:59` (`request_of`, called `data_http/mod.rs:426`). `upgrade_on` `server.rs:1630` reads no peer; `serve` :5237; `Connection` :2300, built :5245. Callers of `upgrade_on`: `http.rs:111` (`sync_upgrade`, has `ConnectInfo` :99), `dev/session.rs:3484` (`sync_socket`, route :1962-1970 with no extractor; the dev router is served with connect info, :2119 and :2142), `test_support.rs:1712`. Exhaustive destructures that a new field breaks: `RouteRequest` at `crates/ferrobase-js/src/route_call.rs:577` (`route_holding`), `RpcRequest` at `crates/ferrobase-js/src/rpc.rs:237` (`Pool::rpc`); the `CallRequest` destructures of `calls_service.rs:155,207` end with `..`.
- kv core: `crates/ferrobase-data/src/kv.rs` (`KV_DDL` :29, `KvOp` :41, `writes` :86, `KvAnswer` :93, `check` :127, `apply_on` :176, set SQL :189, `trim_expired` :247); `database.rs` trim :3233, `kv_alone` :3679, `Database::kv` :6352 (routes by `op.writes()`); `tx.rs:258` counts only `Set(true)`/`Deleted(true)`. `KvAnswer` is matched exhaustively in `crates/ferrobase-js/src/primitives.rs:1720` (`kv_answer`). `primitives.rs`: parse :541, `fresh_caller` needs list :649-660, `kv_of` :782, guard refusal :1075, outside path :1501.
- Table lists that tests pin: `crates/ferrobase/tests/reserved_names.rs:65` (`NAMED_CORE_TABLES`), `crates/ferrobase/tests/serve.rs:180-200` (tables of a fresh database), `crates/ferrobase-data/tests/uninstall.rs:142,292,323-333` (fill, `owned_lists_each_object_and_count`, `uninstall_removes_only_the_core_rows_of_the_package`). A test that pins the keys of an RPC `ctx`: `crates/ferrobase-js/tests/rpc.rs:247` (`ctx_has_the_route_fields_and_the_call_id`, `["admin", "call", "db", "user"]`); no test pins the keys of a route `ctx`. The count helpers of the JS test servers name each table in a `match` (`crates/ferrobase-js/tests/rpc.rs:201` `table_count`, `route_calls.rs:187` `count`).
- `routes_http.rs:18-21`: the line `ALLOW, AUTHORIZATION, …, SET_COOKIE,` of the `use axum::http::header::{…}` import is pinned verbatim in `HEADER_LINES` (:1262). `http::header` has `FORWARDED` but no constant for `X-Forwarded-For` (`forwarded_for` reads it by the text `"x-forwarded-for"`, `guard.rs:194`). The files whose only use of `forwarded_for` is the `admit` call: `thumbs_http.rs:20`, `files_http.rs:26`, `help_values.rs:20`, `push_http.rs:23` (their imports become unused in Task 1); `routes_http.rs:28` keeps it (`request_client`).
- Test server: `main.rs:346` (`Command::TestServer`, no `--trusted-proxy`), `main.rs:2063`, `test_server.rs:81` (`TestServerArgs`), flags vec :134-137; `serve`'s flag `main.rs:186-189,1988`. Key `http.trustedProxy` repeats (`crates/ferrobase-auth/src/settings.rs:346`). Shard: peer `127.0.0.1:0`, trusted `127.0.0.1/32` (`shard/http.rs:42,45`).
- Client: `client/src/testing.ts` (`TestServer` :8, `SignedIn` :72, `signedIn` :218, called by `signIn` :281 and `signInAs` :284, `startServer` :250); `client/tests/testing.test.ts` (`start` :51); fixture `client/tests/fixtures/harness/packages/notes/server/index.ts`; types `client/src/server.d.ts` (`RouteContext` :348, `RpcContext` :383, `ListenerContext.peer` :481, `kv` :570).
- Rust test scenes: `crates/ferrobase/tests/routes_auth.rs` (`Scene::start` :59, `router_with` :100, `from_peer` :461, spoof test :595, `/headers` test :446); fixture `tests/fixtures/routes_auth/packages/demo/server/index.ts`; `crates/ferrobase/tests/rpc.rs` (`Scene` :46 uses `test_support` upgrade, binary helper `alice_on_binary` :362, `common::start_app_with` `common/mod.rs:320`, `token_for` :229); `ferrobase_sync::test_support::Client::connect_raw_with_headers` `test_support.rs:2079`; fixture `tests/fixtures/rpc/packages/notes/server/rpc.ts`.
- Docs: `README.md` "### Behind a reverse proxy" :166, "### The exports of `ferrobase:server`" :4864; `client/README.md` "### Routes" :208, "### KV and cron" :275, "### Tests" :336; `docs/specs/2026-12-06-js-runtime-3-design.md` ends with section 22 (:1364-1431); `docs/specs/2026-12-10-auth-1c-design.md` section 4 :58.

---

### Task 1: `RouteCaller::client_address` and `admit(client)`

**Files:**
- Modify: `crates/ferrobase/src/routes_http.rs` (trait :97-117, `AuthRouteCaller` impl :213, `admit_request` :823, `handle` :867, `serve` :896, tests module :1047)
- Modify: `crates/ferrobase/src/dev/session.rs:929-932`, `crates/ferrobase/src/rust_runtime.rs:393-412,1782-1785`, `crates/ferrobase/src/data_http/mod.rs:347`, `crates/ferrobase/src/thumbs_http.rs:358`, `crates/ferrobase/src/files_http.rs:317,384,504,758`, `crates/ferrobase/src/help_values.rs:153`, `crates/ferrobase/src/push_http.rs:98`
- Test: `crates/ferrobase/tests/routes_auth.rs`, `crates/ferrobase/tests/files_upload.rs:42-44` (signature only)

**Interfaces:**
- Produces: `RouteCaller::client_address(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr` (default: `peer.to_canonical()`, reads no header); `RouteCaller::admit(&self, client: IpAddr) -> Result<(), CallerRefusal>`; `routes_http::request_client(caller: &dyn RouteCaller, headers: &HeaderMap, peer: IpAddr) -> IpAddr`; `routes_http::admit_request(caller, plain_http, headers, extensions, peer: IpAddr) -> Result<IpAddr, Box<Response>>` (the `Ok` value is the client address).

- [ ] **Step 1: Add the signatures with placeholder bodies.** In the trait add `client_address` with the placeholder default body `peer` (no canonical form yet) and change `admit` to `admit(&self, _client: IpAddr)`. `AuthRouteCaller` does not override `client_address` yet; its `admit` uses `limit_key(client)`. Add `request_client`; change `admit_request` to compute `let client = request_client(caller, headers, peer)`, call `caller.admit(client)`, and return `Ok(client)` / `Err(Box::new(…))`. Update every caller and every implementor listed under Files (`DevCallers::client_address` delegates to `current()` and falls back to `peer.to_canonical()`; `DevCallers::admit(client)` delegates). In `thumbs_http.rs`, `files_http.rs`, `help_values.rs` and `push_http.rs` the call is `caller.admit(request_client(caller.as_ref(), headers, peer))`, and the import of `forwarded_for` there goes (it is unused after; clippy `-D warnings` refuses it). `rust_runtime.rs:410` `refusal` keeps its `Option<Response>` by `.err().map(|refusal| *refusal)`; `data_http/mod.rs:347` `checked` matches `Err(refusal) => return Err(refusal)` (Task 5 keeps the `Ok`). Note: with the placeholder, `AuthRouteCaller` counts the raw peer until Step 4 (no commit between). The workspace compiles.

- [ ] **Step 2: Write the failing tests.** In `routes_auth.rs` add `Scene::start_trusting(range: &str)` (as `start`, with `.set("http.trustedProxy", range)` on the `SettingsPatch`; `start` calls a shared builder), and add `RouteCaller` to the `use ferrobase::routes_http::{…}` line (the test calls the trait method `client_address`). Then:

```rust
/// R2: behind a trusted proxy the client is the right-most untrusted entry; an untrusted peer is itself, header or not.
#[tokio::test]
async fn the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    let caller = AuthRouteCaller::of(scene.auth.auth());
    let ip = |text: &str| text.parse::<IpAddr>().unwrap();
    assert_eq!(caller.client_address(ip("127.0.0.1"), Some("198.51.100.1, 203.0.113.9")), ip("203.0.113.9"));
    assert_eq!(caller.client_address(ip("127.0.0.1"), Some("::ffff:203.0.113.9")), ip("203.0.113.9"));
    assert_eq!(caller.client_address(ip("127.0.0.1"), None), ip("127.0.0.1"));
    assert_eq!(caller.client_address(ip("192.0.2.1"), Some("203.0.113.9")), ip("192.0.2.1"), "an untrusted peer");
}

/// R2: the class-R count of a request behind a trusted proxy is the count of the forwarded client.
#[tokio::test]
async fn a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client() {
    // Fill 2999 hits of 203.0.113.9 (as the spoof test at :595 does for loopback); then a request with
    // `x-forwarded-for: 203.0.113.9` is 404 and the next one is 429; a request with `x-forwarded-for: 203.0.113.10`
    // and one with no header (counted as 127.0.0.1) are still 404.
}
```

In the `routes_http.rs` tests module:

```rust
/// The default rule reads no header and gives the canonical peer.
#[test]
fn the_default_client_address_is_the_canonical_peer_and_reads_no_header() {
    let mapped: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
    assert_eq!(NoCallers.client_address(mapped, Some("203.0.113.9")), "192.0.2.1".parse::<IpAddr>().unwrap());
}
```

- [ ] **Step 3: Run them red.** `<CARGO_ENV> cargo test -p ferrobase --test integration routes_auth::the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client -- --exact` → FAIL on the first `assert_eq!` (left 127.0.0.1). `<CARGO_ENV> cargo test -p ferrobase --lib routes_http::tests::the_default_client_address_is_the_canonical_peer_and_reads_no_header` → FAIL (left `::ffff:192.0.2.1`). `<CARGO_ENV> cargo test -p ferrobase --test integration routes_auth::a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client -- --exact` → FAIL on the second forwarded request (404, not 429): the placeholder of Step 1 counts the raw peer 127.0.0.1, so the forwarded rule of `main` is gone until Step 4 (at `main` this test passes: it guards the old behavior through the refactor).

- [ ] **Step 4: Implement.** Default body `peer.to_canonical()`. `AuthRouteCaller::client_address` = `client_address(peer, forwarded_for, &self.trusted_proxies)`.

- [ ] **Step 5: Run green.** The three new tests, plus `routes_auth::a_forwarded_for_header_of_an_untrusted_peer_does_not_change_the_counted_address`, `routes_auth::the_throttle_answers_429_after_the_limit_of_class_r`, `routes_http::tests::the_bearer_is_parsed_in_one_place`, `files_upload` (`<CARGO_ENV> cargo test -p ferrobase --test integration files_upload::`), and `<CARGO_ENV> cargo test -p ferrobase --lib rust_runtime::`.

- [ ] **Step 6: Mutation check.** (a) Make `AuthRouteCaller::client_address` return `peer.to_canonical()` → `the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client` red. (b) In `admit_request` call `caller.admit(peer.to_canonical())` → `a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client` red. Restore both; green.

- [ ] **Step 7: fmt, clippy, commit.** `<CARGO_ENV> cargo fmt --all --check`; `<CARGO_ENV> cargo clippy -p ferrobase --all-targets -- -D warnings`.

```bash
git add crates/ferrobase/src/routes_http.rs crates/ferrobase/src/dev/session.rs crates/ferrobase/src/rust_runtime.rs crates/ferrobase/src/data_http/mod.rs crates/ferrobase/src/thumbs_http.rs crates/ferrobase/src/files_http.rs crates/ferrobase/src/help_values.rs crates/ferrobase/src/push_http.rs crates/ferrobase/tests/routes_auth.rs crates/ferrobase/tests/files_upload.rs
git commit -m "feat: compute the client address once per request (RouteCaller::client_address)"
```

### Task 2: `ctx.client` for routes, and no forwarded chain in a route

**Files:**
- Modify: `crates/ferrobase-js/src/route_call.rs` (`ClientAddress`, `RouteRequest.client`, the filter :597, the input :610), `crates/ferrobase-js/src/lib.rs` (re-export), `crates/ferrobase-js/src/web/route.js` (`runRoute`), `crates/ferrobase/src/routes_http.rs` (`client_of`, `forwarded()` :812, `serve` uses the `Ok` of `admit_request` for `RouteRequest.client`), `client/src/server.d.ts` (`ClientAddress`, `RouteContext.client`)
- Modify (field `client: None`): `crates/ferrobase-js/tests/{tokens.rs, capabilities.rs, convert.rs, package_config.rs, packages_primitives.rs}`
- Test: `crates/ferrobase-js/tests/route_calls.rs`, `crates/ferrobase/tests/routes_auth.rs`, fixture `crates/ferrobase/tests/fixtures/routes_auth/packages/demo/server/index.ts`, `routes_http.rs` tests module

**Interfaces:**
- Consumes: `admit_request(…) -> Result<IpAddr, Box<Response>>` (Task 1).
- Produces: `ferrobase_js::ClientAddress { pub address: IpAddr, pub network: ipnet::IpNet }`; `RouteRequest.client: Option<ClientAddress>`; `routes_http::client_of(ip: IpAddr) -> ClientAddress` (`pub(crate)`); JS input key `client`; TS `export interface ClientAddress { readonly address: string; readonly network: string }`.

- [ ] **Step 1: Add the type and the field.** `ClientAddress` (ruling 2), `RouteRequest.client` (doc: "the client address of the request (`client_address` with the trusted proxies); `None` for a call with no socket peer"), `client: None` at each construction site (also the helper `request` of `route_calls.rs:133`), the destructure of `route_holding` (`route_call.rs:577`) binds `client` (as `client: _` until Step 4), `client_of`, `serve` sets `client: Some(client_of(client))`. The JS input does not carry it yet. Compiles.

- [ ] **Step 2: Write the failing tests.** Fixture route: `routes.get('/client', async (_request, ctx) => Response.json({ client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client) }), { public: true })`. In `route_calls.rs`, a route `GET /client` with the same body, a route `GET /headers` that answers the sorted header names, and a helper that sets `client` / `headers` on `Server::request`'s value:
  - `ctx_client_is_null_for_a_request_with_no_client` → body `{"client": null, "frozen": true}`.
  - `ctx_client_has_the_address_and_the_network_and_is_frozen` → with `client: Some(ClientAddress { address: "2001:db8:1:2::5".parse(), network: "2001:db8:1:2::/64".parse() })`, body `{"client": {"address": "2001:db8:1:2::5", "network": "2001:db8:1:2::/64"}, "frozen": true}`.
  - `the_pool_drops_the_forwarded_chain_too` → headers `x-forwarded-for`, `forwarded`, `x-test` in the `RouteRequest`; the route sees the set `{"x-test"}`.
  In `routes_auth.rs`:
  - `ctx_client_of_a_route_is_the_peer_and_a_spoofed_header_has_no_effect` (`Scene::start`, `GET /client` with `x-forwarded-for: 203.0.113.9`) → `client == {"address": "127.0.0.1", "network": "127.0.0.1/32"}`.
  - `ctx_client_behind_a_trusted_proxy_is_the_forwarded_client` (`Scene::start_trusting("127.0.0.1/32")`): `x-forwarded-for: 2001:db8:1:2::5` → `{"address": "2001:db8:1:2::5", "network": "2001:db8:1:2::/64"}`; then `from_peer(&scene.router_with(PlainHttpPeers::loopback_only()), "[::ffff:192.0.2.7]:5000", "/client", None, false)` → `{"address": "192.0.2.7", "network": "192.0.2.7/32"}`.
  - `the_forwarded_headers_never_reach_a_route` (`/headers` with a member token, plus `x-forwarded-for`, `forwarded`, `x-test`) → the set of names has `x-test` and has neither `x-forwarded-for` nor `forwarded`.
  In the `routes_http.rs` tests module: `forwarded_drops_the_bearer_the_cookie_and_the_forwarded_chain` → `forwarded(&headers)` of a map with `authorization`, `cookie`, `x-forwarded-for`, `forwarded`, `x-test` gives the names `{"x-test"}`.

- [ ] **Step 3: Run red.** Each new test fails on its assertion (`client` absent from the JSON, or the forwarded headers present). Commands: `<CARGO_ENV> cargo test -p ferrobase-js --test integration route_calls::ctx_client`, `… route_calls::the_pool_drops_the_forwarded_chain_too`, `<CARGO_ENV> cargo test -p ferrobase --test integration routes_auth::ctx_client`, `… routes_auth::the_forwarded_headers_never_reach_a_route`, `<CARGO_ENV> cargo test -p ferrobase --lib routes_http::tests::forwarded_drops`.

- [ ] **Step 4: Implement.** Input `"client"` (ruling 2). `route.js` `runRoute`: `client: input.client === null ? null : ObjectFreeze({ __proto__: null, address: input.client.address, network: input.client.network })` in `ctx` (use the captured `ObjectFreeze`). `forwarded()`: a second `.filter(…)` line for `x-forwarded-for` and `FORWARDED` (ruling 10). Do not add a name to the `use axum::http::header::{…}` import at :18-21: rustfmt then rewrites its line 19, which `HEADER_LINES` pins verbatim. `http` has no constant for `X-Forwarded-For`: compare `name.as_str() != "x-forwarded-for"`, and write `FORWARDED` by path (`axum::http::header::FORWARDED`) or bring it in with a `use` line of its own; `route_holding` filter: drop the two names too (case-insensitive), and update its comment and the `RouteRequest.headers` doc. `server.d.ts`: `ClientAddress` and `readonly client: ClientAddress | null` on `RouteContext`, with a doc line (R1, R3, R4: "the server gives the client address by its rule; a route never sees `X-Forwarded-For` or `Forwarded`").

- [ ] **Step 5: Run green.** The tests of Step 3, plus `routes_http::tests::the_bearer_is_parsed_in_one_place`, `routes_auth::a_cookie_gives_no_caller_and_the_bearer_and_the_cookie_never_reach_the_route`, and the ferrobase-js tests that construct `RouteRequest` (`<CARGO_ENV> cargo test -p ferrobase-js --test integration -- tokens:: capabilities:: convert:: package_config:: packages_primitives::`). Client types: `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm install --frozen-lockfile && pnpm typecheck`.

- [ ] **Step 6: Mutation check.** (a) In `route.js` give `input.client` without `ObjectFreeze` → `ctx_client_has_the_address_and_the_network_and_is_frozen` red. (b) Remove the new filter line of `forwarded()` → `forwarded_drops_the_bearer_the_cookie_and_the_forwarded_chain` red. (c) Remove the two names from the `route_holding` filter → `the_pool_drops_the_forwarded_chain_too` red. (d) In `serve`, pass `client_of(parts peer)` in place of the `admit_request` value → `ctx_client_behind_a_trusted_proxy_is_the_forwarded_client` red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared type `RouteRequest` changed: workspace), commit.** `<CARGO_ENV> cargo clippy --workspace --all-targets -- -D warnings`.

```bash
git add crates/ferrobase-js/src/route_call.rs crates/ferrobase-js/src/lib.rs crates/ferrobase-js/src/web/route.js crates/ferrobase/src/routes_http.rs client/src/server.d.ts crates/ferrobase-js/tests/route_calls.rs crates/ferrobase-js/tests/tokens.rs crates/ferrobase-js/tests/capabilities.rs crates/ferrobase-js/tests/convert.rs crates/ferrobase-js/tests/package_config.rs crates/ferrobase-js/tests/packages_primitives.rs crates/ferrobase/tests/routes_auth.rs crates/ferrobase/tests/fixtures/routes_auth/packages/demo/server/index.ts
git commit -m "feat: ctx.client in a route; a route never sees the forwarded chain"
```

### Task 3: `KvOp::Limit` and the table `_kv_limits`

**Files:**
- Modify: `crates/ferrobase-data/src/kv.rs` (DDL, `KvOp`, `writes`, `KvAnswer`, `check`, `apply_on`, trim), `crates/ferrobase-data/src/database.rs:3233` (trim call), `crates/ferrobase-data/src/tx.rs:258-270` (count), `crates/ferrobase-data/src/uninstall.rs:93-98` (`BY_PACKAGE`), `crates/ferrobase-data/src/lib.rs` (export the new const), `crates/ferrobase-js/src/primitives.rs:1720` (`kv_answer` arm only)
- Test: `crates/ferrobase-data/tests/kv.rs`, `crates/ferrobase-data/tests/uninstall.rs:142,292`, `crates/ferrobase/tests/reserved_names.rs:65`, `crates/ferrobase/tests/serve.rs:180-200`

**Interfaces:**
- Produces: `KvOp::Limit { package: String, key: String, max: i64, window_ms: i64 }`; `KvAnswer::Limit { allowed: bool, remaining: i64, retry_after_ms: i64 }`; `pub const MAX_KV_LIMIT_MAX: i64 = 1_000_000;` (window bound is `MAX_KV_TTL_MS`); `KvOp::writes()` is true for `Limit`; the JS answer `{"limit": {"allowed", "remaining", "retryAfterMs"}}`.

- [ ] **Step 1: Add the variants with a placeholder.** The two variants, the const, `writes()` includes `Limit`, `check` arm (key 1-512 bytes; `max` in `1..=MAX_KV_LIMIT_MAX`, else `invalid_row` field `max`; `window_ms` in `1..=MAX_KV_TTL_MS`, else field `window`), an `apply_on` arm that returns the placeholder `Ok(KvAnswer::Limit { allowed: true, remaining: 0, retry_after_ms: 0 })`, the `kv_answer` arm in `primitives.rs`. Append to `KV_DDL`:

```sql
CREATE TABLE IF NOT EXISTS _kv_limits (
    package TEXT NOT NULL,
    key TEXT NOT NULL,
    count INTEGER NOT NULL,
    window_end INTEGER NOT NULL,
    PRIMARY KEY (package, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _kv_limits_end ON _kv_limits (window_end);
```

Add `"_kv_limits"` to `NAMED_CORE_TABLES` and to the table list of `serve.rs` (sorted, after `"_kv"`). Compiles.

- [ ] **Step 2: Write the failing tests** in `crates/ferrobase-data/tests/kv.rs` (helper `limit(package, key, max, window_ms) -> KvOp` and `Fx::count(package, key) -> Option<i64>` that reads `_kv_limits` on the writer). `allowed(r, t)` below means `KvAnswer::Limit { allowed: true, remaining: r, retry_after_ms: 0 }`; `refused(t)` means `{ allowed: false, remaining: 0, retry_after_ms: t }`.
  - `a_limit_allows_max_hits_in_a_window_and_refuses_the_next_without_counting_it`: max 3, window 1000 → `allowed(2)`, `allowed(1)`, `allowed(0)`, `refused(1000)`; advance 400 → `refused(600)`; advance 599 → `refused(1)`; `count == Some(3)`.
  - `a_limit_window_starts_again_at_its_end`: after the above at the window end (advance to +1000) → `allowed(2)`; `count == Some(1)`; next refusal after two more hits gives `refused(1000)`.
  - `a_lower_max_on_a_full_window_refuses_and_does_not_count`: 3 hits with max 3, then max 2 → `refused(…)`, `count == Some(3)`.
  - `limits_of_two_packages_and_two_keys_are_apart`: max 1 on (`a`,`k`), (`a`,`j`), (`b`,`k`) → each `allowed(0)`; a second hit on each → refused.
  - `a_limit_is_not_a_kv_row`: hits on key `k`; `kv` get `k` → `Value(None)`, list → empty page; `set("app","k","1")` → `Set(true)`; the next hit is still refused (the counter is untouched).
  - `a_limit_hit_in_a_transaction_counts_only_when_it_commits`: tx hit → rollback → `count == None`; tx hit → commit → `Committed(seq + 1)` and `count == Some(1)`; with max 1, a tx whose only request is a refused hit commits with `Committed(seq + 1)` again, that is, the number of the commit before (no new number), and `count == Some(1)` — the form of `a_transaction_that_only_sets_kv_commits`.
  - `the_trim_deletes_ended_windows_and_keeps_live_ones`: keys `short` (window 1000) and `long` (5000); advance 1000; `fx.db.trim_now()`; the set of keys in `_kv_limits` is `{"long"}`.
  - `limit_values_out_of_range_are_invalid_row_and_the_bounds_pass`: key `""` and 513 bytes (field `key`), max 0 and 1_000_001 (field `max`), window 0 and `MAX_KV_TTL_MS + 1` (field `window`) → `invalid_row`; key of 512 bytes, max 1_000_000, window `MAX_KV_TTL_MS` → `Limit`.
  - `parallel_hits_on_one_key_allow_exactly_max` (R10): 16 threads (`std::thread::scope` + `ferrobase_spawn::spawn_scoped`), a `std::sync::Barrier` so they start together, 8 hits each on one key with max 50 and window 60_000 → exactly 50 `allowed`, 78 refused, `count == Some(50)`, and the set of `remaining` values of the allowed hits is `{0..=49}`.
  - `a_limit_survives_a_reopen`: 2 hits (max 3), drop the database, open the same directory again (same `TestClock`) → `allowed(0)`, then refused.
  - `raw_sql_cannot_read_or_write_kv_limits`: as `raw_sql_cannot_read_or_write_kv` (:288), for `_kv_limits`.
  In `uninstall.rs`: add a `_kv_limits` row of each package to the fixture insert (:142, the loop over `extra`, `extras`, `demo`), `"_kv_limits"` to the loop at :292, `"SELECT count(*) FROM _kv_limits WHERE package = 'extra'"` to the list of `uninstall_removes_only_the_core_rows_of_the_package` (:323-333; else no test proves the delete of `BY_PACKAGE`), and next to its `_kv` twin (:337) `assert_eq!(count(conn, "SELECT count(*) FROM _kv_limits WHERE package = 'extras'"), 1)`.

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-data --test integration kv::` and `… uninstall::` → the limit tests fail on their answers (placeholder), the uninstall test has no `_kv_limits` count, the trim test keeps `short`.

- [ ] **Step 4: Implement.** `apply_on` `Limit` arm: one upsert, then the read for a refusal (ruling 4):

```sql
INSERT INTO _kv_limits (package, key, count, window_end) VALUES (?1, ?2, 1, ?3 + ?4)
ON CONFLICT (package, key) DO UPDATE SET
    count = CASE WHEN _kv_limits.window_end <= ?3 THEN 1 ELSE _kv_limits.count + 1 END,
    window_end = CASE WHEN _kv_limits.window_end <= ?3 THEN excluded.window_end ELSE _kv_limits.window_end END
WHERE _kv_limits.window_end <= ?3 OR _kv_limits.count < ?5
RETURNING count, window_end
```

(`?3` now, `?4` window, `?5` max.) A returned row → `allowed: true, remaining: max - count, retry_after_ms: 0`. No row → `SELECT window_end FROM _kv_limits WHERE package = ?1 AND key = ?2` → `allowed: false, remaining: 0, retry_after_ms: max(window_end - now, 1)`; a missing row there is `storage`. `pub(crate) fn trim_ended_limits(conn, now_ms) -> rusqlite::Result<usize>` (`DELETE FROM _kv_limits WHERE window_end <= ?1`), called in `database.rs` trim after `trim_expired`, with its own `tracing::debug!(ended_limits, …)`. `tx.rs`: also count `KvAnswer::Limit { allowed: true, .. }` in `kv_written` (update the comment). `BY_PACKAGE` gets `("_kv_limits", "SELECT count(*) FROM _kv_limits WHERE package = ?1", "DELETE FROM _kv_limits WHERE package = ?1")` (array length 5). Update the module doc of `kv.rs` (the second table, why it is apart: R8), the doc of `Database::kv` (`database.rs:6343`, "on `_kv` only" → `_kv` and `_kv_limits`), and the comment above the list in `serve.rs:177` (the open makes `_kv_limits` too).

- [ ] **Step 5: Run green.** `kv::`, `uninstall::` and `read_only::` of `ferrobase-data`; `<CARGO_ENV> cargo test -p ferrobase --test integration -- reserved_names:: serve::serve_names_the_package_and_file_of_a_migration_with_a_sql_error_and_applies_nothing` (the second one holds the table list at serve.rs:180); `<CARGO_ENV> cargo test -p ferrobase-js --test integration kv::`.

- [ ] **Step 6: Mutation check.** (a) Drop the `WHERE` of the upsert (a refused hit counts) → `a_limit_allows_max_hits_in_a_window_and_refuses_the_next_without_counting_it` red. (b) Treat "no RETURNING row" as allowed → same test red. (c) Remove the `Limit` count in `tx.rs` → `a_limit_hit_in_a_transaction_counts_only_when_it_commits` red. (e) Remove the `_kv_limits` entry of `BY_PACKAGE` → `uninstall::owned_lists_each_object_and_count` and `uninstall::uninstall_removes_only_the_core_rows_of_the_package` red. (d) Leave `Limit` out of `writes()` (it then runs on a reader connection) → `a_limit_allows_max_hits_in_a_window_and_refuses_the_next_without_counting_it` red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared types `KvOp`/`KvAnswer` changed: workspace), commit.**

```bash
git add crates/ferrobase-data/src/kv.rs crates/ferrobase-data/src/database.rs crates/ferrobase-data/src/tx.rs crates/ferrobase-data/src/uninstall.rs crates/ferrobase-data/src/lib.rs crates/ferrobase-js/src/primitives.rs crates/ferrobase-data/tests/kv.rs crates/ferrobase-data/tests/uninstall.rs crates/ferrobase/tests/reserved_names.rs crates/ferrobase/tests/serve.rs
git commit -m "feat: an atomic fixed-window counter of a package (KvOp::Limit, _kv_limits)"
```

### Task 4: `kv.limit` and `ctx.limit` in server code

**Files:**
- Modify: `crates/ferrobase-js/src/primitives.rs` (`kv_of` :782 kind `limit`; `fresh_caller` needs list :658), `crates/ferrobase-js/src/server_module.js` (`packageContext`, `MAX_KV_LIMIT`, `kvLimit`, `kvOf`, `bind`), `crates/ferrobase-js/src/web/route.js` (`runRoute`, `runRpc`), `client/src/server.d.ts` (`kv.limit`, `RouteContext.limit`, `RpcContext.limit`, `LimitAnswer`)
- Test: `crates/ferrobase-js/tests/kv.rs`, `crates/ferrobase-js/tests/route_calls.rs`, `crates/ferrobase-js/tests/rpc.rs`

**Interfaces:**
- Consumes: `KvOp::Limit`, `KvAnswer::Limit`, answer JSON `{"limit": {…}}` (Task 3).
- Produces: JS `kv.limit({ key, max, windowMs }) -> Promise<{ allowed: boolean, remaining: number, retryAfterMs: number }>`; request `{ op: 'kv', name: 'kv.limit', kind: 'limit', key, max, windowMs }`; `ctx.limit === kv.limit`; TS `export interface LimitAnswer { readonly allowed: boolean; readonly remaining: number; readonly retryAfterMs: number }`.

- [ ] **Step 1: Write the failing tests.** In `crates/ferrobase-js/tests/kv.rs` (the `TestClock` moves windows):
  - `kv_limit_counts_in_a_job_and_refuses_after_max`: job hits `{ key: 'f:1', max: 2, windowMs: 60000 }` three times → `[{allowed:true,remaining:1,retryAfterMs:0},{allowed:true,remaining:0,retryAfterMs:0},{allowed:false,remaining:0,retryAfterMs:60000}]`; `server.clock.advance(60s)`; the job again → first answer allowed, `remaining: 1`. The `_kv_limits` row has package `notes`; the `_kv` table has no row.
  - `kv_limit_input_out_of_range_is_a_type_error_before_any_request`: each of `undefined`, `null`, `{max:1,windowMs:1}`, key `''`, a 513-byte key, a lone surrogate key, max `0`, `1.5`, `1_000_001`, `'5'`, windowMs `0`, `2.5`, `NaN`, `30*86400000+1` → `e instanceof TypeError && /kv\.limit/.test(e.message)`; then `_kv_limits` has no row; the bounds (512-byte key, max 1_000_000, windowMs 30 days) each give `allowed: true`.
  - `kv_limit_in_a_guard_is_unavailable_here` and `kv_limit_at_load_is_unavailable_here` (as :192, :226).
  - `kv_limit_in_db_transaction_rolls_back_with_it`: `db.transaction(async () => { await kv.limit(…); throw … })` → no `_kv_limits` row; the twin without the throw → one row with count 1.
  - `parallel_kv_limit_calls_allow_exactly_max` (R10): a pool with 4 shared threads (a `settings_with_threads(4)` variant of `settings()`), 24 `run_for_tests("hit", "{}")` futures run together with `futures_util::future::join_all` (each job does one `kv.limit({ key: 'p', max: 10, windowMs: 60000 })` and returns `allowed`) → exactly 10 `true`.
  In `route_calls.rs`: `ctx_limit_is_kv_limit_in_a_route` → a route answers `typeof kv.limit === 'function' && ctx.limit === kv.limit` → `true` (the `typeof` part is needed: before the change both are `undefined`, and `undefined === undefined` is `true`). In `crates/ferrobase-js/tests/rpc.rs`: `ctx_limit_is_kv_limit_in_an_rpc_function` → the same expression, `true`; `kv_limit_of_a_gone_caller_is_refused_and_does_not_count` (as the gone-caller KV test at :703: the twin with a live caller counts one hit; with the session ended the call fails `session_ended` and `_kv_limits` has no row; add a `"_kv_limits"` arm to `table_count` at :201). Change the expected keys of `rpc::ctx_has_the_route_fields_and_the_call_id` (:254) to `["admin", "call", "db", "limit", "user"]` (it is red now on that assertion: `limit` is absent).

- [ ] **Step 2: Run red.** `<CARGO_ENV> cargo test -p ferrobase-js --test integration kv::kv_limit` and `kv::parallel_kv_limit_calls_allow_exactly_max`, `route_calls::ctx_limit_is_kv_limit_in_a_route`, `rpc::ctx_limit_is_kv_limit_in_an_rpc_function`, `rpc::kv_limit_of_a_gone_caller_is_refused_and_does_not_count`, `rpc::ctx_has_the_route_fields_and_the_call_id` → each fails on its assertion (`kv.limit` is `undefined`: the job result is a `TypeError` that is not the expected one or the bounds do not give `allowed: true`, the `typeof` check is `false`, or the keys have no `limit`).

- [ ] **Step 3: Implement.** Rust: `kv_of` kind `"limit"` → `KvOp::Limit { key, max: as_i64 of "max", window_ms: as_i64 of "windowMs" }` (a missing or non-integer value is `invalid_request` via `invalid(name, …)`); add `KvOp::Limit { .. }` to the `fresh_caller` needs list. JS: `const MAX_KV_LIMIT = 1_000_000`; `async function kvLimit(P, options)` checks (ruling 5, R9: options an object; key `kvTextOk` and not empty; `max` and `windowMs` with `NumberIsInteger` and in range) with `typeError('kv.limit', …)` messages that name the bound, then `askIn(P, kvRequest('kv.limit', 'limit', { key, max, windowMs }))` and returns `{ allowed, remaining, retryAfterMs }` of `answer.limit` as a new plain object. `kvOf` adds `limit: inCallOnly('kv.limit', (options) => kvLimit(P, options))`; ruling 6 for `P.kv`, `runRoute` and `runRpc`. Update the comment block at `server_module.js:860`. TS: `kv.limit(options: { readonly key: string; readonly max: number; readonly windowMs: number }): Promise<LimitAnswer>` with the doc of R6/R7/R9 (fixed window; a refused hit does not count; in a transaction a hit is part of it and a rollback takes it back), `readonly limit: typeof kv.limit` on `RouteContext` and `RpcContext`.

- [ ] **Step 4: Run green.** The tests of Step 2, all of `kv::` and `rpc::` in `ferrobase-js`, `load::the_module_exports_exactly_the_names_that_the_declarations_give`, and `pnpm typecheck` in `client/`.

- [ ] **Step 5: Mutation check.** (a) Drop the `max` range check in `kvLimit` → `kv_limit_input_out_of_range_is_a_type_error_before_any_request` red (Rust gives `invalid_row`, not `TypeError`). (b) Remove `KvOp::Limit` from the `fresh_caller` needs list → `kv_limit_of_a_gone_caller_is_refused_and_does_not_count` red. (c) Set `ctx.limit` to a new wrapper function → `ctx_limit_is_kv_limit_in_a_route` red. Restore; green.

- [ ] **Step 6: fmt, clippy `ferrobase-js`, commit.**

```bash
git add crates/ferrobase-js/src/primitives.rs crates/ferrobase-js/src/server_module.js crates/ferrobase-js/src/web/route.js client/src/server.d.ts crates/ferrobase-js/tests/kv.rs crates/ferrobase-js/tests/route_calls.rs crates/ferrobase-js/tests/rpc.rs
git commit -m "feat: kv.limit and ctx.limit in server code"
```

### Task 5: `ctx.client` for RPC (socket, data API, Rust functions)

**Files:**
- Modify: `crates/ferrobase-sync/src/calls.rs` (`CallRequest.client`), `crates/ferrobase-sync/src/server.rs` (`upgrade_on` :1630, `upgrade` :1624, `serve` :5237, `Connection` :2300/:5245, `call` :3253), `crates/ferrobase-sync/src/test_support.rs:1712` (`None`), `crates/ferrobase/src/http.rs` (`SyncSocket`, `app_router`, `sync_router`, `sync_upgrade`, tests :133), `crates/ferrobase/src/instance.rs:498`, `crates/ferrobase/src/tls_service.rs:348`, `crates/ferrobase/src/dev/session.rs` (`/ws` route :1962-1970 and `sync_socket` :3482), `crates/ferrobase/src/data_http/call.rs` (`request_of`), `crates/ferrobase/src/data_http/mod.rs` (`checked` keeps the `admit_request` value and passes it to `called`), `crates/ferrobase/src/calls_service.rs` (`call_js`, `call_rust`), `crates/ferrobase/src/channel_service.rs:178` (`None`), `crates/ferrobase-js/src/rpc.rs` (`RpcRequest.client`, input), `crates/ferrobase-js/src/web/route.js` (`runRpc`), `crates/ferrobase-packages/src/package_rpc.rs` (`RustCall::new`, `CallInner`, `client()`), `client/src/server.d.ts` (`RpcContext.client`)
- Modify (field/arg only): `crates/ferrobase-js/tests/channels.rs:671,779`, `crates/ferrobase-js/tests/rpc.rs:141`
- Test: `crates/ferrobase-js/tests/rpc.rs`, `crates/ferrobase/tests/rpc.rs`, fixture `crates/ferrobase/tests/fixtures/rpc/packages/notes/server/rpc.ts`, `crates/ferrobase-packages/tests/rust_packages.rs:752`

**Interfaces:**
- Consumes: `ClientAddress`, `client_of`, `request_client` (Tasks 1-2); `ctx.limit` in `runRpc` (Task 4).
- Produces: `CallRequest.client: Option<IpAddr>` (not in its `Debug`); `pub async fn upgrade_on(hub: Arc<Hub>, client: Option<IpAddr>, request: Request) -> Response`; `http::SyncSocket { pub hub: Arc<Hub>, pub caller: Arc<dyn RouteCaller> }`; `data_http::call::request_of(name, args, request_id, identity, client: IpAddr)`; `RpcRequest.client: Option<ClientAddress>`; `RustCall::new(identity, client: Option<ClientAddress>, call_id, request_id, args, cx, (record, code))` and `RustCall::client(&self) -> Option<&ClientAddress>`.

- [ ] **Step 1: Thread the value with placeholders.** All the fields and parameters above, filled with the real value everywhere except the JS input of `Pool::rpc` (not added yet). `sync_upgrade` computes `request_client(caller, request.headers(), peer.ip())` and passes `Some(it)`; dev `/ws` reads `ConnectInfo<SocketAddr>` from `request.extensions()` and computes with `shared.callers` (no `ConnectInfo` → `None`); `calls_service` maps `client.map(client_of)`. The destructure of `Pool::rpc` (`rpc.rs:237`) binds `client` (as `client: _` until Step 4). `data_http::checked` keeps the `Ok` of `admit_request` and gives it to `called` (7 parameters then). `ferrobase_sync::server::serve` and `Connection` get the field; `Connection::call` copies it into each `CallRequest`. `RustCall` stores it; `client()` placeholder returns `None`. Compiles.

- [ ] **Step 2: Write the failing tests.** Fixture `rpc.ts`: `rpc.define('notes.client', async (_args: unknown, ctx) => ({ client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client) }), { scope: 'read' })`.
  - `crates/ferrobase-js/tests/rpc.rs` `an_rpc_call_gives_ctx_client_or_null`: `client: Some(ClientAddress { 203.0.113.9, 203.0.113.9/32 })` → value `{"client": {"address": "203.0.113.9", "network": "203.0.113.9/32"}, "frozen": true}`; `client: None` → `{"client": null, "frozen": true}`.
  - `crates/ferrobase/tests/rpc.rs` `a_socket_call_with_no_peer_gives_ctx_client_null` (the `test_support` scene: its upgrade has no peer) → the value equals `{"client": null, "frozen": true}` (compare the whole value: `value["client"]` of serde_json is `Null` also when the key is absent, so it cannot be red before Step 4).
  - `crates/ferrobase-js/tests/rpc.rs` `ctx_has_the_route_fields_and_the_call_id` (:254): the expected keys become `["admin", "call", "client", "db", "limit", "user"]`.
  - `crates/ferrobase/tests/rpc.rs` `the_client_of_a_call_is_the_peer_unless_a_trusted_proxy_forwards_it` (binary): server A `common::start_app_with(app, data, &[])`; socket from `Client::connect_raw_with_headers(port, &[("x-forwarded-for", "203.0.113.9")])`, `hello` with `common::token_for(data, "alice")`, call `notes.client` → `address == "127.0.0.1"`; `POST /api/ferrobase/v1/call/notes.client` (reqwest, `Authorization: Bearer <token>`, `Content-Type: application/json`, body `null`, header `x-forwarded-for: 203.0.113.9`) → `value.client.address == "127.0.0.1"`. Server B with `&["--trusted-proxy", "127.0.0.1/32"]` (new data dir) → both give `{"address": "203.0.113.9", "network": "203.0.113.9/32"}`.
  - `crates/ferrobase-packages/tests/rust_packages.rs` `a_rust_call_gives_the_client_it_was_given`: `RustCall::new(…, Some(client), …).client() == Some(&client)`; with `None` → `None`.

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-js --test integration rpc::an_rpc_call_gives_ctx_client_or_null`, `<CARGO_ENV> cargo test -p ferrobase --test integration -- rpc::a_socket_call_with_no_peer_gives_ctx_client_null rpc::the_client_of_a_call_is_the_peer_unless_a_trusted_proxy_forwards_it`, `<CARGO_ENV> cargo test -p ferrobase-packages --test integration rust_packages::a_rust_call_gives_the_client_it_was_given`, `<CARGO_ENV> cargo test -p ferrobase-js --test integration rpc::ctx_has_the_route_fields_and_the_call_id` → each fails on its assertion (`client` absent, or `None`).

- [ ] **Step 4: Implement.** `Pool::rpc` input `"client"` (as ruling 2); `runRpc` `ctx.client` frozen as in `runRoute` (one helper `clientOf(input)` in `route.js` used by both); `RustCall::client` returns the stored value. `server.d.ts`: `readonly client: ClientAddress | null` on `RpcContext` (doc: `null` for a call with no socket peer, R3).

- [ ] **Step 5: Run green.** The tests of Step 3, `rpc::` of `ferrobase` and of `ferrobase-js`, `channels::` of `ferrobase-js`, `<CARGO_ENV> cargo test -p ferrobase --lib -- http::tests tls_service::`, `<CARGO_ENV> cargo test -p ferrobase-sync --test integration calls::`, `remote_call::` of `ferrobase`, `pnpm typecheck` in `client/`.

- [ ] **Step 6: Mutation check.** (a) `sync_upgrade` passes `None` → the socket half of `the_client_of_a_call_is_the_peer_unless_a_trusted_proxy_forwards_it` red. (b) `sync_upgrade` passes `Some(peer.ip())` in place of `request_client(…)` → the trusted half red. (c) `checked` passes `peer.ip()` to `called` → the data API trusted half red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared types `CallRequest`, `RpcRequest`, `RustCall`, `upgrade_on` changed: workspace), commit.**

```bash
git add crates/ferrobase-sync/src/calls.rs crates/ferrobase-sync/src/server.rs crates/ferrobase-sync/src/test_support.rs crates/ferrobase/src/http.rs crates/ferrobase/src/instance.rs crates/ferrobase/src/tls_service.rs crates/ferrobase/src/dev/session.rs crates/ferrobase/src/data_http/call.rs crates/ferrobase/src/data_http/mod.rs crates/ferrobase/src/calls_service.rs crates/ferrobase/src/channel_service.rs crates/ferrobase-js/src/rpc.rs crates/ferrobase-js/src/web/route.js crates/ferrobase-packages/src/package_rpc.rs client/src/server.d.ts crates/ferrobase-js/tests/channels.rs crates/ferrobase-js/tests/rpc.rs crates/ferrobase/tests/rpc.rs crates/ferrobase/tests/fixtures/rpc/packages/notes/server/rpc.ts crates/ferrobase-packages/tests/rust_packages.rs
git commit -m "feat: ctx.client in an RPC function (socket, data API, Rust functions)"
```

### Task 6: `test-server --trusted-proxy` and `fetchFrom`

**Files:**
- Modify: `crates/ferrobase/src/main.rs` (`Command::TestServer` :346, dispatch :2063), `crates/ferrobase/src/test_server.rs` (`TestServerArgs`, flags :134-137, doc :98), `client/src/testing.ts` (`startServer` options, `TestServer.fetchFrom`, `SignedIn.fetchFrom`, `signedIn`)
- Test: `crates/ferrobase/tests/test_server.rs`, `client/tests/testing.test.ts`, fixture `client/tests/fixtures/harness/packages/notes/server/index.ts`

**Interfaces:**
- Consumes: `ctx.client`, `ctx.limit` (Tasks 2, 4).
- Produces: `ferrobase test-server --trusted-proxy <CIDR>` (repeated; each value is a flag of `http.trustedProxy`); `TestServerArgs.trusted_proxy: Vec<String>`; `startServer({ …, trustProxy?: boolean })` (passes `--trusted-proxy 127.0.0.1/32`); `TestServer.fetchFrom(address: string, path: string, init?: RequestInit): Promise<Response>`; `SignedIn.fetchFrom(address, path, init?)`.

- [ ] **Step 1: Write the failing tests.** Fixture routes: `GET /client` (public) → `Response.json(ctx.client)`; `GET /client-me` (private) → `Response.json({ id: ctx.user.id, client: ctx.client })`; `POST /submit` (public): `const hit = await ctx.limit({ key: \`forms:${ctx.client.network}\`, max: 5, windowMs: 60_000 })`; refused → `Response.json(hit, { status: 429 })`; else `Response.json(hit)`.
  In `client/tests/testing.test.ts` (a `startTrusting()` helper beside `start()`, with `trustProxy: true`):
  - `fetchFrom without trustProxy throws and sends nothing`: a `readyStub` server (its url is port 1: a request that went out would fail with a connection error, not this message) → `server.fetchFrom('203.0.113.1', '/x')` rejects with `/trustProxy/`; with `start()` and `signIn()`, `user.fetchFrom('203.0.113.1', '/api/notes/client-me')` rejects with `/trustProxy/` too.
  - `fetchFrom rejects a text that is no IP address`: `startTrusting()` → `fetchFrom('203.0.113.1\r\nx: y', '/api/notes/client')` and `fetchFrom('example.com', …)` reject with `/address/`.
  - `a limited route gives 200 five times then 429, and another address still passes` (TinyCld `submitsFrom('203.0.113.1', 6)`): statuses of 6 sequential `POST /api/notes/submit` from `203.0.113.1` → `[200,200,200,200,200,429]`; the 429 body has `retryAfterMs` ≥ 1; from `203.0.113.2` → 200.
  - `parallel requests from one address pass exactly max`: 12 parallel posts from `198.51.100.4` → five 200 and seven 429 (count them; order does not matter).
  - `ctx.client is the forwarded address only with trustProxy`: `start()` and `server.fetch('/api/notes/client', { headers: { 'X-Forwarded-For': '203.0.113.1' } })` → `{ address: '127.0.0.1', network: '127.0.0.1/32' }`; `startTrusting()` and `fetchFrom('2001:db8::7', '/api/notes/client')` → `{ address: '2001:db8::7', network: '2001:db8::/64' }`.
  - `SignedIn.fetchFrom sends the bearer and the address`: `startTrusting()`, `signIn()`, `fetchFrom('203.0.113.5', '/api/notes/client-me')` → `{ id: user.id, client: { address: '203.0.113.5', network: '203.0.113.5/32' } }`.
  In `crates/ferrobase/tests/test_server.rs`: `test_server_takes_the_trusted_proxy_flag_as_the_key`: `ferrobase test-server --app <fixture> --trusted-proxy not-a-range` exits non-zero (`common::exit_output`) with stderr naming `http.trustedProxy`; the twin `--trusted-proxy 127.0.0.1/32` prints a ready line.

- [ ] **Step 2: Run red.** Build first: `<CARGO_ENV> cargo build --release -p ferrobase --bins`. Then `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm install --frozen-lockfile && CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-client-addr-frames/target pnpm exec vitest run tests/testing.test.ts` (the test finds the binary at `$CARGO_TARGET_DIR/release/ferrobase`, `testing.test.ts:11`; without the variable it runs an old `target/release/ferrobase`) → the new tests fail on their assertions (each call is written `expect(Promise.resolve().then(() => server.fetchFrom(…))).rejects…`, so a missing `fetchFrom` is a rejected `TypeError` that `rejects.toThrow(/trustProxy/)` does not match, not a throw before `expect`; statuses differ). `<CARGO_ENV> cargo test -p ferrobase --test integration test_server::test_server_takes_the_trusted_proxy_flag_as_the_key` → FAIL (clap refuses the unknown flag: its stderr does not name `http.trustedProxy`).

- [ ] **Step 3: Implement.** `main.rs`: `#[arg(long = "trusted-proxy", value_name = "CIDR")] trusted_proxy: Vec<String>` with the doc of `serve`'s flag plus "`@ferrobase/client/testing` passes `127.0.0.1/32` for `startServer({ trustProxy: true })`". `test_server.rs`: `flags.extend(args.trusted_proxy.into_iter().map(|range| ("http.trustedProxy".to_string(), range)))`. `testing.ts`: `fetchFrom` is an `async` function (each refusal is a rejected promise, as the tests expect); it checks `trustProxy` first (else `throw new Error('fetchFrom needs startServer({ trustProxy: true }): without a trusted proxy the server ignores X-Forwarded-For')`), then `isIP(address) !== 0` from `node:net` (else `TypeError` naming the address rule), then sends `X-Forwarded-For: <address>` (with the bearer for `SignedIn`). `signedIn(url, path, answer, trustProxy)`. Doc comments say that the server then reads `X-Forwarded-For` from the test's own requests (loopback is the trusted proxy).

- [ ] **Step 4: Run green.** Rebuild the release binary; the vitest file; the Rust test; `pnpm typecheck`.

- [ ] **Step 5: Mutation check.** (a) In `test_server.rs` drop the `extend` line → `a limited route gives 200 five times…` red (every request counts as 127.0.0.1, so the second address gets 429). (b) In `testing.ts` drop the `trustProxy` check → `fetchFrom without trustProxy throws and sends nothing` red. Restore; green.

- [ ] **Step 6: fmt, clippy `ferrobase`, commit.**

```bash
git add crates/ferrobase/src/main.rs crates/ferrobase/src/test_server.rs client/src/testing.ts crates/ferrobase/tests/test_server.rs client/tests/testing.test.ts client/tests/fixtures/harness/packages/notes/server/index.ts
git commit -m "feat: test-server --trusted-proxy and fetchFrom of the testing harness"
```

### Task 7: Docs and spec

**Files:**
- Modify: `README.md` ("### Behind a reverse proxy" :166; "### The exports of `ferrobase:server`" :4864; the README has no list of the `test-server` flags: put the `test-server --trusted-proxy` sentence in "### Behind a reverse proxy" next to the `--trusted-proxy` bullet :173, and one clause in the `startServer({ app, env })` paragraph :1950), `client/README.md` ("### Routes" :208, "### KV and cron" :275, "### Tests" :336), `docs/specs/2026-12-06-js-runtime-3-design.md` (new section 23 at the end, after :1431), `docs/specs/2026-12-10-auth-1c-design.md` (section 4, the `--trusted-proxy` bullet :61)

- [ ] **Step 1: README.** Reverse proxy: the client address of a route and an RPC function (`ctx.client`) uses the same rule as the auth limits; without `--trusted-proxy` a server behind a proxy sees the proxy's address; a package never sees `X-Forwarded-For` or `Forwarded`; in a shard the client is the real client. Exports: `ctx.client` (shape, `null` with no socket peer, frozen), `kv.limit` / `ctx.limit` (signature, fixed window, a refused hit does not count, the answer, the limits of R9 and the `TypeError`, a hit in a transaction is part of it, counters are not KV rows and go with an uninstall, ended windows are trimmed), one example: `` const hit = await ctx.limit({ key: `forms:${ctx.client.network}`, max: 5, windowMs: 60_000 }) ``. `test-server --trusted-proxy`.
- [ ] **Step 2: client/README.** Routes: `ctx.client`, `ctx.limit`. KV and cron: `kv.limit`. Tests: `startServer({ trustProxy: true })`, `fetchFrom`, the 6-request example of Task 6.
- [ ] **Step 3: Spec.** `docs/specs/2026-12-06-js-runtime-3-design.md` new `## 23. The client address and the limit helper (TinyCld G19, 2026-12-23)`: the rulings R1-R11 as built, and rulings 1-10 of this plan (what — why — cost if wrong), and what the tests prove. `docs/specs/2026-12-10-auth-1c-design.md` section 4: one sentence that the routes, RPC calls (socket upgrade and data API) and `ctx.client` use the same client address, computed one time per request.
- [ ] **Step 4: Check.** `<CARGO_ENV> cargo test -p ferrobase --test integration readme::` (the README scans) passes.
- [ ] **Step 5: Commit.**

```bash
git add README.md client/README.md docs/specs/2026-12-06-js-runtime-3-design.md docs/specs/2026-12-10-auth-1c-design.md
git commit -m "docs: ctx.client, kv.limit and fetchFrom"
```

## SDD ledger

| Item | State | Commits | Notes |
|---|---|---|---|
| Plan | done | | fact pass 2026-12-23 against dd38c3345 |
| Task 1 | | | |
| Task 2 | | | |
| Task 3 | | | |
| Task 4 | | | |
| Task 5 | | | |
| Task 6 | | | |
| Task 7 | | | |
| Final review | | | |
| PR | | | |
