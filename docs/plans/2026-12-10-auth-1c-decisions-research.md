# Part 1c (auth): research and decision list

Date: 2026-12-10
Status: research. The owner decides each item. No spec and no plan exist yet.

Inputs: the overall design (`docs/specs/2026-11-30-ferrobase-design.md`, "Auth", lines 155 to 165), the specs of parts 1a, 1b, 2a and 2b, the code on `main`, and TinyCld (read only).

How to read the decision list: each decision has a question, options (with cost and risk), a recommendation, the decisions that depend on it, and a mark. `SECURITY` means that a wrong choice can let a person read or change data that is not theirs. `NOT` means that the choice changes only scope or cost.

The numbers from external sources (OWASP, RFCs) are from memory of those documents. The spec step must check each number against the source before it is fixed.

## 1. What exists now

### 1.1 Identity today

There is no authentication. The client names a user, and the server believes it.

| Fact | Where |
|---|---|
| `hello` carries `userId`. The comment says "The thin slice trusts it" | `crates/ferrobase-sync/src/protocol.rs:24-44` |
| The protocol version is 5 (the design text says 4; the null-logic part raised it) | `crates/ferrobase-sync/src/protocol.rs:11,17` |
| `hello` checks: one `hello` only, the protocol range, the id is a ULID, the user exists, the per-user connection limit. Then it makes the `Session` and answers `ready` | `crates/ferrobase-sync/src/server.rs:1639-1712` |
| `find_user` reads the `users` row as that user, with an empty role, and keeps `id` and `role` | `crates/ferrobase-sync/src/server.rs:1344-1372` |
| An unknown user gets the error `unknown_user`, then close 4002. The client stops for good | `server.rs:105`, `server.rs:1659-1666`; `client/src/connection.ts:1099-1113`, `:1475` |
| The session keeps the role from `hello` until the connection ends. The comment gives the open work to part 1c | `server.rs:995-997`; spec 1b, section 5 and section "decisions" (line 184) |
| The session fingerprint is a hash of the database id, the schema version, the user id and the role. A reconnect with another user or role takes snapshots | `server.rs:112-122`; spec 2a, section 8 |
| A user holds at most 32 connections | `server.rs:486-492`; spec 2a, section 10 |
| The WebSocket upgrade checks `Origin`: local hosts, plus each `--allow-origin`. A request with no `Origin` passes (a native app, a script) | `server.rs:682-713`, `:774` |
| `serve` refuses to start without `--insecure-dev-auth` | `crates/ferrobase/src/main.rs:514-518` |
| `--dev-user <id>[:<role>]` adds users at start, with raw SQL on the writer and no change capture | `main.rs:153-159`, `:405-412`; `crates/ferrobase/src/dev_users.rs:106-134`; `crates/ferrobase/src/lib.rs:358-365` |
| The client takes `userId` in `connect` and sends it in `hello` | `client/src/connection.ts:209-211`, `:1072-1073` |
| The example app reads the user from the URL (`?user=`) | `example/lib/db.ts:16-24` |

### 1.2 The `users` table

- Three core migrations make `users` with `id`, `_version`, `role` (text, default `member`) and `_seq` (`crates/ferrobase/core/migrations/0001_users.sql`, `0002_role.sql`, `0003_seq.sql`; `crates/ferrobase/src/core_package.rs:16-20`).
- The schema of `users` is in the client package: one field (`role`) and one rule, "a user reads the own row". No client can write `users` (`client/src/schema.ts:1166-1176`).
- A role is free text (`[a-z][a-z0-9_]*`, at most 32 characters). Each app names its own roles (`dev_users.rs:18-26`).
- There is no email, no name, no password, no session table and no token table.
- A package cannot change a core table. It extends `users` with its own table and a foreign key (design, line 130).

### 1.3 HTTP

- The router has two parts: `/ws`, and the static files of the web app for each other path (`crates/ferrobase/src/http.rs:13-18`). There is no `/api` route.
- The server listens on `127.0.0.1` only, with plain HTTP (`crates/ferrobase/src/lib.rs:378`). TLS and ACME are part 1e.
- Static answers have `nosniff`. There is no Content-Security-Policy header (`crates/ferrobase/src/static_files.rs:153-233`).
- The workspace has no crate for password hashing, signatures, random tokens or mail. It has `sha2` and `getrandom` only (`Cargo.toml:43-53`).

### 1.4 What earlier parts left for 1c

| Item | Source |
|---|---|
| The access token in `hello`, under a new protocol version | spec 2a, section 2 (line 25) and section 5 (line 45) |
| Close or refresh the sessions of a user who is deleted or whose role changes | spec 1b (line 18); spec 2a (lines 25, 414) |
| `@request` in rules | design, line 139; spec 1b (line 13) |
| Auth writes to `users` as a trusted system write through the change capture, so that subscribers and `_seq` stay correct | spec 2a (line 415) |
| Write keys are scoped to the user (`_writes` primary key is `(user, key)`) | spec 2a (line 290) |
| The test server prints "tokens for seeded users" | design, line 535 |
| Package HTTP routes run "with the caller's auth" | design, line 279 |
| Admin API: tokens with scopes; a superuser token reads each collection | design, lines 479-480 |

## 2. What TinyCld needs

TinyCld is the model app. All paths are below `/Users/nas/code/tinycld/tinycld/core/`. TinyCld uses PocketBase for the base and adds much of its own code, which shows where PocketBase was not sufficient.

