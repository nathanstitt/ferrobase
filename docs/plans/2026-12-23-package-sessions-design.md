# A session from a package route (TinyCld G10) — design

> Ruling (b), 2026-12-23: the capability `sessions` is removed. R5, R6 and Task 4 are superseded; see spec 22b.

Lane: package-sessions. PR 1 = G10. PR 2 = G14 (mail.send extensions), separate design after G10 is ruled.
Base: origin/main 0ea1a0b73. The TinyCld shapes are proposals; changes from them are rulings (R) below. Open questions
for the controller are (Q).

## Facts that drive the design (origin/main)

- F1. A JS route cannot set `__Host-fb_refresh`: `routes_http.rs` drops each `Set-Cookie` with the prefix `__host-fb_`.
- F2. `Prepared::insert` writes `proved_at = now`. A session of kind `user` made for a package would pass each step
  route (R12 set password with no old password, R17, R30 API token, R54 app password, R38) for 10 minutes.
  `require_step_up` and `api_token_create` already refuse each kind that is not `user`.
- F3. Impersonation is a session kind (`knd` claim, `_sessions.kind`, `session.kind` in rules, a route column that
  opens only R4, R6, R9). This is the model to copy.
- F4. `codes.redeem` returns the subject and keeps no record. `codes.issue` returns the code to JS; the package mails it.
- F5. Roles are app settings (`auth.roles`, `auth.managerRoles`, `auth.firstRole`). `superuser` is a flag.
- F6. `Actor::Package` may only disable a user (`manage::allow`). `user_create` needs a password, a hash or an invite.
  A user with no password and no identity is a pending invite (`invite::active`).
- F7. No `must_change_password` state exists in core (prep/must-change-password.md). No "invites only" setting exists
  in core; the seat check of PR #126 (`system_write_seated`, `SeatActor::Package`, `hooks.beforeSeat`) runs on each
  insert into `users`.
- F8. App packages get their capabilities automatically (grant state `App`); only operator packages need `--grant`.
- F9. JS host functions get request state only from `SideContext` / `RouteScope`, never from request text.

## Rulings

### The kind `package`

- **R1. A new session kind `package`.** `_sessions.kind = 'package'`, JWT `knd = 'package'`, `SessionKind::Package`
  in sync, data and rules: `session.kind` is `'package'`, `session.mfa` is false. `_sessions` gets two columns:
  `package` (the package name) and `reason` (1-200 bytes, printable, no control or line characters). `install`
  refuses an older `_sessions` shape ("start with a new data directory"), as for `_auth_events`. Why a kind, not a
  flag on `user`: every check that refuses "not `user`" (step-up, API tokens, app passwords, impersonation start)
  holds at once, and a route reads the kind from the token with no row read. Cost if wrong: one more kind in
  three crates.
- **R2. What it cannot do (controller ruling 4).** In `/api/auth` a package session may call only R3 (refresh), R4
  (sign-out), R6 (me) and R9 (own sessions, own row). Each other route answers `not_allowed` 403, checked by the
  route guard before the body, as for impersonation (a new column value, not a second table). So no password,
  email, MFA, identity, API token or app password read or change, no profile change (R7, R15), no reauth (R8), no
  admin route. `proved_at` is written as 0 (defence in depth for F2). The `token` frame works (it is how a socket
  renews). Data access (socket, v1, routes, RPC) is as the user; writes carry no commit mark.
- **R3. It has a refresh token** (unlike impersonation): a demo visitor keeps the session over a reload. Refresh,
  reuse, the grace time and the trim are as for `user`.
- **R4. Readable by the app (controller ruling 5).** `SessionView` (sign-in answer, R6, `ready.auth`) gets
  `kind: 'package'`, `package` and `reason`. R9 shows them. Server code: `ctx.session: {kind, package, reason} |
  null` on route and RPC ctx (null for no session). Rules: `session.kind`. No `session.package` rule value in this
  PR (Q6).

### The capability

- **R5. Manifest `capabilities.sessions`** (controller ruling 1):
  ```ts
  capabilities: { sessions: { start: ['member', 'guest'], create: 'guest', demo: true } }
  ```
  `start`: the roles a started session may have (1+). `create`: the role `ensure` gives, or absent (no `ensure`).
  `demo`: may start without proof for a marked user (R10). A new `Capability::Sessions`, stored in
  `_packages.grants`, shown by `ferrobase package grants`, given by `--grant <pkg>:sessions`. Each refusal for a
  missing grant is `capability_missing`.
- **R6. Role bounds, checked at the install AND at each call** (settings can change): each role in `start` and
  `create` is in `auth.roles`, is not in `auth.managerRoles`, and is not `auth.firstRole`. `create` is in `start`.
  The install refuses with `grant_invalid`; a call with stale settings refuses with `invalid_target`. A superuser is
  never a target, whatever the role.

### The proofs (controller rulings 2 and 3)

