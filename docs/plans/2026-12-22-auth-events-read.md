# Managers read the audit log (auth-events-read; TinyCld G68 and G71)

Spec: `docs/specs/2026-12-10-auth-1c-design.md` (sections 3, 6, 6a, 12.7, 14.2, 23, 25). This plan changes sections 12.7, 23 and 25.

## Goal

A manager reads the rows of `_auth_events` about the users that the manager manages, through R48 (`GET /api/auth/admin/events`) and through a server call (`ctx.auth.events` of a JS route or rpc function). Today a user reads only the own events (R11) and a superuser reads all (R48). The log already records role, disable, enable, invite and delete in the transaction of the change, so this read also serves G71 (an audit of user admin actions).

## Design

### Owner scope (2026-12-22, binding)

A manager sees events about non-superuser users only. The kinds `key.*`, `secret.*`, `secrets.*`, `provider.*`, `setup.*` and `mail.*`, and each event about a superuser, stay superuser-only. A deleted user's events stay readable under the same rule.

### Terms

- **Reader.** The caller of R48 or of `ctx.auth.events`, read again from its session row at the call (`actor_of`; for the server call the `CallerCheck` of the call, then the users row).
  - A **superuser** reader (`users.superuser` true) reads each row, as R48 does today. Nothing changes for it except the new time filters.
  - A **manager** reader is a user whose role is in `auth.managerRoles` and in `auth.roles` (spec 3 and 6; the `manager` term of `manage::allow`). It reads the **manager view** below.
  - Each other reader is `forbidden` (403).
  - An API token reader on R48: unchanged (the scope `admin` works only while its user is a superuser). The server call refuses an API-token caller with `forbidden` (ruling 7).
- **Subject.** The `user` column of the row: the user that the event is about. The `actor` column is who did it. The read scope is by subject only.

### The manager view

A row is in the manager view of manager M when each of these holds:

1. **Kind.** `event` is in `MANAGER_EVENTS` (below). Every other kind is superuser-only: this is an allowlist, so a new kind is superuser-only until it is listed.
2. **Subject.** `user` is not null, and either `user` = M's id, or a `users` row with that id exists, has `superuser` = 0, and its role is strictly below M's role in `auth.roles` (the rule of `allow` for a target: a role not in the list, also the empty role of a deleted user, is below each listed role).
3. **Not a superuser at the event.** `subject_superuser` = 0 (a new column, below).

The view of a row:

- `detail` holds only the keys of the kind's entry in `MANAGER_EVENTS`; each other key is dropped (so the CLI `uid` and any later key never reach a manager).
- `ip`, `user_agent`, `session` and `api_token` are blank (`""`, `""`, null, null) when `actor` is not null and is not the subject, or when the row has `impersonation` = 1 (a write-time column: 1 when `session` names a session of kind `impersonation` at the write; the trim deletes ended session rows after 30 days, so the read must not look them up; Task 2 review, Critical 1). These fields describe the request of the actor; a superuser who impersonates or acts on a user must not show the own address to a manager. The subject's own requests (sign-in, MFA, sign-out) keep them (TinyCld decision 3: sign-in events keep address and browser).
- `id`, `at`, `event`, `user` and `actor` are as stored.

### `MANAGER_EVENTS` (kind → the detail keys a manager reads)

Audited against each write site at 21272ac1 (the fact pass of this plan). No listed key holds a token, a code, a password, a hash or key material. Email addresses and names are not secrets: a manager reads them in R39.

| Kind | Detail keys |
|---|---|
| `sign_in` | `method`, `mfa` |
| `sign_in.failed` | `method`, `purpose`, `protocol`, `reason` |
| `sign_in.failed_suppressed` | `method`, `purpose`, `protocol`, `reason`, `count` |
| `sign_out` | (none) |
| `sign_out.all` | `apiTokens` |
| `session.reuse` | `session` |
| `session.expired` | `reason` |
| `password.changed`, `password.reset`, `password.set` | (none) |
| `password.reset_link` | `by`, `sendMail`, `sendTo` |
| `email.change_requested`, `email.changed` | `old`, `new` |
| `email.verified` | `address` |
| `mfa.enabled`, `mfa.disabled`, `mfa.reset`, `mfa.recovery_regenerated` | (none) |
| `mfa.recovery_used` | `codesLeft` |
| `invite.created` | `role`, `sendMail`, `again` |
| `invite.revoked` | (none) |
| `invite.accepted` | `emailVerified`, `provider` |
| `user.role_changed`, `user.renamed` | `old`, `new` |
| `user.disabled` | `reason` |
| `user.enabled` | (none) |
| `user.deleted` | `email` |
| `api_token.created` | `tokenId`, `name`, `scopes`, `expiresAt` |
| `api_token.revoked` | `tokenId`, `name`, `scopes` |
| `app_password.created` | `appPasswordId`, `name`, `scopes` |
| `app_password.revoked` | `appPasswordId` |
| `basic_signin` | `method`, `protocol`, `appPassword` |
| `identity.linked`, `identity.unlinked` | `provider` |
| `impersonation.start` | `actor`, `target` |
| `impersonation.stop` | `actor`, `target`, `reason` |
| `token.cli` | `session` |

