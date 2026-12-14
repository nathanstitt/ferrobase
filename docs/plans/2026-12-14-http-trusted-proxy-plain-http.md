# The Plain HTTP Rule of `serve` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** In `ferrobase serve`, a session (a bearer, a sign-in, a sync socket) over plain HTTP is accepted only from a loopback peer or from a peer in the trusted proxy ranges (`http.trustedProxy`); each other peer gets 403 `insecure_transport`. A request that came in over TLS is not limited.

**Architecture:** `ferrobase_auth::http::PlainHttpPeers` loses its variant `Any` and gets the variant `LoopbackAndProxies(Vec<IpNet>)`, which reads the socket peer and the `TlsTransport` marker. `serve` builds this rule one time from `http.trustedProxy` and gives the same value to the four surfaces that take a session: `/api/auth` (each request), the app routes and the files routes (each request with an `Authorization` header), and `/ws` (each upgrade, through a new handler in `crates/ferrobase/src/http.rs`). `dev` keeps its rule (`LoopbackAnd` with the `--lan` devices) and does not change.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `axum` 0.8, `ipnet` 2.12, `tower` 0.5 (`ServiceExt::oneshot` in tests).

**Spec:** The owner-approved fix (the brief of this plan): "a bearer over plain HTTP is accepted only from a loopback peer or a peer inside the trusted proxy ranges; any other peer gets 403 `insecure_transport`", with the controller ruling "reuse `http.trustedProxy`; do NOT add a new `http.trustedProxies` key". The rule of 1c that it changes: `docs/specs/2026-12-10-auth-1c-design.md`, section 4 (deployment inputs) and section 11 (the guard). The TLS part that it must compose with: `docs/specs/2026-12-12-services-1e-design.md`, section 11.2. Facts: `docs/plans/2026-12-14-http-trusted-proxy-plain-http-facts.md` (cited as "fact F<n>").

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: on `/api/auth` the rule covers EACH request, with a bearer or with none: sign-in, OTP, the OAuth callback, refresh, setup, invites, and the public `GET` routes. The guard already runs the rule first on each request (fact F4); only the value of the rule changes — an answer that gives a token over plain HTTP to an untrusted peer leaks the same secret as a bearer that the peer sends — an untrusted peer cannot read the provider list over plain HTTP (it can over TLS).
2. Ruling: on `/api/app/*` and `/api/files/*` the rule covers each request that has an `Authorization` header (any scheme, also a header that is not a valid bearer), before the token is read, as today (facts F5, F6). A request with no `Authorization` header passes from each peer: a public route, a signed URL alone, a public file — no credential crosses the link — none.
3. Ruling: the files check reads the header, not the branch: `access_of` runs the rule before the signature branch, so a signed URL with a bearer from a refused peer is refused (today it passes, fact F6). The download and the thumbnail route share `access_of` — a bearer that crossed the link is refused on each path — a client that sends its bearer with a signed URL over plain HTTP from an untrusted peer gets 403 where it got 200.
4. Ruling: `/ws` refuses each upgrade over plain HTTP from a refused peer with 403 `insecure_transport` (the JSON body of `routes_http::refuse`), before the checks of the hub (`upgrade_on`). Each sync socket sends its token in `hello` (fact F9), so an upgrade is a bearer that has not arrived yet. The check is a handler in `crates/ferrobase/src/http.rs` around `ferrobase_sync::server::upgrade_on`: `ferrobase-sync` does not depend on `ferrobase-auth`, and `dev` has its own `/ws` — the hub never counts a place for a refused peer — none.
5. Ruling: cookies are not checked outside `/api/auth`. The refresh cookie is read only below `/api/auth` (which rule 1 covers), the app routes give server code no `Cookie`, and a `__Host-` cookie is `Secure`, so a browser does not send it over plain HTTP to a host that is not loopback (fact F10) — none.
6. Ruling: the peer is the TCP peer of the connection (`ConnectInfo<SocketAddr>`), read with `to_canonical()` (an IPv4 address in IPv6 form counts as the IPv4 address, as in `client_address`, fact F13). The rule never reads `X-Forwarded-For`, `X-Forwarded-Proto`, `Forwarded`, the `Origin` as a proof, or the public URL. A request from a trusted proxy passes whatever its `X-Forwarded-For` names: the proxy owns the TLS of its front side (the README says to redirect plain HTTP to HTTPS at the proxy) — a header cannot open the rule — a proxy that forwards plain HTTP from the internet is the operator's error, which the README names.
7. Ruling: a request with the `TlsTransport` marker passes from each peer on each of the four surfaces (the rule depends on the transport of the connection). 1e-8 must put the marker on each request of a TLS listener; this plan writes that requirement into section 11.2 of the 1e spec (Task 3) — the rule composes with TLS with no second change — none.
8. Ruling: `PlainHttpPeers` gets `LoopbackAndProxies(Vec<ipnet::IpNet>)` and loses `Any` and its `Default` derive (fact F20: no use). `PlainHttpPeers::loopback_only()` (= `LoopbackAnd(Vec::new())`) is the default of `HttpState::new`, `RouteService::new` and `FileService::new`, so a server that forgets to give its rule refuses (fails closed). `serve` builds `LoopbackAndProxies(auth.settings().trusted_proxies.clone())` one time and gives the same value to the four surfaces. No new key (controller ruling) — no value lets each peer in by mistake — a third-party embedder of these routers must now give a rule to reach them from a peer that is not loopback.
9. Ruling: in `LoopbackAndProxies`, a peer in a range passes with or without an `Origin` (a proxy forwards browsers and native clients alike); each other peer that is not loopback is refused with or without an `Origin`. The browser cookie rule of 1c (a plain HTTP public URL that is not loopback refuses a browser sign-in) still applies after the guard — the proxy is the trusted hop — none.
10. Ruling: `dev` does not change: its rule stays `LoopbackAnd(<--lan devices>)` (fact F17), its `/ws` stays behind the guard of its listener, and `http::app_router` is used by `serve` only (fact F8) — the brief — none.
11. Ruling: no new start-time warning or refusal. `serve` has one listener, on 127.0.0.1 (fact F15): "an `https` public URL, plain HTTP, a bind that is not loopback and no trusted proxy" cannot happen in this version, and the normal deployment (a proxy on the same host that ends TLS) connects from loopback and must start with no warning. A test pins the loopback listener (Task 3, test S2). The 1e spec section 11.2 gets the requirement for 1e-8: a plain HTTP listener of `serve` on an address that is not loopback applies this rule and answers 403 `insecure_transport` (never a redirect) to a request with a bearer, to `/api/auth` and to `/ws` — a warning with no trigger is dead code — if a bind key comes before 1e-8, that change must add the check.
12. Ruling: an open range (`0.0.0.0/0`, `::/0`) in `http.trustedProxy` keeps its start-time warning (fact F14), not a refusal. The text now also says that each client can send a token over plain HTTP. Today the open range has no effect on this rule (fact F15: each peer is loopback); a refusal would be a new start failure for a setting that the settings tests accept (`crates/ferrobase-auth/tests/settings.rs:553-559`) — least surprise — after 1e-8, an operator with an open range has an open plain HTTP rule on a public listener with only a warning (see "For the owner").
13. Ruling: `INSECURE_TRANSPORT` becomes `"over plain http this server takes a session only from this host, a trusted proxy, or a native client of a listed device; use https"`. `dev` and `serve` share it. No test asserts the old text (fact F4) — one message names both rules — none.