- **R7. An email proof is a server record, not the package's word.** `codes.issue` gets `proof: 'email'`. With it,
  `subject` must be an email; the server stores its auth normal form (section 5.3; `invalid_email` otherwise), and
  the TTL is at most 15 minutes. A successful `codes.redeem` of such a code records `(package, email)` in a proof
  slot of the current route call (`RouteScope`, a `Mutex<Option<..>>`; F9). The slot dies with the call: it is not
  visible to another request, an `after()` task, a job, a hook or a retry attempt of the call.
- **R8. Who mails the code (Q1, the main open question).** Recommended: with `proof: 'email'` the server mails the
  code itself (`codes.issue({purpose, subject, proof: 'email', mail: {subject, text}})`, text with a `{{code}}`
  place) and never returns the code to JS (`{id}` only). Without that, a package can show the code of
  victim@x on the page and the "proof" proves nothing. Cost: TinyCld makes one call instead of issue + mail.send.
- **R9. `ensure` and `start` need the proof.** `ensure({email})` needs a proof slot with exactly that normal-form
  email, else `proof_required` 403. `start(userId)` of an unmarked user needs a proof slot whose email equals the
  user's current `email`. One start per call (a second is `conflict`). The proof is not consumed by `ensure`.
- **R10. The demo marker is a core field.** `users.demo_package` (text, null): the one package that may start a
  no-proof session for this user. Guarded column (section 5.5): only the auth scope writes it. Read rule: "the user,
  or a manager". Who sets it: a seed (`ctx.users.create({..., demo: true})` sets the seed's own package, never
  another); the CLI `ferrobase auth set-demo --user <id|email> --package <name> | --clear`; R43 field `demoPackage`,
  superuser only, with step-up. Refused (`invalid_target`) on a superuser or a user whose role is a manager role or
  `firstRole`; a role or superuser change of a marked user to one of those is refused too (`demo_user_role`).
  `start` with no proof is allowed only when `demo_package` = the calling package AND the grant has `demo: true`.

### The calls

- **R11. Only in a route call, outside a transaction, hook, guard or `after()`** (`unavailable_here` otherwise). Not
  in RPC, jobs, cron, listeners or seeds: a session needs an HTTP answer. The route may be public.
- **R12. `ctx.auth.users.ensure({ email, name? })` → `{ user: {id, role, name, email}, created }`.** No `role`
  argument (TinyCld proposed one): the role is the grant's `create`. Found (by normal-form email, not deleted):
  returned as is, no change. Not found: one seated system write (`system_write_seated`, `SeatKind::Create`,
  `SeatActor::Package(name)`; `seat_refused` 402 passes through) makes the user: a new ULID, role = `create`,
  `email_verified` true, `name` = given (1-200) or the local part of the email, a `_credentials` row with the email
  and no password, and a mark (`_credentials.package_made_at`) that `invite::active` reads, so the user is not a
  pending invite. An app "invites only" policy is the app's `hooks.beforeSeat` (actor `package`). Event
  `user.created` with actor `package:<name>` and detail `{package, email}`.
- **R13. `ctx.auth.sessions.start(userId, { reason, ttlMs? })`** (TinyCld's `ctx` argument dropped: the host knows the
  call). In ONE writer transaction it reads the user again and refuses, in this order:
  `not_found` (missing or deleted) → `user_disabled` → `invalid_target` (superuser, role not in `start`, manager
  role, `firstRole`) → `proof_required` (R9/R10) → `mfa_enrolled` 403 (a confirmed TOTP) → `mfa_required` 403
  (`requireMfa` on) → `password_change_required` 403 (reserved: the check is added when that state exists; F7) →
  `insecure_transport`. Then it inserts the session and the event `session.package_start` with
  `{package, reason, proof: 'email'|'demo'}`, actor `package:<name>`.
- **R14. Lifetime.** `ttlMs`: 5 minutes to `auth.sessionMaxDays`; `expires_at` = the smaller of now + ttl and the
  absolute limit. The idle limit is as for `user`. Absent: the normal limits.
- **R15. The answer reaches the client by Rust, not by JS.** `start` returns the sign-in answer shape
  (`{accessToken, expiresAt, user, session}`, plus `refreshToken` only when the request has no `Origin`). The route
  puts it in its body. For a browser request Rust appends the `__Host-fb_refresh` cookie of THIS start to the
  route's answer (the call keeps it in its `RouteScope`; the F1 filter still drops every cookie that JS writes).
  When the route throws or answers 5xx, Rust ends the session (reason `route_failed`) and sends no cookie.
- **R16. A browser start needs the app's own `Origin`** (the CSRF check of the sign-in routes), else `forbidden`.
  This stops a foreign page from signing a visitor in to the demo account.
- **R17. Client.** `@ferrobase/client` gets `auth.adoptSession(answer)`: it takes a sign-in answer from an app route
  (browser: the cookie is already set; native: it stores `refreshToken` in the key store) and becomes signed in.