| # | Need | Evidence |
|---|---|---|
| N1 | Roles on the user row: `owner`, `admin`, `member`, `guest`. The role is the only privilege axis | `lib/use-current-role.ts:6-12`; `server/pb_migrations/1940000000_backfill_and_require_users_role.js` |
| N2 | Each signed-in user can read the name and avatar of each other user. Ferrobase `users` is self-only | `server/pb_migrations/1800000002_users_allow_org_member_view.js:8-18` |
| N3 | Sign-in by username, not by email. The email is only the address for invites and resets. A package can add sign-in names through a registry | `server/pb_migrations/2090000006_users_sign_in_by_username.js:10`; `server/authidentity/authidentity.go:1-11` |
| N4 | No open sign-up. Only server code creates a user: invite, setup, the owner command, guest OTP | `server/pb_migrations/2035000000_users_create_superuser_only.js:11-12` |
| N5 | Invitations: an admin or owner invites; the link holds a token; 7 days; one live token for each user; the admin can copy the link, rotate it, or mail it to another address | `server/coreserver/invite.go:74`, `:307-330`; `invite_lifecycle.go:16`; `invite_link.go:55-117` |
| N6 | First-run setup: the server prints a setup code and a link; a guard counts wrong codes and locks for 10 minutes | `server/coreserver/setup_bootstrap.go:26-36`, `:105-106`, `:115-120` |
| N7 | A CLI command creates the first owner with no wizard, from a password or from a ready hash. It is idempotent | `server/coreserver/owner_command.go:33-55`, `:173-191` |
| N8 | Two identities for the first operator (a PocketBase superuser and a `users` row with role `owner`). The comments call this a trap | `setup_bootstrap.go:139-156`; `owner_command.go:43-51` |
| N9 | TOTP MFA of its own. PocketBase MFA is off, because it cannot do an authenticator app. One-use codes (the last step is stored), 10 recovery codes, an org setting "require MFA", forced enrolment | `server/mfa/gate.go:31-56`; `mfa/totp.go:45-82`; `mfa/recovery.go:25-64`; `components/settings/security/RequireMfaSection.tsx` |
| N10 | A pending sign-in step: after the password, the server gives a short token (5 min verify, 15 min enrol) that is not a session and is bound to its purpose | `server/mfa/pending.go:14-52`; `lib/sign-in-step.ts:6-16` |
| N11 | A temporary password that an admin sets; the user must change it at the next sign-in. An admin can also send a reset link to another address, with a rate limit | `mfa/gate.go:49-53`; `server/coreserver/admin_password_reset.go:15-33` |
| N12 | Disabled users: sign-in and token refresh are refused. A disabled user must not keep a session alive by refresh | `server/coreserver/disabled_guard.go:14-26` |
| N13 | "Sign out everywhere", and a password change, end each session, each pending step and each app password | `mfa/pending.go:36-40`; `server/authfactor/apppassword.go:116-120`; `coreserver/users_guard.go:127` |
| N14 | App passwords for protocol sign-in (DAV, mail clients): 16 letters, about 75 bits, SHA-256 at rest, `last_used` | `server/authfactor/apppassword.go:31-64`; `server/davauth/davauth.go:1-6` |
| N15 | Email OTP to make a guest account for a share link: 6 digits, 15 minutes, one use | `server/guestauth/guestauth.go:1-14`, `:34-41`, `:65-67` |
| N16 | The server is an OAuth authorization server for its CLI (device grant) and for integrations (code with PKCE), with a grant record that is checked on each request so that one device can be revoked | `server/oauth/oauth.go:1-13`; `oauth/ratelimit.go:15-38` |
| N17 | Passkeys, and a hand-over of a browser sign-in to the native app with PKCE | `server/passkey/routes.go`; `server/nativeauth/nativeauth.go:1-19` |
| N18 | Rate limits: 10 failures in 15 minutes for each (IP, identifier), in memory; only failures count | `server/davauth/ratelimit.go:25-45` |
| N19 | Audit events for security actions (`mfa.enabled`, `mfa.disabled`, `mfa.recovery_used`, `password.set_by_admin`, `password.reset_sent`, …). Admins only read the log | `server/pb_migrations/2090000002_audit_logs_security_actions.js:5-13`; `1960000000_audit_logs_admin_only.js` |
| N20 | Tokens are kept in AsyncStorage on native and in localStorage on web, in one key for each server. The client refreshes a token before it expires and goes to the sign-in screen when the refresh fails | `lib/auth-storage.ts:5-17`; `lib/pocketbase.ts:629-654` |
| N21 | A separate short token for file URLs (1 hour) | `server/pb_migrations/1900000000_extend_file_token_duration.js:11-17` |

Not used by TinyCld core:

- Sign-in with an external OAuth2 provider (Google and others). No client code calls it.
- Superuser impersonation. No core code calls it.

## 3. Background: what other projects and standards do

- **PocketBase** (its docs, "Authentication"). Users are rows of an "auth collection". A token is a stateless JWT (HS256), signed with a secret of the collection plus the `tokenKey` of the row. There is no refresh token: `authRefresh` exchanges a valid token for a new one. The only revocation is a change of `tokenKey`, which ends all tokens of the user. MFA needs two different methods of password, OTP and OAuth2; there is no TOTP. OTP is a code by email with an `otpId`; a request for an unknown address also returns an id. OAuth2 uses `state` and PKCE and links to an existing user by email. Impersonation gives a superuser a token for a user that cannot be refreshed. Passwords are bcrypt.
- **OWASP Password Storage Cheat Sheet.** Argon2id with at least 19 MiB of memory, 2 iterations, 1 lane (or 46 MiB, 1 iteration). Hash again at sign-in when the parameters changed. A pepper is optional.
- **OWASP ASVS 5.0 and NIST SP 800-63B.** A password has at least 8 characters (15 with no second factor in the newer NIST text), at least 64 are allowed, no composition rules, no forced rotation, a check against a list of breached passwords. A code sent out of band lives at most 10 minutes and is for one use. Recovery codes are for one use and are stored hashed. A TOTP code is accepted one time.
- **OWASP Authentication, Forgot Password and Session Management Cheat Sheets.** The same answer and the same time for a known and an unknown account. A reset token is random, for one use, short-lived and stored hashed. A reset does not sign the user in and does not remove MFA. Throttle by account and by IP; a hard lockout lets an attacker lock a victim out. A session has an idle limit and an absolute limit.
- **OWASP CSRF Cheat Sheet.** For a cookie: `SameSite`, a check of `Origin`, and a request that a plain HTML form cannot make.
- **RFC 9700 (OAuth 2.0 Security BCP).** PKCE for each client. An exact match of the redirect URI. No implicit grant and no password grant. A refresh token of a public client is rotated, with reuse detection, or is bound to the sender. A defence against mix-up (`iss`).
- **RFC 7636 (PKCE)**: `S256` only. **OpenID Connect Core**: `nonce`, checks of `iss`, `aud`, `exp` and the signature of the ID token, and the claim `email_verified`. **RFC 8252**: a native app uses the system browser, not an embedded web view. **RFC 8725**: fix the algorithm, set and check `typ` and `aud`. **RFC 6238**: TOTP.