## For the owner

These decisions are hard to reverse or change what a client sees. Each is decided above; the owner can veto.

1. Ruling 8: `PlainHttpPeers::Any` is removed. No value of the setting lets every peer send a session over plain HTTP, except an open range (ruling 12).
2. Rulings 1 and 4: from an untrusted peer over plain HTTP, all of `/api/auth` (also its public `GET` routes) and each `/ws` upgrade are 403.
3. Ruling 12: an open trusted range stays a warning, not a refusal.
4. Ruling 11: no start-time check now; 1e-8 gets the requirement in its spec.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-tp`, branch `http-trusted-proxies`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (`true`, an ignored parameter), sees the assertion fail, and then writes the code. `todo!()` is not permitted.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F24). A test waits on an event: an answer, a ready line, a process exit. No random input. No test sets an env variable of its own process (`set_var` is `unsafe` in edition 2024): a child process gets its env with `Command::env` or flags. Each task states these rules again in its line "Test rules".
- **Private directories in tests.** A data directory of a test is a `tempfile::tempdir()` with mode 0700 set by the test (`std::fs::set_permissions(dir, Permissions::from_mode(0o700))`); a configuration or env file that a test writes has mode 0600. The umask of the Linux build machine is 002.
- A check that passes because a step did not run is a failed check. A test of "X is refused" has a twin that sees X pass without the fault (and the reverse).
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment.
- **SQL text is never built from a variable.** This plan adds no SQL; a statement that a task touches keeps static text with bound values.
- **No token, password, address of a client or secret in a log line, an error message or a `Debug` text.** The refusal names no peer.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red: the `dev` rule (`crates/ferrobase-auth/tests/plain_http_native.rs`, `crates/ferrobase/tests/dev_auth.rs`, `crates/ferrobase/tests/files_serve.rs`), the client address (`crates/ferrobase-auth/tests/sign_in.rs`, `crates/ferrobase-auth/tests/otp.rs`), the routes and files (`crates/ferrobase/tests/routes_auth.rs`, `files_upload.rs`, `files_sign.rs`, `files_download.rs`, `files_thumbs.rs`), and the README (`crates/ferrobase/tests/readme.rs`).
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase/test-support,ferrobase-auth/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan**, run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** Each task of this plan is marked **[Security]**: it is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops a leak of a session, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **An IPv4 peer in IPv6 form** (`::ffff:10.1.2.3`, `::ffff:192.0.2.9`, from a dual-stack listener) with the range `10.0.0.0/8`. The first passes, the second is refused, on `/api/auth` and on `/ws`. [Task 1, test P1 and P2; Task 3, test W1]
2. **A forged `X-Forwarded-For`** (`127.0.0.1`, or an address of a trusted range) from a peer outside the ranges. Refused: the rule reads the socket peer. A trusted proxy that names an outside client passes. [Task 1, test P3]
3. **A bearer beside a signed URL** on a download from a refused peer. Refused before the signature is read; the signature alone passes. [Task 2, test G1]
4. **A native sync client (no `Origin`) from a refused peer over plain HTTP.** The upgrade is 403 before the hub; loopback, a trusted proxy and TLS reach the hub. [Task 3, test W1]
5. **A router built with no rule** (a forgotten `with_plain_http`) and an empty range list. Loopback only: a peer that is not loopback is refused. [Task 1, test P5]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | | `crates/ferrobase-auth/src/http/{mod.rs,guard.rs,address.rs}`, `crates/ferrobase-auth/tests/plain_http_native.rs`, `crates/ferrobase/src/{routes_http.rs,files_http.rs,lib.rs}`, `crates/ferrobase/tests/{routes_auth.rs,files_upload.rs}` |
| 2 | | `crates/ferrobase/src/files_http.rs`, `crates/ferrobase/tests/files_sign.rs` |
| 3 | `crates/ferrobase/tests/serve_plain_http.rs` | `crates/ferrobase/src/{http.rs,lib.rs,main.rs}`, `README.md`, `docs/specs/2026-12-10-auth-1c-design.md`, `docs/specs/2026-12-12-services-1e-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_auth::http::PlainHttpPeers::{LoopbackAnd, LoopbackAndProxies}`, `PlainHttpPeers::loopback_only() -> PlainHttpPeers`, `PlainHttpPeers::allows(&self, peer: IpAddr, tls: bool, has_origin: bool) -> bool` | Task 1 | 2, 3 |
| `ferrobase_auth::http::address::is_trusted(address: IpAddr, trusted: &[IpNet]) -> bool` | Task 1 | 1 |
| `ferrobase_auth::http::guard::INSECURE_TRANSPORT` (new text) | Task 1 | 2, 3 |
| the local `plain_http: PlainHttpPeers` of `serve_until` (`crates/ferrobase/src/lib.rs`) | Task 1 | 3 |
| `ferrobase::http::app_router(hub: Arc<Hub>, plain_http: PlainHttpPeers, api: Router, routes: Router, site: Arc<Site>, ota: Option<Arc<OtaService>>) -> Router` | Task 3 | 3 |

---

### Task 1: The rule of `serve` on `/api/auth`, the routes and the files **[Security]**

**Files:**
- Modify: `crates/ferrobase-auth/src/http/address.rs:16-32` (`is_trusted`, used by `client_address`)
- Modify: `crates/ferrobase-auth/src/http/mod.rs:691-745` (`PlainHttpPeers`, `HttpState::new`)
- Modify: `crates/ferrobase-auth/src/http/guard.rs:112-131` (doc comment, `INSECURE_TRANSPORT`)
- Modify: `crates/ferrobase/src/routes_http.rs:285-312` (default and docs)
- Modify: `crates/ferrobase/src/files_http.rs:130,153,171-177` (default and docs)
- Modify: `crates/ferrobase/src/lib.rs:62,986-1075` (the rule of `serve`, given to three services)
- Test: `crates/ferrobase-auth/tests/plain_http_native.rs`, `crates/ferrobase/tests/routes_auth.rs:454-470`, `crates/ferrobase/tests/files_upload.rs:400-424`

**Interfaces:**
- Consumes: `AuthSettings::trusted_proxies: Vec<IpNet>` (fact F12); `TlsTransport` (fact F2).
- Produces: `PlainHttpPeers::LoopbackAndProxies(Vec<ipnet::IpNet>)`, `PlainHttpPeers::loopback_only()`, `address::is_trusted(IpAddr, &[IpNet]) -> bool`, the new `INSECURE_TRANSPORT`, and in `serve_until` the local `let plain_http = PlainHttpPeers::LoopbackAndProxies(…)` that Task 3 gives to `app_router`.

**Test rules:** no sleep, no poll with a deadline, no bound on elapsed time, no random input; `HANG_GUARD` on failure paths only; each refusal has a twin that passes.

- [ ] **Step 1: Add the variant with a wrong answer**

In `crates/ferrobase-auth/src/http/mod.rs`, add the variant and its arm only (keep `Any` and the defaults for now), so that the tests compile and fail on their assertions:

```rust
    /// The rule of `serve` (a stub of Task 1, step 1).
    LoopbackAndProxies(Vec<ipnet::IpNet>),