### Limits, events, end

- **R18. Throttle class K (package sessions), by client address:** `throttle.packageSessions` 30 starts and ensures
  per 15 minutes per address, and 10 starts per 15 minutes per target user. A failed proof redeem counts in class T
  by address. The address is the one of G19 (`client_address`, computed once per request). If G19 is not merged
  first, this lane adds only `client: Option<IpAddr>` to `RouteScope`, filled from the same computation; whoever
  merges second rebases.
- **R19. End.** Removal of the package, or a revoke of its `sessions` grant, ends its live sessions (reason
  `package_revoked`) in the operation step. A clear of a user's demo marker ends that user's demo-proof sessions.
  Disable, delete and sign-out everywhere end them as for each session.
- **R20. Tests (controller ruling 6).** `@ferrobase/client/testing`: `server.fetch(path, init)` calls the route, and
  `server.adopt(answer)` returns a `SignedIn` that acts as that session (bearer access token, refresh for native).
  `fetch` with `{origin: true}` sends the app's `Origin` to test the cookie path.

## Security checklist (every brief and review)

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

## Controller answers (2026-12-23)

- Q1 YES. With `proof: 'email'` the server mails the code: `codes.issue({purpose, subject, ttl, proof: 'email',
  mail: {subject, text}})`; `text` (and `subject`) are the package's, with one `{code}` place that Rust fills. The
  answer is `{id}` only. Tests: the issue answer and no log line hold the code. Without `{code}` in `text`:
  `TypeError`.
- Q2: `sessions` is automatic for an app package, needs `--grant <pkg>:sessions` for an operator package, and shows in
  the grant listing for both.
- Q3: no cap. Q4: `ensure` changes no existing user. Q5: R7 rename is blocked for a package session. Q6: later item.
- Q7: the codes `proof_required`, `mfa_enrolled`, `password_change_required` (reserved), `demo_user_role`,
  `grant_invalid`, the event `session.package_start` and the kind `package` are added.
- Required tests: a foreign `Origin` cannot start a browser session (R16); a package session has `proved_at` 0 and
  each step-up route refuses it.

## TinyCld points, controller rulings (2026-12-23)

- T1 (changes R18). One seeded demo user takes every demo visitor. The per-target limit (10 per 15 min) applies only
  to an email-proof start. A no-proof start of a `demo_package` target counts only in class K by address, plus an
  optional grant ceiling `demo: { maxStartsPerHour?: number }` (default none). So the grant shape is
  `sessions: { start, create?, demo?: true | { maxStartsPerHour?: number } }`.
- T2 (changes R2, adds R21). A package session sees only its own row in R9 (no other devices, addresses, user agents)
  and cannot end another session (R5, R10 are refused already by R2). **R21:** an operator setting
  `auth.packageSessions.maxPerUser` (default 1000) caps the live package sessions of one (user, package); a start
  over the cap ends the oldest (by `created_at`, reason `replaced`) in the same transaction. README states the cap,
  `ttlMs` and the idle end.
- T3 (changes R4, R10, overrides Q6). `users.demo_package` is a built-in field of `users` with the field read rule
  "the user, or a manager" (as `role`), readable by server code. Rules get `session.kind`, `session.package` and
  `session.reason` now: `{"_session": "package"}` and `{"_session": "reason"}`, text, null for a session that is not
  of kind `package`; no ordering (as the other session values).
- T4. The code mail (R8) takes `mail: { subject, text, html? }`; `text` and `html` (when given) each hold `{code}`.
- T5 (adds to R18). The proof-code mails count in class K by the normal-form email: at most 5 per 15 minutes per
  email (`throttle.packageCodesPerEmail` 5 in `windowMinutes`), and by address with the other class K hits. Over the
  limit: `rate_limited` before any mail. The app mail limit `mail.sendsPerMinute` also applies.

## Open questions for the controller (answered above)

- Q1 (security). R8: must the server mail an email-proof code itself (code never in JS)? Recommended yes.
- Q2 (security). App packages are granted automatically (F8). Should `sessions` need an explicit operator grant also
  for an app package? Recommended: no for app packages (the app developer ships the app), yes for operator packages
  — but the listing shows it for both.
- Q3. Cap live package sessions per (user, package)? A demo user may get thousands. Recommended: no cap; the idle
  limit and the trim bound them; a `ttlMs` is advised for demos.
- Q4. Should `ensure` set `email_verified` on an EXISTING user that proved the email? Recommended: no (no change to an
  existing user).
- Q5. R2 blocks R7 (rename) for a package session. TinyCld wanted "block profile changes"; confirm a guest who
  proved an email may not rename either.
- Q6. A `session.package` rule value now, or later? Recommended later.
- Q7. Codes added to the public set: `proof_required`, `mfa_enrolled`, `password_change_required` (reserved),
  `demo_user_role`, `grant_invalid`; `session.package_start` event; kind `package`. OK?
