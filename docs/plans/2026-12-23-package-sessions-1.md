# A session from a package route (package-sessions, PR 1; TinyCld G10) Implementation Plan

> Ruling (b), 2026-12-23: the capability `sessions` is removed. R5, R6 and Task 4 are superseded; see spec 22b.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

Spec: `docs/plans/2026-12-23-package-sessions-design.md` (binding: rulings R1-R21, controller answers Q1-Q7, TinyCld points T1-T5) and `docs/specs/2026-12-10-auth-1c-design.md` (this plan changes sections 5.1, 5.2, 7.1, 12, 14.2, 19.3, 21, 22a, 23, 24, 25). Also read: `docs/specs/2026-12-14-packages-4-design.md` (capabilities, spec 16.3) and `docs/specs/2026-12-06-js-runtime-3-design.md` (codes, ruling 23).

**Goal:** A route of a package starts a session of the new kind `package` for a user that proved an email in the same call (or for a demo user the package owns), and the session can do nothing in `/api/auth` but refresh, sign out, read itself and its own row.

**Architecture:** A new session kind `package` runs through sync, data and auth like `impersonation`. The JS host gets an email-proof branch in the existing `code.issue` primitive and two side requests (`auth.users.ensure`, `auth.sessions.start`), which a new trait `AppSessions` serves; the binary implements it over `Auth`. The proof lives in a per-attempt slot of `RouteScope`; the started session lives in a per-call `RouteSessionSlot` that the HTTP layer of routes makes and reads after the answer, to add the cookie or to end the session.

**Tech Stack:** Rust (rusqlite, axum, tokio), QuickJS server module (`server_module.js`), TypeScript client (`@ferrobase/client`), vitest.

## Global Constraints

### Binary values (copied from the design)

- Kind text: `package` (`_sessions.kind`, JWT `knd`, `session.kind`). `session.mfa` is false for it. Any other unknown kind text is refused (fail closed), never mapped to `user`.
- `_sessions` new columns: `package` (the package name) and `reason` (1-200 bytes, printable, no control or line characters). `install` refuses an older `_sessions` shape with `storage` and the text `the table _sessions has an older shape (no package); start with a new data directory`.
- `proved_at` of a package session is written as 0.
- Routes a package session may call in `/api/auth`: R3 (refresh), R4 (sign-out), R6 (me), R9 (own sessions, own row only). Each other route: `not_allowed` 403, checked by the guard before the body.
- Manifest: `capabilities: { sessions: { start: [roles, 1+], create?: role, demo?: true | { maxStartsPerHour?: number } } }`. `Capability::Sessions`, name `sessions`, given by `--grant <pkg>:sessions`; automatic (state `App`) for an app package; shown in the grant listing for both. Missing grant at a call: `capability_missing`.
- Role bounds (install AND each call): each role of `start` and `create` is in `auth.roles`, not in `auth.managerRoles`, not `auth.firstRole`; `create` is in `start`. Install refuses `grant_invalid`; a call with stale settings refuses `invalid_target`. A superuser is never a target.
- `codes.issue({purpose, subject, ttl, proof: 'email', mail: {subject, text, html?}})`: `subject` must be an email (stored in its auth normal form, spec 5.3; `invalid_email` otherwise); ttl at most 15 minutes; `text` and `html` (when given) each hold one `{code}` place (else `TypeError`); the server mails the code; the answer is `{id}` only.
- Proof slot: `(package, email)` from a successful `codes.redeem` of an email-proof code, in the current route call attempt only; not visible to another request, an `after()` task, a job, a hook or a retry attempt.
- `ensure({ email, name? })` → `{ user: {id, role, name, email}, created }`; needs a proof slot with exactly that normal-form email, else `proof_required` 403. Found: returned as is, no change. Not found: role = `create`, `email_verified` true, `name` = given (1-200) or the local part of the email, `_credentials` row with the email and no password and `package_made_at`, event `user.created` with actor `package:<name>` and detail `{package, email}`.
- `start(userId, { reason, ttlMs? })`. One start per call (a second is `conflict`). In ONE writer transaction it reads the user again and refuses, in this order (R13, verbatim):
  `not_found` (missing or deleted) → `user_disabled` → `invalid_target` (superuser, role not in `start`, manager role, `firstRole`) → `proof_required` (R9/R10) → `mfa_enrolled` 403 (a confirmed TOTP) → `mfa_required` 403 (`requireMfa` on) → `password_change_required` 403 (reserved: the check is added when that state exists; F7) → `insecure_transport`. Then it inserts the session and the event `session.package_start` with `{package, reason, proof: 'email'|'demo'}`, actor `package:<name>`.