```

and at the top of `allows`, before `let PlainHttpPeers::LoopbackAnd(listed) = self else { return true };`:

```rust
        if let PlainHttpPeers::LoopbackAndProxies(_) = self {
            return true;
        }
```

- [ ] **Step 2: Write the failing tests of the rule**

In `crates/ferrobase-auth/tests/plain_http_native.rs`: change the module doc comment, the `Arrival` struct, the helpers, and the test `any_takes_each_peer_over_plain_http` (delete it). The other tests stay as they are, with `forwarded: None` in each `Arrival` they build. The file after the change (each test that is not shown here keeps its body):

```rust
//! `PlainHttpPeers`: over plain HTTP, from a peer that is not loopback, the rule of `serve` (`LoopbackAndProxies`)
//! lets in only a peer in a trusted proxy range, and the rule of `dev` (`LoopbackAnd`) refuses a request with an
//! `Origin` and lets in a request with no `Origin` only from a listed peer. The rule reads the transport (the
//! `TlsTransport` marker) and the socket peer, never `X-Forwarded-For`, never the `Origin` as a proof and never the
//! public URL. The router is called directly with a peer address of the test, so no guard of a listener comes before it.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
use std::net::{IpAddr, SocketAddr};

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, header},
};
use ferrobase_auth::{
    http::{HttpState, PlainHttpPeers, TlsTransport, api},
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const SIGN_IN: &str = "/api/auth/sign-in";
/// The public URL that `dev` has by default: a loopback origin over plain HTTP.
const LOOPBACK_URL: &str = "http://127.0.0.1:8080";
const HTTPS_URL: &str = "https://dev.example.test";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn listed() -> PlainHttpPeers {
    PlainHttpPeers::LoopbackAnd(vec![ip("10.9.9.9")])
}

/// The rule of `serve` with two trusted proxy ranges.
fn proxies() -> PlainHttpPeers {
    PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap(), "fd00::/8".parse().unwrap()])
}

/// How one sign-in arrives.
struct Arrival<'a> {
    peer: &'a str,
    origin: Option<&'a str>,
    forwarded: Option<&'a str>,
    tls: bool,
}

/// The status and the error code of one sign-in of `user`, sent to `router`.
async fn send(router: Router, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    let body = json!({"name": user.email, "password": user.password});
    let mut request = Request::post(SIGN_IN).header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = arrival.origin {
        request = request.header(header::ORIGIN, origin);
    }
    if let Some(forwarded) = arrival.forwarded {
        request = request.header("x-forwarded-for", forwarded);
    }
    let mut request = request.body(Body::from(serde_json::to_vec(&body).unwrap())).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip(arrival.peer), 50_000)));
    if arrival.tls {
        request.extensions_mut().insert(TlsTransport);
    }
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    (status, json["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// One sign-in of `user` to a router of `auth` with `policy`.
async fn sign_in(auth: &TestAuth, policy: PlainHttpPeers, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    send(api(HttpState::new(auth.auth().clone(), auth.hub().clone()).with_plain_http(policy)), arrival, user).await
}

/// One sign-in of `user` to a router of `auth` that was given no rule.
async fn sign_in_default(auth: &TestAuth, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    send(api(HttpState::new(auth.auth().clone(), auth.hub().clone())), arrival, user).await
}

fn plain<'a>(peer: &'a str, origin: Option<&'a str>) -> Arrival<'a> {
    Arrival { peer, origin, forwarded: None, tls: false }
}

fn forwarded<'a>(peer: &'a str, header: &'a str) -> Arrival<'a> {
    Arrival { peer, origin: None, forwarded: Some(header), tls: false }
}

async fn start(url: &str) -> (TestAuth, TestUser) {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", url)).await;
    let user = auth.make_user("member").await;
    (auth, user)
}

/// P1 (the rule of `serve`): over plain HTTP, loopback and a peer in a trusted proxy range pass, with or without an
/// `Origin` (a proxy forwards browsers too). An IPv4 peer in IPv6 form counts as the IPv4 address.
#[tokio::test]
async fn loopback_and_a_trusted_proxy_pass_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for (peer, origin) in [
        ("127.0.0.1", None),
        ("::1", Some(LOOPBACK_URL)),
        ("10.1.2.3", None),
        ("10.1.2.3", Some(LOOPBACK_URL)),
        ("::ffff:10.1.2.3", None),
        ("fd00::7", None),
    ] {
        assert_eq!(sign_in(&auth, proxies(), plain(peer, origin), &user).await, (200, String::new()), "{peer} {origin:?}");
    }
}

/// P2: over plain HTTP, each other peer is `insecure_transport`, a browser and a native client, also an IPv4 peer in
/// IPv6 form and a link-local peer.
#[tokio::test]
async fn a_peer_outside_the_trusted_ranges_is_refused_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for (peer, origin) in
        [("192.168.1.77", None), ("192.168.1.77", Some(LOOPBACK_URL)), ("::ffff:192.0.2.1", None), ("fe80::1", None), ("11.0.0.1", None)]
    {
        let (status, code) = sign_in(&auth, proxies(), plain(peer, origin), &user).await;
        assert_eq!((status, code.as_str()), (403, "insecure_transport"), "{peer} {origin:?}");
    }
}

/// P3: the rule reads the socket peer, never `X-Forwarded-For`: a peer outside the ranges that names a loopback or a
/// trusted address in the header is refused. The twin: a trusted proxy passes whatever client its header names.
#[tokio::test]
async fn x_forwarded_for_does_not_change_the_peer_of_the_rule() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for header in ["127.0.0.1", "10.1.2.3", "127.0.0.1, 10.1.2.3"] {
        let (status, code) = sign_in(&auth, proxies(), forwarded("192.0.2.9", header), &user).await;
        assert_eq!((status, code.as_str()), (403, "insecure_transport"), "{header}");
    }
    assert_eq!(sign_in(&auth, proxies(), forwarded("10.1.2.3", "192.0.2.9"), &user).await, (200, String::new()));
}

