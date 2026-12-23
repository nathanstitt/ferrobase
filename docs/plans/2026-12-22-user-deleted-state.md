# A Deleted User Keeps the Row: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A user delete puts the `users` row in the state "deleted" (id and name stay; address freed; every credential, session, token, membership and power removed) in place of a row delete. Clients see `deleted` through sync. Seeds keep a true removal.

**Design:** `docs/specs/2026-12-10-auth-1c-design.md` section 6a (and the changed lines of 16.1 and 29a).

**Tech stack:** Rust (edition 2024), rusqlite, TypeScript (`client/`).

**Machine:** brokkr. Every cargo command: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-user-deleted -- <cmd>` with `CARGO_BUILD_JOBS=16`, in the foreground, at most 10 minutes each.

**Status:** written 2026-12-22 at origin/main 3e40990c. Answers received 2026-12-22; go.

## Answers (binding, 2026-12-22)

- Q1 (coordinator): (a) a `deleted` bool, read by each signed-in user.
- Q2 (coordinator, within the owner's "free the email"): (a) `email` and `username` become null. Add a test that a row with no address can never gain a credential through `providers.rs:375` or any other path (Task 3).
- Q3 (coordinator): yes. A trigger refuses a raw `DELETE FROM users` outside the auth scope (`user_delete_refused`). Seeds use `user.purge`.
- Q4 (owner): nothing for now. No erase op and no purge op for admins. `user.purge` is for seeds only; Task 7 is dropped.
- Q5 (owner): a follow-up lane builds a core "user deleted" event and the offboard registry. Not in this lane.
- Rulings 1-13 accepted. Ruling 11: the lane that merges second renames its migration to `0008_*`.

## Owner questions (sent in one batch, 2026-12-22)

- **Q1 (format, hard to reverse).** The state on the row: (a) `deleted` bool, public read (recommended: matches `disabled`; simple client filter `eq(u.deleted, false)`); (b) `deleted_at` date, null when live (gives "deleted on" for history; client filter needs a null test); (c) a `state` enum (`active`, `deleted`; later `invited`, `disabled`), which duplicates `disabled` and R39's computed state.
- **Q2 (format, hard to reverse).** The address of a deleted row: (a) null, also `username` (recommended: not deliverable, not a sign-in name, no unique-index clash; username-only users already have a null address); (b) a placeholder `deleted-<id>@deleted.invalid` (RFC 2606 `.invalid`; unique by id). The placeholder must then be kept out of mail sends and out of R39 by hand, and it passes the address check of section 5.3, so a code path that copies `users.email` into `_credentials` (forced provider removal, `providers.rs:375`) could make it a sign-in name.
- **Q3 (security).** Refuse a `DELETE FROM users` by server code (raw SQL, JS `admin.db.sql`) outside the auth scope, with `user_delete_refused` (recommended: else server code can still remove a row and break history; today it can). Server code has no other user-delete path.
- **Q4 (security, privacy).** A permanent removal for a superuser: (a) none (recommended for now); (b) an "erase" op (R54 with step-up, socket op, CLI `auth erase-user --yes`) that sets the name of a deleted row to the empty text; the row stays, history shows "Deleted user"; for a privacy request; (c) a hard purge op with confirmation, which brings back the broken references.
- **Q5 (scope).** Package rows that name the user (for example mailbox members) stay. No event tells a package that a user was deleted: auth writes run no hook (`database.rs:6943`), and core has no offboard registry. Rules grant nothing to a deleted user, because it never authenticates. (a) Follow-up lane: a core "user deleted" event or offboard registry (recommended; it is its own design); (b) add it to this lane.

## Rulings of this plan (reversible; cost if wrong)

1. Delete sets `disabled` true too, so each of the about 15 existing `disabled` checks refuses a deleted user and the last-superuser and last-owner triggers fire with no change. Cost: R39 must show `deleted` before `disabled`.
2. `role` becomes the empty text (the column is `NOT NULL`, no CHECK). `check_role` never gives it, so no role list matches. Cost: an app rule `ne(user.role, 'guest')` over another row's role is true for it; a deleted user never runs a rule as `user`.
3. A new trigger `users_auth_change_deleted` does the private clean-up, as `users_auth_change_delete` does, so each path (also a raw `UPDATE` in the auth scope) gets it. The old delete trigger stays for purges. Cost: two trigger texts to keep equal; the existing list test covers both.
4. `users_deleted_final`: deleted is final on each path, the auth scope included. Cost: a mistaken delete needs a new invite with a new id; the old history stays on the old id.
5. Admin ops on a deleted row answer `not_found`; `resolve_user` skips deleted rows. Cost: the CLI cannot name a deleted user by address (by id it gets `not_found` too).
6. R40 with the id of a deleted row: `conflict` (the PK). Cost: none; clients make new ids.
7. `group_members` and `app_passwords` rows of the user are deleted in the same system write (captured). Cost: none; the FK cascade did this before.
8. Seeds: `ctx.users.delete` and the seed clean-up delete the state, then purge (`user.purge`, auth scope, deleted rows only). `ctx.users.create` purges a deleted row that holds its id when this package and environment is one of its seed owners (changed at Task 5 review: the strict "only this pair" reading stalled every run of a user that two packages seed); else `seed_user_seeded_by_other` / `seed_user_deleted`. `ctx.users.list` leaves deleted rows out. Cost: a seeded user that an admin deleted comes back on the next seed run, as today.
9. R39 leaves deleted rows out; a superuser passes `?deleted=true` to list them with `state: "deleted"`. Cost: a manager who is not a superuser cannot list deleted users.
10. The DAV trim treats a deleted row as gone. Cost: none.
11. The migration file is `0007_users_deleted.sql`. Lane audit-core adds `0007_audit.sql`; the second lane to merge renames its file to `0008_*`, blesses again, and updates the file lists. Cost: one rename at merge.
12. `user.deleted` keeps the old address in its detail (R48, superuser only). Cost: the address stays in `_auth_events` until the event trim.
13. Passkeys and OAuth grants do not exist in Ferrobase; the private-table list test makes a later table join both triggers. Cost: none.

## Global constraints

- TDD: red on an assertion first, then green. A new item starts as a stub with its final signature and a wrong result. No sleeps or time bounds except `HANG_GUARD`. No fixed ports, no real network. Temp dirs 0700 (`ferrobase_testlog::private_tempdir()`).
- No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable; trigger texts are fixed constants. No new process-wide state. No `unsafe`. Tasks start with `ferrobase_spawn` helpers.
- Tests that list keys, fields or files compare sets.
- One test binary per crate: `cargo test -p <crate> --test integration -- <file>::<test>` where the crate has one.
- Locally run only the task's new or changed tests (red, then green), `cargo fmt --all --check`, and one `cargo clippy -p <changed crates> --all-targets -- -D warnings`. CI runs the rest.
- Implementers edit only with Edit/Write, stage named paths only; each commit compiles. No mention of Claude or AI. Never `git stash`.
- Mutation check: for each guard (each trigger clause, each `not_found`, each list filter), the reviewer removes it and confirms a test goes red.

## Security checklist (every implementer brief carries it; every review checks it)

- **Scope and authority:** only the auth ops set `deleted`; `deleted` is in `AUTH_GUARD.users_columns`; the insert trigger refuses `deleted` true outside the scope. A package actor cannot delete (`not_allowed`, as today). Step-up on R44 stays.
- **Fail closed:** a deleted row is also `disabled`; every sign-in path (password, OTP, mail reset, invite accept, OIDC sign-in and link, Basic auth, app passwords, API tokens, refresh, `hello`, impersonation as actor and as target) refuses it. Deleted is final on each path.
- **No leftovers:** after a delete, no row of the user is in `_credentials`, `_auth_tokens`, `_pending`, `_otp`, `_totp`, `_recovery_codes`, `_api_tokens`, `_oauth_identities`, `_push_devices`, `group_members`, `app_passwords`; `_sessions` rows are ended with no secret.
- **Last superuser and last owner:** each path (R44, socket, CLI, seed) keeps both guards; two deletes at once of two superusers: exactly one passes.
- **Threads and races:** the state change, the clean-up and the session end commit in one transaction; the `_auth_changes` worker effect is idempotent.
- **Leaks:** a deleted row shows other users only `id`, `name`, `deleted`; the event detail is superuser-only.
- **Durability:** a crash after the commit leaves the `_auth_changes` row, replayed at start.
- **Limits:** no new loops over unbounded input; R39 paging unchanged.
- **Descriptors and temp files:** none new.

## File map (fact pass 2026-12-22, origin/main 3e40990c)

- Schema: `client/src/schema.ts` (`ferrobaseTables.users` type :1279 and value :1316; `deleted` with no field rule); blessed `crates/ferrobase/core/schema.compiled.json`; the hand copy `CORE_SCHEMA` in `crates/ferrobase-sync/src/test_support.rs:1193`; generated `ferrobase-fields.ts` fixtures (example/packages/notes, drive, client/tests/fixtures, crates/ferrobase-js/tests/fixtures/boards, crates/ferrobase/tests/fixtures/authority); `crates/ferrobase/tests/types_command.rs`; client tests `schema.test.ts`, `expand-types.test.ts`.
- Migration: new `crates/ferrobase/core/migrations/0007_users_deleted.sql` (`FERROBASE_BLESS=1`); file lists in `crates/ferrobase/src/core_package.rs:16-25`, `crates/ferrobase/tests/core.rs:318` and the users-touching set at `core.rs:361-389`; `migration_pins.rs`, `serve.rs`, `migrate.rs` name lists (as audit-core found).
- Auth: `crates/ferrobase-auth/src/schema.rs` (`TRIGGERS`, `PRIVATE_OBJECTS`, `AUTH_GUARD.users_columns` :313, insert trigger); `ops.rs` (`user_delete_from` :982, `resolve_user` :314, `map_guard` :145 gets `user_deleted`, `user_delete_refused`, `not_deleted`; new `user_purge`, a Rust function that only the seeds call: no route, socket op or CLI command); `manage.rs` (`admin_users` :318 filter and `state`; `target_in` :183); `http/admin_routes.rs` (R39 `deleted` param); `invite.rs` (R40 conflict); `impersonation.rs:118` (already refuses `disabled`).
- Seeds: `crates/ferrobase/src/seed_run.rs` (`delete_user_of` :878, `clean_user` :596, `create_user_of`, `users_of` :825).
- DAV: `crates/ferrobase-pkg-dav/src/trim.rs:149` (`gone`).
- Data guard: `crates/ferrobase-data/src/guard.rs:233` (no change if the trigger does the delete refusal).

## Tasks

### Task 1: the `deleted` field and migration
- [ ] Red: `core.rs` test that `users` has a public `deleted` bool, default false; client `schema.test.ts` for the type.
- [ ] Add the field in `client/src/schema.ts`; bless `schema.compiled.json` and `0007_users_deleted.sql`; update file lists, `CORE_SCHEMA`, fixtures.
- [ ] Green; fmt; clippy. Commit.

### Task 2: triggers and guard
- [ ] Red (`crates/ferrobase-auth/tests/schema.rs`, `guard.rs`): `users_auth_change_deleted` clears every cascade table and writes `_auth_changes` `deleted`; the list test covers both triggers; `users_deleted_final` refuses each listed change in and out of the scope and lets `name` change; raw `UPDATE users SET deleted` outside the scope is refused; raw `DELETE FROM users` outside the scope is `user_delete_refused` (Q3); an insert with `deleted` true outside the scope is `auth_column`.
- [ ] Add the triggers, the names in `PRIVATE_OBJECTS`, `deleted` in `users_columns` and in the insert trigger.
- [ ] Green; commit.

### Task 3: the delete op
- [ ] Red (`manage.rs`/`revoke.rs`/`control.rs`/`app_password_revoke.rs`/`push_devices.rs` tests, rewritten from row-gone to state): after R44 / socket / CLI the row stays with the name, `deleted` and `disabled` true, `superuser` false, `role` '', `email`/`username` null; `group_members` and `app_passwords` rows gone and captured; sessions ended, 4003; event `user.deleted`; the address can be invited again with a new id; R40 with the old id is `conflict`; last superuser and last owner still guarded; a deleted row (no address) never gains a credential: the forced provider removal (`oidc/providers.rs:375`), R12 set-password, the email change, the invite accept and the OIDC link each leave no `_credentials` / `_oauth_identities` row for it (Q2); a deleted user's open socket closes with 4003, also when a `hello` races the delete (model: `revoke::hello_races_revoke` in `crates/ferrobase-auth/tests/revoke.rs`; coordinator 2026-12-22: that test fails in CI and lane native-build fixes the race in PR fix-revoke-race; if this test is red for the same cause, record it, report the cause to the coordinator, and merge their fix rather than fix the race here).
- [ ] Change `user_delete_from` to the state write plus the membership deletes; map the new codes in `map_guard`.
- [ ] Green; commit.

### Task 4: deleted rows in reads and admin ops
- [ ] Red: R39 leaves deleted out; superuser `?deleted=true` lists with `state: "deleted"`, a manager gets `forbidden` for it; R41, R42, R43, R44, R45, R46, R47, impersonation and socket ops on a deleted user answer `not_found`; sign-in, OTP, reset, OIDC, Basic auth, refresh, `hello` refuse it (one test per path, set-based).
- [ ] `resolve_user`, `target_in`, `admin_users`, R39 parameter.
- [ ] Green; commit.

### Task 5: purge and seeds
- [ ] Red: `user.purge` deletes only a deleted row (`not_deleted` else); seed `ctx.users.delete` and the clean-up leave no row; a seed rerun after an admin delete makes the user again; `seed_user_seeded_by_other` / `seed_user_deleted`; `ctx.users.list` leaves deleted rows out; `demo_reset_seed` still passes.
- [ ] `ops::user_purge`, seed_run changes.
- [ ] Green; commit.

### Task 6: DAV trim and package handle
- [ ] Red: `the_trim_removes_the_rows_of_a_gone_user` also for a deleted user; `PackageUsers::admins` leaves a deleted manager out.
- [ ] `trim.rs` `gone` reads `deleted`.
- [ ] Green; commit.

### Task 7: dropped (Q4: no erase op)

### Task 8: docs and final review
- [ ] Spec 6a matches the build; 3c spec line about "a before hook on users and delete" corrected; whole-branch review; PR; CI; merge.

## SDD ledger

| Date | Item | Ruling / result |
|---|---|---|
| 2026-12-22 | Plan written; fact pass (opus) done | Owner questions Q1-Q5 sent |
