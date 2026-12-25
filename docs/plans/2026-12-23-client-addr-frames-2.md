# Frame policy of a page and package connect-src (TinyCld G11, G73) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package registers `pages.frameAncestors(pattern, fn)`; for each page document whose path matches, `serve` calls the function and replaces only the `frame-ancestors` directive of the page policy (`*`, a checked origin list, or `'none'`), and fails closed on every error. A manifest can add origins to `connect-src` of the app HTML (`csp.connectSrc`).

**Architecture:** The JS half registers a new kind `frameAncestors` and Rust checks it into ONE route table of page patterns across all packages (`Registrations::frames`). The pool runs the function as a route-class call with no caller and full authority (`RouteChannels::for_listener(None)`), parses the answer with a strict origin parser (`ferrobase_js::pages`), and gives a `FrameAncestors` value. The fallback of `app_router` goes through `page_frames::WebPages`: only the SPA branch of `StaticSite::respond_with` asks for a policy, the request counts once in class R by the client address of PR 1, and `framed_headers` rewrites the base headers. The manifest field is validated by the same origin parser and joins `connect-src` in `load_build`.

**Tech Stack:** Rust (edition 2024, axum, rquickjs), JavaScript (the runtime files of `ferrobase-js`), TypeScript (`client/`, the example app), Playwright (`e2e/`).

**Spec:** `docs/plans/2026-12-23-client-addr-frames-design.md`, section "PR 2 — G11 + G73" (F1-F8) and "Security checklist". PR 1 (R1-R11) is `docs/plans/2026-12-23-client-addr-frames-1.md`.

**Base:** a new branch `client-addr-frames-2` from `origin/main` AFTER PR 1 merged. Line numbers below are from be0acf759 (the branch `client-addr-frames` with all of PR 1); a squash merge keeps them, but find each place by its name.

## Coordinator additions (2026-12-23)

- **Controller rulings after the PR 2 fact pass (binding):**
  - C1 (DoS): frame calls get their own cap: `WebPages` holds a `tokio::sync::Semaphore` of 4 permits (a field of the instance, not process-wide). A page load that gets no permit at once gives `'none'` + DENY and calls no function. Test (Task 5): `a_frame_call_past_the_cap_gives_none_and_calls_no_function` (hold 4 permits, load the page, assert 'none' and that the function ran 0 more times). Mutation: remove the cap check → red.
  - C2 (stored rows): `CompiledManifest.csp` and `RawManifest.csp` take `#[serde(default)]` (an empty list = no extra origin). This overrides the "required key" part of ruling 11: an empty default is the correct meaning, and an old stored row must not stop the server. Test: a stored manifest JSON with no `csp` key reads as an empty list.
  - C3 (client-side navigation in a frame): the server cannot see it. Docs (Task 9) say: a page that allows a frame must not link into the rest of the app and must not offer sign-in; the frame policy holds only for the document that the server sent. Reported to TinyCld.
  - C4 (example): the e2e example posts its submit message to the parent's origin (from `document.referrer`), never to `'*'`; with no referrer it posts nothing.
  - C5: `http://` origins stay allowed (local development); docs say to list `https://` origins in production. X-Frame-Options is removed only when a frame is allowed (TinyCld: no contradicting XFO).
- A test that every non-frame directive of the CSP is byte-equal with and without a frame function registered (same page, same build). **Assigned:** Task 5, `page_frames::every_other_directive_is_byte_equal_with_and_without_a_frame_function` (two serves of one app source that differ only in the `pages.frameAncestors` line); its unit twin is Task 4 `framed_headers_replace_only_frame_ancestors`.
- A test that a frame function cannot affect any other path (other pages, sub-paths, exact files, assets, /api keep 'none' + DENY and the base policy) even when it answers 'any' for every input. **Assigned:** Task 5, `page_frames::a_function_that_answers_any_for_each_input_changes_no_other_path`.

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
- Node: no bare `npx`. Run `source ~/.nvm/nvm.sh && nvm use 26 && <cmd>`; in `client/`, `e2e/` or `example/`, first `pnpm install --frozen-lockfile`, then `pnpm exec …` or `pnpm <script>`.
- Every cargo command carries this env in the same command line (written `<CARGO_ENV>` below; type it out in full each time):
  `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-client-addr-frames/target CARGO_BUILD_JOBS=6 FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1`
- Locally run only the task's own tests, `cargo fmt --all --check`, and `cargo clippy -p <changed crate> --all-targets -- -D warnings` for each changed crate. When a shared type changes (marked in the task), run `cargo clippy --workspace --all-targets -- -D warnings`. CI runs the full suite.
- Each task has a mutation step: break the new code as named, see the named test go red, restore, see it green.
- Test files: the integration binaries are `--test integration` in `ferrobase`, `ferrobase-js`, `ferrobase-packages`, `ferrobase-auth`; a test is `<file module>::<test name>`. A new test file is added as `mod <name>;` to that crate's `tests/main.rs` (alphabetical place). Example: `<CARGO_ENV> cargo test -p ferrobase --test integration page_frames::an_open_form_may_be_framed_by_any_origin -- --exact`. `cargo test` takes one name filter before `--`; two or more filters go after it (`… --test integration -- pages_call:: route_table::`).
- Error text and docs follow the house style (ASD-STE100 Simplified Technical English).

## Interface this plan consumes (PR 1, merged)

In `crates/ferrobase/src/routes_http.rs`:
- `RouteCaller::client_address(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr`
- `RouteCaller::admit(&self, client: IpAddr) -> Result<(), CallerRefusal>`
- `pub(crate) fn request_client(caller: &dyn RouteCaller, headers: &HeaderMap, peer: IpAddr) -> IpAddr` — the one place that reads `X-Forwarded-For`.
- `pub(crate) fn admit_request(caller: &dyn RouteCaller, plain_http: &PlainHttpPeers, headers: &HeaderMap, extensions: &axum::http::Extensions, peer: IpAddr) -> Result<IpAddr, Box<Response>>` (not used here: see ruling 3).
- `pub(crate) fn client_of(ip: IpAddr) -> ClientAddress` (not used here).
- `pub(crate) fn RouteService::request_id(&self, route: &str) -> String`; the fields `pool` (`Box<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>`), `caller` (`Arc<dyn RouteCaller>`), `settings` (`RouteSettings`, with `limits: RouteLimits`) and `origin` of `RouteService` are `pub`.
- `http::app_router(sync: SyncSocket, plain_http: PlainHttpPeers, api: Router, routes: Router, site: Arc<Site>, ota: Option<Arc<OtaService>>, rust: TopLevel)` has 7 parameters; its first is PR 1's `SyncSocket { hub, caller }` (PR 1 ruling 8).

## Rulings of this plan (where the design leaves a mechanic open, or the code needs a change)