/// P4: a request that a TLS listener marked passes from each peer with the rule of `serve`: the transport is the
/// proof, so the rule composes with a TLS listener.
#[tokio::test]
async fn a_request_over_tls_passes_the_rule_of_serve() {
    let (auth, user) = start(HTTPS_URL).await;
    let tls = |peer, origin| Arrival { peer, origin, forwarded: None, tls: true };
    assert_eq!(sign_in(&auth, proxies(), tls("192.0.2.9", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, proxies(), tls("192.0.2.9", Some(HTTPS_URL)), &user).await, (200, String::new()));
}

/// P5: a router that was given no rule takes loopback only (it fails closed), and so does the rule of `serve` with no
/// trusted range. The twins: loopback passes.
#[tokio::test]
async fn with_no_rule_or_no_range_only_loopback_passes() {
    let (auth, user) = start(LOOPBACK_URL).await;
    assert_eq!(sign_in_default(&auth, plain("10.1.2.3", None), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in_default(&auth, plain("127.0.0.1", None), &user).await, (200, String::new()));
    let no_range = PlainHttpPeers::LoopbackAndProxies(Vec::new());
    assert_eq!(sign_in(&auth, no_range.clone(), plain("10.1.2.3", None), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in(&auth, no_range, plain("::1", None), &user).await, (200, String::new()));
}

/// P6: an open range holds each peer (the start of `serve` warns about it, Task 3).
#[tokio::test]
async fn an_open_range_lets_each_peer_in() {
    let (auth, user) = start(LOOPBACK_URL).await;
    let open = PlainHttpPeers::LoopbackAndProxies(vec!["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()]);
    assert_eq!(sign_in(&auth, open.clone(), plain("192.0.2.9", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, open, plain("2001:db8::9", None), &user).await, (200, String::new()));
}
```

In `a_request_over_tls_is_not_limited` (the `dev` test), the closure becomes `let tls = |peer, origin| Arrival { peer, origin, forwarded: None, tls: true };`.

In `crates/ferrobase/tests/routes_auth.rs`, replace the last two lines of `a_bearer_over_plain_http_from_an_unlisted_peer_is_refused_insecure_transport` (the `open` router, fact F18) with:

```rust
    let proxied = scene.router_with(PlainHttpPeers::LoopbackAndProxies(vec!["192.168.1.0/24".parse().unwrap()]));
    assert_eq!(from_peer(&proxied, "192.168.1.9:5000", "/me", Some(&token), false).await.0, 200, "a trusted proxy");
    let (status, body) = from_peer(&proxied, "192.168.2.9:5000", "/me", Some(&token), false).await;
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "outside the ranges: {body}");
    assert_eq!(from_peer(&proxied, "192.168.2.9:5000", "/pub", None, false).await.0, 200, "no bearer: the route is public");
    assert_eq!(from_peer(&proxied, "192.168.2.9:5000", "/me", Some(&token), true).await.0, 200, "TLS");
```

and change its doc comment to: `/// I1 (ruling after Task 17, and the plain HTTP plan of 2026-12-14): over plain HTTP, a request that carries a bearer from a peer that the rule refuses (the dev rule: not loopback and not listed; the serve rule: not loopback and not in a trusted range) is \`insecure_transport\` before any route runs; no bearer, an allowed peer, TLS and loopback pass.`

In `crates/ferrobase/tests/files_upload.rs`, at the end of `a_bearer_over_plain_http_from_a_refused_peer` (U12) add the rule of `serve`:

```rust
    let proxied = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAndProxies(vec!["192.0.2.0/24".parse().unwrap()]));
    let (status, _, bytes) = send_from(&proxied, "198.51.100.1:5000", request()).await;
    assert_eq!((status, code(&json_of(&bytes))), (403, "insecure_transport"), "outside the trusted ranges");
    let (status, _, bytes) = send_from(&proxied, "192.0.2.1:5000", request()).await;
    assert_eq!(status, 200, "a trusted proxy: {}", json_of(&bytes));
```

(The file row count of U12 is asserted before these lines; the two uploads after it add one row, which no later line of U12 reads.)

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase-auth --test plain_http_native` and `cargo test -p ferrobase --test routes_auth --test files_upload`
Expected: FAIL on assertions: P2, P3 and P5 get `(200, "")` where they want `(403, "insecure_transport")`; the new lines of I1 and U12 get 200 where they want 403. P1, P4 and P6 pass (the stub lets each peer in).

- [ ] **Step 4: Write the rule**

In `crates/ferrobase-auth/src/http/address.rs`, add above `client_address`:

```rust
/// True when `address` is in one of the `trusted` ranges. An IPv4 address in IPv6 form (`::ffff:a.b.c.d`) counts as the
/// IPv4 address. The one test of a trusted proxy: the client address and the rule of plain HTTP use it.
#[must_use]
pub fn is_trusted(address: IpAddr, trusted: &[IpNet]) -> bool {
    let address = address.to_canonical();
    trusted.iter().any(|range| range.contains(&address))
}
```

and in `client_address` replace the closure line with `let trusted_hop = |address: IpAddr| is_trusted(address, trusted);` and each use of `is_trusted(…)` in its body with `trusted_hop(…)`.

In `crates/ferrobase-auth/src/http/mod.rs`, replace the doc comment, the enum and its `impl` (lines 693-721) with:

```rust
/// Which peers may use a route that reads or gives a session, over plain HTTP. The rule reads the transport of the
/// request (the [`TlsTransport`] marker) and its socket peer: never `X-Forwarded-For`, never the `Origin` as a proof
/// and never the public URL. A request that came in over TLS is not limited, and a loopback peer always passes.
/// `serve` takes [`PlainHttpPeers::LoopbackAndProxies`] with the ranges of `http.trustedProxy`. `ferrobase dev` takes
/// [`PlainHttpPeers::LoopbackAnd`] with the devices of `--lan`, so that its LAN listener serves a phone and no other
/// host. No value lets each peer in, except a trusted range that holds each address (the start of `serve` warns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlainHttpPeers {
    /// The rule of `dev`: from a peer that is not loopback, a request with an `Origin` (a browser) is refused, and a
    /// request with no `Origin` (a native client) passes only when the peer is in the list.
    LoopbackAnd(Vec<std::net::IpAddr>),
    /// The rule of `serve`: a peer in one of the ranges (a trusted proxy, which ends TLS in front of the server) passes,
    /// with or without an `Origin`. Each other peer that is not loopback is refused.
    LoopbackAndProxies(Vec<ipnet::IpNet>),
}

impl PlainHttpPeers {
    /// Loopback peers only: the default of each router, so that a server that does not give its rule refuses each
    /// other peer.
    #[must_use]
    pub fn loopback_only() -> PlainHttpPeers {
        PlainHttpPeers::LoopbackAnd(Vec::new())
    }

    /// True when a request from the socket peer `peer` may go on: `tls` is true when the listener put the
    /// [`TlsTransport`] marker on it, `has_origin` when it has an `Origin` header. The one rule of `/api/auth`, of the
    /// routes of an app, of the files routes and of the sync socket of `serve`.
    #[must_use]
    pub fn allows(&self, peer: std::net::IpAddr, tls: bool, has_origin: bool) -> bool {
        if tls {
            return true;
        }
        let peer = peer.to_canonical();
        if peer.is_loopback() {
            return true;
        }
        match self {
            PlainHttpPeers::LoopbackAnd(listed) => !has_origin && listed.iter().any(|device| device.to_canonical() == peer),
            PlainHttpPeers::LoopbackAndProxies(ranges) => address::is_trusted(peer, ranges),
        }
    }
}
```

In `HttpState::new`, `plain_http: PlainHttpPeers::Any,` becomes `plain_http: PlainHttpPeers::loopback_only(),`, and the doc comment of `with_plain_http` becomes `/// This state with \`policy\` for the requests that come in over plain HTTP. With no call, loopback only.`

In `crates/ferrobase-auth/src/http/guard.rs`, the doc comment of `plain_http_peer_allowed` (lines 112-120) becomes:

```rust
/// [`super::PlainHttpPeers`], for each request to `/api/auth` (with a bearer or with none: a sign-in gives a token):
/// over plain HTTP (the request has no [`super::TlsTransport`] marker), a peer that the rule does not allow is refused.
/// The check reads the transport of the request and the peer of the connection: not the `Origin` as a proof of
/// anything, not the public URL, and not the client address of [`client_address`], which a proxy header can change.
///
/// # Errors
///
/// `insecure_transport` (403).
```

and `INSECURE_TRANSPORT` becomes:

```rust
/// The message of `insecure_transport`.
pub const INSECURE_TRANSPORT: &str =
    "over plain http this server takes a session only from this host, a trusted proxy, or a native client of a listed device; use https";
```

In `crates/ferrobase/src/routes_http.rs`: the field comment (line 285) becomes `/// Which peers may send a bearer over plain HTTP: the rule of \`/api/auth\`, for the routes too (default: loopback only).`; `plain_http: PlainHttpPeers::Any` (line 303) becomes `plain_http: PlainHttpPeers::loopback_only()`; the doc of `with_plain_http` becomes `/// The service with the rule of plain HTTP of the server (\`serve\` or \`dev\`): a request that carries a bearer needs a peer that the rule allows.`

In `crates/ferrobase/src/files_http.rs`: `plain_http: PlainHttpPeers::Any` (line 153) becomes `plain_http: PlainHttpPeers::loopback_only()`; the doc of `with_plain_http` (line 172) becomes the same text as in `routes_http.rs`; the doc of `insecure_bearer` (line 257) says "a peer that the rule of the server does not allow" in place of "the rule of `dev`".

In `crates/ferrobase/src/lib.rs`: line 62 becomes `use ferrobase_auth::{Auth, http::{HttpState, PlainHttpPeers}, secrets::EnvValues, settings::AuthSettings};`. Before `let mail = auth.clone();` (line 988) add:

```rust
    // The rule of plain HTTP of each route that reads or gives a session: loopback, a trusted proxy (which ends TLS in
    // front of the server) or TLS. One value for `/api/auth`, the routes, the files and the sync socket.
    let plain_http = PlainHttpPeers::LoopbackAndProxies(auth.settings().trusted_proxies.clone());
```

`let auth_http = HttpState::new(auth, hub.clone());` becomes `let auth_http = HttpState::new(auth, hub.clone()).with_plain_http(plain_http.clone());`. The route service gets `.with_plain_http(plain_http.clone())` after `RouteService::new(…)` (wrap the `RouteService::new(…)` call in parentheses or bind it to a local first, as `rustfmt` keeps it readable). Delete the comment line 1061. The file service chain becomes `.with_redirect(redirect).with_plain_http(plain_http.clone())`. Until Task 3 the local `plain_http` has these three uses only.

In `crates/ferrobase/tests/files_upload.rs:423` (`the_throttle_refuses`), `PlainHttpPeers::Any` becomes `PlainHttpPeers::loopback_only()` (its peer is loopback; the rule is not what it tests).

Last, delete the variant `Any` and its `#[default]` from the enum (the code above has neither). A use of `PlainHttpPeers::Any` or `PlainHttpPeers::default()` that the compiler still finds is an interface of this plan that is wrong: stop and report it.

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase-auth --test plain_http_native --test http_layer --test sign_in --test otp`
Run: `cargo test -p ferrobase --test routes_auth --test files_upload --test dev_auth --test files_serve --test route_keys --test routes_http`
Expected: PASS. (`http_layer` holds `client_address`, which now calls `is_trusted`; `sign_in` and `otp` hold the client address through `X-Forwarded-For`; `dev_auth` and `files_serve` hold the unchanged `dev` rule.)

- [ ] **Step 6: The last commands**

Run the fmt and the three clippy commands of the Global Constraints. Expected: no output from fmt, no warning from clippy.

- [ ] **Step 7: Commit**

```bash
git add crates/ferrobase-auth/src/http/address.rs crates/ferrobase-auth/src/http/mod.rs crates/ferrobase-auth/src/http/guard.rs \
    crates/ferrobase-auth/tests/plain_http_native.rs crates/ferrobase/src/routes_http.rs crates/ferrobase/src/files_http.rs \
    crates/ferrobase/src/lib.rs crates/ferrobase/tests/routes_auth.rs crates/ferrobase/tests/files_upload.rs
git commit -m "auth: serve takes a session over plain HTTP only from loopback or a trusted proxy"
```

The commit body lists: the socket peer, not `X-Forwarded-For` (P3); a peer outside the ranges, browser and native (P2, I1, U12); the fail-closed default (P5); TLS passes (P4).

---

### Task 2: A bearer beside a signed URL takes the rule **[Security]**

**Files:**
- Modify: `crates/ferrobase/src/files_http.rs:641-677` (`access_of`, `bearer_read`)
- Test: `crates/ferrobase/tests/files_sign.rs`

**Interfaces:**
- Consumes: `PlainHttpPeers::LoopbackAndProxies` (Task 1); `files_scene::{Scene::router_with, Scene::caller, send_from, code}` (fact F21).
- Produces: nothing new; `access_of` keeps its signature.

**Test rules:** no sleep, no poll with a deadline, no bound on elapsed time, no random input; `HANG_GUARD` on failure paths only (inside `send_from`); the refusal has twins that pass.

- [ ] **Step 1: Write the failing test**

In `crates/ferrobase/tests/files_sign.rs`, change the imports to:

```rust
use axum::body::Body;
use axum::http::Request;
use ferrobase::file_settings::FileSettings;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_data::test_id;
use files_scene::{Scene, code, send_from};
use serde_json::{Value, json};
```

and add at the end of the file:

```rust
/// G1 (the plain HTTP plan of 2026-12-14, ruling 3): a bearer next to a signed URL, over plain HTTP from a peer that the
/// rule refuses, is 403 `insecure_transport`: the rule reads the header, not the branch. The twins: the signed URL alone
/// passes from that peer, and the bearer passes from loopback and from a trusted proxy.
#[tokio::test]
async fn a_bearer_beside_a_signed_url_takes_the_plain_http_rule() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let one = upload_id(&scene, &a, "one.txt", b"one").await;
    scene.attach(&a_id, "doc", &one);
    let (status, answer) = sign(&scene, &a, &[&one]).await;
    assert_eq!(status, 200, "{answer}");
    let signed = answer["urls"][&one].as_str().unwrap().to_string();
    let router = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap()]));
    let get = |bearer: Option<&str>| {
        let mut request = Request::builder().method("GET").uri(path_of(&signed));
        if let Some(token) = bearer {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    };

    let (status, _, bytes) = send_from(&router, "192.0.2.1:5000", get(Some(&a))).await;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!((status, code(&body)), (403, "insecure_transport"), "{body}");

    assert_eq!(send_from(&router, "192.0.2.1:5000", get(None)).await.0, 200, "the signature alone");
    assert_eq!(send_from(&router, "127.0.0.1:5000", get(Some(&a))).await.0, 200, "loopback");
    assert_eq!(send_from(&router, "10.1.2.3:5000", get(Some(&a))).await.0, 200, "a trusted proxy");
}
```

- [ ] **Step 2: Run the test to see it fail**

Run: `cargo test -p ferrobase --test files_sign a_bearer_beside_a_signed_url_takes_the_plain_http_rule`
Expected: FAIL on the first `assert_eq!`: the status is 200 (the signature branch runs before the rule, fact F6), not 403.

- [ ] **Step 3: Move the rule to the top of `access_of`**

In `crates/ferrobase/src/files_http.rs`, `access_of` becomes:

```rust
/// The access of a download: the record and how the caller got to it, or the refusal (a bad or ended signature is a 403;
/// each other case of no access is the one 404 of a file that cannot be read). The download and the thumbnail route use
/// it, so a thumbnail has the access of its file. The rule of plain HTTP comes first and reads the header, not the
/// branch: a bearer next to a signature crossed the same link.
pub(crate) async fn access_of(
    service: &Arc<FileService>,
    parts: &axum::http::request::Parts,
    peer: IpAddr,
    files: &Arc<Files>,
    id: &str,
) -> Result<(FileRecord, Access), Box<Response>> {
    if insecure_bearer(service, parts, peer) {
        return Err(Box::new(refuse(403, "insecure_transport", INSECURE_TRANSPORT)));
    }
    let Some((exp, sig)) = signature_of(parts.uri.query()) else {
        return bearer_read(service, files, parts, id).await;
    };
    let end = match files.check_signature(id, &exp, &sig) {
        Ok(end) => end,
        Err(UrlRefusal::Expired) => return Err(Box::new(refuse(403, "url_expired", "the signed URL has ended"))),
        Err(UrlRefusal::Invalid) => return Err(Box::new(refuse(403, "invalid_signature", "the signed URL is not valid"))),
    };
    match row_of(files, id).await? {
        Some(record) => Ok((record, Access::Signed(end))),
        None => Err(Box::new(not_found())),
    }
}
```

and `bearer_read` loses its `peer` parameter and its own rule check (its only caller is `access_of`, fact F6):

```rust
/// The row of the file for a caller with a bearer or with none, after the rule of plain HTTP. The refusals are the
/// answers.
async fn bearer_read(
    service: &Arc<FileService>,
    files: &Arc<Files>,
    parts: &axum::http::request::Parts,
    id: &str,
) -> Result<(FileRecord, Access), Box<Response>> {
    let headers = &parts.headers;
    let Some(token) = bearer(headers)? else {
```

(the rest of the body stays as it is).

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p ferrobase --test files_sign --test files_download --test files_thumbs --test files_upload --test files_serve`
Expected: PASS.

- [ ] **Step 5: The last commands**

Run the fmt and the three clippy commands of the Global Constraints.

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase/src/files_http.rs crates/ferrobase/tests/files_sign.rs
git commit -m "files: a bearer next to a signed URL takes the plain HTTP rule"
```

The commit body lists: the rule before the signature branch, for the download and the thumbnail (G1).

---

### Task 3: The sync socket, the open range warning, and the documents **[Security]**

**Files:**
- Modify: `crates/ferrobase/src/http.rs` (the `/ws` handler, a new parameter of `app_router`, unit tests)
- Modify: `crates/ferrobase/src/lib.rs:502-508` (the warning), `:1084` (the call of `app_router`)
- Modify: `crates/ferrobase/src/main.rs:162` (the help of `--trusted-proxy`)
- Create: `crates/ferrobase/tests/serve_plain_http.rs`
- Modify: `README.md` (a new subsection at the end of "## Auth", before "## Configuration")
- Modify: `docs/specs/2026-12-10-auth-1c-design.md` (section 4, line 61; section 32, a new row)
- Modify: `docs/specs/2026-12-12-services-1e-design.md` (section 11.2, two new bullets)

**Interfaces:**
- Consumes: the local `plain_http` of `serve_until` (Task 1); `PlainHttpPeers::allows`, `TlsTransport`, `INSECURE_TRANSPORT`; `ferrobase_sync::server::{Hub, upgrade_on}` (fact F8); `routes_http::refuse` (fact F5); `StaticSite::empty`, `Site::new`, `Hub::new` (fact F23); `common::{EXAMPLE, Server, serve_command}` (fact F22).
- Produces: `app_router(hub, plain_http, api, routes, site, ota)`.

**Test rules:** no sleep, no poll with a deadline, no bound on elapsed time, no random input; a test waits on an answer, a ready line or a process exit; each data directory has mode 0700; each refusal has twins that pass.

- [ ] **Step 1: Add the parameter with a wrong answer**

In `crates/ferrobase/src/http.rs`, give `app_router` the new parameter and ignore it, so that the test compiles and fails on its assertion:

```rust
pub fn app_router(hub: Arc<Hub>, _plain_http: PlainHttpPeers, api: Router, routes: Router, site: Arc<Site>, ota: Option<Arc<OtaService>>) -> Router {
```

with `use ferrobase_auth::http::PlainHttpPeers;`, and in `crates/ferrobase/src/lib.rs:1084` pass the local: `http::app_router(hub.clone(), plain_http, api(auth_http), routes, site, ota)`.

- [ ] **Step 2: Write the failing tests**

At the end of `crates/ferrobase/src/http.rs`:

```rust
#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
    use ferrobase_sync::server::Hub;
    use tower::ServiceExt as _;

    use crate::static_files::{Site, StaticSite};

    fn router() -> Router {
        let rule = PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap()]);
        let site = Arc::new(Site::new(Arc::new(StaticSite::empty())));
        super::app_router(Hub::new(), rule, Router::new(), Router::new(), site, None)
    }

    /// The status and the error code ("" for none) of an upgrade of `/ws` from `peer`, over TLS when `tls`.
    async fn upgrade_from(peer: &str, tls: bool, origin: Option<&str>) -> (u16, String) {
        let mut request = Request::get("/ws")
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if tls {
            request.extensions_mut().insert(TlsTransport);
        }
        let response = router().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        (status, body["error"]["code"].as_str().unwrap_or_default().to_string())
    }

    /// W1: over plain HTTP, each upgrade of the sync socket from a peer outside the trusted ranges is 403
    /// `insecure_transport` (a socket sends its token in `hello`), from a browser and from a native client. The twins:
    /// loopback, a trusted proxy and TLS reach the hub, which answers 426 here (a `oneshot` call has no connection to
    /// upgrade).
    #[tokio::test]
    async fn the_sync_socket_takes_the_plain_http_rule() {
        for (peer, origin) in [
            ("192.0.2.9:5000", None),
            ("192.0.2.9:5000", Some("http://localhost:8080")),
            ("[::ffff:192.0.2.9]:5000", None),
        ] {
            assert_eq!(upgrade_from(peer, false, origin).await, (403, "insecure_transport".to_string()), "{peer} {origin:?}");
        }
        for (peer, tls) in [
            ("127.0.0.1:5000", false),
            ("[::1]:5000", false),
            ("10.1.2.3:5000", false),
            ("[::ffff:10.1.2.3]:5000", false),
            ("192.0.2.9:5000", true),
        ] {
            assert_eq!(upgrade_from(peer, tls, None).await, (426, String::new()), "{peer} tls={tls}");
        }
    }
}
```

Create `crates/ferrobase/tests/serve_plain_http.rs`:

```rust
//! The plain HTTP rule of `serve` at its start (the plan of 2026-12-14, Task 3): `serve` listens on a loopback address
//! only, and an open trusted proxy range gets a warning that names plain HTTP. The rule itself is tested on the routers
//! (`crates/ferrobase-auth/tests/plain_http_native.rs`, `routes_auth.rs`, `files_upload.rs`, `files_sign.rs`, and the
//! unit tests of `http.rs`): no test can reach `serve` from a peer that is not loopback.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. Each data directory is
//! private (0700). A test waits on the ready line and on the exit of the server.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use common::{EXAMPLE, Server, serve_command};

/// The start of the warning of an open range.
const OPEN_RANGE: &str = "the trusted proxy range holds each address";
/// What the warning says about plain HTTP.
const PLAIN_HTTP: &str = "send a token over plain HTTP";

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Starts `command`, reads its ready line, stops the server in order (SIGTERM), and gives the ready line and the
/// whole stderr.
fn ready_and_stderr(command: &mut Command) -> (serde_json::Value, String) {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_owned();
    drop(Server { child, url });
    (ready, reader.join().unwrap())
}

/// S1: each open range (`0.0.0.0/0`, `::/0`) gets one warning, and the warning says that each client can send a token
/// over plain HTTP.
#[test]
fn an_open_trusted_proxy_range_warns_about_plain_http() {
    let data = private_dir();
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.args(["--trusted-proxy", "0.0.0.0/0", "--trusted-proxy", "::/0"]);
    let (_, stderr) = ready_and_stderr(&mut command);
    let warnings: Vec<&str> = stderr.lines().filter(|line| line.contains(OPEN_RANGE)).collect();
    assert_eq!(warnings.len(), 2, "{stderr}");
    assert!(warnings.iter().all(|line| line.contains(PLAIN_HTTP)), "{warnings:?}");
}

/// S2: the twin: the range of a proxy gets no warning. The listener is a loopback address, on which ruling 11 (no
/// start-time check) depends.
#[test]
fn the_range_of_a_proxy_gets_no_warning_and_serve_listens_on_loopback() {
    let data = private_dir();
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.args(["--trusted-proxy", "10.0.0.0/8"]);
    let (ready, stderr) = ready_and_stderr(&mut command);
    assert!(!stderr.contains(OPEN_RANGE), "{stderr}");
    assert!(ready["url"].as_str().unwrap().starts_with("http://127.0.0.1:"), "{ready}");
}
```

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase --lib http::tests` and `cargo test -p ferrobase --test serve_plain_http`
Expected: FAIL on assertions: W1 gets `(426, "")` for the first peer, not `(403, "insecure_transport")`; S1 finds two warnings with no `send a token over plain HTTP`. S2 passes (it is the twin).

- [ ] **Step 4: Write the handler, the warning and the help**

`crates/ferrobase/src/http.rs` (all but the tests):

```rust
//! The HTTP side: the sync router at `/ws`, the API of auth below `/api/` (each other `/api/` path is 404 JSON), the
//! over-the-air updates below `/ota/v1`, and the static files of the web app for every other path.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::{HeaderMap, Method, Uri, header::ORIGIN},
    response::Response,
    routing::get,
};
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport, guard::INSECURE_TRANSPORT};
use ferrobase_sync::server::{Hub, upgrade_on};

use crate::ota::OtaService;
use crate::static_files::Site;

/// The router: `/ws` for the sync protocol (behind `plain_http`), `api` below `/api/` (the router of
/// [`ferrobase_auth::http::api`], before the static site; it holds the one `/api/{*rest}` route that answers 404 JSON),
/// `routes` for `/api/app` (`routes_http`), `ota` (when the server serves updates: final review of 5c, S10) for `/ota/v1`
/// and each path below it (the raw path, with no percent-decoding: the prefix is reserved), and the files of `site` that
/// serve now for every other request. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the auth guard,
/// the rule of `/ws` and the throttle of routes read the peer address.
pub fn app_router(hub: Arc<Hub>, plain_http: PlainHttpPeers, api: Router, routes: Router, site: Arc<Site>, ota: Option<Arc<OtaService>>) -> Router {
    sync_router(hub, plain_http).merge(api).merge(routes).fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        // The files of one build answer the whole request, also when a reload replaces them meanwhile.
        let files = site.current();
        let ota = ota.clone();
        async move {
            match ota {
                Some(ota) if OtaService::handles(uri.path()) => ota.respond(&method, uri.path(), &headers).await,
                _ => files.respond(&method, uri.path(), &headers).await,
            }
        }
    })
}

/// `/ws`: the sync socket of `hub`. Each socket sends a token in its `hello`, so over plain HTTP an upgrade needs a peer
/// that `plain_http` allows, as a bearer does; the refusal comes before the hub reads anything or counts a place.
fn sync_router(hub: Arc<Hub>, plain_http: PlainHttpPeers) -> Router {
    let plain_http = Arc::new(plain_http);
    Router::new().route(
        "/ws",
        get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request| {
            let (hub, plain_http) = (hub.clone(), plain_http.clone());
            async move { sync_upgrade(hub, &plain_http, peer, request).await }
        }),
    )
}

async fn sync_upgrade(hub: Arc<Hub>, plain_http: &PlainHttpPeers, peer: SocketAddr, request: Request) -> Response {
    let tls = request.extensions().get::<TlsTransport>().is_some();
    if !plain_http.allows(peer.ip(), tls, request.headers().contains_key(ORIGIN)) {
        return crate::routes_http::refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    upgrade_on(hub, request).await
}
```

(`get` keeps the methods of the old `router(hub)`: `GET`, and `HEAD` through axum; each other method is axum's 405, as before, fact F8.)

In `crates/ferrobase/src/lib.rs:502-508`, the warning becomes:

```rust
    for range in auth_settings.open_trusted_proxies() {
        tracing::warn!(
            %range,
            "the trusted proxy range holds each address: each client can set its own address with X-Forwarded-For and \
             send a token over plain HTTP; give the range of the proxy only"
        );
    }
```

In `crates/ferrobase/src/main.rs:162`, the help becomes:

```rust
        /// A proxy whose X-Forwarded-For the server reads, and that may send a session over plain HTTP (it ends TLS in
        /// front of the server), as a CIDR range (10.0.0.0/8). Any number of times.
```

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase --lib http::tests` and `cargo test -p ferrobase --test serve_plain_http --test serve --test dev_socket`
Expected: PASS. (`serve` holds the sync socket of a loopback client through the new handler; `dev_socket` holds the unchanged `/ws` of `dev`.)

- [ ] **Step 6: The documents**

In `README.md`, add at the end of the section "## Auth" (after the `auth-commands` code block, before "## Configuration"):

```markdown
### Behind a reverse proxy

`serve` listens on `127.0.0.1` only. Put a reverse proxy on the same host in front of it, and let the proxy end TLS. Set the public URL to the `https` origin of the proxy.

Over plain HTTP, `serve` takes a session only from this host or from a trusted proxy. This rule applies to each request to `/api/auth` (a sign-in gives a token), to each request with an `Authorization` header to `/api/app` and `/api/files`, and to each upgrade of `/ws`. Any other peer gets `403 insecure_transport`. A request that comes in over TLS is not limited. The rule reads the address of the connection, never `X-Forwarded-For` and never `Origin`.

- A proxy on the same host connects from a loopback address. It needs no flag.
- A proxy on another address needs `--trusted-proxy <CIDR>` (or `http.trustedProxy`; the env name is `FERROBASE_HTTP_TRUSTED_PROXY`). Give the range of the proxy only, such as `10.0.0.5/32`. The server also reads `X-Forwarded-For` from this proxy to find the client address.
- A range that holds each address (`0.0.0.0/0`, `::/0`) lets each client set its own address and send a token over plain HTTP. The start logs a warning for it.
- The proxy must redirect plain HTTP to HTTPS on its front side. The server cannot see how a client reached the proxy.

`ferrobase dev` keeps its own rule (see "Develop: `ferrobase dev`").
```

In `docs/specs/2026-12-10-auth-1c-design.md`, section 4, append to the bullet of `--trusted-proxy` (line 61): ` Over plain HTTP, each request to \`/api/auth\`, each request with a bearer to the routes and the files, and each upgrade of \`/ws\` must come from a loopback peer or from a peer in a trusted range; any other peer gets 403 \`insecure_transport\`. The rule reads the socket peer and the transport of the connection, never \`X-Forwarded-For\`; a request over TLS is not limited (plan 2026-12-14, plain HTTP rule).` In section 32, add the last row of the table:

```markdown
| Plan of 2026-12-14 (plain HTTP rule) | `serve` takes a session over plain HTTP only from loopback or a trusted proxy (`http.trustedProxy`); `PlainHttpPeers::Any` is removed and each router refuses by default; the rule covers `/api/auth`, a bearer on the routes and the files (also next to a signed URL), and `/ws` | 4, 11 |
```

In `docs/specs/2026-12-12-services-1e-design.md`, section 11.2, add after the bullet "With `tls.mode` on, answers get `Strict-Transport-Security`…":

```markdown
- Each request that a TLS listener serves carries the `TlsTransport` marker of `ferrobase-auth`: the plain HTTP rule of `serve` (plan 2026-12-14) passes such a request from each peer.
- A plain HTTP listener of `serve` on an address that is not loopback (`tls.httpPort`) applies the plain HTTP rule: a request with a bearer, each request to `/api/auth` and each upgrade of `/ws` from a peer that is not loopback and not in `http.trustedProxy` gets 403 `insecure_transport`, never a redirect.
```

- [ ] **Step 7: Run the README test**

Run: `cargo test -p ferrobase --test readme`
Expected: PASS.

- [ ] **Step 8: The last commands**

Run the fmt and the three clippy commands of the Global Constraints.

- [ ] **Step 9: Commit**

```bash
git add crates/ferrobase/src/http.rs crates/ferrobase/src/lib.rs crates/ferrobase/src/main.rs \
    crates/ferrobase/tests/serve_plain_http.rs README.md docs/specs/2026-12-10-auth-1c-design.md \
    docs/specs/2026-12-12-services-1e-design.md
git commit -m "serve: the sync socket takes the plain HTTP rule; document the rule behind a proxy"
```

The commit body lists: the `/ws` refusal before the hub, browser and native, IPv4 in IPv6 form (W1); the open range warning (S1); the loopback listener (S2).

---

## After the last task

The controller runs the full suites on the Linux machine (fact F15 means no full-suite test reaches `serve` from a peer that is not loopback; the routers' tests above are the proof of the rule).

## Open risks

1. No test can see the wiring of `serve` (the four `with_plain_http`/`app_router` arguments in `lib.rs`): `serve` has only a loopback listener (fact F15). The reviewer of Task 1 and Task 3 reads the four call sites. 1e-8 must add a test through its first listener that is not loopback.
2. The rule has no effect on a real deployment until a listener of `serve` binds an address that is not loopback (1e-8). Until then it is a guard for the future, not a change that an operator sees.
3. An open trusted range opens the rule with only a warning (ruling 12).

## Self-review record

- Brief coverage: bearer on `/api/auth` and the routes (Task 1), the files and a signed URL (Task 2), the sync socket (Task 3), cookies (ruling 5), sign-in and other token answers (ruling 1), the peer behind a proxy (ruling 6, test P3), `dev` unchanged (ruling 10; `dev_auth`, `files_serve`, `dev_socket` in the runs), the start-time check (ruling 11, test S2), the open range (ruling 12, tests P6 and S1), TLS (ruling 7, tests P4 and W1), the tests that named `Any` (fact F18: `plain_http_native.rs`, `routes_auth.rs`, `files_upload.rs`, all in Task 1), the README and the 1c spec note (Task 3).
- Placeholder scan: none.
- Names: `LoopbackAndProxies`, `loopback_only`, `is_trusted`, `app_router(hub, plain_http, …)` are the same in each task.
- Review Focus: each line has its test in its task.