- Before that transaction (request-level, as the sign-in CSRF check): a browser start (the request has `Origin`) needs the app's own `Origin`, else `origin_refused` 403 — the code that the guard of `/api/auth` gives a foreign `Origin` or a `Sec-Fetch-Site` other than `same-origin`/`none` (`crates/ferrobase-auth/src/http/guard.rs:47-49`, `:91-100`; controller ruling 2026-12-23, replaces R16's `forbidden`). R11 refusals (`unavailable_here`) and the grant (`capability_missing`) come first of all.
- No-proof start: allowed only when `users.demo_package` = the calling package AND the grant has `demo`.
- `ttlMs`: 5 minutes (300000) to `auth.sessionMaxDays`; `expires_at` = min(now + ttl, the absolute limit). Idle limit as for `user`. Absent: the normal limits.
- Answer: `{accessToken, expiresAt, user, session}` plus `refreshToken` only when the request has no `Origin`. Browser: Rust appends the `__Host-fb_refresh` cookie of THIS start to the route's answer. Route throws or answers 5xx: Rust ends the session (reason `route_failed`) and sends no cookie.
- Calls only in a route call, outside a transaction, hook, guard or `after()` (`unavailable_here` otherwise). Not in RPC, jobs, cron, listeners or seeds. The route may be public.
- Throttle class K: setting `auth.throttle.packageSessions` = 30 starts and ensures per 15 minutes per client address; 10 email-proof starts per 15 minutes per target user; a no-proof (demo) start counts only by address, plus the optional grant ceiling `maxStartsPerHour` (default none) per (package, target). Proof-code mails: setting `auth.throttle.packageCodesPerEmail` = 5 per `auth.throttle.windowMinutes` per normal-form email, plus the address count; over the limit `rate_limited` before any mail. `mail.sendsPerMinute` also applies. A failed proof redeem counts in class T by address.
- Cap (R21): setting `auth.packageSessions.maxPerUser` (default 1000) caps the live package sessions of one (user, package); a start over the cap ends the oldest (by `created_at`, reason `replaced`) in the same transaction.
- `users.demo_package` (text, null): built-in field of `users`, field read rule "the user, or a manager" (`userOrManager`, as `role`), guarded column (only the auth scope writes it). Set by: seed `ctx.users.create({..., demo: true})` (the seed's own package; with `demo: true` the seed may omit `password`: such a user has no password and is not a pending invite, by the same `_credentials.package_made_at` mark that `ensure` sets — controller ruling 2026-12-23); CLI `ferrobase auth set-demo --user <id|email> --package <name> | --clear`; R43 field `demoPackage`, superuser only, with step-up. Refused `invalid_target` on a superuser or a user whose role is a manager role or `firstRole`; a role or superuser change of a marked user to one of those: `demo_user_role`.
- Rule values: `{"_session": "kind"}` may be `'package'`; `{"_session": "package"}` and `{"_session": "reason"}` are text, null for a session that is not of kind `package`; no ordering.
- `ctx.session: {kind, package, reason} | null` on route and RPC ctx (null for no session).
- End (R19): package removal or a revoke of its `sessions` grant ends its live sessions (reason `package_revoked`) in the operation step; a clear of a user's demo marker ends that user's demo-proof sessions (reason `demo_cleared`). Disable, delete and sign-out everywhere end them as for each session.
- New public codes: `proof_required`, `mfa_enrolled`, `password_change_required` (reserved), `demo_user_role`, `grant_invalid`. New events: `session.package_start` {package, reason, proof}, `user.created` {package, email}, `user.demo_set` {package}, `user.demo_cleared` {package} (the last two: actor = the path: `Actor::Cli` for the CLI, the superuser (`Actor::User`) for R43, `Actor::System` for a seed; controller ruling 2026-12-23). Each goes into `EVENTS` (`crates/ferrobase-auth/src/events.rs:10`) and the client union `AuthEventName` (`client/src/auth/events.ts:9`, up to the first blank line). New kind: `package`.
- Client: `auth.adoptSession(answer)`. Testing: `server.adopt(answer)` → `SignedIn`; `server.fetch(path, init)` with `{ origin: true }` sends the app's `Origin`.

### Decisions of this plan (cost if wrong in brackets)

- D1. `_sessions.method` of a package session is `email` or `demo` (the proof). The marker clear ends `kind = 'package' AND package = ? AND method = 'demo'`. [one column later]
- D2. `_route_codes` gets a column `proof TEXT` (null or `email`). The shape check is the existing open-time list of the data crate: add `("_route_codes", "proof")` to the `(table, column)` list in `open_writer_connection` (`crates/ferrobase-data/src/database.rs:3920`), which gives `OpenError::OldDataDirectory` with its existing text (`… the table _route_codes has no column "proof"; there is no upgrade path, so start with a new data directory`). [a dev data directory is made again]
- D3. The per-target limit (10) is the constant `PACKAGE_STARTS_PER_TARGET`, not a setting. The demo ceiling is per (package, target user) per 60 minutes. [one setting later]
- D4. `FORMAT_VERSION` of the compiled schema stays 6 (no release reads it; not live). [a format bump]
- D5. `RouteInfo.impersonation: bool` becomes `limited: LimitedKinds { No, Package, ImpersonationAndPackage }` (R3 = `Package`; R4, R6, R9 = `ImpersonationAndPackage`). [none]
- D6. `StepUp::Field(&str)` becomes `StepUp::Fields(&'static [&'static str])`; R43 = `Fields(&["superuser", "demoPackage"])`. [none]
- D7. A role write of `users.role` by app code (not an auth op) is not checked for `demo_user_role`; `start` refuses such a target at each call (`invalid_target`). [a SQL function in a trigger later]
- D8. A route whose stream body is cut after the head keeps its started session (the head was 2xx-4xx). [one more end path]
- D9. In a route call with a `RouteSessionSlot`, each `codes.redeem` checks class T by address first; only a failed redeem of an email-proof code counts in T. [non-proof redeems of one abusive address get `rate_limited`]
- D10. MANAGER_EVENTS gets `("session.package_start", &["package", "reason", "proof"])` and `("user.created", &["package", "email"])` (accepted by the controller). `user.demo_set` and `user.demo_cleared` are superuser-only until the owner rules (fail closed): they go into `SUPERUSER_ONLY` of `crates/ferrobase-auth/tests/events_read.rs:438`, because the test `events_read::superuser_only_prefixes_are_not_listed` (:497) needs each kind of `EVENTS` either in `MANAGER_EVENTS` or in that list, and compares `MANAGER_EVENTS` with its `DESIGN_TABLE` (:455). [a manager sees less]
- Decisions D1, D2, D3, D4, D7, D8, D9 are accepted by the controller (2026-12-23).

### Project rules (each task)

- Rust: no `unwrap`/`expect`/`unreachable` on production paths; never build SQL text from a variable; no new process-wide state; tasks start with the `ferrobase_spawn` helpers; no `unsafe`.
- Tests: TDD, each new test red on an assertion first (record the red output in the report). No sleeps or time bounds except `HANG_GUARD`. No fixed ports. No real network. Random input allowed except in end-to-end tests. Tempdirs 0700. Tests that list keys compare sets.
- One test binary per crate: a test in `tests/<file>.rs` runs with `cargo test -p <crate> --test integration -- <file>::<test>`. A new test file needs a `mod <file>;` line in that crate's `tests/main.rs`.
- Edit files only with Edit/Write. Stage named paths only. Each commit compiles. No `git stash`. No bare `npx` (use `pnpm exec`). No mention of Claude or AI in commits.
- Cargo env: as given to implementers (Mac: `CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-package-sessions/target`, Hermes vars). Foreground only (timeout 600000). Run locally only: the task's own new or changed tests, `cargo fmt --all --check`, and `cargo clippy -p <changed crates> --all-targets -- -D warnings`; when a task changes a shared type (marked **workspace clippy** below), `cargo clippy --workspace --all-targets -- -D warnings`.
- Node: `source ~/.nvm/nvm.sh && nvm use 26 && <cmd>` in one command.
- Docs text in ASD-STE100 style.

### Security checklist (design, verbatim; every brief and review)

1. Scope and authority: grant checked at each call; role bounds at install and call; superuser and manager never a
   target; deleted/disabled refused in the write transaction (no read-then-write race); package session refused on
   every auth route but R3/R4/R6/R9 before the body is read; `proved_at = 0`.
2. Proof: bound by the server to the normal-form email of a code redeemed in the same call; no cross-request,
   cross-attempt or `after()` reuse; one start per call.
3. Threads and races: two parallel `ensure` of one email make one user (unique `_credentials.email`; the loser reads
   the winner); parallel starts are separate sessions; the proof slot is per call, not per engine.
4. Limits: reason 200 bytes, name 200, email 254; ttl bounds; class K and T throttles; one start per call.
5. Durability: kind, package, reason in the row; restart keeps them; trim as for `user`; package removal ends them.
6. Fail closed: missing grant, unknown kind text, older table shape, missing settings, route throw → refuse / end.
7. Cookie: only Rust writes `__Host-fb_refresh`; only for the start of this call; browser only with the app Origin.
8. No secret in logs or events (no code, no token).

## Review Focus

1. A route that does not await `start` and answers at once: the start must not leave a live session with no cookie and no end (Task 9, `a_start_that_finishes_after_the_answer_is_ended`).
2. An email in another case or Unicode form at issue, ensure and the user's row: all compare by the auth normal form (Task 6 `a_proof_is_the_normal_form`, Task 8 `a_proof_of_another_case_matches`).
3. The user's email changes between the redeem and the start: `proof_required` (Task 8 `a_proof_of_the_old_email_is_refused`).
4. An operator upgrade whose manifest drops `sessions` while sessions are live: they end (Task 11 `an_upgrade_without_sessions_ends_them`).
5. A restart between start and refresh: the refreshed session is still `package` with its package and reason (Task 1 `a_package_row_survives_a_restart`).

---

### Task 1: The kind `package` in sync and auth, and the `_sessions` columns

**Files:**
- Modify: `crates/ferrobase-sync/src/auth.rs` (enum `SessionKind` :8-17 with its `impl` to :39; `session_user(id, role, kind, mfa)` :44-47 gets the package and reason)
- Modify: `crates/ferrobase-data/src/scalar.rs` (`SessionKindValue` :311-334, `SessionValues` :337-344, `User::server` :305, `test_user` :346-350)
- Modify: `crates/ferrobase-auth/src/schema.rs` (`_sessions` DDL :56-63; shape check after the two `_auth_events` checks :422-443 in `install`)
- Modify: the six kind-text sites: `crates/ferrobase-auth/src/token.rs:98` (`known_kind` allows only `"user" | "impersonation"`: a `package` access token is refused there today, so add `package`), `crates/ferrobase-auth/src/authenticator.rs:177` (and its `read_session`), `crates/ferrobase-auth/src/sessions.rs:683` (`bearer`), `:709` (`bearer_kind`), `:968` (refresh), `crates/ferrobase-auth/src/account.rs:213-216` (R6)
- Modify: `crates/ferrobase-sync/src/server.rs:165-179` (`session_fingerprint(database_id, schema_version, user, kind, mfa)`), `crates/ferrobase-sync/src/test_support.rs` (`token_with` :84-87, `TestAuthenticator::parse` :154-176 and the `match kind` of `authenticate` :208-211: a test token form for a package session with its package and reason, which Task 2's socket tests need)
- Modify: each other construction of `SessionValues { .. }` (`crates/ferrobase-packages/src/package_data.rs:823`; tests: `crates/ferrobase-sync/tests/session_rules.rs:64`, `crates/ferrobase-data/tests/wire.rs:491`, `crates/ferrobase-data/tests/auth_scope.rs:400`, `crates/ferrobase-data/tests/expr_differential.rs:63, :284, :717, :862`)
- Test: `crates/ferrobase-auth/tests/sessions.rs`, `crates/ferrobase-auth/tests/schema.rs`, `crates/ferrobase-sync/tests/auth.rs`

**Interfaces:**
- Produces: `SessionKind::Package`; `SessionKind::parse(text: &str) -> Option<SessionKind>` (`user`, `api_token`, `impersonation`, `package`; else `None`). `SessionKindValue::Package` (`as_str` = `"package"`). `SessionValues { kind: SessionKindValue, mfa: bool, package: Option<String>, reason: Option<String> }` (no longer `Copy`; `Clone`). A helper `SessionValues::of(kind, mfa) -> SessionValues` with `package`/`reason` `None`. `session_fingerprint` hashes `package` and `reason` (empty text for `None`) after `mfa`.
- `_sessions` columns `"package" TEXT, "reason" TEXT` and `CHECK (("kind" = 'package') = ("package" IS NOT NULL AND "reason" IS NOT NULL))`.

- [ ] **Step 1: Write the failing tests**
  - `sessions::a_session_row_of_an_unknown_kind_is_refused` (auth): write a `_sessions` row of a live user with `kind = 'bogus'` through a system write in the test; `Authenticator::authenticate` of an access token whose `knd` is `bogus` and `recheck` of `Binding::Session(id)` both give `AuthRefusal::InvalidToken`; `Auth::bearer` gives `invalid_token`.
  - `sessions::a_package_row_gives_the_kind_package`: a row with `kind = 'package'`, `package = 'demo'`, `reason = 'demo visit'` → `recheck` gives `Identity { kind: SessionKind::Package, mfa: false, .. }` and `identity.user.session == SessionValues { kind: Package, mfa: false, package: Some("demo"), reason: Some("demo visit") }`.
  - `sessions::a_package_row_survives_a_restart`: the row above, then a new `TestAuth` on the same data directory → the same identity.
  - `schema::an_older_sessions_table_stops_install`: a database whose `_sessions` lacks `package` → `install` fails with `storage` and the exact text above.
  - `schema::a_package_row_needs_package_and_reason`: an insert of `kind = 'package'` with null `reason` fails the CHECK; `kind = 'user'` with a `package` fails too.
  - `auth::the_fingerprint_holds_package_and_reason` (sync): two `User`s that differ only in `session.reason` give two fingerprints.
  - `auth::session_kind_parse_is_closed` (sync): `parse` of each of the four names gives its kind; `parse("server")`, `parse("")`, `parse("User")` give `None`.

- [ ] **Step 2: Run them; they fail on assertions**
  Run: `cargo test -p ferrobase-auth --test integration -- sessions::a_session_row_of_an_unknown_kind_is_refused sessions::a_package_row schema::an_older_sessions_table schema::a_package_row_needs` and `cargo test -p ferrobase-sync --test integration -- auth::the_fingerprint_holds auth::session_kind_parse_is_closed`
  Expected: FAIL (an unknown kind maps to `user`; no column). Note: an access token whose `knd` is `bogus` is already refused today by `token.rs:98`, and `access_token_of` takes a `SessionKind`, so the test cannot sign such a token through the service; the red assertion is the `recheck` of `Binding::Session(id)` (`authenticator.rs:177` maps `bogus` to `User` today). Tests that name `SessionKind::Package`, `SessionKind::parse` or the new `SessionValues` fields fail to compile first; that is accepted for those items.

- [ ] **Step 3: Implement**
  - Each of the six kind-text sites uses `SessionKind::parse`; `None` → `InvalidToken` (`token.rs` `verify_access`, bearer, `bearer_kind` → `None`, authenticator), `session_ended` in R6 (`account.rs`), and end-as-invalid in refresh (`invalid_refresh`). In `token.rs:98` an `api_token` text stays refused (an API token is not a JWT): accept `user`, `impersonation`, `package`.
  - `read_session` reads `package` and `reason`; `session_user` puts them into `SessionValues` only for `Package` (a row of another kind with them is refused by the CHECK).
  - `rule_value(Package) = SessionKindValue::Package`. Each `match` on the kinds gets the arm; where a check refuses "not `user`" keep it so (the compiler lists the sites).
  - Shape check: a static `pragma_table_xinfo('_sessions')` statement for `package`, as the `_auth_events` checks do.

- [ ] **Step 4: Run the tests; green.** Same commands. Then `cargo fmt --all --check` and **workspace clippy**.

- [ ] **Step 5: Commit** `feat(auth): the session kind package, fail closed on an unknown kind`

Mutation check: in `SessionKind::parse` map `_ => Some(SessionKind::User)` → `a_session_row_of_an_unknown_kind_is_refused` fails.

### Task 2: The rule values `session.kind = 'package'`, `session.package`, `session.reason`

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs` (`SessionField` :92-118 with `as_str` and `parse`, `session_value` :312-318), `crates/ferrobase-data/src/wire.rs` (:169 `SESSION_KEYS_MESSAGE`, :236, :265-276 `read_session`, :348-351, :485, :525), `crates/ferrobase-data/src/schema.rs:22-29` (doc of the format)
- Modify: `client/src/filter-core.ts` (:91-96, :254 message, the comment :280), `client/src/schema.ts` (`session` :143-151)
- Test: `crates/ferrobase-data/tests/wire.rs`, `crates/ferrobase-sync/tests/session_rules.rs` (a socket of a package session uses the package test token of Task 1), `client/tests/schema.test.ts` (block `session values in rules`, :1240), `client/tests/schema-types.test.ts` (:508-509, the type-level ordering refusal)

**Interfaces:**
- Consumes: Task 1 `SessionValues.package`, `.reason`.
- Produces: `SessionField::Package` (`"package"`), `SessionField::Reason` (`"reason"`); `session_value` gives `Scalar::Text` or `Scalar::Null`. Wire message: `"_session" takes "mfa", "kind", "package" or "reason"`. Client: `SessionKey = 'mfa' | 'kind' | 'package' | 'reason'`; `SessionKindName` adds `'package'`; `session.package: SessionRef<string | null>`, `session.reason: SessionRef<string | null>`.

- [ ] **Step 1: Write the failing tests**
  - `wire::session_package_and_reason_parse_and_print`: `{"_session":"package"}` and `{"_session":"reason"}` parse and print back the same JSON; `{"_session":"other"}` gives the new message; an ordered operator (`lt`) on them is refused as for `kind`.
  - `session_rules::a_rule_reads_the_package_of_the_session` (sync): a read rule `{"_session":"package"} eq "demo"` passes a socket of a package session of `demo`, refuses one of `other`, refuses a `user` session (null is not equal), and `isNull` of `{"_session":"package"}` passes the `user` session.
  - `session_rules::session_kind_package_matches`: `{"_session":"kind"} eq "package"` passes only the package session.
  - client `schema.test.ts`: with the `docs(...)` helper of the block at :1240, `docs({ read: () => eq(session.package, 'demo') })` compiles to `{ _session: { package: { _eq: 'demo' } } }` (the wire operator is `_eq`, as in the test of `mfa` at :1247-1249), and `isNull(session.reason)` to `{ _session: { reason: { _is_null: true } } }`.
  - client `schema-types.test.ts`: next to `// @ts-expect-error no ordering on a session value` / `void lt(session.kind, 'z')` (:508-509), the same for `session.package` and `session.reason` (the ordering refusal is a type error, not a throw at run time).

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-data --test integration -- wire::session_package_and_reason`; `cargo test -p ferrobase-sync --test integration -- session_rules::a_rule_reads_the_package session_rules::session_kind_package_matches`; `sh -c 'cd client && pnpm vitest run tests/schema.test.ts'` and `pnpm exec tsc --noEmit -p client` (the `@ts-expect-error` lines of `schema-types.test.ts` are checked by tsc: `client/tsconfig.json` includes `tests`).

- [ ] **Step 3: Implement** the two fields as `kind` is done, value null when `None`. Keep `FORMAT_VERSION = 6` (D4); add the two names to its doc comment.

- [ ] **Step 4: Green** (same commands), `cargo fmt --all --check`, clippy on `ferrobase-data ferrobase-sync`, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(data): rule values session.package and session.reason`

Mutation check: in `session_value` return `Scalar::Text(String::new())` for `None` → `a_rule_reads_the_package_of_the_session` (isNull case) fails.

### Task 3: The grant of a package session, the route guard, `proved_at = 0`, R9 own row

**Files:**
- Create: `crates/ferrobase-auth/src/package_sessions.rs` (types and checks of this lane; grows in Tasks 6-8)
- Modify: `crates/ferrobase-auth/src/sessions.rs` (`Grant` :111-140, `Prepared` :155-176 and `insert` :201-251, `answer` :258-267 (its `proved_at: self.now` becomes 0 for a package start), `NewSession` :284-299, `Which` :301-316 and `select_live` :409-432, `OwnedWhich` :1440-1465 (it mirrors `Which`: the new variants go there too), `prepare_session` :790-829), each construction of `NewSession` (`mfa.rs:229, :419, :617`, `ops.rs:1327`, `impersonation.rs:86-93`: `package: None`), `crates/ferrobase-auth/src/http/mod.rs` (`RouteInfo` :66-84, each row of `ROUTES`), `crates/ferrobase-auth/src/http/guard.rs` (`impersonation_policy` :152-158, `closed_to_impersonation` :162-171, called at :85-86), `crates/ferrobase-auth/src/http/session_routes.rs` (`caller` :59-75, `impersonation_allowed` :77-79), `crates/ferrobase-auth/src/account.rs` (`Auth::sessions_of` :272, its `own_only` filter :304), `crates/ferrobase-auth/src/events.rs` (`EVENTS` :10), `crates/ferrobase-auth/src/events_read.rs` (`MANAGER_EVENTS` :23), `crates/ferrobase-auth/src/test_support.rs` (model: `impersonation_session` :869)
- Modify: `client/src/auth/events.ts:9` (the union `AuthEventName`) — add `session.package_start`, `user.created`, `user.demo_set`, `user.demo_cleared`; the set test is Rust: `crates/ferrobase-auth/tests/events.rs::the_client_union_of_event_names_equals_events` (:395), which reads the union up to the first blank line
- Modify: `crates/ferrobase-auth/tests/events_read.rs` (`SUPERUSER_ONLY` :438 += `user.demo_set`, `user.demo_cleared`; `DESIGN_TABLE` :455 += the two D10 rows), `crates/ferrobase-auth/tests/impersonation.rs:156-159` (reads `route.impersonation`; use `route.limited`)
- Test: create `crates/ferrobase-auth/tests/package_sessions.rs` (add `mod package_sessions;` to `crates/ferrobase-auth/tests/main.rs`)

**Interfaces:**
- Produces:
  - `pub enum Proof { Email, Demo }` (`as_str`: `email`, `demo`), `pub const REASON_BYTES: usize = 200`, `pub fn check_reason(text: &str) -> AuthResult<()>` (1-200 bytes; no Cc, Cf, `\n`, `\r`, U+2028, U+2029; else `invalid_request`).
  - `Grant::PackageStart(Proof)`: event `session.package_start`, detail `{"package", "reason", "proof"}`; `proved_at` 0; `method` = `proof.as_str()` (D1); a refresh token (R3).
  - `NewSession` gets `package: Option<PackageStart<'a>>` with `pub struct PackageStart<'a> { pub package: &'a str, pub reason: &'a str, pub ttl_ms: Option<i64> }` (ttl used in Task 8; here `None`).
  - `Which::PackageSessionsOf(&'a str)` and `Which::DemoSessionsOf(&'a UserId, &'a str)` (used in Task 11; add now with their SQL).
  - `pub enum LimitedKinds { No, Package, ImpersonationAndPackage }` (D5) with `fn allows(self, kind: SessionKind) -> bool`.
  - `TestAuth::package_session(user: &TestUser, package: &str, reason: &str, proof: Proof) -> SessionAnswer` (test support only): `prepare_session(Grant::PackageStart(proof), ..)` + insert, no other check.
  - `EVENTS` += `session.package_start`, `user.created`, `user.demo_set`, `user.demo_cleared` (the last two are written from Task 5); `MANAGER_EVENTS` per D10.
  - Name note: `crate::stepup::Proof` (stepup.rs:105) already exists; `sessions.rs` names the new enum by its path (`package_sessions::Proof`) or the new enum takes another name (for example `StartProof`).

- [ ] **Step 1: Write the failing tests** (in `package_sessions.rs`)
  - `a_package_session_has_proved_at_zero`: `package_session(..)` → the row has `proved_at = 0`, `kind = 'package'`, `method = 'email'`, `package`, `reason`; the answer has a `refresh_token`; one `session.package_start` event with detail `{"package":"demo","reason":"r","proof":"email"}` and actor null here (the actor text comes in Task 8).
  - `every_route_but_r3_r4_r6_r9_refuses_a_package_session`: for each row of `ROUTES` (iterate; compare the set of the routes that pass with `{R3, R4, R6, R9}`), send the route's method and path with the package session's bearer and a JSON body `{}` → each other route answers 403 `not_allowed`, and the body is not read (a body larger than `BODY_LIMIT` still gets 403, not 413).
  - `every_step_up_route_refuses_a_package_session`: for each row whose `step_up` is not `No`, the answer is 403 `not_allowed`; and `Auth::require_step_up(&caller)` of the package caller is an error (defence in depth past the guard).
  - `r9_shows_only_the_own_row`: the user has a `user` session and the package session; R9 with the package bearer gives the id set `{package session id}`, that item `current: true`, `kind: "package"`; R9 with the user bearer gives the id set `{user session id, package session id}` (compare sets, not counts).
  - `a_package_session_refreshes`: R3 with the refresh token gives a new access token; the row keeps `kind`, `package`, `reason`, `proved_at = 0`.
  - `limited_kinds_column`: the set of the ids with `LimitedKinds::ImpersonationAndPackage` is `{R4, R6, R9}`, with `Package` is `{R3}`.
  - `reason_limits`: `check_reason` accepts 200 bytes, refuses 201 bytes, `""`, `"a\nb"`, `"a\u{2028}b"`, `"a\u{200B}b"`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-auth --test integration -- package_sessions::`

- [ ] **Step 3: Implement**
  - `Prepared::insert` writes `proved_at` = `0` for `PackageStart` (bind the value; keep `?5` for the others), and `package`, `reason` columns. `Prepared::answer` (:265) gives `proved_at: 0` for it too. `prepare_session` runs `secure_transport` first for each grant but `Impersonation` (:791-793); `PackageStart` skips it there as well, because R13 puts `insecure_transport` last, inside the write (Task 8 checks it there).
  - `closed_to_impersonation` + `impersonation_policy` → one check of the kind: the guard reads `bearer_kind` once and refuses when `!route.limited.allows(kind)` for `Impersonation` and `Package`; the message names the kind. `caller()` (session_routes.rs:59) uses the same column.
  - R9 (`Auth::sessions_of`, account.rs:272): the filter is in Rust after the SQL, not in the SQL: extend `own_only` (:304) to `caller.kind == SessionKind::Package`.
  - R4 with a package bearer ends only its own session (check the code path; no change expected).

- [ ] **Step 4: Green**, fmt, clippy `-p ferrobase-auth`, then `cargo test -p ferrobase-auth --test integration -- events::the_client_union_of_event_names_equals_events events_read::superuser_only_prefixes_are_not_listed impersonation::` (the event-name set test, the manager table, and the impersonation column test).

- [ ] **Step 5: Commit** `feat(auth): the grant of a package session and its route guard`

Mutation check: in `LimitedKinds::allows` return true for `Package` on `No` → `every_route_but_r3_r4_r6_r9_refuses_a_package_session` fails; write `?5` for `proved_at` → `a_package_session_has_proved_at_zero` fails.

### Task 4: The capability `sessions`

**Files:**
- Modify: `crates/ferrobase-data/src/grants.rs` (`Capability` :10-39, `Grants` :41-55 (derives `Default, PartialEq, Eq, Serialize, Deserialize`, `deny_unknown_fields`) and its `impl` :62-161 (`parse`, `to_json`, `app_code`, `asks`, `value_of`, `covers`, `effective`, `with_from`, `without`); `Grants::app_code()` :84 keeps `sessions: None` (it is the grant of unit tests and of `bundle.rs:80`, not of an app package of the binary))
- Modify: `crates/ferrobase-packages/src/manifest.rs` (`RawCapabilities` :345-353, `check_capabilities` :675-700, `Capabilities` :64, `capabilities_of(ctx, fetch, sql, listen)` :671 for Rust packages: `sessions: None`)
- Modify: `crates/ferrobase-packages/src/grants.rs` (`asked_of` :13 — the grant in force of an app package IS `asked_of(&manifest)`, so `asked_of` must fill `sessions` from the manifest; `GrantSpec::parse` :31 message, `state_of` :124, `GrantLine.asked` :64)
- Modify: `crates/ferrobase/src/operation/steps.rs:762-772` (after `grant_missing`: `grant_invalid`; the role bounds read `dir.auth` (`AuthSettings` fields `roles`, `manager_roles`, `first_role`, settings.rs:110-114))
- Modify (app packages): an app package never passes the operation's grant check: its grant is set to `asked_of(&manifest)` in `installed_set` (`crates/ferrobase/src/app.rs:441`; at :500 for a local package, :510 for npm, :519 for Rust). Add one check `App::session_grant_problem(&self, auth: &AuthSettings) -> Option<(String, String)>` (package, text) over the JS packages of the app, and call it after each load that serves: the start (`crates/ferrobase/src/lib.rs:1512`, refuse with `StartRefusal::new("grant_invalid", ..)` as `lib.rs:1642` does for `listener_in_shard`), the dev load (`BackendInputs::load_reading`, `crates/ferrobase/src/backend.rs:294-306`, which takes only `manager_roles` today: give it the `AuthSettings` or the three values), the `SIGHUP` reload (`crates/ferrobase/src/reload.rs:342`), and the operation (`steps.rs:787`, after `set_grants`, code `grant_invalid`)
- Modify: `crates/ferrobase/src/package_command.rs:447-455` (`grants_text`, iterates `Capability::ALL`; `grants_command::show` gives the JSON)
- Modify: `client/src/manifest.ts:31` (`capabilities?: { fetch?, sql?, listen? }`)
- Modify (stored grant text): `to_json` writes four keys, so each test that compares a stored grant text changes, for example `crates/ferrobase/tests/grants_app.rs:76-77` (`{"fetch":[..],"sql":..,"listen":[]}`); find the others with `grep -rn '"listen":\[' crates/*/tests`
- Test: `crates/ferrobase-data/tests/grants.rs`, `crates/ferrobase-packages/tests/manifest.rs`, `crates/ferrobase-packages/tests/grants.rs`, `crates/ferrobase/tests/grants_ops.rs`, `crates/ferrobase/tests/grants_app.rs`, `crates/ferrobase/tests/grants_commands.rs` (the listing test `grants_lists_asked_and_granted` :343 is there)

**Interfaces:**
- Produces:
  - `Capability::Sessions`, `ALL` = `[Fetch, Sql, Listen, Sessions]`, name `sessions`.
  - `pub struct SessionsGrant { pub start: Vec<String>, pub create: Option<String>, pub demo: Option<DemoGrant> }`, `pub struct DemoGrant { pub max_starts_per_hour: Option<u32> }`; `Grants.sessions: Option<SessionsGrant>` (`#[serde(default)]`). Stored JSON: `"sessions": null | {"start":[..],"create":null|"r","demo":null|{"maxStartsPerHour":null|n}}`; `to_json` writes the four keys.
  - `SessionsGrant::role_problem(&self, roles: &[String], manager_roles: &[String], first_role: &str) -> Option<String>`: the first broken bound as a text (role not in `roles`, a manager role, `firstRole`, `create` not in `start`), else `None`.
  - `asks(Sessions)` = `sessions.is_some()`; `covers`: stored covers asked when asked is `None` or stored == asked; `effective`: asked when covered, else `None`; `with_from`/`without` handle it.
  - Manifest checks (`manifest_capability`): `start` 1 to 16 entries, unique, each a role text (`[a-z][a-z0-9_]*`, at most 32); `create` a role text; `demo` is `true` or an object with only `maxStartsPerHour` (a whole number 1 to 100000); `demo: false` refused ("give demo: true or omit it").

- [ ] **Step 1: Write the failing tests**
  - `grants::sessions_round_trip`: parse of a stored text with `sessions` gives the struct; `to_json` gives the text back; a stored text of the three old keys parses with `sessions: None`; an unknown key in `sessions` is refused.
  - `grants::sessions_covers_only_the_same_ask`: stored `{start:[member]}` covers asked `{start:[member]}`, does not cover `{start:[member,guest]}` nor `{start:[member],demo:{}}`; `effective` of an uncovered ask has `sessions: None`.
  - `grants::role_problem_names_each_bound`: with roles `[owner, admin, member, guest]`, managers `[admin]`, first role `owner`: `start:[owner]` → text names owner as the first role; `start:[admin]` → text names admin as a manager role; `start:[nobody]` → not in auth.roles; `start:[member], create: guest` → create not in start; `start:[member, guest], create: guest` → `None`.
  - `manifest::sessions_capability_shapes`: the manifest examples `{start:['member','guest'], create:'guest', demo:true}` and `{start:['guest'], demo:{maxStartsPerHour:60}}` pass; `start:[]`, 17 roles, a repeated role, `start:['Bad']`, `demo:false`, `demo:{other:1}`, `maxStartsPerHour: 0` each fail with `manifest_capability` and the field `capabilities.sessions`.
  - `grants::an_app_package_gets_sessions_and_an_operator_package_needs_it` (packages plan test): the plan line of `sessions` is `App` for an app package, `Missing` for an operator package without `--grant`, `Given` with `--grant demo:sessions`; `GrantSpec::parse("demo:sessions")` works.
  - `grants_ops::grant_invalid_stops_the_install` (binary): an operator install whose manifest has `start: ['admin']` with `admin` in `auth.managerRoles` → `grant_invalid`, details name the package and the role; nothing is recorded.
  - `grants_app::an_app_package_with_bad_roles_does_not_start`: the same manifest as an app package → the start fails with the code `grant_invalid`.
  - `grants_commands::the_listing_shows_sessions`: the grant listing of both kinds of packages has a `sessions` line with its asked value.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-data --test integration -- grants::`; `cargo test -p ferrobase-packages --test integration -- manifest::sessions_capability_shapes grants::an_app_package_gets_sessions`; `cargo test -p ferrobase --test integration -- grants_ops::grant_invalid_stops_the_install grants_app:: grants_commands::`.

- [ ] **Step 3: Implement** as listed. The role bounds read `dir.auth` (`roles`, `manager_roles`, `first_role`) in the operation; the start, dev and reload loads read the `AuthSettings` that they already hold (`auth_inputs.settings` at lib.rs:1512, `self.auth` at reload.rs:342). **workspace clippy** (shared type `Grants`).

- [ ] **Step 4: Green**, fmt, workspace clippy, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(packages): the capability sessions`

Mutation check: drop the `first_role` term of `role_problem` → the `start:[owner]` case of `role_problem_names_each_bound` fails.

### Task 5: The core field `users.demo_package`

**Files:**
- Modify: `client/src/schema.ts` (`ferrobaseTables` :1412, `users: collection` :1451-1474: field `demo_package: text()`, `fieldRules.demo_package: { read: userOrManager }`, its type in the `ferrobaseTables` type, the doc comment)
- Create: `crates/ferrobase/core/migrations/0008_users_demo_package.sql` (written by the generator: `FERROBASE_BLESS=1 cargo test -p ferrobase --test integration -- core::the_last_core_migration_is_what_the_generator_gives_from_the_files_before_it`, after the list of files in that test (:339-350) gets the new name and its `assert_file` (:354) names 0008)
- Modify: `crates/ferrobase/core/schema.compiled.json` (bless only `core::core_schema_ts_evaluates_to_the_checked_in_compiled_schema` :44, or `ferrobase schema print --core`), `crates/ferrobase-sync/src/test_support.rs:1193` (`CORE_SCHEMA` copy; `core::the_core_schema_of_the_sync_test_server_is_the_core_schema` :457 compares it)
- Modify (each list that names the core migrations or the `users` fields; the 0007 commit `1b3ed612a` changed the same set): `crates/ferrobase/src/core_package.rs:19-27` (`MIGRATIONS: [(&str, &str); 7]` → 8), `crates/ferrobase/src/types_command.rs`, `crates/ferrobase/tests/migration_pins.rs:18` (a pin of 0008), `crates/ferrobase/tests/serve.rs:397, :481` and `crates/ferrobase/tests/migrate.rs:598` (the applied lists), `crates/ferrobase/tests/core.rs` (the field sets of `the_core_schema_has_users_with_the_auth_fields_that_no_client_writes` :79, `users_field_rules` :243, `users_not_writable` :274, `PRIVATE_FIELDS` :62, and the users-touching set of `no_builtin_up_part_rebuilds_or_drops_users` :408), `crates/ferrobase/tests/types_command.rs`, the generated `ferrobase-fields.ts` files (`client/tests/fixtures/server/packages/notes/server/`, `crates/ferrobase-js/tests/fixtures/boards/packages/notes/server/`, `crates/ferrobase/tests/fixtures/authority/packages/notes/server/`, `example/packages/drive/server/`, `example/packages/notes/server/`), `client/tests/collection.test.ts`, `client/tests/schema-types.test.ts`, `client/tests/schema.test.ts`, `client/tests/fixtures/server/packages/notes/server/good.ts`
- Modify: `crates/ferrobase-auth/src/schema.rs` (`AUTH_GUARD.users_columns` :359 += `demo_package`; `users_auth_columns_insert` WHEN :215 += `OR NEW."demo_package" IS NOT NULL`). Install order (checked): `install` can run before the core migrations — at a start-time change of the package set (the hold runs the migrations after `install`) and at a direct CLI operation (comment at schema.rs:445-448). SQLite makes a trigger that names a missing column and fails only a statement that runs it, so the trigger text may name `demo_package` before 0008 adds it, as it named `deleted` before 0007 (commit `185398136`). Extend `operation_start::a_database_before_the_group_tables_starts_with_a_base_set_change` (`crates/ferrobase/tests/operation_start.rs:785-830`): drop the triggers that name `demo_package` before `ALTER TABLE users DROP COLUMN demo_package` (SQLite refuses to drop a column that a trigger names), delete the 0008 ledger row, and assert that 0008 ran again and that each `users_*` trigger has its text
- Modify: `crates/ferrobase-auth/src/schema.rs` (`_credentials` DDL :50-53 += `"package_made_at" INTEGER`, with the shape check `the table _credentials has an older shape (no package_made_at); start with a new data directory` next to the others in `install`) and `crates/ferrobase-auth/src/invite.rs:123-130` (`active` reads `package_made_at IS NOT NULL` too) — moved here from Task 7, because a seeded demo user with no password needs the mark (controller ruling)
- Modify: `crates/ferrobase-auth/src/ops.rs` (`UserPatch` :567-580 gets `demo_package: Option<Option<String>>` (absent vs `null`; JSON `demoPackage`), `update_user` :421; the role/superuser change check), `crates/ferrobase-auth/src/http/admin_routes.rs` (`change_user` :251-266, R43: `demoPackage` needs a superuser and step-up as `superuser` does at :259-263), `crates/ferrobase-auth/src/http/mod.rs` (`enum StepUp` :136-147 — `StepUp` is here, not in `stepup.rs`; R43 row :427-436, D6)
- Modify: `crates/ferrobase-auth/src/control.rs` (`OPS` :317 and `dispatch`) and `crates/ferrobase/src/auth_command.rs:566-576` (op and command `auth set-demo`); the CLI ops `user.set_role` and `user.set_superuser` get the `demo_user_role` check
- Modify: `crates/ferrobase-js/src/seed.rs` (`create` :259-290: field `demo`; `password` becomes optional when `demo` is true; `SeedUserArgs.password` becomes `Option<Zeroizing<String>>`), `crates/ferrobase/src/seed_run.rs` (`create_user_of` :790-850: with `demo: true` and no password it writes the user in the auth scope with `_credentials.package_made_at` set, because `ops::user_create` refuses a user with no password, hash or invite (F6); then sets the seed's package), `client/src/server.d.ts` (seed `users.create` type)
- Test: `crates/ferrobase/tests/core.rs`, `crates/ferrobase/tests/operation_start.rs`, `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase-auth/tests/guard.rs`, `crates/ferrobase-auth/tests/schema.rs`, `crates/ferrobase/tests/auth_cli.rs`, `crates/ferrobase/tests/seed_run.rs`

**Interfaces:**
- Produces: `Auth::set_demo_package(&self, actor: &Actor, user: &str, package: Option<&PackageName>) -> AuthResult<()>` (one system write; the CLI, R43 and the seed path call it). Refusals: `invalid_target` 422 when the user is a superuser, its role is in `auth.managerRoles`, or is `auth.firstRole`; `forbidden` when the actor is not a superuser, the CLI or the seed path; `not_found` for a missing or deleted user. Events (controller ruling): a set writes `user.demo_set` {package}; a clear writes `user.demo_cleared` {package: the old package}; a change from one package to another writes `user.demo_cleared` {old} then `user.demo_set` {new}; actor = `Actor::Cli` (CLI), the superuser (R43), `Actor::System` (seed); `user` = the target. A call that changes nothing writes no event.
- Role/superuser change of a user with `demo_package` not null to a manager role, `firstRole` or superuser: `demo_user_role` 409, in the same op as the change (R43 and CLI ops).

- [ ] **Step 1: Write the failing tests**
  - `core::the_core_schema_has_a_demo_package_that_the_user_or_a_manager_reads`: `users.demo_package` is an optional text with the read rule of `role`; the migrations make the column; `0008_users_demo_package.sql` holds `ALTER TABLE "users" ADD COLUMN "demo_package" `.
  - `guard::server_code_cannot_write_demo_package` (auth): an app write (not in the auth scope) of `users` that sets `demo_package` on insert and on update fails with `auth_column`.
  - `package_sessions::set_demo_package_refuses_managers_and_superusers`: on a superuser, an `admin` (manager) and the `firstRole` user → `invalid_target`; on a member → the column is `demo` and one `user.demo_set` event {"package":"demo"} with the actor of the call; `None` clears it with one `user.demo_cleared` {"package":"demo"}; the set of event names of the test equals `{user.demo_set, user.demo_cleared}` (no event for a refused call).
  - `schema::an_older_credentials_table_stops_install`: a `_credentials` without `package_made_at` → `install` fails with `storage` and the exact text above.
  - `package_sessions::a_marked_user_cannot_become_a_manager`: R43 `{role: "admin"}` and `{superuser: true}` of a marked member → 409 `demo_user_role`; the row is unchanged.
  - `package_sessions::r43_demo_package_needs_a_superuser_and_step_up`: a manager's R43 `{demoPackage: "demo"}` → `forbidden`; a superuser without a fresh proof → the step-up refusal of R43 `superuser`; with step-up → set; `{demoPackage: null}` clears.
  - `auth_cli::set_demo_sets_and_clears`: `ferrobase auth set-demo --user <email> --package demo` then `--clear`; `--package` and `--clear` together is a usage error.
  - `seed_run::a_seed_marks_its_own_package`: a seed of package `demo` with `ctx.users.create({email, role:'guest', password, demo: true})` → `demo_package = 'demo'`; `demo: 'other'` → `invalid_request` ("demo is true or false"); one event `user.demo_set` with actor null (`System`).
  - `seed_run::a_demo_seed_user_needs_no_password`: `ctx.users.create({email, role:'guest', demo: true})` with no `password` → the user exists, `_credentials.password` is null and `package_made_at` is set, `invite::active` is true (R41 accept of an invite for it is `conflict`), R2 sign-in with any password is `invalid_credentials`; the same call without `demo` → `invalid_request` (the password is still required then).
  - `operation_start::a_database_before_the_group_tables_starts_with_a_base_set_change` (extended as listed): 0008 runs again after `install`, and each `users_*` trigger has its text.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase --test integration -- core:: auth_cli::set_demo seed_run::a_seed_marks seed_run::a_demo_seed_user operation_start::a_database_before_the_group_tables`; `cargo test -p ferrobase-auth --test integration -- guard::server_code_cannot_write_demo_package schema::an_older_credentials package_sessions::set_demo package_sessions::a_marked_user package_sessions::r43_demo`.

- [ ] **Step 3: Implement** as listed. Bless the migration and the compiled schema only with the named tests.

- [ ] **Step 4: Green**, fmt, **workspace clippy**, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(core): users.demo_package, the demo marker of a package`

Mutation check: remove `demo_package` from `users_columns` → `server_code_cannot_write_demo_package` fails.

### Task 6: The email-proof code, the proof slot, and class K

**Files:**
- Modify: `crates/ferrobase-data/src/route_codes.rs` (DDL :24-35 column `proof TEXT CHECK (proof IS NULL OR proof = 'email')`; `CodeOp::Issue` :57 gets `proof`; `Redeemed` :38-44 is `Subject(String)` / `Invalid` today and becomes `Subject { subject, proof: bool }` / `Invalid { proof: bool }`; the `Database::code_issue` / `code_redeem` methods that `primitives.rs:897, :916` call), the shape check of D2 (`crates/ferrobase-data/src/database.rs:3920`)
- Modify: `crates/ferrobase-auth/src/throttle.rs` (`LimitClass` :34-54 += `K`; the rule table of `Throttle::new` :226-245 (rules are fixed at start from `AuthSettings`, keyed by `(LimitClass, KeyKind)`); `ThrottleKey` :58-71 += `Ceiling(String)` with its `KeyKind` and a `check_ceiling(key, limit, window)` whose limit is given per call), `crates/ferrobase-auth/src/settings.rs` (keys `auth.throttle.packageSessions` int 30 range 1..=100000, `auth.throttle.packageCodesPerEmail` int 5 range 1..=1000, next to `auth.throttle.*` :270-273; `AuthSettings` fields :110ff and their load :454-457; the count in the doc of `AuthSettings::KEYS` :242 ("The 46 start-time keys")), `crates/ferrobase-auth/tests/settings.rs` (`settings_env_names` :100, `settings_defaults` :166), `crates/ferrobase-auth/src/package_sessions.rs` (`Auth::package_code_check`)
- Create: `crates/ferrobase-js/src/package_sessions.rs` (trait `AppSessions`, `ProofSlot`, `RouteSessionSlot`; model: `crates/ferrobase-js/src/auth_events.rs`)
- Fact that shapes this task: `tokens::code_hash` (`crates/ferrobase-js/src/tokens.rs:255`, `pub(crate)`) and `Pool::new_code` (`pool.rs:1465`, `pub(crate)`) are private to ferrobase-js, and `codes.issue` is a database primitive (`server_module.js:1210` sends `secretRequest(name, 'code.issue', ..)`, served by `code_value` in `primitives.rs:870-925` on the `Outside`, which has the pool's token key and the database). So the code is made and stored in `code_value`, not in the binary: `Secret::Issue` gets `proof` and `mail`; with `proof` the branch calls the service (`pool.sessions()`, as `pool.token_key()`) for the checks, stores the row with `proof = 'email'`, and calls the service again to mail the code. No new side kind is needed for the code mail.
- Modify: `crates/ferrobase-js/src/side.rs` (`SideContext` :526-557 += `sessions: Option<Arc<dyn AppSessions>>`; the side kinds of Tasks 7-8 come there, as `SideKind::AuthEvents` :75/:124/:164), `crates/ferrobase-js/src/route_call.rs` (`RouteScope` :214-219 += `proof: Arc<ProofSlot>`, `http: Option<Arc<RouteSessionSlot>>`; `RouteRequest` :144-160 += `session_slot: Option<Arc<RouteSessionSlot>>`; `RouteChannels` :273-324: `new` :286 keeps the slot, `scope()` :310 takes the attempt's `Arc<ProofSlot>`), `crates/ferrobase-js/src/shared.rs` (`Place::attempt` :1387 builds one `Arc<ProofSlot>` before `side_context` :1499 and gives it to `side_context` (:1711, `route` at :1722) and to each `primitive` call (:1575 → :1782, `route` at :1804, into `Outside.route`)), `crates/ferrobase-js/src/primitives.rs` (`Outside.route` :132; `code_value` :870-925: issue with proof, redeem fills the slot, D9), `crates/ferrobase-js/src/pool.rs` (`attach_sessions` and `sessions()`, as `attach_auth_events` :1369 and `auth_events()`; `AttachedServices` in shared.rs :1748-1760)
- Modify: `crates/ferrobase-js/src/server_module.js:1198-1211` (`codeIssue` with `proof`/`mail`; `secretOptions` must accept the two keys only with `proof`), `client/src/server.d.ts:814-831` (`codes`)
- Create: `crates/ferrobase/src/package_sessions_service.rs` (impl `AppSessions` over `Weak<Auth>` and the `AppMail` of `mail_service.rs`); wire it in `backend::attach_services` next to `pool.attach_auth_events(..)` (`crates/ferrobase/src/backend.rs:810`), which the operation's new pool also runs (`operation/live.rs:1135`)
- Modify: `crates/ferrobase/src/routes_http.rs` (`serve` :891-947: make a `RouteSessionSlot` for each route request and put it into the `RouteRequest` built at :934-942; `RouteClient.ip` from the same `client_address(peer, forwarded_for, trusted_proxies)` as `AuthRouteCaller::admit` (:214-215): add a method `RouteCaller::client(&self, peer, forwarded_for) -> IpAddr` (default: the peer) so that `serve` reads the trusted proxies through `service.caller`; `origin_allowed` comes in Task 9)
- Test: `crates/ferrobase-data/tests/route_codes.rs`, `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase-js/tests/tokens.rs` (the codes tests of the JS crate are there, not in `side_requests.rs`), create `crates/ferrobase/tests/package_sessions.rs` (add `mod package_sessions;` to `crates/ferrobase/tests/main.rs`) with fixture `crates/ferrobase/tests/fixtures/package_sessions/packages/demo/{manifest.ts,schema.ts,server/index.ts}` (model: `crates/ferrobase/tests/auth_events_call.rs` with fixture `routes_auth`: `server_code::fixture_copy`, `TestAuth::start(patch)`, `Pool::start_with_timer`, `pool.attach(auth.database())`, `pool.attach_*`, `RouteService::new(..)` and `router(service)`. Mail: a `MailService::open(&MailSettings::default(), data, ..)` (capture transport) attached with `pool.attach_mail` and given to the service; read the mails from `<data>/captured-mail.jsonl` as `mail_app.rs:82-85` (`captured_lines`) does. Logs: `crate::log_lines::test_log("package_sessions::<test>")` first in the test, then `.text()` (or `.all_text()` for "no line at all"; `crates/ferrobase/tests/log_lines.rs:100-128`))

**Interfaces:**
- Produces (ferrobase-js, `pub` where the binary needs it):
  - `pub struct RouteClient { pub ip: IpAddr, pub user_agent: String, pub browser: bool, pub origin_allowed: bool }`. If G19 merged first, take `ip` from its `client_address` value; else this lane computes it as `admit` does (facts: G19 not merged).
  - `pub struct RouteSessionSlot` with `pub fn new(client: RouteClient) -> Arc<Self>`, `pub fn close(&self) -> Option<StartedSession>`, and crate-private `begin(&self) -> Result<(), &'static str>` (Empty→Starting; else `conflict`/`unavailable_here`), `finish(&self, started: StartedSession) -> Result<(), StartedSession>` (Starting→Started; Closed → gives it back). States `Empty, Starting, Started(StartedSession), Closed`. `pub struct StartedSession { pub id: String, pub cookie: Option<Zeroizing<String>> }`. (Used by Tasks 8-9.)
  - `pub(crate) struct ProofSlot(Mutex<Option<EmailProof>>)`, `pub struct EmailProof { pub package: PackageName, pub email: String }`. `RouteScope { caller, admin, proof: Arc<ProofSlot>, http: Option<Arc<RouteSessionSlot>> }`; `http` is `Some` only for `RouteChannels::new` (a route call).
  - `pub trait AppSessions: Send + Sync { fn code_check(&self, package: &PackageName, ip: IpAddr, email: &str) -> Result<String, SessionsRefusal>` (the normal form, then `package_code_check`; called by `code_value` before it makes the code)`; fn send_code(&self, request: MailCodeRequest) -> SessionsFuture` (mails the code; called by `code_value` after the row is stored)`; fn ensure(&self, request: EnsureRequest) -> SessionsFuture; fn start(&self, request: StartRequest) -> SessionsFuture; fn end_started(&self, session: String) -> Pin<Box<dyn Future<Output = ()> + Send>>; fn failed_proof(&self, ip: IpAddr); fn proof_check(&self, ip: IpAddr) -> Result<(), SessionsRefusal>; }` with `SessionsFuture = Pin<Box<dyn Future<Output = Result<serde_json::Value, SessionsRefusal>> + Send>>` and `pub struct SessionsRefusal { pub code: &'static str, pub status: u16, pub message: String }`. Requests carry `package: PackageName`, `client: RouteClient`, the grant `Option<SessionsGrant>` of the call (from `context.fetch.grants`), and their fields. (`ensure`/`start` are served from Tasks 7-8; here they answer `unavailable_here`.)
  - `MailCodeRequest { package, email: String /* normal form */, code: Zeroizing<String>, mail: { subject: String, text: String, html: Option<String> } }` (no `Debug` that prints `code`).
- Produces (auth): the normal form is `ferrobase_auth::names::email(text) -> AuthResult<String>` (names.rs:29; `invalid_email` 422; max 254 bytes); `Auth::package_code_check(&self, email_norm: &str, ip: IpAddr) -> AuthResult<()>` counts class K by `ThrottleKey::Name(key)` with `key = self.master().mac_key(MacLabel::Throttle).mac(&[b"package_code", email_norm.as_bytes()])` (as `mail_limit`, invite.rs:427-434, makes its key; limit `packageCodesPerEmail` in `auth.throttle.windowMinutes`) and by `Address(limit_key(ip))` (limit `packageSessions`, 15 minutes), each with `check` (each request counts); `rate_limited` with the wait.

- [ ] **Step 1: Write the failing tests**
  - `route_codes::an_email_proof_code_reports_its_proof` (data): issue with `proof: Some("email")`, redeem → `Subject { proof: true }`; a wrong code → `Invalid { proof: true }`; a code without proof → `proof: false`; an older `_route_codes` without `proof` stops the open with the D2 text.
  - `package_sessions::codes_per_email_and_address` (auth): 5 `package_code_check` of one email pass, the 6th is `rate_limited`; `A@x.example` and `a@X.example` count as one; 30 by one address pass, the 31st fails.
  - e2e `package_sessions::issue_mails_the_code_and_answers_only_the_id`: a public route calls `codes.issue({purpose:'signin', subject:'Ann@Example.com', ttl: 600000, proof:'email', mail:{subject:'Your code', text:'Code: {code}', html:'<b>{code}</b>'}})` and answers its result → the JSON has exactly the key `id`; one captured mail to `ann@example.com` whose text is `Code: <6 digits>` and whose html holds the same code; the route's response body, every log line of the test's span (the `log_lines` capture), and every `_auth_events` row do not hold the code.
  - e2e `package_sessions::issue_refuses_bad_proof_options`: `ttl: 900001` → `TypeError`; text without `{code}` → `TypeError`; html without `{code}` → `TypeError`; subject `not-an-email` → `invalid_email`; the 6th issue for one email in the window → `rate_limited` and no 6th mail; `proof: 'phone'` → `TypeError`.
  - e2e `package_sessions::a_proof_is_the_normal_form`: issue for `Ann@Example.com`, redeem in a later request → the slot of that call holds `ann@example.com` (observe the slot through a `#[cfg(feature = "test-support")]` side kind `test.proof` that answers the slot as JSON; the JS fixture calls `__test.proof()`). A redeem of a code issued without `proof` leaves the slot null.
  - `tokens::codes_mail_checks_the_text_again` (ferrobase-js): a raw `code.issue` primitive request with `proof: "email"` (past the JS half) whose `text` has no `{code}`, or two, or whose ttl is 900001 → `invalid_request`; nothing is stored and no mail is sent (a test `AppSessions` counts 0 `send_code` calls).
  - e2e `package_sessions::the_proof_does_not_cross`: a redeem in request 1, then request 2 of the same client → `test.proof` is null; a redeem then an `after()` that reads `test.proof` → null; a redeem in an rpc call → no slot (`test.proof` null).
  - e2e `package_sessions::a_failed_proof_redeem_counts_in_class_t`: 30 wrong codes of email-proof codes from one address → the next redeem is `rate_limited`; 30 wrong codes of codes without proof do not count. (A code ends after `MAX_CODE_TRIES` = 5 wrong tries, `route_codes.rs:18`: the test issues 6 or more codes, or asserts that a redeem of an ended email-proof code still reports `proof: true`.) The class T rule is 30 failures per 15 minutes by address (`throttle.rs:235`).
  - `tokens::codes_mail_is_refused_in_a_transaction_and_a_hook` (ferrobase-js): `codes.issue({.. proof:'email' ..})` inside `ctx.admin.db.transaction` and in a hook → `unavailable_here`; with no `AppSessions` attached → `unavailable_here`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-data --test integration -- route_codes::an_email_proof_code`; `cargo test -p ferrobase-auth --test integration -- package_sessions::codes_per_email`; `cargo test -p ferrobase-js --test integration -- tokens::codes_mail`; `cargo test -p ferrobase --test integration -- package_sessions::`.

- [ ] **Step 3: Implement**
  - JS `codeIssue`: when `proof` is given it must be `'email'`; `mail` must be a plain object with `subject` (1-512 bytes, one line), `text` (holds `{code}` exactly once), optional `html` (holds `{code}` exactly once); ttl at most 900000 (`'15 minutes'`); the request is the same primitive `code.issue` with `proof` and `mail`; the answer is `{ id }` (no `code`).
  - Rust `code_value` issue branch with `proof` (in order): the `{code}`, ttl and subject checks again (`invalid_request`); `capability_missing` is NOT checked here (codes need no grant); `pool.sessions()` absent → `unavailable_here`; `code_check(package, ip, subject)` (normal form + class K) → make the code and the id as today → store with `proof = 'email'` and the normal-form subject (one write, with the claim) → `send_code` (replaces `{code}` in `text`/`html`; `AppMail::send`, whose own limits apply) → `{ "id": id }`. A send failure keeps the row (it expires) and answers the mail error. The client address comes from `route.http` (`RouteClient.ip`); a call with no `route.http` (not a route call) → `unavailable_here`.
  - Redeem (`code_value`): in a call with `route.http` Some and a service: `proof_check(ip)` first (D9); `Subject { proof: true }` → set `route.proof` to `EmailProof { package, email: subject }` (the stored text is already the normal form); `Invalid { proof: true }` → `failed_proof(ip)`.
  - The slot of a new attempt is a new `Arc<ProofSlot>`: built once in `Place::attempt` (shared.rs:1387) and given to `side_context` (once per attempt, :1499) and to each `primitive` call (:1575, once per database request of the attempt). These are the only two places that build a `RouteScope` (`route.scope()` at :1722 and :1804; `RouteChannels::scope` route_call.rs:310 is the only constructor).

- [ ] **Step 4: Green**, fmt, **workspace clippy**, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(js): codes.issue with an email proof that the server mails`

Mutation check: in the redeem, fill the slot also for `proof: false` → the no-proof case of `a_proof_is_the_normal_form` fails; remove the Rust `{code}` check → `tokens::codes_mail_checks_the_text_again` fails.

### Task 7: `ctx.auth.users.ensure`

**Files:**
- Consumes from Task 5: `_credentials.package_made_at` and the `invite::active` change (moved to Task 5). Modify: `crates/ferrobase-auth/src/package_sessions.rs` (`Auth::package_ensure`). The insert writes `users` (`id`, `name`, `role`, `email` — the guarded `users.email` is written with `_credentials.email` — `email_verified = 1`) as an `Op::Insert` of `system_write`, and `_credentials` (`user`, `email`, `password` null, `password_at` 0 — the column is `NOT NULL`, schema.rs:51; the invite path writes 0, invite.rs:191 —, `package_made_at`) by SQL in its closure, as `ops::user_create` does (ops.rs:683-701)
- Modify: `crates/ferrobase-js/src/package_sessions.rs` (side kind `auth.users.ensure`), `crates/ferrobase-js/src/side.rs`, `crates/ferrobase-js/src/server_module.js` (`authOf`: `users.ensure`), `client/src/server.d.ts` (ctx.auth types), `crates/ferrobase/src/package_sessions_service.rs`
- Test: `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase/tests/package_sessions.rs`

**Interfaces:**
- Consumes: Task 4 `SessionsGrant`, Task 6 `ProofSlot`, `AppSessions::ensure`.
- Produces: `pub struct EnsureArgs<'a> { pub package: &'a PackageName, pub grant: &'a SessionsGrant, pub proof_email: Option<&'a str>, pub email: &'a str, pub name: Option<&'a str>, pub ip: IpAddr }`; `Auth::package_ensure(&self, args: EnsureArgs<'_>) -> AuthResult<Ensured>`; `pub struct Ensured { pub id: String, pub role: String, pub name: String, pub email: String, pub created: bool }` (JSON `{ user: {id, role, name, email}, created }`).
- Order of refusals: (JS/Rust host) `unavailable_here` (not a route call: `route.http` None; in a transaction, hook, guard, `after()`) → `capability_missing` (no `sessions` grant) → `invalid_request` (`create` absent: "the grant has no create role") → `invalid_email` / name 1-200 (`invalid_request`) → `proof_required` 403 (no slot, another package, or slot email ≠ normal form of `email`) → `invalid_target` (role bounds of the grant with the settings of now) → class K by address (`rate_limited`) → found / create. Seat: PR #126 is not merged (facts). Use `system_write` and leave a ledger note; when #126 merges first, use `system_write_seated(SeatKind::Create, SeatActor::Package(name))` and let `seat_refused` 402 pass through.

- [ ] **Step 1: Write the failing tests**
  - `package_sessions::ensure_creates_once` (auth): two threads call `package_ensure` for one email at once → the set of `users` ids with that email is `{id}`; the set of the two answers' `created` values is `{true, false}`, both with that id (the unique index of `_credentials.email`; the loser reads the winner).
  - `package_sessions::ensure_makes_an_active_guest`: the new user has role = `create`, `email_verified` 1, `name` = the local part when absent, a `_credentials` row with the email, no password and `package_made_at` set; `invite::active` is true (R41 accept of an invite for it is `conflict`); one event `user.created`, actor `package:demo`, detail `{"package":"demo","email":"ann@example.com"}`.
  - `package_sessions::ensure_changes_no_existing_user`: an existing member with `email_verified` 0 → the answer has its role and `created: false`; the row is unchanged (Q4).
  - `package_sessions::ensure_refusals_in_order`: no proof → `proof_required`; a proof of another email → `proof_required`; a proof of package `other` → `proof_required`; grant `create: 'admin'` with admin a manager role → `invalid_target`; name of 201 bytes → `invalid_request`.
  - e2e `package_sessions::ensure_after_redeem_in_one_route`: route redeems then `ensure({email: 'ANN@example.com'})` → `created: true`; in an rpc function → `unavailable_here`; inside `ctx.admin.db.transaction` → `unavailable_here`; a package without the grant → `capability_missing`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-auth --test integration -- package_sessions::ensure_`; `cargo test -p ferrobase --test integration -- package_sessions::ensure_after_redeem`.

- [ ] **Step 3: Implement** as listed. The insert of `users` and `_credentials` and the event are one auth-scope system write; a unique-constraint loss reads the winner in a new read and answers `created: false`.

- [ ] **Step 4: Green**, fmt, clippy `-p ferrobase-auth -p ferrobase-js -p ferrobase`, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(auth): ctx.auth.users.ensure for a proved email`

Mutation check: drop the `package` compare of the proof slot → the `other` case of `ensure_refusals_in_order` fails.

### Task 8: `ctx.auth.sessions.start`

**Files:**
- Modify: `crates/ferrobase-auth/src/package_sessions.rs` (`Auth::package_start`), `crates/ferrobase-auth/src/sessions.rs` (`prepare_session` :790-829: ttl for `PackageStart`, cf. impersonation :798-804; no `secure_transport` there for `PackageStart`, see Task 3), `crates/ferrobase-auth/src/settings.rs` (key `auth.packageSessions.maxPerUser` int 1000 range 1..=100000; the `KEYS` count :242), `crates/ferrobase-auth/tests/settings.rs` (`settings_env_names` :100, `settings_defaults` :166), `crates/ferrobase-auth/src/throttle.rs` (K rules for `User`, the ceiling; `ThrottleKey::User(String)` exists, :70)
- Modify: `crates/ferrobase-js/src/package_sessions.rs` (side kind `auth.sessions.start`; the slot `begin`/`finish`), `crates/ferrobase-js/src/server_module.js` (`authOf`: `sessions.start`), `client/src/server.d.ts`, `crates/ferrobase/src/package_sessions_service.rs`
- Test: `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase/tests/package_sessions.rs`

**Interfaces:**
- Consumes: Tasks 3-7.
- Produces: `pub struct StartArgs<'a> { pub package: &'a PackageName, pub grant: &'a SessionsGrant, pub proof_email: Option<&'a str>, pub user: &'a str, pub reason: &'a str, pub ttl_ms: Option<i64>, pub request: &'a Request<'a> }`; `Auth::package_start(&self, args: StartArgs<'_>) -> AuthResult<SessionAnswer>`. `pub const PACKAGE_STARTS_PER_TARGET: u32 = 10`; `pub const MIN_PACKAGE_TTL_MS: i64 = 300_000`.
- Host order: `unavailable_here` (no `route.http`, transaction, hook, guard, `after()`, or the head was already sent) → `capability_missing` → `invalid_request` (reason via `check_reason`; `ttlMs` not a whole number in [300000, sessionMaxDays ms]) → the slot `begin` (`conflict` on a second start) → [Task 9: Origin] → `package_start`. On an error the slot goes back to Empty only if no row was written.
- `package_start`: class K by address (`rate_limited`); then ONE system write that runs the R13 order verbatim (Global Constraints) with these exact reads: user row (`deleted` → `not_found`), `disabled`, `superuser`/role vs grant `start`/`managerRoles`/`firstRole` → `invalid_target`; proof: `proof_email` equal to the normal form of the user's current `_credentials.email` → `Proof::Email`, else `demo_package` = package AND grant `demo` is Some → `Proof::Demo`, else `proof_required`; `_totp.confirmed_at IS NOT NULL` (schema.rs:88-90) → `mfa_enrolled`; the `_settings` row `requireMfa` is JSON `true` → `mfa_required` (read it in the transaction with the parse of `AuthSettings::require_mfa`, settings.rs:931-943: no row is false, a value that is not a JSON bool is `storage`); (`password_change_required`: a commented placeholder, no check; F7); `secure_transport` (service.rs:1242; `insecure_transport` 403 for a browser request when the public URL is plain http) → `insecure_transport`. `Prepared::insert` (sessions.rs:201) reads the user again and gives `Gone`/`Disabled`: the R13 reads come before it in the same closure, so its own checks never decide the answer. For `Proof::Email`: class K by `User(user id)` limit 10 (checked in the transaction closure before the insert, counted only on success). `Throttle::check` (throttle.rs:258) counts each request that passes for an each-request rule and has no read-only form: add a check that does not count and a count after the commit (or make the K-by-user rule count failures-style with `fail` after a commit). For `Proof::Demo` with `max_starts_per_hour`: `check_ceiling(Ceiling("<package>\u{0}<user>"), n, 60 min)`. Then the cap: count live `kind='package' AND package=? AND user=?` rows; while count ≥ `maxPerUser`, `ended_in(tx, Which::One(oldest by created_at), "replaced", now)` (sessions.rs:514); then `Prepared::insert` (event `session.package_start`, actor `Actor::Package { name }` (service.rs:102; its event text is `package:<name>`, events.rs:115), detail with `proof`). After commit: `after_end(ended)` (sessions.rs:577).
- ttl: `expires_at` (absolute) = min(now + ttl, now + sessionMaxDays); the access token is the normal one.

- [ ] **Step 1: Write the failing tests** (auth, through `package_start` with a `Request`)
  - `package_sessions::start_refusals_in_order`: build one user that breaks every check at once (deleted) and remove one cause at a time in the R13 order: deleted → `not_found`; disabled → `user_disabled`; superuser → `invalid_target`; role `admin` (manager) → `invalid_target`; role not in `start` → `invalid_target`; no proof, no marker → `proof_required`; marker of another package → `proof_required`; marker but grant without `demo` → `proof_required`; confirmed TOTP → `mfa_enrolled`; `requireMfa` on → `mfa_required`; a browser request on a plain-http public URL → `insecure_transport`; then success. Each step asserts no `_sessions` row was written.
  - `package_sessions::start_writes_the_row_and_event`: success with an email proof → row `kind=package`, `package=demo`, `reason`, `method=email`, `proved_at=0`; event `session.package_start` actor `package:demo` detail `{package, reason, proof:"email"}`; the answer has `refreshToken` for a native request and `session.kind == "package"`.
  - `package_sessions::a_proof_of_another_case_matches`: user email `ann@example.com`, proof email from `ANN@Example.com` → success.
  - `package_sessions::a_proof_of_the_old_email_is_refused`: proof of `ann@example.com`, then the user's email changes to `bob@example.com` → `proof_required`.
  - `package_sessions::ttl_bounds`: `ttl_ms` 299999 → `invalid_request`; 300000 → `expires_at` = now + 300000; larger than `sessionMaxDays` → `invalid_request`; absent → now + `sessionMaxDays` days.
  - `package_sessions::the_cap_ends_the_oldest`: `maxPerUser` = 2 (settings patch); three starts → the first row ended with reason `replaced`; the other two live; a session of another package of the same user is not counted.
  - `package_sessions::limits_of_class_k`: 10 email-proof starts of one target pass, the 11th is `rate_limited`; demo starts of one target from different addresses are not limited by the target (11 pass) but by the grant ceiling `maxStartsPerHour: 3` (the 4th is `rate_limited`); 30 starts and ensures of one address pass in sum, the 31st is `rate_limited`.
  - `package_sessions::parallel_starts_are_separate`: two threads start for one user → two rows, two ids.
  - e2e `package_sessions::one_start_per_call`: a route that calls `start` twice → the second throws `conflict`; the first session is live.
  - e2e `package_sessions::start_is_refused_outside_a_route`: rpc, `after()`, a job, inside a transaction → `unavailable_here`; after `respond` (a stream route that starts after the head) → `unavailable_here`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-auth --test integration -- package_sessions::start_ package_sessions::a_proof_of package_sessions::ttl_bounds package_sessions::the_cap package_sessions::limits_of_class_k package_sessions::parallel_starts`; `cargo test -p ferrobase --test integration -- package_sessions::one_start_per_call package_sessions::start_is_refused_outside`.

- [ ] **Step 3: Implement** as listed.

- [ ] **Step 4: Green**, fmt, clippy `-p ferrobase-auth -p ferrobase-js -p ferrobase`, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(auth): ctx.auth.sessions.start`

Mutation check: move the `mfa_enrolled` check before `proof_required` → `start_refusals_in_order` fails; drop the `deleted` term → the first step fails.

### Task 9: The cookie by Rust, the Origin check, the end of a failed route

**Files:**
- Modify: `crates/ferrobase/src/routes_http.rs` (after `pool.route_holding` :945 and before `answer_of` :946: `slot.close()`; add the cookie to the `Head` answer or end the session; `origin_allowed` from the same check as the auth guard (guard.rs:91-100): `ferrobase_sync::server::origin_is_allowed(hub, origin)` (`crates/ferrobase-sync/src/server.rs:1731`) and `Sec-Fetch-Site` `same-origin`/`none`. `RouteService` (:360-379) has no hub today (fields: `pool`, `caller`, `settings`, `origin`, `plain_http`, `clock`, `buffered`, `rust`, `next_request`): add a builder field, for example `with_origins(Box<dyn Fn(&str) -> bool + Send + Sync>)` (default: no origin allowed, fail closed), set in `crates/ferrobase/src/instance.rs:422-433` from the instance's `hub: Arc<Hub>` (:110, already given to the auth `HttpState` at :332); the test scenes that call `RouteService::new` (`tests/package_routes.rs:65`, `tests/route_keys.rs:92`, `tests/routes_auth.rs:86, :103`, `tests/auth_events_call.rs:75`, `tests/routes_http.rs:90`, `src/rust_runtime.rs:1808, :2172`, `src/routes_http.rs:1287`) keep the default)
- Modify: `crates/ferrobase-auth/src/http/session_routes.rs` (make `set_cookie(token, max_age: u64)` :251-253 reusable: `pub fn refresh_cookie(token: &str, idle_days: u32) -> Option<HeaderValue>`, as `session_response_with` :266-285 computes `u64::from(idle_days) * 24 * 60 * 60`), `crates/ferrobase-js/src/package_sessions.rs` (start: the Origin check before `package_start`; `finish` → on `Err` (Closed) call `end_started` and throw `server_error`)
- Test: `crates/ferrobase/tests/package_sessions.rs`

**Interfaces:**
- Consumes: Task 6 `RouteSessionSlot::close`, `StartedSession`; Task 8 start.
- Rules: browser = the request has `Origin` (as `ClientInfo.browser`, guard.rs:312). A browser start with `origin_allowed` false → `origin_refused` 403 (the code of guard.rs:47-49; controller ruling), before the slot `begin`. For a browser start, `package_start` keeps the refresh token out of the JSON answer and puts it in `StartedSession.cookie`. After the answer: `Head` with status 200-499 → append `Set-Cookie` = `refresh_cookie(token, auth.sessionIdleDays)` (a header next to the route's own; the reserved-cookie filter of JS headers stays); `Head` with 500-599, `Error`, or no head → `end_started(id)` (reason `route_failed`, event as for an end) and no cookie.

- [ ] **Step 1: Write the failing tests** (e2e)
  - `a_foreign_origin_cannot_start_a_browser_session`: proof flow, then the start route with `Origin: https://evil.example` → 403 `origin_refused`; the same with the app's `Origin` and `Sec-Fetch-Site: cross-site` → `origin_refused`; no `_sessions` row; no `Set-Cookie`. (The scene sets the allowed origins to the public origin of the `TestAuth`.)
  - `a_browser_start_gets_the_cookie_from_rust`: with the app's `Origin` → 200; one `Set-Cookie: __Host-fb_refresh=…; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=<idleDays*86400>`; the JSON has no `refreshToken`; R3 with that cookie (and the Origin) refreshes the session.
  - `a_native_start_gets_the_refresh_token_in_the_body`: no `Origin` → `refreshToken` in the JSON, no `Set-Cookie`.
  - `a_route_cookie_cannot_pose_as_the_refresh_cookie`: the route sets `Set-Cookie: __Host-fb_refresh=x` itself and starts → the answer has exactly one refresh cookie, the one of the start.
  - `a_route_that_throws_after_start_ends_the_session`: start then `throw new Error()` → 500; the row has `ended_reason = 'route_failed'`; no cookie. Same for a route that answers `new Response('', {status: 503})`.
  - `a_start_that_finishes_after_the_answer_is_ended`: a route that calls `start` without `await` and returns at once (hold the start's write with `Database::hold_next_write_for_tests("system")`, `crates/ferrobase-data/src/database.rs:6306`: the first receiver ends when the writer holds it, and the write goes on when the test sends on or drops the sender) → the answer has no cookie; when the start commits, its row ends with `route_failed`; the promise of the start that the route did not wait for does not settle (the call ended), and the server logs a warning (no crash).

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase --test integration -- package_sessions::a_foreign_origin package_sessions::a_browser_start package_sessions::a_native_start package_sessions::a_route_cookie package_sessions::a_route_that_throws package_sessions::a_start_that_finishes`

- [ ] **Step 3: Implement** as listed.

- [ ] **Step 4: Green**, fmt, clippy `-p ferrobase -p ferrobase-js -p ferrobase-auth`.

- [ ] **Step 5: Commit** `feat(routes): the refresh cookie of a package session is set by Rust`

Mutation check: skip `end_started` for a 5xx head → `a_route_that_throws_after_start_ends_the_session` (503 case) fails; make `origin_allowed` always true → `a_foreign_origin_cannot_start_a_browser_session` fails.

### Task 10: The session is readable: `SessionView`, R6, `ready.auth`, `ctx.session`; client `adoptSession`; testing

**Files:**
- Modify: `crates/ferrobase-auth/src/service.rs:140-151` (`SessionView` += `package: Option<String>`, `reason: Option<String>`, serialized always, null when absent), `crates/ferrobase-auth/src/account.rs` (R6 `MeView` at :217-221 and `SessionItem` :78 += `package`, `reason`), `crates/ferrobase-auth/src/sessions.rs:265, :969`
- Modify: `crates/ferrobase-sync/src/protocol.rs:673-680` (`ReadyAuth` += `package`, `reason`), `crates/ferrobase-sync/src/server.rs:3446`
- Modify: `crates/ferrobase-js/src/route_call.rs:610-615`, `crates/ferrobase-js/src/rpc.rs:242` (input `session`), `crates/ferrobase-js/src/web/route.js:113-120` and `runRpc` (`ctx.session`), `client/src/server.d.ts`
- Modify: `client/src/auth/index.ts` (+ `state.ts`/`storage.ts`/`native.ts` as needed: `adoptSession`), the client types of the session view (`client/src/auth/http.ts:20-30` and the session item :90-96, both with `provedAt`) and of `ReadyAuth` (`client/src/protocol.ts:217-221`), `client/src/testing.ts` (`TestServer.fetch` :24, `SignedIn` :72-77, `signedIn` :218; `adopt`, `fetch` origin), `crates/ferrobase/src/test_server.rs:361-373` (`control_router`; a route the harness uses, if `adopt` needs one). For the email-proof path the client test reads the code mail with `client/tests/auth-server.ts` (capture file `<data>/captured-mail.jsonl`, :39-80); the issue route awaits the send, so the line exists when the route answers
- Test: `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase-sync/tests/auth.rs`, `crates/ferrobase/tests/package_sessions.rs`, create `client/tests/auth-package-session.test.ts` (with a fixture package that has the proof and demo routes)

**Interfaces:**
- Produces: JSON `session: { id, kind, mfa, provedAt, package, reason }`; `ready.auth: { kind, mfa, scopes, package, reason }`; JS `ctx.session = { kind, package, reason }` (frozen) for a route or rpc call with a caller, `null` without one. Client: `auth.adoptSession(answer: SessionAnswer): Promise<void>` — browser: no refresh token in the answer, the cookie is already set, it keeps the access token and the user and becomes signed in; native: it stores `answer.refreshToken` in the key store as a sign-in does; an answer of another shape throws `TypeError`. Testing: `server.adopt(answer): SignedIn` (bearer = `answer.accessToken`; `refresh` for a native answer), `server.fetch(path, init?: RequestInit & { origin?: boolean })` adds the app's `Origin` when `origin: true`.

- [ ] **Step 1: Write the failing tests**
  - `package_sessions::r6_and_r9_show_package_and_reason` (auth): R6 of a package session → `session.kind == "package"`, `package`, `reason`, `provedAt == 0`; R9 item has the same.
  - `auth::ready_auth_has_package_and_reason` (sync): `hello` with a package session token → `ready.auth` has `kind: "package"`, the package and the reason; a user session → both null.
  - e2e `package_sessions::ctx_session_shows_the_kind`: a route called with a package bearer answers `ctx.session` → `{kind:'package', package:'demo', reason:'r'}`; with a user bearer → `{kind:'user', package:null, reason:null}`; a public route without a bearer → `null`; an rpc function the same.
  - client `auth-package-session.test.ts`: (a) native path: proof route → start route answer → `auth.adoptSession(answer)` → signed in; a socket `ready` shows kind `package`; `server.adopt(answer).fetch('/api/auth/me')` → kind `package`; (b) browser path: `server.fetch(startPath, {..., origin: true})` gets a cookie; (c) the demo path: a seeded demo user and a route that starts without proof → signed in; (d) the adopted session gets 403 `not_allowed` on `auth.account.changePassword(...)`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-auth --test integration -- package_sessions::r6_and_r9`; `cargo test -p ferrobase-sync --test integration -- auth::ready_auth_has`; `cargo test -p ferrobase --test integration -- package_sessions::ctx_session_shows`; `sh -c 'cd client && pnpm vitest run tests/auth-package-session.test.ts'`.

- [ ] **Step 3: Implement** as listed.

- [ ] **Step 4: Green**, fmt, **workspace clippy**, `pnpm exec tsc --noEmit -p client`.

- [ ] **Step 5: Commit** `feat(client): adoptSession, and the kind package in every session view`

Mutation check: drop `package` from `ReadyAuth` serialization → `ready_auth_has_package_and_reason` fails.

### Task 11: The end of package sessions (package removal, grant revoke, marker clear)

**Files:**
- Modify: `crates/ferrobase-auth/src/package_sessions.rs` (`Auth::end_package_sessions(&self, package: &str, reason: &str) -> AuthResult<usize>`, uses `Which::PackageSessionsOf`), `crates/ferrobase-auth/src/package_sessions.rs` `set_demo_package` (a clear or a change of the marker ends `Which::DemoSessionsOf(user, old)` with reason `demo_cleared` in the same write)
- Where the end runs (checked):
  - The hold transaction (`hold_work`, `crates/ferrobase/src/operation/steps.rs:1231`) runs on a raw connection in the system scope with no `Auth`, so the end cannot run inside it.
  - An operation of a running `serve` (`crates/ferrobase/src/operation/live.rs`): the context has `auth: Arc<Auth>` (`context.auth`, :1129) and `planned.uninstalled()` (:1147); after the hold commits, call `end_package_sessions(name, "package_revoked")` for each uninstalled package and for each package whose effective grant (`planned.new_app` grants, after `set_grants`) has no `sessions` while the old generation's grant had it.
  - A live grant revoke (`ferrobase package revoke <pkg>:sessions` on a running server): `grant_work` (`operation/live.rs:432-470`) swaps the pool with the new grant; after the swap, the same end. Test it next to `grants_commands::a_revoke_on_a_running_server_applies_at_once` (`crates/ferrobase/tests/grants_commands.rs:369`).
  - The start: the old and the new app package sets are compared by `operation::base_set::at_start` (`crates/ferrobase/src/operation/base_set.rs:332`, through `plan_base_set` :212; `BaseSetPlan` :119 has `removals` and `uninstalled`), called at `crates/ferrobase/src/lib.rs:1523`, and run by `run_at_start` (base_set.rs:396) at `lib.rs:1652` — before the backend and `Auth` open. An operation of the CLI with no server also has no `Auth`. So the start uses a sweep after `Auth` opens (where `backend::attach_services` gets `services.auth`, backend.rs:810): end each live `kind = 'package'` session whose package is not a package of the app now, or whose grant in force has no `sessions` (`App::grants()`, app.rs:899). The sweep covers a removed app package, a dropped `sessions` in a manifest, and an offline CLI uninstall or revoke. It is one more `Which` form (`PackageSessionsNotIn(&[&str])` — bind the names; no SQL text from a variable: one statement per package with `Which::PackageSessionsOf`, or `json_each(?1)` of a bound JSON array).
- Test: `crates/ferrobase-auth/tests/package_sessions.rs`, `crates/ferrobase/tests/grants_ops.rs`, `crates/ferrobase/tests/grants_commands.rs`, `crates/ferrobase/tests/operation_start.rs`

**Interfaces:**
- Consumes: Task 3 `Which` variants; Task 5 `set_demo_package`; Task 8 sessions.

- [ ] **Step 1: Write the failing tests**
  - `package_sessions::a_marker_clear_ends_demo_sessions`: a demo session and an email-proof session of one user for `demo` → `set_demo_package(None)` → the demo row ended (`demo_cleared`), the email row live; a socket of the demo session closes (`Sockets` revoke, as the sign-out tests observe it).
  - `grants_ops::uninstall_ends_the_package_sessions`: an operator package with a live package session → uninstall → the row ended `package_revoked`; R3 of it → `invalid_refresh`.
  - `grants_ops::an_upgrade_without_sessions_ends_them`: an operator upgrade whose manifest has no `sessions` → the sessions end; an upgrade that keeps the same `sessions` keeps them.
  - `operation_start::a_removed_app_package_ends_its_sessions`: an app package removed between two starts → its sessions end at the second start.
  - `grants_commands::a_live_revoke_of_sessions_ends_them`: a running server, an operator package with `sessions` and a live package session → `package revoke <pkg>:sessions` → the row ended `package_revoked`.

- [ ] **Step 2: Run them; they fail.** `cargo test -p ferrobase-auth --test integration -- package_sessions::a_marker_clear`; `cargo test -p ferrobase --test integration -- grants_ops::uninstall_ends grants_ops::an_upgrade_without_sessions grants_commands::a_live_revoke_of_sessions operation_start::a_removed_app_package_ends`.

- [ ] **Step 3: Implement** as listed; the end of a live operation runs after the hold commits, before the new pool serves; the start sweep runs after `Auth` opens and before the server takes requests.

- [ ] **Step 4: Green**, fmt, clippy `-p ferrobase-auth -p ferrobase`.

- [ ] **Step 5: Commit** `feat(auth): a package removal or revoke ends its sessions`

Mutation check: skip the "lost `sessions`" term → `an_upgrade_without_sessions_ends_them` fails.

### Task 12: Docs

**Files:**
- Modify: `docs/specs/2026-12-10-auth-1c-design.md`: 5.1 (`users.demo_package`), 5.2 (`_sessions.package`, `reason`, `method` of D1; `_credentials.package_made_at`), 7.1 (`knd = 'package'`), 12 (the new route column `limited` of D5: R3, R4, R6, R9; R9 own row; R43 `demoPackage` with step-up), 14.2 (class K: the three counts, the ceiling, T for a failed proof redeem), 19.3 (a package session never passes step-up; R43 fields), 21 (impersonation and package kinds share the column), 22a (`session.kind` `package`, `session.package`, `session.reason`), 23 (`session.package_start`, `user.created`, end reasons `replaced`, `package_revoked`, `route_failed`, `demo_cleared`), 24 (the three new settings in the table and the key count), 25 (`adoptSession`, `SessionView`/`ReadyAuth` fields, testing `adopt` and `fetch` origin); and a new section "Sessions from a package route" with R1-R21 in short form and the decisions D1-D10
- Modify: `docs/specs/2026-12-14-packages-4-design.md` (16.3: the capability `sessions`, its shape, the states, `grant_invalid`)
- Modify: `docs/specs/2026-12-06-js-runtime-3-design.md` (ruling 23: `proof: 'email'`, server mail, `{id}`, 15-minute cap; `ctx.auth.users.ensure`, `ctx.auth.sessions.start`, `ctx.session`)
- Modify: `README.md` (the Auth section and the server code section: the flow, the cap `auth.packageSessions.maxPerUser` 1000, `ttlMs`, the idle end, the demo marker and `auth set-demo`), `client/src/server.d.ts` and `client/src/auth/*.ts` doc comments
- Test: `crates/ferrobase/tests/readme.rs` (if it checks the README names of settings or commands, it must stay green)

- [ ] **Step 1:** Write the text.
- [ ] **Step 2:** Run `cargo test -p ferrobase --test integration -- readme::` and `pnpm exec tsc --noEmit -p client`; green.
- [ ] **Step 3: Commit** `docs: sessions from a package route`

Mutation check: none (docs); a reviewer checks that each binary value of the Global Constraints appears once in the spec text.

---

## Facts, checked (fact pass of 2026-12-23, origin/main 0ea1a0b73, unchanged at the pass)

1. App package grants: `installed_set` (`crates/ferrobase/src/app.rs:441`) sets the grant of each app package to `asked_of(&manifest)` (:500, :510, :519); operator packages get `Grants::effective(stored, asked)` (:333-335, :384-386, `App::set_grants` :911). The start compares the old and the new set in `operation::base_set::at_start` (base_set.rs:332, `plan_base_set` :212), called at `lib.rs:1523`, run by `run_at_start` at `lib.rs:1652` before `Auth` opens (Tasks 4 and 11 name the places).
2. Install order: `install` can run before the core migrations (a start-time change of the package set, a direct CLI operation; schema.rs:445-448). SQLite makes a trigger that names a missing column; the 0007 work relied on it and the test `operation_start::a_database_before_the_group_tables_starts_with_a_base_set_change` covers it (Task 5 extends it).
3. `AuthEventName` is at `client/src/auth/events.ts:9`; the set test is `crates/ferrobase-auth/tests/events.rs::the_client_union_of_event_names_equals_events` (:395). `events_read::superuser_only_prefixes_are_not_listed` (:497) also binds `EVENTS` to `MANAGER_EVENTS` + `SUPERUSER_ONLY`.
4. `RouteService` has no hub (routes_http.rs:360-379); Task 9 adds an allowed-origin field set from `instance.rs` (`hub` :110). The sign-in routes refuse a foreign Origin with `origin_refused` 403 (guard.rs:47-49, :91-100).
5. Mail capture: `MailService::open(&MailSettings::default(), ..)` writes `<data>/captured-mail.jsonl` (read as `mail_app.rs:82-85`); logs: `crate::log_lines::test_log(name)` / `.text()` / `.all_text()` (`crates/ferrobase/tests/log_lines.rs:100-128`). Both are modules of the one `integration` binary of `crates/ferrobase`, so a new `tests/package_sessions.rs` uses them.
6. `Place::attempt` (shared.rs:1387) is the one place: `side_context` once per attempt (:1499), `primitive` once per database request (:1575); the two `route.scope()` calls (:1722, :1804) are the only `RouteScope` builds.
7. PR #126 (seat check) is still open; `system_write_seated` and `SeatActor` are not on main. G19 has no code on main (`client_address` is `crates/ferrobase-auth/src/http/address.rs:24`).
8. `stepup.rs:139` (`reauth`) and `:341` (`require_step_up`) both refuse each kind that is not `user`; `api_tokens.rs:293`, `app_passwords.rs:193`, `impersonation.rs:78` too.
9. `token.rs:98` refuses each `knd` but `user` and `impersonation`: Task 1 adds `package` there.
10. `tokens::code_hash` and `Pool::new_code` are `pub(crate)` in ferrobase-js and `codes.issue` is a database primitive: Task 6 makes and stores the email-proof code in `code_value`, not in the binary.

## Owner decisions

Ruled by the controller (2026-12-23): `origin_refused` for a foreign Origin on a browser start; a seed `demo: true` may omit `password` (no password, not a pending invite, `package_made_at`); events `user.demo_set` / `user.demo_cleared` {package}; `user.created` {package, email}; the two D10 manager entries; D1, D2, D3, D4, D7, D8, D9.

Ruled later (2026-12-23, controller):
1. The manager view of `user.demo_set` / `user.demo_cleared`: superuser only, as D10 has it (fail closed; a manager sees less). A manager already reads `users.demo_package` itself (`userOrManager`), so `("user.demo_set", &["package"])` and `("user.demo_cleared", &["package"])` would show nothing new.

Not ruled yet: none.