1. **`WebPages` replaces the `site` parameter of `app_router`.** An 8th parameter trips clippy `too_many_arguments`. `#[derive(Clone)] pub struct WebPages { pub site: Arc<Site>, pub frames: Option<Arc<RouteService>> }` in a new `crates/ferrobase/src/page_frames.rs` (`pub mod page_frames` in `lib.rs`); `Clone`, because the fallback closure of `app_router` moves a clone into each request's `async move`. `instance.rs` builds the `RouteService` at :422-433 and moves it into `routes_http::router(Arc::new(route_service))` at :438: make the `Arc` first, keep a clone, and pass it as `frames` at the `app_router` call (:499). Tests (`http.rs:154`, `tls_service.rs:349`) pass `frames: None`.
2. **The frame call has the limits of a route call, bounded:** `call = min(2 s, RouteSettings.limits.call)`, `wait = min(1 s, RouteSettings.limits.wait)` (`page_frames::FRAME_CALL_LIMIT`, `FRAME_PLACE_WAIT`). "The pool call limit" of F2 is the route call limit, because the call takes a route place.
3. **Class R: `caller.admit(request_client(…))`, not `admit_request`.** `admit_request` also refuses a bearer over plain HTTP, which means nothing for a page document. The count happens only when a pattern matches (an ordinary page is not counted, as today). A refused count (429) does not answer 429: the page is served with `'none'` + DENY and the function is not called (fail closed; a page load never fails because of the frame policy).
4. **One table of page patterns for all packages.** `Registrations.frames: RouteTable` (method `Get` for each entry, `public: true`, `stream: false`). A conflict in the trie (same shape, whatever the names), in one package or across packages, refuses the load with code `registration` and the message `frame_conflict: /p/forms/:token (package forms) and /p/forms/:id (package crm)`. `RouteTable` gets `pub(crate) fn insert_or_held(&mut self, entry: RouteEntry) -> Result<(), RouteEntry>` (the held entry on a conflict); `insert` calls it and keeps its `route_conflict` text.
5. **Reserved first segments** (`api`, `ws`, `ota`, `assets`, `_test`) are compared ASCII case-insensitively against a literal first segment. A `:name` first segment is allowed: `/api` and `/ws` never reach the fallback, `/assets/…` is never a page request (`is_page_request`, `static_files.rs:587-590`), and `/ota/…` reaches the fallback only on a server that serves no updates (`ota` is `None`, `http.rs:74-78`), where it is an ordinary SPA page: a `/:a/:b` pattern can then match `/ota/v1`, which changes one header of the SPA page and nothing of OTA.
6. **The origin parser** is `ferrobase_js::pages::web_origin(text, schemes) -> Option<String>`, shared by F3 (`http`, `https`) and F8 (`https`, `wss`, `http`, `ws`): at most `MAX_ORIGIN_BYTES = 300` bytes; `scheme://host[:port]` with an optional lone trailing `/` that is dropped; scheme and host compared and written in lowercase; host is 1-253 bytes of dot-separated labels of 1-63 `[a-z0-9-]` that do not start or end with `-` (so IPv4 passes; an IPv6 literal is refused, because a CSP host-source cannot hold one); port is 1-5 digits, no leading `0`, 1-65535; any other byte (`*`, `@`, `/`, `?`, `#`, `\`, space, control) refuses.
7. **The answer:** `'any'` → `FrameAncestors::Any` (`*`); `'none'` or `[]` → `FrameAncestors::None`; an array of 1-32 texts, each `web_origin(…, ["http","https"])`, duplicates removed after lowercase (first place kept) → `FrameAncestors::Origins`. Any other JSON, more than 32 entries, an answer over `MAX_FRAME_ANSWER_BYTES = 16384` bytes, or one bad entry → `None` with the warn event `frame_ancestors_failed`.
8. **The JS call:** `fn({ params, path }, ctx)` with `ctx = { params, admin: { db } }` (frozen `admin`). `path` is the raw request path (percent forms kept, no query); `params` are decoded (`RouteTable::find`). The module `db` throws in it (`checkScope` gets the kind `frameAncestors`). `kv` works (view `ctx`), as in a route.
9. **Headers:** `framed_headers(base, policy)` rewrites the `Content-Security-Policy` value by replacing the one `; `-separated part that starts with `frame-ancestors ` and leaves every other byte; it removes `X-Frame-Options` only when the policy allows a frame. A base with no such part (an empty `html_headers`), or a value that is not a header value, gives the base unchanged (fail closed). A 304 carries the new headers too (`send` adds the extra headers to a 304, `static_files.rs:475-479`), so a list change shows at the next revalidation.
10. **Dev:** `ferrobase dev` calls no frame function and its HTML stays as it is (no CSP). An iframe navigation from another site sends `Sec-Fetch-Site: cross-site`, which the dev guard refuses with 403 (`dev/guard.rs:131-139`), and each dev answer has `Cross-Origin-Resource-Policy: same-origin` (`guard.rs:152`). A test of a frame from another origin runs against `ferrobase serve` or `ferrobase test-server` (which is `serve`, `test_server.rs:1-6`), with or without `--prebuilt`. Documented.
11. **`csp` is a required key of `CompiledManifest`**, written after `capabilities` as `"csp":{"connectSrc":[…]}`. No `#[serde(default)]`: the server is not live, so a manifest row that an older binary wrote is not read through a shim (cost: a dev data directory with such a row needs its package rows written again by a start, which `record_packages` does). A Rust package has no `csp` (`compile_rust` gives the empty list).
12. **connect-src order:** the base sources (`'self'`, the ws origin), then the sources of `http.csp`, then the origins of each package in the order of `app.packages`; each source once. `html_headers` gets the new parameter `package_connect: &[String]`; `load_build` collects them from `app.packages[i].manifest.csp.connect_src` before `spawn_blocking`.
13. **The e2e app uses `kv`, the Rust fixture uses a table.** A new collection in the example would need a new migration of `notes`, which the pinned migration lists break (`tests/serve.rs:485`, `tests/core.rs:446`, `tests/migration_pins.rs:27`, `tests/migrate.rs:85`). So the example's frame function reads `kv` (`embed:<token>`), and the Rust fixture package `forms` reads its table `forms/forms` through `ctx.admin.db` (the design's test).
14. **`pages` in `server.d.ts` lands with the API (Task 2)**, because the example server code of Task 8 imports it. **`ManifestDefinition.csp` lands with the field (Task 6)**: `client/src/manifest.ts` says "The server refuses a field that is not here", so the type and `RawManifest` change in one commit. The last task writes the docs only.
15. **F6 (cookies)** is pinned by the existing tests `csrf::refresh_cookie_attributes` (`crates/ferrobase-auth/tests/csrf.rs:69`, `SameSite=Strict`) and `oauth_flow::request_to_provider_form` (`oauth_flow.rs:293`, `SameSite=Lax`), with a mutation check, and by the e2e (the frame's request has no refresh cookie).

## Review Focus

1. A request path with percent forms, a trailing `/` or a dot segment (`/p/forms/a%2Fb`, `/p/forms/x/`, `/p/forms/../a`): the match uses `RouteTable::find` (a decoded `/` is `BadPath` → no call, base headers; a trailing `/` matches) — Task 5 `a_path_that_does_not_decode_to_a_page_pattern_keeps_none`.
2. A conditional request (`If-None-Match`) of a framed page: the 304 carries the policy of now, so a removed origin stops at the next revalidation — Task 5 `a_304_of_a_framed_page_carries_the_policy_of_now`.
3. A `HEAD` of a framed page: the same headers as `GET`, one call — Task 4 `head_of_a_page_asks_for_the_policy_like_get`.
4. A swap of server code between the match and the place: the call never runs another function (fail closed) — Task 3 `a_swap_between_the_match_and_the_place_never_runs_another_frame_function`.
5. Mixed-case and duplicate origins (`HTTPS://A.Example`, `https://a.example/`): one lowercase source — Task 1 `an_answer_is_written_lowercase_with_no_duplicates`, Task 5 `listed_origins_are_the_only_frame_ancestors`.

## Security checklist (from the design; every brief carries it, every review checks it)

1. Trust: the client address comes only from `client_address` with the configured trusted proxies; an `X-Forwarded-For` from an untrusted peer has no effect (test with a spoofed header). One computation per request.
2. Scope and authority: `ctx.client` is read-only and frozen; `kv.limit` touches only the calling package's rows; the frame callback's `admin` is full authority but its only effect is one header of one page document.
3. A frame callback cannot weaken another page: matching is per pattern, sub-paths do not match, exact files and assets never call it, other directives never change.
4. Fail closed: every error path of the frame call gives `'none'` + DENY; an invalid origin gives `'none'`.
5. Limits: key bytes, max, window, origin count and length, call time and place wait are bounded; the frame call counts in class R.
6. Races: the counter is one statement under the single writer; tested with parallel hits.
7. Durability: counters survive a restart (a table); ended windows are trimmed.
8. Header injection: an origin is checked by a strict parser before it enters a header value.
9. No new process-wide state; tasks start with ferrobase_spawn helpers; no unwrap/expect on production paths; SQL text is constant.

## Facts checked (2026-12-23 again, branch `client-addr-frames` at be0acf759 = PR 1 complete; PR 2 starts from main after the merge of this code)

- CSP: `html_headers` `crates/ferrobase/src/static_files.rs:167-213` (base list, `frame-ancestors 'none'` last at :189; parts joined with `"; "`; returns CSP, `X-Frame-Options: DENY`, `Referrer-Policy`); its one caller is `load_build` `crates/ferrobase/src/lib.rs:945-962` (`html_headers` :955, `set_html_headers` :956); `load_build` runs at start (`lib.rs:1569,1608`), at a reload (`reload.rs:369,384`) and in a package operation (`operation/live.rs:1563`). `StaticSite::respond` :437-461 (exact entry :449-451, One stub :452-454, SPA fallback :455-459), `extra_headers` :464-466, `send` :469-500 (the extra headers go on the builder at :474-476, before the 304 branch at :477-478). `is_page_request` :587-606. `http.csp` refuses `frame-ancestors` (`FIXED_DIRECTIVES`, `crates/ferrobase-auth/src/settings.rs:86`, check in `parse_csp` :887) and any source with `;`, `,`, `"` or a non-graphic byte (:902).
- HTTP: `app_router` `crates/ferrobase/src/http.rs:59-84` (fallback: OTA, `rust.dispatch`, then `files.respond`); called `instance.rs:499`, `http.rs:154` (test `router()`), `tls_service.rs:349` (test `app()`). `RouteService` `routes_http.rs:372-393`, built `instance.rs:422-433`, moved into `routes_http::router` at :438. `request_client` `routes_http.rs:841`, `admit_request` :853, `RouteCaller` :97-122 (`client_address` :100, `admit` :110). The peer of a fallback request is the `ConnectInfo<SocketAddr>` extension (model: `rust_runtime.rs:397`).
- Registrations: `server_module.js` `register` :231 (13th argument is `path`), `routeRegister` :589, `routesOf` :791, `checkScope` :1637-1646 (the call-kind list at :1642), `makeViews`/`P.adminDb` :1889, `runCall` :2136 (dispatch :2159-2164), `bind` :2236 (export object :2245-2272), `instance.js` (one `export const` per API); `web/route.js` (concatenated into the same module by `web.rs` `SCRIPT`) `callerContext` :79, `clientOf` :90, `runRpc` :99, `runChannelRule` :113, `runRoute` :122. `table.rs`: `RegistrationKind` :45, `of_name` :89, `function_name` :112, `Registration` :185, `Registrations` :247 (literal in `check_with` :335), `check_with` :320, `add` :458-570 (a match on `(kind, &collection, operation, &job)`), `refuse`/`refuse_with` :575-582, `shown` :591, `registration_of` :657 (construction :658), `check_one` :704 (construction :711), `check_route` :943. `engine.rs:765-782` (`canonical`, exhaustive kind match). `runtime.rs:1402-1429` (reads `kind`, `path` with `MAX_ROUTE_PATH_BYTES`). `routes.rs`: `RoutePattern::parse` :94 (segments private; a trailing `/` gives "the path must not have a trailing `/`"), `RouteEntry` :168 (pub fields), `RouteTable::insert` :238, `find` :273, `set_generation` :304 (`pub(crate)`); `pool.rs:616-618` sets the generation of each route table.
- Call model: `Pool::channel_rule` `crates/ferrobase-js/src/channels.rs:306-379` (hold, `is_retired`, `route_place`, drop hold, `TopCall`, `place.run`, `report`); `RouteChannels::for_listener(None)` `route_call.rs:326` (`pub(crate)`, admin true, no caller); `Reported` `route_call.rs:539`, `report` :549 (exhaustive match on `kind`); `route_place` :576 (`wait == 0` is tried before the held-timer branch); `TopTarget` `shared.rs:66-130`, attempt mapping :1389-1450; `CallTarget` `call.rs:33-86`, `parts` :90-105; `Pool::find_route` `pool.rs:1582`, `hold_current` :1599, `RouteHold::registrations` :350 (`pub(crate)`), `is_retired` :1929; `route_span` `trace.rs:42`. No other exhaustive match on `TopTarget`, `CallTarget` or `RegistrationKind` exists (the others use `_`).
- Manifest: `CompiledManifest` `crates/ferrobase-packages/src/manifest.rs:189-224`, `compile_js` :268-313, `RawManifest` :325-342 (`deny_unknown_fields`; an unknown nested key gives `manifest_field` with the path, `serde_error` :386), `check_capabilities` :675-706 (model), `is_host` :638, `MAX_ECHO_CHARS` :321; `compile_rust` `rust.rs:214` (literal :235). Struct literals of `CompiledManifest`: tests `crates/ferrobase-packages/tests/{grants.rs:14, order_property.rs:25, plan.rs:15, set.rs:13, solve.rs:50}` (`plan.rs:37,241` use `..` and need no change); src `crates/ferrobase/src/{backend.rs:2251, types_command.rs:997, operation/npm.rs:487}`; no other (`grep -rn 'peer_sources:' crates --include='*.rs'`). Pinned JSON: `crates/ferrobase-packages/tests/manifest.rs:86` (`the_compiled_form`, the string at :91). Stored rows read as `CompiledManifest`: `grants_command.rs:42`, `config_command.rs:198`, `operation/npm.rs:204`, `operation/steps.rs:409,430`. Client type `client/src/manifest.ts:17-46`.
- Cookies: `__Host-fb_refresh` `SameSite=Strict` (`crates/ferrobase-auth/src/http/session_routes.rs:252,257`); `__Host-fb_oauth` `SameSite=Lax` (`oidc/flow.rs:620`). On web the refresh token is only in that cookie (`client/src/auth/storage.ts:1-3`). Dev: `guard::check` `dev/guard.rs:122-147`, `protect` :152.
- Tests: `crates/ferrobase/tests/static_files.rs` (`PUBLIC` :20, `prebuilt` :38, `Reply` :98 (private fields, private `header`), `request` :114, `get` :142, `navigate` :146, `manifest_of` :150, `directive` :673, `start_prebuilt_args` :683, `html_headers` :703, `example_with_a_second_server_package` :823, model of a fixture package with a migration; a build at start writes its output to `<data>/build`, :634); `crates/ferrobase/tests/common/mod.rs` (`Server { pub child, pub url }` :28, `start_app` :315, `start_app_with` :320, `start_command` :325 pipes stdout only, `example_copy` :343); `crates/ferrobase/tests/routes_auth.rs` (`Scene::build` :67-104, `router(service)` consumes the only `Arc<RouteService>` at :99; class-R model `a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client` :630; fixture `tests/fixtures/routes_auth/packages/demo/server/index.ts`); `crates/ferrobase-js/tests/route_table.rs` (`PRELUDE` :262 is line 1 of each bundle and imports `routes`; `refused` :277, `checked` :286, `a_registration_after_the_load_throws_unavailable_here` :343), `packages_table.rs` (`bundle` :35 of several packages, `check` :83, `refused` :88), `route_calls.rs` (`server_timed` :109, `TestTimer::held`, `with_each_route_place_taken_the_next_route_is_503_server_busy` :664, `a_swap_between_the_match_and_the_place_never_runs_another_route` :894); `e2e/auth.spec.ts:192-250` (cross-site page with `proxy.ts`; `sessionsOf` :121 is a local function, not exported); `e2e/sign-in.ts` (`signIn` :22, `tokenFor` :40); `e2e/start-server.sh` serves `example` with `target/release/ferrobase serve`.
- Docs: `docs/specs/2026-12-10-auth-1c-design.md` "### 11.2 Headers of the web app (D14)" :453; `docs/specs/2026-12-01-build-5a-web-build-design.md:81` ("No `Content-Security-Policy` yet (later part)", stale); `docs/specs/2026-12-14-packages-4-design.md` "### 5.2 Fields" :110; `README.md` "### Behind a reverse proxy" :200, "## Configuration" :220, "## Serve a prebuilt build" :788, "## Packages" :1474, "### The exports of `ferrobase:server`" :4908; `client/README.md` "### Routes" :208; `client/src/server.d.ts` (`declare module 'ferrobase:server'` :17, `Db` :194, `RouteContext` admin :441, `routes` :474, `kv` :681).

---

### Task 1: The origin parser and the frame answer (`ferrobase_js::pages`)

**Files:**
- Create: `crates/ferrobase-js/src/pages.rs`
- Modify: `crates/ferrobase-js/src/lib.rs` (`pub mod pages;`)
- Test: unit tests in `crates/ferrobase-js/src/pages.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces: `pub const MAX_ORIGIN_BYTES: usize = 300;` `pub const MAX_FRAME_ORIGINS: usize = 32;` `pub const MAX_FRAME_ANSWER_BYTES: usize = 16_384;` `pub fn web_origin(text: &str, schemes: &[&str]) -> Option<String>`; `#[derive(Debug, Clone, PartialEq, Eq)] pub enum FrameAncestors { Any, None, Origins(Vec<String>) }` with `pub fn source_list(&self) -> String` (`*`, `'none'`, the origins joined by one space) and `pub fn allows_frame(&self) -> bool` (false only for `None`); `pub fn frame_answer(json: &str) -> Result<FrameAncestors, String>` (the `Err` text is the reason for the log).

- [ ] **Step 1: Add the module with placeholders.** `web_origin` returns `None`; `frame_answer` returns `Ok(FrameAncestors::None)`; `source_list` and `allows_frame` real. Compiles.

- [ ] **Step 2: Write the failing tests.**

```rust
#[test]
fn a_web_origin_is_scheme_host_and_port_in_lowercase() {
    let http = ["http", "https"];
    assert_eq!(web_origin("https://a.example", &http).as_deref(), Some("https://a.example"));
    assert_eq!(web_origin("HTTPS://A.Example:8443/", &http).as_deref(), Some("https://a.example:8443"));
    assert_eq!(web_origin("http://localhost:4200", &http).as_deref(), Some("http://localhost:4200"));
    assert_eq!(web_origin("http://192.0.2.7", &http).as_deref(), Some("http://192.0.2.7"));
    assert_eq!(web_origin("wss://push.a.example", &["https", "wss", "http", "ws"]).as_deref(), Some("wss://push.a.example"));
}

#[test]
fn each_bad_origin_is_refused() {
    let http = ["http", "https"];
    for bad in [
        "https://*.a.example", "https://a.example/path", "https://a.example?x=1", "https://a.example#f", "javascript:x",
        "https://user@a.example", "https://a.example\r\nX-Evil: 1", "https://a.example ", "https://[::1]", "ftp://a.example",
        "wss://a.example", "https://", "https://-a.example", "https://a..example", "https://a.example:0",
        "https://a.example:65536", "https://a.example:080", "https://a.example:", "https://a.example//", "*", "'self'",
    ] {
        assert_eq!(web_origin(bad, &http), None, "{bad:?}");
    }
    let long = format!("https://{}.example", "a".repeat(MAX_ORIGIN_BYTES));
    assert_eq!(web_origin(&long, &http), None);
}

#[test]
fn an_answer_is_any_none_or_a_list() {
    assert_eq!(frame_answer("\"any\""), Ok(FrameAncestors::Any));
    assert_eq!(frame_answer("\"none\""), Ok(FrameAncestors::None));
    assert_eq!(frame_answer("[]"), Ok(FrameAncestors::None));
    assert_eq!(frame_answer("[\"https://a.example\"]"), Ok(FrameAncestors::Origins(vec!["https://a.example".into()])));
    assert_eq!(FrameAncestors::Any.source_list(), "*");
    assert_eq!(FrameAncestors::None.source_list(), "'none'");
}

#[test]
fn an_answer_is_written_lowercase_with_no_duplicates() {
    let answer = frame_answer(r#"["HTTPS://A.Example", "https://a.example/", "http://b.example:8080"]"#).unwrap();
    assert_eq!(answer.source_list(), "https://a.example http://b.example:8080");
}

#[test]
fn a_bad_answer_is_an_error() {
    let many = serde_json::to_string(&(0..33).map(|i| format!("https://h{i}.example")).collect::<Vec<_>>()).unwrap();
    for bad in ["null", "\"*\"", "\"ANY\"", "{\"origins\":[]}", "[1]", "[\"https://a.example\", null]", "[\"https://*.a.example\"]", many.as_str(), "not json"] {
        assert!(frame_answer(bad).is_err(), "{bad}");
    }
    let over = format!("[\"https://a.example\"{}]", " ".repeat(MAX_FRAME_ANSWER_BYTES));
    assert!(frame_answer(&over).is_err());
}
```

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-js --lib pages::tests` → the five tests FAIL on their first assertion (placeholders).

- [ ] **Step 4: Implement** `web_origin` (ruling 6) and `frame_answer` (ruling 7). `frame_answer` checks the byte length first, then parses with `serde_json::from_str::<serde_json::Value>`; it never echoes more than 120 characters of an entry in an `Err` text, with control characters escaped (`crate::error::escape_control`).

- [ ] **Step 5: Run green.** The command of Step 3.

- [ ] **Step 6: Mutation check.** (a) Accept `*` in a host label → `each_bad_origin_is_refused` red. (b) Skip the dedupe → `an_answer_is_written_lowercase_with_no_duplicates` red. (c) Make `[]` an error → `an_answer_is_any_none_or_a_list` red. Restore; green.

- [ ] **Step 7: fmt, clippy, commit.** `<CARGO_ENV> cargo fmt --all --check`; `<CARGO_ENV> cargo clippy -p ferrobase-js --all-targets -- -D warnings`.

```bash
git add crates/ferrobase-js/src/pages.rs crates/ferrobase-js/src/lib.rs
git commit -m "feat: a strict web origin parser and the frame answer of a page"
```

### Task 2: `pages.frameAncestors` registration and the table of page patterns

**Files:**
- Modify: `crates/ferrobase-js/src/server_module.js` (`pagesOf(P)`, `bind` export `pages`), `crates/ferrobase-js/src/instance.js` (`export const pages = api.pages`), `crates/ferrobase-js/src/table.rs` (kind, `Registration.frame`, `Registrations.frames`, `check_frame`, `add` arm), `crates/ferrobase-js/src/routes.rs` (`RoutePattern::has_rest`, `RoutePattern::first_segment`, `RouteTable::insert_or_held`), `crates/ferrobase-js/src/engine.rs:765-782` (`canonical` arm), `crates/ferrobase-js/src/pool.rs:616-618` (generation of `frames`), `client/src/server.d.ts` (ruling 14)
- Test: `crates/ferrobase-js/tests/route_table.rs`, `crates/ferrobase-js/tests/packages_table.rs`

**Interfaces:**
- Produces: `RegistrationKind::FrameAncestors` (`of_name("frameAncestors")`, `function_name() == "pages.frameAncestors"`, canonical text `frameAncestors`); `Registration.frame: Option<RouteEntry>`; `Registrations.frames: RouteTable` (one for all packages); `RoutePattern::has_rest(&self) -> bool`; `RoutePattern::first_segment(&self) -> Option<&str>` (the text of a literal first segment, else `None`); `RouteTable::insert_or_held(&mut self, entry: RouteEntry) -> Result<(), RouteEntry>`; `pub const RESERVED_PAGE_SEGMENTS: [&str; 5] = ["api", "ws", "ota", "assets", "_test"];` in `table.rs`; JS `pages.frameAncestors(pattern, fn)` returns `undefined`; TS:

```ts
export interface FrameRequest { readonly params: Readonly<Record<string, string>>; readonly path: string }
export interface FrameContext { readonly params: Readonly<Record<string, string>>; readonly admin: { readonly db: Db } }
export type FrameAncestorsAnswer = 'any' | 'none' | readonly string[]
export const pages: { frameAncestors(pattern: string, fn: (request: FrameRequest, ctx: FrameContext) => FrameAncestorsAnswer | Promise<FrameAncestorsAnswer>): void }
```

- [ ] **Step 1: Add the kind with a placeholder check.** JS: `pagesOf(P)` = `ObjectFreeze({ frameAncestors(pattern, fn) { register(P, 'frameAncestors', 'pages.frameAncestors', null, null, null, null, fn, null, null, null, null, pattern) } })`; `bind` exports `pages: pagesOf(P)`; `instance.js` exports `pages`. Rust: the kind in `RegistrationKind`, `of_name`, `function_name`, `engine.rs` `canonical`; `Registration.frame: None` at both constructions (:658, :711); `Registrations.frames: RouteTable::default()` in `check_with`. Placeholder: `check_one` returns `checked` with `frame: None` for the kind, and `add` accepts the kind with no insert (an arm `(RegistrationKind::FrameAncestors, ..) => {}`). `pool.rs:616-618` also calls `checked.frames.set_generation(number)`. Add `insert_or_held` (and make `insert` use it), `has_rest`, `first_segment`. `server.d.ts`: the declarations above, with a doc comment (F1, F3, ruling 8). Compiles.

- [ ] **Step 2: Write the failing tests.** In `route_table.rs` (one package, the `notes` of `bundle`; add `RegistrationKind` to its `use ferrobase_js::{…}` list). `bundle` puts `PRELUDE` (`import { routes } from 'ferrobase:server'`) on line 1 of `server/notes.js`, so the code of a test starts on line 2 and must not import `routes` again (a second import of one name is a `SyntaxError`):

```rust
#[test]
fn a_page_pattern_is_registered_in_the_table_of_frames() {
    let table = checked("import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\npages.frameAncestors('/', () => 'none')\n");
    match table.frames.find("GET", "/p/forms/abc") {
        RouteLookup::Found(found) => assert_eq!((found.entry.index, found.params), (0, params(&[("token", "abc")]))),
        other => panic!("{other:?}"),
    }
    assert_eq!(table.frames.find("GET", "/p/forms/abc/x"), RouteLookup::NotFound, "a sub-path never matches");
    assert_eq!(table.all[0].kind, RegistrationKind::FrameAncestors);
}

#[test]
fn two_page_patterns_of_one_shape_refuse_the_bundle() {
    let (message, position) = refused("import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\npages.frameAncestors('/p/forms/:id', () => 'any')\n");
    assert_eq!(message, "frame_conflict: /p/forms/:token (package notes) and /p/forms/:id (package notes)");
    // Line 1 is PRELUDE, line 2 the import of `pages`, line 4 the second registration.
    assert!(position.starts_with("server/notes.js:4:"), "{position}");
}

#[test]
fn a_bad_page_pattern_is_refused() {
    for (code, needle) in [
        ("pages.frameAncestors('/api/x', () => 'any')", "reserved"),
        ("pages.frameAncestors('/WS', () => 'any')", "reserved"),
        ("pages.frameAncestors('/ota/x', () => 'any')", "reserved"),
        ("pages.frameAncestors('/assets/:f', () => 'any')", "reserved"),
        ("pages.frameAncestors('/_test', () => 'any')", "reserved"),
        ("pages.frameAncestors('/p/*rest', () => 'any')", "*name"),
        ("pages.frameAncestors('/p/', () => 'any')", "trailing"),
        ("pages.frameAncestors(42, () => 'any')", "not a text"),
        ("pages.frameAncestors('/p', 'any')", "not a function"),
    ] {
        let (message, _) = refused(&format!("import {{ pages }} from 'ferrobase:server'\n{code}\n"));
        assert!(message.starts_with("pages.frameAncestors") && message.contains(needle), "{code}: {message}");
    }
    // A route of the same shape in `routes` is no conflict: the two tables are apart.
    checked("import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/:x', () => 'any')\nroutes.get('/p/:x', () => new Response())\n");
}

#[test]
fn a_page_pattern_after_the_load_throws_unavailable_here() {
    // As `a_registration_after_the_load_throws_unavailable_here` (:343).
    let (runtime, _) = load("import { pages } from 'ferrobase:server'\nglobalThis.late = pages\n");
    let code = runtime
        .eval_for_tests("try { late.frameAncestors('/late', () => 'any'); 'no error' } catch (error) { `${error.name} ${error.code}` }")
        .unwrap();
    assert_eq!(code, "FerrobaseError unavailable_here");
}
```

In `packages_table.rs` (two packages, `notes` and `crm`, with `access` of both):

```rust
#[test]
fn a_page_pattern_of_two_packages_refuses_the_load() {
    let code = "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\n";
    let other = "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:id', () => 'any')\n";
    let bundle = bundle(&[("notes", code), ("crm", other)], access(&[("notes", peers(&[], &[])), ("crm", peers(&[], &[]))]));
    let (code, message) = refused(check(&bundle, &Catalogue::empty()));
    assert_eq!(code, "registration");
    assert_eq!(message, "frame_conflict: /p/forms/:token (package notes) and /p/forms/:id (package crm)");
}
```

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-js --test integration -- route_table:: packages_table::a_page_pattern` → the new tests FAIL on their assertions (no entry in `frames`; no refusal), except `a_page_pattern_after_the_load_throws_unavailable_here`: it is a pin, green at once, because the real JS `register` of Step 1 already refuses a call after the load (index `-1`).

- [ ] **Step 4: Implement** `check_frame(raw: &RawRegistration, index: usize, function: &str, position: &str) -> Result<RouteEntry, LoadError>` in `table.rs`, in the order: path is a text; `RoutePattern::parse` (message `pages.frameAncestors: the path \`…\` is not valid: <reason>`); no rest (`… a page pattern has no \`*name\` segment`); first segment not reserved (ruling 5; `… the path \`…\` is reserved: its first segment is api, ws, ota, assets or _test`); the function is a function (`… the function of \`<pattern>\` is not a function`). Entry: `RouteEntry { method: RouteMethod::Get, pattern, public: true, stream: false, index }`. `add`: `self.frames.insert_or_held(entry)`; on `Err(held)` refuse with the message of ruling 4 (the package of `held` is `self.all[held.index].package`). Each text of server code in a message goes through `shown`.

- [ ] **Step 5: Run green.** The command of Step 3, plus `route_table::two_routes_of_one_shape_refuse_the_bundle_with_both_patterns` and the load tests that compare raw tables (`<CARGO_ENV> cargo test -p ferrobase-js --test integration -- load:: packages_load::`). Client types: `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm install --frozen-lockfile && pnpm typecheck`.

- [ ] **Step 6: Mutation check.** (a) Drop the reserved check → `a_bad_page_pattern_is_refused` red. (b) Key `frames` by package (a `BTreeMap<PackageName, RouteTable>` lookup in `add`) → `a_page_pattern_of_two_packages_refuses_the_load` red. (c) Accept a rest segment → `a_bad_page_pattern_is_refused` red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared type `Registrations` changed: workspace), commit.** `<CARGO_ENV> cargo clippy --workspace --all-targets -- -D warnings`.