## 4. The decision list

30 decisions in 7 groups: 28 are SECURITY and 2 are NOT. The order is the order in which they must be made.

### Group A: the base

#### D1. Which pieces of part 1e does 1c bring forward? — NOT

1c needs mail (reset, verification, OTP, invites), a place for secrets, and a trim of old rows. All three are in part 1e, and 1e depends on 1c.

| Option | Cost | Risk |
|---|---|---|
| A. 1c defines small interfaces: a `Mailer` trait with a capture implementation (tests and dev read the mail from the log or a test endpoint), a key file (D13), and its own trim task as the tombstone trim has. 1e adds SMTP and templates | Small. No real mail until 1e | A real deployment cannot send a reset link until 1e |
| B. 1c builds SMTP through `lettre` now | Medium: configuration, templates, errors, tests | 1c grows; 1e must change it again |
| C. Move 1c after 1e | Zero work now | 1e needs auth for file URLs; the order becomes a cycle |

Recommendation: A, plus one simple SMTP sender only if the owner wants a usable deployment at the end of 1c. Each flow that sends mail also returns its link to an admin caller (N5 does this), so invites work with no mail.
Depends on it: D18, D19, D21.

#### D2. The public URL, TLS and the client's IP address — SECURITY

The server listens on `127.0.0.1` with plain HTTP. Links in mail need the public URL. `Secure` cookies need HTTPS. Rate limits need the real client address.