Superuser-only (not listed): `user.superuser_changed`, `mfa.required_changed` (an org setting, no subject), `provider.changed`, `provider.removed`, `key.rotated`, `key.master_rotated`, `secrets.reset`, `secret.set`, `secret.removed`, `setup.completed`, `setup.locked`, `mail.failed`, `mail.dropped`.

### `subject_superuser`

`_auth_events` gets the column `"subject_superuser" INTEGER NOT NULL CHECK ("subject_superuser" IN (0, 1))`. `events::record` sets it in the same transaction, from SQL with bound values only:

`subject_superuser = 1` when the subject is not null and either the subject's `users` row has `superuser` = 1, or `_auth_changes` holds a row of kind `superuser_removed` for the subject.

Reason: every event that changes `users.superuser` or deletes a user is written after the users update in its transaction (fact pass). A delete of a superuser sets `superuser` false before `user.deleted` and the `impersonation.stop` rows are written; the trigger of section 9.4 writes `superuser_removed` to `_auth_changes` in the same transaction, and the writer empties that table only after the commit. So these rows still get 1. A row that the change worker has not yet drained can mark a later row 1 too; that hides a row, never shows one (fail closed). The implementer verifies the trigger kind and name in `schema.rs`; if the delete does not write `superuser_removed`, stop and report.

Rows about a user who is promoted to superuser later are hidden at read time: term 2 reads the superuser flag of now (ruling 9). Rows of a demoted superuser written after the demotion (and after the drain) are 0: the user is no longer a superuser, so the manager rule applies to them. Rows from the superuser time stay 1.

**Older tables.** The product is not live; there is no upgrade path. `install` checks with `pragma_table_xinfo` (a static statement) that `_auth_events` has `subject_superuser`; when it does not, `install` fails with `storage` and the message `the table _auth_events has an older shape (no subject_superuser); start with a new data directory`. No `ALTER TABLE`.

### Filters, paging and limits

R48 takes `user`, `event`, `since`, `until`, `before`, `limit` (each at most one time; other names `invalid_request`).

- `since`: rows with `at >= since`. `until`: rows with `at < until`. Each is a whole number from 1 to `i64::MAX` (the existing `number` helper); `since >= until` when both are given is `invalid_request`.
- `before`, `limit`, `user`, `event`: as today. The page is newest first by `id`; `next` is the id of the last row of the page, or null. The filter is in the SQL, so a page of a manager is full when enough visible rows exist.
- A manager who names a `user` outside the view gets an empty page, not `forbidden` (no answer tells more than R39 does).
- Limit class G (600 in 5 minutes by client address), as today.

### The server call: `ctx.auth.events(filter)`

- In the `ctx` of a route call with a caller, and of an rpc call (`rpc.define`). Each other call (a public route with no caller, a job, `after`, cron, a hook, a seed, a migration step, a listener, a function rule of a channel) throws `unavailable_here`.
- `filter` is `{ user?, event?, since?, until?, before?, limit? }` with the checks of R48. The answer is `{ events, next }`, the same JSON as R48.
- It acts for the caller: the call's `CallerCheck` runs first (a caller that is gone throws `session_ended`; a fault throws `server_busy`), then the reader rule above. An API-token caller throws `forbidden`. An impersonation caller reads as the user it acts as, as `ctx.db` does.
- It never reads with full authority: `ctx.admin` gets no events read.
- Each call counts in class G under the key of the caller's user id (not the client address, which server code may not have). Over the limit it throws `rate_limited`.
- It is a side request (`auth.events`), served only where the call has a caller, through a trait that the binary gives the pool (as `mail.send` gets its `AppMail`). With no service attached it throws `unavailable_here`.