```bash
git add crates/ferrobase-js/src/server_module.js crates/ferrobase-js/src/instance.js crates/ferrobase-js/src/table.rs crates/ferrobase-js/src/routes.rs crates/ferrobase-js/src/engine.rs crates/ferrobase-js/src/pool.rs client/src/server.d.ts crates/ferrobase-js/tests/route_table.rs crates/ferrobase-js/tests/packages_table.rs
git commit -m "feat: pages.frameAncestors registers a page pattern in one table of all packages"
```

### Task 3: The frame call on the pool

**Files:**
- Modify: `crates/ferrobase-js/src/shared.rs` (`TopTarget::FrameAncestors`, attempt arm), `crates/ferrobase-js/src/call.rs` (`CallTarget::FrameAncestors`, `parts` → `("frameAncestors", index)`), `crates/ferrobase-js/src/route_call.rs` (`Reported::FrameAncestors` → event `frame_ancestors_failed`), `crates/ferrobase-js/src/pages.rs` (`Pool::find_frame`, `Pool::frame_ancestors`), `crates/ferrobase-js/src/server_module.js` (`runCall` dispatch, `checkScope` kind list), `crates/ferrobase-js/src/web/route.js` (`runFrameAncestors`), `crates/ferrobase-js/src/lib.rs` (re-export `FrameAncestors`)
- Create: `crates/ferrobase-js/tests/pages_call.rs` (+ `mod pages_call;` in `tests/main.rs`)

