# Services Part 1e-7: Push Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A deployment keeps the push devices of its users in the private auth table `_push_devices` (three routes: register, list own, remove own), and server code sends push notifications with `push.send(...)` to Apple (APNs, HTTP/2, an ES256 provider token) and Google (FCM HTTP v1, an OAuth token from an RS256 grant), or to a capture file by default; a device that the service calls invalid is disabled in the same call.

**Architecture:** A new crate `ferrobase-push` holds the message and its payloads (with the size limits of each service), the APNs client, the FCM client, the capture transport, the fan-out (`Pusher`) and, with the feature `test-support`, a test APNs server (HTTP/2 over TLS) and a test FCM server. It depends on `ferrobase-data` only (the `Clock`). The auth crate holds the table, its trigger and the device functions (the table is private to auth). `ferrobase-js` gets the trait `AppPush` and the side request `push.send` (a counted kind). The binary holds the keys `push.*`, the `PushService` (devices from auth, rate, fan-out, disabling), the routes `/api/push/devices`, the control ops and `ferrobase push`. The client gets `auth.push`.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `reqwest` =0.13.5 with the new feature `http2`, `jsonwebtoken` =12.0.0 (`rust_crypto`; ES256 and RS256), `rsa` 0.10 (in `Cargo.lock` already; PKCS #8 to PKCS #1), `hyper` 1 and `tokio-rustls` (the test APNs server), `axum` (the test FCM server), `tokio`, `zeroize`; the JS of `ferrobase:server`; TypeScript (`client/`).

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 11.1 (binding). An executor also reads sections 2 (the client helper), 3, 5.5 and 5.8 (secrets), 7.1 (the mail transport: the model of capture and send), 8.1 (logs and Sentry), 9.1 (the owned HTTP client), 10.1 (the control ops), 12 (rulings 32 and 33), 13 (item 10: the push device table and its routes, approved and binding) and 14 (`reqwest` with `http2`, `jsonwebtoken`). Facts: `docs/plans/2026-12-14-services-1e-push-facts.md` (cited as "fact F<n>" and "fact B<n>"). The models of form: `docs/plans/2026-12-13-services-1e-email.md` and `docs/plans/2026-12-14-services-1e-backups.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 32 and 33 and spec section 13 item 10 apply; these add the details of the plan.

1. Ruling: a new crate `ferrobase-push` holds `message` (the message, its checks, the APNs body and headers, the FCM message), `secret` (the trait `PushSecret`), `endpoints`, `apns`, `fcm`, `capture`, `pusher` (the fan-out), `deadline`, and with `test-support` `test_server`. Of the workspace it depends on `ferrobase-data` only (`Clock`). `ferrobase-auth` holds `_push_devices` and the device functions; `ferrobase-js` holds `AppPush` and does not depend on the crate; the binary holds the keys, the service, the routes, the ops and the command — the table is private to auth, the transports have fast tests of their own, and the JS crate stays free of HTTP clients of services — one more crate.
2. Ruling: the workspace line of `reqwest` gets `http2` (spec section 14), fetched one time in Task 1 (fact F2). By feature unification every reqwest client of the build would then offer `h2` (fact F4), so the four other owned clients (`ferrobase-s3` `http_client`, `ferrobase-log` `own_transport`, `ferrobase-auth` `ProviderHttp::new`, `ferrobase-js` `Egress::new`) call `.http1_only()`: the feature changes nothing for them. The APNs client calls `.http2_prior_knowledge()` (ALPN `h2` only; APNs needs HTTP/2) and the FCM client keeps `.http1_only()` — a part's protocol does not change as a side effect of another part; a later part turns `h2` on with its own tests — four one-line changes. **The servers stay HTTP/1.1 too (fact B6):** the feature also turns on `hyper/http2` for `axum::serve`, which would serve HTTP/2 with prior knowledge and pass the head limit with the preface. `ferrobase_sync::http1_only` cuts a socket that starts with the preface of HTTP/2; `HeadTimeoutIo` (`serve`, `test-server`) and the `dev` listeners hold it.
3. Ruling: the JWTs are signed by `jsonwebtoken` (workspace, `rust_crypto`, no `use_pem`): the PEM text is read by our own code (the model of `oidc/apple.rs`, fact F8). The APNs key (a `.p8`: PKCS #8 EC P-256) goes to `EncodingKey::from_ec_der`. The FCM key (PKCS #8 RSA in the service account) is converted to PKCS #1 with `rsa` 0.10 (`default-features = false, features = ["std", "encoding"]`; in `Cargo.lock` already, fact F9) and goes to `EncodingKey::from_rsa_der`; a key under 2048 bits is refused. No `a2`, `fcm_v1`, `hyper-rustls`, `openssl` or new crypto crate; `aws-lc-rs` is in the build already through reqwest's `rustls` (fact F3) and gets no new user — spec ruling 32; one signer in the workspace — none known.
4. Ruling: the table, made by `install` with the other private tables of auth (fact F22: they have no migration file): `CREATE TABLE IF NOT EXISTS "_push_devices" ("id" TEXT PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "platform" TEXT NOT NULL CHECK ("platform" IN ('ios', 'android')), "token" TEXT NOT NULL, "bundle" TEXT NOT NULL, "environment" TEXT NOT NULL CHECK ("environment" IN ('production', 'sandbox')), "created_at" INTEGER NOT NULL, "last_seen_at" INTEGER NOT NULL, "disabled_at" INTEGER, "disabled_reason" TEXT) STRICT`, `UNIQUE INDEX "_push_devices_platform_token" ("platform", "token")`, `INDEX "_push_devices_user" ("user")`. It is in `PRIVATE_TABLES`, and the trigger `users_auth_change_delete` deletes its rows. It is not in `WRAPPED` or `KEYED_TABLES`: a token alone lets nobody send a push (the APNs key and the FCM account do) — spec 11.1 and ruling 33 — a stolen database file shows the push tokens of the devices.
5. Ruling: the registration (`POST /api/push/devices`). The body is `{platform, token, bundle, environment}` with no other member. `platform` is `ios` or `android`; `environment` is `production` or `sandbox`, and `android` takes `production` only (FCM has no sandbox); `bundle` is `^[A-Za-z0-9][A-Za-z0-9._-]{0,154}$` and, for `ios` when `push.apns.topic` is set, must equal the topic; an `ios` token is 64 to 200 hex characters (stored in lower case), an `android` token is 1 to 1 024 characters of `[A-Za-z0-9_:-]`. A token that exists for the same user keeps its row (its `bundle`, `environment` and `last_seen_at` are updated, `disabled_at` and `disabled_reason` are cleared); a token that another user has is deleted from that user and made again for the caller with a **new id**, so a device id never changes its owner; a new token gets a ULID. A user has at most `MAX_DEVICES_PER_USER` = 20 rows: the 21st deletes the row of that user with the oldest `last_seen_at` (then the smallest id) in the same transaction. The answer is `200 {device}` with the row and **never the token** — spec 11.1 ("a token moves to the caller when another user had it") — a phone that is reinstalled more than 20 times pushes out its oldest device row.
6. Ruling: the routes. `POST /api/push/devices`, `GET /api/push/devices` (the caller's rows, disabled ones too, by `created_at` then `id`) and `DELETE /api/push/devices/{id}` (the caller's row only; another user's row and an unknown id are both `404 not_found`; `204` on success). Each request: `admit` (class `R` by client address, fact F26), the plain HTTP rule (`403 insecure_transport`, fact F27), a bearer (`401` with none), the scope `read` for `GET` and `write` else (`caller_with`). An impersonation session (`RouteIdentity::mark` is `Some`) may `GET` but not `POST` or `DELETE` (`403 not_allowed`): the actor's phone must never take the target's pushes. `POST` needs `Content-Type: application/json`; its body is at most `DEVICE_BODY_BYTES` = 4 096 bytes and is read within 30 s on the clock (`408 request_timeout` with `Connection: close`). The routes are in `serve`, `test-server` and `dev` — spec 11.1 and section 13 item 10 — none.
7. Ruling: the keys. `push.transport` (`capture`, the default, or `send`), `push.apns.teamId` and `push.apns.keyId` (each `^[A-Z0-9]{10}$`), the secret `push.apns.key` (the PEM text of the `.p8` file), `push.apns.topic` (the bundle id, the form of ruling 5), the secret `push.fcm.serviceAccount` (the JSON text of the service account), and the new key `push.sendsPerMinute` (default 600, 1 to 100 000). Each is a deployment key with no flag; the env names are `FERROBASE_PUSH_*`. `teamId`, `keyId` and `topic` are given all three or none (else the start stops and names the missing key). `dev` and `test-server` always capture and ignore the env names of the section. A refusal names the key, its source and the rule, never the value — spec 11.1 — the new key and the env names are public (see "For the owner").
8. Ruling: APNs. The host is `https://api.push.apple.com` for `production` and `https://api.sandbox.push.apple.com` for `sandbox` (the device's `environment`); the request is `POST /3/device/<token>` over HTTP/2 with `authorization: bearer <provider token>`, `apns-topic: <push.apns.topic>`, `apns-push-type: alert` (or `background`), `apns-priority: 10` (or `5` for `background`), `apns-expiration` (when `ttlSeconds` is given: the clock in seconds plus `ttlSeconds`, or `0` for `0`) and `apns-collapse-id` (when `collapseKey` is given). The provider token is an ES256 JWT (header `alg` ES256, `kid` = `push.apns.keyId`; claims `iss` = `push.apns.teamId`, `iat` = the clock in seconds), kept and made again when it is 50 minutes old on the clock of the database, when the generation of the secret changed, or after a `403 ExpiredProviderToken` (then only when the token is at least 20 minutes old: Apple refuses more frequent renewals), in which case that device is tried one more time. The answer: `200` is sent; `410` is invalid (`unregistered`); `400` with the reason `BadDeviceToken` is invalid (`bad_token`); each other answer is failed with a fixed code (`auth` for 403, `throttled` for 429, `unavailable` for 5xx, `rejected` for each other status) — spec 11.1 ("a provider token … made again each 50 minutes"; "APNs 410 or `BadDeviceToken`") — `DeviceTokenNotForTopic` and `Unregistered` with another status are failures, not disables.
9. Ruling: FCM HTTP v1. The service account JSON must have `type` = `service_account`, `project_id` (`^[a-z][a-z0-9-]{4,28}[a-z0-9]$`: it goes into the URL path), `client_email` (1 to 254 bytes with one `@`, no control character) and `private_key` (PEM of a PKCS #8 RSA key of 2048 bits or more); `token_uri` and each other member are ignored: the token endpoint is fixed. The grant is `POST https://oauth2.googleapis.com/token` with the form `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer&assertion=<RS256 JWT>` (claims `iss` = `client_email`, `scope` = `https://www.googleapis.com/auth/firebase.messaging`, `aud` = `https://oauth2.googleapis.com/token`, `iat`, `exp` = `iat` + 3 600). The access token is kept until 5 minutes before its end (`expires_in` must be 600 to 86 400 s, else `bad_answer`), or until the generation of the secret changes; one refresh runs at a time (a `tokio::sync::Mutex` held across the grant). The send is `POST https://fcm.googleapis.com/v1/projects/<project_id>/messages:send`. `200` is sent; a `404` or `400` whose `error.details[].errorCode` is `UNREGISTERED` is invalid (`unregistered`); a `401` refreshes the token one time and tries the device one more time; each other answer is failed (`auth`, `throttled`, `unavailable`, `rejected`) — spec 11.1 — an `INVALID_ARGUMENT` for a bad token is a failure, not a disable.
10. Ruling: the message (`ferrobase_push::message`). `title` (0 to 256 bytes, no control character), `body` (0 to 2 048 bytes), `data` (at most 64 pairs of text to text; a key is `^[A-Za-z_][A-Za-z0-9_.-]{0,63}$`, not `aps`, `from`, `notification`, `message_type`, `collapse_key`, and does not start with `google` or `gcm` in any case), `badge` (0 to 99 999), `sound` (`^[A-Za-z0-9._-]{1,64}$`), `collapseKey` (1 to 64 bytes of printable ASCII), `ttlSeconds` (0 to 2 419 200). A message with no title, no body, no data and no badge is refused. A message with no title, body, badge or sound is a background push (APNs `content-available: 1`, push type `background`, priority 5; FCM a data message with priority `NORMAL`). The APNs body and the FCM message (the `message` object with the token `""`) must each be at most 4 096 bytes (spec: "APNs 4 KiB, FCM 4 KiB data"); both are checked for each call, whatever the platforms of its devices, so a call that passes today passes tomorrow — Apple's and Google's documented limits — an app that sends larger data sends an id and fetches the rest.
11. Ruling: the capture transport. `<data>/captured-push.jsonl`, made with mode 0600 and `O_NOFOLLOW` (an existing file is set to 0600), one JSON line for each device of each send: `{at, device, user, platform, environment, bundle, payload}` where `payload` is `{headers, body}` for iOS (the APNs headers of ruling 8 but `authorization`, and the APNs body) and the FCM `message` object without `token` for Android. **No line holds the token.** The last `KEPT` = 100 lines are kept in memory in every build (spec 11.1) and read by the op `push.captured`. The open writes one `warn` line. `serve` with `capture` and a public host that is not a loopback host writes one more `warn` at each start. `dev` and `test-server` always capture — spec 11.1 — none.
12. Ruling: the fan-out (`Pusher`). One call sends to at most `MAX_DEVICES_PER_CALL` = 500 devices. At most `PushLimits::in_flight` = 16 device requests run at one time in the process (one semaphore for APNs and FCM). Each device request has a deadline of 10 s on the clock of the database (the FCM grant counts in it); the whole call has a deadline of 60 s: a device that did not end by then is failed (`timeout`). A device of a platform whose service is not set up is failed (`not_configured`). The answer body of a service is read up to 16 KiB. The HTTP clients: `.no_proxy()`, `.redirect(Policy::none())`, connect time-out 10 s, read time-out 30 s (backstops; the deadlines are on the clock), the system roots (`Roots::System`), or only the given roots in tests (`Roots::Only`). An endpoint is `https`, or `http` for a loopback host only — the lessons of 1e-3 to 1e-5 — a slow service makes a call of 500 devices last up to 60 s.
13. Ruling: the endpoints and the roots are a value of the code (`Endpoints::apple_and_google()`), never a key or a flag. Only the tests build other endpoints (the test servers on `127.0.0.1`, the dev CA or an `rcgen` CA as `Roots::Only`). So `serve` can reach no other push host — spec 11.1 — a test of a child `serve` process covers the capture transport only; the send transport is tested in the process (as SMTP TLS in 1e-3).
14. Ruling: server code sends with `push.send(options)`, a side request `push.send` with full authority and a **counted kind** (`SideKind::takes_permit`: it holds one of the 8 in-flight permits of its call from the JS call to its answer, fact F19). It is `unavailable_here` at the load, in a guard, a hook, a migration step and in a transaction (`checkTimers`, `waits_on_a_peer`). The options are `users` (1 to 100 user ids) or `devices` (1 to 500 device ids) — exactly one — and the message fields of ruling 10. The answer is `{sent, failed, disabled}`: `sent + failed + disabled` is the number of devices tried. A device that is disabled, a user that is disabled or does not exist, and an unknown device id add no device and count nothing. The errors: `invalid_request` (a value that a check refuses, the payload over 4 096 bytes), `limit_exceeded` (more than 500 devices, or no in-flight permit), `rate_limited`, `unavailable_here`. `ferrobase-js` defines `trait AppPush`, which the binary implements — spec 11.1 — the API is public (see "For the owner").
15. Ruling: `push.sendsPerMinute` bounds the device notifications of server code of the process in a fixed window of 60 s on the clock of the database (the `RateWindow` of 1e-3, moved to its own module). A call counts its devices before any send, all or none: a call whose devices do not fit in the rest of the window throws `rate_limited` and sends nothing. The op `push.test` counts too — a loop in server code cannot flood the services — an app that sends more sets the key.
16. Ruling: a device that the service calls invalid is disabled in the same call: after the fan-out and before the answer, one write of auth sets `disabled_at` (the clock) and `disabled_reason` (`unregistered` or `bad_token`) for each such row **whose token is still the same and whose `last_seen_at` is not later than the start of the call**, so a re-registration during the send is not undone. A disabled row stays (the app sees it in `GET`) until the app registers the token again or removes it — spec 11.1 ("disabled in the same step") — none.
17. Ruling: the secrets `push.apns.key` and `push.fcm.serviceAccount` are read through `Secrets::get` (env, `.env`, then `_secrets`) by `AuthPushSecret`, on a blocking thread, only when the generation of `Secrets::changes()` differs from the generation of the cached token: a `secret set` through the socket has effect at the next send with no restart, and drops the cached provider token or access token. A missing secret makes each device of its platform fail with `not_configured`; `serve` with `send` writes one `warn` at the start for each platform whose keys are set and whose secret is missing, and one when no service is set up at all — spec 5.5 — none.
18. Ruling: no secret, token or payload leaves the push code. No log line, error, `Debug` text or answer holds an APNs key, a service account, a provider token, an access token, a device token, a URL (it holds the token), a title, a body or a data value. An error of reqwest is never formatted: it maps to a fixed code (`timeout`, `connect`, `network`). A failed call writes one `warn` line with the fields `event = "push_failed"`, `code`, `platform`, `failed`, `disabled` (Sentry gets the static call site and the allowed fields, fact F32); a sent call writes one `debug` line with the counts — spec 8.1 and 7.1 — none.
19. Ruling: a user who is disabled gets no push: the device query joins `users` and keeps `users.disabled = 0`. The rows stay (an enable brings the devices back) — a disabled account must not get messages — none.
20. Ruling: the control ops and the command. One hook `ServerOps` (binary) serves the backup ops of 1e-6 and the push ops, because the hook is set one time (fact F28); `serve` sets it with both services, `test-server` and `dev` with push only. The push ops: `push.devices {user}` (a user id or an email, `Auth::resolve_user`) → `{devices: [...]}` (no token), `push.remove {id}` → `{removed}`, `push.test {user, title?, body?}` → `{sent, failed, disabled}` (default title `Test`, body `A test push from ferrobase`), `push.captured {}` → `{transport, pushes: [...]}` (the last 100 captured, the oldest first; an empty list with `send`). The command `ferrobase push devices --user <id-or-email> | remove <id> | test --user <id-or-email> [--title] [--body] | captured`, each with `--data` and `--json`, goes through the socket only: with no server it exits 1 with `server_not_running` and the text "this command needs the running server" — spec section 2 ("1e gives CLI commands and control-socket ops") — an operator who wants the devices of a stopped server starts it.
21. Ruling: the client helper is `auth.push` of `@ferrobase/client/auth`: `registerDevice({platform, token, bundle, environment})` → `PushDevice`, `devices()` → `PushDevice[]`, `removeDevice(id)`. `RouteRequest` gets an optional `api: 'push'` that makes `callRoute` use `/api/push` in place of `/api/auth`. Nothing is called at sign-out: the README says to call `removeDevice` before `signOut` — spec section 2 — an app that forgets it sends the next pushes to a signed-out phone until the next user registers the token (the token then moves).

## For the owner

These decisions are hard to reverse and the spec does not settle them. Each is decided above; the owner can veto.

1. Rulings 4, 5 and 6: the columns and checks of `_push_devices`, the limit of 20 devices for each user (the oldest goes), a new id when a token moves, the token never in an answer, and the answers of the three routes (`{device}`, `{devices}`, `204`; `404` for a row of another user; `403 not_allowed` for an impersonation session).
2. Ruling 7: the keys `push.transport`, `push.apns.teamId`, `push.apns.keyId`, `push.apns.key`, `push.apns.topic`, `push.fcm.serviceAccount`, the new key `push.sendsPerMinute` (default 600), and their env names `FERROBASE_PUSH_*`.
3. Rulings 10 and 14: the API of `push.send` (the option names, `users` 1 to 100, `devices` 1 to 500, the data as text to text, the background push), its answer `{sent, failed, disabled}`, and the limits of the message.
4. Ruling 11: the capture file `captured-push.jsonl` and its line format.
5. Ruling 20: the command `ferrobase push devices|remove|test|captured` and the ops `push.devices`, `push.remove`, `push.test`, `push.captured`.
6. Ruling 2: `reqwest` with `http2`, and `.http1_only()` on the four other clients.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e7`, branch `services-1e-push`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container: the test servers run in the process of the test.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment. Only Task 1 uses the network (one `cargo fetch`, fact F2); each later command works offline.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false`, `None` or `Delivery::Failed("todo")`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F33). A test waits on an event: a channel message, a held request of a test server (`hold()` / `requests_reach(n)` / `release()`), a count, an answer, a stderr line, a process exit. Time moves only on a `TestClock` that the test moves (the 50 minutes of a provider token, the 5 minutes of an access token, the deadlines, the rate window). No random test: no proptest and no random input; keys, tokens and texts are fixed (the test keys are the fixture files of Task 1). An id is random by design: a test checks its form and that two ids differ, never a value. Each test server binds `127.0.0.1:0` and keeps its listener for its life. No test sets an env variable of its own process: a child gets its env with `Command::env`. Each task states these rules again in its line "Test rules".
- **Log captures in tests.** A test that reads log lines uses `ferrobase_testlog::capture` or `Capturing::start` after `ferrobase_testlog::keep_call_sites_open()`, and asserts only lines with its own marker. A test of a child process reads its stderr through a channel, and its files after the orderly stop.
- **Private directories in tests.** A data directory of a test is a `tempfile::tempdir()` with mode 0700 set by the test (`std::fs::set_permissions(dir, Permissions::from_mode(0o700))`), and a file that the test writes for the server (a `.env` file) gets mode 0600: the umask of the Linux build machine is 002.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable.** Each statement of this plan is a static text with bound values (`?1`, …); a list of ids is one bound JSON array read with `json_each` (fact F25).
- **Every JS→Rust request is built from null-prototype objects**: `sideRequest` with primitive fields only; `users`, `devices` and `data` go as the JSON text of a copy into objects and arrays with no prototype (fact F20). Rust reads every field again and trusts none.
- **Every owned reqwest client** calls `.no_proxy()`, `.redirect(reqwest::redirect::Policy::none())`, `.connect_timeout(..)` and `.read_timeout(..)` (or `.timeout(..)`), and each request runs inside a deadline on the clock of the database. **Never format a reqwest error or a URL** (`{error}`, `{error:?}`, `%url`): an error maps to a fixed code (ruling 18).
- **No secret in a log line, an error message, a `Debug` text, an answer or the output** (ruling 18): not an APNs key, a service account, a provider token, an access token, a device token, a URL with a token, a title, a body or a data value. `Debug` of each type that holds one is hand-written. Sentry gets only the static call site and the allowed fields (fact F32).
- **`ferrobase-data` authority.** Each new `pub fn` of `ferrobase-data` that opens a connection or names `Database`, `Connection`, `Transaction` or `Collection` gets a row in `ENTRIES` of `crates/ferrobase-data/tests/authority.rs` (fact F35). This plan expects none; a task that adds one adds its row in the same commit.
- **Bounded work everywhere.** Memory: an answer body is read up to 16 KiB; a request body of a route up to 4 KiB; one call at most 500 devices; the capture ring 100 lines. Concurrency: 16 device requests in the process; 8 in-flight side requests in a call (fact F19). Time: each device 10 s, each call 60 s, each route body 30 s, all on the clock. Blocking work (a read of a secret, a database call of auth, a write of the capture file) runs on a blocking thread on an async path. A start step that writes keeps the data-directory lock: it stays synchronous in `finish_backend`.
- **Dependencies.** A dependency goes in with the first task whose code (a library, a binary or a test target that the task adds) uses it: an unused dependency fails the deny run (fact F11). A workspace line goes in with its first user.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red: the counts of keys (`crates/ferrobase/tests/serve_settings.rs` `s3`, `crates/ferrobase/tests/config_cli.rs` `x1`), the private tables (`crates/ferrobase-auth/tests/schema.rs`), the export count and the stubs of `ferrobase:server` (`crates/ferrobase-js/tests/load.rs`, `crates/ferrobase-js/tests/quickjs_facts.rs`), and the clients that get `.http1_only()`.
- No backward compatibility and no upgrade path: the product is not live.
- **Private tempdirs 0700 and config files 0600** in tests (Linux CI runs umask 002).
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support,ferrobase-s3/test-support,ferrobase-backup/test-support,ferrobase-push/test-support -- -D warnings` (from Task 1 on; `ferrobase-push/test-support` exists from Task 1); `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings` (this catches an import or a dependency that only `test-support` uses). A task that changed `client/` also runs `pnpm --dir client typecheck` and its vitest file.
- **Full suites only at the end of the plan** (Task 13), run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack or a leak, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A token that moves between users** (user B registers the token of user A's phone; A then lists, deletes and is sent a push). A's list no longer has the device, A's `DELETE` of the old id is `404`, a push to A does not reach that device, and a push to B does; the old id never names B's row. [Task 6: D3; Task 8: H3; Task 10: P4]
2. **An impersonation session or an API token with the scope `read`** that calls `POST` or `DELETE`. Each is refused (`403 not_allowed`, `403 insufficient_scope`) and no row changes; `GET` with either passes. [Task 8: H5, H6]
3. **A device that answers 410 while the app registers its token again** (the re-registration commits between the start of the call and the write of the disables). The row is not disabled; the twin with no re-registration is disabled with the reason `unregistered`. [Task 6: D7; Task 10: P3]
4. **A secret that is set while the server runs** (a new `.p8` key, a new service account). The next send makes a new provider token or a new access token with the new key, and the test server sees the new `kid` or `iss`; the old token is not used again. [Task 3: A5; Task 4: F6; Task 10: P6]
5. **A payload that is near 4 096 bytes after JSON escaping** (quotes, `\n`, non-ASCII text in `body` and `data`). A message whose APNs body or FCM message is 4 097 bytes is refused before any send and the error names the service and the size, never a value; the message of 4 096 bytes passes. [Task 1: M4]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-push/{Cargo.toml,src/lib.rs,src/error.rs,src/message.rs,tests/facts_1e7.rs,tests/message.rs,tests/fixtures/test-only-p256.pem,tests/fixtures/test-only-rsa-2048.pem,tests/fixtures/README.md}` | `Cargo.toml` (`reqwest` `http2`, `rsa`), `Cargo.lock`, `crates/ferrobase-s3/src/client.rs`, `crates/ferrobase-log/src/sentry.rs`, `crates/ferrobase-auth/src/oidc/client.rs`, `crates/ferrobase-js/src/egress.rs`, the facts file |
| 2 | `crates/ferrobase-push/src/{test_server.rs,endpoints.rs,deadline.rs,secret.rs}`, `crates/ferrobase-push/tests/test_server.rs` | `crates/ferrobase-push/{Cargo.toml,src/lib.rs}`, the facts file |
| 3 | `crates/ferrobase-push/src/apns.rs`, `crates/ferrobase-push/tests/apns.rs` | `crates/ferrobase-push/src/lib.rs`, the facts file |
| 4 | `crates/ferrobase-push/src/fcm.rs`, `crates/ferrobase-push/tests/fcm.rs` | `crates/ferrobase-push/src/lib.rs` |
| 5 | `crates/ferrobase-push/src/{capture.rs,pusher.rs}`, `crates/ferrobase-push/tests/{capture.rs,pusher.rs}` | `crates/ferrobase-push/src/lib.rs` |
| 6 | `crates/ferrobase-auth/src/push_devices.rs`, `crates/ferrobase-auth/tests/push_devices.rs` | `crates/ferrobase-auth/src/{schema.rs,lib.rs}`, `crates/ferrobase-auth/tests/{schema.rs,guard.rs}` |
| 7 | `crates/ferrobase/src/push_settings.rs`, `crates/ferrobase/tests/push_keys.rs` | `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}` |
| 8 | `crates/ferrobase/src/push_http.rs`, `crates/ferrobase/tests/push_routes.rs` | `crates/ferrobase/src/{lib.rs,dev/session.rs}` |
| 9 | `crates/ferrobase-js/src/{push.rs,web/push.js}`, `crates/ferrobase-js/tests/push.rs` | `crates/ferrobase-js/src/{side.rs,shared.rs,pool.rs,web.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/tests/{load.rs,quickjs_facts.rs}`, `client/src/server.d.ts` |
| 10 | `crates/ferrobase/src/{push_service.rs,rate_window.rs}`, `crates/ferrobase/tests/{push_send.rs,push_serve.rs}` | `crates/ferrobase/src/{backend.rs,lib.rs,mail_service.rs,dev/session.rs,test_server.rs}` |
| 11 | `crates/ferrobase/src/{server_ops.rs,push_command.rs}`, `crates/ferrobase/tests/push_cli.rs` | `crates/ferrobase/src/{lib.rs,main.rs,backup_service.rs,dev/session.rs}` |
| 12 | `client/src/auth/push.ts`, `client/tests/auth-push.test.ts` | `client/src/auth/{http.ts,index.ts}` |
| 13 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_push::{PushError, Platform, Environment, Delivery, DisableReason}`, `message::{PushMessage, MessageParts, MessageError, ApnsHeaders, APNS_MAX_BYTES, FCM_MAX_BYTES}` | Task 1 | 3, 4, 5, 9, 10 |
| `ferrobase_push::{endpoints::{Endpoints, Roots}, secret::{PushSecret, StaticSecret}, deadline::before}`, `test_server::{ApnsServer, ApnsAnswer, ApnsRequest, FcmServer, FcmAnswer, FcmRequest}` | Task 2 | 3, 4, 5, 10 |
| `ferrobase_push::apns::{Apns, ApnsConfig, DeviceAddress}` | Task 3 | 5, 10 |
| `ferrobase_push::fcm::{Fcm, ServiceAccount}` | Task 4 | 5, 10 |
| `ferrobase_push::capture::{Capture, CapturedPush, CAPTURE_FILE, KEPT}`, `pusher::{Pusher, PushTarget, Transport, PushLimits, Outcome, MAX_DEVICES_PER_CALL}` | Task 5 | 10, 11 |
| `ferrobase_auth::push_devices::{NewPushDevice, PushDeviceView, PushDeviceRow, PushTargets, Disable, MAX_DEVICES_PER_USER}`, `Auth::{push_device_register, push_devices, push_device_remove, push_targets, push_disable}` | Task 6 | 8, 10, 11 |
| `ferrobase::push_settings::{PushSettings, PushTransport}`, `PushSettings::{KEYS, resolve, apns_config}`, `Settings::push` | Task 7 | 8, 10, 11 |
| `ferrobase::push_http::{PushRoutes, router}` | Task 8 | 10 |
| `ferrobase_js::push::{AppPush, AppPushRequest, AppPushTarget, AppPushCounts, AppPushRefusal, AppPushFuture}`, `Pool::attach_push`, the side kind `push.send`, the export `push` | Task 9 | 10 |
| `ferrobase::push_service::{PushService, AuthPushSecret, PushSecrets, warn_at_start}`, `ferrobase::rate_window::RateWindow`, `Backend::push` | Task 10 | 11 |
| `ferrobase::server_ops::ServerOps`, `ferrobase::push_command::{run, PushCommand}` | Task 11 | 13 |
| `auth.push` (`PushHelpers`, `PushDevice`) | Task 12 | 13 |

---

## Stage A: the crate `ferrobase-push`

### Task 1: The facts, the fetch, the crate and the message **[Security]**

**Files:**
- Create: `crates/ferrobase-push/Cargo.toml`, `crates/ferrobase-push/src/lib.rs`, `crates/ferrobase-push/src/error.rs`, `crates/ferrobase-push/src/message.rs`, `crates/ferrobase-push/tests/facts_1e7.rs`, `crates/ferrobase-push/tests/message.rs`, `crates/ferrobase-push/tests/fixtures/test-only-p256.pem`, `crates/ferrobase-push/tests/fixtures/test-only-rsa-2048.pem`, `crates/ferrobase-push/tests/fixtures/README.md`
- Modify: `Cargo.toml` (`reqwest` gets `http2`; a new line `rsa`), `Cargo.lock`, `crates/ferrobase-s3/src/client.rs`, `crates/ferrobase-log/src/sentry.rs`, `crates/ferrobase-auth/src/oidc/client.rs`, `crates/ferrobase-js/src/egress.rs` (each `.http1_only()`), `docs/plans/2026-12-14-services-1e-push-facts.md` (answers B1, B2, B3)

**Interfaces:**
- Consumes: facts F1 to F11.
- Produces:

```rust
// crates/ferrobase-push/src/lib.rs
pub mod error;
pub mod message;
pub use error::PushError;

/// The platform of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform { Ios, Android }
impl Platform { pub fn as_str(self) -> &'static str; pub fn parse(text: &str) -> Option<Platform>; }   // "ios", "android"

/// The APNs environment of a device (`android` is always `Production`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment { Production, Sandbox }
impl Environment { pub fn as_str(self) -> &'static str; pub fn parse(text: &str) -> Option<Environment>; }

/// Why a device is disabled (ruling 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisableReason { Unregistered, BadToken }
impl DisableReason { pub fn as_str(self) -> &'static str; }   // "unregistered", "bad_token"

/// The end of one device request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The service took the notification.
    Sent,
    /// The service did not take it; the code is a fixed word (ruling 18).
    Failed(&'static str),
    /// The service calls the device invalid: it is disabled (ruling 16).
    Invalid(DisableReason),
}

// crates/ferrobase-push/src/error.rs
/// A fault of a transport. `Display` is a fixed text; no value is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PushError {
    #[error("the push service is not set up")] NotConfigured,
    #[error("the APNs key is not the PEM text of a .p8 file (a PKCS #8 EC P-256 key)")] BadApnsKey,
    #[error("the FCM service account is not a JSON service account with a PKCS #8 RSA key of 2048 bits or more")] BadServiceAccount,
    #[error("the secret cannot be read")] Secret,
    #[error("the HTTP client of push cannot be made")] Client,
    #[error("an endpoint of push is not https, or http on a loopback host")] Endpoint,
    #[error("the push service did not answer in time")] Timeout,
    #[error("the push service could not be reached")] Connect,
    #[error("the connection to the push service failed")] Network,
    #[error("the answer of the push service is not valid")] BadAnswer,
}
impl PushError { pub fn code(self) -> &'static str; }   // not_configured, bad_key, bad_account, secret, client, endpoint, timeout, connect, network, bad_answer

// crates/ferrobase-push/src/message.rs
pub const APNS_MAX_BYTES: usize = 4096;
pub const FCM_MAX_BYTES: usize = 4096;
pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_BODY_BYTES: usize = 2048;
pub const MAX_DATA_PAIRS: usize = 64;
pub const MAX_BADGE: u32 = 99_999;
pub const MAX_TTL_SECONDS: u32 = 2_419_200;

/// The fields of a message as server code gives them.
#[derive(Clone, Default, PartialEq)]
pub struct MessageParts {
    pub title: Option<String>, pub body: Option<String>, pub data: std::collections::BTreeMap<String, String>,
    pub badge: Option<u32>, pub sound: Option<String>, pub collapse_key: Option<String>, pub ttl_seconds: Option<u32>,
}   // Debug: hand-written, the counts and the presence only

/// Why a message was refused. `Display` names the field or the service and a size, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    #[error("the message has no title, body, data or badge")] Empty,
    #[error("title is at most 256 bytes with no control character")] Title,
    #[error("body is at most 2048 bytes")] Body,
    #[error("data has at most 64 pairs of texts")] TooManyPairs,
    #[error("a data key is 1 to 64 characters [A-Za-z0-9_.-] that start with a letter or _, and is not a reserved name")] DataKey,
    #[error("badge is 0 to 99999")] Badge,
    #[error("sound is 1 to 64 characters [A-Za-z0-9._-]")] Sound,
    #[error("collapseKey is 1 to 64 bytes of printable ASCII")] CollapseKey,
    #[error("ttlSeconds is 0 to 2419200")] Ttl,
    #[error("the APNs payload is {0} bytes; the limit is 4096")] ApnsTooLarge(usize),
    #[error("the FCM message is {0} bytes; the limit is 4096")] FcmTooLarge(usize),
}

/// The headers of an APNs request but `authorization` and `apns-topic`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsHeaders { pub push_type: &'static str, pub priority: &'static str, pub expiration: Option<String>, pub collapse_id: Option<String> }

/// A checked message (ruling 10). `Debug`: no value.
#[derive(Clone, PartialEq)]
pub struct PushMessage { /* parts: MessageParts, apns_body: Vec<u8>, fcm_size: usize */ }
impl PushMessage {
    /// Checks `parts` and both payload sizes.
    pub fn new(parts: MessageParts) -> Result<PushMessage, MessageError>;
    /// No title, body, badge or sound.
    pub fn is_background(&self) -> bool;
    /// The APNs body (JSON bytes).
    pub fn apns_body(&self) -> &[u8];
    /// The APNs headers at `now_ms` (the clock of the database).
    pub fn apns_headers(&self, now_ms: i64) -> ApnsHeaders;
    /// The FCM request body `{"message": {...}}` for `token`.
    pub fn fcm_body(&self, token: &str) -> serde_json::Value;
    /// The FCM `message` object with no `token` (the capture line).
    pub fn fcm_message_without_token(&self) -> serde_json::Value;
}
```

**Rules:**
- `Cargo.toml`: the `reqwest` line gets `"http2"` in its features, and its comment says part 1e-7 ruling 2. A new line, with a comment that names part 1e-7 ruling 3: `rsa = { version = "0.10", default-features = false, features = ["std", "encoding"] }` (it is in `Cargo.lock` already, fact F9; its first user is the fact test B3 of this task, then Task 4).
- The four clients of ruling 2 get `.http1_only()` next to `.no_proxy()` (or next to `.redirect(...)` for the OIDC client), with the comment "HTTP/1.1 only: the workspace turns on `http2` for push (1e-7 ruling 2)".
- `crates/ferrobase-push/Cargo.toml`: `[lints] workspace = true`; dependencies `serde_json` and `thiserror` (workspace lines) only; feature `test-support = []` (Task 2 fills it); dev-dependencies `jsonwebtoken`, `rsa`, `data-encoding` (for B3) and `ferrobase-push = { path = ".", features = ["test-support"] }`. Add only what a target of this task uses (fact F11): `ferrobase-data`, `tokio`, `url`, `rustls-pki-types` and `zeroize` come with Task 2, `reqwest`, `jsonwebtoken`, `data-encoding` and `tracing` with Task 3, `rsa` with Task 4, `serde`, `nix` and `futures-util` with Task 5.
- The fixtures: make them with `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` and `openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048`, each printed to stdout, and write the text with the Write tool. `README.md` says, in two lines: "These keys are for tests only. They sign the JWTs of the test servers and are never a key of a deployment."
- The message checks are ruling 10, in this order: each field, then `Empty`, then the two sizes. A data key is refused (`DataKey`) when it does not match `^[A-Za-z_][A-Za-z0-9_.-]{0,63}$`, is one of `aps`, `from`, `notification`, `message_type`, `collapse_key`, or starts with `google` or `gcm` in any case. A data value is any text; the size check bounds it.
- The APNs body is built with `serde_json::Map` in this order (the workspace's `serde_json` keeps the insert order, fact F1):

```rust
fn apns_json(parts: &MessageParts) -> serde_json::Value {
    let mut aps = serde_json::Map::new();
    let mut alert = serde_json::Map::new();
    if let Some(title) = &parts.title { alert.insert("title".into(), title.clone().into()); }
    if let Some(body) = &parts.body { alert.insert("body".into(), body.clone().into()); }
    if !alert.is_empty() { aps.insert("alert".into(), alert.into()); }
    if let Some(badge) = parts.badge { aps.insert("badge".into(), badge.into()); }
    if let Some(sound) = &parts.sound { aps.insert("sound".into(), sound.clone().into()); }
    if is_background(parts) { aps.insert("content-available".into(), 1.into()); }
    let mut root = serde_json::Map::new();
    root.insert("aps".into(), aps.into());
    for (key, value) in &parts.data { root.insert(key.clone(), value.clone().into()); }
    root.into()
}
```

- The FCM body:

```rust
fn fcm_message(parts: &MessageParts, token: Option<&str>) -> serde_json::Value {
    let mut message = serde_json::Map::new();
    if let Some(token) = token { message.insert("token".into(), token.into()); }
    let mut notification = serde_json::Map::new();
    if let Some(title) = &parts.title { notification.insert("title".into(), title.clone().into()); }
    if let Some(body) = &parts.body { notification.insert("body".into(), body.clone().into()); }
    let has_notification = !notification.is_empty();
    if has_notification { message.insert("notification".into(), notification.into()); }
    if !parts.data.is_empty() {
        let data: serde_json::Map<_, _> = parts.data.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
        message.insert("data".into(), data.into());
    }
    let mut android = serde_json::Map::new();
    android.insert("priority".into(), if is_background(parts) { "NORMAL" } else { "HIGH" }.into());
    if let Some(ttl) = parts.ttl_seconds { android.insert("ttl".into(), format!("{ttl}s").into()); }
    if let Some(key) = &parts.collapse_key { android.insert("collapse_key".into(), key.clone().into()); }
    let mut shown = serde_json::Map::new();
    if let Some(sound) = &parts.sound { shown.insert("sound".into(), sound.clone().into()); }
    if let Some(badge) = parts.badge { shown.insert("notification_count".into(), badge.into()); }
    if has_notification && !shown.is_empty() { android.insert("notification".into(), shown.into()); }
    message.insert("android".into(), android.into());
    serde_json::json!({ "message": message })
}
```

  The FCM size is the length of `serde_json::to_vec(&fcm_message(parts, Some("")))` (ruling 10).
- `apns_headers(now_ms)`: `push_type` `alert` or `background`, `priority` `10` or `5`; `expiration` = `None` with no `ttl_seconds`, `Some("0")` for `0`, else `Some(now_ms.div_euclid(1000) + ttl)`; `collapse_id` = `collapse_key`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: The facts.** Answer B1. Add the `reqwest` feature, the `rsa` line and the crate (with `lib.rs`, `error.rs` and `message.rs` whose bodies give wrong answers: `PushMessage::new` returns `Err(MessageError::Empty)` for each input). Run `CARGO_HOME=$HOME/code/vendor/cargo cargo fetch` (the network, one time; when the network is not there, stop and report). Answer B2 with `grep -A3 'name = "h2"' Cargo.lock`, `git diff Cargo.lock` (the new packages) and `cargo tree -i aws-lc-rs`. Make the two fixtures. Write `tests/facts_1e7.rs` with the test `b3_es256_and_rs256_with_the_test_keys` that does what B3 says (it reads the fixtures with `include_str!`, strips the PEM lines and decodes the base64 with `data_encoding::BASE64`, the model of fact F8) and asserts each answer. Run `cargo test -p ferrobase-push --test facts_1e7 -- --nocapture` and write the answers of B1 to B3 in the facts file. If an answer differs from a later task, write which task it changes.

- [ ] **Step 2: Write the failing tests** `crates/ferrobase-push/tests/message.rs`:
  - **M1 `an_alert_has_its_apns_body_and_headers`:** parts with `title` `Hi`, `body` `There`, `badge` 3, `sound` `ping.caf`, `data` `{"room": "r1"}`, `collapse_key` `c1`, `ttl_seconds` 60: `apns_body()` is exactly `{"aps":{"alert":{"title":"Hi","body":"There"},"badge":3,"sound":"ping.caf"},"room":"r1"}`; `apns_headers(1_700_000_000_500)` is `ApnsHeaders { push_type: "alert", priority: "10", expiration: Some("1700000060"), collapse_id: Some("c1") }`; with `ttl_seconds` 0 the expiration is `Some("0")`, and with none it is `None`.
  - **M2 `a_data_only_message_is_a_background_push`:** only `data` `{"k": "v"}`: the APNs body is `{"aps":{"content-available":1},"k":"v"}`, the headers have `background` and `5`; `fcm_body("tok")` is `{"message":{"token":"tok","data":{"k":"v"},"android":{"priority":"NORMAL"}}}`.
  - **M3 `the_fcm_message_of_an_alert`:** the parts of M1: `fcm_body("tok")` is `{"message":{"token":"tok","notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3}}}}`; `fcm_message_without_token()` is the same `message` object with no `token`.
  - **M4 `the_size_limits_count_the_escaped_bytes`:** a `body` of 2 048 bytes of `"` (each escaped to two bytes in JSON) is refused with `ApnsTooLarge(n)` where `n` > 4 096, and its `Display` holds the number and no `"` of the body; a message whose APNs body is exactly 4 096 bytes (a data value of `é` (2 bytes) and ASCII text, sized by the test from `apns_body().len()` of a first build) passes, and one byte more is refused; the same pair for `FcmTooLarge` with a data value sized so that only the FCM message is over (the FCM message is larger than the APNs body for the same data: the test asserts that first).
  - **M5 `each_field_rule`:** a table, each refused with its error: no field (`Empty`); a title of 257 bytes and a title with `\n` (`Title`); a body of 2 049 bytes (`Body`); 65 data pairs (`TooManyPairs`); the data keys `aps`, `from`, `Google.x`, `gcm_x`, `1a`, ``, `a b` and a key of 65 bytes (`DataKey`); badge 100 000 (`Badge`); sound `a/b` and `` (`Sound`); collapse key `` and `é` (`CollapseKey`); ttl 2 419 201 (`Ttl`). The twins: each limit value itself passes (a title of 256 bytes, 64 pairs, badge 99 999, ttl 2 419 200, a key of 64 bytes).
  - **M6 `no_value_in_a_debug_or_an_error`:** a message with `title` `mk-m6-title`, `body` `mk-m6-body`, data `{"k": "mk-m6-data"}`: the `Debug` of `MessageParts` and of `PushMessage` hold no `mk-m6`; each `MessageError` of M5 built from values with `mk-m6` holds no `mk-m6` in `Display` or `Debug`.

- [ ] **Step 3: Run** `cargo test -p ferrobase-push --test message` — Expected: FAIL on the assertions (the stub refuses each message).

- [ ] **Step 4: Implement** `message.rs`, `error.rs` and `lib.rs` by the rules; add the four `.http1_only()` lines.

- [ ] **Step 5: Run** `cargo test -p ferrobase-push`, `cargo test -p ferrobase-s3 --test client --test store`, `cargo test -p ferrobase-log`, `cargo test -p ferrobase-auth --features test-support --test oidc`, `cargo test -p ferrobase-js --features test-support --test fetch` (the clients of ruling 2; known-breakable) — Expected: PASS. Then the last commands of the Global Constraints.

- [ ] **Step 6: Commit** with the security checks in the body (M4: the size of the escaped payload; M5: reserved data keys; M6: no value in a `Debug` or an error; ruling 2: the other clients stay on HTTP/1.1):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-push crates/ferrobase-s3/src/client.rs crates/ferrobase-log/src/sentry.rs crates/ferrobase-auth/src/oidc/client.rs crates/ferrobase-js/src/egress.rs docs/plans/2026-12-14-services-1e-push-facts.md
git commit -m "push: the crate ferrobase-push and its message; reqwest gets http2"
```

### Task 2: The endpoints, the secret, the deadline and the test servers

**Files:**
- Create: `crates/ferrobase-push/src/{endpoints.rs,secret.rs,deadline.rs,test_server.rs}`, `crates/ferrobase-push/tests/test_server.rs`
- Modify: `crates/ferrobase-push/Cargo.toml`, `crates/ferrobase-push/src/lib.rs`, the facts file (answer B4)

**Interfaces:**
- Consumes: Task 1; facts F5, F10, F17.
- Produces:

```rust
// crates/ferrobase-push/src/endpoints.rs
/// The roots of the TLS of the push clients.
#[derive(Clone)]
pub enum Roots { System, Only(Vec<rustls_pki_types::CertificateDer<'static>>) }
/// Where the clients send (ruling 13). `Debug`: the hosts only.
#[derive(Clone)]
pub struct Endpoints {
    pub apns_production: url::Url, pub apns_sandbox: url::Url,
    /// The token endpoint of the grant (the full URL).
    pub fcm_token: url::Url,
    /// The base of the send endpoint: `<base>/v1/projects/<id>/messages:send`.
    pub fcm_send: url::Url,
    pub roots: Roots,
}
impl Endpoints {
    /// `https://api.push.apple.com`, `https://api.sandbox.push.apple.com`, `https://oauth2.googleapis.com/token`,
    /// `https://fcm.googleapis.com`, the system roots.
    pub fn apple_and_google() -> Endpoints;
    /// `Err(PushError::Endpoint)` for an endpoint that is not `https`, or `http` with a host that is not `localhost`,
    /// `127.0.0.0/8` or `::1` (no DNS lookup); `Roots::Only` with no certificate is refused too.
    pub fn check(&self) -> Result<(), PushError>;
}

// crates/ferrobase-push/src/secret.rs
/// A secret of push: the `.p8` text or the JSON of the service account (ruling 17).
pub trait PushSecret: Send + Sync {
    /// The generation of the secret: a change drops each cached token.
    fn generation(&self) -> u64;
    /// The value, or `None` when it is not set. It can block: the clients call it on a blocking thread.
    fn read(&self) -> Result<Option<zeroize::Zeroizing<String>>, PushError>;
}
/// A secret in memory (tests and the commands): `set` adds one to the generation. `Debug`: no value.
pub struct StaticSecret { /* Mutex<(u64, Option<Zeroizing<String>>)> */ }
impl StaticSecret { pub fn new(value: Option<&str>) -> std::sync::Arc<StaticSecret>; pub fn set(&self, value: Option<&str>); }

// crates/ferrobase-push/src/deadline.rs
/// `future`, or `None` when `limit` passes first on `clock`.
pub async fn before<T>(clock: &dyn ferrobase_data::Clock, limit: std::time::Duration, future: impl std::future::Future<Output = T>) -> Option<T>;

// crates/ferrobase-push/src/test_server.rs (feature `test-support`)
/// What the test APNs server answers for a device token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApnsAnswer { Ok, Status { status: u16, reason: &'static str } }
/// One request that the test APNs server got.
#[derive(Debug, Clone)]
pub struct ApnsRequest {
    pub version: hyper::Version, pub path: String, pub token: String, pub headers: std::collections::BTreeMap<String, String>,
    pub body: serde_json::Value, pub provider_token: String, pub kid: String, pub iss: String, pub iat: i64,
}
/// An APNs server over HTTP/2 and TLS (ALPN `h2` only). It checks each provider token with the public key it was given
/// (ES256, the `kid` and the `iss` it was given) and answers `403 InvalidProviderToken` for a bad one.
pub struct ApnsServer { /* … */ }
impl ApnsServer {
    pub async fn start(tls: std::sync::Arc<rustls::ServerConfig>, team_id: &str, key_id: &str, public_sec1: Vec<u8>) -> std::io::Result<ApnsServer>;
    pub fn url(&self) -> url::Url;                              // https://localhost:<port>
    pub fn set_key(&self, key_id: &str, public_sec1: Vec<u8>);   // a new key (ruling 17)
    pub fn answer(&self, token: &str, answer: ApnsAnswer);       // the default is `Ok`
    pub fn expire_provider_token_once(&self);                    // the next request gets 403 ExpiredProviderToken
    pub fn requests(&self) -> Vec<ApnsRequest>;
    pub async fn requests_reach(&self, count: usize);
    pub fn hold(&self); pub fn release(&self); pub async fn held_reach(&self, count: usize);
    pub fn max_in_flight(&self) -> usize;
}
/// What the test FCM server answers for a device token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FcmAnswer { Ok, Error { status: u16, error_code: Option<&'static str> } }
#[derive(Debug, Clone)]
pub struct FcmRequest { pub project: String, pub access_token: String, pub body: serde_json::Value }
/// An FCM server over HTTP/1.1 on a loopback address: `POST /token` (the grant; it checks the RS256 JWT with the public
/// key it was given, its `iss`, `scope` and `aud`) and `POST /v1/projects/{project}/messages:send`.
pub struct FcmServer { /* … */ }
impl FcmServer {
    pub async fn start(client_email: &str, public_pkcs1: Vec<u8>) -> std::io::Result<FcmServer>;
    pub fn token_url(&self) -> url::Url;                         // http://127.0.0.1:<port>/token
    pub fn send_url(&self) -> url::Url;                          // http://127.0.0.1:<port>
    pub fn set_key(&self, client_email: &str, public_pkcs1: Vec<u8>);
    pub fn set_expires_in(&self, seconds: u64);                  // the default is 3 600
    pub fn answer(&self, token: &str, answer: FcmAnswer);
    pub fn expire_access_tokens(&self);                          // each token given so far gets 401
    pub fn grants(&self) -> usize;
    pub fn sends(&self) -> Vec<FcmRequest>;
    pub async fn sends_reach(&self, count: usize);
    pub fn hold(&self); pub fn release(&self); pub async fn held_reach(&self, count: usize);
}
```

**Rules:**
- `Cargo.toml` of the crate: dependencies `url`, `rustls-pki-types` (workspace); with `test-support` the optional dependencies `hyper` (`server`, `http2`; its `hyper::Version`, `Request`, `Response` re-export `http`, so no `http` line), `hyper-util` (`tokio`, `server`), `http-body-util`, `tokio-rustls`, `rustls`, `axum`, `jsonwebtoken`, `rsa`, `p256`, `bytes`. `p256` gets a new workspace line in this task, with a comment that names part 1e-7 (in `Cargo.lock` already through `jsonwebtoken`, fact F9): `p256 = { version = "0.14", default-features = false, features = ["pkcs8"] }` (the features that B3 found; the test server reads the SEC1 point of a PKCS #8 key with `p256::SecretKey::from_pkcs8_der`; the tests pass the point, so the crate needs it only for `ApnsServer` helpers that a test calls, `test_server::sec1_of_pkcs8_pem(pem) -> Vec<u8>` and `test_server::pkcs1_public_of_pkcs8_pem(pem) -> Vec<u8>`). Dev-dependencies `rcgen`, `reqwest`, `ferrobase-data` with `test-support`, `ferrobase-sync` with `test-support` (`HANG_GUARD`).
- `Endpoints::check`: the scheme and the host only, from `Url::host()` (an `Ipv4`/`Ipv6`/`Domain("localhost")` match; no DNS).
- `before`: `tokio::select!` of the future and `clock.sleep_until(clock.now_ms() + limit)` (`biased`, the future first).
- The test APNs server: a `TcpListener` on `127.0.0.1:0`; each connection is accepted with `tokio_rustls::TlsAcceptor` (the test's `ServerConfig`; `start` sets `alpn_protocols = vec![b"h2".to_vec()]` on a clone) and served by `hyper::server::conn::http2::Builder::new(TokioExecutor::new())`. Each request: the path `/3/device/<token>`; the bearer JWT is checked with `jsonwebtoken::decode` (`Algorithm::ES256`, `DecodingKey::from_ec_der(public_sec1)`, no `exp` check: `validate_exp = false`, `required_spec_claims` empty), its `kid` and `iss`; then the hold gate, then the answer of the token (`{"reason": …}` for a status). The record holds the token, which only the tests read. `max_in_flight` counts the requests between their start and their answer.
- The test FCM server: an `axum` router on `127.0.0.1:0`, HTTP/1.1. `POST /token`: the form must have the grant type of ruling 9; the JWT is checked (`Algorithm::RS256`, `DecodingKey::from_rsa_der(public_pkcs1)`, `iss`, `scope`, `aud` = `https://oauth2.googleapis.com/token`, `exp - iat == 3600`); the answer is `{"access_token": "fcm-access-<n>", "expires_in": <set>, "token_type": "Bearer"}`. `POST /v1/projects/{project}/messages:send`: the bearer must be a live access token (else `401`), then the hold gate, then the answer of `message.token` (`{"error": {"code": s, "status": "…", "details": [{"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", "errorCode": e}]}}` for an error).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each server binds `127.0.0.1:0`; the TLS chain comes from `rcgen` with a CA of the test (no dev CA in this crate).

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-push/tests/test_server.rs` (the keys are the fixtures of Task 1; the TLS chain is an `rcgen` CA and a certificate for `localhost`):
  - **S1 `endpoints_are_https_or_loopback_http`:** `apple_and_google().check()` is `Ok`; `http://push.example` is `Err(Endpoint)`; `http://127.0.0.1:9` and `http://[::1]:9` and `http://localhost:9` are `Ok`; `Roots::Only(vec![])` is `Err(Endpoint)`.
  - **S2 `the_apns_server_speaks_h2_only`** (fact B4): a reqwest client with `http2_prior_knowledge()`, `tls_certs_only([CA])`, `no_proxy`, no redirect sends `POST /3/device/aa…` (64 `a`) with a valid ES256 token: the answer is `200`, `version()` is `HTTP_2`, and `requests()` has one request with that token and `version == HTTP_2`. A client with `http1_only()` gets a connect error and the server records nothing. Write B4.
  - **S3 `the_apns_server_checks_the_provider_token`:** a token signed by another EC key → `403` with `{"reason":"InvalidProviderToken"}`; a token with another `kid` → `403`; `answer(t, Status { 410, "Unregistered" })` → `410` with that reason; `expire_provider_token_once()` → one `403 ExpiredProviderToken`, then `200`.
  - **S4 `the_fcm_server_grants_and_sends`:** a grant with a valid RS256 JWT gives `fcm-access-1` and `expires_in` 3 600; a JWT with another `aud` gives `400`; a send with `fcm-access-1` is `200`; after `expire_access_tokens()` the same send is `401`; `answer(t, Error { 404, Some("UNREGISTERED") })` gives `404` with that error code in `details`.
  - **S5 `hold_and_release`:** with `hold()`, two sends reach `held_reach(2)`; after `release()` both answer.
  - **S6 `a_deadline_on_the_test_clock`:** `before(&clock, 10 s, pending())` gives `None` after `clock.advance(10 s)`; `before(&clock, 10 s, ready(5))` gives `Some(5)`.
  - **S7 `a_static_secret_counts_its_changes`:** `StaticSecret::new(Some("a"))` has generation 0 and reads `a`; after `set(Some("b"))` the generation is 1 and it reads `b`; its `Debug` holds no `a` or `b` value.

- [ ] **Step 2: Add the names with wrong bodies** (`check` is always `Ok`; `before` gives `None`; the servers answer `500` to each request) and run `cargo test -p ferrobase-push --test test_server` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-push` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-push docs/plans/2026-12-14-services-1e-push-facts.md
git commit -m "push: endpoints, secrets, deadlines and the test APNs and FCM servers"
```

### Task 3: The APNs client **[Security]**

**Files:**
- Create: `crates/ferrobase-push/src/apns.rs`, `crates/ferrobase-push/tests/apns.rs`
- Modify: `crates/ferrobase-push/src/lib.rs`, `crates/ferrobase-push/Cargo.toml` (`reqwest`, `jsonwebtoken`, `data-encoding` move to dependencies), the facts file (answer B5)

**Interfaces:**
- Consumes: Tasks 1 and 2; facts F4 to F8, B3, B4.
- Produces:

```rust
// crates/ferrobase-push/src/apns.rs
/// The keys of APNs but the secret (ruling 7). `Debug`: the ids and the topic (not secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsConfig { pub team_id: String, pub key_id: String, pub topic: String }
/// Where one device is.
pub struct DeviceAddress<'a> { pub token: &'a str, pub environment: crate::Environment }
/// The life of a provider token before it is made again (ruling 8).
pub const RENEW_AFTER: std::time::Duration = std::time::Duration::from_secs(50 * 60);
/// The youngest provider token that a 403 `ExpiredProviderToken` renews.
pub const MIN_RENEW: std::time::Duration = std::time::Duration::from_secs(20 * 60);
/// The deadline of one device request (ruling 12).
pub const DEVICE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The APNs client: one HTTP/2 client, the provider token cache. `Debug`: the topic only.
pub struct Apns { /* client, config, endpoints, secret, clock, cache: tokio::sync::Mutex<Option<Cached>> */ }
impl Apns {
    pub fn new(config: ApnsConfig, secret: Arc<dyn PushSecret>, endpoints: &Endpoints, clock: Arc<dyn Clock>) -> Result<Apns, PushError>;
    /// Sends `message` to `device`; one more try after a renewed provider token (ruling 8).
    pub async fn send(&self, device: DeviceAddress<'_>, message: &PushMessage) -> Delivery;
    /// The current provider token (made when there is none, or it is too old, or the secret changed).
    pub async fn provider_token(&self) -> Result<zeroize::Zeroizing<String>, PushError>;
}
```

**Rules:**
- The client: `reqwest::Client::builder().no_proxy().redirect(Policy::none()).http2_prior_knowledge().connect_timeout(10 s).read_timeout(30 s)`, then `tls_certs_only(...)` for `Roots::Only` (each `reqwest::Certificate::from_der`); `build()` error → `PushError::Client` (no text). `Endpoints::check` first.
- The cache:

```rust
struct Cached { jwt: Zeroizing<String>, made_at: i64, generation: u64 }

async fn token(&self, after_expired: bool) -> Result<Zeroizing<String>, PushError> {
    let mut cache = self.cache.lock().await;
    let (now, generation) = (self.clock.now_ms(), self.secret.generation());
    if let Some(cached) = cache.as_ref() {
        let age = now.saturating_sub(cached.made_at);
        let fresh = cached.generation == generation && now >= cached.made_at && age < ms(RENEW_AFTER);
        let keep_after_expired = after_expired && age < ms(MIN_RENEW);
        if fresh && (!after_expired || keep_after_expired) {
            return Ok(cached.jwt.clone());
        }
    }
    let secret = self.secret.clone();
    let pem = tokio::task::spawn_blocking(move || secret.read()).await.map_err(|_| PushError::Secret)??
        .ok_or(PushError::NotConfigured)?;
    let jwt = sign_es256(&self.config, &pem, now)?;   // the `der_of` of fact F8; each fault is `BadApnsKey`
    *cache = Some(Cached { jwt: jwt.clone(), made_at: now, generation });
    Ok(jwt)
}
```

  `after_expired` with a token younger than `MIN_RENEW` keeps the token and the device fails with `auth` (Apple's `TooManyProviderTokenUpdates`).
- One request: the token checked again (`^[0-9a-f]{64,200}$`; else `Failed("rejected")` with no request); the URL `<host>/3/device/<token>` built with `Url::join` of a checked text; the headers of `PushMessage::apns_headers(clock.now_ms())`, `apns-topic`, `authorization: bearer <jwt>`, `content-type: application/json`; the body `apns_body()`. The whole request and the read of up to 16 KiB of the answer run in `before(clock, DEVICE_LIMIT, …)`; `None` → `Failed("timeout")`. A reqwest error: `is_timeout()` → `timeout`, `is_connect()` → `connect` (fact B5), else `network`. The reason is read from `{"reason": "<text>"}` only to compare it with the fixed words `BadDeviceToken`, `ExpiredProviderToken`; it is never logged.
- The classification is ruling 8. A `403 ExpiredProviderToken` calls `token(true)`; when that gives a new token, the device is tried one more time with it; a second `403` is `Failed("auth")`.
- No log line in this module holds the token, the URL, the JWT or the reason text.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock` that the test moves; the APNs server is the test server of Task 2 with an `rcgen` CA.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-push/tests/apns.rs` (`TestClock::at(1_700_000_000_000)`; a `StaticSecret` with the PEM of the EC fixture; `ApnsConfig { team_id: "TEAM123456", key_id: "KEY1234567", topic: "org.example.app" }`; the endpoints of the test server for both environments):
  - **A1 `an_alert_reaches_apns_with_its_headers`:** one send to `aa…` (64): `Delivery::Sent`; the server's request has `version == HTTP_2`, the path `/3/device/aa…`, the headers `apns-topic: org.example.app`, `apns-push-type: alert`, `apns-priority: 10`, the body of M1 of Task 1, `kid == "KEY1234567"`, `iss == "TEAM123456"`, `iat == 1_700_000_000`.
  - **A2 `the_environment_picks_the_host`:** the production endpoint and the sandbox endpoint are two servers; a `Sandbox` device reaches only the sandbox server, a `Production` one only the other.
  - **A3 `the_provider_token_lives_50_minutes_on_the_clock`:** three sends: at `t0`, at `t0 + 49 min 59 s` and at `t0 + 50 min`: the first two requests carry the same provider token, the third a new one with `iat == t0/1000 + 3000`.
  - **A4 `a_410_and_bad_device_token_are_invalid`:** `answer(a, 410 Unregistered)` → `Invalid(Unregistered)`; `answer(b, 400 BadDeviceToken)` → `Invalid(BadToken)`; `answer(c, 400 DeviceTokenNotForTopic)` → `Failed("rejected")`; `answer(d, 429 TooManyRequests)` → `Failed("throttled")`; `answer(e, 503 ServiceUnavailable)` → `Failed("unavailable")`; `answer(f, 403 Forbidden)` → `Failed("auth")`.
  - **A5 `a_new_key_makes_a_new_token`:** after a send, `secret.set(<PEM of a second EC key made by rcgen>)` and `server.set_key("KEY1234567", <its SEC1 point>)`: the next send at the same clock time is `Sent` with a new provider token (the cache followed the generation); the twin with no `set` reuses the token.
  - **A6 `an_expired_provider_token_is_renewed_once`:** at `t0 + 25 min`, `expire_provider_token_once()`: the send is `Sent`, the server saw two requests, the second with a new token. At `t0 + 1 min` (a token younger than 20 minutes) the same gives `Failed("auth")` and one request.
  - **A7 `a_stalled_answer_is_a_timeout`:** with `hold()`, a send waits (`held_reach(1)`); the test advances the clock by 10 s; the send gives `Failed("timeout")`. Then `release()`.
  - **A8 `faults_with_no_request`:** a token `xyz` → `Failed("rejected")` and the server saw no request; a secret of `None` → `Failed("not_configured")`; a secret that is not a PEM → `Failed("bad_key")`; a server whose certificate is of another CA → `Failed("connect")` (B5: write `is_connect` and `is_timeout` of that error).
  - **A9 `no_token_or_key_in_a_log_line`:** under `ferrobase_testlog::capture`, the sends of A4 and A8 with the token `ab` × 32 and a key PEM: no captured line holds `abab`, `BEGIN`, the JWT text or `https://`.

- [ ] **Step 2: Add the names with wrong bodies** (`send` gives `Failed("todo")`) and run `cargo test -p ferrobase-push --test apns` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-push` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (A3: the 50 minutes; A5: a new key at once; A6: a bounded renewal; A8: a bad token makes no request, a TLS fault is `connect`; A9: no token, key, JWT or URL in a log line):

```bash
git add crates/ferrobase-push docs/plans/2026-12-14-services-1e-push-facts.md
git commit -m "push: the APNs client over HTTP/2 with an ES256 provider token"
```

### Task 4: The FCM client **[Security]**

**Files:**
- Create: `crates/ferrobase-push/src/fcm.rs`, `crates/ferrobase-push/tests/fcm.rs`
- Modify: `crates/ferrobase-push/src/lib.rs`, `crates/ferrobase-push/Cargo.toml` (`rsa` moves to dependencies)

**Interfaces:**
- Consumes: Tasks 1 and 2; facts F7, F9, B3.
- Produces:

```rust
// crates/ferrobase-push/src/fcm.rs
pub const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
pub const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
pub const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// The time before the end of an access token at which it is not used again (ruling 9).
pub const MARGIN: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// A checked service account. `Debug`: the project id only.
pub struct ServiceAccount { /* project_id: String, client_email: String, key: Zeroizing<Vec<u8>> (PKCS #1 DER) */ }
impl ServiceAccount {
    /// The rules of ruling 9. Each fault is `BadServiceAccount`.
    pub fn parse(json: &str) -> Result<ServiceAccount, PushError>;
    pub fn project_id(&self) -> &str;
}
/// The FCM client: one HTTP/1.1 client, the account and the access token cache. `Debug`: no value.
pub struct Fcm { /* client, endpoints, secret, clock, state: tokio::sync::Mutex<Option<State>> */ }
impl Fcm {
    pub fn new(secret: Arc<dyn PushSecret>, endpoints: &Endpoints, clock: Arc<dyn Clock>) -> Result<Fcm, PushError>;
    /// Sends `message` to the FCM token `token`; one more try after a refreshed access token (a 401).
    pub async fn send(&self, token: &str, message: &PushMessage) -> Delivery;
    /// The current access token (a grant when there is none, it ends within `MARGIN`, or the secret changed).
    pub async fn access_token(&self) -> Result<zeroize::Zeroizing<String>, PushError>;
}
```

**Rules:**
- The client: the rules of Task 3 with `.http1_only()` in place of `.http2_prior_knowledge()`.
- `ServiceAccount::parse`: a JSON object (at most 64 KiB, the secret limit); `type == "service_account"`; `project_id` matches `^[a-z][a-z0-9-]{4,28}[a-z0-9]$`; `client_email` 1 to 254 bytes with exactly one `@` and no control character; `private_key` the PEM of a PKCS #8 key (the `der_of` of fact F8, `\n` escapes accepted) that `rsa::RsaPrivateKey::from_pkcs8_der` reads, `size() * 8 >= 2048`, and `to_pkcs1_der()` into `Zeroizing<Vec<u8>>`. No other member is read.
- The cache holds `State { account: ServiceAccount, generation: u64, token: Option<(Zeroizing<String>, i64 /* use until, ms */)> }`. `access_token`: under the lock, a new generation reads the secret again (on a blocking thread) and parses it; a token is used while `now < until`; else one grant:

```rust
let iat = now.div_euclid(1000);
let claims = serde_json::json!({ "iss": account.client_email, "scope": SCOPE, "aud": AUDIENCE, "iat": iat, "exp": iat + 3600 });
let assertion = jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &EncodingKey::from_rsa_der(&account.key))
    .map_err(|_| PushError::BadServiceAccount)?;
// POST endpoints.fcm_token, form [("grant_type", GRANT_TYPE), ("assertion", &assertion)], inside `before(clock, DEVICE_LIMIT, …)`.
// The answer: 200 and `{"access_token": <1..=4096 bytes>, "expires_in": 600..=86_400}`, else `BadAnswer`;
// `until = now + expires_in * 1000 - MARGIN`.
```

  The lock is held across the grant, so one grant runs at a time and the others wait for its token.
- The send: `POST <fcm_send>/v1/projects/<project_id>/messages:send` (the project id passed its check), `authorization: Bearer <token>`, the JSON of `fcm_body(token)`; the whole in `before(clock, DEVICE_LIMIT, …)`, the answer read up to 16 KiB. The FCM token is checked again (`^[A-Za-z0-9_:-]{1,1024}$`; else `Failed("rejected")` with no request). A `401` drops the cached token (only if it is still the token of this request) and tries one more time; the classification is ruling 9; the `errorCode` is compared with the fixed word `UNREGISTERED` and never logged.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; the FCM server is the test server of Task 2.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-push/tests/fcm.rs` (an account JSON of the RSA fixture with `project_id` `demo-project`, `client_email` `push@demo-project.iam.gserviceaccount.com`; the endpoints of the test FCM server):
  - **F1 `a_send_with_a_granted_token`:** one send to `tok-1`: `Sent`; `grants() == 1`; the request has project `demo-project`, the access token `fcm-access-1` and the body of M3 of Task 1 with `tok-1`.
  - **F2 `the_token_is_kept_until_5_minutes_before_its_end`:** `expires_in` 3 600: sends at `t0`, `t0 + 54 min 59 s` use one grant; a send at `t0 + 55 min` makes the second grant.
  - **F3 `one_grant_for_many_sends`:** with the server's `hold()` on sends, 8 sends start at once (`held_reach(8)`), then `release()`: all are `Sent` and `grants() == 1`.
  - **F4 `unregistered_is_invalid`:** `answer(a, Error { 404, Some("UNREGISTERED") })` → `Invalid(Unregistered)`; `answer(b, Error { 400, Some("UNREGISTERED") })` → `Invalid(Unregistered)`; `answer(c, Error { 400, Some("INVALID_ARGUMENT") })` → `Failed("rejected")`; `answer(d, Error { 429, None })` → `Failed("throttled")`; `answer(e, Error { 500, None })` → `Failed("unavailable")`.
  - **F5 `a_401_refreshes_once`:** after a send, `expire_access_tokens()`: the next send is `Sent`, `grants() == 2`; with the server set to answer `401` for each send of `x` (an `Error { 401, None }`), the send is `Failed("auth")` after exactly two requests.
  - **F6 `a_new_account_makes_a_new_grant`:** after a send, the secret is set to an account with another `client_email` and the server's key to the same key with that email: the next send makes a grant whose `iss` is the new email.
  - **F7 `account_rules`:** `ServiceAccount::parse` refuses (`BadServiceAccount`) each: not JSON; `type` `user`; `project_id` `Demo`, `a`, `x/../y`; `client_email` with no `@`; `private_key` of the EC fixture; a 1024-bit RSA key (a third fixture `test-only-rsa-1024.pem` made in this task with `openssl`); `private_key` that is not PEM. The twin: the fixture account passes, and `token_uri` `http://evil.example` in it changes nothing (the grant goes to the test endpoint).
  - **F8 `no_secret_in_a_log_line_or_debug`:** the `Debug` of `ServiceAccount` and `Fcm` hold no `BEGIN`, no email and no access token; under `ferrobase_testlog::capture`, the sends of F4 and F5 log no `tok-`, no `fcm-access-`, no `http://`.

- [ ] **Step 2: Add the names with wrong bodies** (`send` gives `Failed("todo")`, `parse` gives `Err(BadServiceAccount)`) and run `cargo test -p ferrobase-push --test fcm` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-push` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (F2: 5 minutes of margin; F3: one grant at a time; F6: a new account at once; F7: the fixed token endpoint, the project id in the path, the key size; F8: no secret in logs or `Debug`):

```bash
git add crates/ferrobase-push
git commit -m "push: the FCM HTTP v1 client with an RS256 grant and a cached access token"
```

### Task 5: The capture transport and the fan-out **[Security]**

**Files:**
- Create: `crates/ferrobase-push/src/{capture.rs,pusher.rs}`, `crates/ferrobase-push/tests/{capture.rs,pusher.rs}`
- Modify: `crates/ferrobase-push/src/lib.rs`, `crates/ferrobase-push/Cargo.toml` (`serde` and `futures-util` (workspace lines); `nix = { version = "=0.30.1", default-features = false, features = ["fs"] }`, the version of `ferrobase-auth`'s own line, for `O_NOFOLLOW`)

**Interfaces:**
- Consumes: Tasks 1 to 4; fact F12.
- Produces:

```rust
// crates/ferrobase-push/src/capture.rs
pub const CAPTURE_FILE: &str = "captured-push.jsonl";
pub const KEPT: usize = 100;
/// One captured push: one device of one send (ruling 11). No token.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CapturedPush {
    pub at: i64, pub device: String, pub user: String, pub platform: &'static str, pub environment: &'static str,
    pub bundle: String, pub payload: serde_json::Value,
}
/// The capture file and the last `KEPT` pushes in memory.
pub struct Capture { /* path, file: Mutex<File>, kept: Mutex<VecDeque<CapturedPush>> */ }
impl Capture {
    /// Opens `<data>/captured-push.jsonl` (mode 0600, no link) and logs one warning.
    pub fn open(data: &std::path::Path) -> std::io::Result<Capture>;
    pub fn write(&self, push: CapturedPush) -> std::io::Result<()>;
    /// The last pushes, the oldest first.
    pub fn last(&self) -> Vec<CapturedPush>;
    pub fn path(&self) -> &std::path::Path;
}

// crates/ferrobase-push/src/pusher.rs
pub const MAX_DEVICES_PER_CALL: usize = 500;
/// One device to send to. `Debug`: the id and the platform.
#[derive(Clone)]
pub struct PushTarget {
    pub id: String, pub user: String, pub platform: Platform, pub environment: Environment, pub bundle: String,
    pub token: zeroize::Zeroizing<String>,
}
/// Where the pushes go.
pub enum Transport { Capture(Arc<Capture>), Send { apns: Option<Arc<Apns>>, fcm: Option<Arc<Fcm>> } }
/// The bounds of the fan-out (ruling 12).
#[derive(Debug, Clone, Copy)]
pub struct PushLimits { pub in_flight: usize, pub call_limit: std::time::Duration }
impl Default for PushLimits { /* 16, 60 s */ }
/// The end of one device. `Debug`: the id and the delivery.
pub struct Outcome { pub id: String, pub token: zeroize::Zeroizing<String>, pub delivery: Delivery }
pub struct Pusher { /* transport, clock, permits: Arc<tokio::sync::Semaphore>, limits */ }
impl Pusher {
    pub fn new(transport: Transport, clock: Arc<dyn Clock>, limits: PushLimits) -> Pusher;
    /// `capture` or `send`.
    pub fn transport_name(&self) -> &'static str;
    /// The last captured pushes; empty with `send`.
    pub fn captured(&self) -> Vec<CapturedPush>;
    /// Sends `message` to each of `targets` (at most `MAX_DEVICES_PER_CALL`; the caller checks), in the order of
    /// `targets` in the result.
    pub async fn push(&self, message: &PushMessage, targets: Vec<PushTarget>) -> Vec<Outcome>;
}
```

**Rules:**
- `Capture::open`: the open of fact F12 (`create`, `append`, `mode(0o600)`, `O_NOFOLLOW`, then `set_permissions(0o600)`), one `warn` line "push is captured, not sent: each push goes to this file" with the field `file`. `write`: one JSON line under the file lock, then the ring (pop the oldest at `KEPT`). The payload: iOS `{"headers": {"apns-push-type", "apns-priority", "apns-expiration"?, "apns-collapse-id"?, "apns-topic"?: absent}, "body": <APNs body as JSON>}`, Android `fcm_message_without_token()`.
- `push`: the call end is `clock.now_ms() + call_limit`. Each target is one future in a `FuturesUnordered`: it takes a permit (`acquire_owned`) and sends, all inside `before(clock, <rest until the call end>, …)`; `None` is `Failed("timeout")`. With `Capture`, a target is written (on a blocking thread) and is `Sent`, or `Failed("capture")` when the write fails. With `Send`, iOS goes to `apns` and Android to `fcm`; a `None` client is `Failed("not_configured")`. The result is in the order of `targets`.
- No log line here; the binary logs the call (Task 10).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory a 0700 tempdir; the clock is a `TestClock`.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-push/tests/capture.rs`: **C1 `a_capture_line_for_each_device_and_no_token`:** a `Pusher` with `Capture` and two targets (iOS `aa…`, Android `tok-c1`): both `Sent`; the file has mode 0600 and two lines whose `payload` is the APNs pair and the FCM message of M1/M3 of Task 1; neither line nor `last()` holds `aaaa` or `tok-c1`. **C2 `the_ring_keeps_100`:** 101 single-target sends: `last()` has 100 entries, the first is the second send; the file has 101 lines. **C3 `a_link_is_refused_and_a_mode_is_set`:** `<data>/captured-push.jsonl` as a symbolic link → `open` fails; an existing file with mode 0644 → after `open` it is 0600.
  - `crates/ferrobase-push/tests/pusher.rs` (the test servers of Task 2): **U1 `ios_and_android_in_one_call`:** targets iOS (production), iOS (sandbox), Android: three `Sent`, in order; each server saw its own. **U2 `at_most_16_in_flight`:** 40 iOS targets with `hold()`: `held_reach(16)`, and `max_in_flight() == 16` after `release()`; all 40 `Sent`. **U3 `the_call_deadline`:** `PushLimits { in_flight: 1, call_limit: 60 s }` and 3 targets with `hold()`: after `held_reach(1)` the test advances the clock by 60 s: the result is three `Failed("timeout")` (the held one and the two that waited for a permit); then `release()`. **U4 `a_platform_with_no_client`:** `Send { apns: None, fcm: Some }`: the iOS target is `Failed("not_configured")`, the Android one `Sent`. **U5 `invalid_devices_keep_their_token_in_the_outcome`:** a 410 target gives `Invalid(Unregistered)` and its `Outcome::token` is its token; `Debug` of `Outcome` and `PushTarget` holds no token.

- [ ] **Step 2: Add the names with wrong bodies** (`push` gives `Failed("todo")` for each target; `open` writes nothing) and run `cargo test -p ferrobase-push --test capture --test pusher` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-push` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (C1: no token in the capture file; C3: no link, mode 0600; U2, U3: the bounds of the fan-out):

```bash
git add crates/ferrobase-push
git commit -m "push: the capture transport and the bounded fan-out"
```

## Stage B: the device table of auth

### Task 6: `_push_devices` and its functions **[Security]**

**Files:**
- Create: `crates/ferrobase-auth/src/push_devices.rs`, `crates/ferrobase-auth/tests/push_devices.rs`
- Modify: `crates/ferrobase-auth/src/schema.rs` (`PRIVATE_TABLES`, `TABLES`, the trigger), `crates/ferrobase-auth/src/lib.rs` (`pub mod push_devices;`), `crates/ferrobase-auth/tests/schema.rs` (the count 19 and `USER_ROWS_DELETED`), `crates/ferrobase-auth/tests/guard.rs` (the raw refusal)

**Interfaces:**
- Consumes: facts F22 to F25.
- Produces:

```rust
// crates/ferrobase-auth/src/push_devices.rs
/// The most devices of one user (ruling 5).
pub const MAX_DEVICES_PER_USER: i64 = 20;
/// The body of `POST /api/push/devices`. `Debug`: no token.
#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPushDevice { pub platform: String, pub token: String, pub bundle: String, pub environment: String }
/// A device as its owner sees it: never the token.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushDeviceView {
    pub id: String, pub platform: String, pub bundle: String, pub environment: String,
    pub created_at: i64, pub last_seen_at: i64, pub disabled_at: Option<i64>, pub disabled_reason: Option<String>,
}
/// A device to send to. `Debug`: the id and the platform.
#[derive(Clone)]
pub struct PushDeviceRow { pub id: String, pub user: String, pub platform: String, pub environment: String, pub bundle: String, pub token: zeroize::Zeroizing<String> }
/// Which devices a send names.
pub enum PushTargets<'a> { Users(&'a [String]), Devices(&'a [String]) }
/// A device to disable (ruling 16). `Debug`: the id and the reason.
pub struct Disable { pub id: String, pub token: zeroize::Zeroizing<String>, pub reason: &'static str }

impl Auth {
    /// Ruling 5: checks `device` (`apns_topic` is `push.apns.topic` when it is set), and adds, keeps or moves the row.
    /// # Errors
    /// `invalid_request` (400) with the name of the field and no value; `storage`.
    pub fn push_device_register(&self, user: &str, device: NewPushDevice, apns_topic: Option<&str>) -> AuthResult<PushDeviceView>;
    /// The rows of `user`, by `created_at` then `id`.
    pub fn push_devices(&self, user: &str) -> AuthResult<Vec<PushDeviceView>>;
    /// Deletes the row `id` (of `user` when it is `Some`; any row for the operator). True when a row went.
    pub fn push_device_remove(&self, user: Option<&str>, id: &str) -> AuthResult<bool>;
    /// The live devices that `targets` names, of users that are not disabled, by `id`; at most `limit` rows.
    pub fn push_targets(&self, targets: PushTargets<'_>, limit: usize) -> AuthResult<Vec<PushDeviceRow>>;
    /// Disables each row of `disables` whose token is the same and whose `last_seen_at <= started_at`; the count.
    pub fn push_disable(&self, started_at: i64, disables: &[Disable]) -> AuthResult<usize>;
}
```

**Rules:**
- `schema.rs`: `"_push_devices"` joins `PRIVATE_TABLES` (before `_session_seq`); `TABLES` gets the DDL of ruling 4; `users_auth_change_delete` gets the line ` DELETE FROM "_push_devices" WHERE "user" = OLD."id";` after the line of `_oauth_identities`.
- The checks of ruling 5, in the order platform, environment, bundle, token, each a refusal `invalid_request` that names the field (`"token is 64 to 200 hex characters for ios"`), never the value. An iOS token is stored in lower case.
- The statements (each a static text):

```sql
-- the row of the token
SELECT id, user FROM _push_devices WHERE platform = ?1 AND token = ?2
-- the same user: keep the row
UPDATE _push_devices SET bundle = ?2, environment = ?3, last_seen_at = ?4, disabled_at = NULL, disabled_reason = NULL WHERE id = ?1
-- another user had it: it goes, and a new row is made below
DELETE FROM _push_devices WHERE id = ?1
-- the cap of the caller
SELECT count(*) FROM _push_devices WHERE user = ?1
DELETE FROM _push_devices WHERE id = (SELECT id FROM _push_devices WHERE user = ?1 ORDER BY last_seen_at, id LIMIT 1)
INSERT INTO _push_devices (id, user, platform, token, bundle, environment, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
-- the list
SELECT id, platform, bundle, environment, created_at, last_seen_at, disabled_at, disabled_reason FROM _push_devices WHERE user = ?1 ORDER BY created_at, id
-- the remove
DELETE FROM _push_devices WHERE id = ?1 AND user = ?2
DELETE FROM _push_devices WHERE id = ?1
-- the targets
SELECT d.id, d.user, d.platform, d.environment, d.bundle, d.token FROM _push_devices AS d JOIN users AS u ON u.id = d.user
 WHERE d.user IN (SELECT value FROM json_each(?1)) AND d.disabled_at IS NULL AND u.disabled = 0 ORDER BY d.id LIMIT ?2
SELECT d.id, d.user, d.platform, d.environment, d.bundle, d.token FROM _push_devices AS d JOIN users AS u ON u.id = d.user
 WHERE d.id IN (SELECT value FROM json_each(?1)) AND d.disabled_at IS NULL AND u.disabled = 0 ORDER BY d.id LIMIT ?2
-- the disable
UPDATE _push_devices SET disabled_at = ?1, disabled_reason = ?2 WHERE id = ?3 AND token = ?4 AND last_seen_at <= ?5 AND disabled_at IS NULL
```

  A register is one `system_write` transaction (the read, the delete or update, the cap and the insert); the clock is `self.timer.now_ms()`; the id is `random::ulid(now)`. The list of ids of `push_targets` is bound as `serde_json::to_string(ids)`. The disables are one `system_write`.
- No auth event is written; a move writes one `debug` line `push device moved` with no id and no token.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `TestAuth` with its `TestClock`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/push_devices.rs` (`TestAuth::start(SettingsPatch::default())`, users from `make_user("member")`; the iOS token `T1` = `"ab"` × 32, the Android token `"tok-1"`):
  - **D1 `register_list_and_remove`:** A registers `{ios, T1, org.example.app, sandbox}`: the view has a 26-character id, `platform ios`, `environment sandbox`, `createdAt == lastSeenAt == clock`; `push_devices(A)` is that one view; its JSON has no member that holds `abab`; `push_device_remove(Some(A), id)` is true, then false; the list is empty.
  - **D2 `the_same_token_keeps_its_row`:** a second register of `T1` by A after `clock.advance(1 s)` with `environment production`: the same id, `lastSeenAt` moved, `environment production`, and one row.
  - **D3 `a_token_moves_with_a_new_id`:** A registers `T1` (id `a1`); B registers `T1`: B's view has an id that is not `a1`; `push_devices(A)` is empty; `push_device_remove(Some(A), a1)` is false; `push_targets(Users([A]))` is empty and `push_targets(Users([B]))` has B's row with the token `T1`.
  - **D4 `the_21st_device_pushes_out_the_oldest`:** A registers 20 Android tokens, one each second; the 21st: 20 rows, and the first token is gone.
  - **D5 `the_checks`:** each refused with `invalid_request` whose message names the field and holds no value of the request: platform `web`; environment `staging`; `android` with `sandbox`; bundle `../x` and a bundle of 156 bytes; an iOS token of 63 hex, of 201 hex and with `g`; an Android token with a space and one of 1 025 bytes; with `apns_topic = Some("org.example.app")` an iOS bundle `org.other`. The twins: the limit lengths pass; an upper-case iOS token is stored in lower case (D3's `push_targets` shows it).
  - **D6 `targets_skip_disabled_devices_and_users`:** A with two devices, one disabled by `push_disable`: `Users([A])` gives one row. After a superuser write that sets A's `users.disabled = 1` (the test uses `system_write` with a static text), `Users([A])` is empty; `Devices([id])` is empty too. An unknown user id and an unknown device id add nothing. `limit` 1 with two live devices gives one row.
  - **D7 `a_disable_does_not_undo_a_new_registration`:** A has `T1` (id `i`); `started = clock.now_ms()`; `clock.advance(1 s)`; A registers `T1` again; `push_disable(started, [Disable { i, T1, "unregistered" }])` is 0 and the row is live. The twin: with no re-registration it is 1 and the view has `disabledAt` and `disabledReason == "unregistered"`; a disable with another token is 0.
  - **D8 `a_registration_clears_a_disable`:** a disabled row registered again is live (`disabledAt` null).
  - **D9 `a_deleted_user_loses_the_devices`:** A with two devices; the delete of A (the trigger): no row of A is left; B's device stays.
  - `crates/ferrobase-auth/tests/schema.rs`: the count becomes 19; `USER_ROWS_DELETED` gets `_push_devices`.
  - `crates/ferrobase-auth/tests/guard.rs`: **`raw_sql_cannot_read_push_devices`:** `raw(db, "SELECT token FROM _push_devices")` and an `UPDATE` of it from server code are refused by the guard; the twin is the read of a table that is not private.

- [ ] **Step 2: Add the names with wrong bodies** (the functions give `Ok` of an empty value or `false`; the DDL and the trigger line are not added yet) and run `cargo test -p ferrobase-auth --features test-support --test push_devices --test schema --test guard` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --features test-support --test push_devices --test schema --test guard --test whole --test config_secrets_table --test rotate_master`, `cargo test -p ferrobase-data --features test-support --test auth_scope --test system_write` (known-breakable: the private table list) — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (D1: no token in an answer; D3: a moved token gets a new id and leaves the old user; D6: disabled users and devices get nothing; D7: a re-registration is not undone; D9: the trigger; the guard test):

```bash
git add crates/ferrobase-auth
git commit -m "auth: the private table _push_devices and its functions"
```

## Stage C: the binary and server code

### Task 7: The keys `push.*` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/push_settings.rs`, `crates/ferrobase/tests/push_keys.rs`
- Modify: `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml` (`ferrobase-push`; dev-dependency with `test-support`), `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}`

**Interfaces:**
- Consumes: Tasks 1 and 3; facts F13, F30, F31.
- Produces:

```rust
// crates/ferrobase/src/push_settings.rs
/// The keys of the secrets.
pub const APNS_KEY: &str = "push.apns.key";
pub const FCM_ACCOUNT: &str = "push.fcm.serviceAccount";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushTransport { Capture, Send }
/// The settings of push (ruling 7). `Debug`: no value but the transport and the rate.
#[derive(Clone, PartialEq, Eq)]
pub struct PushSettings {
    pub transport: PushTransport,
    /// `push.apns.teamId`, `push.apns.keyId` and `push.apns.topic`, all three or none.
    pub apns: Option<ferrobase_push::apns::ApnsConfig>,
    pub sends_per_minute: u32,
}
impl Default for PushSettings { /* Capture, None, 600 */ }
impl PushSettings {
    pub const KEYS: &'static [KeySpec];   // 7 keys, 2 secrets
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<PushSettings>;
    /// The topic for the check of an iOS registration.
    pub fn apns_topic(&self) -> Option<&str>;
}
```

**Rules:**
- `KEYS`: `push.transport`, `push.apns.teamId`, `push.apns.keyId`, `push.apns.key` (`Place::Secret`), `push.apns.topic`, `push.fcm.serviceAccount` (`Place::Secret`), `push.sendsPerMinute`; each other one `Place::Deployment`.
- `resolve`: the model of `MailSettings::resolve` (fact F13). `push.transport` `capture` or `send`; `teamId` and `keyId` `^[A-Z0-9]{10}$`; `topic` `^[A-Za-z0-9][A-Za-z0-9._-]{0,154}$`; the three all or none (a refusal names the first missing key and the source of a key that is set); `sendsPerMinute` by `whole(…, 1, 100_000)`. A refusal: `"the setting {key} ({source}): {rule}"` with no value.
- `serve_settings::registry_with` chains `PushSettings::KEYS`; `dev_registry` ignores their env names. `Settings` (lib.rs) gets `pub push: push_settings::PushSettings` (the default for `dev` and `test-server`); `main.rs` resolves it next to `MailSettings`; `config_command::entries` resolves it, and `default_of` gets an arm for each key (`push.transport = capture`, `push.sendsPerMinute = 600`; the others "not set").

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; env values are given to `Layers` in the test or to a child with `Command::env`.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase/tests/push_keys.rs`: **K1 `the_defaults`:** no key: `Capture`, `None`, 600. **K2 `apns_keys_go_together`:** all three give `Some(ApnsConfig { … })`; `teamId` alone is refused, and the message names `push.apns.keyId`; `teamId` `team` (lower case), `keyId` of 11 characters, `topic` `a/b` are each refused with the key and its source, and the message holds no value (`team`, `a/b`). **K3 `transport_and_rate`:** `push.transport = fax` refused; `push.sendsPerMinute = 0` and `100001` refused; `send` with no APNs key is accepted. **K4 `a_secret_in_the_file_is_refused`:** a `ferrobase.toml` with `push.apns.key = "x"` stops `ferrobase config show --config <it>` with the message of 1e-1 (the key, `FERROBASE_PUSH_APNS_KEY`, `ferrobase config secret set`). **K5 `the_env_names`:** the child `ferrobase config show --data <d>` with `FERROBASE_PUSH_TRANSPORT=send` exits 0 and prints `push.transport = send  # the process environment`; with `FERROBASE_PUSH_TRANSPORTS=send` it exits 1 and names that env name.
  - `crates/ferrobase/tests/serve_settings.rs` `s3`: `keys.len()` gets `+ 7`, a `push.` count of 7, and the secret keys `["backup.s3.secretAccessKey", "files.s3.secretAccessKey", "log.sentry.dsn", "mail.smtp.password", "push.apns.key", "push.fcm.serviceAccount"]`.
  - `crates/ferrobase/tests/config_cli.rs` `x1`: 129 lines with ` = ` (124 and the 5 keys of `push.*` that are not secret), and the lines `push.apns.key: not set` and `push.sendsPerMinute = 600  # the default`.

- [ ] **Step 2: Add the names with wrong bodies** (`resolve` gives the defaults for each input; `KEYS` is complete, so the registry counts change) and run `cargo test -p ferrobase --features test-support --test push_keys --test serve_settings --test config_cli` — Expected: FAIL on the assertions of `push_keys`.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test push_keys --test serve_settings --test config_cli --test config_secret_cli --test settings --test dev_backend` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (K2: no value in a refusal; K4: a secret only from the env, `.env` or the store):

```bash
git add crates/ferrobase
git commit -m "ferrobase: the keys push.*"
```

### Task 8: The routes `/api/push/devices` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/push_http.rs`, `crates/ferrobase/tests/push_routes.rs`
- Modify: `crates/ferrobase/src/lib.rs` (the router of `serve` and `test-server`; `pub mod push_http;`), `crates/ferrobase/src/dev/session.rs` (the router of `dev`)

**Interfaces:**
- Consumes: Tasks 6 and 7; facts F26, F27.
- Produces:

```rust
// crates/ferrobase/src/push_http.rs
/// The most bytes of the body of a registration.
pub const DEVICE_BODY_BYTES: usize = 4096;
/// The routes of push devices: the auth service of now, the caller source, the clock, the topic and the plain HTTP rule.
pub struct PushRoutes {
    pub auth: Box<dyn Fn() -> Option<Arc<Auth>> + Send + Sync>,
    pub caller: Arc<dyn RouteCaller>,
    pub clock: Arc<dyn Clock>,
    pub apns_topic: Option<String>,
    pub plain_http: PlainHttpPeers,
}
/// `POST` and `GET /api/push/devices`, `DELETE /api/push/devices/{id}` (ruling 6).
pub fn router(routes: Arc<PushRoutes>) -> axum::Router;
```

**Rules:**
- Each handler: `admit`; `insecure_bearer` → `403 insecure_transport`; `bearer` (none → `401 invalid_token`, "sign in to register a push device"); `caller_with(caller, token, method)`; for `POST` and `DELETE` an identity with `mark` is `403 not_allowed` ("an impersonation session cannot change push devices"); the auth service from `(routes.auth)()` (none → `busy()`). `POST`: the `Content-Type` must start with `application/json` (else `400 invalid_request`); a declared `Content-Length` over `DEVICE_BODY_BYTES` is `400 invalid_request`; the body is read with `before(clock, 30 s, axum::body::to_bytes(body, DEVICE_BODY_BYTES))` (late → `closing(refuse(408, "request_timeout", …))`); `serde_json::from_slice::<NewPushDevice>` (a fault → `400 invalid_request`, "the body must be {platform, token, bundle, environment}"); then `push_device_register` on a blocking thread; the answer `{"device": view}`. `GET`: `{"devices": [...]}`. `DELETE`: the id must be 26 characters of the ULID alphabet (else `404 not_found`, the same answer as an unknown id); `push_device_remove(Some(user), id)`; true → `204`, false → `404 not_found`. An `AuthError` answers with its status and code; a join fault is `500 server_error` with a request id (the model of `sign_fault`).
- The router is merged in `serve` (lib.rs, after the file routes; `apns_topic` from `settings.push`) and in `dev` (`dev/session.rs`, next to the file routes; `dev` has no topic). An unread body is drained by the model of `finish_unread`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory a 0700 tempdir.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/push_routes.rs` (a scene: `TestAuth`, the push router on `127.0.0.1:0` with `into_make_service_with_connect_info`, `AuthRouteCaller::of`, a reqwest client with `no_proxy`; users A and B with sessions from `sign_in`):
  - **H1 `register_list_remove`:** A `POST {ios, "ab"×32, org.example.app, sandbox}` with `content-type: application/json` → `200 {device}` with no member that holds `abab`; `GET` → that device; `DELETE /api/push/devices/<id>` → `204`; `GET` → `[]`.
  - **H2 `own_only`:** B's `DELETE` of A's id → `404 not_found`, and A's row stays; an id `abc` → `404`; B's `GET` does not show A's row.
  - **H3 `the_token_moves`:** A and then B register the same token: A's `GET` is empty, B's has one device with another id; A's `DELETE` of the old id → `404`.
  - **H4 `bad_requests`:** no bearer → `401`; `content-type: text/plain` → `400`; a body of 4 097 bytes → `400`; a member `user` in the body → `400`; a bad platform → `400` with a message that names `platform`; each answer is JSON with `error.code`.
  - **H5 `impersonation_may_read_only`:** an impersonation session of an admin on A (`impersonation_session(A, admin)`): `GET` → `200`; `POST` and `DELETE` → `403 not_allowed`; A's rows are as before.
  - **H6 `api_token_scopes`:** an API token of A with `read` only: `GET` → `200`, `POST` → `403 insufficient_scope`; with `write`: `POST` → `200`.
  - **H7 `the_topic_check`:** a scene with `apns_topic = Some("org.example.app")`: an iOS bundle `org.other` → `400` that names `bundle`; Android `org.other` → `200`.
  - **H8 `the_routes_are_in_serve`** (in `crates/ferrobase/tests/push_serve.rs`, created here): `serve` of the example app; a user from `token_for`; `POST` and `GET` work; the twin `GET /api/push/nothing` → `404 not_found` JSON.

- [ ] **Step 2: Add the router with handlers that answer `500`** and run `cargo test -p ferrobase --features test-support --test push_routes --test push_serve` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test push_routes --test push_serve --test files_sign --test routes_http --test dev_backend` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (H2: own only, one answer for "not yours" and "none"; H3: a moved token; H5: impersonation reads only; H6: scopes; H4: the body bounds; H1: no token in an answer):

```bash
git add crates/ferrobase
git commit -m "ferrobase: the routes of push devices"
```

### Task 9: `push.send` in server code **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/push.rs`, `crates/ferrobase-js/src/web/push.js`, `crates/ferrobase-js/tests/push.rs`
- Modify: `crates/ferrobase-js/src/{side.rs,shared.rs,pool.rs,web.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/tests/{load.rs,quickjs_facts.rs}`, `client/src/server.d.ts`

**Interfaces:**
- Consumes: facts F18 to F21.
- Produces:

```rust
// crates/ferrobase-js/src/push.rs
/// The devices of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppPushTarget { Users(Vec<String>), Devices(Vec<String>) }
/// One send of server code (ruling 14). `Debug`: the target kind and counts only.
#[derive(Clone, PartialEq)]
pub struct AppPushRequest {
    pub target: AppPushTarget, pub title: Option<String>, pub body: Option<String>,
    pub data: std::collections::BTreeMap<String, String>, pub badge: Option<u32>, pub sound: Option<String>,
    pub collapse_key: Option<String>, pub ttl_seconds: Option<u32>,
}
/// The answer of a send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppPushCounts { pub sent: u32, pub failed: u32, pub disabled: u32 }
/// A refusal: a code that server code sees and a message with no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPushRefusal { pub code: &'static str, pub message: String }
pub type AppPushFuture = Pin<Box<dyn Future<Output = Result<AppPushCounts, AppPushRefusal>> + Send + 'static>>;
/// The push service of server code; the binary gives it (`PushService`).
pub trait AppPush: Send + Sync { fn send(&self, request: AppPushRequest) -> AppPushFuture; }

// crates/ferrobase-js/src/pool.rs
impl Pool { pub fn attach_push(&self, push: Arc<dyn AppPush>); pub(crate) fn push(&self) -> Option<Arc<dyn AppPush>>; }
```

**Rules:**
- `side.rs`: `SideKind::PushSend` (`"push.send"`); `side_kind`, `name`; **`takes_permit` includes `PushSend`**; `waits_on_a_peer` gives true; `SideContext` gets `push: Option<Arc<dyn crate::push::AppPush>>` (and its two literals, fact F18); `start_taken` gets the arm `Some(SideKind::PushSend) => match crate::push::prepare(text, context, taken)` with the shape of the `MailSend` arm. `shared.rs` `AttachedServices` gets `push`; `pool.rs` the field, `attach_push`, `push()`.
- `push.rs` `read(text)` re-reads each field: exactly one of `users` and `devices`, each the JSON text of an array of 1 to 100 (users) or 1 to 500 (devices) texts of 26 characters of the ULID alphabet, with no repeat; `title`, `body`, `sound`, `collapseKey` texts; `data` the JSON text of an object of at most 64 pairs of texts (at most 16 KiB of text); `badge` and `ttlSeconds` integers ≥ 0 that fit `u32`. A fault is `invalid_request` that names the field and holds no value. The finer rules (ruling 10) are the binary's (`PushMessage::new`). `prepare`: no service → `unavailable_here("push needs a server")`; no permit → `limit_exceeded` ("a call has too many sends, mails or fetches in flight"); the work holds the permit until the service answers; the answer text is `{"sent": n, "failed": n, "disabled": n}`.
- `web/push.js`: the model of `web/mail.js` (fact F20). `PUSH_OPTIONS = ['users', 'devices', 'title', 'body', 'data', 'badge', 'sound', 'collapseKey', 'ttlSeconds']`; an other own key is `invalid_request`; each option an own data property; `users` and `devices` arrays of well-formed strings, copied into `nullList()` and sent as `JSONStringify` of the copy; `data` a plain object whose own enumerable string keys hold well-formed strings, copied into `{ __proto__: null }` and sent as `JSONStringify`; `badge` and `ttlSeconds` integers (`NumberIsInteger`, ≥ 0); the request `sideRequest('push.send', newSideHandle(), { users, devices, title, body, data, badge, sound, collapseKey, ttlSeconds })` with `null` for each absent field. `pushSend(options)` calls `checkTimers('push.send')` first and is not an async function; `sendPush(options)` is. The answer is `{ sent, failed, disabled }`.
- `server_module.js`: `export const push = ObjectFreeze({ send: pushSend })` after `mail`. `web.rs`: `web/push.js` after `web/mail.js` in both lists. `client/src/server.d.ts`: `export const push: { send(options: PushSendOptions): Promise<{ sent: number; failed: number; disabled: number }> }` with `PushSendOptions` (`users?: string[]; devices?: string[]; title?: string; body?: string; data?: Record<string, string>; badge?: number; sound?: string; collapseKey?: string; ttlSeconds?: number`).
- `tests/load.rs:519`: `declared.len() == 16`. `tests/quickjs_facts.rs:346`: `globalThis.mailSend = globalThis.pushSend = () => {}`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the timer of the database is held and moved only by the test.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-js/tests/push.rs` (the model of `tests/mail.rs`: a recording `AppPush` with `hold`/`release`/`arrived(n)`, which answers `{sent: <devices or users count>, failed: 0, disabled: 0}`):
  - **J1 `send_to_users`:** a job runs `await push.send({ users: [U1, U2], title: 'Hi', data: { room: 'r1' }, badge: 2, ttlSeconds: 60 })` and records its answer: the service got `Users([U1, U2])`, `title Hi`, data `{room: r1}`, badge 2, ttl 60; the answer is `{sent: 2, failed: 0, disabled: 0}`.
  - **J2 `the_checks_in_js_and_in_rust`:** each throws `invalid_request` and the service gets nothing: both `users` and `devices`; neither; `users: []`; 101 users; a user id `x`; `data: { a: 1 }`; `data` with a getter; `badge: -1`; `badge: 1.5`; an option `topic`. The Rust half refuses a hand-made request text (a test of `read` in `push.rs`'s unit tests) with `users` as an array and not as text, with 501 devices, and with a repeated id.
  - **J3 `no_toJSON_rewrites_the_request`:** `data` whose prototype has `toJSON`, `Array.prototype.toJSON` set by the app on `users`: the service gets the values of the own properties.
  - **J4 `unavailable_here`:** `push.send` at the load, in a hook, in a transaction and in a migration step throws `unavailable_here`; the service gets nothing.
  - **J5 `it_takes_an_in_flight_permit`:** with the service held, a call starts 8 `push.send` and then 1 `fetch` to a test host: the fetch is refused with `limit_exceeded` while the 8 wait; after `release()` the 8 answer. The twin: 7 sends and then a fetch: the fetch is not refused for the permit.
  - **J6 `no_service`:** a pool with no `attach_push`: `unavailable_here` with "push needs a server".
  - `tests/load.rs` (16 declared exports) and `tests/quickjs_facts.rs` (the stub) are updated.

- [ ] **Step 2: Add the names with wrong bodies** (`prepare` answers `unavailable_here` for each request; `takes_permit` does not have `PushSend` yet) and run `cargo test -p ferrobase-js --features test-support --test push --test load --test quickjs_facts` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test push --test mail --test fetch --test side_requests --test load --test quickjs_facts --lib`, `pnpm --dir client typecheck`, `pnpm --dir client exec vitest run tests/server-types.test.ts` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (J2: each field checked in JS and again in Rust; J3: null-prototype copies; J4: no send in a transaction, hook, load or migration step; J5: a counted kind):

```bash
git add crates/ferrobase-js client/src/server.d.ts
git commit -m "js: push.send of server code, a counted side request"
```

### Task 10: The push service in `serve`, `dev` and `test-server` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/push_service.rs`, `crates/ferrobase/src/rate_window.rs`, `crates/ferrobase/tests/push_send.rs`
- Modify: `crates/ferrobase/src/backend.rs` (`finish_backend`, `Backend::push`), `crates/ferrobase/src/lib.rs` (the start warnings, the stop, `pub mod push_service; pub mod rate_window;`), `crates/ferrobase/src/mail_service.rs` (uses `rate_window::RateWindow`; its unit test moves), `crates/ferrobase/src/dev/session.rs` (the call of `finish_backend`), `crates/ferrobase/src/test_server.rs` (if it builds `Settings`), `crates/ferrobase/tests/push_serve.rs` (two tests)

**Interfaces:**
- Consumes: Tasks 1 to 9; facts F14 to F16, F25, F32.
- Produces:

```rust
// crates/ferrobase/src/rate_window.rs
/// A fixed window of 60 s from its first count, on the clock of the database (1e-3 ruling 19; 1e-7 ruling 15).
#[derive(Default)]
pub struct RateWindow { /* start: Option<i64>, used: u32 */ }
impl RateWindow {
    /// Counts `count` at `now`; false (and nothing counted) when they do not fit in `limit`.
    pub fn take(&mut self, now: i64, count: u32, limit: u32) -> bool;
}

// crates/ferrobase/src/push_service.rs
/// A secret of push from the secrets of the auth service (ruling 17). `Debug`: the key only.
pub struct AuthPushSecret { /* key: &'static str, auth: Weak<Auth> */ }
impl AuthPushSecret { pub fn of(auth: &Arc<Auth>, key: &'static str) -> Arc<AuthPushSecret>; }
impl ferrobase_push::secret::PushSecret for AuthPushSecret { /* generation: *auth.secrets().changes().borrow(); read: Secrets::get */ }
/// The two secrets of the service.
pub struct PushSecrets { pub apns: Arc<dyn PushSecret>, pub fcm: Arc<dyn PushSecret> }
/// The push of one backend: the `Pusher`, the devices of the auth service, the rate.
pub struct PushService { /* pusher, auth: Weak<Auth>, settings, clock, rate: Mutex<RateWindow> */ }
impl PushService {
    /// The service of `serve` and `dev`: the endpoints of Apple and Google, the secrets of `auth`.
    pub fn open(settings: &PushSettings, data: &Path, auth: &Arc<Auth>, clock: Arc<dyn Clock>) -> anyhow::Result<Arc<PushService>>;
    /// The same with other endpoints, secrets and limits (the tests).
    pub fn open_with(settings: &PushSettings, data: &Path, auth: &Arc<Auth>, clock: Arc<dyn Clock>, endpoints: Endpoints,
                     secrets: PushSecrets, limits: PushLimits) -> anyhow::Result<Arc<PushService>>;
    /// One send (ruling 14): the order of the rules below.
    pub async fn send(&self, request: AppPushRequest) -> Result<AppPushCounts, AppPushRefusal>;
    pub fn captured(&self) -> Vec<ferrobase_push::capture::CapturedPush>;
    pub fn transport(&self) -> &'static str;
    pub fn auth(&self) -> Option<Arc<Auth>>;
}
impl AppPush for PushService { /* Box::pin of `send` on a clone of the Arc */ }
/// The warnings of each start of `serve` (rulings 11 and 17).
pub fn warn_at_start(settings: &PushSettings, public_host: &str, auth: &Auth);
```

**Rules:**
- `RateWindow::take(now, count, limit)`: the window of 1e-3 with a count: `open` as before; when `used + count > limit` give false and count nothing; else add. `mail_service.rs` calls `take(now, 1, limit)`; its unit test moves to `rate_window.rs` with one more case (a count of 3 in a limit of 4 after 2 is refused, and 2 fits).
- `open`: `Endpoints::apple_and_google()` and `PushSecrets { apns: AuthPushSecret::of(auth, APNS_KEY), fcm: AuthPushSecret::of(auth, FCM_ACCOUNT) }`, `PushLimits::default()`. `open_with`: `Capture` → `Capture::open(data)` (an error stops the start with the path); `Send` → `Apns::new` when `settings.apns` is `Some`, `Fcm::new` always (a missing secret fails each Android device at the send: ruling 17). It is synchronous and runs in `finish_backend` after `open_auth` (it needs the service), under the data-directory lock.
- `send(request)` in this order: (1) `PushMessage::new` of the fields (`invalid_request` with the `MessageError` text); (2) the devices: `push_targets` on a blocking thread with `limit = MAX_DEVICES_PER_CALL + 1`; more than 500 → `limit_exceeded` ("a send reaches at most 500 devices"); (3) the rate: `take(now, devices, sends_per_minute)` → else `rate_limited` ("server code sends at most N pushes a minute (push.sendsPerMinute)"); (4) `started = clock.now_ms()`; the fan-out; (5) the outcomes with `Invalid` → one `push_disable(started, …)` on a blocking thread (an error of it is one `error` line `event = "push_disable_failed"` and the counts still answer); (6) the counts; one `warn` line `event = "push_failed"` with `failed`, `disabled`, `platform` (`ios`, `android` or `both`) and `code` (the code of the first failure) when `failed + disabled > 0`, else one `debug` line with the counts. No device of a user: `{0, 0, 0}` and no log line. The service gone (`Weak::upgrade` is `None`) → `unavailable_here` ("the server is stopping").
- `finish_backend` gets `push_settings: &PushSettings`; after `open_auth` it opens the service and calls `pool.attach_push(push.clone())`; `Backend` gets `push: Arc<PushService>`. `dev` passes `PushSettings::default()`; `serve` passes `&settings.push` except with `harness` (test-server), which passes the default. `lib.rs` calls `push_service::warn_at_start(&settings.push, &public_host, &auth)` next to the mail warnings (not for `test-server`), and the stop drops `push` with `mail` (no task to end: a send in progress ends with its call).
- `warn_at_start`: `capture` and a public host that is not a loopback host → `warn` "push.transport is capture: this public server sends no push"; `send` with `apns` set and no `push.apns.key` → `warn` that names the key; `send` with no `apns` and no `push.fcm.serviceAccount` → `warn` "push.transport is send and no push service is set up". The reads are synchronous (the start is).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory a 0700 tempdir; the clock is the `TestClock` of `TestAuth`; the APNs server has a certificate of the dev CA (`DevCa::load_or_create` in a 0700 tempdir, `server_certificate(&[ServerName::Dns("localhost")], now)`, `dev::tls::server_config`, ALPN set by the server), the FCM server is plain HTTP on `127.0.0.1`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/push_send.rs` (`TestAuth`; users A and B with devices registered through `push_device_register`; `PushService::open_with` with `PushTransport::Send`, `apns: Some(…)`, the endpoints of the two test servers, `Roots::Only([dev CA])`, the secrets `AuthPushSecret::of(auth, "probe.secret")` for APNs (the one secret key of the test registry, fact F20a of the 1e-3 facts) and a `StaticSecret` for FCM):
  - **P1 `a_send_to_users_reaches_both_services`:** A has one iOS and one Android device, B one iOS: `send(Users([A, B]))` with a title → `{sent: 3, failed: 0, disabled: 0}`; the APNs server saw two requests over `HTTP_2` with the dev CA chain, the FCM server one.
  - **P2 `a_410_disables_the_device_in_the_same_call`:** A's iOS token answers `410`: the answer is `{sent: 1, failed: 0, disabled: 1}` (A's Android sent); **before the next statement of the test**, `push_devices(A)` shows the iOS row with `disabledReason == "unregistered"`; a second send reaches only the Android device. `BadDeviceToken` gives `bad_token`; FCM `UNREGISTERED` disables the Android row.
  - **P3 `a_re_registration_during_the_send_is_kept`:** the APNs server holds; the send starts (`held_reach(1)`); the clock advances 1 s; A registers the same iOS token again; the server is set to `410` for it and released: the answer has `disabled: 1`, but the row is live (`disabledAt` null).
  - **P4 `a_moved_token_follows_its_new_user`:** A's token moves to B (B registers it): `send(Users([A]))` is `{0, 0, 0}` and the servers saw nothing; `send(Users([B]))` reaches it.
  - **P5 `limits_and_rate`:** `send(Users(<26 users>))` where each user has 20 Android devices (520 rows made with `push_device_register`, the capture transport) → `limit_exceeded` and nothing captured; the twin with 25 users (500 devices) sends 500; `sendsPerMinute` 3: a send to 2 devices passes, then a send to 2 is `rate_limited` with no request, then after `clock.advance(60 s)` it passes. A message with a body of 5 000 bytes → `invalid_request` with no request and no rate count (the next send of 3 devices passes).
  - **P6 `a_secret_set_while_running`:** the first send makes a provider token; the test sets `probe.secret` through `auth.secrets().set(...)` to the PEM of a second EC key and the server's key to its point: the next send is `Sent` with a new `kid`-checked token (the old token is not used again: the server would answer `403` for it).
  - **P7 `disabled_users_get_nothing`:** A is disabled (`users.disabled = 1` by a static `system_write` of the test): `send(Users([A]))` is `{0, 0, 0}`.
  - **P8 `no_secret_or_value_in_the_log`:** under `Capturing::start` after `keep_call_sites_open()`, the sends of P2 with the title `mk-p8-title` and the data `{"k": "mk-p8-data"}` and the token `ab`×32: one `warn` line `push_failed` with `disabled == "1"` and `platform`; no line holds `mk-p8`, `abab`, `BEGIN`, `https://` or `fcm-access-`.
  - **P9 `capture_keeps_the_last_100`:** `PushTransport::Capture`: a send to A's two devices gives `{sent: 2, …}`, `captured()` has two entries with A's id and no token, and `<data>/captured-push.jsonl` has mode 0600 and two lines.
  - In `crates/ferrobase/tests/push_serve.rs`: **V1 `a_route_of_the_app_sends_a_push_to_the_capture_file`:** the example app with a route (a fixture copy with one more file `server/routes/push.ts` that calls `push.send({ users: [<the caller>], title: 'Hi' })` and answers its result); `serve`; the user registers a device (H8's request); the route answers `{sent: 1, failed: 0, disabled: 0}`; after the orderly stop, `captured-push.jsonl` has one line with the device id and no token. **V2 `capture_on_a_public_host_warns`:** `serve_command_public` with `https://push.example`: stderr has "push.transport is capture: this public server sends no push"; the twin on `http://localhost` has no such line.

- [ ] **Step 2: Add the names with wrong bodies** (`send` answers `{0, 0, 0}` with no work; `open_with` opens nothing) and run `cargo test -p ferrobase --features test-support --test push_send --test push_serve` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test push_send --test push_serve --test push_routes --test mail_app --test mail_serve --test dev_backend --test serve --test test_server --lib` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (P2: disabled in the same call; P3: a re-registration is not undone; P4: a moved token; P5: the bounds before any request; P6: a new secret at once; P7: disabled users; P8: no secret, token or value in the log):

```bash
git add crates/ferrobase
git commit -m "ferrobase: the push service of serve, dev and test-server"
```

### Task 11: The control ops and `ferrobase push`

**Files:**
- Create: `crates/ferrobase/src/server_ops.rs`, `crates/ferrobase/src/push_command.rs`, `crates/ferrobase/tests/push_cli.rs`
- Modify: `crates/ferrobase/src/lib.rs` (the hook of `serve` and `test-server`), `crates/ferrobase/src/backup_service.rs` (`BackupOps` stays, as the part of the hook for backups), `crates/ferrobase/src/dev/session.rs` (the hook of each dev backend), `crates/ferrobase/src/main.rs` (`Command::Push`)

**Interfaces:**
- Consumes: Tasks 6 and 10; facts F28, F29.
- Produces:

```rust
// crates/ferrobase/src/server_ops.rs
/// The extra ops of the server (ruling 20): the backup ops when a backup service runs, the push ops when a push service
/// runs. An op whose service is not here is `unknown_op`.
pub struct ServerOps { pub backup: Option<Arc<BackupService>>, pub push: Option<Arc<PushService>> }
impl ExtraOps for ServerOps {
    fn names(&self) -> &'static [&'static str] { &["backup.now", "backup.list", "push.devices", "push.remove", "push.test", "push.captured"] }
    fn run<'a>(&'a self, actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a>;
}

// crates/ferrobase/src/push_command.rs
pub enum PushCommand {
    Devices { user: String }, Remove { id: String }, Test { user: String, title: Option<String>, body: Option<String> }, Captured,
}
pub async fn run(data: &Path, json: bool, command: PushCommand) -> anyhow::Result<Outcome>;
```

**Rules:**
- `server_ops.rs`: `backup.*` → `BackupOps(service).run(...)`; `push.devices {user}` → `resolve_user` then `push_devices` (blocking) → `{devices}`; `push.remove {id}` → `push_device_remove(None, id)` → `{removed}`; `push.test {user, title?, body?}` → `resolve_user`, then `PushService::send(Users([id]))` with the title (default `Test`) and body (default `A test push from ferrobase`) → the counts; `push.captured {}` → `{transport, pushes}`. Arguments with another member are `invalid_request`. A refusal of the service maps to an `AuthError` with its code and a 400 (`rate_limited` 429).
- `lib.rs`: `serve` sets `ServerOps { backup: Some(..), push: Some(backend push) }` in place of `BackupOps`; `test-server` sets `ServerOps { backup: None, push: Some(..) }`; `dev/session.rs` sets it on each backend's auth service before `start_control`. The refusal of `set_extra_ops` still stops the start with its message.
- `push_command.rs`: the model of `backup_command::now` (fact F29) with the socket only: `Reach::Direct(lock)` → drop the lock and fail with `server_not_running` ("this command needs the running server"). The text output: `devices` one line for each device (`<id>  <platform>  <environment>  <bundle>  seen <RFC 3339>  [disabled <reason>]`), `remove` `removed` or `no such device`, `test` `sent N, failed N, disabled N`, `captured` one line for each push (`<RFC 3339>  <platform>  <device>  <payload JSON>`). `--json` prints the result of the op. `main.rs`: `ferrobase push devices --user <u>`, `push remove <id>`, `push test --user <u> [--title] [--body]`, `push captured`, each with `--data` and `--json`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory a 0700 tempdir; the server is a child process that the test stops in order.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/push_cli.rs` (`serve` of the example app; a user from `token_for`; a device registered through the route):
  - **L1 `devices_test_captured_remove`:** `ferrobase push devices --user <email> --json` lists the device with no token; `push test --user <email>` prints `sent 1, failed 0, disabled 0`; `push captured --json` has one push with that device id and the title `Test`; `push remove <id>` prints `removed`, and `devices` is empty after it.
  - **L2 `no_server`:** each of the four commands on a stopped data directory exits 1 with `server_not_running` and makes no file in the data directory.
  - **L3 `backup_ops_still_work`:** on the same `serve`, `ferrobase backup now --json` exits 0 (the hook serves both).
  - **L4 `unknown_user`:** `push devices --user nobody@x.example` exits 1 with `not_found`.
  - **L5 `the_test_server_has_the_push_ops`:** `start_test_server`: `push captured --json` exits 0 with an empty list; `backup now` there exits 1 with `unknown_op`.

- [ ] **Step 2: Add the command and the hook with ops that answer `unknown_op`** and run `cargo test -p ferrobase --features test-support --test push_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test push_cli --test backup_cli --test backup_service --test auth_cli --test test_server --test dev_backend` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase
git commit -m "ferrobase: the push ops and the command ferrobase push"
```

### Task 12: The client helper `auth.push`

**Files:**
- Create: `client/src/auth/push.ts`, `client/tests/auth-push.test.ts`
- Modify: `client/src/auth/http.ts` (`RouteRequest.api`, `callRoute`), `client/src/auth/index.ts` (`push` on the auth object and its type)

**Interfaces:**
- Consumes: Task 8; fact F36.
- Produces:

```ts
// client/src/auth/http.ts
export interface RouteRequest {
    method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
    path: string
    body?: unknown
    bearer?: string
    credentials?: 'omit'
    /** `push`: the request goes to `/api/push<path>` in place of `/api/auth<path>`. */
    api?: 'push'
}

// client/src/auth/push.ts
export interface PushDevice {
    id: string
    platform: 'ios' | 'android'
    bundle: string
    environment: 'production' | 'sandbox'
    createdAt: number
    lastSeenAt: number
    disabledAt: number | null
    disabledReason: string | null
}
export interface NewPushDevice { platform: 'ios' | 'android'; token: string; bundle: string; environment: 'production' | 'sandbox' }
export interface PushHelpers {
    /** Registers the push token of this device for the signed-in user (a token of another user moves to this user). */
    registerDevice(device: NewPushDevice): Promise<PushDevice>
    /** The devices of the signed-in user. */
    devices(): Promise<PushDevice[]>
    /** Removes one device of the signed-in user. Call it before `signOut` on a shared device. */
    removeDevice(id: string): Promise<void>
}
export function pushHelpers(authed: (request: RouteRequest) => Promise<unknown>): PushHelpers
```

**Rules:**
- `callRoute` builds `` `${base}/api/${request.api ?? 'auth'}${request.path}` ``. The helpers call `authed({ api: 'push', method, path: '/devices' | `/devices/${encodeURIComponent(id)}`, body })`; each answer is checked (`isObject`, the members and their types) and a bad one throws `FerrobaseError('invalid_message', …)`, the model of `mfa.ts`. `index.ts`: `push: pushHelpers(authed)` on the object that `createAuth` gives, and `push: PushHelpers` in the `Auth` type. `signOut` does nothing for push (ruling 21).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the server is the `ferrobase-test` server of `client/tests/auth-server.ts`.

- [ ] **Step 1: Write the failing test** `client/tests/auth-push.test.ts`: two users signed in with two auth objects on one test server: **CP1** A `registerDevice({ios, 'ab'.repeat(32), 'org.example.app', 'sandbox'})` gives a device with no `token` member; `devices()` has it; **CP2** B registers the same token: A's `devices()` is empty, B's has one; **CP3** B `removeDevice(id)` and `devices()` is empty; A `removeDevice(<B's old id>)` rejects with the code `not_found`; **CP4** `registerDevice({platform: 'web', …})` rejects with `invalid_request`.

- [ ] **Step 2: Run** `pnpm --dir client exec vitest run tests/auth-push.test.ts` with `push` absent — Expected: FAIL (the assertions on `auth.push`).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `pnpm --dir client typecheck`, `pnpm --dir client exec vitest run tests/auth-push.test.ts tests/auth.test.ts tests/auth-helpers.test.ts` — Expected: PASS. Then the last commands (the Rust commands too: no Rust file changed, so they pass as before).

- [ ] **Step 5: Commit:**

```bash
git add client
git commit -m "client: auth.push, the helper of the push device routes"
```

## Stage D: the end

### Task 13: The documents and the full suites

**Files:**
- Modify: `README.md` (a new section `## Push` after `## Email`: the transports, the keys with an example `ferrobase.toml`, `ferrobase config secret set push.apns.key --value-file AuthKey_XXXX.p8` and `push.fcm.serviceAccount --value-file service-account.json`, the env names, the routes with examples (`curl` with a bearer), the token that moves, the 20 devices, the client helper (`auth.push.registerDevice`, and `removeDevice` before `signOut`), `push.send` with an example of a job, the answer and the error codes, the payload limits, the background push, the capture file and `ferrobase push captured`, `ferrobase push devices|remove|test`, what a disabled device is and how the app brings it back; `## Limits and flags` gets the bounds of rulings 5, 10, 12 and 15), `crates/ferrobase/tests/readme.rs` (`the_readme_has_a_push_section`: each key of `PushSettings::KEYS`, `/api/push/devices`, `push.send`, `captured-push.jsonl`, `ferrobase push captured`, `registerDevice`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-7 built, with its plan and facts; a new section "11.1.1 Changes made during the build" that lists, one line each, the rulings of this plan that changed or settled the text of section 11.1 and of section 14 (rulings 2 to 21: `http2` and `.http1_only()` on the other clients, `rsa` for the PKCS #1 key, the table checks, the 20 devices and the new id of a moved token, the impersonation rule, `push.sendsPerMinute`, the answer `{sent, failed, disabled}`, the payload limits of both services for each call, the disable that keeps a re-registration, the capture line with no token, the endpoints that only tests change, the hook `ServerOps`, the command, the client helper), and the lines that the implementers of Tasks 1 to 12 report as "the build changed this"; section 14: the `reqwest` line says `http2` with `.http1_only()` on the other clients, a new line `rsa` 0.10 (in the lock already)), `docs/specs/2026-11-30-ferrobase-design.md` (the 1e row of section 12 says "1e-1 to 1e-7 built" and names this plan). No change of `.github/workflows/ci.yml` is needed: its `cargo test --workspace` step runs `ferrobase-push`, whose dev-dependency turns on its `test-support` (fact F37).

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README text and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time (the controller, on the Linux machine).** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support,ferrobase-s3/test-support,ferrobase-backup/test-support,ferrobase-push/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the push of part 1e-7"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the six items of "For the owner", and what is not proved: a send to the real APNs and FCM services (the tests use the in-process servers with a test CA and fixed test keys; Apple's and Google's answers are taken from their documents), the system roots of the push clients on a real host (the tests use `Roots::Only`), APNs answers that the plan does not map (for example `TooManyProviderTokenUpdates` is a failure `auth`), a real phone that gets a notification (the app's native module is not part of 1e), and the behaviour of HTTP/2 flow control under 500 devices (the test servers answer at once or when released).

## Self-review record

- Spec coverage (section 11.1): the table `_push_devices` with its columns, unique `(platform, token)`, a private table of auth, the delete trigger (Task 6: D1, D9, the schema and guard tests); `POST /api/push/devices` with the move of a token, `GET` own, `DELETE` own (Task 6: D3; Task 8: H1 to H3); APNs over HTTP/2 with an ES256 provider token of `jsonwebtoken` made again each 50 minutes, the four keys (Task 3: A1, A3; Task 7: K2); FCM HTTP v1 with the secret service account, an RS256 grant, the token kept until 5 minutes before its end (Task 4: F1, F2); a device that APNs calls `410` or `BadDeviceToken`, or FCM `UNREGISTERED`, disabled in the same step (Task 3: A4; Task 4: F4; Task 10: P2); `push.transport` capture (default, `captured-push.jsonl`, 0600, the last 100) or send (Task 5: C1 to C3; Task 7: K1; Task 10: P9, V1); `push.send({users | devices, title, body, data, badge, sound, collapseKey, ttlSeconds})` with a count of sent, failed and disabled (Task 9: J1; Task 10: P1); the tests of the spec: a test APNs server (HTTP/2, TLS with the dev CA) and a test FCM server in `test-support` (Task 2; Task 10 uses the dev CA), a 410 disables the device (P2), a token of another user moves (D3, H3, P4), the JWT renews at its time on the test clock (A3). Section 2: CLI commands and control-socket ops (Task 11), the client helper (Task 12). Section 14: `reqwest` `http2` (Task 1), `jsonwebtoken` (Tasks 3, 4). Ruling 32: no `a2`, no `fcm_v1` (Task 1). Ruling 33: the private table reached through routes (Tasks 6, 8).
- The rules of the brief: no `unwrap` on production paths, no SQL from a variable (Task 6: the statements are static; ids by `json_each`), no `unsafe`; tests first with the red on an assertion; no sleeps (held servers, a `TestClock`); no random tests (fixture keys); the three clippy runs and `fmt`; private tempdirs 0700 and files 0600; owned clients with no proxy, no redirect and deadlines (Tasks 3, 4); no reqwest error or URL formatted (A9, F8, P8); Sentry only the static call site (ruling 18); no new `ferrobase-data` entry (fact F35); null-prototype requests (Task 9: J3); files edited with Edit and Write only.
- Names: the table "Names that the tasks share" was checked against each Interfaces block: `PushMessage::{new, is_background, apns_body, apns_headers, fcm_body, fcm_message_without_token}`, `MessageParts`, `Endpoints::{apple_and_google, check}`, `PushSecret::{generation, read}`, `StaticSecret::{new, set}`, `before`, `Apns::{new, send, provider_token}`, `Fcm::{new, send, access_token}`, `ServiceAccount::{parse, project_id}`, `Capture::{open, write, last, path}`, `Pusher::{new, transport_name, captured, push}`, `PushTarget`, `Outcome`, `Auth::{push_device_register, push_devices, push_device_remove, push_targets, push_disable}`, `PushSettings::{KEYS, resolve, apns_topic}`, `PushRoutes`, `push_http::router`, `AppPush::send`, `Pool::attach_push`, `RateWindow::take(now, count, limit)`, `PushService::{open, open_with, send, captured, transport, auth}`, `AuthPushSecret::of`, `ServerOps`, `push_command::run`, `pushHelpers`.
- The Review Focus lines each have a test: D3/H3/P4; H5/H6; D7/P3; A5/F6/P6; M4.