### The client

`@ferrobase/client/auth`: `auth.admin.events(filter)` takes `since` and `until`; `EventFilter.event` and `EventRow.event` have the type `AuthEventName` (the union of the 50 names, exported); the doc text says "a superuser reads each event; a manager reads the manager view". The server types of `ctx.auth.events` go in the declaration file of server code.

## Rulings

1. Manager = role in `auth.managerRoles` and in `auth.roles` (spec 3, 6). Subjects = the own id and the users the manager may act on (non-superuser, role strictly below). Narrower than "every non-superuser" (the owner's bound) and equal to TinyCld's request (lower role and own). Cost if wrong: an admin does not see another admin's or an owner's events; widen one term.
2. Subject = the `user` column. Rows with no subject are superuser-only. Cost if wrong: none for security.
3. A superuser actor on a normal subject: the row is visible (G71 needs it), with the actor id, but with the request fields blank. Cost if wrong: a manager sees fewer request details.
4. Detail is an allowlist projection per kind; an unlisted kind is superuser-only. Cost if wrong: a later kind needs a list entry before managers see it.
5. `subject_superuser` at write time, plus the superuser flag now (rule 2's `superuser` = 0), hides each row of a superuser time, also after a delete. Cost if wrong: an ex-superuser's later rows are visible after the demotion.
6. An older `_auth_events` stops the start (not live; no upgrade path). Cost if wrong: a dev data directory must be made again.
7. The server call: route and rpc callers only, no API tokens, no full-authority read, class G by user id. Cost if wrong: a later plan opens one more path.
8. A `user` filter outside the view is an empty page, not `forbidden`.
10. A deleted user with any row of `subject_superuser` = 1 is a deleted superuser: each row about that user is out of the manager view (a fourth term of the view). Reason: the change worker can write rows about a user after the delete commits and `_auth_changes` is drained (for example `app_password.revoked`); then the user has `superuser` 0 and the empty role. Cost if wrong: once the trim removes the marked rows (365 days), the later rows show.
9. A user promoted to superuser after events about the user exist: the earlier rows are hidden at read time by the superuser flag of now (term 2), not by a write at the promotion. Reason: one check, no rewrite of old rows, and it holds on each promotion path. Cost if wrong: none for security; a read joins `users`.

## Global Constraints (each task)

- Rust: no `unwrap`/`expect`/`unreachable` on production paths; never build SQL text from a variable (every value is bound; the SQL text is a static string); no new process-wide state; tasks start with the `ferrobase_spawn` helpers; no `unsafe`.
- Tests: TDD, each new test red on an assertion first (record the red output in the report). No sleeps or time bounds except HANG_GUARD. No fixed ports. No real network. Tests that list keys compare sets.
- Edit files only with Edit/Write. Stage named paths only. Each commit compiles. No `git stash`. No bare `npx`. No mention of Claude or AI in commits.
- Every cargo command, in the same command: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-auth-events-read/target CARGO_BUILD_JOBS=6 FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1` (Hermes, native and OTA tests are real on the Mac). Foreground only (timeout 600000). Run locally only: the task's own new or changed tests, `cargo fmt --all --check`, and `cargo clippy` on the changed crates (`-p <crate> --all-targets -- -D warnings`).
- Node: `source ~/.nvm/nvm.sh && nvm use 26 && <cmd>` in one command; tools through `pnpm exec` after `pnpm install --frozen-lockfile`.
- Docs text in ASD-STE100 style, short sentences, as the spec is written.

### Security checklist (each implementer and each review)

- Scope and authority: the reader is read again at the call; each term of the manager view (kind, subject not null, own-or-managed, role strictly below, superuser now, `subject_superuser`) is enforced in one SQL statement with bound values, and has a mutation check (the term removed → a named test fails).
- Fail-closed defaults: an unknown kind, an unknown detail key, a missing users row, a missing column, an absent service → no data.
- No secret in any row a manager reads (the payload test).
- Limits: page at most `EVENTS_PAGE`; class G for both paths; query text bounded (the existing `USER_BYTES`).
- Threads and races: the read is one read transaction; `record` computes `subject_superuser` inside the write transaction of the event.
- Durability: the column is written with each row; restarts change nothing.
- Descriptors and temp files: none new; test tempdirs 0700.

## Task 1: `subject_superuser` on each event row

Files: `crates/ferrobase-auth/src/schema.rs`, `crates/ferrobase-auth/src/events.rs`, tests in `crates/ferrobase-auth/tests/events.rs` (and `schema.rs` tests if a schema test lists columns).

- Add the column to the `CREATE TABLE` text of `_auth_events` (Design, `subject_superuser`).
- `events::record`: the INSERT sets `subject_superuser` from one static SQL expression over bound values: `CASE WHEN ?3 IS NOT NULL AND (EXISTS (SELECT 1 FROM users WHERE id = ?3 AND superuser = 1) OR EXISTS (SELECT 1 FROM _auth_changes WHERE user = ?3 AND kind = 'superuser_removed')) THEN 1 ELSE 0 END` (adapt the placeholders). Verify in `schema.rs` that the trigger on `superuser` true→false writes kind `superuser_removed`, also for the delete's update (spec 6a).
- `install`: the shape check of the column, with the error text of the Design.
- Tests (red first), each a named test:
  - `a_row_about_a_superuser_is_marked`: an event about a superuser → 1; about a member → 0; with no subject → 0.
  - `the_rows_of_a_superuser_delete_are_marked`: delete a superuser (with another superuser left) through the op → the `user.deleted` row has 1.
  - `a_demotion_marks_its_own_transaction`: R43/op demotion → the `user.superuser_changed` row has 1; an event about the user after the change worker drained `_auth_changes` → 0.
  - `an_older_events_table_stops_install`: a database whose `_auth_events` lacks the column → `install` fails with the message.
- Mutation checks (report each: change, the test that failed, then revert): drop the `users.superuser` term; drop the `_auth_changes` term.

## Task 2: the manager view in the auth crate

Files: `crates/ferrobase-auth/src/events.rs` (or a new `crates/ferrobase-auth/src/events_read.rs`), `crates/ferrobase-auth/src/manage.rs`, `crates/ferrobase-auth/src/account.rs` (types), tests in a new `crates/ferrobase-auth/tests/events_read.rs`.

- `pub const MANAGER_EVENTS: &[(&str, &[&str])]` with the table of the Design.
- `pub enum EventReader { Superuser, Manager { id: String, role: String } }` and a function that makes it from an `Actor` and the settings: superuser → `Superuser`; a manager (the same `manager` test as `allow`) → `Manager`; else `forbidden`. API-token actors keep R48's rule (only a superuser).
- `pub struct EventQuery { user, event, since, until, before, limit }` and `Auth::read_events(&self, reader: &EventReader, query: EventQuery) -> AuthResult<EventsPage>`. `admin_events` becomes this function with `EventReader::Superuser` (or is removed and its callers move).
  - The manager SQL: one static statement. Bind the manager id, the manager rank, the kind list (bind it: for example as one JSON text and `json_each`, or a static `IN (...)` list of literals written in the source; never from a variable), the filters. The role rank in SQL: bind `auth.roles` as JSON and take the index with `json_each` (a role not in the list ranks below each listed role); or read the ranks in Rust before the statement and bind the list of the roles strictly below M's role as JSON. Choose the simpler; no SQL text from a variable.
  - The request fields rule (blank when the actor is not null and not the subject, or the session is an impersonation session).
  - The projection of `detail` in Rust after the read (keep only the listed keys).
- Tests (red first):
  - **The matrix** `manager_view_matrix`: for each kind in `EVENTS` (iterate the constant; compare sets) × each subject (the reader itself, a managed member, a superuser, a deleted member, a peer of equal role, a higher role, a demoted ex-superuser's superuser-time row, a member promoted to superuser after its rows were written, no subject) × each reader (the user itself through R11's function, another member (`forbidden`), a manager, a superuser), write one row with `events::record` in a system write (with a detail that has each listed key plus a planted key `planted` = `"s3cret-<kind>"`) and assert the row is in or out of each reader's page as the Design says. Each assertion message names kind, subject and reader. Assert also: the superuser sees the planted key; the manager never sees it; the manager sees exactly the listed keys of the kind.
  - `request_fields_are_blank_for_another_actor`: a row with an actor that is not the subject, and a row of an impersonation session → blank fields for the manager, full for the superuser.
  - `superuser_only_prefixes_are_not_listed`: no `MANAGER_EVENTS` kind starts with `key.`, `secret.`, `secrets.`, `provider.`, `setup.`, `mail.`, and `user.superuser_changed` is not listed; each listed kind is in `EVENTS`.
  - `filters_and_paging`: `user`, `event`, `since`, `until`, `before`, `limit` for both readers; a page of the manager is full when hidden rows are between visible rows; `next` pages to the end.
- **The payload audit** `manager_payloads_hold_no_secret`: drive the real flows that write each listed kind where the test support makes that cheap (sign-in with password and TOTP, a wrong password, an OTP sign-in, a recovery code, a password reset with its link, an email change and verify, an invite and accept, API token create and revoke, an app password create and revoke and a Basic sign-in, role change, disable with reason, enable, rename, delete, impersonation start and stop, mfa reset). Collect every secret text the test sees (passwords, tokens, links, codes, TOTP secrets, recovery codes, refresh tokens, app password secrets) and assert that none is a substring of the JSON of the manager's page. Kinds that a flow cannot reach cheaply are listed in the test with the reason; the matrix covers their projection.
- `rows_of_a_promoted_user_become_hidden`: events about a member, read by the manager (visible); promote the member through the real op (R43 or the CLI op); the same rows are now out of the manager's page.
- Mutation checks (report each): remove each term of the manager view in turn (kind list, subject not null, own-or-managed, role strictly below, superuser now, `subject_superuser`, the request-fields rule, the projection) → a named test fails.

## Task 3: R48 for managers

Files: `crates/ferrobase-auth/src/http/admin_routes.rs`, `crates/ferrobase-auth/src/http/mod.rs` (the route table: R48 auth becomes manager), tests in `crates/ferrobase-auth/tests/manage.rs`, `crates/ferrobase-auth/tests/http_layer.rs`.

- `events` calls `admin(&state, &bearer, "R48", false)`, makes the `EventReader` from the actor, parses `since` and `until`, and calls `read_events`.
- The odd-input table of `http_layer.rs` gets: `since` and `until` not numbers, `since >= until`, each given two times.
- Tests (red first): a manager's R48 page has the managed member's `user.role_changed` row made by a real R43 and not the superuser's `sign_in`; a member is `forbidden`; `since`/`until` filter; the route table row says manager.

## Task 4: the server call `ctx.auth.events`

Files: `crates/ferrobase-js/src/side.rs`, a new `crates/ferrobase-js/src/auth_events.rs` (the trait `AppAuthEvents` and the `prepare` of the side request), `crates/ferrobase-js/src/server_module.js` (the `ctx.auth` object of route and rpc calls), the pool builder that attaches services, `crates/ferrobase/src/` (the binary's implementation: it runs the caller check, makes the `EventReader`, counts class G by user id, calls `read_events`), tests in `crates/ferrobase-js/tests/` (with a test service) and one end-to-end test in `crates/ferrobase/tests/` with a real auth backend.

- Follow the pattern of `mail.send` (`crate::mail::prepare`, `SideContext.mail`, `is_global` false, the permits rule) and of the listener side kinds for "served only where the call has a caller".
- The JS checks the filter shape; Rust checks it again (never trust the JS half).
- Tests (red first): a manager's route call gets the view; a member gets `forbidden`; a public route with no caller, a job, and a hook get `unavailable_here`; an API-token caller gets `forbidden`; a caller whose session ended gets `session_ended`; over class G → `rate_limited`; no `ctx.admin` path reads events.

## Task 5: the client and the server types

Files: `client/src/auth/http.ts`, `client/src/auth/admin.ts`, `client/src/server.d.ts` (or the declaration file of server code; find it), `client/tests/auth-admin.test.ts`.

- `AuthEventName` (the 50 names of `EVENTS`, exported), `EventFilter` with `since` and `until`, `EventRow.event: AuthEventName`. A test (Rust or TS) checks that the TS union equals the set of `EVENTS` (compare sets), so a new kind fails the build of the test.
- `ctx.auth.events(filter): Promise<EventPage>` in the server types.
- Test (red first): a manager signed in through the test server reads a managed member's event with `auth.admin.events({ user, since })`; a member gets `forbidden`.

## Task 6: spec and README

Files: `docs/specs/2026-12-10-auth-1c-design.md` (12.7 R48 row: "manager; superuser for each row"; 23: say that the manager subject rule (own, or a user the manager may act on) is narrower than the owner's bound "non-superuser users" on purpose: it matches the act-on rule of section 6 and TinyCld's G68 request; the new query names; 23: the manager view, `MANAGER_EVENTS`, `subject_superuser`, the rulings; 25: the helper), `README.md` (the Auth section: who reads the log; the server code section: `ctx.auth.events`).