**Interfaces:**
- Consumes: Task 1 `frame_answer`, `FrameAncestors`; Task 2 `Registrations.frames`, `Registration.frame`.
- Produces: `pub fn Pool::find_frame(&self, path: &str) -> Option<RouteMatch>` (a `Found` of `frames.find("GET", path)` with `hold` set, as `find_route` (`pool.rs:1582`); `pages.rs` is another module, so it reads the table through `RouteHold::registrations()` (`pool.rs:350`, `pub(crate)`), not the private `hold.generation`); `pub async fn Pool::frame_ancestors(self: &Arc<Self>, matched: RouteMatch, path: &str, request_id: String, limits: RouteLimits) -> FrameAncestors` (never an error: each failure is `FrameAncestors::None` and one warn line `frame_ancestors_failed: …` with the pattern and the reason); `TopTarget::FrameAncestors { entry: RouteEntry }`; `CallTarget::FrameAncestors { index: usize }`.

- [ ] **Step 1: Add the signatures with placeholders.** The variants and their arms (the attempt arm checks `self.generation.registrations.all.get(entry.index).and_then(|r| r.frame.as_ref()) == Some(entry)`, as the `Route` arm at `shared.rs:1399-1405`, else `CallError::UnknownJob(format!("frame ancestors {}", entry.pattern.text()))`); `find_frame` real; `frame_ancestors` placeholder returns `FrameAncestors::None` with no call. Compiles.