| Option | Cost | Risk |
|---|---|---|
| A. 1c requires `--public-url`. It trusts `X-Forwarded-For` only from the addresses of `--trusted-proxy` (default: none, so the socket's peer address is used). Non-local plain HTTP gets no auth cookie | Small | A wrong proxy setting makes each client share one rate limit |
| B. Trust `X-Forwarded-For` always | Smallest | A client sets the header and avoids each rate limit |
| C. No IP in 1c: limits by account only | Small | One client can try many accounts |

Recommendation: A. It is the only option where the limits of D18 hold.
Depends on it: D9, D14, D17, D18, D24.

#### D3. The model of a person: columns, the superuser, and who manages users — SECURITY

Three linked questions. (1) Which columns does `users` get, and who reads them? (2) Is a superuser a second table (PocketBase), a flag, or a role? (3) Who can invite, disable, and change a role?

| Option | Cost | Risk |
|---|---|---|
| A. One table of persons. `users` gets `email`, `email_verified`, `name`, `disabled`, and `superuser` (boolean). Passwords, sessions, tokens and MFA rows go in private core tables with a `_` prefix that are not collections, as `_writes` is. A superuser is a user with the flag. An app setting names the roles that can manage users (`auth.managerRoles`, default: none, so only a superuser) | Medium. One sign-in path | The flag must never be writable by a rule; a manager must not be able to give a role above the own one |
| B. Two tables: `users` and a separate superuser table | Medium, plus two sign-in paths | TinyCld's trap (N8): two identities for one person, with two passwords |
| C. A reserved role name (`superuser`) in `users.role` | Small | Roles belong to the app; a reserved word can collide, and one field then means two things |

Sub-question: read access to `users`. Today a user reads only the own row. TinyCld needs names for each user (N2). Options: keep self-only and let the app keep a profile table (the example app does this with `authors`); or let each signed-in user read `id` and `name`, with field read rules on the other columns.

Recommendation: A. For read access: each signed-in user reads `id` and `name`; `email`, `email_verified`, `disabled`, `role` and `superuser` have a field read rule (self, or a manager). Note that a field with a read rule cannot be in a unique index (design, line 141), so the unique index on the email must be on a private column or table.
Depends on it: every later decision.

#### D4. The sign-in name — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Email only, compared in lower case | Smallest | An app with hosted addresses (N3) cannot use its own names |
| B. Email, and an optional unique `username`; an app setting selects which of them signs in | Small | Two name spaces: a username that looks like another user's email must be refused |
| C. B plus a resolver registry for packages (N3) | Medium; needs sub-project 3 | A package decides who a name is |

Recommendation: B now; the registry of C when sub-project 3 exists. A name is normalised (Unicode NFKC, lower case) before each comparison, and a username cannot contain `@`.
Depends on it: D16, D17, D19, D25.

#### D5. Where do the auth operations run: HTTP or the WebSocket? — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. HTTP JSON routes below `/api/auth/`. The socket carries only the token in `hello` and a small set of session frames (D11) | Medium: the first API routes of the server | Needs the CSRF decision (D14) |
| B. Frames on the socket before `hello` | Medium | A socket with no user gets more surface; OAuth redirects and mail links need HTTP in any case, so there are two paths |

Recommendation: A. The routes get a stable error form (code, message), as the admin API will have (design, line 476).
Depends on it: D9, D10, D14.

### Group B: sessions and tokens

#### D6. The token model — SECURITY

The design says: short-lived signed access tokens (ed25519) and refresh tokens that the server can revoke.

| Option | Cost | Risk |
|---|---|---|
| A. The design's model. An access token is a JWT (EdDSA, `typ: at+jwt`, claims `sub`, `sid`, `iat`, `exp`, `aud` = the database id, `kid` in the header; no role in the token). A session is a row in `_sessions`. The refresh token is opaque (32 random bytes) and stored as a SHA-256 hash. Access lifetime 10 minutes | Medium: one signature crate and key management (D13) | A stolen access token works until it expires, unless D12 adds a check of the session |
| B. Opaque only: one random session token, looked up on each use | Small. Revocation is immediate with no more work. One instance and one SQLite file make the lookup cheap | Each HTTP request (each file, each image) reads the database. A later external verifier is not possible |
| C. PocketBase's model: a stateless JWT only, no session row | Smallest | No revocation of one device, no reuse detection; N16 shows that TinyCld had to add a grant record for this |

Recommendation: A, with the role read from the database at `hello` (as now) and not from the token, so that a role change needs no new token. B is a serious choice for a one-instance server; the owner must weigh the file-request cost against the key management.
Depends on it: D7 to D13, D26, D27.

#### D7. Refresh tokens: rotation, reuse detection and lifetime — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Rotate on each use. The row keeps the hash of the current and of the previous token. The previous token is accepted for 30 seconds (a lost answer, two tabs). An older token is reuse: the server ends the session and writes an audit event. Idle limit 30 days, absolute limit 180 days | Medium | A client that loses two answers in sequence is signed out |
| B. No rotation; a fixed refresh token with the same limits | Small | A copied token works for the life of the session with no signal |
| C. Rotation with no grace time | Medium | Two tabs of one browser refresh at the same time, and the user is signed out; RFC 9700 warns about this |

Recommendation: A (RFC 9700 for public clients). The grace time and the two limits are settings.
Depends on it: D9, D11, D12.

#### D8. One session row: what it holds, and what the user sees — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. `_sessions` holds: id, user, created, last used (written at most one time each 5 minutes), the sign-in method, the MFA time, the user-agent text, the last IP, and the actor for impersonation. The user gets a list of the own sessions and can end one | Small | The table holds personal data (IP); it needs a retention rule |
| B. The same, with no IP and no user agent | Smallest | The user cannot recognise a session in the list |

Recommendation: A, with the IP cut to a /24 (IPv4) or /48 (IPv6) prefix when the owner wants less personal data.
Depends on it: D12, D23, D29.

#### D9. Where the client keeps tokens — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Web: the refresh token is in a cookie (`__Host-` prefix, `HttpOnly`, `Secure`, `SameSite=Strict`, path `/api/auth`); the access token is in memory only. Native: both in the OS key store (Keychain, Keystore), and the refresh token goes in the request body | Medium. The web and native paths differ. Needs D14. Native needs a key-store module in the fixed module set of the store binary | A script on the page (XSS) can use the session while the page is open, but cannot copy the refresh token |
| B. Both tokens in `localStorage` on web and in AsyncStorage on native (TinyCld today, N20) | Smallest: one path | A script on the page copies the refresh token and uses it from another machine. Packages are full trust and run in the same origin. AsyncStorage is not encrypted |
| C. Web: the access token also in a cookie; no token is visible to JavaScript | Medium | The socket and each route then authenticate by cookie: CSRF and cross-site WebSocket hijacking become the main defence line |

Recommendation: A. Development note: a browser accepts a `Secure` cookie on `http://localhost` but not on `http://<LAN address>`; web dev on a LAN address needs dev TLS or a dev-only fallback to B.
Depends on it: D10, D11, D14.

#### D10. The token in `hello`, and the end of the dev mode — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Protocol version 6: `hello` carries `token` in place of `userId`. The server serves version 6 only. `--insecure-dev-auth` and `--dev-user` are removed; `ferrobase dev` and the test server create users and print tokens (design, line 535) through a command (`ferrobase auth token --user <id>`) | Medium: each test of 2a and 2b that sends `userId` changes | None in production |
| B. Version 6 takes `token` or, with `--insecure-dev-auth`, `userId` | Small | The unsafe path stays in the release binary; one wrong flag in production removes all auth |
| C. The token in the URL query or in `Sec-WebSocket-Protocol` | Small | A URL goes into access logs and proxies |

Recommendation: A. New errors: `invalid_token` and `token_expired` (the client refreshes and connects again), `user_disabled`. The client option `userId` becomes a token source: a function that returns the current access token. A socket never authenticates by cookie.
Depends on it: D11, D12.

#### D11. An access token that expires during a connection — SECURITY

A socket can stay open for days. The access token lives 10 minutes.

| Option | Cost | Risk |
|---|---|---|
| A. The socket is bound to the session (`sid`) at `hello`. It stays open while the session is live. The server, which holds all session state, closes it at a revoke (D12) and at the session's limits. The client can ask for a new access token on the socket (frame `token`, answer `token` with the new text) for its HTTP requests | Small | Each revoke path must reach the hub; a missed path leaves a socket open. A test must cover each path |
| B. The client must send a new access token in an `auth` frame before the old one expires; else the server closes | Medium | A slow client or a sleeping tab loses the socket often; the server still needs A's push for a fast revoke |
| C. The server closes each socket at token expiry; the client connects again | Small | A reconnect each 10 minutes for each client; all subscriptions resume |

Recommendation: A. It is the design's sentence ("A client refreshes its token over the open WebSocket. A revoke closes the socket"). The `token` frame does not rotate the refresh token; only the HTTP refresh does. On web, where the refresh token is in a cookie, a socket cannot set a cookie, so this split is necessary.
Depends on it: D12.

#### D12. Revocation — SECURITY

| Event | Recommended effect |
|---|---|
| Sign-out | End this session; close its sockets (close code 4003, the client goes to the sign-in screen) |
| "Sign out everywhere" | End each session of the user, each pending step, and each impersonation session on the user. API tokens stay unless the user also selects them |
| Password change or reset | As "everywhere", except the session that made the change. App passwords and API tokens: see D27 |
| User disabled or deleted | End everything of the user at once, also API tokens. Refresh is refused (N12) |
| Role change | Close the user's sockets with a "connect again" code; the session stays. The new `hello` reads the new role, the fingerprint changes, and each subscription takes a snapshot (spec 2a) |
| MFA turned off by an admin | End each session of the user |

The open question is how fast a revoke is for HTTP requests that hold a valid access token:

| Option | Cost | Risk |
|---|---|---|
| A. The server keeps the ids of ended sessions in memory for the access lifetime, filled from `_sessions` at start. Each HTTP check and each `hello` reads it. A revoke is immediate | Small | The set must be built again after a restart, before the listener opens |
| B. No check: an access token works until it expires (at most 10 minutes) | Zero | A removed user keeps HTTP access for 10 minutes |
| C. Each HTTP request reads the session row | Small | The cost that option A of D6 was to avoid |

Recommendation: A. The trusted write to `users` (role, disabled, delete) goes through the change capture, and the hub acts on that commit, so no path can change a user and miss the sockets.
Depends on it: D26, D27, D28.

#### D13. The secrets that the server keeps, and their rotation — SECURITY

The secrets: the ed25519 signing key; a key that encrypts TOTP secrets and OAuth client secrets at rest; a key for keyed hashes of short codes (OTP, recovery codes).

| Option | Cost | Risk |
|---|---|---|
| A. One master key, outside the database: the env variable `FERROBASE_SECRET_KEY`, or else a file `<data>/secret.key` (mode 0600) that the server makes at first start. Sub-keys come from it by HKDF. The signing keys are rows in the database, encrypted with a sub-key, each with a `kid` | Medium. It is the design's sentence for part 1e ("Secrets: in the database, encrypted with a key from env") | A backup of the data directory that includes the key file holds everything. A lost key ends each session and each TOTP enrolment |
| B. All keys in clear in the database | Small | A copy of the database (a backup, a read-only SQL tool) lets the reader sign a token for each user |
| C. All keys from env only | Small | No rotation without a restart and a configuration change |

Rotation (with A): `ferrobase auth rotate-key` adds a signing key and makes it current. The old public key verifies until the access lifetime has passed, then it is removed. Sessions stay, because a refresh token is opaque. A change of the master key is a separate command that encrypts the rows again.

Recommendation: A, and backups (1e) leave the key file out by default. The restore command of 1e must say what happens with no key.
Depends on it: D21, D22, D24.

#### D14. CSRF and cross-origin requests for the HTTP routes — SECURITY

With D9 option A, only the routes that read the refresh cookie are open to CSRF: refresh and sign-out.

| Option | Cost | Risk |
|---|---|---|
| A. Each `/api/auth` route that changes state requires `Content-Type: application/json` and an `Origin` that the server allows (the list of the WebSocket, `server.rs:682-713`), when an `Origin` is there. The cookie is `SameSite=Strict`. All other routes take a bearer token only. No CORS headers: the app and the API have one origin | Small | A native request has no `Origin` and passes; it has no cookie, so it has nothing to forge |
| B. A CSRF token (double-submit cookie) | Medium | More client code for no gain over A in current browsers |
| C. Nothing: rely on `SameSite` | Zero | An older browser or a sibling subdomain can send the cookie |

Recommendation: A. Also add headers to the SPA's HTML in 1c or 5c: a Content-Security-Policy and `frame-ancestors`; this is the main defence for D9's residual risk. The owner must say which part owns the CSP.
Depends on it: none.

### Group C: passwords and abuse

#### D15. Password hashing and the password rules — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Argon2id, 19 MiB, 2 iterations, 1 lane (the OWASP minimum), a 16-byte salt, PHC text | About 30 ms and 19 MiB for each sign-in | The lowest accepted strength |
| B. Argon2id, 64 MiB, 3 iterations, 1 lane | About 150 ms and 64 MiB for each sign-in | A burst of sign-ins needs memory; a small server can run out |
| C. Parameters calibrated at start to a time target (for example 100 ms) | Medium | Hashes differ by machine; a test cannot fix the numbers |

Common to all options:

- Hashing runs off the async threads, behind a semaphore (for example 2 at a time), so the memory use has a limit. This limit is also a queue that an attacker can fill; D17 must protect it.
- The PHC text holds the parameters. After a correct sign-in, when the stored parameters are not the current ones, the server hashes the password again and stores it.
- A sign-in for an unknown name hashes a fixed dummy value, so the time is the same (D16).
- The rules: at least 12 characters (setting, never below 8), at most 256 bytes, no composition rule, no forced rotation, and a refusal of each password in an embedded list of common passwords (about 10 000 entries). No call to an external service.

Sub-question: a pepper (a keyed hash before Argon2, key from D13). It protects the hashes when only the database leaks. It makes the master key necessary for each sign-in. Recommendation: no pepper.

Sub-question: accept bcrypt hashes (PocketBase) and upgrade them at sign-in, so that an app can import users. Recommendation: not in 1c, unless the owner plans an import (open question Q3).

Recommendation: A as the default, with the parameters as settings.
Depends on it: D17.

#### D16. Account enumeration — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Strict. Sign-in: one error (`invalid_credentials`) for an unknown name, a wrong password and a disabled user. Reset and OTP request: always the same answer, and the mail is sent after the answer. The same time for each case. A disabled user learns it only after correct credentials (N12 does this) | Small | A user with a typing error in the address gets no hint |
| B. Friendly: "no such account", "this account is disabled" | Zero | An attacker can list the accounts of an org |

Recommendation: A. The invite-accept page and the setup page are the only pages that say whether a token is valid. Row ids are ULIDs and show the creation time (design, line 110); the user list of D3 shows names to signed-in users only.
Depends on it: D17, D18, D21.

#### D17. Rate limits and lockout — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Throttle, no hard lock. Failures are counted in memory in sliding windows by (IP) and by (account name), also for names that do not exist. For example: 10 failures in 15 minutes for an account, 30 for an IP; then HTTP 429 with `Retry-After`. Only failures count. A global limit protects the hash queue. Mail-sending routes have a limit for each address (for example 3 in an hour) | Small | A restart forgets the counters (TinyCld accepts this, N18). An attacker can slow a victim's sign-in, but not block it for long |
| B. A hard lock after N failures until an admin or a mail link opens it | Medium | An attacker locks each known account |
| C. Counters in the database | Medium | Each failed sign-in is a write on the one writer: an attacker slows all writes |

Recommendation: A. Second-factor attempts are bound to the pending step, not to the IP: 5 wrong codes end the step (D23). IPv6 addresses count by /64.
Depends on it: D20, D21, D23.

### Group D: flows

#### D18. One-time tokens for mail flows: reset, verification, email change — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. An opaque token: 32 random bytes in base64url, with a prefix that names the kind. The table `_auth_tokens` holds the SHA-256 hash, the kind, the user, the expiry and the address it was sent to. Use deletes the row in the same transaction as the change. A new token of a kind ends the older ones | Small | None known |
| B. A signed token with no row (PocketBase) | Smallest | One use needs a trick (a key that changes with the password); no list, no early end |

Lifetimes (settings): password reset 30 minutes; email verification 24 hours; email change 30 minutes.

Effects that need a decision:

- A reset does not sign the user in, does not remove MFA, and ends the sessions as in D12.
- A reset link in the mail opens the web app of the server, also for a native user. The link holds the token in the fragment (`#`), so it does not reach a server log (N17 uses this).
- An email change needs the current password (or a recent sign-in, D23), a confirmation from the new address, and a notice to the old address.
- Must an address be verified before sign-in? Recommendation: an invite proves the address; only an email change makes an unverified address.
- An admin can make a reset link for a user and get the link in the answer (N11). Recommendation: yes for a manager (D3), with an audit event; never for a superuser target unless the actor is a superuser.

Recommendation: A.
Depends on it: D19.

#### D19. Sign-up and invitations — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. No open sign-up. A manager (D3) creates a user through an invite: the user row is made at once (so that other rows can point to it), with no password, and an invite token (D18 form, 7 days, one live token for each user). The answer holds the link; the mail is optional. The accept page sets the name and the password | Medium | A manager must not invite with a role that the manager cannot give (D3) |
| B. A, plus an app setting for open sign-up with email verification | Medium more | A public server gets spam accounts; needs a CAPTCHA or more limits |
| C. The invite is a row with an address; the user row is made at accept | Medium | Rows cannot point to an invited person before accept (TinyCld needs this) |

Recommendation: A for 1c; B later if an app needs it. A removed invite must not bring a deleted user back (`invite.go:303`).
Depends on it: D21, D25.

#### D20. First-run setup: the first owner — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. While `users` has no superuser, the server prints a one-time setup token to stderr at each start (design, line 164): 128 random bits, shown also as a link. `POST /api/auth/setup` with the token creates the first user, with `superuser` and the app's first role. 5 wrong tries lock the route for 10 minutes (N6). The route does not exist after the first superuser | Small | Each person who reads the server log before the owner can take the server. The token must not go to Sentry or to the log database |
| B. A, plus a CLI command `ferrobase auth create-user --superuser` that needs access to the data directory, takes a password from stdin or a ready hash, and is idempotent (N7) | Small more | A password in a shell history; the command must not take it as an argument |
| C. A default admin password | Zero | Never acceptable |

Recommendation: A and B. B is also the recovery path when the only superuser lost the password and the second factor. The app names its first role in its configuration (for TinyCld: `owner`).
Depends on it: none.

#### D21. Email OTP — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. OTP is a sign-in method in place of the password, off by default, turned on by the app. 6 digits, 10 minutes, one live code for each user, 5 wrong tries end the code. The request answer gives an `otpId`, and the sign-in needs both. The code is stored as a keyed hash (D13). An account with TOTP still needs TOTP | Medium | The mailbox becomes the only factor: a mail account that is taken gives the app account |
| B. A, and OTP can also make a guest user for an address that has no account (N15) | Medium more | Open creation of rows from an unauthenticated route; needs its own limits and a role with no rights |
| C. No OTP in 1c | Zero | The design lists it; TinyCld's share links need it |

Recommendation: A in 1c. For B, 1c gives server code a function "find or create a user for a proved address", and the package route that calls it arrives with sub-project 3. OTP is never a second factor in 1c.
Depends on it: D23.

### Group E: MFA

#### D22. TOTP and recovery codes — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. RFC 6238 with SHA-1, 6 digits, 30 seconds, a window of one step before and after. The secret has 160 random bits and is encrypted at rest (D13). The last accepted step is stored, and a code at or below it is refused (N9). Enrolment is complete only after one correct code. 10 recovery codes of 10 characters (50 bits), one use each, stored as hashes, shown one time | Medium | SHA-1 is what each authenticator app supports; other values break some apps |
| B. A, with SHA-256 or 8 digits | The same | Some authenticator apps ignore the parameters and show wrong codes |

Recommendation: A. One TOTP enrolment for each user. New recovery codes replace all old ones. Each use of a recovery code is an audit event and a notice to the user.
Depends on it: D23.

#### D23. MFA policy: the pending step, the org rule, step-up, and the admin reset — SECURITY

| Question | Options | Recommendation |
|---|---|---|
| The state between the first and the second factor | (a) a pending token that is not a session, bound to a purpose (`verify` or `enrol`), 5 or 15 minutes, 5 tries (N10); (b) a session with a "not complete" flag | (a). A flag on a real session is one missed check away from full access |
| "Require MFA" for the org | (a) a core setting that a superuser sets, with forced enrolment at the next sign-in (N9); (b) a list of roles that need MFA; (c) none in 1c | (a), and a superuser always needs MFA once one is enrolled |
| Step-up: a new proof before a sensitive action (change the password, the email or the MFA; make an API token; start impersonation) | (a) the session's last proof is at most 10 minutes old, else the route answers `reauth_required`; (b) the password in each such request; (c) none | (a) |
| A user who lost the phone and the recovery codes | (a) a manager removes the enrolment; the user enrols again at the next sign-in; an audit event and a mail go out; (b) the CLI only | (a) for members, and (b) for a superuser target |
| "Trust this device for 30 days" | yes or no | No in 1c |

Depends on it: D26, D27.

### Group F: external and delegated access

#### D24. Sign-in with an OAuth2 or OIDC provider — SECURITY

TinyCld core does not use this (section 2). The design lists it.

| Option | Cost | Risk |
|---|---|---|
| A. OIDC only, with discovery: one generic client for each provider that has an issuer URL (Google, Microsoft, Apple with small changes, each standard IdP). Authorization code with PKCE `S256`, `state` and `nonce`, an exact redirect URI, a check of `iss`, `aud`, `exp` and the signature of the ID token. The flow state is a row for 10 minutes, bound to the browser by a cookie | Large: an HTTP client, a JWKS cache, a new attack surface | A wrong check of the ID token gives an attacker each account |
| B. A, plus plain OAuth2 providers with their own user-info calls (GitHub and others) | Larger: code for each provider | Each provider has its own meaning of "verified email" |
| C. Move the whole item to a later part | Zero | The design's list for 1c gets shorter |

Native: the app opens the system browser on the server's web origin (RFC 8252) and gets a one-time code back through its URL scheme, with its own PKCE pair, as N17 does. The provider's redirect goes to the server, never to the app.

Recommendation: C or A, by the owner's plan (open question Q4). If it stays in 1c, build A only and build it last.
Depends on it: D25.

#### D25. Linking a provider identity to a user — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Link by (issuer, subject) only. A first provider sign-in works only for a user who is signed in and adds the link in the settings, or through an invite that the person accepts with the provider | Small | Less comfort: no automatic match |
| B. Link by email when the provider says `email_verified` and the local address is verified (PocketBase does this) | Small | A provider that lets a person claim an address gives that person the account. With closed sign-up (D19) the match is the only way in, so it is a strong target |
| C. A, plus B for the providers that an admin marks as trusted for a domain | Medium | The admin must understand the mark |

Recommendation: A. A provider sign-in never creates a user (D19). MFA of the app still applies, unless the admin marks the provider as "does its own MFA".
Depends on it: none.

#### D26. Superuser impersonation — SECURITY

TinyCld core does not use this. The design lists it.

| Option | Cost | Risk |
|---|---|---|
| A. A superuser, after step-up (D23), starts a session as the target. The session has an `actor`, lives at most 60 minutes, has no refresh token, and ends at sign-out, at expiry, or when the actor's own sessions end. Rules see the target's `user.id` and role. It is read and write. Each start and stop is an audit event, and each commit of the session is marked with the actor. The session cannot read or change credentials: no password, email or MFA change, no API token, no session list. A superuser cannot be a target | Medium | Each write looks like the target's to other users; only the audit log tells the truth |
| B. A, but read-only | Medium; the write path refuses | Support cannot repair data for a user |
| C. A, and the target gets a notice or must agree | Medium more | Slower support; more privacy |
| D. Not in 1c | Zero | The design's list gets shorter |

Recommendation: A, with a notice to the target after the fact (a mail or an event the app can show) as a setting. If the owner has no near use, D.
Depends on it: D28, D29.

#### D27. Personal API tokens — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. Form: `fb_pat_<id>_<secret>`, with 32 random bytes of secret and a short public id for the list and for the audit log. The server stores the SHA-256 hash; the secret has full entropy, so no slow hash is necessary (N14 does the same). The token is shown one time. It has a name, an expiry (default 90 days; "never" is an explicit choice) and `last_used` (written at most one time each hour). It acts as its user: the rules use the user's id and role, and the scopes only take rights away. It works on HTTP routes and can open a socket (`hello.token`) | Medium | A token with no expiry in a script lives for years |
| B. A, but HTTP only, no socket | Small less | An agent or a CLI cannot subscribe |
| C. The token is an access JWT with a long life | Small | No revoke, no `last_used` |

Scopes (with A or B):

| Option | Cost | Risk |
|---|---|---|
| S1. Three fixed scopes in 1c: `read`, `write`, `admin` (the admin API; only a superuser can make it). Finer scopes come with the registry "OAuth scopes" of sub-project 3 (design, line 282) | Small | A `read` token reads all that the user reads |
| S2. Scopes by collection and operation (`notes/notes:read`), made from the schema | Medium | Many scopes; package routes still need their own |

Other points: making a token needs step-up (D23). A token cannot make a token, change credentials, or impersonate. A password change does not end API tokens (they are separate credentials), but "disable user" does; TinyCld ends app passwords at a password change (N13), so the owner must choose. App passwords for protocol listeners (N14) are the same table with another kind, and arrive with the listeners of sub-project 3.

Recommendation: A with S1.
Depends on it: D28.

#### D28. `@request` in rules — SECURITY

Part 1b moved `@request` to 1c because it "has no useful content before auth". In PocketBase it gives a rule the caller, the body, the query and the headers. In Ferrobase a rule has the row and `user.id` and `user.role` already.

| Option | Cost | Risk |
|---|---|---|
| A. No `@request`. A small fixed set of session values in the place of it: `user.verified` (the email is verified), `session.mfa` (a second factor was proved), `session.kind` (`user`, `api_token`, `impersonation`). Each is fixed for the life of a connection, goes into the session fingerprint, and compiles to SQL and to the in-memory check as `user.role` does | Small to medium: the rule compiler, the differential tests, the schema format version | Each new value is a new way for a rule to be wrong; a value that can change during a connection would break the "fixed at `hello`" model |
| B. A, plus the scopes of an API token as a rule value | Medium | Scope logic spreads over each rule; a rule that forgets it gives a token full rights. D27 keeps scopes outside rules |
| C. The request body and headers in rules | Large | Headers are client text; the body is the row, which rules read already |
| D. Nothing in 1c; drop `@request` from the design | Zero | A rule cannot require MFA for a collection |

Recommendation: A with `session.mfa` and `session.kind` only, or D if the owner sees no near use. `user.verified` has little value when invites prove the address (D18). A change of one of these values closes the sockets as a role change does (D12).
Depends on it: none.

### Group G: records and scope

#### D29. The audit log of auth events — SECURITY

| Option | Cost | Risk |
|---|---|---|
| A. A core table `_auth_events` in the main database, written in the same transaction as the change. Fields: time, event, user, actor (for an admin action or impersonation), session, API token id, IP, user agent, a small JSON detail. Events: sign-in, failed sign-in for a known user, sign-out, refresh-token reuse, password change and reset, email change, MFA on and off, recovery code use, invite made and accepted, role or disabled change, API token made and removed, impersonation start and stop, key rotation, setup. Read by a superuser through the admin API (sub-project 7); a user reads the own events. Kept 400 days (setting) | Medium | Failed sign-ins are writes on the one writer; they must have a limit (D17) or go to memory counters only |
| B. The same table in the separate log database (design, line 100) | Medium | Not in the transaction of the change: an event can be lost, or exist for a change that rolled back |
| C. Structured log lines only | Small | No query for an admin; logs rotate |

Recommendation: A. The log never holds a token, a code, a password or a full unknown sign-in name. Failed sign-ins for unknown names go to the log lines only. The general audit registry for packages (design, line 282) is sub-project 3 and can use the same table later.
Depends on it: none.

#### D30. What 1c leaves to later — NOT

| Item | Why later | Risk of the delay |
|---|---|---|
| Passkeys (WebAuthn) | The design says later. A self-hosted domain cannot be in the store binary's entitlements, so native needs the browser hand-over (N17) | TinyCld has them; a move of TinyCld would lose a feature |
| The OAuth-provider role (device grant, code grant for integrations) | The design says later (lines 165, 470) | TinyCld's CLI signs in this way (N16). Until then a CLI uses an API token (D27) |
| App passwords and protocol sign-in | Needs the listeners of sub-project 3 | None in 1c |
| A resolver registry for sign-in names (N3), guest creation by a package route (N15) | Needs sub-project 3 | None in 1c |
| SMTP, templates, a mail queue | Part 1e (D1) | No real mail at the end of 1c |
| Signed URLs for files (N21) | Part 1e. 1c must leave room: a signing sub-key (D13) | None |
| Open sign-up, CAPTCHA | No current need (N4) | None |
| "Trust this device", new-device mails, WebAuthn as a second factor | Not in the design | None |
| SAML, SCIM | Not in the design | None |

Recommendation: accept this list, and add D24 and D26 to it if the owner chooses C and D there.

## 5. Open questions (facts that the owner must give)

- Q1. Is a real deployment (a public URL, real mail) a goal at the end of 1c, or is 1c complete when the flows pass with captured mail? This selects D1.
- Q2. Which native modules can the store binary's fixed set hold? D9 option A needs an OS key-store module on iOS and Android.
- Q3. Must an app be able to import users with PocketBase bcrypt hashes? The design says that TinyCld does not have to move. This selects the bcrypt sub-question of D15.
- Q4. Is sign-in with an external provider necessary for the first apps? Which providers? TinyCld core does not use it. This selects D24 and D25.
- Q5. Who is the first user of impersonation, and is read-only sufficient? TinyCld core does not use it. This selects D26.
- Q6. Which roles of the first app manage users, and can an `admin` change an `owner`? This sets the defaults of D3.
- Q7. Does a rule in a planned app need "MFA was proved" or "this is an API token"? If not, D28 is option D.
- Q8. What is the smallest server (memory)? Argon2id at 64 MiB with 2 parallel hashes needs 128 MiB for sign-ins alone (D15).
- Q9. Is the IP address of a session and of an auth event acceptable personal data for the target users (GDPR), and for how long (D8, D29)?
- Q10. Which part owns the Content-Security-Policy of the web app: 1c, or the build parts (5a, 5c)? D9 depends on it for its remaining risk.
- Q11. After a password change, do API tokens stay (the usual model) or end (TinyCld's model for app passwords, N13)? This is in D27.
- Q12. The design text says protocol version 4; the code serves 5. 1c makes 6. Must the server serve 5 and 6 for a time, or 6 only (D10)? No released client exists, so the recommendation is 6 only.