- [ ] **Step 2: Write the failing tests** in `pages_call.rs`. Model the server on `route_calls.rs` (`server_timed`, `TestTimer::held()`, the notes schema); the bundle registers `pages.frameAncestors('/p/forms/:token', fn)` where `fn` picks its answer by `params.token`. Helper `policy(server, path) -> FrameAncestors` = `find_frame` then `frame_ancestors(…, RouteLimits { call: 2 s, stream_call: 2 s, wait: 1 s })` under `HANG_GUARD`.
  - `the_function_gets_the_params_and_the_path_and_admin_db` — path `/p/forms/a%2Db`; `fn` returns `[\`https://${request.params.token}.example\`]` only when `request.path === '/p/forms/a%2Db'`, `ctx.params.token === 'a-b'`, `typeof ctx.admin.db.find === 'function'` and `Object.keys(ctx).sort()` is `['admin', 'params']`; else `'none'` → `Origins(["https://a-b.example"])`.
  - `any_none_and_a_list_are_the_answers` → `'any'` → `Any`; `'none'` → `None`; `['HTTPS://A.example']` → `Origins(["https://a.example"])`.
  - `a_throw_a_bad_shape_and_a_bad_origin_give_none_and_a_warn` — tokens `throw`, `shape` (`{origins:[]}`), `undefined` (returns nothing), `bigint` (returns `1n`), `wildcard` (`['https://*.a.example']`), `crlf` (`['https://a.example\r\nX: 1']`) → each `None`; `ferrobase_testlog::capture` has one `warn` line with `frame_ancestors_failed` for each.
  - `admin_db_reads_all_rows_and_the_global_db_throws` — a row inserted by the test (`Server::insert`); `fn` returns `'any'` when `(await ctx.admin.db.find('notes/notes', {})).length === 1`; a second token uses the module `db` → `None`.
  - `kv_works_in_the_function` — `fn` returns `(await kv.get('embed:' + params.token)) ?? 'none'` after the test's `kv.set` through a route of the bundle → `Any` for the set token, `None` for another.
  - `a_slow_function_runs_out_of_time_and_gives_none` — `fn` awaits a promise that never ends; the test advances the `TestTimer` past 2 s → `None` and a warn line.
  - `with_each_route_place_taken_the_answer_is_none` — as `with_each_route_place_taken_the_next_route_is_503_server_busy` (:664), with `wait: Duration::ZERO` → `None` and a warn line `server_busy`.
  - `a_swap_between_the_match_and_the_place_never_runs_another_frame_function` — as `route_calls::a_swap_between_the_match_and_the_place_never_runs_another_route` (:894): match, swap to a bundle whose pattern at the same index answers `'any'` for another pattern, then call → `None`.
  - `a_path_with_no_pattern_finds_none` → `find_frame("/p/other")` is `None`; `find_frame("/p/forms/a%2Fb")` is `None` (a decoded `/`).

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-js --test integration pages_call::` → each test that expects `Any`/`Origins` or a warn line FAILS (the placeholder gives `None` and logs nothing). `a_path_with_no_pattern_finds_none` is a pin, green at once (`find_frame` is real in Step 1).

- [ ] **Step 4: Implement.** `frame_ancestors` follows `Pool::channel_rule` (`channels.rs:306-379`): the package of `matched.entry.index` from the hold's registrations; retired → `None`; `route_place(limits.wait, matched.generation, false)` → `None` (`server_busy`); drop the hold; `TopCall { target: TopTarget::FrameAncestors { entry }, input: json!({"params": params, "path": path}).to_string(), origin: Origin { request_id, caller: None, depth: 0, chain: Vec::new(), mark: None }, limit: limits.call, job: None, route: Some(Arc::new(RouteChannels::for_listener(None))), seq: None, listener: None }`; span `route_span(&package, "FRAME", pattern, &request_id, None, &place)`; `Ok(text)` → `frame_answer(&text)` (an `Err` reason → warn, `None`); `Err(error)` → `report(&error, Reported::FrameAncestors)`, `None`. JS: `runCall` → `if (kind === 'frameAncestors') return runFrameAncestors(entry, context)` with the other dispatches (:2159-2164), after `callKind = kind` (:2151), so `checkScope` sees the kind; `checkScope` adds `callKind === 'frameAncestors'`; `route.js`:

```js
/** The call of `pages.frameAncestors` (F2): `fn({ params, path }, { params, admin })`; the answer goes to Rust as JSON text. */
async function runFrameAncestors(entry, input) {
    const ctx = { params: input.params, admin: ObjectFreeze({ db: entry.P.adminDb }) }
    const value = await entry.run(ObjectFreeze({ __proto__: null, params: input.params, path: input.path }), ctx)
    const result = JSONStringify(value === undefined ? null : value)
    return { __proto__: null, result: result === undefined ? 'null' : result, record: null }
}
```

- [ ] **Step 5: Run green.** The command of Step 3, plus `<CARGO_ENV> cargo test -p ferrobase-js --test integration -- route_calls:: channels:: swap::`.

- [ ] **Step 6: Mutation check.** (a) In the attempt arm, skip the entry compare → `a_swap_between_the_match_and_the_place_never_runs_another_frame_function` red. (b) Return `FrameAncestors::Any` on a call error → `a_throw_a_bad_shape_and_a_bad_origin_give_none_and_a_warn` red. (c) Remove `frameAncestors` from `checkScope` → `admin_db_reads_all_rows_and_the_global_db_throws` red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared types `TopTarget`, `CallTarget`: workspace), commit.**

```bash
git add crates/ferrobase-js/src/shared.rs crates/ferrobase-js/src/call.rs crates/ferrobase-js/src/route_call.rs crates/ferrobase-js/src/pages.rs crates/ferrobase-js/src/server_module.js crates/ferrobase-js/src/web/route.js crates/ferrobase-js/src/lib.rs crates/ferrobase-js/tests/pages_call.rs crates/ferrobase-js/tests/main.rs
git commit -m "feat: the pool calls a frame function as a route call and fails closed"
```

### Task 4: The headers of a framed page and the SPA branch hook (`static_files.rs`)

**Files:**
- Modify: `crates/ferrobase/src/static_files.rs` (`respond_with`, `respond` calls it, `framed_headers`)
- Test: the tests module of `crates/ferrobase/src/static_files.rs` (helper `site` :630)

**Interfaces:**
- Consumes: `ferrobase_js::FrameAncestors` (Task 1/3).
- Produces: `pub async fn StaticSite::respond_with<F, Fut>(&self, method: &Method, url_path: &str, headers: &HeaderMap, page_policy: F) -> Response where F: FnOnce() -> Fut, Fut: Future<Output = Option<FrameAncestors>>` — `page_policy` is called only in the SPA fallback branch (:455-459), at most once; `None` keeps `html_headers`. `respond(…)` = `respond_with(…, || std::future::ready(None))`. `pub(crate) fn framed_headers(base: &[(HeaderName, HeaderValue)], policy: &FrameAncestors) -> Vec<(HeaderName, HeaderValue)>` (ruling 9).

- [ ] **Step 1: Add the signatures with placeholders.** `respond_with` real except that it ignores the policy it gets (serves `html_headers`); `framed_headers` returns `base.to_vec()`. Compiles.

- [ ] **Step 2: Write the failing tests** (tests module; the site of `site(dir, &[("index.html", "<html></html>"), ("about.html", "<p>"), ("assets/a.js", "x")], MEMORY_LIMIT)` with `set_html_headers` of three base headers built by hand: `Content-Security-Policy: default-src 'self'; script-src 'self' 'sha256-x'; frame-ancestors 'none'`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`):
  - `framed_headers_replace_only_frame_ancestors` — for `Any`, `Origins(["https://a.example","http://b.example:8080"])` and `None`: the CSP parts other than `frame-ancestors` are byte-equal to the base parts, in order; `frame-ancestors` is `*` / `https://a.example http://b.example:8080` / `'none'`; `x-frame-options` is absent for the first two and `DENY` for `None`; `referrer-policy` is kept.
  - `framed_headers_of_a_base_with_no_policy_are_the_base` — base `[]` and `Any` → `[]`.
  - `only_the_page_fallback_asks_for_the_policy` — a counter in the closure; `GET /index.html`, `GET /about.html` (exact HTML entries), `GET /assets/a.js`, `GET /assets/x.js` (404), a One stub path (`/assets/a_1_preload.js`), `GET /x.png` (404), `POST /p` (405) → counter 0; `GET /p/forms/a` with `Accept: text/html` → counter 1 and `frame-ancestors *` for a closure that gives `Some(Any)`.
  - `head_of_a_page_asks_for_the_policy_like_get` — `HEAD /p/forms/a` → counter 1, same CSP and no `x-frame-options` as the `GET`, empty body.
  - `a_page_whose_policy_is_none_keeps_the_base_headers` — closure gives `None` (no pattern) and then `Some(FrameAncestors::None)` → both answers have the base CSP and `DENY`.

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase --lib static_files::tests` → the new tests FAIL on their assertions.

- [ ] **Step 4: Implement** `framed_headers` (ruling 9; a failed `HeaderValue::from_str` logs `warn` `frame_ancestors_failed` and gives the base) and the policy in `respond_with`: in the SPA branch, `let policy = page_policy().await;` then `send(index, extra, headers, head)` where `extra` is `&framed_headers(&self.html_headers, &policy)` when `Some`, else `self.extra_headers(index)` (`send(entry, extra, headers, head)`, :469).

- [ ] **Step 5: Run green.** The command of Step 3, plus `<CARGO_ENV> cargo test -p ferrobase --test integration static_files::html_headers -- --exact`.

- [ ] **Step 6: Mutation check.** (a) Call `page_policy` before the exact-entry branch → `only_the_page_fallback_asks_for_the_policy` red. (b) Keep `X-Frame-Options` for `Any` → `framed_headers_replace_only_frame_ancestors` red. (c) Rebuild the whole policy from a fresh list in place of the part replace (drop `script-src` hashes) → `framed_headers_replace_only_frame_ancestors` red. Restore; green.

- [ ] **Step 7: fmt, clippy, commit.**

```bash
git add crates/ferrobase/src/static_files.rs
git commit -m "feat: a page answer can carry its own frame-ancestors; other directives stay byte-equal"
```

### Task 5: `WebPages`: the frame call in `serve`, counted in class R

**Files:**
- Create: `crates/ferrobase/src/page_frames.rs` (`WebPages`, `frame_policy`, `FRAME_CALL_LIMIT`, `FRAME_PLACE_WAIT`)
- Modify: `crates/ferrobase/src/lib.rs` (`pub mod page_frames;`), `crates/ferrobase/src/http.rs` (`app_router` parameter `pages: WebPages` in place of `site`; the fallback clones `pages` into its `async move` and calls `pages.respond(request)` where it called `files.respond(…)` (:80); test `router()` :154), `crates/ferrobase/src/tls_service.rs:349` (test `app()`), `crates/ferrobase/src/instance.rs:422-438,499` (keep `Arc<RouteService>`, pass `WebPages`)
- Create: `crates/ferrobase/tests/page_frames.rs` (+ `mod page_frames;` in `tests/main.rs`), fixture writer in that file
- Modify: `crates/ferrobase/tests/static_files.rs` (make `Reply` with its fields `status`, `headers`, `body` and its method `header`, and `request`, `navigate`, `get`, `directive`, `manifest_of` `pub(crate)`: a sibling module cannot use a private field or method), `crates/ferrobase/tests/routes_auth.rs` (`Scene.service`: make the `Arc<RouteService>` of `Scene::build` (:93-99) first and keep a clone, because `router(service)` consumes it; a helper `headers_with_xff(value: &str) -> HeaderMap`), `crates/ferrobase/tests/fixtures/routes_auth/packages/demo/server/index.ts` (add `pages` to its `import { authorize, can, routes } from 'ferrobase:server'`)

**Interfaces:**
- Consumes: Task 3 `Pool::find_frame`, `Pool::frame_ancestors`; Task 4 `respond_with`; PR 1 `request_client`, `RouteCaller::admit`, `RouteService::request_id`.
- Produces: `#[derive(Clone)] pub struct WebPages { pub site: Arc<Site>, pub frames: Option<Arc<RouteService>> }`; `impl WebPages { pub async fn respond(&self, request: Request) -> Response }`; `pub async fn frame_policy(service: &RouteService, path: &str, headers: &HeaderMap, peer: Option<IpAddr>) -> Option<FrameAncestors>` (`None`: no pool or no pattern matches; `Some(FrameAncestors::None)`: matched, but no peer, a refused count, or a failed call); `pub const FRAME_CALL_LIMIT: Duration = Duration::from_secs(2);` `pub const FRAME_PLACE_WAIT: Duration = Duration::from_secs(1);`.

- [ ] **Step 1: Add the module with a placeholder.** `frame_policy` returns `None`; `WebPages::respond` takes the peer from `request.extensions().get::<ConnectInfo<SocketAddr>>()`, then `site.current().respond_with(method, path, headers, || frame_policy(...))` (no policy when `frames` is `None`). Change `app_router` and its three callers. Compiles.

- [ ] **Step 2: Write the failing tests.** In `page_frames.rs` (integration), the fixture `example_with_forms() -> tempfile::TempDir`, modeled on `static_files::example_with_a_second_server_package` (:823): package `forms` (manifest via `common::manifest::write_manifest(app, "forms", &[])`), `schema.ts` (`import { and, collection, defineSchema, text } from '@ferrobase/client/schema'`) with `forms: collection({ fields: { token: text(), origins: text() }, rules: { read: () => and(), create: () => and(), update: () => and() } })`, `ferrobase migrate generate --package forms --name init`, `ferrobase types`, a public file `public/p/forms/static.html` (`<p>static</p>`), and `packages/forms/server/index.ts` written with `package_server::write_server(app, "forms", "index.ts", code)` (`use crate::server_code::package_server`, as `static_files.rs:5`). The writer is `example_with_forms_code(code: &str) -> tempfile::TempDir`; `example_with_forms()` is `example_with_forms_code(&[FORMS_IMPORTS, FORMS_FRAME, FORMS_ROUTES].concat())`: three `const &str` parts of the code below (the imports with `form` and `fixed`; the `pages.frameAncestors` block; the `routes.post` block), so a test can leave the frame block out (`concat!` takes only literals, not `const` names). The code:

```ts
import { pages, routes } from 'ferrobase:server'
import { eq } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'
const form = fields['forms/forms']
const fixed: Record<string, unknown> = {
    shape: { origins: [] }, wildcard: ['https://*.a.example'], path: ['https://a.example/path'], script: ['javascript:x'],
    crlf: ['https://a.example\r\nX-Evil: 1'], mixed: ['HTTPS://A.Example', 'https://a.example/'],
}
pages.frameAncestors('/p/forms/:token', async ({ params }, ctx) => {
    if (params.token === 'throw') throw new Error('boom')
    if (params.token in fixed) return fixed[params.token] as string[]
    const rows = await ctx.admin.db.find('forms/forms', { where: eq(form.token, params.token) })
    if (rows.length === 0) return 'any'
    return rows[0].origins === null ? 'any' : JSON.parse(rows[0].origins)
})
// The test writes a form, or changes its list (no form of the app writes them).
routes.post('/forms', async (request, ctx) => {
    const { token, origins } = await request.json()
    const rows = await ctx.admin.db.find('forms/forms', { where: eq(form.token, token) })
    const value = origins === null ? null : JSON.stringify(origins)
    if (rows.length === 0) await ctx.admin.db.create('forms/forms', { token, origins: value })
    else await ctx.admin.db.update('forms/forms', rows[0].id, { origins: value })
    return Response.json({ token })
}, { public: true })
```

Start it with `common::start_command(common::serve_command(app.path(), data.path()).stderr(Stdio::piped()))` (a build at start) and drain its stderr at once on a `ferrobase_log::spawn_thread` reader into a `String` (a full pipe holds the server; model `common::guarded_output`, `common/mod.rs:300-312`); a test reads that text after it drops the server. The entry asset of a build at start is `manifest_of(&data.path().join("build")).entry` (model `static_files::a_build_at_start_is_served_by_the_same_handler`, :634); `put_form(server, token, origins: serde_json::Value)` posts to `/api/forms/forms`. Tests (each reads `content-security-policy` and `x-frame-options` of `navigate(&server, path)`; `base_parts(policy)` = the parts other than `frame-ancestors`, compared with those of `navigate(&server, "/a")`):
  - `an_open_form_may_be_framed_by_any_origin` — `put_form("open", null)` → `frame-ancestors *`, no `x-frame-options`, `base_parts` equal.
  - `listed_origins_are_the_only_frame_ancestors` — `put_form("listed", ["https://a.example"])` → `frame-ancestors https://a.example`, no `x-frame-options`; `/p/forms/mixed` → `https://a.example`.
  - `an_unknown_token_is_any_and_the_page_decides` — `/p/forms/nothing-here` → `frame-ancestors *` (the function says `'any'`; the page shows "not available" on its own).
  - `other_pages_keep_none_and_deny` — `/p/forms/open/x`, `/a`, `/`, `/p/forms` → `'none'` + `DENY`.
  - `each_failure_gives_none_and_deny` — tokens `throw`, `shape`, `wildcard`, `path`, `script`, `crlf` → `'none'` + `DENY`, `base_parts` equal; the drained stderr has `frame_ancestors_failed` for each token (read after the drop of the server).
  - `an_exact_file_and_an_asset_never_call_the_function` — `/p/forms/static.html` (an exact HTML file; the function would answer `*` for its token) → `'none'` + `DENY`; the entry asset `/<manifest.entry>` → no CSP and no `x-frame-options`.
  - `a_list_change_shows_at_the_next_load` — `put_form("moved", ["https://a.example"])`, load; `put_form("moved", ["https://b.example"])`, load → `https://b.example`.
  - `a_304_of_a_framed_page_carries_the_policy_of_now` — the `etag` of a load of `/p/forms/moved`, change the list, a request with `If-None-Match` → 304 with the new `frame-ancestors`.
  - `a_path_that_does_not_decode_to_a_page_pattern_keeps_none` — `/p/forms/a%2Fb` → `'none'` + `DENY`; `/p/forms/open/` → `frame-ancestors *`.
  - `every_other_directive_is_byte_equal_with_and_without_a_frame_function` (coordinator addition 1) — two serves: `with` = `example_with_forms()`, `without` = `example_with_forms_code(&[FORMS_IMPORTS, FORMS_ROUTES].concat())` (the same app and client source, so the same `index.html` and script hashes; no frame function). On both: `put_form("open", null)`, `put_form("listed", ["https://a.example"])`. For each path of `/p/forms/open`, `/p/forms/listed`, `/p/forms/throw`, `/p/forms/nothing-here`, `/a`, `/`: the CSP value of `with` with its one `frame-ancestors …` part removed is byte-equal (the whole remaining text, order kept, `"; "` separators kept) to the same text of `without`; `referrer-policy` is equal; `without` always has `frame-ancestors 'none'` and `DENY`.
  - `a_function_that_answers_any_for_each_input_changes_no_other_path` (coordinator addition 2) — `example_with_forms_code("import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\n")`. Positive control: `/p/forms/x` → `frame-ancestors *`, no `x-frame-options`. Then each HTML answer of `/`, `/index.html`, `/a`, `/p`, `/p/forms`, `/p/forms/x/y`, `/p/forms/x/y/z`, `/P/forms/x`, `/p/Forms/x`, `/p/forms/a%2Fb`, `/p/forms/static.html` (an exact file) has the CSP of `/a` byte-equal (`frame-ancestors 'none'`) and `x-frame-options: DENY`, also for `HEAD`; each other answer — the entry asset, `/assets/a_1_preload.js` (a One stub), `/assets/nope.js` (404), `/favicon.ico`, `/p/forms/..` (dot path, 404), `/api/forms/x` and `/api/nothing` (404 JSON) — has no `content-security-policy` and no `x-frame-options`.

  In `routes_auth.rs`: add `pages.frameAncestors('/p/forms/:token', () => 'any')` to the fixture, keep `service: Arc<RouteService>` on `Scene`, then (`loopback` is `IpAddr::V4(Ipv4Addr::LOCALHOST)`; fill N hits with `scene.auth.auth().throttle().check(LimitClass::R, &ThrottleKey::Address(limit_key(ip)))` as the model):
  - `a_framed_page_counts_once_in_class_r_by_the_client_address` (`Scene::start_trusting("127.0.0.1/32")`): fill 2999 hits of `203.0.113.9` (as `a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client`, :630); `frame_policy(&scene.service, "/p/forms/x", &headers_with_xff("203.0.113.9"), Some(loopback))` → `Some(Any)`; again → `Some(FrameAncestors::None)` (refused, no call); with `x-forwarded-for: 203.0.113.10` → `Some(Any)`.
  - `a_page_with_no_pattern_is_not_counted` (`Scene::start_trusting("127.0.0.1/32")`): fill 2999 hits of `203.0.113.11`; `frame_policy(…, "/a", xff 203.0.113.11)` → `None`; then `frame_policy(…, "/p/forms/x", xff 203.0.113.11)` → `Some(Any)` (the 3000th hit is this one).
  - `a_spoofed_forwarded_for_of_an_untrusted_peer_counts_the_peer` (`Scene::start`): fill 2999 hits of `127.0.0.1`; two calls with `x-forwarded-for: 10.9.9.9` from `127.0.0.1` → `Some(Any)`, then `Some(FrameAncestors::None)`.
  - `a_page_with_no_peer_gives_none` → `frame_policy(…, None)` → `Some(FrameAncestors::None)`.

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase --test integration -- page_frames:: routes_auth::a_framed_page routes_auth::a_spoofed_forwarded routes_auth::a_page_with_no_peer routes_auth::a_page_with_no_pattern` → the tests that expect `*`, a list, `Some(…)` or a 304 policy FAIL on their assertions (placeholder `None`). `other_pages_keep_none_and_deny`, `an_exact_file_and_an_asset_never_call_the_function` and `a_path_that_does_not_decode_to_a_page_pattern_keeps_none` (first half) are pins of fail-closed behavior and may pass at once; `a_function_that_answers_any_for_each_input_changes_no_other_path` fails on its positive control, and `every_other_directive_is_byte_equal_with_and_without_a_frame_function` passes at once (nothing changes a policy yet) and must go red in the mutation step.

- [ ] **Step 4: Implement** `frame_policy`: `let pool = (service.pool)()?;` `let matched = pool.find_frame(path)?;` no peer → warn, `Some(None)`; `service.caller.admit(request_client(service.caller.as_ref(), headers, peer))` refused → `Some(None)` (ruling 3); `let limits = RouteLimits { call: FRAME_CALL_LIMIT.min(service.settings.limits.call), stream_call: <same>, wait: FRAME_PLACE_WAIT.min(service.settings.limits.wait) };` → `Some(pool.frame_ancestors(matched, path, service.request_id("frame"), limits).await)`.

- [ ] **Step 5: Run green.** The command of Step 3, plus `<CARGO_ENV> cargo test -p ferrobase --lib -- http::tests tls_service::tests` and `<CARGO_ENV> cargo test -p ferrobase --test integration -- static_files::html_headers routes_auth::`.

- [ ] **Step 6: Mutation check.** (a) Call `admit` with `peer` (no `request_client`) → `a_framed_page_counts_once_in_class_r_by_the_client_address` red. (b) Count before `find_frame` → `a_page_with_no_pattern_is_not_counted` red. (c) Skip `admit` → `a_framed_page_counts_once_in_class_r_by_the_client_address` red. (d) Make `WebPages::respond` ignore `frames` → `an_open_form_may_be_framed_by_any_origin` red. (e) In `framed_headers`, also set `default-src *` → `every_other_directive_is_byte_equal_with_and_without_a_frame_function` red. (f) In `respond_with`, call `page_policy` in the exact-entry branch too → `a_function_that_answers_any_for_each_input_changes_no_other_path` red (`/p/forms/static.html`). (g) Match by prefix: in `frame_policy`, call `find_frame` with only the first three segments of the path → the same test red (`/p/forms/x/y`). Restore; green.

- [ ] **Step 7: fmt, clippy (shared signature `app_router`: workspace), commit.**

```bash
git add crates/ferrobase/src/page_frames.rs crates/ferrobase/src/lib.rs crates/ferrobase/src/http.rs crates/ferrobase/src/tls_service.rs crates/ferrobase/src/instance.rs crates/ferrobase/tests/page_frames.rs crates/ferrobase/tests/main.rs crates/ferrobase/tests/static_files.rs crates/ferrobase/tests/routes_auth.rs crates/ferrobase/tests/fixtures/routes_auth/packages/demo/server/index.ts
git commit -m "feat: serve asks the frame function of a matched page, counted in class R"
```

### Task 6: Manifest `csp.connectSrc` (G73, validation)

**Files:**
- Modify: `crates/ferrobase-packages/src/manifest.rs` (`ManifestCsp`, `RawCsp`, `RawManifest.csp`, `CompiledManifest.csp` after `capabilities`, `check_csp`, `compile_js`), `crates/ferrobase-packages/src/rust.rs:235` (`csp: ManifestCsp::default()`), each `CompiledManifest` literal listed under Facts (src and tests: `csp: ManifestCsp::default()`), `client/src/manifest.ts` (`csp?: { connectSrc?: string[] }` after `capabilities`, with a doc comment; ruling 14)
- Test: `crates/ferrobase-packages/tests/manifest.rs`

**Interfaces:**
- Consumes: Task 1 `ferrobase_js::pages::web_origin`.
- Produces: `#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)] #[serde(rename_all = "camelCase", deny_unknown_fields)] pub struct ManifestCsp { pub connect_src: Vec<String> }` (canonical lowercase origins); `pub const MAX_CONNECT_SRC: usize = 16;`; error code `manifest_csp`, field `csp.connectSrc`.

- [ ] **Step 1: Add the field with a placeholder.** `ManifestCsp`, `RawCsp { #[serde(default)] connect_src: Vec<String> }` (`deny_unknown_fields`), `RawManifest.csp: Option<RawCsp>`; `compile_js` copies the list unchecked. Every literal gets `csp: ManifestCsp::default()`. Update the pinned JSON of `the_compiled_form` (:86, the string at :91) to have `"csp":{"connectSrc":[]}` after `"capabilities":{…}`. Compiles; `the_compiled_form` green.

- [ ] **Step 2: Write the failing test.**

```rust
#[test]
fn csp_connect_src() {
    let csp = |list: Value| with(&[("csp", json!({ "connectSrc": list }))]);
    let compiled = ok(&csp(json!(["https://api.a.example", "WSS://Push.A.example:8443", "http://localhost:4200/"])));
    assert_eq!(compiled.csp.connect_src, ["https://api.a.example", "wss://push.a.example:8443", "http://localhost:4200"]);
    assert_eq!(ok(&base()).csp.connect_src, Vec::<String>::new());
    for bad in ["https://*.a.example", "https://a.example/x", "ftp://a.example", "https://u@a.example", "'self'", "*", "https://[::1]", "https://a.example\n"] {
        let error = refused(&csp(json!([bad])), "manifest_csp");
        assert_eq!(error.field, "csp.connectSrc", "{bad}");
    }
    assert_eq!(refused(&csp(json!(["https://a.example", "HTTPS://A.example"])), "manifest_csp").message, "\"HTTPS://A.example\" is given two times");
    let many: Vec<String> = (0..17).map(|i| format!("https://h{i}.example")).collect();
    assert!(refused(&csp(json!(many)), "manifest_csp").message.contains("more than 16"));
    assert_eq!(refused(&with(&[("csp", json!({ "scriptSrc": [] }))]), "manifest_field").field, "csp.scriptSrc");
}
```

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase-packages --test integration manifest::csp_connect_src -- --exact` → FAIL on the first `assert_eq!` (the raw texts) or the first `refused`.

- [ ] **Step 4: Implement** `check_csp(ctx: &Ctx, raw: RawCsp) -> Checked<ManifestCsp>` on the model of `check_capabilities` (:675): count first (`more than 16 entries`), then each entry `web_origin(entry, &["https", "wss", "http", "ws"])` (`"<clip>" is not an origin: use https, wss, http or ws, a host and an optional port, with no path`), then duplicates of the canonical form (`"<entry as given>" is given two times`).

- [ ] **Step 5: Run green.** `<CARGO_ENV> cargo test -p ferrobase-packages --test integration manifest::` and `<CARGO_ENV> cargo test -p ferrobase-packages --test integration -- grants:: plan:: set:: solve:: order_property::`.

- [ ] **Step 6: Mutation check.** (a) Skip the dedupe → `csp_connect_src` red. (b) Store the raw text, not the canonical one → `csp_connect_src` red. Restore; green.

- [ ] **Step 7: fmt, clippy (shared type `CompiledManifest`: workspace), commit.**

```bash
git add crates/ferrobase-packages/src/manifest.rs crates/ferrobase-packages/src/rust.rs crates/ferrobase-packages/tests/manifest.rs crates/ferrobase-packages/tests/grants.rs crates/ferrobase-packages/tests/order_property.rs crates/ferrobase-packages/tests/plan.rs crates/ferrobase-packages/tests/set.rs crates/ferrobase-packages/tests/solve.rs crates/ferrobase/src/backend.rs crates/ferrobase/src/types_command.rs crates/ferrobase/src/operation/npm.rs client/src/manifest.ts
git commit -m "feat: a manifest can name connect-src origins (csp.connectSrc)"
```

(The list above is every `CompiledManifest` literal at be0acf759; `grep -rn 'peer_sources:' crates --include='*.rs'` again before the commit, and add any new one.) Client type check in Step 5: `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm install --frozen-lockfile && pnpm typecheck`.

### Task 7: The origins of the packages join `connect-src` of the app HTML

**Files:**
- Modify: `crates/ferrobase/src/static_files.rs:167` (`html_headers(settings, script_hashes, package_connect: &[String])`), `crates/ferrobase/src/lib.rs:945-962` (`load_build` collects the origins)
- Test: `crates/ferrobase/tests/static_files.rs`

**Interfaces:**
- Consumes: Task 6 `CompiledManifest.csp.connect_src`.
- Produces: `pub fn html_headers(settings: &AuthSettings, script_hashes: &[String], package_connect: &[String]) -> AuthResult<Vec<(HeaderName, HeaderValue)>>` (ruling 12).

- [ ] **Step 1: Add the parameter with a placeholder.** `html_headers` takes `package_connect` and ignores it; `load_build` collects the list before its `spawn_blocking` (`let package_connect: Vec<String> = app.packages.iter().flat_map(|p| p.manifest.csp.connect_src.iter().cloned()).collect();`, moved into the closure) and passes it; `load_build` (`lib.rs:955`) is the only caller of `html_headers` (the Task 4 tests build their base headers by hand). Compiles.

- [ ] **Step 2: Write the failing test.**

```rust
/// G73 (F8): the origins of `csp.connectSrc` of each installed package join `connect-src`, after `http.csp`, each once.
#[test]
fn the_connect_src_of_the_app_html_has_the_origins_of_the_packages() {
    let app = example_copy();
    let manifest = app.path().join("packages/notes/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let with_csp = text.replacen("capabilities: {", "csp: { connectSrc: ['https://api.a.example', 'https://x.example', 'wss://push.a.example:8443'] },\n    capabilities: {", 1);
    assert_ne!(with_csp, text);
    std::fs::write(&manifest, with_csp).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &["--set", r#"http.csp={"connect-src":["https://x.example"]}"#]);
    let policy = navigate(&server, "/notes").header("content-security-policy").unwrap().to_string();
    assert_eq!(directive(&policy, "connect-src"), ["'self'", "ws://localhost", "https://x.example", "https://api.a.example", "wss://push.a.example:8443"]);
    assert_eq!(directive(&policy, "frame-ancestors"), ["'none'"]);
}
```

- [ ] **Step 3: Run red.** `<CARGO_ENV> cargo test -p ferrobase --test integration static_files::the_connect_src_of_the_app_html_has_the_origins_of_the_packages -- --exact` → FAIL on the `connect-src` assertion.

- [ ] **Step 4: Implement:** after the `http.csp` sources of `connect-src`, push each `package_connect` source that is not in the list yet.

- [ ] **Step 5: Run green.** The command of Step 3, plus `static_files::html_headers` and `<CARGO_ENV> cargo test -p ferrobase --lib static_files::tests`.

- [ ] **Step 6: Mutation check.** (a) Put the package origins before the `http.csp` sources → red. (b) Skip the "not in the list" check → red (`https://x.example` twice). Restore; green.

- [ ] **Step 7: fmt, clippy, commit.**

```bash
git add crates/ferrobase/src/static_files.rs crates/ferrobase/src/lib.rs crates/ferrobase/tests/static_files.rs
git commit -m "feat: connect-src of the app HTML has the origins of the package manifests"
```

### Task 8: The example form page, the cross-origin e2e tests, and the static-file pins (F6, F7)

**Files:**
- Modify: `example/packages/notes/server/index.ts` (frame function), `example/packages/notes/server/routes.ts` (`POST /embeds`), `example/app/_layout.tsx` (open prefix `/p/forms/`)
- Create: `example/app/p/forms/[token].tsx`, `example/public/forms-embed.js`, `e2e/frames.spec.ts`
- Modify: `crates/ferrobase/tests/static_files.rs` (`PUBLIC` gets `("embed.js", b"globalThis.embedded = true\n", "text/javascript; charset=utf-8")`)

**Interfaces:**
- Consumes: Tasks 2-5.
- Produces (example contract, used by the e2e): `POST /api/notes/embeds` (signed in) with `{ token: string, origins: 'any' | string[] }` stores `kv` `embed:<token>`; the frame function answers the stored value, else `'none'`; the page `/p/forms/<token>` shows a form (`testID` `embed-form`, `embed-name`, `embed-submit`), posts `{ type: 'ferrobase-form-height', height: document.documentElement.scrollHeight }` to `window.parent` (target `'*'`) when it shows, and `{ type: 'ferrobase-form-submitted', token }` on submit; `/forms-embed.js` defines `globalThis.ferrobaseEmbed(container: Element, url: string): HTMLIFrameElement` that appends the frame, accepts a message only when `event.origin` is the origin of `url` and `event.source` is the frame's window, sets `frame.style.height` and `frame.dataset.height` from a height message, and dispatches a `CustomEvent('ferrobase-form-submitted', { detail })` on `container`.

- [ ] **Step 1: Write the pin tests first.** In `static_files.rs`:

```rust
/// F7: `serve` sends no `Cross-Origin-Resource-Policy` and no CORS header with a static file, so a page of another site
/// can load a public script with `<script src>`; a `fetch` in CORS mode gets no `Access-Control-Allow-Origin`.
#[test]
fn a_public_script_has_no_corp_and_no_cors_header() {
    let started = start_prebuilt(prebuilt());
    let reply = request(&started.server, "GET", "/embed.js", &[("Origin", "https://other.example"), ("Sec-Fetch-Site", "cross-site")]);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("cross-origin-resource-policy"), None);
    assert_eq!(reply.header("access-control-allow-origin"), None);
}
```

These are pins: they pass at once (no code changes). Run `<CARGO_ENV> cargo test -p ferrobase --test integration static_files::a_public_script_has_no_corp_and_no_cors_header -- --exact` → PASS, and `<CARGO_ENV> cargo test -p ferrobase-auth --test integration -- csrf::refresh_cookie_attributes oauth_flow::request_to_provider_form` → PASS (F6, ruling 15).

- [ ] **Step 2: Mutation check of the pins.** (a) In `static_files::send` add `Cross-Origin-Resource-Policy: same-origin` → `a_public_script_has_no_corp_and_no_cors_header` red. (b) Change `SameSite=Strict` to `Lax` in `session_routes.rs:252` → `csrf::refresh_cookie_attributes` red. Restore; green.

- [ ] **Step 3: Write the failing e2e tests** in `e2e/frames.spec.ts`. The host page is a Playwright route of `http://embed.test/**` and `http://other.test/**` (`context.route(…, (route) => route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>host</title><div id="host"></div>' }))`): another site than `127.0.0.1`, with a fixed origin and no proxy. Sign in as alice (`signIn` of `e2e/sign-in.ts`) on the direct origin in the same context, and create the embed through `fetch('/api/notes/embeds', …)` with her bearer. `sessionsOf` of `auth.spec.ts` (:121) is a local function, not an export, and a spec does not import another spec: write the same helper in `frames.spec.ts` (wait for the `POST /api/auth/refresh` answer of the page and read its `accessToken`), or move `sessionsOf` to `e2e/sign-in.ts` and import it in both specs (then add `e2e/auth.spec.ts` and `e2e/sign-in.ts` to the `git add` line).
  - `a_page_of_another_site_frames_an_allowed_form_sizes_it_and_gets_the_submit`: embed `{ token: <test id>, origins: ['http://embed.test'] }`; open `http://embed.test/`; add `<script src="${direct}/forms-embed.js">` (it loads: F7) and wait for `globalThis.ferrobaseEmbed`; call it with `${direct}/p/forms/<token>`; the navigation response of the frame has `frame-ancestors http://embed.test` and no `x-frame-options`, and its request has no `__Host-fb_refresh` cookie (F6); `frameLocator('iframe').getByTestId('embed-form')` is visible; the frame's `dataset.height` equals its `offsetHeight` and is not `150` (the default); fill `embed-name`, click `embed-submit`; the host receives `ferrobase-form-submitted` with the token (a promise on the container's event, made before the click).
  - `a_page_of_an_unlisted_site_cannot_frame_the_form`: the same embed; open `http://other.test/`, embed the frame; a console message of the host page contains `frame-ancestors`; the child frame's URL starts with `chrome-error://` and `frameLocator('iframe').getByTestId('embed-form')` has count 0.

  Red: the example has no page, no route and no frame function yet. Run (after `<CARGO_ENV> cargo build --release -p ferrobase` and `ln -sfn /Volumes/builds/cargo/ferrobase-client-addr-frames/target/release target/release` when `target/release` is absent): `source ~/.nvm/nvm.sh && nvm use 26 && cd e2e && pnpm install --frozen-lockfile && pnpm exec playwright test frames.spec.ts` → both FAIL (the embed `fetch` gets 404; the frame shows the sign-in page or is blocked by `'none'`).

- [ ] **Step 4: Implement the example.** `routes.post('/embeds', …)` (signed in; zod-free: check `typeof token === 'string'` and `origins === 'any' || Array.isArray(origins)`, else 400 `invalid_embed`) → `kv.set(\`embed:${token}\`, origins)`. In `server/index.ts`: `pages.frameAncestors('/p/forms/:token', async ({ params }) => (await kv.get<'any' | string[]>(\`embed:${params.token}\`)) ?? 'none')`. `_layout.tsx`: `if (OPEN_PATHS.has(pathname) || pathname.startsWith('/p/forms/')) return <Slot />`, with the comment "a form that another site frames runs signed out (no cookie crosses sites)". The page and the script per the contract above.

- [ ] **Step 5: Run green.** The e2e command of Step 3, then the example checks: `source ~/.nvm/nvm.sh && nvm use 26 && cd example && pnpm install --frozen-lockfile && pnpm exec tsc --noEmit -p tsconfig.json`, and `cd e2e && pnpm exec tsc --noEmit -p tsconfig.json`.

- [ ] **Step 6: Mutation check.** (a) Make the frame function of the example answer `'none'` always → `a_page_of_another_site_frames_an_allowed_form_sizes_it_and_gets_the_submit` red. (b) Remove the height handling of `forms-embed.js` → the same test red on the height. (c) Make it answer `'any'` always → `a_page_of_an_unlisted_site_cannot_frame_the_form` red. Restore; green.

- [ ] **Step 7: Commit.**

```bash
git add example/packages/notes/server/index.ts example/packages/notes/server/routes.ts example/app/_layout.tsx example/app/p/forms/[token].tsx example/public/forms-embed.js e2e/frames.spec.ts crates/ferrobase/tests/static_files.rs
git commit -m "test: a form of the example in a frame of another site, and the static file pins"
```

### Task 9: Docs, spec, README and types

**Files:**
- Modify: `docs/specs/2026-12-10-auth-1c-design.md` (11.2 :453), `docs/specs/2026-12-01-build-5a-web-build-design.md:81`, `docs/specs/2026-12-14-packages-4-design.md` (5.2 table :110), `README.md` ("## Configuration" :220, "## Serve a prebuilt build" :788, "## Packages" :1474, "### The exports of `ferrobase:server`" :4908), `client/README.md` (after "### Routes" :208)

- [ ] **Step 1: Write the docs** (ASD-STE100):
  - auth-1c 11.2: a paragraph after the policy: `frame-ancestors` stays `'none'` except for a page that `pages.frameAncestors` matches (F1-F5, rulings 3, 7, 9); `X-Frame-Options` goes only when a frame is allowed; the manifest `csp.connectSrc` adds to `connect-src` after `http.csp` (ruling 12); `http.csp` still cannot change `frame-ancestors`.
  - build-5a:81: replace "No `Content-Security-Policy` yet (later part)" with a pointer to auth-1c 11.2.
  - packages-4 5.2: the row `csp` (`connectSrc`: at most 16 origins, `https`/`wss`/`http`/`ws`, host, optional port, no path; `manifest_csp`). Add `manifest_csp` to the list of public codes (:888).
  - README "## Serve a prebuilt build": a section "### A page in a frame of another site": the registration, the answer, fail closed, no cache (one call per page load, counted in class R), signed out in the frame (F6: `SameSite=Strict`/`Lax`), a public script loads by `<script>` from another site but a CORS `fetch` does not (F7), and `ferrobase dev` refuses a frame from another site (ruling 10: test against `serve` or `test-server`).
  - README "### The exports of `ferrobase:server`": the row `pages`. README "## Packages": the manifest field `csp`.
  - client/README: "### Pages in a frame of another site" with the example of `/p/forms/:token`.

- [ ] **Step 2: Check the types and the docs.** `source ~/.nvm/nvm.sh && nvm use 26 && cd client && pnpm install --frozen-lockfile && pnpm typecheck && pnpm exec vitest run tests/server-types.test.ts`.

- [ ] **Step 3: Commit.**

```bash
git add docs/specs/2026-12-10-auth-1c-design.md docs/specs/2026-12-01-build-5a-web-build-design.md docs/specs/2026-12-14-packages-4-design.md README.md client/README.md
git commit -m "docs: the frame policy of a page and connect-src of a package manifest"
```
