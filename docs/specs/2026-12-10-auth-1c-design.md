# Data core, part 1c: auth: design

Date: 2026-12-10
Status: built (2026-12-12), on the branch `auth-1c`, by the plan `docs/plans/2026-12-10-auth-1c.md` (Tasks 0 to 37). The sections below state what was built; section 32 lists each ruling of the build that changed the first text of this spec. The facts and the final measurements are in `docs/plans/2026-12-10-auth-1c-facts.md`. Not proved: real Safari (fact B14), `Linking` and a deep link with a fragment on a simulator or a phone (fact B15), and a real provider (Google, Microsoft, Apple, GitHub): the tests use the test provider in the process. The owner made each decision on 2026-12-10 (D1 to D30 of `docs/plans/2026-12-10-auth-1c-decisions-research.md`). This spec applies them. The owner answered the questions of the first draft on the same day; section 30 records the answers and two new questions.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 4 ("Auth"). Builds on part 1a, part 1b (`docs/specs/2026-12-01-data-core-1b-rules-design.md`) and part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`).

A mark such as "(D7)" names the decision that a statement comes from.

## 1. Goal

The server knows who each caller is. A person signs in with a password, a mail code or an external provider, and can add a second factor. A session can be ended from the server, and the end reaches each open socket at once. A script acts through an API token with scopes. A superuser can act as another user for support, with a record. The server has no trusted user id and no dev mode after this part.

Part 1c builds APIs only: HTTP routes below `/api/auth/`, CLI commands and server functions. It builds no page and no React component. The app owns each page.

**The data directory is private (review of Task 11, item 2; the owner can veto).** The database holds password hashes, and the directory holds the key file. `serve` and the direct path of `ferrobase auth` set the umask of the process to 077 before their first write, so that each file and directory that they make in the data directory gets mode 0600 or 0700. A data directory that does not exist is made with mode 0700. At start, a data directory that another user owns stops the start with a message that names the owner, whatever its mode and also for root (review of Task 12, item 7). A data directory whose mode lets the group or others in is set to 0700, with a `warn` line. Each file and directory below it that the user of the server owns loses its group and other bits (0600 and 0700 for the usual modes), with one `warn` line; a link is not followed (review of Task 12, item 6). The secret files `.env`, `secret.key` and `secret.key.new` keep their mode: a mode that lets another user read one still stops the start (sections 10 and 24.1), because such a secret may have leaked, and a silent fix would hide that. On macOS an extended ACL on the data directory, `db/` or a key file can let another user in: the CLI writes a `warn` line, and `serve` does not start unless `--allow-acl` is given. The check fails closed (review of Task 13, item 4): when `/bin/ls` cannot run or exits with an error, the path counts as one with an ACL, and the message gives the reason.

## 2. Not in part 1c

| Item | Where it goes |
|---|---|
| Pages, forms and React components for auth | The app. Components can come later |
| SMTP, mail templates, a durable mail queue | Part 1e. 1c has a `Mailer` interface, a capture implementation (D1), and a bounded queue in memory (section 15.1) |
| An undo link in the notice of a done email change, so that the owner of the old address can take the account back | Later (review 22, item 8) |
| An RBAC roles table. `users.role` then becomes a membership, and `auth.managerRoles` becomes a "manage users" permission. The superuser stays a flag outside RBAC | Later (D3, D30) |
| A resolver registry for sign-in names (D4, option C); guest creation from a package route (D21, option B) | Sub-project 3 |
| Open sign-up, CAPTCHA (D19, option B) | Later, if an app needs it |
| Passkeys (WebAuthn), WebAuthn as a second factor | Later |
| The OAuth-provider role (device grant, code grant for integrations) | Later. Until then a CLI uses an API token |
| App passwords and protocol sign-in (DAV, IMAP) | Sub-project 3. They use the table `_api_tokens` with another kind |
| Signed URLs for files | Part 1e. 1c reserves an HKDF label for the key (section 10) |
| "Trust this device", new-device mails, SAML, SCIM | Not in the design |
| An import of bcrypt hashes (Q3) | Not planned |
| Scopes by collection, and the registry "OAuth scopes" | Sub-project 3 |
| The admin API, its OpenAPI document and MCP | Sub-project 7. The routes `/api/auth/admin/*` of 1c move below it without a change of behaviour |
| A superuser who reads each collection without the rules | Sub-project 7 (see question 8) |
| A public JWKS route, and an external verifier of access tokens | Later |
| An in-app browser tab for the native provider flow | Later. 1c opens the system browser with React Native's `Linking` |
| Microsoft's `common`, `organizations` and `consumers` endpoints | Later. Their issuer is a template, and a generic client cannot check it (section 20) |
| The request body and headers in rules (`@request`) | Dropped. `session.mfa` and `session.kind` replace it (D28) |
| TLS, ACME, a listener on a public address | Part 1e |
| The existence leaks of the data core: a `conflict` on a unique index tells that a row holds the value; an insert with an id that exists tells that the id is in use; an update or a delete answers `not_found` for an id that does not exist and `rule_denied` for a row that the user cannot change | Later. The owner accepts them for now (section 29b) |
| The `_version` leak of hidden fields: a member's snapshot or resume delta of another user's `users` row shows a new `_version` when only a hidden field changed | Later. The same class as the existence leaks (ruling of the Task 5 review; section 29b) |

## 3. Terms

| Term | Meaning |
|---|---|
| Manager | A user whose role is in `auth.managerRoles`, or a superuser |
| Superuser | A user with `users.superuser` true. It is a flag, not a role |
| Session | One row of `_sessions`: one sign-in on one device |
| Access token | A signed JWT with a life of 10 minutes. It names a session |
| Refresh token | An opaque secret that gets a new access token. Only its hash is stored |
| Pending step | The state between the first and the second factor. It is not a session |
| Step-up | A new proof of identity that is at most 10 minutes old |
| API token | A long-lived secret of a user, with scopes, for a script |
| System write | A write to `users` by server code. It skips the rules and goes through the change capture |

## 4. Deployment inputs

- `serve` requires the public URL (`--public-url <url>`, or `FERROBASE_HTTP_PUBLIC_URL`): the origin that users type, with no path (D2). Mail links, the cookie rule, the token claim `iss` and the provider redirect URI use it. A start without it fails and names the flag.
- `--trusted-proxy <CIDR>` can be given more than one time. The default is none. The client address is the peer address of the socket. When the peer is in a trusted range, the server reads `X-Forwarded-For` from right to left and takes the first address that is not in a trusted range (D2). Over plain HTTP, each request to `/api/auth`, each request with a bearer to the routes and the files, and each upgrade of `/ws` must come from a loopback peer or from a peer in a trusted range; any other peer gets 403 `insecure_transport`. The rule reads the socket peer and the transport of the connection, never `X-Forwarded-For`; a request over TLS is not limited (plan 2026-12-14, plain HTTP rule). The routes, the RPC calls (at the upgrade of the sync socket, and for each call of the data API) and `ctx.client` of server code use this same client address, which the server computes one time for each request (TinyCld G19, js-runtime-3 spec section 23).
- For limits, an IPv4 address counts as itself and an IPv6 address counts as its /64 prefix (D17). For storage, the server cuts an address to /24 (IPv4) or /48 (IPv6) (D8).
- The refresh cookie exists only when the public URL is `https`, or its host is `localhost`, `127.0.0.1` or `[::1]` (D2, D9). On another plain HTTP origin, a browser sign-in is refused with `insecure_transport`. Web development on a LAN address needs dev TLS.
- `--insecure-dev-auth` and `--dev-user` are removed. `crates/ferrobase/src/dev_users.rs` is removed (D10).
- New crate: `crates/ferrobase-auth`. It holds the secrets, the password code, the token code, the flows, the `Mailer` interface and the axum router of `/api/auth`. `ferrobase-sync` gets a small trait `Authenticator` (a token in, an identity out) and three hub functions (section 9), so that it does not depend on the auth tables.
- While it runs, the server listens on a control socket in the data directory, for the CLI (section 26).

## 5. Data model

### 5.1 The `users` collection

`users` stays the one core collection of persons (D3). A core migration (`0004_users_auth.sql`) adds the columns. The generator writes it: it is the last core migration, and the test `crates/ferrobase/tests/core.rs` requires the last core migration to equal the generator's output (it is written with `FERROBASE_BLESS=1`).

| Field | Type | Read | Notes |
|---|---|---|---|
| `id` | ULID | each signed-in user | The client makes it at an invite (section 16) |
| `name` | text, required, default `''` | each signed-in user | The shown name, at most 200 characters |
| `role` | text, required, default `member` | the user, or a manager | As in part 1b. An app names its roles |
| `email` | text, null allowed | the user, or a manager | The normal form (section 5.3). A copy of `_credentials.email` |
| `username` | text, null allowed | the user, or a manager | A copy of `_credentials.username` |
| `email_verified` | bool, default false | the user, or a manager | |
| `disabled` | bool, default false | the user, or a manager | |
| `superuser` | bool, default false | the user, or a manager | |
| `demo_package` | text, null allowed | the user, or a manager | The demo marker: the one package whose route can start a session of the user with no proof (section 22b). A guarded column (section 5.5). Migration `0008_users_demo_package.sql` |

- The row read rule is true for each authenticated caller. The create and delete rules are missing, so no client inserts or deletes a user. No client writes `users` unless the app declares extra fields (`users.ts`, below). Then a client can write only those extra fields, and only under their write rules. A client never writes a built-in field.
- "The user, or a manager" is the field read rule `or(eq(u.id, user.id), inList(user.role, <auth.managerRoles>))`. An empty list makes the second part false.
- **How the list gets in.** The server embeds the compiled core schema (`crates/ferrobase/core/schema.compiled.json`) and cannot run the schema builder at start. So `core/schema.ts` writes the rule with one marker value, `inList(user.role, ['$managerRoles'])`, and the compiled file holds `{"_in": ["$managerRoles"]}`. At start, Rust replaces the marker in the JSON by the roles of `auth.managerRoles`, before it validates the schema. `$managerRoles` cannot be a role (a role matches `[a-z][a-z0-9_]*`). A compiled core schema with no marker, or with the marker in another place, stops the start.
- The handle `core.users` stays, for `exists` in an app rule. There is one core definition and no builder function with options. The core schema after the replacement is in the schema version, so a change of `auth.managerRoles` gives new sessions.
- A superuser whose role is not a manager role reads the private fields of other users through route R39, not through the collection.
- No field of `users` has a unique index: a field with a read rule cannot be in one (part 1b). The unique indexes are in `_credentials`.
- Each write to a built-in field of `users` is a system write (section 5.4).

**An app can add fields (`users.ts`).** Plan 2026-12-22 (app fields on users) adds this.

- The app declares the extra fields in `<app>/users.ts`: `export default extendUsers({ fields, fieldRules })`. They are real columns of `users`. Only `users` gets extra fields; `user_groups` does not.
- The allowed types are `text`, `int`, `real`, `bool`, `date`, `enumOf`, `json` and `file`. The client builder and the server merge refuse a `relation` field, a `unique` field, a `search` option, a field that is `required` with no `default` (so a required `file` field), a field with the name `id` or the name of a built-in field, a `fieldRules` key that is not an extra field, and a `users.ts` with no field. Ferrobase makes users (setup, invite, `create-user`) with no value for an extra field, so each extra field must accept no value. Each refusal names `users.ts` and the field.
- Each extra field must have an explicit read rule. The generator and the start refuse a field with no read rule. The row read rule of `users` does not change.
- With extra fields, `users` gets the update rule "the user of the row, or a manager" (`userOrManager`). The write rule of a field makes it narrower. A manager can write an extra field of each user, also of a user with an equal or higher role. This is true when the write rule of the field lets managers write. There is no role comparison. When managers must not write the field of another user, give it the write rule `eq(row.id, user.id)`.
- A field with no write rule gets the rule `or()`, which is always false: no client can write it, also a manager or a superuser. Each built-in field gets this rule too. So a client write that changes a built-in field is refused whole with `rule_denied`, whatever the app declares. A built-in field that a later version adds is closed in the same way.
- An app with no `users.ts` keeps the built-in schema text, byte for byte. It gets no file and no ledger row.
- The marker `$managerRoles` is allowed in `users.ts`, because the start fills it in the merged text. A package schema with the marker is refused.
- `exists` cannot read extra fields: `ferrobaseTables.users` stays the built-in definition.
- When a later Ferrobase adds a built-in field with the name of an extra field, the start stops with an error that names `users.ts` and the field.

### 5.2 Private tables

The auth crate makes these tables at each start, after the migrations, with `CREATE TABLE IF NOT EXISTS` (`ferrobase_auth::schema::install`), as `Database::open` makes `_writes` and `_tombstones` (part 2a). They are not in a core migration: a migration by hand cannot be the last core migration (the test of `core.rs`), and the product is not live, so there is no older shape to upgrade. `install` also makes the triggers of section 6 and of section 5.5; a table rebuild of `users` by a later migration drops triggers, and the next `install` makes them again.

Ruling R-g: `install` checks each of its objects at each start. A trigger that is missing, or whose SQL text is not the expected text, is made again. The shape check of the migration tools reads each trigger and stops the start for one that the schema does not declare. So the auth crate exports an explicit list of the names of its triggers on `users` (`PRIVATE_OBJECTS`), the binary gives the list to the shape check, and the check skips exactly these names. There is no skip by a name prefix: another trigger on `users` still stops the start.

 Each name starts with `_`, so the table is not a collection, the shape reader skips it and the change capture ignores it (as `_writes`, part 2a). Each table is `STRICT`. Times are milliseconds. "Cascade" means: when a user is deleted (the state "deleted" of section 6a, or a purge of the row), the user's rows in the table are deleted in the same statement. A private table has no foreign key to `users`: the triggers `users_auth_change_deleted` and `users_auth_change_delete` (sections 6a and 9.4) delete the user's rows in each "cascade" table.

| Table | Columns | Keys and indexes |
|---|---|---|
| `_credentials` | `user` (cascade), `email` (text, null), `username` (text, null), `password` (PHC text, null), `password_at`, `lost_method_at` (null: the time a forced R53, or a forced disable or new issuer of a provider (review 33, item 1), ended the user's only sign-in method; such a user is not "invited", so R13 reaches the user; the ruling after Task 32), `package_made_at` (null: the time that a package made the user with no password, through `ctx.auth.users.ensure` or a seed with `demo: true`; such a user is not "invited"; section 22b) | PK `user`; unique `email`; unique `username` |
| `_sessions` | `id` (22 characters: 16 random bytes in base64url), `user` (text, no foreign key), `kind` (`user`, `impersonation` or `package`), `package` (null: the package that started a session of the kind `package`), `reason` (null: the reason that the package gave, 1 to 200 bytes), `actor` (null), `actor_session` (null), `method` (for the kind `package`: the proof, `email` or `demo`), `created_at`, `last_used_at`, `proved_at`, `mfa_at` (null), `refresh_hash` (blob, null), `prev_hash` (blob, null), `prev_until` (null), `expires_at`, `ended_at` (null), `ended_reason` (null), `user_agent` (at most 256 characters), `ip` (cut), `grace_pair` (blob, null: the latest candidate pair, encrypted, until `prev_until`; section 8), `tokens_until` (the latest `exp` of an access token of the session, in milliseconds; section 9.4), `grace_replays` (the replays of the anchor in this window; 0 at each rotation and reissue; section 8), `generation` (the latest candidate, or the confirmed current generation; section 8), `high_generation` (the highest generation ever made), `anchor_generation`, `anchor_low`, `rotated_at` (null: the open anchor, its first candidate and the time of its rotation), `reissues` (of the open anchor), `late1_generation`, `late1_until`, `late1_seen`, `late2_generation`, `late2_until`, `late2_seen` (the two late windows; section 8), `family_key` (blob, null: 32 random bytes, encrypted with the sub-key `ferrobase/1/wrap/refresh-family`; the secret of each generation of the session's refresh token comes from it; erased when the session ends; sealed again at a master key rotation; section 8), `seq` (the number of the session sequence `_session_seq` at its start) | PK `id`; unique `refresh_hash`; index `prev_hash`; index `(user, ended_at)`; index `ended_at`; index `actor_session`; index `prev_until` where `grace_pair` is not null; a `CHECK`: `package` and `reason` are set when, and only when, `kind` is `package` |
| `_session_dead_pairs` | `session`, `low`, `high`, `until`: the generations `low` to `high` of the session are dead (section 8). A row goes with the end of its session, with its user, and at the trim after `until`. The trim takes for this the earlier of the wall clock and the wall time at the start plus the time of the monotonic clock since then, so a wall clock that jumps forward and back removes no row too early (a restart while the clock is forward can) | PK `(session, low)`; index `until` |
| `_auth_tokens` | `hash` (blob), `kind` (`reset`, `verify`, `email_change`, `invite`), `user` (cascade), `sent_to`, `new_email` (null), `created_by` (null), `created_at`, `expires_at` | PK `hash`; unique `(user, kind)`; index `expires_at` |
| `_pending` | `hash` (blob), `user` (cascade), `purpose` (`mfa_verify`, `mfa_enrol`), `method`, `tries`, `secret` (blob, null: the TOTP secret of an enrolment that is not complete), `created_at`, `expires_at` | PK `hash`; index `user`; index `expires_at` |
| `_otp` | `id` (22 characters), `user` (cascade; null for the row of an address that gets no code, review 27, item 1), `code_mac` (blob; random for a row with no user), `tries`, `name_key` (blob: the keyed hash of the class A name of the address, section 14.2), `known` (1 when R2 would find a user for that name), `expires_at` | PK `id`; unique `user`; index `expires_at` |
| `_totp` | `user` (cascade), `secret` (blob, encrypted), `last_step`, `confirmed_at`, `tries` (for an enrolment that is not complete: its wrong R26 codes; for a complete one: the user's wrong second-factor codes in the window of section 14.2), `tries_since` (null: the start of that window), `expires_at` (null: the end of an enrolment that is not complete) | PK `user` |
| `_recovery_codes` | `user` (cascade), `idx` (0 to 9), `hash` (Argon2id PHC text), `used_at` (null) | PK `(user, idx)` |
| `_api_tokens` | `id` (12 characters), `user` (cascade), `kind` (`personal`), `name`, `hash` (blob), `scopes` (text: names with a space between), `created_at`, `expires_at` (null), `last_used_at` (null), `revoked_at` (null) | PK `id`; index `user` |
| `_signing_keys` | `kid` (8 characters), `public` (blob), `secret` (blob, encrypted, null after the key is retired), `created_at`, `retired_at` (null) | PK `kid` |
| `_oauth_providers` | `id` (a slug, `[a-z][a-z0-9_]{0,31}`), `kind` (`oidc` or `github`), `name`, `issuer`, `client_id`, `client_secret` (blob, encrypted; null when the environment gives the secret, plan Task 32), `apple` (JSON, null: team id, key id), `scopes`, `enabled`, `updated_at` | PK `id` |
| `_oauth_identities` | `issuer`, `subject`, `provider`, `user` (cascade), `created_at` | PK `(issuer, subject)`; index `user` |
| `_oauth_flows` | `state_hash` (blob), `provider`, `purpose` (`sign_in`, `link`, `invite`, `reauth`), `user` (null), `invite_hash` (null), `nonce`, `verifier`, `browser_hash` (null), `client_challenge`, `native` (0 or 1), `code_hash` (null), `result` (JSON, null), `expires_at` | PK `state_hash`; unique `code_hash`; index `expires_at` |
| `_auth_events` | `id` (integer, the row id), `at`, `event`, `user` (null), `actor` (null), `session` (null), `api_token` (null), `ip` (cut), `user_agent`, `detail` (JSON), `subject_superuser` (0 or 1: 1 when the row has a user, and that user is a superuser at the write or has a `superuser_removed` row in `_auth_changes`; section 23), `impersonation` (0 or 1: 1 when `session` names a session of kind `impersonation` at the write; section 23). `events::record` computes both in the transaction of the event, with bound values | PK `id`; index `(user, at)`; index `at` |
| `_impersonation_commits` | `seq`, `session`, `actor`, `user`, `at` | PK `seq`; index `session` |
| `_settings` | `key`, `value` (JSON), `updated_at`, `updated_by` | PK `key` |
| `_auth_changes` | `n` (integer, the row id), `user`, `kind` (`role`, `disabled`, `superuser_removed`, `deleted`), `upto` (null; for `disabled`, the last number of `_session_seq` at the change) | PK `n`. Triggers on `users` fill it, and the writer empties it (section 9.4) |
| `_session_seq` | `one` (always 1), `last` (the last number given to a session) | PK `one`. One row. Each new session raises `last` by 1 in its transaction. The number never goes back, also when session rows are deleted, so a `disabled` change that is applied after a re-enable ends only the sessions with `seq <= upto` (the ruling after Task 17: a row number can be given again after the top row is deleted) |

- **An older `_auth_events` stops the start.** `CREATE TABLE IF NOT EXISTS` keeps a table of an older shape, and the product has no upgrade path. So `install` reads `pragma_table_xinfo('_auth_events')` (a static statement). When the table has no `subject_superuser` column, or no `impersonation` column (each `INTEGER NOT NULL`), `install` fails with `storage` and the message `the table _auth_events has an older shape (no subject_superuser); start with a new data directory` (or `no impersonation`). `install` never runs `ALTER TABLE` on it.
- **An older `_sessions` or `_credentials` stops the start too (section 22b).** A `_sessions` with no `package` column fails with `storage` and the message `the table _sessions has an older shape (no package); start with a new data directory`. A `_credentials` with no `package_made_at` column fails with `the table _credentials has an older shape (no package_made_at); start with a new data directory`. The data crate checks `_route_codes` in the same way: a table with no column `proof` stops the open (`OldDataDirectory`).
- **An unknown kind fails closed.** A `kind` text that is not `user`, `impersonation` or `package` (a row of an older build, or a row that raw SQL wrote) is never read as `user`: a bearer, a `hello` and a `recheck` of such a row give `invalid_token`, R6 gives `session_ended`, and a refresh gives `invalid_refresh` and ends the row with the reason `unknown_kind`. The kind `api_token` is not a row kind: an API token lives in `_api_tokens`, so a `_sessions` row of that kind is refused in the same way.
- **No trigger on a private table.** `install` makes none. At each start it drops each trigger on a private table (a migration can make one before the guard is set), and the log names each (review of Task 8, item 5). Such a trigger would run with the rights of each auth write.
- **Why no foreign key (ruling after Task 6; the owner can veto).** A foreign key makes SQLite read each child table when it prepares a `DELETE FROM users` (the foreign key check), and a cascade adds a delete of the child table. SQLite gives these reads and deletes to the authorizer with no trigger name. The guard of section 5.5 must refuse each read of a private table outside the auth scope, so with a foreign key a delete of a user by server code would fail, and section 5.5 allows that delete. The statements of a listed trigger pass the guard. The test `the_delete_trigger_covers_each_private_table_with_a_user_column` lists each private table that has a `user` column, and fails when the trigger does not delete its rows and this section does not keep them. A new private table with a `user` column goes into the trigger or into the list below.
- `_sessions.user`, `_auth_events.user`, `_oauth_flows.user` and `_impersonation_commits.user` are not "cascade". The session rows of a deleted user stay as ended rows, so the ended-session set is correct after a restart (section 9.4). The secrets of those sessions go at once (review of Task 10, item 1): the trigger sets `refresh_hash`, `prev_hash`, `prev_until`, `grace_pair` and `family_key` to null, so that no token of the user refreshes. Auth then ends the sessions with its clock: the op of the delete in its transaction, Task 15 at the commit of any other path, and the hourly trim for a live session whose user is gone (the reason `deleted`). So each access token of the user is refused through the ended-session set. The events and the impersonation commits stay as history; a provider flow ends at its `expires_at`.
- Each hash column holds SHA-256 of the full token text. The `code_mac` column of `_otp` holds HMAC-SHA-256 with the code key (section 10).

### 5.3 Sign-in names

- An app setting, `auth.signInWith`, selects the name that signs in: `email` (the default) or `username` (D4, option B). The other one is not accepted at sign-in.
- The normal form of a name: Unicode NFKC, then lower case, then no space at the start or the end. The server compares and stores only the normal form.
- An email has one `@`, text on each side of it, no space and no character that does not print (a control or format character, a bidi control, a line or paragraph separator, a private-use character, a noncharacter), and at most 254 bytes (review of Task 8, item 2).
- The domain of an email is stored and compared in its ASCII form (IDNA, UTS 46), in lower case, with no dot at the end: `alice@bücher.de` and `alice@xn--bcher-kva.de` are one name, and so are `a@c.d.` and `a@c.d`. A domain with an empty label is refused.
- The domain follows the STD3 rules of UTS 46: each label has letters, digits and hyphens only, and no hyphen at its start or its end. So `_`, `[` and `]` are refused. An IP literal (`a@1.2.3.4`, `a@[1.2.3.4]`, `a@[::1]`) is refused: the last label of a domain is never all digits (review of Task 9, item 7).
- The local part keeps its normal form. A `+` tag is part of it: `a+tag@c.d` and `a@c.d` are two names.
- An email must also pass the address rule of the mail sender (`ferrobase_mail::message::parse_address`, spec 1e section 7): ASCII only, at most 254 bytes, a local part of at most 64 bytes, a label of at most 63 bytes. A local part with a non-ASCII letter (also a letter of another script that looks like a Latin letter) is refused with `invalid_email`, so each address that auth admits is an address that mail can reach (1e-3 final review, item 1). This removes the earlier accepted risk of look-alike letters in a local part.
- The local part has no quoted part and none of the special characters that only a quoted part can hold: `"`, `<`, `>`, `(`, `)`, `,`, `;`, `:`, `\`, `[`, `]` (review 22, item 7). So a mailer never reads one address as two, or as a header.
- A username matches `[a-z0-9][a-z0-9._-]{1,31}` after the normal form. It cannot contain `@`, so a username is never equal to an email.
- Mail flows (reset, OTP, invite, verification) use the email with each setting.

### 5.4 The system write

Part 2a left this to 1c (its section 14). `Database::system_write(ops, also)` runs on the writer as a write batch:

- It runs no row rule and no field write rule. It runs the type check and the required-field check.
- The change capture is on. Each row gets `_seq`, each delete gets a tombstone, and subscribers get the change in a normal commit.
- `also` is a closure. It runs SQL on private tables inside the same transaction, so a user change, its credential change and its audit event commit together or not at all.
- No client frame and no HTTP body reaches this function without a check of the actor (section 6).

### 5.5 What server code cannot write (ruling R-c)

Sub-project 3 gives package server code raw SQL on the writer. That code is full trust for the app's data, but it must not make a superuser, enable a user or move an account to another mailbox by accident or through an injection. So the writer connection has guards that hold outside an **auth scope**: a flag of the connection that only `system_write` calls of the auth crate set, for the time of their transaction.

- **Migrations are trusted code; the guard protects against the runtime (server code, rules, clients).** At each start, the migrations and `install` run before the guard is set. At a start that changes the package set, the migrations (also the app files) run after `install` sets the guard. A live package operation (`hold_work` in `crates/ferrobase/src/operation/steps.rs`) also runs them after the guard is set. In both cases they run in the auth scope, so the guard does not refuse them. So a migration can rebuild `users`, and `install` then makes the triggers again (ruling R-g).
- **App files and `users` (plan 2026-12-22, rulings 7 and 9).** An app file (`<app>/migrations/`) changes `users` only by `ALTER TABLE "users" ADD COLUMN` and `ALTER TABLE "users" DROP COLUMN` of its own columns, never of a built-in column. Any other statement, a data step, or a change of another object stops the start with `app_file_refused`, and no file is applied. The down part of an app file is `DROP COLUMN`, never a rebuild, so the auth triggers stay. A package file that touches `users` still gives `core_table_changed`. A built-in file must keep the app columns: when a built-in file removes one, the start stops with `app_columns_lost` and the whole migration transaction rolls back.
- An SQLite authorizer on the writer denies, outside the auth scope: an `UPDATE` of `users.id` (ids do not change), `users.superuser`, `users.disabled`, `users.deleted` (section 6a), `users.email` or `users.username`; and each read or write of a private auth table of section 5.2. The reader connections that server code gets deny each read of a private auth table.
- **Schema changes (review of Task 6, item 1).** Outside the auth scope the authorizer also denies: each `ALTER`, `DROP` or rename of `users` or of a private table; each `CREATE` or `DROP` of an index or a trigger on `users` or on a private table (a trigger on `users` with any name); and a view whose name is the name of an auth trigger. A statement of an auth trigger may read and delete private rows; the guard knows it by the name that SQLite gives as the accessor, and a view with that name would get the same name. `install` refuses to start when an object that is not a trigger has the name of an auth trigger.
- **Pragmas (review of Task 6, item 3).** Outside the auth scope the authorizer denies each pragma that can change the state of a connection (`recursive_triggers`, `foreign_keys`, `writable_schema`, `journal_mode` and all others). It lets pass a list of reads that the server needs: the shape pragmas (`table_info`, `table_xinfo`, `table_list`, `index_list`, `index_info`, `index_xinfo`, `foreign_key_list`, `foreign_key_check`), and a list of setting pragmas with no value (`recursive_triggers`, `foreign_keys`, `synchronous`, `journal_mode`, `query_only` and others).
- **Triggers in the auth scope (review of Task 7, item 1).** The scope holds only for a direct statement of the auth code and for a statement of an auth trigger. A system write can set off a trigger of the app (for example through a foreign key action on a table that points to `users`). A statement of such a trigger gets the rules of a statement outside the scope, and it also cannot insert, update or delete a row of `users`. So an app trigger can never read or write a private table, or make a superuser, through a system write. A trigger on `users` that a migration made and that writes `users` therefore stops each system write that sets it off.
- **Names in any letter case (review of Task 7, item 2).** SQLite takes `"_CREDENTIALS"` as `_credentials`. Each name compare of the guard (`users`, its columns, the private tables, `sqlite_sequence`, the names of the auth triggers) ignores ASCII case, and `install` finds an object with the name of an auth trigger in any letter case (`COLLATE NOCASE`).
- **`sqlite_sequence`.** No private table has `AUTOINCREMENT`, so no private table has a counter there. Outside the auth scope the authorizer denies each direct write of `sqlite_sequence`; SQLite's own update of a counter does not go through the authorizer.
- `users.demo_package` (section 22b) is a guarded column too: outside the auth scope no `UPDATE` changes it.
- An insert has no column list for the authorizer. A trigger, `BEFORE INSERT ON users`, aborts with `auth_column` when the new row has `superuser` true, `disabled` true, an `email`, a `username` or a `demo_package`, and the SQL function `ferrobase_auth_scope()` (a function of the connection) gives 0.
- A delete of a `users` row by server code is refused (`user_delete_refused`, section 6a). A user delete is the auth op, which puts the row in the state "deleted"; the last-superuser trigger (section 6) and the reaction to the commit (section 9.4) apply to it.
- Server code that needs such a change calls the functions of the auth crate (sub-project 3 gives them to JS).
- **Raw SQL is not seat-checked (section 6b; a reviewed exception, plan 2026-12-22 seat-refusal, R9).** The guard does not deny an `UPDATE` of `users.role`, nor an insert of a row with only `name` and `role`. The seat rule of section 6b runs on each op on `users` of the data layer, in any scope, but not on raw SQL: a raw write of server code (`db.sql`, the work of `PackageDb::write`), the `put` work of a package seed (`Database::seed_put`: its work is raw SQL and can address the core collection `users`, so it can insert a row with only `name` and `role`), `Database::with_writer`, and the `first` and `also` steps of a system write run no seat rule. Server code is full trust for the app's data. Migrations are trusted code: a migration and its data step (also `migrate down`, which builds its own pool with no seat source) run no seat rule, and an app trigger that a migration made (for example one that writes `users.role` when another table changes) runs no seat rule either.
- A refused statement fails with a storage error whose message names the column or the table, and no value. SQLite's own text does not name the column of an update, so the guard records what it denied, and Ferrobase's code builds the message.
- The triggers of section 9.4 write `_auth_changes` from a statement of server code. The guard lets that one insert pass, and only when it comes from one of those triggers.
- **`recursive_triggers` is ON in the writer connection (ruling R-i).** Without it, `INSERT OR REPLACE INTO users` deletes the old row with no delete trigger, so it could remove the last superuser and hide a delete from auth.
- **One authorizer (ruling R-i).** SQLite has one authorizer for each connection. Sub-project 3a sets its own authorizer around each raw statement. At the merge, the two become one: 3a's authorizer calls the guard of this section first, then its own checks, and it never removes the authorizer. 3a allows raw reads of `_` tables today; the guard closes that for the auth tables.

## 6. Who manages users

- A superuser can do each user operation on each user (D3). This includes another superuser: a superuser can demote, disable or delete another superuser, and can take the flag away.
- **The guard:** the last superuser who is not disabled cannot lose the flag, cannot be disabled and cannot be deleted (`last_superuser`). Without it, nobody is left to recover the server.
- **The guard is two SQLite triggers on `users`** (ruling R-c), so it holds on each path: a route, the control socket, the CLI, raw SQL of server code, and a cascade. `BEFORE UPDATE OF superuser, disabled` and `BEFORE DELETE` abort with the text `last_superuser` when the old row is an enabled superuser, the change removes that, and no other row has `superuser` true and `disabled` false. The auth functions map the abort to the code `last_superuser`. `install` (section 5.2) makes the triggers at each start.
- An app setting, `auth.roles`, lists the roles of the app from the highest to the lowest. `auth.managerRoles` names the roles that manage users. The default of each is such that only a superuser manages users.
- A manager who is not a superuser can act on a target only when the target is not a superuser and the target's role is strictly below the manager's role in `auth.roles`. The manager can give only a role strictly below the own role. A role that is not in `auth.roles` is below each listed role; a manager whose role is not in the list can act on nobody.
- For TinyCld: `roles: ["owner", "admin", "member", "guest"]`, `managerRoles: ["owner", "admin"]`, `firstRole: "owner"`. An admin can change a member and a guest, and cannot change an admin or an owner. An owner can change an admin, and cannot change or make an owner: that needs a superuser.
- Only a superuser changes the flag `superuser`, with step-up.
- No user changes the own role, the own `disabled` or the own `superuser` through a route.
- An API token can call the admin routes only with the scope `admin` (section 22).

## 6a. A deleted user (2026-12-22)

Owner decision 2026-12-22: a user delete no longer removes the `users` row. Other rows point to users (audit actors, authors, mail senders), and a removed row breaks them. A delete puts the row in the state "deleted". Plan: `docs/plans/2026-12-22-user-deleted-state.md`. The marks (Q1) to (Q5) name the answers of 2026-12-22 in the plan.

**The field.** `users` gets the built-in field `deleted` (bool, required, default false) (Q1). Each signed-in user reads it, as `id` and `name`, so a client shows "Alice (deleted)" and a member picker leaves the row out. It is a guarded column (section 5.5): outside the auth scope no statement changes it. A core migration (`0007_users_deleted.sql`, or the next free number at the merge) adds the column with `ALTER TABLE ADD COLUMN`.

**What a delete does.** R44, the control socket op `user.delete`, the CLI `auth delete-user`, the self-delete R57 and the deletes of server code and of seeds do one writer transaction. The offboard of the packages runs in it first, outside the auth scope (section 6c). Then the transaction does this in the auth scope:

- `users`: `deleted` true, `disabled` true, `superuser` false, `role` the empty text (no power: `check_role` never gives it, so no role rule and no manager list matches it), `email` and `username` null (Q2), `email_verified` false. `id` and `name` stay.
- The rows of the user in `group_members` and `app_passwords` are deleted in the same batch. The deletes are captured, so subscribers get them; the trigger `app_passwords_revoke` revokes each secret.
- The trigger `users_auth_change_deleted` (`AFTER UPDATE OF deleted`, false to true) does what `users_auth_change_delete` does for a row delete: one `_auth_changes` row of kind `deleted`; a delete of the user's rows in each "cascade" table of section 5.2 (`_credentials`, so the address and the username are free at once; `_auth_tokens`, so each invite, reset, verify and email-change link ends; `_pending`, `_otp`, `_totp`, `_recovery_codes`, `_api_tokens`, `_oauth_identities`, `_push_devices`); and the clear of the refresh secrets in `_sessions`. The op ends the sessions in its transaction, as before (section 29a). The test that lists each private table with a `user` column checks both triggers. Ferrobase has no passkeys and no OAuth grants today; a later table of either goes into both triggers through that test.
- Because `disabled` becomes true, each existing check of `disabled` refuses the user: sign-in, refresh, `hello`, bearer routes, Basic auth, API tokens, impersonation (actor and target), push targets, `manager_ids`, the OTP and the reset by mail. The last-superuser and last-owner triggers fire on the change of `disabled`, `superuser` and `role`, so the last enabled superuser and the last owner cannot be deleted (`last_superuser`, `last_owner`), as before.
- The event `user.deleted` has `email`: the address before the delete, for the log of R48 (a superuser, and a manager in the manager view of section 23). Section 6c gives the other keys of its detail.

**Deleted is final.** The trigger `users_deleted_final` (`BEFORE UPDATE`) aborts with `user_deleted` when the old row has `deleted` true and the new row changes `deleted`, `disabled`, `superuser`, `role`, `email`, `username` or `email_verified`, on each path, the auth scope included. Only `name` and the app's extra fields can change. There is no erase op (Q4). Each admin op on a deleted user (R41, R42, R43, R44 again, R45, R46, R47, impersonation, the `user.*` socket ops) answers `not_found`; `resolve_user` does not find a deleted row by id or by address. R40 with the id of a deleted user is `conflict`; the client makes a new id. The same address can be invited again at once, as a new user with a new id.

**Removal of the row.** A statement of server code outside the auth scope cannot delete a `users` row (Q3): the trigger `users_no_raw_delete` (`BEFORE DELETE`, `ferrobase_auth_scope() = 0`) aborts with `user_delete_refused`. In the scope only the op `user.purge` deletes a row, and only a row that is deleted already (`not_deleted` otherwise). The foreign keys of the app then act as before. Its only callers are the seeds (below). No route, socket op or CLI command purges a user (Q4).

**Seeds.** `ctx.users.delete` and the seed clean-up keep a true removal: one transaction puts the state "deleted", then a second purges the row. The first transaction runs the offboard in Keep mode (section 6c), so a refusal of a package fails the seed step and the user stays live. A seed rerun makes the user again with the id that comes from the address, and a kept row would hold that id. When `ctx.users.create` finds its id held by a deleted row of which this package and environment is one of the seed owners, it purges that row first and keeps the marks of the other owners. A deleted row that only other packages or environments seeded is `seed_user_seeded_by_other`; one that no seed made is `seed_user_deleted`. `ctx.users.delete` finds a deleted seeded user only by the id that comes from the address, and refuses (`seed_user_seeded_by_other`) when another package or environment also seeded it; a user made with a given id goes at the clean-up of the run that no longer makes it. `ctx.users.list` leaves out deleted rows.

**Lists.** R39 leaves out deleted rows. A superuser gets them with `?deleted=true`, with `state: "deleted"` (before `disabled`). `manager_ids`, the push targets and the owner warning read `disabled = 0`, which leaves deleted users out. The DAV trim of a gone user (`ferrobase-pkg-dav`, `trim.rs`) also takes a deleted user. A package that lists members reads `deleted` from `users`. The mail package treats a deleted user as a guest: the reconciler makes and counts nothing for the user, removes the user's rule addresses and clears the profile's `email_name` (so a new user can take the name); the profile, the personal mailbox, the member rows, the manual addresses and the mail stay (mail spec, section 11.3).

**Read rules.** The row read rule of `users` does not change: each signed-in user reads `id`, `name` and `deleted` of a deleted row, for history. The private fields keep the rule "the user, or a manager"; on a deleted row they hold no secret (`email` and `username` null, `role` empty). A deleted user has no credential, session, token or identity, so no rule ever runs with that user as `user`, and a membership row of a package never grants that user anything. Package rows that name the user stay, unless the offboard of the delete hands them to a new owner or removes them (section 6c). A rule can also refuse a deleted user directly: its stored role is the empty text. The mail package does this with the term `aMailUser` (not a guest, and a role that is not empty) on the reads of `identities`, `domains`, `domain_groups` and `addresses` (mail spec, section 11.3). There is no separate "user deleted" event after the commit: a package that must do later work follows `users` (`deleted` true), as the mail reconciler does (Q5).

## 6b. Seats (2026-12-22)

TinyCld gap G62: an app must refuse a seat before the auth write, for example a user cap of its plan. Plan: `docs/plans/2026-12-22-seat-refusal.md` (rulings R1 to R11).

**The rule of the app.** Server code declares it with `hooks.beforeSeat(run)` (packages spec 4, section 10.6). With no seat rule, nothing is checked. One edge fails closed: a retired or gone pool answers `Busy` before it reads its table, so while the server code is being replaced a write that gives a seat can get `seat_check_failed`, also when the bundle has no seat rule.

**What gives a seat (R2).** A row is live when `deleted` and `disabled` are false. An insert or an update of `users` gives a seat when the row is live after the op, and there was no row, or the row was not live, or its `role` changed (in either direction), or `superuser` went from false to true. A rename, a disable, a delete (section 6a), the removal of `superuser`, an email change and an invite accept give no seat and call no rule. An invited row is live, so an accept is not checked: a cap that is lowered after an invite does not stop its accept.

**Where (R1).** The check runs in the data layer, in the shared op path, before each insert or update of `users`: after the `before` hooks of the op, the type check and the relation check, before the statement. So it covers each path that writes `users` as an op, in any scope: the system writes of the auth crate, a full-authority write, a package write for a user (`PackageDb::write_for_user`; `PackageDb::write` and `Database::package_write` take raw SQL and are not checked), a write of a hook's `db`, an explicit transaction, a client write and the seeds. Raw SQL is not checked (section 5.5): also the `put` work of a package seed (`Database::seed_put`) and an app trigger that a migration made. A future auth path must write `users` as an op, never with SQL in `first` or `also`, or it skips the check.

**The kinds (R3).** An insert gives the kind of its cause: `invite` (R40, `user.create` with `invite`), `create` (`user.create`, and each write that names no cause), `setup` (R21) and `seed`. An update gives the first that matches of `enable`, `role` and `superuser`. The set is open text, so a later path can add a kind. There is no `signup` and no `oauth` (sections 2 and 20.2), and no `restore` (section 6a).

**The context (R4).** `{ kind, user, old, actor, seats }`. `user` and `old` (`null` for an insert) have `id`, `role`, `superuser`, `disabled`, `email`, `username` and `name`. `actor` is `{kind: 'user', id}`, `{kind: 'package', name}`, `{kind: 'cli'}` or `{kind: 'system'}`. A package write for a user (`PackageDb::write_for_user`) has the user as its actor. `seats` is `{ live, superusers, byRole }`: one static statement with one bound value counts the live rows in the transaction of the write, without the target row, so the earlier ops of the batch count.

**The call.** The rule cannot change the row: its return value is ignored. Its `TxServer` refuses each request (`unavailable_here`), and the JS side refuses `db`, `kv`, `jobs.enqueue`, `secrets`, `tokens`, `codes`, `fetch`, `mail`, `push`, `files` and the timers. `config` and `log` work. The rules of all packages run in registration order; the first refusal wins. A write with its own hook session (a client write, a hook's or a job's `db`) runs the rule on that session; a write with no session (an auth path, a package write for a user, a seed) takes a seat session from the code source that the binary attaches to the database (`Database::attach_seat_code`). After a code swap, that session can be of a later generation than the request; this is safe, because the rule reads no data.

**Limits (R5).** The seat rules of one op share one CPU budget of the record limit (`--hook-limit-ms`), within the rest of the transaction limit for hooks and the wall limit for hooks. A nested write uses the deadline of its hook. A time-out gives `seat_check_failed`, not `hook_timeout`.

**Errors (R6), fail closed.** `throw reject(code, message)` gives `seat_refused` (402) with the app's message, capped at 8,192 bytes; the app's code goes to an `info` log line only. Each other throw, a timeout, the memory limit, no free runtime, a panic of the session and a failed count give `seat_check_failed` (503, fixed message) and one `error` log line with the kind, the user id and the cause (no email); for a throw the line also has the stack frames of the rule, never the message. `seat_refused` is a decided code: a keyed write stores it under its own code, as it stores `rejected`. `seat_check_failed` is not stored. In server code a refused `db` write throws the code; a route or a call that does not catch it answers `server_error`, and a hook that does not catch it ends the client write with `server_error`. In both cases the transaction rolls back: no `users`, `_credentials`, `_auth_tokens` or `_auth_events` row, no mail, no commit number.

**Race (R7).** The count and the write are in one transaction on the one writer, so two invites at the same time cannot both take the last seat.

**Setup and seeds.** They fail closed as each kind. The rule sees `kind` and may let `setup` or `seed` pass. R21 checks "a superuser exists" before the op, so a late setup answers `not_found` and calls no rule.

**The direct CLI (R8).** With no server running, `ferrobase auth create-user` (also `--invite`), `set-role`, `set-superuser --on` and `enable` (section 26) open the database with no JS pool, so no seat rule runs. The operator has the data directory and can change the database anyway. When the server code has a seat rule, the command prints one line to stderr before the write: `seat rule not checked: server not running`. The CLI reads a mark, the `_meta` key `seat_rule`, that the server writes at each backend start, and under `serve` at each change of the generation and at an orderly stop (`dev`, `test-server` and a seed run write it at their start only). The mark can be old after a crash right after a code swap. It is missing for a build that was never started, so the command prints no line. A mark that cannot be read gives the line. With a running server the CLI goes through the control socket (section 26.2), and the rule runs. This is also the path of the first superuser by CLI (section 16.3).

**Later (R10).** A Rust package cannot register a seat rule. The data layer takes any `ServerCode`, so a later registration needs no change of the auth paths.

## 6c. Offboard of a deleted user (2026-12-22)

A user delete can give the rows of the leaver to another user. It also lets each package clean up or hand over what the leaver owns, in the transaction of the delete. Plan: `docs/plans/2026-12-22-offboard.md` (design D1 to D7, the fact-pass rulings F1 to F15, the coordinator rulings C1 to C6). Parity source: TinyCld `core/server/offboard` and `mail/server/offboard.go`.

**Two modes (D1).** Keep (no `transferTo`): the declared rows stay and point at the deleted row. Transfer (`transferTo` is a user id): core writes the new owner into each declared field, then the package hooks run with the new owner. The hooks run in both modes; in Keep mode `to` is null. There is no third mode that deletes the leaver's data: a package can delete rows in its hook.

**Reassign fields (D2, F8).** A package schema declares a field with `relation('users', { offboard: 'reassign' })`. Only a single relation to the core collection `users` can have the key, with the value `reassign`. Each other use is the schema error `offboard_field_invalid`, with the collection and the field, at compile and at load. The option is no column and no field type, so it needs no migration. In Transfer mode core takes the declared fields in package, collection and field order. For each, it selects the ids of the rows whose field is the leaver (a bound value), and applies one validated update for each row with full authority: no rules and no hooks, but the type, required, unique and relation checks and the change capture. There is no row cap: the writer holds the transaction for the time that the rewrite takes. A clash with a unique index stops the whole delete with `conflict` and the detail `{field, index, package}`; `field` is `<package>/<collection>.<field>`. A table of memberships uses its hook, not the declaration.

**The hooks (D3, C2, C3).** A JS package registers `hooks.offboard(run)` and `hooks.offboard.before(run)` in its server code, at most one of each (a second is the load error `offboard_twice`). A Rust package implements `RustPackage::offboard_before` and `RustPackage::offboard`; each default does nothing. The order in the transaction:

1. The `before` phase of each package, in package-name order. It sees the rows as they were.
2. The core reassign.
3. The main phase of each package, in package-name order.
4. In the auth scope: the state "deleted", the clean-up of section 6a, the end of the sessions and the event.

Both phases get the same context. The leaver is still live while the hooks run, so a hook sees the role, the `group_members` rows and the profile rows.

Step 4 ends each session of the leaver, also each session of the kind `package` (section 22b), with the reason `deleted`. The demo marker `users.demo_package` stays on the deleted row; `ensure` and `start` refuse a deleted user (`not_found`), so the marker gives no session.

- JS `ctx`: `user` (`id`, `name`, `email`, `username`, `role`, as the row was before the delete), `to` (`id`, `name`, `role`, or null), `actor` (`Caller | null`: the user who deletes, with the kind of its session; the kind `server` for `auth.admin.remove`; null for the CLI and a seed), `options` (frozen; `{}` when absent), `dryRun`, `self`, and `db`: the `Tx` of the delete transaction, with full authority, as a `before` hook gets.
- Rust `OffboardContext`: `user()`, `to()`, `actor()`, `options()`, `dry_run()`, `self_delete()`, `read` (bound SQL under the package layer) and `write` (validated ops, only on collections that the package can address). A Rust step must use only this context: each other database handle sends a command to the writer, which runs the step, so the call waits for itself forever (F5). A Rust step must cause no effect outside the transaction.
- A hook returns nothing or a flat record of counts: at most 32 keys, each key matches `^[a-z][a-zA-Z0-9_]{0,31}$`, each value is a whole number from 0 to 2^53 − 1. A Rust step returns `OffboardCounts`, with the same limits. Core checks them.

**Which hooks run (F11).** The hooks of the Rust packages that are active and started, and the JS hooks of the current generation. The reassign covers each declared field of the writer's schema. A seed run starts no Rust package, so a seed delete runs no Rust step; its purge then removes the package rows by their `onDelete` action.

**Scope (F1, F4, F9).** The hooks and the reassign run outside the auth scope. They cannot change the guarded `users` columns or read the private auth tables (section 5.5). A refused write of a guarded column fails the delete, also when the hook catches the error. The writer flushes its statement cache at each scope switch, in both directions, so a statement that it prepared in the scope never runs outside it. A write of `ctx.db` runs its guards and its `before` hooks. The delete transaction runs no `beforeCommit` hook. Its `after` hooks run after the commit, with `user` = the signed-in caller of R44, and null for the CLI, a seed, `auth.admin.remove` and a self-delete. A package can also follow `users` (`deleted` true) for work after the commit.

**Fail closed (D3).** A refusal or a failure rolls the whole transaction back: no reassign, no package write, no state change and no event.

- `throw reject(code, message)` (JS) or `OffboardError::Refused { code, message }` (Rust): `offboard_refused` (409), detail `{package, reason, message}`. A `reject` of a `before` hook of a write of `ctx.db` that the hook does not catch refuses the delete in the same way, with the reason of that `before` hook.
- Each other throw, a timeout, the memory limit, a bad counts record, `OffboardError::Failed` and each refused read or write: `offboard_failed` (500), detail `{package}`. The cause goes to the server log only.
- A write of a step over `writes.maxChangeBytes`, also one that the step ignores or catches: `write_too_large` (413), the code of a too-large delete. The log has the event `offboard_failed` with the package and the cause (lane mail-gaps, G226).
- A JS hook runs under the transaction hook limits (`--transaction-hook-limit-ms` CPU, `--hook-wall-limit-ms` wall) and the memory limit. A Rust step is trusted code with no time limit.
- No free runtime for the JS hooks: `server_busy` (503), before the writer runs anything.
- No offboard source: `offboard_unavailable` (503). The CLI with no server has no server code and no started Rust package, so `ferrobase auth delete-user` needs a running server (F7).

**The admin delete (D4, C1, C2, C4).** R44 `DELETE /api/auth/admin/users/{id}?transferTo=<user id>&dryRun=true` with an optional body `{options}` (the only key). `options` is one JSON object of at most 4096 bytes of JSON text, which core does not read; another value, a larger one, another query key or a key twice is `invalid_request`. The answer is 200 `{reassigned, packages, dryRun}`: `reassigned` maps each `<package>/<collection>.<field>` to the count of rewritten rows, and `packages` maps each package to its counts. Both have only entries that are not empty or zero. Manager auth and step-up stay, and the role rule of section 6 applies. The control socket op `user.delete` takes `{user, transfer_to?, options?, dry_run?}`; the CLI takes `--transfer-to <id or email>`, `--options <json>` and `--dry-run`. The client call is `admin.remove(id, { transferTo?, options?, dryRun? })`.

**The new owner (D4).** The write checks `transferTo` in the transaction, so a delete or a disable of the new owner that commits first is seen. It must be a user that is not deleted, not disabled, and not the leaver; else `transfer_target_invalid` (400) and nothing changes. Core allows a guest; a package can refuse one (mail does). Two deletes at the same time that name each other: at most one passes.

**Server code (C4, C6).** `auth.admin.remove(userId, { transferTo?, options?, dryRun? })` and `auth.removeSelf({ options?, dryRun? })` work in a route call, a function of `rpc.define` and a listener call. They act as the user of the call, who must have a live sign-in session: no user, an API token and an impersonation session get `not_allowed`. `auth.admin.remove` needs a superuser, or a manager with the right of section 6 on the target (a role strictly below its own; never the own row, never a superuser); else `not_allowed`. It skips step-up: the route owns the confirmation. `auth.removeSelf` needs the fresh step-up proof of the session of the call (`reauth_required` otherwise). In a guard, a hook, an offboard hook, a seat rule, a transaction, a job, `after`, cron and a seed, both throw `unavailable_here`.

**The self-delete (C6).** R57 `DELETE /api/auth/me?dryRun=true` with an optional body `{options}`. Auth `step`: a bearer and a fresh step-up proof (`reauth_required` without one). An impersonation session and an API token get `not_allowed`. Keep mode only: the query key `transferTo` is `invalid_request`. The hooks get `self` true (`self_delete()` in Rust). The last-owner and the last-superuser triggers hold (`last_owner`, `last_superuser`). The client call is `auth.deleteAccount({ options?, dryRun? })`, which returns `{reassigned, packages, dryRun}`. There is no control socket op for it.

**Dry run (C5).** `dryRun` runs the same transaction and rolls it back at the end. Nothing commits: no change capture is published, no session ends, and there is no `_auth_changes` effect, no event. A `jobs.enqueue` of a hook is held to the commit, so it is dropped. The answer has the same counts. `fetch`, `mail` and the other side requests throw `unavailable_here` in a hook, as in each transaction.

**Seeds (D4).** `ctx.users.delete` and the seed clean-up run the offboard in Keep mode before the purge (section 6a). A refusal fails the seed step.

**Audit (D5).** The event `user.deleted` is written in the delete transaction, so it commits with the delete or not at all. Its detail: `email`, `transfer_to` (the id, or null), `options`, `reassigned`, `packages`; `self: true` for a self-delete; `via: <package>` for a delete of server code. A refused or failed delete writes no event. The record audit log (`docs/specs/2026-12-22-audit-core-design.md`) records the reassign and the writes of the hooks, with no rows for a dry run. The actor of those rows:

| Path | Actor kind | Actor user |
|---|---|---|
| R44 | `user` | the signed-in manager or superuser, not checked at the commit, as each admin route write (section 12.7) |
| The control socket and the CLI | `cli` | none |
| A seed | `system` | none |
| `auth.admin.remove` | `user` | the user of the call, checked at the commit (named) |
| R57 and `auth.removeSelf` | `user` | the leaver, not checked at the commit (the commit makes the leaver deleted before its audit rows) |

**Mail (D6).** Mail hands over or closes the addresses of the leaver (mail spec, section 11.3).

## 7. Tokens

| Token | Form | Life | Stored |
|---|---|---|---|
| Access | A JWT | 10 minutes (`auth.accessTokenSeconds`); 60 minutes for impersonation; for a package session, never past the end of the session (section 22b) | Not stored |
| Refresh | `fb_rt_<session id>.<generation>.<secret>`: the secret is HMAC-SHA-256 with the session's family key over the generation, in base64url (32 bytes; the ruling after Task 11). The session and the generation are public; the secret is not | Until the session ends | The SHA-256 of the current token and of the anchor in `_sessions`; the family key, sealed, in `_sessions.family_key` |
| Pending step | `fb_mfa_` and 32 random bytes | 5 minutes (verify), 15 minutes (enrol) | SHA-256, in `_pending` |
| Mail token | `fb_reset_`, `fb_verify_`, `fb_email_`, `fb_invite_` and 32 random bytes | Section 15 | SHA-256, in `_auth_tokens` |
| Setup token | `fb_setup_` and 16 random bytes | Until the first superuser, or the next start | SHA-256, in memory only |
| Provider code | `fb_code_` and 32 random bytes | 60 seconds | SHA-256, in `_oauth_flows` |
| API token | `<prefix>_<id>_<secret>` | Section 22 | SHA-256, in `_api_tokens` |

- Each random value comes from the OS (`getrandom`). Each comparison of a secret or a hash uses a constant-time function (`subtle`).
- No token is in a URL path or a URL query. A token in a link is after `#`.

### 7.1 The access token

- Header: `{"alg": "EdDSA", "typ": "at+jwt", "kid": "<kid>"}`.
- Claims: `iss` (the public URL), `aud` (the database id, as decimal text), `sub` (the user id), `sid` (the session id), `gen` (the generation of the pair, 0 or more; required: a token with no `gen` is `invalid_token`; section 8), `knd` (the kind of the session: `user`, `impersonation` or `package`; review of Task 10, item 6; section 22b), `iat`, `exp`. There is no role and no scope in the token (D6): the server reads the role from the database at `hello`. The kind of a session never changes, so the token carries it, and a route reads no row to know it (section 9.4); a route that `ROUTES` does not open to an impersonation session or a package session answers `not_allowed` to one.
- The `exp` of an access token of a package session is at most the `expires_at` of its session: a start, R3 and the `token` frame cap it there.
- The server signs with ed25519. The check accepts only `alg` `EdDSA` and `typ` `at+jwt`, a `kid` that it holds, the own `iss` and `aud`, a `sub` and a `sid` that are not empty, a `knd` of `user`, `impersonation` or `package` (any other text, `api_token` too, is refused), an `exp` that is not before `iat` and at most the longest token life after it (the larger of `auth.accessTokenSeconds` and `auth.impersonation.minutes`; review of Task 9, item 5), an `exp` in the future (no leeway), and a `sid` that is not in the ended-session set (section 9.4). The algorithm is not read from the token to select code (RFC 8725).
- A database restore with a new database id (`ferrobase data new-id`) changes `aud`, so each old access token fails. The sessions stay.

### 7.2 Where a token goes

The server decides by the request, not by a field of the body:

- A request with an `Origin` header comes from a browser. A session answer sets the refresh token as a cookie and has no `refreshToken` field. The access token is in the answer body, and the client keeps it in memory only (D9).
- A request with no `Origin` header comes from a native app or a script. The session answer has `refreshToken` in the body. The client keeps it in the OS key store (D9).
- The cookie: `__Host-fb_refresh=<token>; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=<seconds to the session's idle limit>`. The prefix `__Host-` requires `Path=/` and no `Domain` (section 29, "the cookie path"). The server reads the cookie only in R3 and R4.
- A socket never authenticates by a cookie (D10).
- A session that the route of a package starts follows its own rule (section 22b): there, a request with an `Origin`, a `Sec-Fetch-Site` or a `Sec-Fetch-Mode` header is a browser, and Rust, not the route, sets the cookie.

## 8. The session lifecycle

```
sign-in (password | OTP | provider | invite | setup | CLI | the route of a package, section 22b)
   │ first factor correct
   ├─ a second factor is necessary ──► pending step ──code──► session
   └─ else ────────────────────────────────────────────────► session
session: live ──refresh (rotate)──► live
   │  ended by: sign-out, sign-out everywhere, a password change or reset, a refresh-token reuse,
   │  an MFA reset, a disable or a delete of the user, the idle limit, the absolute limit, a manager;
   │  for a package session also: the cap, the removal of the package, the clear of the
   │  demo marker, a failed route (section 22b)
   ▼
ended (the row stays 30 days, then the trim deletes it)
```

- **Limits (D7).** The idle limit is 30 days from `last_used_at`. The absolute limit is 180 days from `created_at`. Both are settings. `expires_at` holds the absolute limit.
- **`last_used_at`** is written at most one time in 5 minutes for a session (D8). A refresh, a `hello`, a `token` frame and an HTTP request with the access token count as use. The writes of many sessions go to the writer in one batch.
- **Refresh (R3) rotates.** The server makes a new pair: a refresh token and an access token with the same generation. It stores the hash of the new token in `refresh_hash` and moves the old hash to `prev_hash`. The old token is now the **anchor**. It sets `prev_until` to now plus the grace time (`auth.refreshGraceSeconds`, default 60). It keeps the new pair in `grace_pair`, encrypted with the sub-key `ferrobase/1/wrap/refresh-grace`, until `prev_until`. The next refresh of any session and the trim erase it after that. With a grace time of 0, no pair is kept.
- **The token family (review of Task 9, item 1; review of Task 10, item 3; the ruling after Task 11).** Each session has a family key: 32 random bytes, made at the start of the session, kept in `_sessions.family_key`, encrypted with the sub-key `ferrobase/1/wrap/refresh-family` (the table and the session id are the associated data). The generation is 0 at the start. Each new pair gets one more than the highest generation before it (`_sessions.high_generation`), so no number is used two times. `_sessions.generation` holds the latest candidate, or the confirmed current generation. The secret of the refresh token of generation `g` is HMAC-SHA-256 with the family key over `g` (8 bytes, big endian). So the server verifies the secret of each generation exactly, with no stored row for each generation; only the current and the anchor hashes are stored, for the rotation and the replays. A refresh reads the session that the token names and compares the secret in constant time. A token whose secret does not verify is unknown: `invalid_refresh`, and the session goes on. A made-up token (the session id and the generation are public; the secret is not) can therefore never end a session. A verified token of an old generation is reuse (below).
- **The family key goes** when the session ends (each end erases it with the grace pair), when the user is deleted (the delete trigger), and at a secrets reset (section 10), which ends each session. **A master key rotation seals each family key again** with the new key (the family keys are in `secrets::WRAPPED`; the ruling after Task 12 corrects the ruling after Task 11). So after a rotation each token of the session verifies as before: a verified token of an older generation from before the rotation is reuse and ends the session, and the current token rotates. A row with no family key (an ended session, or a session of a deleted user before its end) verifies no token: `invalid_refresh` with no other effect.
- **Candidates (G114).** A client that loses the answer of R3 has only its old token. So the anchor stays open until the server sees one of the pairs that came from it. These pairs are the **candidates**: the generations `anchor_low` to `high_generation`, at most 4.
- **Replay: inside the window (review of Task 9, item 2; G114).** The window of a candidate is the grace time from its making to `prev_until`. A clock that went back does not stretch it (review of Task 10, item 4). Inside the window the anchor gets back the sealed latest candidate, with no event. The limit for each window is 5 replays for a refresh cookie (browser tabs race on one cookie) and 1 for a token in the body. `grace_replays` counts them.
- **Reissue: after the window (G114).** After the window, or after the last replay, the anchor gets a new candidate from the same anchor. No candidate dies. `grace_replays` starts again at 0. One anchor has at most 3 reissues. The server writes the event `session.reissue`. Its `cause` is `anchor_after_window`, or `master_rotation` when a master key rotation erased the sealed pair inside the window.
- **The cap (G114).** An anchor stays open at most `auth.refreshPreviousMaxSeconds` (default 604800, 7 days) from its rotation. A cap below the grace time acts as the grace time. A lower value applies at once to open anchors. No replay and no reissue happens at or after the cap. A clock that went back after the rotation counts as inside the cap. With a cap of 0 there are replays and no reissue. With a grace time of 0 there is no replay, no reissue and no late window.
- **Lost answers: the bound (G114).** One anchor gets one rotation and at most 3 reissues (`REISSUE_LIMIT`), so at most 4 pairs. The window of each pair gives that pair again 1 time for a body token and 5 times for a cookie (`Channel::grace_replays`). So the number of lost answers in a row that recover depends on the channel and on the time between the uses. These numbers are for a cap that is not reached, with a cap above 0 and a grace time above 0. With a cap of 0 there is no reissue: inside the grace time of the rotation a body token recovers 1 (the 3rd use ends the session) and a cookie 5 (the 7th use ends it), and after it the next use ends the session. With a grace time of 0 no lost answer recovers: the 2nd use of a token ends the session. A request that does not reach the server uses nothing.

  | Time between the uses | Body token | Cookie |
  |---|---|---|
  | Each window gets all its replays (for example, all uses in one grace time) | 7 recover; the 9th use ends the session | 23 recover; the 25th use ends the session |
  | Each use one grace time or more after the use before it | 3 recover; the 5th use ends the session | 3 recover; the 5th use ends the session |

  Other timings give a number between the two rows. The tests: `reissue_limit` (3 reissues, then reuse at the 5th use), `grace_replays_per_channel` and `cookie_replays_then_reissue` (the replays of each channel), and the client test "stays signed in when 7 answers in a row are lost, over 4 cycles" (body). No test runs all 24 uses of a cookie.
- **First confirmed wins (G114).** A candidate is **confirmed** when the server sees its access token, or its refresh token. The first confirmed candidate wins. All other candidates become **dead**, and their generations are never live again (table `_session_dead_pairs`). The anchor closes. A refresh with the winning refresh token confirms it and rotates in one transaction. A use of an access token does not wait for the write. The server writes the confirmation at once in its own transaction. Until then it keeps the confirmation in memory, and each refresh of the session reads it first. An access token of an older generation that is not dead stays good until its `exp`, and confirms nothing.
- **Dead pairs (G114).** A refresh token of a dead generation is reuse. An access token of a dead generation is `invalid_token` on each path: the auth routes, the data routes, `hello`, the socket recheck, the `token` frame, package auth, listeners and server code. A socket whose token generation becomes dead closes with 4002, and the client refreshes.
- **The late window (G114).** After a confirmation, the closed anchor is in a **late window** for one grace time. A clock that went back before the confirmation does not stretch it. A use of it gets 409 `refresh_superseded`: the session lives, and the cookie stays. A client can send an anchor only before it has a candidate, so such a use is a late copy. The first use in a late window writes `session.late_refresh`. Each later one writes no event and counts as a failure in the throttle class T. The server holds two late windows; a third confirmation in one grace time closes the oldest one early. After its late window, the anchor is reuse.
- **Reuse.** Reuse ends the session with the reason `reuse`, closes its sockets and writes the event `session.reuse` with a `cause`. The answer is `invalid_refresh`.

  | `cause` | The use |
  |---|---|
  | `dead_pair` | A refresh token of a dead generation. This check runs before the check of the candidates |
  | `reissue_limit` | The anchor needs a fourth reissue |
  | `after_cap` | The anchor at or after the cap. With a cap of 0 or a grace time of 0: the anchor past its window or its replays. With a cap of 0 also: the anchor inside its window, when a master key rotation erased the sealed pair |
  | `after_confirm` | A closed anchor after its late window |
  | `old` | Each other verified token that is not current, not the anchor and not a candidate |
  | `dead_rows_limit` | A confirmation gave the session more than 8 dead rows whose access tokens can still live |

- **A token that does not verify.** A token that does not verify, or names no row, is `invalid_refresh` with no other effect. A refresh token of an ended session is `invalid_refresh` with no event, and the server does not clear the cookie: the browser can hold the cookie of a newer sign-in.
- **Sign-out with a refresh token (G114).** R4 with any refresh token that verifies for the session ends the whole session: the current token, the anchor, a candidate, an older generation or a late copy, and also a dead pair. A refresh token in R4 that ends nothing counts one more time in the throttle class G. The check of the token is a read: it takes the writer only while a master key rotation runs.
- A refresh checks the user: a disabled or deleted user gets `user_disabled` or `invalid_refresh`, and the session ends (N12).
- A refresh does not change `proved_at` and `mfa_at`.
- The client makes one refresh at a time (section 25).
- **Trim.** A task of the auth crate runs each hour, also when the server has no writes. It ends the sessions that passed a limit. It deletes: session rows 30 days after `ended_at` (`auth.sessionKeepDays`); expired rows of `_auth_tokens`, `_pending`, `_otp` and `_oauth_flows`; API tokens 30 days after they expired or were revoked; retired signing keys; events and impersonation marks older than `auth.eventKeepDays` (365 days).

## 9. The WebSocket protocol

### 9.1 The version

1c takes the next protocol version after the lanes that are merged when 1c merges. `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` both get that number: the server serves that version only (Q12). No released client exists.

Ruling R-a (2026-12-10): "the next version" is the one version that is not released. 1c shares protocol 6, and the next schema `formatVersion` (5), with the other lanes that are not merged: no release speaks 6. The 1c branch writes 6 and 5. At the merge the numbers of `main` are read again, and the bump of the lane that merged first wins.

### 9.2 Changes to the frames

| Frame | Change |
|---|---|
| `hello` (client) | `userId` is removed. `token` (string, required) is added: an access token or an API token. A `hello` with `userId` fails the strict parse (`invalid_message`) |
| `ready` (server) | Adds `user` (`{id, role}`) and `auth` (`{kind, mfa, scopes, package, reason}`). `kind` is `user`, `api_token`, `impersonation` or `package`. `scopes` is null for a session. `package` and `reason` are those of a session of the kind `package`, and null for each other kind (section 22b). Also adds `userTag`: the tag of the user, a random text of 128 bits that is made with the user row and goes with the account; `null` for kind `impersonation`. No read of a user and no log gives it |
| `token` (client, new) | `id`. Asks for a new access token for the connection's session (D11) |
| `token` (server, new) | `id`, `token`, `expiresAt` (milliseconds) |
| `error` | New codes, below |

```json
{"t":"hello","protocol":6,"token":"eyJhbGciOiJFZERTQSIsInR5cCI6ImF0K2p3dCIsImtpZCI6Ims3ZjJxMWE5In0.…","resume":"9f2c41d07a6be3184c55e0a2d7f1b936"}
{"t":"ready","protocol":6,"seq":57,"schemaVersion":"4be1…","session":"51c0…","resumed":true,"user":{"id":"01JEXAMPLE0000000000000001","role":"member"},"auth":{"kind":"user","mfa":false,"scopes":null},"limits":{…}}
{"t":"token","id":"t1"}
{"t":"token","id":"t1","token":"eyJ…","expiresAt":1765400000000}
```

(The number is 6 by ruling R-a, section 9.1.)

**`hello`.** After the protocol check, the server:

1. reads the token. A text that starts with the API token prefix is an API token (section 22). Other text is an access token (section 7.1);
2. reads, in one query, the user row (`role`, `disabled`) and the session row (`kind`, `mfa_at`, `ended_at`);
3. refuses, or makes the connection's session with the user id, the role, `kind` and `mfa`, and binds the connection to the session id (`sid`) or to the API token id.

- The connection stays open while the session is live. The expiry of the access token of `hello` does not close it (D11).
- The connection limit for each user (32) counts as before.
- The session fingerprint of `ready` has the tag `ferrobase-session-3` and four more inputs after the role: `kind`, `mfa` (`"1"` or `"0"`), `package` and `reason` (the empty text when null). A reconnect with another kind, another MFA state, or another package or reason takes snapshots. The tag was `ferrobase-session-2` before the package and the reason were inputs (section 22b).

**The `token` frame.** The server answers with a new access token of the same session. It does not rotate the refresh token: only R3 does (D11). The frame is refused with `not_allowed` on a connection of an API token or of an impersonation session. A package session gets it: that is how its socket renews its token. It takes a token of the message rate.

**Scopes.** On a connection of an API token, a `sub` without the scope `read` and a `write` without the scope `write` are refused with `insufficient_scope` (an `error` with the id, or a `writeResult`). A `call` needs `read`, and a call of a `write` function also needs `write` (fix H; a `callResult`; the table of section 22). Nothing else changes for the connection.

### 9.3 Errors and close codes

| Error code | When | Then |
|---|---|---|
| `invalid_token` | The `hello` token does not parse, has a wrong signature, `aud`, `iss`, `typ` or `kid`, names a user that does not exist, or is an unknown, revoked or expired API token | Close 4002 |
| `token_expired` | The access token of `hello` is past `exp` | Close 4002 |
| `session_ended` | The token's session is ended, or is at its absolute limit or its idle limit (section 8). As refresh does, the refusal ends the row with the reason `idle` or `absolute` and the event `session.expired`, so a clock that goes back later does not bring the session back (review 14, item 3). A refused `hello` or `token` frame is not a use of the session | Close 4003 |
| `user_disabled` | The user is disabled | Close 4003 |
| `insufficient_scope` | Above | The connection stays open |
| `not_allowed` | A `token` frame on a connection that cannot get one | The connection stays open |

`unknown_user` is removed: a token for a user that does not exist is `invalid_token`.

| Close code | Name | Meaning | The client |
|---|---|---|---|
| 4000, 4001, 1009, 1013 | as before | as before | as before |
| 4002 | `CLOSE_AUTH` (was `CLOSE_UNKNOWN_USER`) | The token of `hello` was refused, or the generation of the socket's token became dead (section 8) | Gets a new token from its token source (a refresh), and connects again one time. A second 4002 in sequence is "signed out" |
| 4003 | `CLOSE_SESSION_ENDED` | The session ended, or the user is disabled or deleted | Stops, drops its tokens, and reports "signed out". It does not reconnect |
| 4004 | `CLOSE_SESSION_CHANGED` | The role, or the session's MFA state, changed | Connects again at once (after 0 to 1 s of jitter) with a current token. The fingerprint differs, so each subscription takes a snapshot |

The server sends the `error` frame with the code before the close frame of 4002 and 4003. A close by the hub (a revoke on an open socket) sends the close frame with the reason text only.

### 9.4 How a revoke reaches a socket

- The hub keeps an index from the session id to its connections, from the API token id to its connections, and from the user id to its connections.
- The hub gets three functions: `end_sessions(ids)` (close 4003), `end_user(user)` (close 4003 for each connection of the user, API tokens included) and `refresh_user(user)` (close 4004).
- **User changes come from the database, not from the caller (rulings R-c and R-f).** Five triggers on `users` (`AFTER UPDATE OF role`, `OF disabled`, `OF superuser`, `OF deleted` (section 6a), and `AFTER DELETE`) write one row (the user id and the kind of the change) into the private table `_auth_changes`. The writer empties that table after each write path: a write batch, a system write, and raw SQL (`with_writer` today, the raw SQL of sub-project 3a later). After the commit it gives the rows to the auth crate. This does not depend on the change capture, which is off for `with_writer`, and it does not depend on 3a. Rows that a crash left in the table are given at the next start. Auth then does the whole effect of section 29a for that change, whoever wrote it (ruling R-c): for a delete or `disabled` true it ends the sessions of the user (the rows, the ended-session set, the pending steps) and closes the sockets with 4003; for `superuser` false it ends the impersonation sessions that the user started; for a change of `role` it closes the sockets with 4004. An end that the auth function did already is a no-op. Thus no code path, also raw SQL of server code, can change a user and miss the sessions or the sockets (D12).
- **Session changes come from the auth crate.** The function that ends sessions is the only code that sets `ended_at`. It commits, adds the ids to the ended-session set, then calls `end_sessions`. A revoke of an API token closes the token's connections in the same way.
- **The ended-session set (D12).** The server holds, in memory, the id of each ended session until no access token of the session can be valid: until the later of `_sessions.tokens_until` (the latest `exp` of an access token that the session got: the life that the database saw, not the current setting) and `ended_at` plus the longest token life (the larger of `auth.accessTokenSeconds` and `auth.impersonation.minutes`). Both are times of the clock that checks `exp`, so a clock that goes back keeps an entry longer, never shorter (the ruling after Task 9; review of Task 9, item 4). Each HTTP check of an access token and each `hello` reads it. At start, before the listener opens, the server fills it from `_sessions` with the same rule. An HTTP check reads no database row. Each code that makes an access token (a sign-in, a refresh, and from Task 13 the `token` frame) raises `tokens_until`.
- A `hello` and a socket close can race with a revoke. The hub counts each revoke that goes through its index. A `hello` reads that count, then the session, then joins the index; when the count changed in between, it reads the session again before `ready` (plan Task 15). A revoke before the second read is seen by that read; a revoke after the join finds the connection in the index. So one of the two sees the other. A connection closes with 4003 at the absolute limit of its session (`Identity.expires_at`: the end of an impersonation session, or the 180 days of a user session; review of Task 15, item 5), on the server's clock.
- **No frame after the end returns (plan fix-revoke-race, 2026-12-22).** When `end_sessions` (or any other drop from the index: a raise, `close_all`, a connection that fell behind) returns, its connections handle no more client frames and no queued work, and send no more data. Before this fix a connection could handle one more frame: the task polled the hub's close first, found none, then read a client frame and handled it (a `write` with the old session could commit), and closed only at its next turn. Now `Index::remove` sets a drop flag of the connection under the lock of the index. The task reads the flag after it reads each client frame and before it handles it, before each queued commit or frame, and before each frame that it sends; when it is set, the task closes with the hub's code and reason (4003 for a revoke). After the drop only `error` frames go out before the close, and the `chpub` frames that waited for a function rule's decision are discarded, not published. A frame that the task handled before the end returned can still commit after it, and so can each `call` that runs (the owner ruling on work in flight, below). The tests are the `*_before_revoke_returns_is_refused` tests of `revoke.rs` and `a_revoke_discards_the_publishes_that_wait_for_a_rule` of the sync tests.
- **Work in flight at a revoke (owner ruling, 2026-12-22): accepted.** An HTTP or DAV request, a sync frame, or a socket `call` whose session check passed before `end_sessions` returned may finish and commit. This is the same principle as the window of a demotion (the role change commits, and the sockets close just after). Each HTTP and DAV request checks the session once, at its start: the bearer check reads the ended-session set (`Auth::bearer`, `crates/ferrobase-auth/src/sessions.rs`), and DAV's `basic_user` (`crates/ferrobase-pkg-dav/src/auth.rs`) calls `verify_basic` (`crates/ferrobase-auth/src/basic.rs`). No write path reads the session again at its commit. The window of a request or a frame is its own run time; a new request or frame after the end is refused. For calls, a connection can have up to `max_calls_in_flight` calls that run, and each can write for its function's run time after the end: the close of the connection does not stop them (`Connection::release` does not abort `connection.calls`), and only their answers are dropped.
- The writer gives the `users` changes to one worker thread of the auth crate, because the writer's callback must not wait (plan Task 15). So the effects come just after the commit, not inside its transaction. A route, the control socket and the CLI end the sessions of a disable or a delete inside their own transaction. For a write by another path, the worker closes the user's sockets first (the row says it already), then ends the sessions.
- **No change is lost (review of Task 15, item 1).** The writer never deletes a row of `_auth_changes`: it gives the rows that each write path adds. The worker deletes a row in the transaction that does its effect. At each start, before the listener opens, the server and each direct path of the CLI give each row that is left to the same handler (a stop between a commit and its effect). An effect that fails keeps its row, and the writer gives each row again at its next write path. A row that is gone was done already, and is skipped. `reset-secrets` has no auth service (the key is lost); it ends each session, and its rows wait for the next start.
- **The window after a user change (owner ruling, 2026-12-22) [Security].** A socket keeps the role that it read at `hello` until the auth worker closes it. The worker does this just after the change commits: 4004 for a change of role, 4003 for a disable or a delete. A write that comes from that socket in the gap is checked with the old role. This window is known and accepted. The write path has no check of a change counter. A deleted user (section 6a) follows the same rule.
- Each bearer route of `/api/auth` also reads the user's `disabled` after the bearer check, and answers `user_disabled` (403): it covers the time before the worker's end, and an end that waits for its next try. The bearer check itself still reads no row.

## 10. Secrets and keys

**The master key (D13).** 32 random bytes, outside the database:

1. the variable `FERROBASE_SECRET_KEY` (base64url of 32 bytes), from the process env or from the `.env` file (section 24), when it is set;
2. else the file `<data>/secret.key`. The server makes it at the first start, with mode 0600. A start fails when the file's mode lets another user read it.

`_meta('auth_key_check')` holds an HMAC of a fixed text with the master key. A start with another key fails with a message that names `ferrobase auth reset-secrets`. A database with no auth rows accepts each key.

**Sub-keys.** HKDF-SHA-256 with no salt and one label for each use:

| Label | Use |
|---|---|
| `ferrobase/1/wrap/signing-key` | Encrypts the secret part of each signing key |
| `ferrobase/1/wrap/totp` | Encrypts TOTP secrets |
| `ferrobase/1/wrap/oauth` | Encrypts provider client secrets and the PKCE verifier of a flow |
| `ferrobase/1/wrap/refresh-grace` | Encrypts the pair of tokens of a session's last rotation for its grace time (section 8). A master key rotation erases these pairs: each lives at most 120 s, and a use of the anchor that finds none makes a new candidate (section 8) |
| `ferrobase/1/wrap/refresh-family` | Encrypts the family key of each session, from which the secret of each generation of its refresh token comes (section 8). A master key rotation seals these keys again, so reuse detection holds over it (the ruling after Task 12); a secrets reset erases them |
| `ferrobase/1/mac/code` | The keyed hash of OTP codes |
| `ferrobase/1/mac/throttle` | The keyed hash of names in the throttle maps |
| `ferrobase/1/mac/log-name` | The keyed hash of an unknown sign-in name in a log line (review of Task 10, item 8): a log line holds no key of the throttle maps |
| `ferrobase/1/mac/route-token` | The MAC of a signed token of a public route (`tokens.sign`, part 3b, ruling 23). The key is read at each use. A master key rotation makes each token invalid; nothing is stored under it, so nothing is sealed again |
| `ferrobase/1/mac/route-code` | The keyed hash of a one-time code of a public route (`codes.issue`, part 3b, ruling 23). A master key rotation makes each live code invalid, as for OTP codes: the stored hash is not sealed again, and the person asks for a new code. A code that is issued while a rotation commits can be dead when it is given out (the hash is made before the insert), as for OTP codes; it fails closed |
| `ferrobase/1/sign/file-url` | Reserved for part 1e |

Encryption at rest is XChaCha20-Poly1305 with a random nonce of 24 bytes. The table name and the row's key are the associated data, so a value cannot move to another row.

**Signing keys.** A row of `_signing_keys` for each key. The newest row that is not retired signs. The server loads the keys at start, loads them again each 60 s, and loads them again when a token names a `kid` that it does not hold: at most one time in 10 s for one `kid`, and at most one time in 1 s in all, on a blocking thread (review of Task 10, item 8). So a made-up `kid` does not block the load of a real new key.

**Rotation.**

- `ferrobase auth rotate-key` adds a signing key. The old key is retired: its secret part is set to null at once, and its public part verifies for 60 minutes more (the longest life of an access token, that of impersonation). Then the trim deletes the row. Sessions stay, because a refresh token is opaque. The command works while a server runs.
- `ferrobase auth rotate-master-key` makes a new master key, encrypts each wrapped value again, and writes the new key file (or, with `--to-env --key-out <file>`, a new `.env` file with the line `FERROBASE_SECRET_KEY=<key>`). It works while the server runs, through the control socket (the op `key.rotate_master`), and directly when no server runs (the owner's second answer).
  - The server does the work in one write transaction on the writer: it opens each wrapped value of the list `secrets::WRAPPED` (signing keys and the family keys of the sessions; Tasks 24, 32 and 33 add TOTP secrets, provider secrets and the verifiers of open provider flows) with the old sub-keys, seals it with the new ones, erases the grace pairs of the sessions (section 8; they are not sealed again), and writes the new `_meta('auth_key_check')` and the event `key.master_rotated` (`{rewrapped, toEnv}`). A value that does not open stops the rotation, and the transaction rolls back: no row, no file and no key in memory changes.
  - The order: the new key file is written beside the old one as `secret.key.new` (mode 0600) and synced; the transaction runs, and as its last step, on the writer, the server swaps the master key and the sub-keys in memory (one lock holds both); the transaction commits; the file is renamed over `secret.key`. **Ruling of Task 12 (the owner can veto):** the swap is on the writer, before the commit, not after the rename. Each value that the server seals is sealed on the writer with the key that it reads there, so a write after the commit always seals with the new key and a write before it with the old one; with a swap after the rename, a write between the commit and the swap would seal with the old key and break. A commit that fails after the swap puts the old key back. Without `--to-env`, the rotation is refused (`invalid_request`) when `secret.key` does not hold the key of the server (the key came from `FERROBASE_SECRET_KEY`). A start that finds `secret.key.new` tries it against the check value: when it fits, it takes the name `secret.key`; else it is removed. A `secret.key.new` that does not hold exactly 32 bytes was cut by a crash before the commit: the start removes it with a warn line and goes on (review of Task 12, item 2). A start always leaves one key file.
  - With `--to-env` (review of Task 12, item 1): the CLI makes the new key and writes it to `--key-out <file>` (required with `--to-env`; the file must not exist; mode 0600; the file and its directory are synced) before it sends the op with the key (`{toEnv: true, key}`). The server rotates to that key and never sends a key back, so a lost answer loses no key. The server uses the key in memory at once. After the commit it puts a marker in place of `secret.key` (review of Task 12, item 5): the marker holds no key, and a start without `FERROBASE_SECRET_KEY` fails with a message that names the variable and the `--key-out` file, not `reset-secrets`. The operator sets `FERROBASE_SECRET_KEY` (or gives the file as `--env-file`) before the next start. The audit event never holds the key. When the op fails, the CLI never deletes the `--key-out` file, and it adds what the file is now (review of Task 13, item 3): a failure before the commit says that the key was not used and that the file may be deleted; a lost answer, or the code `key_marker_failed` (the rotation committed and only the marker cannot be written; the only failure after the commit), says to keep the file and to start with `FERROBASE_SECRET_KEY` set to it. Before its transaction the server writes the pending file `secret.key.to-env` (review of Task 14, item 2; a directory that cannot take it refuses the rotation before any change), and removes it only after the marker is in place. While it is there, a start never makes a new key: with the key file, a key that fits the check value means that the rotation did not commit (the pending file goes), and a key that does not fit (or no key) fails with the message of the marker; with `FERROBASE_SECRET_KEY` that fits, the start writes the marker and removes the pending file. `reset-secrets` refuses while the pending file is there. So `key_marker_failed` loses no state.
  - Sessions, access tokens, TOTP enrolments and provider secrets keep working, with no restart: refresh tokens and API tokens are plain hashes, and the signing keys do not change, only their wrapping. OTP codes that are live at the moment of the rotation stop working (their keyed hash uses a sub-key); the user asks for a new code. The throttle maps start again.
- `ferrobase auth reset-secrets --yes` is for a lost master key: a new master key and a new signing key; each TOTP enrolment, each recovery code and each provider secret is deleted; each session ends. Users sign in again with the password, and enrol again.
  - It deletes the rows of each keyed table (`_signing_keys`, `_totp`, `_oauth_providers`, `_oauth_flows`, `_pending`, `_otp`) and of `_recovery_codes`, writes one new signing key, ends each live session (the reason `secrets_reset`) and erases the grace pair and the family key of each session row, replaces the check value, and writes the event `secrets.reset` (`{kid, sessionsEnded}`, the actor `cli`), in one transaction. The key file has the order of a rotation: `secret.key.new`, the commit, the rename. It works on a database whose check value is of another key (plan Correction 9).
  - With no `--yes` it fails with `invalid_request` and changes nothing. When `secret.key` holds a key that fits the check value, the key is not lost: it fails with `invalid_request`, a message that says so and names `rotate-master-key`, and changes nothing (review of Task 12, item 8). When `secret.key` holds the marker of a rotation with `--to-env`, the key is not lost either: it fails with `invalid_request`, a message that names `FERROBASE_SECRET_KEY`, and changes nothing (review of Task 13, item 2). Beside a server (the socket answers, or the lock is held) it fails with `server_running`, a code that the CLI makes, and a message that says to stop the server. With `FERROBASE_SECRET_KEY` set it fails with `invalid_request`: the new key file would be hidden by that value.
- Backups (part 1e) must leave `secret.key` out by default, and the restore command must say what a restore with no key loses (D13).
- The master key, sub-keys, passwords and TOTP secrets are in `zeroize` types and never in a log line.

## 11. The HTTP layer

- The router of `/api/auth` comes before the static site. Each other path below `/api/` answers 404 JSON, not the SPA fallback. A method that the path of a route does not have answers 404 `not_found` JSON too, not an empty 405 (plan Task 36).
- Each answer is JSON with `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. An answer with no body is 204. A request body has at most 64 KiB (413 `too_large`).
- A success has the fields that section 12 names. An error is:

```json
{"error": {"code": "rate_limited", "message": "too many attempts; try again in 600 seconds", "retryAfter": 600}}
```

- The code is stable. The message is for a developer and can change. A 429 also has the header `Retry-After`.
- A caller authenticates with `Authorization: Bearer <access token or API token>`. The check of an access token reads no database row (section 9.4). A route that changes credentials reads the session row.

### 11.1 CSRF and cross-origin requests (D14)

For each route with a method other than GET:

1. `Content-Type` must be `application/json` (415 `unsupported_media_type`). A plain HTML form cannot send it.
2. When the request has an `Origin` header, the origin must be the public URL's origin, a local origin, or an `--allow-origin` value: the list of the WebSocket upgrade (403 `origin_refused`).
3. When the request has `Sec-Fetch-Site`, its value must be `same-origin` or `none` (403 `origin_refused`).
4. A route that reads the refresh cookie (R3, R4) requires an `Origin` header when the cookie is in the request. A request with the cookie and no `Origin` is refused.

A request (any method) with more than one `Origin`, `Sec-Fetch-Site` or `Content-Type` header gets 400 `invalid_request`: the checks read one value of each, and a second value could differ from it (review of Task 7, item 5).

- The server sends no CORS header. The app and the API have one origin. A browser on another origin cannot read an answer and cannot send JSON.
- The cookie is `SameSite=Strict`. A bearer route has no ambient credential, so it has nothing that a cross-site request can use.
- The two GET routes of the provider flow (R35, R36) change state by design. `state`, the flow cookie and PKCE protect them (section 20).

### 11.2 Headers of the web app (D14)

1c adds these headers to each HTML answer of the static site (`index.html` and the SPA fallback):

```
Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' <ws origin of the public URL>; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'
X-Frame-Options: DENY
Referrer-Policy: no-referrer
```

- The app setting `http.csp` adds sources to a directive (for example `{"img-src": ["https://images.example.com"]}`). It cannot add `'unsafe-inline'` or `'unsafe-eval'` to `script-src`, and it cannot change `frame-ancestors`, `object-src` or `base-uri`.
- This is the main defence for the risk that D9 leaves: a script on the page can use the session while the page is open.
- The `index.html` of `ferrobase build` (part 5a) has four inline scripts with fixed text (fact B9 of the plan's facts file). At load, the server computes the SHA-256 of each inline script of the built `index.html`, and `script-src` is `'self'` and one `'sha256-…'` value for each.

**A page in a frame (plan G11, `docs/plans/2026-12-23-client-addr-frames-design.md`, F1-F5).** `frame-ancestors` stays `'none'` for each HTML answer, except the SPA fallback of a page path that a pattern of `pages.frameAncestors` matches. For that page, `serve` calls the function of the package at each load, and replaces only the `frame-ancestors` part of the policy with the answer: `*` (`'any'`), a checked list of `http` or `https` origins, or `'none'`. Each other byte of the policy stays the same. `X-Frame-Options: DENY` goes only when the answer lets an origin frame the page; with `'none'` it stays. Each failure (a throw, a timeout, no place, a bad answer, a bad origin, a refused class-R count, more than 4 frame calls at one time) gives `'none'` and `DENY` (fail closed). A literal segment of the pattern matches only the same bytes of the raw request segment (ruling C12): `/p/%66orms/x` does not match `/p/forms/:token`, because the client router compares raw paths and shows another screen there. A `:name` matches its decoded value. The client router must show only the framable screen at each path that the pattern matches; other client screens of the same shape must not be under the prefix. The main README, "A page in a frame of another site", has the rules.

**`connect-src` of a package (plan G73, F8).** The manifest field `csp.connectSrc` of a package adds origins to `connect-src`. The order is: the base sources, then the sources of `http.csp`, then the origins of each package in the order of the packages; each source is there one time. `http.csp` still cannot change `frame-ancestors`: only `pages.frameAncestors` changes it, and only for a matched page.

### 11.3 Error codes

| Code | Status | Meaning |
|---|---|---|
| `invalid_request` | 400 | The body does not parse, or a field is missing or has a wrong type |
| `invalid_credentials` | 401 | A wrong name or password, an unknown name, a user with no password, a disabled user with a wrong password (D16) |
| `invalid_code` | 401 | A wrong, used or expired OTP, TOTP or recovery code, or an unknown `otpId` |
| `invalid_token` | 401 | A bearer token that does not verify; or (400) a mail, invite, setup or provider code that is wrong, used or expired |
| `token_expired` | 401 | The access token is past `exp`. The client refreshes |
| `invalid_refresh` | 401 | The refresh token is unknown, reused or of an ended session. The answer clears the cookie, but not for a cookie that names an ended session |
| `refresh_superseded` | 409 | A newer refresh token replaced this one. The session lives; the answer does not clear the cookie |
| `session_ended` | 401 | The bearer's session is ended |
| `pending_expired` | 401 | The pending step is unknown, expired or used up |
| `user_disabled` | 403 | Correct credentials of a disabled user |
| `reauth_required` | 403 | The route needs step-up, and the last proof is older than 10 minutes |
| `mfa_required` | 403 | The action would remove a second factor that the policy requires |
| `forbidden` | 403 | The caller is not a manager or a superuser, or the target is above the caller (section 6) |
| `not_allowed` | 403 | The session kind cannot call this route (an impersonation session, a package session, an API token) |
| `proof_required` | 403 | Server code only (section 22b): `ctx.auth.users.ensure` or `ctx.auth.sessions.start` with no email proof of this call and, for a start, no demo marker of the package |
| `mfa_enrolled` | 403 | Server code only (section 22b): a package cannot start a session of a user with a confirmed TOTP |
| `password_change_required` | 403 | Reserved (section 22b). No check gives it yet: core has no state of a required password change |
| `insufficient_scope` | 403 | The API token lacks the scope |
| `origin_refused` | 403 | Section 11.1 |
| `insecure_transport` | 403 | A browser sign-in on a plain HTTP origin that is not local |
| `identity_not_linked` | 403 | The provider identity belongs to no user |
| `not_found` | 404 | No such row for this caller; a route that is off (OTP, setup after the first superuser) |
| `conflict` | 409 | The email, username or id is in use (admin routes only); `identity_in_use`, `already_enrolled`, `last_superuser` and `last_sign_in_method` are their own codes with 409 |
| `demo_user_role` | 409 | The change would make a user with the demo marker a superuser, a manager or a user of the first role. Clear the marker first |
| `demo_user_password` | 409 | A manager reset link, the use of any reset token, or the CLI `set-password` for a user with the demo marker: its password changes only through its seed. Clear the marker first |
| `seat_refused` | 402 | The seat rule of the app refused a write that gives a seat (section 6b). The message is the app's |
| `too_large` | 413 | The body is larger than 64 KiB |
| `unsupported_media_type` | 415 | Section 11.1 |
| `weak_password` | 422 | Section 13. The message says which rule failed |
| `invalid_email`, `invalid_username`, `invalid_role`, `invalid_scope`, `invalid_target` | 422 | The value does not fit its rule |
| `too_many_tokens` | 422 | The user has 50 API tokens |
| `rate_limited` | 429 | Section 14, with `retryAfter` |
| `busy` | 503 | The password hash queue is full, with `retryAfter` |
| `not_configured` | 503 | The flow needs a URL template or a provider that the app did not set |
| `seat_check_failed` | 503 | The seat rule of the app could not be checked (section 6b). Nothing is written. No `retryAfter` |
| `provider_error` | 502 | The provider refused, or its answer failed a check. The log has the detail; the answer does not |
| `storage` | 500 | A database error |

## 12. The routes

Each path is below `/api/auth`. The columns:

- **Auth:** `none`; `bearer` (a session's access token; an API token only where the row says so); `step` (bearer, and step-up, section 19); `pending` (a pending-step token in the body); `manager` and `superuser` (bearer, and the check of section 6). An impersonation session can call only R4, R6 and R9 (its own row only) (section 21). A package session can call only R3, R4, R6 and R9 (its own row only) (section 22b).
- **The column `limited` of `ROUTES`** (decision D5 of section 22b) names the kinds with limits that a route takes: `No` (neither), `Package` (R3: a package session refreshes; an impersonation session has no refresh token) or `ImpersonationAndPackage` (R4, R6, R9). The guard reads the kind of the bearer one time and refuses, before it reads the body, each kind that the column does not take, with `not_allowed`.
- **Limit:** the class of section 14. Each route also has class G.
- **Session** is the session answer: `{accessToken, expiresAt, refreshToken?, user: {id, name, email, username, role, superuser, emailVerified}, userTag, session: {id, kind, mfa, provedAt, package, reason}}`. `userTag` is the tag of the user (section 9.2). `refreshToken` is absent for a browser (section 7.2). `session.package` and `session.reason` are those of a session of the kind `package`, and null for each other kind; a package session has `mfa` false and `provedAt` 0.
- **Pending** is `{pending: {token, purpose, expiresAt}}` with the purpose `mfa_verify` or `mfa_enrol`.
- Each route can also answer `invalid_request`, `rate_limited`, `storage`, and the errors of section 11.1. A bearer route can answer `invalid_token`, `token_expired` and `session_ended`. A `step` route can answer `reauth_required`. The tables list the other codes.

### 12.1 Sessions

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R1 | GET `/config` | none | | `{signInWith, otp, passwordMinLength, providers: [{id, kind, name}], setupRequired}` | | G |
| R2 | POST `/sign-in` | none | `{name, password}` | Session, or Pending | `invalid_credentials`, `user_disabled`, `insecure_transport`, `busy` | A |
| R3 | POST `/refresh` | the cookie, or `{refreshToken}` | | Session | `invalid_refresh`, `refresh_superseded`, `user_disabled` | T |
| R4 | POST `/sign-out` | bearer, or the cookie, or `{refreshToken}` | | 204. It clears the cookie. Each credential in the request ends its session: the bearer's, the cookie's and the body token's (review of Task 9, item 6). Each refresh token that verifies for a session ends it, also an older one (section 8). An unknown refresh token also gets 204. A bearer that does not verify gets its error, unless another credential of the request ended a session | | G |
| R5 | POST `/sign-out-all` | bearer | `{apiTokens?: boolean}` | 204 | | G |
| R6 | GET `/me` | bearer, or an API token | | `{user, session, mfa: {enrolled, required, recoveryCodesLeft}, hasPassword, identities: [{id, provider, createdAt}]}` | | G |
| R7 | PATCH `/me` | bearer | `{name}` | `{user}` | | G |
| R8 | POST `/reauth` | bearer | `{password}` or `{otpId, code}`; and `{totp}` or `{recoveryCode}` when TOTP is enrolled | `{provedAt, validUntil}` | `invalid_credentials`, `invalid_code`, `busy` | A |
| R9 | GET `/sessions` | bearer | | `{sessions: [{id, current, kind, method, createdAt, lastUsedAt, userAgent, ip, mfa, package, reason}]}` (live sessions only). `package` and `reason` are null for a kind that is not `package`. An impersonation session and a package session get their own row only | | G |
| R10 | DELETE `/sessions/:id` | bearer | | 204 | `not_found` | G |
| R11 | GET `/events?before=&limit=` | bearer | | `{events: [...], next}`: the user's own events, newest first, at most 100 | | G |

### 12.2 Password and email

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R12 | POST `/password/change` | step | `{password}` | 204. Each other session of the user ends | `weak_password`, `busy` | G |
| R13 | POST `/password/reset/request` | none | `{email}` | 202 `{}`, always | | M |
| R14 | POST `/password/reset/confirm` | none | `{token, password}` | 204 | `invalid_token`, `user_disabled`, `weak_password`, `demo_user_password` (the user has the demo marker, whatever made the token; the token stays), `busy` | T |
| R15 | POST `/email/verify/request` | bearer | | 202 `{}` | | M |
| R16 | POST `/email/verify/confirm` | none | `{token}` | 204 | `invalid_token` | T |
| R17 | POST `/email/change/request` | step | `{email}` | 202 `{}`, also when the address is in use | `invalid_email` | M |
| R18 | POST `/email/change/confirm` | none | `{token}` | 204 | `invalid_token`, `user_disabled` | T |

### 12.3 Invites, setup and OTP

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R19 | POST `/invite/inspect` | none | `{token}` | `{email, name, signInWith, username, providers: [...]}` | `invalid_token` | T |
| R20 | POST `/invite/accept` | none | `{token, name, password}` | Session, or Pending | `invalid_token`, `weak_password`, `busy` | T |
| R21 | POST `/setup` | none | `{token, id, email, name, password, username?}` | Session | `invalid_token`, `weak_password`, `invalid_email`, `invalid_username`, `seat_refused`, `seat_check_failed` (section 6b, kind `setup`); `not_found` after the first superuser | S |
| R22 | POST `/otp/request` | none | `{email}` | 200 `{otpId, expiresAt}`, always | `not_found` when OTP is off | M |
| R23 | POST `/otp/verify` | none | `{otpId, code}` | Session, or Pending | `invalid_code`, `user_disabled`; `not_found` when OTP is off | A |

### 12.4 MFA

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R24 | POST `/mfa/verify` | pending (`mfa_verify`) | `{pending, code}` or `{pending, recoveryCode}` | Session | `invalid_code`, `pending_expired` | P |
| R25 | POST `/mfa/enrol/start` | pending (`mfa_enrol`), or step | `{pending?}` | `{secret, otpauthUrl}` | `already_enrolled`, `pending_expired` | P |
| R26 | POST `/mfa/enrol/confirm` | pending (`mfa_enrol`), or bearer | `{pending?, code}` | With pending: Session and `recoveryCodes`. With bearer: `{recoveryCodes}` | `invalid_code`, `pending_expired` | P |
| R27 | POST `/mfa/disable` | step | | 204 | `mfa_required` | G |
| R28 | POST `/mfa/recovery-codes` | step | | `{recoveryCodes}`: a new set; the old set is deleted | `not_found` when TOTP is not enrolled | G |

### 12.5 API tokens and impersonation

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R29 | GET `/tokens` | bearer | | `{tokens: [{id, name, scopes, createdAt, expiresAt, lastUsedAt}]}` | | G |
| R30 | POST `/tokens` | step | `{name, scopes, expiresInDays}` (`expiresInDays: null` is "never") | `{token, id, name, scopes, expiresAt}`. `token` is shown this one time | `invalid_scope`, `too_many_tokens` | G |
| R31 | DELETE `/tokens/:id` | bearer | | 204 | `not_found` | G |
| R32 | POST `/tokens/revoke-all` | bearer | | 204 | | G |
| R33 | POST `/impersonate` | superuser, step | `{user}` | `{accessToken, expiresAt, session, user}`. No refresh token and no cookie | `invalid_target`, `forbidden`, `not_found` (a deleted user, section 6a) | G |

### 12.6 Provider sign-in

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R34 | POST `/oauth/start` | none for `sign_in` and `invite`; bearer for `reauth`; step for `link` | `{provider, purpose, clientChallenge, native?: boolean, inviteToken?}` | `{url, returnTo}`: the address of R35 for this flow, and the return URL of the flow with no fragment (review 36, item 1) | `not_found` (the provider), `not_configured`, `invalid_token` (the invite) | T |
| R35 | GET `/oauth/go?flow=<id>` | a browser navigation | | 302 to the provider. It sets the flow cookie. A flow answers one time | 400 as plain text | T |
| R36 | GET `/oauth/callback?code=&state=` | the provider's redirect | | 302 to the app's return URL with `#code=<provider code>` or `#error=<code>` | (in the fragment) `provider_error`, `invalid_token` | T |
| R37 | POST `/oauth/exchange` | none; bearer for `link` and `reauth` | `{code, clientVerifier, name?}`; for `reauth` of a user with TOTP also `{totp}` or `{recoveryCode}` (plan Task 33) | `sign_in`, `invite`: Session, or Pending. `link`: `{identity}`. `reauth`: `{provedAt, validUntil}` | `invalid_token`, `identity_not_linked`, `identity_in_use`, `user_disabled`, `forbidden`, `invalid_code` | T |
| R38 | DELETE `/identities/:id` | step | | 204 | `not_found`, `last_sign_in_method` | G |

### 12.7 Admin

An API token can call these routes only with the scope `admin`, and never a route that needs step-up. A route whose answer carries data (R39, R40, R41, R43, R48, R49, R51) also needs `read` (section 22, fix H).

| # | Method and path | Auth | Body | Answer | Errors | Limit |
|---|---|---|---|---|---|---|
| R39 | GET `/admin/users?after=&limit=&deleted=` | manager; superuser for `deleted=true` | | `{users: [{id, name, email, username, role, superuser, disabled, emailVerified, state, mfaEnrolled, lastSignInAt}], next}`. `state` is `invited`, `active`, `disabled` or `package` (a user that a package made with no password: a seed with `demo: true`, or `ctx.auth.users.ensure`; it signs in only through the route of a package, section 22b). Deleted users are left out; `deleted=true` lists only them, with `state` `deleted` (section 6a) | `forbidden` | G |
| R40 | POST `/admin/users` | manager | `{id, email, name?, username?, role, sendMail?}` | `{user, invite: {token, link, expiresAt}}` | `forbidden`, `conflict`, `invalid_email`, `invalid_username`, `invalid_role`, `seat_refused`, `seat_check_failed` (section 6b, kind `invite`) | M |
| R41 | POST `/admin/users/:id/invite` | manager | `{sendMail?, sendTo?}` | `{invite: {token, link, expiresAt}}`. The older invite token ends. It writes no `users` op and gives no seat, so the seat rule does not run (section 6b) | `forbidden`, `not_found`, `conflict` (the user is active) | M |
| R42 | DELETE `/admin/users/:id/invite` | manager | | 204. The user row stays | `forbidden`, `not_found` | G |
| R43 | PATCH `/admin/users/:id` | manager; superuser and step for `superuser` and `demoPackage` | `{name?, role?, disabled?, superuser?}`, or `{demoPackage}` alone (a package name or null) | `{user}` | `forbidden`, `not_found`, `invalid_role`, `last_superuser`, `demo_user_role` (a manager role, the first role or `superuser` for a user with the demo marker), `invalid_target` (`demoPackage` on a superuser, a manager or the first role), `seat_refused`, `seat_check_failed` (an enable, a role change or a superuser grant, section 6b) | G |
| R44 | DELETE `/admin/users/:id?transferTo=&dryRun=` | manager, step | `{options?}`; the body is optional (section 6c) | 200 `{reassigned, packages, dryRun}` | `forbidden`, `not_found`, `last_superuser`, `last_owner`, `invalid_request`, `transfer_target_invalid`, `conflict` (a reassign clash, with `detail`), `offboard_refused` (with `detail`), `offboard_failed`, `write_too_large` (lane mail-gaps, G226), `server_busy`, `offboard_unavailable` | G |
| R45 | POST `/admin/users/:id/password-reset` | manager, step | `{sendMail?, sendTo?}` | `{reset: {token, link, expiresAt}}` | `forbidden`, `not_found`, `conflict` (the user is invited), `demo_user_password` (the user has the demo marker) | M |
| R46 | POST `/admin/users/:id/mfa-reset` | manager, step | | 204. Each session of the target ends. A superuser target needs a superuser actor | `forbidden`, `not_found` | G |
| R47 | POST `/admin/users/:id/sign-out` | manager | | 204. Each session of the target ends | `forbidden`, `not_found` | G |
| R48 | GET `/admin/events?user=&event=&since=&until=&before=&limit=` | manager, or a role with an operator group (G16); a superuser reads each row | | `{events: [...], next}`. A manager gets the manager view (section 23). A role with an operator group gets the operator events of its groups | `forbidden`, `invalid_request` | G |
| R49 | GET `/admin/settings` | superuser | | `{requireMfa}` | `forbidden` | G |
| R50 | PATCH `/admin/settings` | superuser, step | `{requireMfa?}` | `{requireMfa}` | `forbidden` | G |
| R51 | GET `/admin/providers` | superuser | | `{providers: [{id, kind, name, issuer, clientId, scopes, enabled}]}`. No secret | `forbidden` | G |
| R52 | PUT `/admin/providers/:id?force=` | superuser, step | `{kind, name, issuer?, clientId, clientSecret?, apple?, scopes?, enabled}` | The provider, with no secret. For `oidc` the server reads the discovery document before it stores the row | `forbidden`, `provider_error`, `invalid_request` | G |
| R53 | DELETE `/admin/providers/:id?force=` | superuser, step | | 204. The identities of the provider are deleted. When the provider is the only sign-in method of a user (no password and no identity of another provider), the request needs `force=true`; such a user keeps the account, gets `lost_method_at`, and gets a password by the mail reset (the ruling after Task 32) | `forbidden`, `not_found`, `last_sign_in_method` (with the count of such users) | G |
| R57 | DELETE `/me?dryRun=` | step; no impersonation session, no API token | `{options?}`; the body is optional (section 6c) | 200 `{reassigned, packages, dryRun}`. Keep mode only | `not_allowed`, `reauth_required`, `session_ended`, `invalid_request` (also `transferTo`), `last_owner`, `last_superuser`, `offboard_refused` (with `detail`), `offboard_failed`, `write_too_large` (lane mail-gaps, G226), `server_busy`, `offboard_unavailable` | G |

There are 54 routes: R1 to R53 and R57. R54 to R56 are routes of later specs (the DAV spec and the remote CLI spec).

**The user of a write of R40 to R47** (plan small-fixes-6, Task 3). Each of these routes writes as a system write (full authority, no rule), and the write carries the signed-in caller of the route: the user of its session or of its API token, with the session values `kind` and `mfa`. The caller comes from the session of the route, never from the body. An `after` hook of the write gets this user as `user` (`authority` stays `full`, `origin` stays `server`), the audit rows record the kind `user` with its id, and a seat check with no cause names it. The CLI and each other path have no caller: `user` is null and the audit kind is `cli` or `system`.

## 13. Passwords

- **Hash (D15).** Argon2id, version 0x13: 19 MiB of memory (`m=19456`), 2 iterations, 1 lane, a salt of 16 random bytes, an output of 32 bytes. The stored value is the PHC text. The three parameters are settings. OWASP's Password Storage Cheat Sheet names this set as one of its minimum sets.
- **Before the hash,** the server makes the password NFKC. It does not change the case and removes nothing.
- **A semaphore** lets 2 hashes run at a time (`auth.hashConcurrency`), on blocking threads. At most 32 requests wait for it. The next request gets 503 `busy` with `retryAfter: 2`. A recovery code uses the same hash and the same queue (section 18). So hashing uses at most 38 MiB at the defaults. The smallest server has 512 MiB as the goal, and up to 1 GB is acceptable (Q8).
- **The memory of a hash slot is kept and used again** (the measurement of plan Task 37). Each hash slot has its own memory, which the next hash of the slot uses again (`hash_password_into_with_memory`); the server erases it after each hash. A hash with larger imported parameters grows its slot to them (at most 2 times). Reason: a hash that took new memory on each blocking thread left its 19 MiB in the allocator of that thread, and 40 sign-ins at once (6 rounds) took the server from 146 MiB to 1.15 GiB on brokkr.
- **A call keeps its place until its hash ends** (review of Task 8, item 1). When a caller goes away (a client closes its connection), its hash still runs on the blocking thread, and its place in the queue and its hash slot stay taken until the hash ends. Else a client could start more hashes than the semaphore allows.
- **A fair share of the queue** (review of Task 8, item 6). At most 2 calls for one sign-in name and at most 4 calls from one client address are in the queue (running or waiting) at a time. The next call gets 429 `rate_limited` with `retryAfter: 2`, at once. The class A counters are checked before a call takes its place.
- **Before the queue,** a password of more than 256 bytes (of the input, before NFKC) is refused with `invalid_request`, and no hash runs (review of Task 8, item 4).
- **An imported hash (`passwordHash`)** has each parameter at or above its setting and at most 2 times its setting, and never above the largest value of the settings (review of Task 8, item 3). Thus an import cannot make each sign-in of its user cost much more than the settings.
- **Rehash.** After a correct password, when the parameters of the stored text are not the current settings, the server hashes the password again and stores it.
- **Rules.** At least 12 characters (`auth.passwordMinLength`; a value below 8 is refused at start). At most 256 bytes. No composition rule and no forced rotation. A password is refused when its lower case (of the NFKC form) is in the embedded list of common passwords, or equals the user's email, username or name. The server calls no external service.
- **The common list (ruling after Task 8; the owner can veto).** The 100 000 most common passwords of SecLists (`Pwdb_top-100000.txt`), and each entry of 12 or more characters of its top million (`Pwdb_top-1000000.txt`): about 124 000 entries in the normal form, compressed with zlib in the binary (about 400 KB). The check applies at each minimum length. Reason: of the 10 000 most common passwords, only 10 have 12 or more characters, so that list did almost nothing at the default minimum; and `Password1234!` is in no list of 100 000 entries of SecLists, only in the top million. `crates/ferrobase-auth/NOTICE` has the source, the version and the licence (MIT). A server whose embedded list does not load does not start.
- **No pepper.** The master key is not necessary for a sign-in with a password.
- **A password change (R12)** needs step-up. It ends each other session of the user and each pending step. API tokens stay (Q11). The user gets a notice mail.

## 14. Enumeration and limits

### 14.1 One answer for each case (D16)

- **Sign-in (R2).** An unknown name, a user with no password and a wrong password give `invalid_credentials`. A disabled user with a wrong password also gives `invalid_credentials`. A disabled user with the correct password gives `user_disabled` (N12).
- **The same time.** For an unknown name and for a user with no password, the server verifies the password against a fixed dummy hash that it makes at start with the current parameters. Each sign-in thus runs one Argon2id check.
- **R13 and R22** send their answer before the server reads the user. The lookup, the row write and the mail run in a task after the answer. R22 makes `otpId` before the answer. Each request stores a row with that id (review 27, item 1): for an address that gets no code (unknown, disabled, invited, or past the mail limit) the row has no user and a random hash that no code matches, and no mail goes. So R23 does the same work for each address: one read of the row, its class A name counted in the map of known or of unknown names as R2 counts it, and one write that checks and counts. A wrong code writes the same failure event for each row (the ruling after Task 28; section 23). The task of R22 runs on the blocking pool, outside the mail queue; only a mail of a code enters the queue (the ruling after Task 28; review 28, item 1). So a flood of R22 for addresses of no user takes no place in the queue, and class M (the client address and the target address) bounds the mails of one client: past a limit, a known address gets no code and no mail job. At most 32 tasks of R22 run at one time (`mail::OTP_LOOKUPS`), and at most 4 of one client limit key (`mail::OTP_LOOKUPS_PER_CLIENT`; the ruling after Task 29). Over a bound, the request gets the same answer and no task: no row and no mail. Its `otpId` then has no row, and R23 for it answers `invalid_code`, as for an unknown id. The share of a client keeps a flood of one client from the tasks of the others; a flood from many clients can still take each place for a time (an accepted risk, as class M). A refusal over a bound writes one log line for each window of the throttle; that line gives the count of the refusals of the window before it, and the other refusals are only counted (review 30, item 4).
- **R17** answers 202 also when the new address belongs to another user. The mail to that address then says that an account exists.
- **R19, R20 and R21** say whether a token is valid. These are the only routes that do (D16).
- The admin routes say `conflict` for a name that is in use. Their callers are managers, who can list the users.
- A row id is a ULID and shows its creation time. Each signed-in user can read the id and the name of each user (section 5.1).

### 14.2 Limits (D17)

All counters are in memory, in sliding windows. A restart forgets them. There is no hard lock. The two counters of the second factor are the exceptions: they are in `_totp`, so a restart keeps them (review 25, items 1 and 2; the bullets below).

| Class | Counts | Limit | Then |
|---|---|---|---|
| A (credentials: R2, R8, R23) | Failures only, by account name and by client address. An unknown name counts under the keyed hash of its normal form | 10 for an account and 30 for an address in 15 minutes | 429, `retryAfter` to the end of the window |
| M (mail: R13, R15, R17, R22, R40, R41, R45) | Each request, by target address; and each request by client address | 3 for an address in 1 hour; 30 for a client address in 15 minutes | For R13 and R22: the normal answer and no mail (the limit must not show whether the address exists). For the others: 429 |
| T (opaque tokens: R3, R14, R16, R18, R19, R20, R34 to R37; a `codes.redeem` in a route call) | Failures only, by client address. In a route call, each `codes.redeem` checks class T first, and only a wrong code of an email-proof code counts (decision D9 of section 22b) | 30 in 15 minutes | 429; the server call throws `rate_limited` |
| K (package sessions, section 22b) | (1) Each start, each ensure and each proof-code mail, by client address. (2) Each proof-code mail, by the normal form of its email. (3) Each start with an email proof, by the target user, counted when the start writes its row. A demo start (no proof) does not count by the target; the demo ceiling counts the demo starts of one package and one target in 60 minutes | (1) 30 in 15 minutes (`auth.throttle.packageSessions`). (2) 5 in `auth.throttle.windowMinutes` (`auth.throttle.packageCodesPerEmail`). (3) 10 in 15 minutes (the constant `PACKAGE_STARTS_PER_TARGET`). The demo ceiling: 600 in 60 minutes (the constant `DEMO_STARTS_PER_HOUR`) | The server call throws `rate_limited`. Over a mail limit, no mail goes |
| P (second factor: R24, R25, R26) | Wrong codes of one pending step (`_pending.tries`), or of one enrolment of R26 with a bearer (`_totp.tries`) | 5 | The step or the enrolment ends (`pending_expired`). The user starts again at the first factor, where class A counts |
| Second factor of a user (R24, R8) | Wrong second-factor codes (TOTP or recovery), by user, in `_totp.tries`; the window starts at the first wrong code | The account limit of class A in its window (10 in 15 minutes) | R2 for that user and each check of a second factor of that user answer 429 with `retryAfter` until the window ends |
| S (setup: R21) | Wrong tokens, by client address | 5 | The route answers 429 to that address for 10 minutes |
| G (each route; `ctx.auth.events`) | Each request, by client address. Each call of `ctx.auth.events` of server code, by the user id of the caller (server code can have no client address) | 600 in 5 minutes | 429; the server call throws `rate_limited` |

- A correct sign-in does not clear the address counter. It clears the account counter.
- **The wrong second-factor codes of a user are counted in the database (review 25, item 1; the owner can veto).** Reason: each R2 with the correct password opens a new pending step with 5 new tries, and a correct password clears the class A account counter. So a holder of the password would get an unbounded number of TOTP guesses. The count is in `_totp.tries` of the complete enrolment, and a correct password never clears it. Over the limit, R2 for that user answers as class A does, before the password hash, and a pending step that is still open takes no code (the check of a second factor reads the count first, in its write transaction). Only a correct second factor clears the count; else it ends with its window. The limit is 10 wrong codes in 15 minutes: 960 guesses a day, and each guess matches one of 3 codes (the steps −1, 0, +1), so a holder of the password guesses a TOTP code with a chance of about 0.3 % a day (review 26, item 4). While the count is at the limit, a TOTP code is not checked, but a right recovery code is, and it clears the count (review 26, item 3): its Argon2id hash bounds the guesses of 50 bits, and it is the owner's way out. A wrong recovery code while the count is at the limit answers as the limit, and still counts: in the step's `tries` on R24 (the 5th ends the step) and in class A on R8 (review 27, item 3), so the lock bounds the recovery-code guesses too. R2 then answers in the form of a class A limit, so the answer does not show that the user has TOTP.
- **While the count is at the limit, R2 stays refused for each password (the ruling after Task 27; the owner can veto).** R2 does not check the password, so a locked R2 never shows whether a password is right. A recovery code then works only in a pending step that is still open, or in R8 of a live session. A locked user with neither has these ways out: the mail password reset (R13, R14), which sets a new password and ends each session and pending step, so a thief who has the old password stops guessing; the user then signs in with the new password when the window ends (at most 15 minutes after the first wrong code). R14 does not clear the count. A manager's R46 and the CLI's `ferrobase auth reset-mfa --user` delete the enrolment and its count at once (section 19.4).
- **The wrong codes of R26 with a bearer are in `_totp.tries` (review 25, item 2).** The count is read before the match, and the match and the count are one write transaction, so the 5th wrong code ends the enrolment also across a restart and for requests at once. R25 and R26 with a bearer need step-up. R26 with a pending step does the same with `_pending.tries` (the ruling after Task 26): the read of the step, the match and the count are one write transaction, so requests at once test at most 5 codes of one step.
- Each map holds at most 100 000 keys. When a map is full, it drops the keys whose window is the oldest.
- **The failures of unknown names have their own map (review of Task 7, item 4).** Class A counts a name that belongs to no user in a second map, with the same limit. Reason: an attacker can send any number of junk names. In one shared map, 100 000 junk names would drop the counter of a known name, and the attack on that account could start again at 0. In their own map, junk names can drop only the counters of other unknown names, which protect no account.
- **Class M keeps one map for each target address (accepted risk; ruling after Task 8; the owner can veto).** Class M counts a mail request by its target address before the server reads the user: R13 and R22 send their answer before the lookup (section 14.1), so at the count the server cannot tell an address of a user from an address of nobody, and cannot put the two in separate maps as class A does. The risk: 100 000 requests to junk addresses drop the counter of a real address, and then 3 more mails an hour can go to it. The mails go only to the owner of the address, they hold no secret that the attacker gets, and the client-address counter of class M (30 in 15 minutes) and class G still bound the requests of one client.
- The hash queue (section 13) is the global limit for password checks.
- **`ferrobase test-server` holds the throttles by default (plan test-e2e, Task 5c).** One test worker is one client address, and a long suite of it passes the limits of one address (31 mails of class M in 15 minutes, 600 requests of class G in 5 minutes). So a test server starts with each class of this table but the database counters of the second factor held: each request passes and nothing counts (classes A, M, T, P, S, G, and R of server routes). Class L of the package listeners still counts. `--set test.throttles=on` (a key of test-server only; `serve` and `dev` refuse it as an unknown key) counts them as `serve` does, and `/_test/reset {"throttles": true}` counts them in the new database only (a later reset without the key goes back to the value of the start). Each mail that auth does not send and that no error reports is listed in `/_test/mail` as `dropped` (`{to, kind, reason}`; `to` is the address, null only when there is none) and counted in `/_test/stats` (`droppedMails`), so a test never waits for a mail that will not come. The reasons: `throttled` (class M stops it), `unknown_target` (R13 or R22 for an address that no user can take, a request that names no valid address, R15 of a user with no address, R41 or R45 with `sendMail` and no `sendTo` for a user with no address), `queue_full` (the mail queue is full), `lookup_bound` (R22 gets no task: the bound of the lookups), `render_failed` (the templates do not render it) and `failed` (the lookup of R13 or R22 after the answer fails: a storage error or a failure of the random source). Out of scope: a notice that no request asks for (the impersonation notice, the password-changed notice), and a mail dropped at shutdown. The answers of the routes do not change. `serve` and `dev` keep no such list.
- Class A slows a sign-in to a victim's account. It does not lock the account: the limit ends with the window.

## 15. Mail flows

### 15.1 The `Mailer`

```rust
pub struct Mail { pub to: String, pub kind: MailKind, pub subject: String, pub text: String, pub link: Option<String> }
pub trait Mailer: Send + Sync { fn send(&self, mail: Mail) -> Result<(), MailError>; }
```

- 1c has one implementation, the capture mailer (D1). It keeps the last 100 mails in memory, for tests in the process. It also adds each mail as one JSON line to `<data>/captured-mail.jsonl` (mode 0600), for the e2e tests and for an operator. At start the server logs a warning: mail is captured, not sent.
- The texts are plain English text in the binary. Templates come with part 1e.
- A mail that fails is a log line and no error for the caller: the flow's answer was sent already, or holds the link. The log line is one warning with the kind of the mail, and no address, link or text (the ruling after Task 22; the test `a_failed_mail_is_one_warning` uses a test mailer that refuses each mail). The failure also writes the event `mail.failed`, with the kind (review 22, item 4).
- **The mail queue (review 22, item 4).** A mail goes after the commit of its flow. Each mail, and the lookup of R13, waits in one queue (the lookup of R22 runs outside it, section 14.1) for one of 2 worker threads (`mail::MAIL_WORKERS`); each worker sends one mail at a time. At most 100 jobs wait (`mail::MAIL_QUEUE`). A job over the cap is dropped: a warning and the event `mail.dropped`, with the kind and no address. So a mailer that hangs holds 2 threads, never more. At shutdown (`serve` stops, or the service is dropped), each job that still waits is dropped with one warning line ("a mail was dropped at shutdown") and no event; a job after it is dropped too. The CLI's direct path waits for its mails before it closes. These are fixed values, not settings.
- No mail text and no link goes to Sentry or to the log database.

### 15.2 Links

- The app sets a URL template for each kind (`auth.urls.*`, section 24). A template is a URL with `{token}`, and `{token}` must be after `#`. Example: `https://app.example.com/reset#token={token}`.
- A template for a mail must have the origin of the public URL. The return templates of the provider flow can also be a private-use scheme of the native app, which must contain a period (RFC 8252, sections 7.1 and 8.4), for example `com.example.app:/oauth#code={token}`.
- The start fails when a template breaks a rule.
- With no template, a mail holds the bare token and no link, and an admin answer has `link: null`. The answer to an admin always has `token`.
- A link opens the app's page. The page reads the fragment and calls the confirm route. The fragment does not reach a server log or a `Referer` header.
- **The hand-off to the native app (G48).** A self-hosted server cannot put a link of the app scheme into a mail template: a mail template must have the origin of the public URL. With `auth.app.scheme` and `auth.app.link` set (rows 49 and 50 of 24.3), each mail link and the setup line is `<public origin>/api/auth/open/<page>#token=<token>`, with or without a template of the kind. The pages are `reset`, `verify`, `email-change`, `invite` and `setup`. The owner's decision: the mail keeps an https link; the token is never in a scheme link of a mail.
- `GET /api/auth/open/<page>` (and `HEAD`) is a fixed HTML page. It is 404 `not_found` when the hand-off is off or the page is unknown. Its headers are `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, and a policy that allows only the hash of its one inline script and of its one inline style (`default-src 'none'`, `base-uri 'none'`, `form-action 'none'`, `frame-ancestors 'none'`). HTML attributes hold the data, escaped: the app URL of the page (`auth.app.link` with `{page}`, and `{server}` as the public origin in query encoding), the token prefix of the kind, and the template of the kind (or empty).
- The script of the page takes only `#token=<prefix>[A-Za-z0-9_-]{1,128}`. Then it sets "Open in the app" to `<app URL>#token=<token>` and, when the kind has a template, "Continue in the browser" to the template with the token. Else it shows "This link is not valid" and no button. Only a press of the user opens a link: no automatic move, no timer. The server never reads the token, and the origin in the app URL comes from the public URL, never from the `Host` header.
- **`{page}` is a fixed key, not a path (ruling 2026-12-22).** Its value is one of the five page names above, never a route of the app. The link handler of the app maps each key to its own route (for example `reset` to `/auth/reset-password`, `email-change` to `/auth/confirm-email`) and ignores a key that it does not know. The README has an example handler.

### 15.3 The tokens (D18)

| Kind | Life | Made by | Use |
|---|---|---|---|
| `reset` | 30 minutes | R13, R45 | R14 |
| `verify` | 24 hours | R15 | R16 |
| `email_change` | 30 minutes | R17 | R18 |
| `invite` | 7 days | R40, R41, `create-user --invite` | R19 (read), R20, R37 |

- A new token of a kind for a user replaces the older one (the unique index `(user, kind)`).
- A use deletes the row in the same transaction as the change. A second use is `invalid_token`.
- `sent_to` records the address that got the mail.
- **A change of trust ends each open mail token (review 22, item 1; review 23, item 1).** Each event that changes the trust in an account deletes each open mail token of the user (reset, verify, email change, invite), and the user's live OTP code (section 17; the ruling after Task 27), in the transaction of the change. The full list:
  1. a password change (R12);
  2. a reset (R14);
  3. the CLI's `set-password`;
  4. a disable (a trigger, so each path, raw SQL too);
  5. a sign-out everywhere by the user (R5);
  6. an end of the user's sessions by a manager (R47) or by the CLI (`end-sessions`);
  7. an end of one session by its owner (R10);
  8. a role change (R43 and the CLI's `set-role`);
  9. a superuser removal (R43 and the CLI's `set-superuser --off`);
  10. a manager's reset link (R45, which then makes its own token: an admin act for a user who may have lost the account; review 23, item 0);
  11. an email change (R18);
  12. the MFA reset (R46 and `reset-mfa`, from plan Task 26);
  13. a forced R53, `provider.remove` or provider disable or new issuer (R52, `provider.set`), for each user whose only sign-in method it ends (section 20.2; review 33, item 4): the user's sessions end too.

  A disable (item 4) also revokes each API token of the user (review 28, item 2; section 22), so a re-enable does not bring them back.

  So an email change that a thief started does not outlive the owner's reset or an admin's act. A sign-out of one session by R4, a rename and a grant of `superuser` are not on the list.

### 15.4 Effects

**Password reset (R13, R14).**

- R13 makes a token only for a user who exists, is not disabled, and has accepted the invite.
- R14 sets the password. It ends each session of the user and each pending step. It keeps the TOTP enrolment, the recovery codes and the API tokens. It does not sign the user in. The user gets a notice mail.
- A disable deletes the reset token (section 15.3). R14 also refuses a user who is disabled now (a disable that came after R14 read the token) with `user_disabled`. The check runs inside the write transaction, before any write: the password does not change, and the token stays unused (the ruling after Task 22).
- R14 compares the `sent_to` of a token of R13 with the user's address now, as R16 does: after an email change, a reset token of the old address is `invalid_token` (review 22, item 2). A token of R45 is not compared: its `sendTo` can be another address by design, and R18 deletes it.
- A manager can make a reset link for a user below the own role (section 6) (R45), with step-up. A superuser target needs a superuser actor. The event `password.reset_link` records the actor. `sendTo` sends the mail to another address than the user's.
- R45 refuses an invited user (no password and no provider identity) with `conflict`, inside its write transaction. Only R20 makes an invited user active through a route, so R14 can never make one active (the ruling after Task 22). The CLI's `set-password` on an invited user is an admin act: it sets the password, so the user becomes active with no R20, and it deletes the invite token (the ruling after Task 23; section 26.3).

**Email verification (R15, R16).** R15 sends a token to the user's address. R16 sets `email_verified`. Sign-in does not require a verified address. See question 5 for the state after an invite.

**Email change (R17, R18).**

- R17 needs step-up. It stores the new address in the token row, sends the link to the new address, and sends a notice to the old address at once. For an address that another account has, R17 does the same work as for a free one: it makes the token in a savepoint and rolls the savepoint back, so the time of the answer does not tell which addresses are taken (review 22, item 5).
- R18 sets `_credentials.email` and `users.email` and sets `email_verified`. When the address was taken in the meantime, the answer is `invalid_token`. The sessions stay. R18 refuses a disabled user with `user_disabled`, inside its transaction before any write. It deletes each other open mail token of the user, and sends a notice to the old address that the change is done (`EmailChanged`; review 22, items 1 and 8).
- Until R18, the old address stays the sign-in name and the target of each mail.

## 16. Invites and first-run setup

### 16.1 Invites (D19)

- There is no open sign-up. A manager makes a user with R40. The body has the user id, which the client makes (`newId()`), so that the app can write rows that point to the user in the same moment.
- R40 makes the `users` row at once, with the role, and a `_credentials` row with no password. The role must be one that the manager can give (section 6). The answer holds the invite token and the link. `sendMail: true` also sends the mail.
- A user who has not accepted cannot sign in: there is no password and no provider identity. "Invited" is a user with no password, no provider identity and no `lost_method_at` (the ruling after Task 32: a user whose only provider a forced R53 removed is not invited, so R13 and R45 reach the user).
- R19 lets the app's accept page show the address and the methods. R20 sets the name and the password, deletes the token, and signs the user in. It sets `email_verified` only when the invite was sent by mail to the user's own address (`sendMail: true` and no `sendTo`); see question 5. The MFA policy applies (section 19): with "require MFA", R20 answers a pending step for enrolment.
- An invite can be accepted with a provider in place of a password (section 20). Such a user has no password until the user sets one with R12.
- R41 makes a new token and ends the old one. `sendTo` sends the mail to another address and does not change the user's address. R42 ends the token; the user row stays, and a manager can delete it with R44.
- A deleted user never comes back (section 6a). The delete removes each invite token of the user. The row stays in the state "deleted", so R40 with its id is `conflict`; the address can be invited again with a new id.

### 16.2 First-run setup (D20)

- At each start, while no user has `superuser` true, the server makes a new setup token and writes it to stderr directly, not through the logger, so it is not in Sentry and not in the log database. It writes the link of `auth.urls.setup` when the app set that template, else the bare token.
- **`ferrobase test-server` only (owner answer, 2026-12-22; plan test-e2e, ruling 5).** test-server writes no setup line to stderr. It puts the bare token (also when `auth.urls.setup` is set) in its ready line on stdout, as `setupToken`, and in the answer of `/_test/reset` for the new database. Its stdout is the pipe of the test that started it, and `/_test/reset` is behind the control guard; the token is the token of a temporary database that test-server makes and removes. `serve` and `dev` are unchanged: stderr only.
- **The control token of `ferrobase test-server` (plan test-e2e, the Task 5 review; test-server only).** At each start test-server makes one control token of 32 bytes of the OS random source, the same across resets. It is only in the ready line on stdout, as `controlToken`: never in the log, never in the answer of `/_test/reset`. Each `/_test` request (the control routes and `/_test/reset`) sends it in the header `x-ferrobase-control`; the guard compares it in constant time, and a request with no token or another token gets the 403 `forbidden` of the other guard checks (a loopback peer, the server's own `Host`, JSON). So another local process of the same user, which cannot read that stdout, cannot take the setup token from a reset answer or use the other control routes. `serve` and `dev` have no `/_test` route and no control token.
- R1 has `setupRequired: true` in this state.
- R21 with the token makes the first user: `superuser` true, the role `auth.firstRole`, the password from the body. The write checks "no superuser exists" inside its transaction, so two requests cannot both pass. The user is signed in.
- 5 wrong tokens from one client address lock R21 for that address for 10 minutes (class S; the address of section 4, /32 or /64 for IPv6). The check comes before the compare, so a locked address tests no token. After the first superuser, R21 answers `not_found` and the server makes no setup token.
- The risk stays: a person who reads the server's stderr before the owner can take the server.
- **The lock is per address (owner ruling, 2026-12-22; it replaces the accepted risk of the review of Task 21, item 4).** A lock for the server as a whole let any person who can reach R21 keep it closed with 5 wrong tokens every 10 minutes. The token has 128 random bits, so a global count added no protection. A person with many addresses gets 5 tries for each address in 10 minutes. An operator behind the same address as an attacker (or behind a proxy that is not in `http.trustedProxy`, where each client has the proxy's address) uses the CLI path (section 16.3): `ferrobase auth create-user --superuser` makes the first superuser with no setup token and no route, also while the server runs.

### 16.3 The CLI path (D20)

`ferrobase auth create-user --superuser` makes the first owner with no setup token (section 26), also while the server runs. It reads the password from stdin, never from an argument. It is also the recovery path when the only superuser lost the password and the second factor (with `set-password` and `reset-mfa`). On a stopped server it does not run the seat rule of the app, and prints `seat rule not checked: server not running` when the app has one (section 6b).

## 17. Email OTP (D21)

- OTP is a sign-in method in the place of the password. It is off by default (`auth.otp.enabled`). With it off, R22 and R23 answer `not_found`, and R1 has `otp: false`.
- R22: for a user who exists, is not disabled and has accepted the invite, the server stores a code and sends it. The code has 6 random digits and lives 10 minutes (`auth.otp.minutes`). A user has one live code: a new request replaces the old row.
- The code is stored as HMAC-SHA-256 with the code key over the `otpId` and the code.
- R23 needs `otpId` and the code. A wrong code raises `tries`; 5 wrong codes delete the row. A correct code deletes the row and signs the user in; a correct code of a user who is disabled now gives `user_disabled` and leaves the row, so the code is not used (review 27, item 5). An unknown `otpId` gives the same `invalid_code`, and class A counts it by client address. A wrong code of a row also counts by the row's class A name (section 14.1), and a wrong code of a user's row writes `sign_in.failed` in the same transaction.
- A user with a TOTP enrolment still needs TOTP: R23 then answers a pending step. OTP is never a second factor (D21).
- A sign-in by OTP sets `email_verified`: the code proved the address.
- R8 with `{otpId, code}` (section 19.3) takes a code only of the caller's own row, and only for a user with no password while OTP is on; else it is `invalid_code`, and the code is not checked, so it stays for a sign-in (Task 27). For a user with TOTP, R8 with no second factor is `invalid_code` before the code is checked, so the code stays too (review 27, item 4); the OTP code and the second factor are checked in one write.
- The read of the row, the match and the count of a wrong code are one write transaction, so requests at once test at most 5 codes of one row (as R26, the ruling after Task 26).
- OTP makes no user. A function for a package to "find or create a user for a proved address" waits for sub-project 3.

## 18. TOTP and recovery codes (D22)

- **The algorithm.** RFC 6238 with HMAC-SHA-1, 6 digits and a step of 30 seconds. The secret has 160 random bits. It is shown one time as base32 and as an `otpauth://totp/<issuer>:<name>?secret=…&issuer=…&algorithm=SHA1&digits=6&period=30` URL. `auth.issuerName` gives the issuer (the default is the host of the public URL).
- **Storage.** The secret is encrypted at rest (section 10).
- **The window.** The server accepts the code of the current step, of one step before and of one step after.
- **One use.** `_totp.last_step` holds the step of the last accepted code. A code whose step is at or below it is refused. The update of `last_step` and the check are one statement on the writer, so two requests with one code cannot both pass.
- **Enrolment.** R25 makes a secret and keeps it in the pending row, or in a `_totp` row with `confirmed_at` null. R26 with one correct code completes the enrolment and gives the recovery codes. A user has one enrolment. R25 for a user with a complete enrolment is `already_enrolled`. A `_totp` row that is not complete ends at its `expires_at`, `auth.mfa.enrolMinutes` (15 minutes) after R25, as a pending step `mfa_enrol` does; the hourly trim deletes it.
- **Recovery codes.** 10 codes. Each has an index digit (0 to 9) and 10 random characters of Crockford base 32 (50 bits). It is shown one time, as `N-XXXXX-XXXXX`. A code works one time, in the place of a TOTP code. R28 makes a new set and deletes the old one.
- **Storage of a recovery code (the owner's answer; ASVS 6.5.2).** Each code is stored as an Argon2id hash of its 10 characters, with its own salt of 16 bytes and the parameters of section 13. The index is stored in clear and is not secret: it selects the one row to check, so a check runs one hash and not ten. An index with no row, and a used row, run the dummy hash, so the time and the answer are the same. A check goes through the hash queue. The input is made upper case, and `-` and spaces are removed.
- Making a set runs 10 hashes through the queue (about 0.3 s at the defaults). It happens at an enrolment and at R28 only.
- Each use of a recovery code writes the event `mfa.recovery_used` and sends a notice mail to the user.
- A completed enrolment in a live session sets that session's `mfa_at`. The session's sockets close with 4004, because `session.mfa` changed (section 22a).

## 19. The MFA policy (D23)

### 19.1 The pending step

- After a correct first factor (R2, R20, R21, R23, R37), the server decides (R21: review 25, item 3):
  1. the user has a TOTP enrolment: a pending step with the purpose `mfa_verify` (5 minutes);
  2. else the org setting `requireMfa` is on: a pending step with the purpose `mfa_enrol` (15 minutes);
  3. else: a session.
- A pending step is a row of `_pending`, not a session. Its token is accepted only by R24, R25 and R26, and only for its purpose. No other route and no `hello` takes it.
- 5 wrong codes end the step (class P). A sign-out everywhere, a password change and a disable end each pending step of the user.
- R24 or R26 makes the session, with `mfa_at` set.
- No sign-in path skips rule 1: not OTP, not a provider, not an invite, not for a superuser. Only R8 of an existing session, the CLI command `auth token` and impersonation make a session or a proof in another way, and each is in this spec.

### 19.2 "Require MFA"

- `requireMfa` is an org setting in `_settings` (the default is false). A superuser sets it with R50, with step-up.
- With it on, a user with no enrolment must enrol at the next sign-in (rule 2), and R27 is refused with `mfa_required`.
- A session that exists when the setting goes on stays. Its `session.mfa` stays false, so a rule can refuse it.
- A superuser who has an enrolment always passes rule 1. The setting has no exception for a role or a method.

### 19.3 Step-up

- `_sessions.proved_at` is the time of the last full proof. A sign-in sets it. R8 and a `reauth` provider flow set it again.
- A `step` route requires `0 <= now - proved_at <= 10 minutes` (`auth.stepUpMinutes`). Else it answers `reauth_required`, and the app asks the user to prove again. A proof "in the future" (the clock went back after it) is no proof (review of Task 10, item 5).
- For a user with a complete TOTP enrolment, each `step` route also requires that the last proof had the second factor: `mfa_at >= proved_at` (review 26, item 1). A completed enrolment (R26) sets `proved_at` of each other live session of the user to 0, so a session that proved only the password before the enrolment proves again with both factors.
- A proof in R8 is the user's first factor: the password; or, for a user with no password, an OTP code (when OTP is on). A `reauth` provider flow (R34, R37) is a proof of each user with a linked identity, also of a user with a password (review 33, item 3: a provider sign-in gives a fresh proof anyway, so a refusal bounds nothing). When TOTP is enrolled, R8 also needs a TOTP code or a recovery code. A failure counts in class A.
- The `step` routes: R12, R17, R25 and R26 (with a bearer; R26: review 25, item 2), R27, R28, R30, R33, R34 (purpose `link`), R38, R43 (the fields `superuser` and `demoPackage`: `StepUp::Fields`, decision D6 of section 22b), R44, R45, R46, R50, R52, R53.
- An API token and an impersonation session have no `proved_at` and never pass.
- A package session never passes (section 22b). Its `proved_at` is 0. The guard refuses each `step` route to it with `not_allowed` before the body, and `require_step_up` and `reauth` refuse each kind that is not `user` too.

### 19.4 A lost second factor

- A manager removes the enrolment of a user below the own role (section 6) with R46, with step-up. The TOTP row and the recovery codes are deleted, each session of the target ends, the event `mfa.reset` records the actor, and the target gets a notice mail. The target enrols again at the next sign-in when the policy requires it.
- A superuser can reset the MFA of another superuser with R46 (the owner's second answer; it replaces the CLI-only rule of D23 for this one operation). It needs step-up, it writes the event `mfa.reset` with the actor, and it sends the notice mail to the target. A manager who is not a superuser gets `forbidden` for a superuser target. No user resets the own MFA with R46: R27 is the route for that.
- `ferrobase auth reset-mfa --user` does the same with the actor `cli`, for each target. It is the path when no superuser can sign in.
- There is no "trust this device".

## 20. Provider sign-in: OIDC and GitHub (D24, D25)

This is the last stage of 1c.

### 20.1 Providers

- A provider is a row of `_oauth_providers`. A superuser sets it with R52 or with `ferrobase auth provider set`.
- The client secret has two sources. (1) The variable `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET`, from the process env or the `.env` file: it wins, and it is not stored. (2) The body of R52, or stdin or `--client-secret-file` of the CLI: it is stored encrypted at rest (D13). A client secret never comes from `package.json` and never from a command-line argument.
- **`oidc`:** one generic client with discovery, for each provider that has an issuer URL. The first providers are Google (`https://accounts.google.com`), Microsoft and Apple (`https://appleid.apple.com`).
- **Microsoft:** the issuer must name one tenant: `https://login.microsoftonline.com/<tenant id>/v2.0`. The `common` endpoints give an issuer with a placeholder, which the exact check refuses. R52 and `provider.set` also refuse an issuer of `common`, `organizations` or `consumers` with `invalid_request` before any request (plan Task 32).
- **The rows (plan Task 32).** A new row needs a secret from one source (the variable, the request); a change with no `clientSecret` keeps the stored secret, and a change with no `enabled`, `scopes` or `apple` keeps the stored value (a new secret does not turn a provider on again; review 32, item 1). The default scopes are `openid` for `oidc` (which must have `openid`) and none for `github`. For `oidc`, the metadata must name one of the four algorithms of section 20.3, and an issuer that the client may not reach (plain HTTP) is `invalid_request` before any request. A change of a row, R53 and `provider.remove` delete the open flows of the provider; R35 to R37 refuse a flow whose provider is disabled or gone (review 32, item 2). R1 and R19 list the enabled providers.
- **Apple:** the client secret is a JWT that the server signs with ES256 from the team's key (the row's `apple` field holds the team id and the key id; the key is the encrypted secret). The secret lives 1 hour. The scope is `openid` only, so Apple sends the code in the query and not in a cross-site POST. Details of plan Task 34: the key is the PEM text of Apple's `.p8` file (PKCS #8, EC P-256); in a `.env` file it is on one line with `\n` escapes. `provider.set` and R52 refuse (`invalid_request`) a row with `apple` and a scope other than `openid` (also after a change that keeps the stored `apple`), and a given key that does not sign. The JWT is signed at each flow on the server's clock (`iat`; `exp` 3600 s later).
- **`github`:** a plain OAuth2 provider. GitHub has no OIDC for user sign-in. The endpoints are fixed in the code: `https://github.com/login/oauth/authorize`, `https://github.com/login/oauth/access_token` and `https://api.github.com/user`. The issuer is the constant `https://github.com`. The subject is the numeric `id` of the user-info answer, as decimal text; never `login`, which a person can change. The server asks for no scope. It uses the access token for this one call and stores it nowhere. Details of plan Task 34: the request to GitHub has PKCE (S256) and `state`, and no `nonce`; the token request sends the client id and secret in the form; GitHub answers a refusal with 200 and `error`, which is `provider_error`; the user-info call sends `User-Agent: ferrobase` (GitHub refuses a request with none); an `id` that is absent, text, or not a positive integer is `provider_error`. No email of the answer is read.

### 20.2 The linking rule

- An identity is the pair (issuer, subject). The server links by this pair only (D25). No email claim, of any provider, ever finds or links a user. A provider sign-in never makes a user.
- A user gets a link in two ways: a signed-in user adds it (purpose `link`, with step-up), or an invited person accepts the invite with the provider (purpose `invite`).
- A sign-in with an identity that has no link is `identity_not_linked`.
- R38 removes a link, with step-up. It is refused with `last_sign_in_method` when the user then has no password and no other working link. A link works when its provider is enabled (review 33, item 2: a link of a disabled provider signs nobody in) and the link's issuer is the provider's issuer (review 34, item 1: a link of an old issuer signs nobody in). R53 and `provider.set` count the same way.
- **A new issuer or kind (review 34, item 1).** A `provider.set` or R52 that changes the issuer or the kind of a provider deletes each link of that provider in the same write: no such link works after the change. The guard below counts the users whose only working method is such a link, so the change needs `force` for them. The event `provider.changed` has `staleLinks`, the count of the deleted links.
- **A new client id (review 34, item 3; the ruling after Task 36; the owner can veto).** Microsoft's `sub` is per application and Apple's is per team, so the links of the old client do not work with a new one. For these providers a change of `clientId` is a new issuer: the force guard applies, and the change deletes the provider's links (`staleLinks`). A provider is Microsoft when its issuer's host is `login.microsoftonline.com`, and Apple when its issuer is `https://appleid.apple.com` or its row has the `apple` field (`subject_per_client`, read from the row before the change). For each other provider (Google, GitHub, another OIDC issuer) a subject is the same for each client, so a change of `clientId` alone keeps the links and needs no `force`.
- **A provider change that ends an only method (review 33, item 1).** A user's only sign-in method is a provider when the user has a working link of it, no password, and no working link of another provider. R53, and a `provider.set` or R52 that disables the provider or gives it a new issuer or kind, or a new client id of Microsoft or Apple (its links then go), are refused with `last_sign_in_method` and the count of such users unless `force` (R52 and R53: the query `force=true`; the ops: `force: true`; the CLI: `--force`). With `force`, each such user keeps the account and gets `_credentials.lost_method_at`, and it is a change of trust (section 15.3): the user's sessions and pending steps end and each open mail token goes (review 33, item 4). The event (`provider.changed` or `provider.removed`) has `forced` and `onlyMethod`.
- The MFA policy applies after a provider sign-in as after a password (section 19.1). See question 4.

### 20.3 The flow

```
app ──R34 {provider, purpose, clientChallenge}──► server: makes the flow row (10 min); answers {url}
browser ──R35 /oauth/go?flow──► server: sets the flow cookie; 302 to the provider
   (authorization code, PKCE S256, state, nonce, the one redirect URI)
provider ──302──► R36 /oauth/callback?code&state: checks, token request, ID token checks;
                  stores the result and a one-time code; 302 to the app's return URL #code=…
app ──R37 {code, clientVerifier}──► server: Session | Pending | {identity} | {provedAt}
```

- **R34.** The client makes a PKCE pair of its own and sends the challenge (`clientChallenge`, S256). The server makes `state` (32 random bytes), `nonce` (32 random bytes) and a PKCE verifier for the provider, and stores them in `_oauth_flows` for 10 minutes. For `link` and `reauth` the row holds the caller's user id.
- **R35** sets the cookie `__Host-fb_oauth` (a random value; `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, 10 minutes) and stores its hash in the row. A flow passes R35 one time.
- **The request to the provider:** `response_type=code`, the scope (`openid` for OIDC), `state`, `nonce`, `code_challenge` with `S256`, and `redirect_uri` = `<public URL>/api/auth/oauth/callback`. This one URI is registered at each provider, and the provider must match it exactly.
- **R36** requires: a row for `state`; the flow cookie of the same browser; no error parameter; and, when the provider's metadata has `authorization_response_iss_parameter_supported`, an `iss` parameter equal to the issuer (RFC 9207, the mix-up defence). Then the server sends the token request with its verifier and its client secret.
- **The ID token (OIDC).** The server checks: the signature, with a key of the provider's JWKS; an `alg` from the list RS256, PS256, ES256 and EdDSA that the metadata also names (never `none`, never an HMAC algorithm); `iss` equal to the row's issuer, exactly; `aud` has the client id, and `azp` equals it when `aud` has more than one value; `exp` in the future (60 s of leeway); `iat` at most 10 minutes old; `nonce` equal to the flow's; a `sub` of 1 to 255 characters. One failed check is `provider_error`, and the log names the check. The times are checked on the server's clock by Ferrobase's code, not by `jsonwebtoken`, which reads the system clock; an `iat` more than 60 s in the future and an `azp` of another client (also with one audience) are refused too (plan Task 32).
- **The one-time code.** R36 stores the identity in the flow row and makes a provider code (60 seconds, one use). It redirects to `auth.urls.oauthReturn`, or to `auth.urls.oauthReturnNative` for a native flow, with the code after `#`.
- **Details of plan Task 33.** The flow id of R35 is the `state` (43 characters); the row keeps its hash only. A flow passes R35 one time; R36 claims the row before its requests, so a `state` works one time; a request of another browser (no or another flow cookie) leaves the flow as it is, and each later failure ends it. R36 clears the flow cookie. The server's PKCE verifier is sealed with the row's `state_hash` as associated data (`WRAPPED`, 6 rows). The id of a link (R6, R38) is 16 bytes of the SHA-256 of the issuer and the subject, in base64url, not the subject. R37 uses its code at the first try, right or wrong. A `reauth` flow is for each user with a linked identity, with or without a password (section 19.3; review 33, item 3); R37 refuses an identity that is not the caller's with `forbidden`. A `link` or `reauth` flow whose user is gone is refused. With no return template at all, R36 answers `not_configured`.
- **R37** requires the code and `clientVerifier`, whose S256 value must equal `clientChallenge`. So only the client that started the flow can end it: a link that an attacker starts and sends to a victim is of no use to the attacker or the victim. For `link` and `reauth`, the bearer must be the user of the flow row.
- **Outcomes of R37.** `sign_in`: the linked user, then section 19.1. `invite`: the invite token is checked again, the identity is linked, `name` is set, the invite is deleted, then section 19.1. `link`: the identity is linked; `identity_in_use` when another user has it. `reauth`: the identity must be the caller's; `proved_at` is set (with a TOTP code in the body when TOTP is enrolled).
- **Discovery and keys.** The server reads `<issuer>/.well-known/openid-configuration` and requires its `issuer` to equal the row's. It keeps the document and the JWKS for 1 hour, and reads the JWKS again (at most one time in 5 minutes) for an unknown `kid`; one read of a key set at a time, and the callers that wait take its result; a failed read counts as a read (review 32, item 3). Each request to a provider is HTTPS only, follows no redirect, has a time limit of 10 s and a body limit of 1 MiB.

### 20.4 The native flow

- A native app does not show the provider in a web view (RFC 8252 requires an external user agent). The client calls R34 with `native: true` and opens the answer's URL in the system browser (`Linking.openURL`).
- The provider's redirect goes to the server (R36), never to the app. The server redirects to `auth.urls.oauthReturnNative`, a URL of the app's scheme, with the provider code after `#`. The app gets the URL as a deep link and calls R37 with its verifier.
- The provider code is of no use without the verifier, which never left the app. Another app that takes the scheme gets a code that it cannot exchange.

## 21. Impersonation (D26)

- **Start (R33).** The actor is a superuser with step-up, on a session of kind `user`. The target exists, is not disabled, and is not a superuser (`invalid_target`). An actor session has at most one live impersonation session; a new start ends the old one.
- **The session.** A row of `_sessions` with `kind` `impersonation`, `user` = the target, `actor` and `actor_session`. It has no refresh token. The answer holds one access token that lives to the session's end: at most 60 minutes (`auth.impersonation.minutes`). There is no cookie: the client keeps the token in memory, and a reload ends the impersonation for that page.
- **What it is.** Rules see the target's `user.id` and `user.role`, `session.kind` is `impersonation`, and `session.mfa` is false (question 4). It reads and writes (D26).
- **What it cannot do.** It can call only R4, R6 and R9 (R9 shows its own row only). Each other route of `/api/auth` answers `not_allowed`. So it cannot read or change a password, an email, MFA, API tokens, identities or other sessions, cannot start impersonation, and cannot call an admin route. The `token` frame is refused. The guard of each request checks the column `limited` of `ROUTES` before the body is read, for each route of the table, also a route with no caller check (plan Task 31); the bearer routes check it again. The column was `impersonation` (a bool). It is now `limited` (decision D5 of section 22b), and the kinds `impersonation` and `package` share it: R4, R6 and R9 take both, R3 takes only `package`, each other route takes neither.
- **End.** R4 with its token; its expiry; the end of the actor's session `actor_session`, for each reason; the loss of the actor's `superuser` flag; a disable or a delete of the actor or of the target; a new start by the same actor session (the reason `replaced`). Each end closes its sockets with 4003, and writes `impersonation.stop` in the transaction of the end (`Auth::ended_in`, the one code that sets `ended_at`, also ends each session that an ended session started). The ended-session set keeps the id to the session's `expires_at` (its `tokens_until`). An `impersonation.stop` that the trim writes for an expired session has the session's `expires_at` as its time, not the time of the trim (review 31, item 5).
- **Records.** The events `impersonation.start` and `impersonation.stop` hold the actor, the target and the reason. Each commit of the session writes a row of `_impersonation_commits` (the commit's sequence number, the session, the actor, the target) in the same transaction as the batch. Other users see the write as the target's; only these records tell the truth. The identity of the token carries the mark (`Identity.mark`, a `ferrobase_data::CommitMark`); the hub writes through `Database::write_keyed_marked`, which needs the auth guard (its `marks_table`) and refuses a mark of another user with `storage`. Each write function of the data layer (`write`, `write_keyed`, `write_keyed_marked`) refuses with `storage` a write of a user whose session kind is `impersonation` with no mark, and a mark with a user of any other kind (review 31, item 2): each path (a route, server code, a job) must mark such a write. A replay of a stored write key makes no commit and no mark.
- **Notice.** After the start, the target gets a mail that names the actor and the time (`auth.impersonation.notice`, default true).

## 22. API tokens (D27)

- **Form.** `<prefix>_<id>_<secret>`. The prefix is the app setting `auth.apiTokenPrefix` (default `fb_pat`; TinyCld sets `tc_pat`, which gives `tc_pat_<id>_<secret>`). It matches `[a-z][a-z0-9_]{1,15}`. `<id>` has 12 characters of `[a-z0-9]`, is public, and names the token in lists and in the audit log. `<secret>` is 32 random bytes in base64url (43 characters).
- The server reads a token by position: the configured prefix, `_`, 12 characters, `_`, 43 characters. A text with another prefix is not an API token. A change of the prefix setting makes each old token invalid.
- **Storage.** SHA-256 of the full text. The secret has full entropy, so no slow hash is necessary. The token is shown one time (R30).
- **Fields.** A name (at most 100 characters), an expiry (the default is 90 days; `expiresInDays: null` is an explicit "never"), and `last_used_at` (written at most one time in an hour). A user has at most 50 live tokens.
- **Identity.** The token acts as its user: rules see the user's id and role, and `session.kind` is `api_token`, `session.mfa` is false. The scopes only take rights away.
- **Scopes (S1).** Three fixed names:

| Scope | Allows |
|---|---|
| `read` | Each answer that carries data: a `sub` on the socket (queries, key subscriptions, aggregates), a `call`, R6, and the admin routes that answer data |
| `write` | A `write` on the socket, and each other write |
| `admin` | The routes of section 12.7 that need no step-up. Only a superuser can make a token with it, and it works only while the user is a superuser |

- A token with no scope for an operation gets `insufficient_scope`. Scopes are not rule values (D28): a rule cannot forget them.
- **One rule (fix H, 2026-12-21; it changes the first form of this section).** An answer that carries data needs `read`, at each entry point. A write that gives back only a receipt (an id, a sequence number, `204`) needs no `read`. Each entry point names its need; a new entry point that forgets it still cannot read through `ctx.db` or `RustCall::db()`, which check `read` themselves. The table of each entry point:

| Entry point | Needs |
|---|---|
| Socket `sub`, `agg`, `keys`, `chsub` | `read` |
| Socket `write` (`writeResult`: `ok`, `seq`), `chpub` (no answer) | `write` |
| Socket `call`: a `read` function; a `write` function | `read` (checked before the name is looked up); `read` and `write` |
| `ctx.db` of a function, a route or a listener: each request that is not a write or a `begin`, also in its transaction | `read` |
| `ctx.db`: a write, a `begin` | `write` |
| `ctx.authenticate` of a listener | `read` (a valid token with no `read` throws `insufficient_scope`, is not counted by the throttle, and the connection keeps its identity) |
| `RustCall::db()`: `get`, `find`; `write` | `read`; `write` |
| A route of a package: `GET`, `HEAD`; each other method | `read`; `read` and `write` (the route can write through `ctx.admin.db`) |
| `POST /api/files` (the receipt of the upload) | `write` |
| `POST /api/files/sign`, `GET /api/files/<id>`, a thumbnail, `GET /api/packages/help-values` | `read` |
| `POST /api/push/devices` (the stored row); `GET`; `DELETE` (`204`) | `read` and `write`; `read`; `write` |
| The route R6 | `read` |
| The routes R39, R40, R41, R43, R48, R49, R51 (R40 and R41 answer an invite token, a credential) | `read` and `admin` |
| The routes R42, R47 (`204`) | `admin` |
| The routes R55 (`GET /tokens/current`), R56 (`DELETE /tokens/current`, `204`) | each scope (`ApiTokenUse::AnyScope`); an API token only: a session gets `not_allowed` |
| v1 data API (`/api/ferrobase/v1/`, remote CLI spec 2c): `POST records/query`, `GET records/<address>/<id>`, `POST records/aggregate` | `read` |
| v1 `POST records/write` (`seq`, `ids`; `records` only with `read`); with `dryRun: true` (its answer is records) | `write`; `read` and `write` |
| v1 `POST call/<package>.<name>`: a `read` function; a `write` function | `read` (checked before the name is looked up); `read` and `write` |
| v1 `POST files` (the receipt of the upload); `GET files/<id>` | `write`; `read` |
| Each other route of section 12 | refused (`not_allowed`) |

- **The v1 rows (remote CLI plan remote-cli-1, ruling 30, 2026-12-21).** No v1 route takes its scope from the method: each route names its `ScopeNeed`, and the one check is `RouteScopes::lacking` (fix H). So a token with only `write` gets no records, no call and no download over v1, and its writes answer `seq` and `ids` only.
- **The exception of `tokens/current` (remote CLI spec 2b; plan remote-cli-1, rulings 15 to 17).** R55 describes the API token of the request: its user (`id`, `email`), its `id`, `name`, `kind` (`personal`), `scopes`, `createdAt` and `expiresAt`, never the secret. R56 revokes the API token of the request and no other (it takes no id): it writes `api_token.revoked` with the user of the token as the actor and no session, and closes the sockets of the token with 4003. Both have the column value `ApiTokenUse::AnyScope`, so each live API token passes with each scope, also a token with only `write`; R55 needs no `read`, because it gives only the credential of the request. The guard refuses a session on each `AnyScope` route with 403 `not_allowed` ("this route describes an API token"); an app password never reaches them (it is Basic). R56 is a narrow exception to "a token cannot change credentials" below: a token can end itself, which does no harm to the user other than a new sign-in.

- **What a receipt still tells.** A write tells one bit: a `writeResult` tells whether a rule passed, and an admin-only token learns from the code of R42 or R47 (`204` or `not_found`) whether a user id exists. This is part of any write, and it is accepted.
- **Use.** In `Authorization: Bearer` and in `hello.token`. Each use reads the row by `id`, compares the hash in constant time, and checks the expiry, `revoked_at` and the user (`disabled`). So a revoke is immediate, with no set in memory.
- **Limits.** Making a token needs step-up (R30). A token cannot make a token, cannot call a `step` route, cannot change credentials, cannot impersonate and cannot read sessions.
- **Life.** A password change and a password reset do not end API tokens (Q11). R31 revokes one; R32 revokes all; R5 with `apiTokens: true` also revokes all. A disable or a delete of the user ends them at once: a disable revokes each token of the user (its trigger, so on each path, raw SQL too), so a re-enable does not bring them back (review 28, item 2). The trigger has no clock: it writes `revoked_at = 0`, and the change worker writes the time of its run. The trim never deletes a row with `revoked_at = 0`; the keep time counts from the time that the worker writes (review 29). When the user is enabled again before the worker runs (the stale path), the worker also closes each socket of the user that an API token opened (`Sockets::end_user_api_tokens`), so a row that is gone cannot leave a socket open. A token revoked by a disable is `invalid_token`.
- **The details of R29 to R32 (plan Task 28).** R30: `expiresInDays` is 1 to 3650, `null` is "never", and a missing field is `auth.apiTokens.defaultDays`; another value is `invalid_request`. `scopes` has one or more of the three names, each one time, else `invalid_scope`; `admin` from a user who is not a superuser is `invalid_scope`. The name has 1 to 100 characters. The count of 50 counts the live tokens (not revoked and not expired). R29 lists the live tokens only. R31 answers `not_found` for a token that is unknown, of another user, or revoked already. R32 takes no body.
- **Where the scopes are checked (plan Task 28).** The guard of `/api/auth` checks an API token on a route that reads a bearer before it reads the body: `not_allowed` where the route's `api_token` column is `No`; else the token's row (`invalid_token`, `user_disabled`), the scope of the column (`insufficient_scope`), and for `admin` a user who is a superuser now (`forbidden`). The route checks the token again, and an op of an admin route reads the token row again inside its write transaction: a token that is revoked or expired by then is `invalid_token` (the ruling after Task 28). `last_used_at` is written when the last write is an hour old (or in the future after a clock step back).

## 22a. `session.mfa` and `session.kind` in rules (D28)

- There is no `@request`. A rule gets four session values:

| Builder | Compiled operand | Value |
|---|---|---|
| `session.mfa` | `{"_session": "mfa"}` | bool: the session proved a second factor (`mfa_at` is set). False for an API token, for impersonation and for a package session |
| `session.kind` | `{"_session": "kind"}` | text: `user`, `api_token`, `impersonation`, `package` or `server` |
| `session.package` | `{"_session": "package"}` | text: the package that started a session of the kind `package`; null for each other kind (section 22b) |
| `session.reason` | `{"_session": "reason"}` | text: the reason that the package gave at the start; null for each other kind |

- An unknown name (`{"_session": "other"}`) is refused with the message `"_session" takes "mfa", "kind", "package" or "reason"`. A null value is not equal to a text, so `eq(session.package, 'demo')` is false for a session of another kind; `isNull(session.package)` is true for it.

- **The kind `server` (ruling R-b).** Server code that acts as a user (sub-project 3a: `db.as(user)`, hooks, jobs) has no session. For it, `session.kind` is `server` and `session.mfa` is false. `User` of `ferrobase-data` gets the field `session`, and `User::server(id, role)` makes this value. No connection and no token has the kind `server`: `ready.auth.kind` never holds it. 3a adapts at its merge.

- `@ferrobase/client/schema` exports `session`. As a condition, the compiled form is that of `_user`: `{"_session": {"mfa": {"_eq": true}}}`. Example: `read: (doc) => and(eq(doc.owner, user.id), eq(session.mfa, true))`.
- The values are valid in a row rule and in a field rule. They are refused in a client filter (`invalid_expression`), as `_user` is. A pair of `_on` in `_exists` cannot hold one (the reader refuses it, and `defineSchema` too). The client types refuse `session` in the `where` of a filter (`FilterExpr`; plan Task 30), and `compileFilter` throws `unsupported_expression`, as for `user`. A session expression (`SessionExpr`) is not assignable to `RuleExpr` or `FilterExpr`, so a widening cannot lose its mark; a rule takes `AnyRuleExpr` (review 30, item 3).
- A session value has no order: it takes `_eq`, `_neq`, `_in` and `_is_null`. The server refuses `_lt`, `_lte`, `_gt` and `_gte` with a session value (`ExprError::SessionOrdering`), and the client types have no ordering overload for it (review 30, item 3).
- `session.mfa` means "this session proved a factor that the user still has" (review 30, item 1).
- Each value is fixed for the life of a connection. It compiles to SQL as a bound value and to the in-memory check, as `user.role` does. The differential tests get both. The hub takes the values from the kind and the MFA state of the identity of the token, whatever the authenticator put in `User.session`. `session.mfa` of an impersonation session is false also when its row says that a second factor was proved. `ready.auth.mfa` and the session fingerprint show the same value as the rules: false under impersonation (the ruling after Task 30; the owner can veto).
- Both are in the session fingerprint (section 9.2). Each change of `mfa` for a live session closes its sockets with 4004: R26, R27, and R8 with the second factor in a session whose `mfa` was false (review 30, item 2).
- The compiled schema's `formatVersion` is 6. The binary reads only 6. The number is shared with the other lanes that are not merged (ruling R-a, section 9.1), so `_session` adds no new number (plan Correction 1). `session.package` and `session.reason` add no new number either (decision D4 of section 22b).
- `user.verified` is not added.

## 22b. Sessions from a package route (2026-12-23)

TinyCld gap G10: the route of a package signs a visitor in, after the visitor proves an email in the same request, or as the demo user of the package. Design: `docs/plans/2026-12-23-package-sessions-design.md` (rulings R1 to R21, the answers Q1 to Q7, the TinyCld points T1 to T5). Plan: `docs/plans/2026-12-23-package-sessions-1.md` (decisions D1 to D10). This section is the short form, as built. Where the plan text and this section differ, this section holds.

### 22b.1 The rulings in short form

- **R1. The kind `package`.** `_sessions.kind`, the token claim `knd` and `session.kind` are `package`. `session.mfa` is false. The row holds `package` (the package name) and `reason` (1 to 200 bytes, no control or format character, no line or paragraph separator). An unknown kind text fails closed (section 5.2). A restart keeps the kind, the package and the reason: they are in the row. Why a kind and not a flag: each check that refuses "not `user`" (step-up, API tokens, app passwords, impersonation) holds at once, and a route reads the kind from the token with no row read.
- **R2. What it cannot do.** In `/api/auth` it calls only R3, R4, R6 and R9 (its own row). The guard refuses each other route with `not_allowed` 403 before it reads the body (the column `limited`, section 12). `proved_at` is 0, so no step-up passes (section 19.3). The `token` frame works. Data access (the socket, v1, routes, RPC) is as the user. Each route of `/api/push/devices`, `GET` too, refuses it with `not_allowed`: the demo user is shared by each visitor, so a device of one visitor would get the pushes of the others, and a list would show their devices.
- **R3. A refresh token.** Refresh, reuse, the grace time and the trim are as for `user`. A demo visitor keeps the session over a reload.
- **R4. The app reads it.** `SessionView`, R6, R9, `ready.auth`, `ctx.session` and `ctx.user.session` show the kind, the package and the reason (22b.4). Rules read `session.kind`, `session.package` and `session.reason` (section 22a).
- **R5. No capability.** Packages by design can do anything (owner ruling, 2026-12-23): any package may call `ensure` and `start`. The manifest has no field for it, and no grant is necessary.
- **R6. The fixed role bound, at each call.** A package session never starts for a superuser, a user whose role is in `auth.managerRoles`, a user of `auth.firstRole`, a user whose role is `owner` or `admin` (`POWER_ROLES`, by name, also when `auth.managerRoles` does not name it), or a user whose role is not in `auth.roles` (`invalid_target`). The role that `ensure` gives must be in `auth.roles`, and must not be a manager role, `owner`, `admin` or `auth.firstRole` (`invalid_target`). The same roles never hold the demo marker (R10). The bound reads the settings of now. 22b.3 says which settings to set.
- **R7. An email proof is a record of the server.** `codes.issue({ purpose, subject, ttl, proof: 'email', mail })`: `subject` must be an email (`invalid_email`); the server stores its normal form (section 5.3); `ttl` is at most 15 minutes. A `codes.redeem` of such a code in a route call puts `(package, email)` in the proof slot of that attempt of the call. No other request, `after()` task, job, hook or retry attempt sees it. The slot is per call, not per engine: two calls on one runtime have two slots.
- **R8. The server mails the code.** `mail` is `{ subject, text }`, plain text only: an `html` is a `TypeError` (Rust: `invalid_request`), because an HTML part can put the code in a URL that a remote image load opens. `text` holds `{code}` one time, as a word of its own: the character before it and the one after it are each a space, a tab, a line feed, a carriage return, or the start or end of the text. So a URL or a word that holds the code is a `TypeError` (Rust: `invalid_request`), and a link scanner gets no code (final review of the package-sessions plan). `subject` is one line of 1 to 512 bytes. The answer is `{ id }` only: server code never sees the code. No log line and no event holds it. Over a class K limit the issue is `rate_limited` before any mail. The limit of the app mail, `mail.sendsPerMinute`, applies too. A send failure keeps the code row (it expires) and gives the mail error.
- **R9. `ensure` and `start` need the proof.** `ensure({ email, role })` needs a proof of this package for exactly the normal form of `email`, else `proof_required` 403. `start(userId)` with no `demo` needs a proof whose email is the user's email now (in the normal form), also for a user with the demo marker. `start(userId, { demo: true })` needs no proof, and needs the demo marker of this package on the user (else `proof_required`). The proof is not used up by `ensure`. One start for each call: a second is `conflict`.
- **R10. The demo marker `users.demo_package`.** It names the one package that may start a session of the user with no proof (section 5.1). Only the auth scope writes it. It is set by a seed (`ctx.users.create({ ..., demo: true })`, always the package of the seed), by `ferrobase auth set-demo` (section 26.3), and by R43 `{demoPackage}` (a superuser, with step-up). It is refused (`invalid_target`) on a superuser, a manager role and the first role. A role change or a superuser grant of a marked user to one of those is `demo_user_role` 409. A demo start (`demo: true`) needs the marker of the calling package.
- **R11. Where.** `ensure` and `start` work only in a route call (a public route too), outside a transaction, a hook, a guard and `after()` (`unavailable_here`). Not in RPC, a job, cron, a listener or a seed: a session needs an HTTP answer. `start` also needs a `POST`, `PUT`, `PATCH` or `DELETE` request (`invalid_request` for a `GET` or a `HEAD`: a link or an image of another site can send those), and a head of the answer that did not go out yet (`unavailable_here`).
- **R12. `ctx.auth.users.ensure({ email, role, name? })`** gives `{ user: { id, role, name, email }, created }`. A user that it finds by the normal-form email (not deleted) comes back as it is, with no change, also a manager or a superuser (the start refuses such a target). Else one seated system write makes the user: a new ULID, the role `role`, `email_verified` true, `name` (1 to 200 characters) or the local part of the email, a `_credentials` row with the email, no password and `package_made_at`, so the user is not a pending invite (R39 shows it with `state` `package`). The seat rule of the app (`hooks.beforeSeat`, section 6b) sees the kind `create` and the actor `{ kind: 'package', name }`; `seat_refused` 402 passes through. The event is `user.created`. Two calls for one email at once make one user: the email is checked again inside the write, and the loser reads the winner (`created: false`). The refusals, in order: `unavailable_here` (not a route call, or no sessions service), `invalid_request` (an unknown option, a value of the wrong type, no `role`), `invalid_email`, `invalid_request` (the name), `proof_required`, `invalid_target` (the role bound of R6 now, also for a user that exists), `rate_limited` (class K by the client address), `not_found` (the package is not installed now, R19; also in the write); then, in the write, `seat_refused` or `seat_check_failed`.
- **R13. `ctx.auth.sessions.start(userId, { reason, ttlMs?, demo? })`.** One writer transaction reads the user again and refuses, in this order: `not_found` (the package is not installed now, R19; then the user is missing or deleted), `user_disabled`, `invalid_target` (the fixed bound of R6: a superuser, a manager role, `auth.firstRole`, a role not in `auth.roles`), `proof_required` (R9), `mfa_enrolled` 403 (a confirmed TOTP), `mfa_required` 403 (`requireMfa` is on), `password_change_required` 403 (reserved, no check yet), `insecure_transport`. Then it writes the row and the event `session.package_start`. Two starts at once make two sessions.
- **R14. Life.** `ttlMs` is 300000 (5 minutes) to `auth.sessionMaxDays`. `expires_at` is the smaller of now plus `ttlMs` and the absolute limit. The idle limit is as for `user`. With no `ttlMs`, the normal limits hold.
- **R15. Rust gives the answer, not JS.** `start` gives the session answer (`{ accessToken, expiresAt, refreshToken?, user, session }`) for the route to put in its body. A browser answer has no `refreshToken`: Rust adds the `__Host-fb_refresh` cookie of this start to the answer of the route. The filter of the route's own headers still drops each cookie that JS sets with the prefix `__Host-fb_`.
- **R16. A browser start needs the app's own `Origin`**, the check of the auth guard (section 11.1), else `origin_refused` 403 (the controller ruling; it replaces the `forbidden` of the design). So a page of another site cannot sign a visitor in to the demo account.
- **R17. Client.** `auth.adoptSession(answer)` (section 25).
- **R18. Class K and class T** (section 14.2). The client address is the address of section 4 (the peer, or `X-Forwarded-For` through a trusted proxy).
- **R19. End.** A removal of the package ends its live sessions (reason `package_revoked`), and a start or an ensure of a package that is not installed now is `not_found`. A clear or a change of the demo marker of a user ends the demo-proof sessions of that user and the old package (reason `demo_cleared`). A disable, a delete and a sign-out everywhere end them as each session.
- **R20. Tests.** `server.fetch(path, { origin: true })` and `server.adopt(answer)` (section 25).
- **R21. The cap.** `auth.packageSessions.maxPerUser` (default 1000) caps the live sessions of one user and one package. A start at the cap ends the oldest (by `created_at`, reason `replaced`) in the same transaction.
- **The owner decision of the plan, ruled.** The manager view of `user.demo_set` and `user.demo_cleared`: superuser only (fail closed; a manager reads `users.demo_package` itself).

### 22b.2 The decisions of the plan

- **D1.** `_sessions.method` of a package session is the proof: `email` or `demo`. The clear of a marker ends the rows with `kind = 'package'`, the old package and `method = 'demo'`.
- **D2.** `_route_codes` has the column `proof` (null or `email`). A table with no such column stops the open of the database: start with a new data directory.
- **D3.** The limit by target (10) is the constant `PACKAGE_STARTS_PER_TARGET`, not a setting. The demo ceiling counts by package and target user in 60 minutes.
- **D4.** `FORMAT_VERSION` of the compiled schema does not change for `session.package` and `session.reason`.
- **D5.** The route column `impersonation` (a bool) is now `limited`: `No`, `Package` (R3) or `ImpersonationAndPackage` (R4, R6, R9).
- **D6.** R43 has two step-up fields: `StepUp::Fields(&["superuser", "demoPackage"])`.
- **D7.** A write of `users.role` by app code (not an auth op) has no `demo_user_role` check. `start` refuses such a target at each call (`invalid_target`).
- **D8.** A route whose stream body is cut after the head keeps its session: the head (2xx to 4xx) carried it.
- **D9.** In a route call, each `codes.redeem` checks class T by the client address first. Only a failed redeem of an email-proof code counts in T. So an address over the limit gets `rate_limited` also for a redeem of a code with no proof.
- **D10.** `MANAGER_EVENTS` has `session.package_start` (`package`, `reason`, `proof`) and `user.created` (`package`, `email`). `user.demo_set` and `user.demo_cleared` are for a superuser only (section 23.1).

### 22b.3 What the app sets

- **Role settings.** With the defaults (`auth.roles` is `["member"]`, `auth.firstRole` is the first of `auth.roles`), the bound of R6 refuses each user: `member` is the first role, and each other role is not in `auth.roles`. So an app that uses package sessions must set `auth.roles` and an `auth.firstRole` that is not the role of its visitors, and keep that role out of `auth.managerRoles`. Example: `"ferrobase": {"auth": {"roles": ["owner", "member", "guest"], "firstRole": "owner"}}` in `package.json`, and `ensure({ email, role: 'guest' })`.
- **The settings in force at a call.** Each call checks the bound with the settings of now (`invalid_target`). No load and no operation checks a package for it.

### 22b.4 The shapes

- **`SessionView`** (the `session` of a session answer and of R6): `{ "id", "kind", "mfa", "provedAt", "package", "reason" }`. For a package session: `{ "id": "…", "kind": "package", "mfa": false, "provedAt": 0, "package": "demo", "reason": "demo visit" }`. For each other kind `package` and `reason` are null.
- **An R9 item:** `{ "id", "current", "kind", "method", "createdAt", "lastUsedAt", "userAgent", "ip", "mfa", "package", "reason" }`. A package session gets only its own row, with `current: true` and `method` `email` or `demo`.
- **`ready.auth`:** `{ "kind", "mfa", "scopes", "package", "reason" }`. For a package session: `kind` `package`, `mfa` false, `scopes` null.
- **`ctx.session`** of a route call and of a function of `rpc.define`: `{ kind, package, reason }`, frozen; `kind` is `user`, `api_token`, `impersonation` or `package`; `package` and `reason` are null for each other kind. It is `null` in a public route with no caller.
- **`ctx.user.session`** (the caller of a hook context, `Caller` of `server.d.ts`): `{ kind, mfa, package, reason }`, with `package` and `reason` null when absent. `db.as(user)` stays the kind `server`.
- **The start answer:** `{ accessToken, expiresAt, refreshToken?, user: { id, name, email, username, role, superuser, emailVerified }, userTag, session: { id, kind: 'package', mfa: false, provedAt: 0, package, reason } }`. The `exp` of `accessToken` is at most the end of the session.

### 22b.5 The start, step by step

1. **The host checks**, in this order: a route call (else `unavailable_here`; also for a listener, a seed, an RPC call, a transaction, a hook, `after()`, a head that went out, a server with no sessions service), the method (`invalid_request`: only `POST`, `PUT`, `PATCH`, `DELETE`), the names and types of the options and the reason, `ttlMs` and `demo` (`invalid_request`), the origin (`origin_refused`), then the one start of the call (`conflict`). The package, the client and the proof come from the call, never from the text of the request.
2. **A browser** is a request with an `Origin`, a `Sec-Fetch-Site` or a `Sec-Fetch-Mode` header. A browser start needs one `Origin` that the server allows (the list of the WebSocket upgrade) and a `Sec-Fetch-Site` that is absent, `same-origin` or `none`. Note: the `fetch` of Node (undici) sends `Sec-Fetch-Mode: cors`, so a script that uses it is a browser and needs an allowed `Origin`.
3. **Class K by the client address**, then **the write** of R13. In the same write, in this order:
   - the check of the set of installed packages (a start after an end of R19, also from a route call of the old pool, is `not_found`);
   - the checks of R13;
   - class K by target (email proof), or the demo ceiling (demo start);
   - the cap of R21;
   - the row and the event.
4. **After the answer of the route.** A head of 200 to 499 carries the session: a browser start gets the `Set-Cookie` of `__Host-fb_refresh` (`Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age` of `auth.sessionIdleDays`). A head of 500 or more, a throw, and a request that the client drops before the answer end the session (reason `route_failed`), and no cookie goes. The refresh token of a browser start is only in that cookie, never in the body.
5. **A start that the route does not await.** When the route answers before the start writes its row, the start finds the slot closed: the session ends (`route_failed`), the server logs a warning, and the promise of the start never settles (the call ended).

### 22b.6 The demo marker

- A seed with `demo: true` sets the marker of its own package. Such a seed user may have no `password`: it has no password, `package_made_at` is set, it is not a pending invite, and R39 shows it with `state` `package`. An R2 sign-in of it with any password is `invalid_credentials`. A seed rerun of the user with no `demo` clears the marker of the seed's own package, and keeps the marker of another package.
- No one but the seed of a marked user sets its password: R45, the use of each reset token (also a token of R13 that the user asked for) in R14, and the CLI `set-password` answer `demo_user_password` 409. Clear the marker first.
- A role change or a superuser grant of a marked user to a manager role, the first role or superuser is `demo_user_role` 409 (R43 and the CLI ops `user.set_role` and `user.set_superuser`), in the same op as the change.
- Events: a set writes `user.demo_set` `{package}`; a clear writes `user.demo_cleared` `{package}` (the old package); a change writes both. The actor is `cli` for the CLI, the superuser for R43, and none (`System`) for a seed. A call that changes nothing writes no event.

### 22b.7 The end of the sessions of a package

- A live operation (install, upgrade, downgrade, uninstall on a running server) sets the installed packages and ends the sessions of each removed package after the hold commits and after the swap. A new package can start sessions from then on; in the window before, its start is `not_found`.
- At each start, after `Auth` opens and before the server takes requests, one sweep ends each live package session whose package is not a JS package of the app now. This covers a removed app package and an offline uninstall. A `SIGHUP` reload changes no package, so it does no sweep.
- A token that refreshed between the swap and the end dies with the end: it is of the same session.

## 23. The audit log (D29)

This section is the auth event log (`_auth_events`). The record audit log of packages (the core collection `audit`) is a different log: `docs/specs/2026-12-22-audit-core-design.md`.

- Each event is a row of `_auth_events`, written in the same transaction as the change that it records.
- The log never holds a token, a code, a password, a secret or a full unknown sign-in name. A failed sign-in for an unknown name is a log line only, with the keyed hash of the name. The exception: a wrong R23 code of the `_otp` row of an address of no user is a `sign_in.failed` row with no user, and its detail `name` is a keyed hash of the row's class A name (the log label), never the address (the ruling after Task 28: R23 does the same write for each address). Its bound is the bound below, counted by that hash.
- A failed sign-in for a known user is a row, but at most 10 in 15 minutes for a user (the account limit of class A), so an attacker cannot fill the log. The bound counts the rows in the database from the start of the window; a success or a restart does not clear it. Past the bound, one `sign_in.failed_suppressed` row of the window holds the count of the further failures, so no failure goes unrecorded.
- A user reads the own events (R11). R48 and the server call `ctx.auth.events` read the log of other users: a superuser all rows, a manager the manager view (below; plan `docs/plans/2026-12-22-auth-events-read.md`, TinyCld's G68 and G71; widened by the owner decision of 2026-12-23). The row keeps the cut IP and the user agent.
- Rows are kept 1 year: 365 days (`auth.eventKeepDays`; the owner's answer).
- A change through the control socket or by the CLI has the actor `cli`, and its detail holds the uid of the caller.
- A change that the route of a package makes (`session.package_start`, `user.created`) has the actor `package:<name>` (section 22b).
- **The end reasons of a package session** (`_sessions.ended_reason`; section 22b) are the reasons of each session, and these four:
  - `replaced`: the cap `auth.packageSessions.maxPerUser` ended the oldest at a new start.
  - `package_revoked`: the package was removed.
  - `route_failed`: the route that started it failed, or its answer did not carry the session.
  - `demo_cleared`: the demo marker of the user was cleared or changed. Only the sessions with the proof `demo` end.

  These ends write no event of their own; the row keeps the reason.

### 23.1 Who reads the log (2026-12-22)

- **The reader** is the caller of R48 or of `ctx.auth.events`. The server reads it again at the call: R48 from the session row (`actor_of`, then `EventReader::of`); the server call from the users row of the caller's user id (`Auth::event_reader_of_user`), after the recheck of the call.
  - A **superuser** reads each row, as stored.
  - A **manager** is a user whose role is in `auth.managerRoles` and in `auth.roles` (sections 3 and 6). A manager reads the **manager view**.
  - Each other reader gets `forbidden` (403). The server call also refuses a user that is disabled, deleted or not there with `forbidden`.
  - An API token on R48 reads only while its user is a superuser (section 22); a manager's API token gets `forbidden`. The server call refuses each API-token caller with `forbidden`, also when its user is a superuser.
- **The subject** of a row is its `user` column: the user that the event is about. The `actor` column is the user who did it. The read scope is by subject only.
- **The manager view of manager M.** A row is in the view when each of these terms is true. One static SQL statement (`MANAGER_READ`) holds all the terms, with bound values:
  1. **Kind.** `event` is in `MANAGER_EVENTS` (below). This is an allowlist: each other kind, also a new kind, is for a superuser only.
  2. **Subject.** `user` is not null, and `user` is M's id or the id of a `users` row with `superuser` 0. The role of the subject does not count: M reads the events of a user of a lower role, of the same role (a peer) and of a higher role (an owner). The owner decision of 2026-12-23 sets this rule. Before it, the term was the act-on rule of section 6 (a role strictly below M's role). The read rule is now wider than the act-on rule: section 6 still controls what M can change, and reading is not acting. So a manager reads the sign-in addresses and the browsers of the owner and of peers (the projection keeps the subject's own request fields).
  3. **No superuser time.** `subject_superuser` is 0.
  4. **No deleted superuser.** The subject is not a deleted user (`deleted` 1) with any row of `subject_superuser` 1. Reason: the change worker can write a row about a user after the delete commits and `_auth_changes` is empty (for example `app_password.revoked`); then the user has `superuser` 0 and the empty role.
  5. **The reader holds now.** M's own `users` row still has the role of the reader, `superuser` 0, `disabled` 0 and `deleted` 0 (one `EXISTS` with bound values). The reader is read before the page, so M can change between the two reads (a role change, a disable, a delete, a promotion). This term checks M again in the page statement. When it fails, the page is empty (not `forbidden`).
- **The projection.** In the view, `detail` holds only the keys of the kind in `MANAGER_EVENTS`; each other key goes (for example the `uid` of the CLI). `ip`, `user_agent`, `session` and `api_token` are blank (`""`, `""`, null, null) when `actor` is not null and is not the subject, or when `impersonation` is 1. These fields tell the request of the actor: a superuser who acts on a user, or who impersonates the user, does not show the own address to a manager. The subject's own requests (sign-in, MFA, sign-out) keep them. `id`, `at`, `event`, `user` and `actor` stay as stored. The projection runs in Rust after the read.
- **`subject_superuser`.** `events::record` sets it in the transaction of the event: 1 when the row has a user, and that user's `users` row has `superuser` 1, or `_auth_changes` holds a row of kind `superuser_removed` for that user. A demotion or a delete of a superuser changes `users` before it writes its event, and the trigger `users_auth_change_superuser` writes `superuser_removed` in the same transaction; the writer empties `_auth_changes` only after the commit. So these rows get 1. A change row that is not yet drained can mark a later row 1 too: that hides a row and never shows one. The rows of a user who becomes a superuser later are hidden at read time, by term 2 (the flag of now). The rows of a demoted superuser after the demotion and the drain are 0.
- **`impersonation`.** `events::record` sets it to 1 when `session` names a session of kind `impersonation` at the write. The row keeps the mark because the trim deletes an ended session row after 30 days, so the read cannot look the session up.
- **Filters.** `user`, `event`, `since`, `until`, `before` and `limit`, each at most one time; another name is `invalid_request`. `EventFilter::query` checks them for R48 and for the server call: `user` is 1 to 64 bytes; `event` is a name of `EVENTS`; `since`, `until` and `before` are whole numbers from 1 to `i64::MAX`; `since` is less than `until`; `limit` is 1 to 100 (100 when absent). `since` keeps rows with `at >= since`; `until` keeps rows with `at < until`. The page is newest first by `id`; `next` is the id of the last row when more rows pass, else null. The filters are in the SQL, so a page of a manager is full when enough rows of the view exist. A manager who names a `user` outside the view gets an empty page, not `forbidden`. The read is one statement in one read transaction. A read with few visible rows scans the table by `id` until it finds a full page or the end. Class G bounds the reads of one manager; there is no other bound (an accepted cost).
- **The order of the checks.** R48: the reader first (the session row, then `EventReader::of`), then the query: the names, then the form of each number, then the values (`EventFilter::query`). The server call: the names and the types of the filter first in the JS half; then in Rust `unavailable_here` when the call has no caller (or is not a route call or an rpc call) or no service is attached, then the names and the types again, then the in-flight permit, the recheck of the caller and the kind of its session, then class G, the reader, and last the values (`EventFilter::query`).
- **The server call `ctx.auth.events(filter)`.** It is in the `ctx` of a route call and of an rpc call (`rpc.define`). The `ctx` of a job, a hook, an `after` hook, cron, a seed, a migration step, a listener or a channel rule has no `ctx.auth`, so `ctx.auth.events` there is a JS `TypeError`. Rust checks the call that sends the request, not the `ctx` that the function came from: a `ctx.auth` kept from a route or rpc call and called in a call with no caller throws `unavailable_here`, and so does a call from a public route with no caller, and each call when no service is attached. The filter and the answer are those of R48. The call is the side request `auth.events`; the binary gives the pool the service (`AuthEventsService`), as `mail.send` gets its mailer. The call takes one in-flight permit of the call, the same permits as `fetch`; past the cap it throws `limit_exceeded`. Then the recheck of the caller runs: a caller that is gone throws `session_ended`, a fault throws `server_busy`. An API token throws `forbidden`. The check of the session kind fails closed: only a sign-in session and an impersonation session read; each other kind (`server`, and any later kind) throws `forbidden`. An impersonation caller reads as the user that it acts as, as `ctx.db` does. Then the call counts in class G by the caller's user id (`rate_limited` over the limit), reads the reader, checks the filter, and reads the page. `ctx.admin` has no read of the log: the call never reads with full authority. The error codes: `unavailable_here`, `invalid_request` (a `TypeError` for a wrong type in the JS half), `forbidden`, `rate_limited`, `session_ended`, `server_busy` (the caller could not be read again, or the server is stopping), `limit_exceeded` (past the cap of reads in flight in one call) and `server_error` (a fault of the server; the log has the cause, and server code gets a fixed message).

**`MANAGER_EVENTS`** (`events_read.rs`): each kind that a manager reads, with the detail keys that a manager reads. No listed key holds a token, a code, a password, a hash or key material. An address and a name are not secrets: a manager reads them in R39.

| Kind | Detail keys |
|---|---|
| `sign_in` | `method`, `mfa` |
| `sign_in.failed` | `method`, `purpose`, `protocol`, `reason` |
| `sign_in.failed_suppressed` | `method`, `purpose`, `protocol`, `reason`, `count` |
| `sign_out` | (none) |
| `sign_out.all` | `apiTokens` |
| `session.reuse` | `session`, `cause` |
| `session.reissue` | `session`, `generation`, `reissues`, `cause` |
| `session.late_refresh` | `session`, `generation` |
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
| `user.deleted` | `email`, `transfer_to`, `options`, `reassigned`, `packages`; `self` (R57, `auth.removeSelf`); `via` (server code) (section 6c) |
| `api_token.created` | `tokenId`, `name`, `scopes`, `expiresAt` |
| `api_token.revoked` | `tokenId`, `name`, `scopes` |
| `app_password.created` | `appPasswordId`, `name`, `scopes` |
| `app_password.revoked` | `appPasswordId` |
| `basic_signin` | `method`, `protocol`, `appPassword` |
| `identity.linked`, `identity.unlinked` | `provider` |
| `impersonation.start` | `actor`, `target` |
| `impersonation.stop` | `actor`, `target`, `reason` |
| `token.cli` | `session` |
| `session.package_start` | `package`, `reason`, `proof` |
| `user.created` | `package`, `email` |

For a superuser only: `user.superuser_changed`, `user.demo_set`, `user.demo_cleared` (decision D10 of section 22b; a manager reads `users.demo_package` itself), `mfa.required_changed` (an org setting with no subject), `provider.changed`, `provider.removed`, `key.rotated`, `key.master_rotated`, `secrets.reset`, `secret.set`, `secret.removed`, `setup.completed`, `setup.locked`, `mail.failed`, `mail.dropped`.

**The rulings of the plan (2026-12-22; the owner can veto):**

1. A manager reads the own events and those of the users that it may act on (section 6). This is narrower than each non-superuser user, and equal to G68. **Vetoed by the owner decision of 2026-12-23:** term 2 is now each non-superuser user, of any role. The act-on rule of section 6 does not change.
2. The subject is the `user` column. A row with no subject is for a superuser only.
3. A row with a superuser actor and a normal subject is in the view (G71 needs it), with the actor id, and with the request fields blank.
4. The detail is an allowlist for each kind; a kind that is not listed is for a superuser only.
5. `subject_superuser` at the write, and the superuser flag of now (term 2), hide each row of a superuser time, also after a delete.
6. An older `_auth_events` stops the start (section 5.2). There is no upgrade path.
7. The server call: route and rpc callers only, no API token, no read with full authority, class G by user id.
8. A `user` filter outside the view gives an empty page, not `forbidden`.
9. A user who becomes a superuser later: the earlier rows are hidden at read time by term 2, with no rewrite of old rows.
10. A deleted user with any row of `subject_superuser` 1 is a deleted superuser: each row about that user is out of the view (term 4). If wrong: when the trim removes the marked rows (365 days), the later rows show.

### 23.2 The events

| Event | When | Detail |
|---|---|---|
| `sign_in` | A session starts | The method, and whether a second factor was used |
| `sign_in.failed` | A wrong password, OTP or second factor for a known user; a wrong R23 code of the row of an address of no user | The method; for a row of no user, `name` (a keyed hash) |
| `sign_in.failed_suppressed` | A failure of a known user past the bound of `sign_in.failed` rows in the window (review of Task 10, item 2). One row for each user and window; each further failure adds one to its count | The method; `count` |
| `sign_out` | R4, R10 | |
| `sign_out.all` | R5, R47 | Whether API tokens were revoked; the actor |
| `session.reuse` | A refresh token is used again where it must not be, or a session has too many dead rows (section 8) | The session; `cause`: `dead_pair`, `reissue_limit`, `after_cap`, `after_confirm`, `old` or `dead_rows_limit` |
| `session.reissue` | R3 makes a new candidate from an anchor | The session, the new `generation`, the count of `reissues`; `cause`: `anchor_after_window` or `master_rotation` |
| `session.late_refresh` | The first use of a closed anchor in its late window | The session, the `generation` of the token |
| `session.expired` | The trim ends a session at a limit | Idle or absolute |
| `password.changed` | R12 | |
| `password.reset` | R14 | |
| `password.reset_link` | R13 made a token; R45 | The actor and `sendTo` for R45 |
| `password.set` | `ferrobase auth set-password`, `create-user` | `cli` |
| `email.change_requested`, `email.changed`, `email.verified` | R17, R18, R16 | The old and the new address |
| `mfa.enabled`, `mfa.disabled` | R26, R27 | |
| `mfa.reset` | R46, `reset-mfa` | The actor |
| `mfa.recovery_used` | A recovery code is accepted | Codes left |
| `mfa.recovery_regenerated` | R28 | |
| `mfa.required_changed` | R50, `auth settings set` | The new value; the actor |
| `invite.created`, `invite.revoked`, `invite.accepted` | R40, R41, R42, R20, R37 | The actor; the role |
| `user.role_changed`, `user.disabled`, `user.enabled`, `user.superuser_changed`, `user.deleted`, `user.renamed` | R43, R44, R57, R7, the CLI, the deletes of server code and of seeds | The actor; the old and the new value; for `user.deleted` the detail of section 6c |
| `api_token.created`, `api_token.revoked` | R30, R31, R32, R5 | The token id, the name, the scopes |
| `identity.linked`, `identity.unlinked` | R37, R38 | The provider |
| `provider.changed`, `provider.removed` | R52, R53 | The provider id |
| `impersonation.start`, `impersonation.stop` | Section 21 | The actor, the target, the reason |
| `key.rotated`, `key.master_rotated`, `secrets.reset` | The CLI | The `kid` |
| `secret.set`, `secret.removed` | `config secret set`, `config secret remove` (part 1e-1) | The key; never the value |
| `setup.completed` | R21, `create-user --superuser` for the first superuser | The path |
| `setup.locked` | 5 wrong setup tokens from one client address | |
| `token.cli` | `ferrobase auth token` | The session |
| `session.package_start` | The route of a package starts a session of the kind `package` (plan `docs/plans/2026-12-23-package-sessions-1.md`) | The package, the reason, the proof (`email` or `demo`) |
| `user.created` | `ctx.auth.users.ensure` of the route of a package makes a user for an email that the call proved. The actor is `package:<name>` | The package, the email |
| `user.demo_set` | The demo marker `users.demo_package` of a user is set: `ferrobase auth set-demo`, R43 `demoPackage`, a seed with `demo: true`. A superuser reads it | The package |
| `user.demo_cleared` | The demo marker of a user is cleared or changed to another package (then `user.demo_set` follows). A superuser reads it | The old package |
| `mail.failed` | The mailer refused a mail (section 15.1) | The kind of the mail; no address |
| `mail.dropped` | The mail queue was full (section 15.1) | The kind of the mail; no address |

## 24. Settings

### 24.1 Sources and their order

A start-time setting comes from the first source that has it (the owner's answer):

1. a command-line flag of `serve`: a named flag (`--public-url`, `--trusted-proxy`, `--env-file`), or `--set <key>=<value>` for each other key (`--set auth.otp.enabled=true`; it can repeat);
2. the process env;
3. the `.env` file;
4. the key `"ferrobase": {"auth": {…}}` of the app's `package.json` (the place of `reactCompiler` and `nativeAppName`), and `"ferrobase": {"http": {"csp": {…}}}`;
5. the default.

- **Env names** have the form `FERROBASE_<SECTION>_<KEY>`: the parts of the key in upper case with `_` between, and `_` before each capital of a camel-case part. `auth.passwordMinLength` is `FERROBASE_AUTH_PASSWORD_MIN_LENGTH`; `auth.argon2.memoryKiB` is `FERROBASE_AUTH_ARGON2_MEMORY_KIB`; `http.publicUrl` is `FERROBASE_HTTP_PUBLIC_URL`. A list is values with `,` between. `http.csp` is JSON text. The master key keeps the name of D13, `FERROBASE_SECRET_KEY`.
- **Secrets** are the master key and each provider client secret. A secret comes only from the process env, the `.env` file, or a file (`<data>/secret.key`; stdin or `--client-secret-file` of the CLI; the body of R52). `package.json` and `--set` refuse a secret: the start fails and names the key. A deployment value (`http.publicUrl`, `http.trustedProxy`) is not read from `package.json`.
- **The `.env` file.** The server reads `--env-file <path>`, or else `<data>/.env` when it exists. It reads no `.env` of the app directory and none of the working directory: the build reads the app directory, and a file there can get into a bundle. The start fails when the file is inside the app directory or the prebuilt directory, when its mode is not 0600 or 0400, when another user owns it, or when it has a second name (a hard link). A secret that a container platform mounts as a file (Kubernetes, Docker, systemd credentials) goes in through an environment variable (ruling of the Task 5 review). The file is never served: it is outside the static site, and the static site answers 404 for each path with a part that starts with `.` (except `.well-known/`).
- The format of `.env`: lines of `NAME=value`; `#` starts a comment line; a value can be in `"` or `'`; there is no expansion of `$`. The server reads only names that start with `FERROBASE_`, and does not put them into the process env.
- A wrong value, an unknown key and an unknown `FERROBASE_AUTH_*` or `FERROBASE_HTTP_*` name stop the start, with a message that names the source and the key.
- A start-time setting changes with a restart. The zero-downtime restart of the design is the way for production.

### 24.2 Org settings

An org setting is a row of `_settings`. It is not in the order above. A superuser changes it while the server runs, with R50 or with `ferrobase auth settings set` through the control socket (section 26). The change has effect at once and writes an event.

### 24.3 The table

"Place" is `start` (the order of 24.1), `start, no package.json` (a deployment value), `env or .env only` (a secret), `flag only` or `org`.

| # | Setting | Place | Default | Notes |
|---|---|---|---|---|
| 1 | `http.publicUrl` (`--public-url`) | start, no package.json | none: required | Section 4 |
| 2 | `http.trustedProxy` (`--trusted-proxy`) | start, no package.json | none | CIDR; can repeat |
| 3 | `FERROBASE_SECRET_KEY` | env or .env only | the file `<data>/secret.key` | Section 10. A secret |
| 4 | `auth.signInWith` | start | `email` | `email` or `username` |
| 5 | `auth.roles` | start | `["member"]` | Highest first |
| 6 | `auth.managerRoles` | start | `[]` | Only a superuser manages users |
| 7 | `auth.firstRole` | start | the first of `auth.roles` | The role of the first superuser |
| 8 | `auth.apiTokenPrefix` | start | `fb_pat` | TinyCld: `tc_pat` |
| 9 | `auth.issuerName` | start | the host of the public URL | The TOTP issuer and the mail texts |
| 10 | `auth.urls.reset` | start | none | Template with `{token}` after `#` |
| 11 | `auth.urls.verify` | start | none | |
| 12 | `auth.urls.emailChange` | start | none | |
| 13 | `auth.urls.invite` | start | none | |
| 14 | `auth.urls.setup` | start | none: the bare token is printed | |
| 15 | `auth.urls.oauthReturn` | start | none: a web provider flow is `not_configured` | |
| 16 | `auth.urls.oauthReturnNative` | start | none: a native provider flow is `not_configured` | A private-use scheme with a period |
| 17 | `auth.accessTokenSeconds` | start | 600 | 60 to 3600 |
| 18 | `auth.refreshGraceSeconds` | start | 60 | 0 to 120. The window of each refresh candidate, and the late window (section 8). It must be at least 2 × the client's refresh timeout (25 s) + 10 s. The server cannot check this rule |
| 54 | `auth.refreshPreviousMaxSeconds` | start | 604800 | 0 to 2592000. The cap of an open anchor, from its rotation (section 8) |
| 19 | `auth.sessionIdleDays` | start | 30 | |
| 20 | `auth.sessionMaxDays` | start | 180 | |
| 21 | `auth.sessionKeepDays` | start | 30 | Ended rows |
| 22 | `auth.eventKeepDays` | start | 365 | 1 year |
| 23 | `auth.passwordMinLength` | start | 12 | Never below 8 |
| 24 | `auth.argon2.memoryKiB` | start | 19456 | At least 19456 |
| 25 | `auth.argon2.iterations` | start | 2 | At least 2 |
| 26 | `auth.argon2.lanes` | start | 1 | |
| 27 | `auth.hashConcurrency` | start | 2 | 1 to 16 |
| 28 | `auth.throttle.accountFailures` | start | 10 | In `windowMinutes` |
| 29 | `auth.throttle.addressFailures` | start | 30 | In `windowMinutes` |
| 30 | `auth.throttle.windowMinutes` | start | 15 | |
| 31 | `auth.throttle.mailsPerHour` | start | 3 | For one address |
| 32 | `auth.resetMinutes` | start | 30 | |
| 33 | `auth.verifyHours` | start | 24 | |
| 34 | `auth.emailChangeMinutes` | start | 30 | |
| 35 | `auth.inviteDays` | start | 7 | |
| 36 | `auth.otp.enabled` | start | false | |
| 37 | `auth.otp.minutes` | start | 10 | At most 10 |
| 38 | `auth.mfa.verifyMinutes` | start | 5 | The pending step |
| 39 | `auth.mfa.enrolMinutes` | start | 15 | The pending step |
| 40 | `auth.stepUpMinutes` | start | 10 | |
| 41 | `auth.impersonation.minutes` | start | 60 | At most 60 |
| 42 | `auth.impersonation.notice` | start | true | A mail to the target |
| 43 | `auth.apiTokens.defaultDays` | start | 90 | |
| 44 | `auth.apiTokens.maxPerUser` | start | 50 | |
| 45 | `http.csp` | start | the policy of section 11.2 | Added sources for each directive |
| 46 | `requireMfa` | org | false | R50, `auth settings set` |
| 47 | `--env-file` | flag only | `<data>/.env` | Section 24.1 |
| 48 | `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` | env or .env only | none: the stored secret | Section 20.1. A secret |
| 49 | `auth.app.scheme` | start | none: no hand-off to the app | `[a-z][a-z0-9+.-]*`, 2 to 64 characters, lower-cased; not a web or system scheme (section 15.2). Set with row 50 or not at all |
| 50 | `auth.app.link` | start | none | Section 15.2. `{page}` one time, `{server}` at most one time, no other brace, no `#`; the scheme of row 49 |
| 51 | `auth.throttle.packageSessions` | start | 30 | Class K: package-session starts, ensures and proof-code mails, by client address, in 15 minutes. 1 to 100000 |
| 52 | `auth.throttle.packageCodesPerEmail` | start | 5 | Class K: proof-code mails for one email, in `windowMinutes`. 1 to 1000 |
| 53 | `auth.packageSessions.maxPerUser` | start | 1000 | The most live package sessions of one user and one package (R21 of section 22b). A start at the cap ends the oldest (reason `replaced`). 1 to 100000 |

There are 54 settings. `AuthSettings::KEYS` has the 50 start-time keys of them (the rows 1, 2, 4 to 45, and 49 to 54) and the two keys of the operator functions. Fixed values, not settings: 6 digits and 5 tries for a code; the TOTP parameters; 10 recovery codes; the setup lock (5 tries, 10 minutes); the 5-minute and 1-hour write intervals of `last_used_at`; the provider flow's 10 minutes and 60 seconds; the class T and class G limits; the class K limit by target user (10 email-proof starts in 15 minutes, `PACKAGE_STARTS_PER_TARGET`), the shortest `ttlMs` of a package session (5 minutes, `MIN_PACKAGE_TTL_MS`) and the longest TTL of an email-proof code (15 minutes).

## 25. Client API changes

The client package gets no UI. It gets `@ferrobase/client/auth`.

```ts
const auth = createAuth({ url: 'https://app.example.com', storage })   // storage: see below
const connection = connect({ url, auth })                              // `userId` is removed
```

- **The token source.** `connect` takes `auth`: an `Auth` object, or a function `(reason: 'connect' | 'refused') => Promise<string | null>` for a script (an API token is `() => token`). The connection calls it before each `hello`. `null` means "signed out": the connection waits, with no socket, until the source reports a change.
- **`ready`.** The connection exposes `connection.user` (`{id, role}`) and `connection.auth` (`{kind, mfa, scopes, package, reason}`) from `ready`. `kind` can be `package` (section 22b); `package` and `reason` are null for each other kind.
- **The session views.** `SessionView` (the `session` of a session answer, R6 and `auth.session`) is `{id, kind, mfa, provedAt, package, reason}`. `SessionKind` is `'user' | 'api_token' | 'impersonation' | 'package'`. The row of R9 (`SessionRow`) has `package` and `reason` too. Each of the two is `string | null`.
- **A session from an app route (section 22b).** `auth.adoptSession(answer)` takes the session answer that the route of a package gave (from `ctx.auth.sessions.start`) and becomes signed in with it, as a sign-in does. A browser answer has no `refreshToken`: Rust set the refresh cookie on the answer of the route. A native answer has one, and it goes into `storage`. An answer with a missing or wrong field throws `TypeError`, which names the field and never a value. A sign-out or a sign-in that comes while it writes rejects with `signed_out`. `isSessionAnswer` and `sessionAnswerProblem` of `auth/http.ts` hold the one check of the shape.
- **Storage.** On web, the refresh token is in the cookie and the access token is in memory; `storage` is not used. On native, `secureStorage({ platform: Platform.OS })` of `@ferrobase/client/auth/native` keeps the refresh token in the OS key store through `react-native-keychain` (Keychain, Keystore), under one key for each server URL. Tokens never go to AsyncStorage or `localStorage`. On iOS each item is `AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY` (not in a backup that another device restores). On Android the key is in `SECURE_HARDWARE` where the device has it; else the item takes the best level of the device, and the option `onWarning` gets one warning (default `console.warn`) (review of Task 18). The app gives the platform because the package does not import React Native. On iOS the storage never calls `getSecurityLevel` of `react-native-keychain` 11.0.0: its spec names the method, but the iOS module lacks it, and the call ends the app (G46). A platform other than `ios` or `android` throws when the storage is made.
- **Change to part 5b's native modules (ruling R-h):** `react-native-keychain` joins the native modules of the store binary (the version checked on npm is 11.0.0; it needs React Native 0.82 or later, and the fixture has 0.88). The owner's choice of round 3, the OS key store, stands; only the module changes. `expo-secure-store`, which the owner named first, is an Expo module: it needs the package `expo` and Expo's autolinking, and the native projects of One use the autolinking of the React Native CLI, with no Expo. The native module set is what the app links; no file lists it. The fingerprint changes, so each app needs a new store binary one time.
- **State.** `auth.state` is `unknown`, `signedOut`, `pending` (a pending step), `signedIn` or `signingOut` (review of Task 17: from the first step of a sign-out until its local part ends; no token is given then, and a new `connect` is refused with `signed_out`). A sign-out never waits for the network or for a store (review of Task 18): R4 (or R5) runs in the background, and the result of `signOut()` comes when the state is `signedOut`. Its `server` promise gives the server's answer; its `storage` promise gives the writes of the stores (the mark, the refresh token, `lastUserId`), which run after the local part, in order after each earlier store write. A store failure is in `storage` (`stored: false`, `error`); it never rejects `signOut()` and never keeps `signedIn`. A mark that the store did not keep stays in memory only (`markInMemoryOnly: true`). A session answer (R1, R3) is dropped when a sign-out or another sign-in came while its request or its store write ran: a store write that was done then is taken back. Each route call has a network timeout, `requestTimeoutMs` of `createAuth` (default 30 s). Each read or write of a store has a timeout, `storageTimeoutMs` (default 10 s; review of Task 19): then it fails with `storage`, and the store operations after it run. `accessToken()` gives null, never a store error, when a sign-out or a sign-in came while its renewal ran. `secureStorage` does not keep a failed read of the security level: the next write reads it again. `auth.user` and `auth.session` hold the last session answer. `auth.subscribe(listener)` reports each change. A close 4003 sets `signedOut`.
- **Hooks for the offline queue of part 2c (ruling R-d).**
  - `auth.lastUserId` is the id of the last signed-in user. The client keeps it between starts, in a store that is not for secrets (web: `localStorage`, key `ferrobase.user.<16 hex of the URL's SHA-256>`; native: the same key in the key store). It is not a secret. An offline cold start reads it to open the queue of that user before the first refresh answers.
  - `auth.onSignOut(listener)` registers a function that `signOut()` and `signOutAll()` call before they drop the tokens. Part 2c registers its queue's `signOut()` there, which drops the queued writes of the user. A sign-out also clears `lastUserId`.
  - A close 4003, and an `invalid_refresh`, set `signedOut` but do not call the listeners and do not clear `lastUserId`: the queue stays (spec 2c). A sign-in of another user changes `lastUserId`; 2c decides what its queue does then.
- **Refresh.**
  - At start, `auth` calls R3 one time (web: the cookie; native: the stored token). `invalid_refresh` is `signedOut`. With no stored token and no `lastUserId` (a first visit), it calls nothing and the state is `signedOut` (plan Task 18: a browser reports the 401 answer of R3 as a console error).
  - `auth.accessToken()` gives a token that is valid for at least 60 s more. While the socket is open, it gets a new one with the `token` frame, which does not rotate. With no socket it calls R3.
  - One refresh runs at a time in a process. On web, the refresh runs under `navigator.locks` (`ferrobase-refresh`) where the browser has it, so two tabs do not rotate at the same time. A browser with no locks has a residual risk (section 29b).
  - R3 has a timeout of 25 s (`REFRESH_TIMEOUT_MS`), or `requestTimeoutMs` when that is shorter. After a lost answer the client sends the request one time more. When both fail because of the network, it waits 5 s, 15 s, 45 s, then 60 s (each ±20 %) before the next request. A success or a sign-in resets the wait.
  - `refresh_superseded` does not sign the user out. With a stored token, the client reads it again and sends a newer one one time. Else the call rejects with a `TypeError` and the state stays `signedIn`.
  - A close 4002 or 4003 of a socket whose session is not the current one never signs out the current session. The connection connects again with the current session (G163).
  - While the key store does not have the last value that the client asked it to keep, a read gives that value. A sign-in that the key store refuses leaves no token and signs out (G153).
  - `auth.fetch(input, init)` adds the bearer header and, on `token_expired`, gets a new token and tries one time more. A package's HTTP calls use it.
- **Helpers.** One function for each route group; each returns the route's answer or throws a `FerrobaseError` with the route's code:
  `signIn`, `verifyMfa`, `startMfaEnrol`, `confirmMfaEnrol`, `disableMfa`, `newRecoveryCodes`, `signOut`, `signOutAll`, `reauth`, `changePassword`, `requestPasswordReset`, `confirmPasswordReset`, `requestEmailVerification`, `confirmEmailVerification`, `requestEmailChange`, `confirmEmailChange`, `inspectInvite`, `acceptInvite` and `setup` (both keep the session answer as `signIn` does), `tokenFromLocation(hash)` (the `token` of a link's fragment, for the app's page; also a function of the module), `requestOtp`, `verifyOtp`, `startProvider`, `finishProvider`, `unlinkIdentity`, `listSessions`, `endSession`, `listApiTokens`, `createApiToken`, `revokeApiToken`, `revokeAllApiTokens`, `impersonate`, `stopImpersonation`, `events`, `config`, `updateProfile`, and `auth.admin.*` for section 12.7.
- **The audit log (2026-12-22).** `auth.admin.events(filter)` calls R48. A superuser reads each event; a manager reads the manager view (section 23.1). `filter` is `{user?, event?, since?, until?, before?, limit?}` (`EventFilter`); `since` and `until` are times in milliseconds. `EventFilter.event` and `EventRow.event` have the type `AuthEventName`: the union of the 59 names of `EVENTS` (with `session.package_start`, `user.created`, `user.demo_set` and `user.demo_cleared` of section 22b), which a Rust test compares with the list. The types are in the leaf module `@ferrobase/client/auth/events` (no imports), and `@ferrobase/client/auth` exports them again. The declaration file of server code (`client/src/server.d.ts`) reads them from the leaf module for `ctx.auth.events` (`AuthContext`, in `RouteContext` and `RpcContext`).
- **Provider helpers.** `startProvider` makes the PKCE pair, keeps the verifier (web: `sessionStorage`; native: memory), calls R34 and opens the URL (web: `location.assign`; native: `Linking.openURL`). `finishProvider(url)` reads the fragment and calls R37. Details of plan Task 35: the client package does not import React Native, so a native app gives `open: systemBrowser(Linking)` of `@ferrobase/client/auth/native`; with no `open` and no `location`, `startProvider` refuses with `invalid_request` before R34. `native` (R34) is true in React Native (`navigator.product`), and an option can set it. The verifier, the purpose and `returnTo` of R34 are kept for one flow (a new start replaces them). When `open` throws, they go (review 36, item 3). With no kept verifier, `finishProvider` throws `invalid_token`. A URL that is not `returnTo`, then `#` and a fragment, throws `invalid_token` before the verifier is taken, so the flow stays (review 36, item 1: another app or page can make any URL). Else the verifier goes at that `finishProvider`, right or wrong. `#error=invalid_token` throws that code, and each other `#error=` value throws `provider_error` (review 36, item 2); a URL with no code throws `invalid_token`. On web, after a finish whose URL is the page's `location.href`, `history.replaceState` removes the fragment, so the used code is not in the address bar or the history (review 36, item 4). `finishProvider` also takes `totp` or `recoveryCode` for the `reauth` of a user with TOTP (R37). `link` and `reauth` send the bearer; `sign_in` and `invite` keep the session answer as `signIn` does.
- **Impersonation.** `impersonate(user)` keeps the superuser's own session and puts the impersonation token in memory in front of it; `connect` then uses that token. `stopImpersonation()` calls R4 with it and goes back. `auth.impersonating` is the target (or null); `auth.user` stays the superuser, and the helpers of the auth object keep the own session. At each start and stop a connection closes its socket and connects again at once with the new token; a write with no answer ends with `closed` (it is not sent again as the other user); a connection with an offline queue stops (`other_user`), as the queue is of its own user. A close 4003 of an impersonation session ends the impersonation only: the connection goes back to the own session (plan Task 31). `stopImpersonation()` sends R4 with `credentials: 'omit'`, and R4 with an impersonation bearer ends only that session: it does not read or clear the refresh cookie, which in a browser is the superuser's own (review 31, item 1). The target sees a live impersonation session in its own R9 list and can end it with R10 (review 31, item 4: accepted; the target can see that support acts as it).
- **Tests (`@ferrobase/client/testing`).** `server.adopt(answer)` gives an `AdoptedSession`: a `SignedIn` whose bearer is `answer.accessToken`, with `answer`, and `refresh()` (R3 with the refresh token of a native answer; it rejects for a browser answer, which has none). `server.fetch(path, { origin: true })` sends the app's own `Origin` (the server's URL), as a page of the app does, so a route that starts a session answers with the refresh cookie. The `fetch` of Node (undici) sends `Sec-Fetch-Mode: cors`, which marks a browser: a start from it with no allowed `Origin` is `origin_refused`. A test of the native path sends its request with `node:http`.
- **Errors.** `unknown_user` is removed from the client. New permanent stops: none; `invalid_token` two times in sequence and 4003 give `signedOut`, which is a state, not an error.
- **The example app** gets a sign-in page and an invite-accept page of its own (app code), in the place of `?user=`. `e2e/start-server.sh` makes its users with `ferrobase auth create-user` before `serve`.

## 26. CLI commands and the control socket

### 26.1 The rule

Production cannot stop to change a user or a setting (the owner's answer). So each CLI command that changes state works while the server runs:

- **A server runs:** the command sends its request to the server through the control socket. The server makes the change through its normal path: the system write on the writer (change capture, `_seq`, subscribers), the hub (sockets close as section 29a says), the ended-session set, and the audit event, with the actor `cli`.
- **No server runs:** the command takes the data-directory lock, opens the database itself, and calls the same functions of `ferrobase-auth` with the actor `cli`. The next start reads the result.
- The CLI decides in this order. It connects to `<data>/control.sock`. If that works, it uses the socket. If there is no socket file or nothing listens, it takes the lock and works directly. A file at that path that is not a socket (what a crash left) also means "no server" (review of Task 11, item 4); a symbolic link at that path is refused with `storage`, and nothing is written. If the lock is held and the socket does not answer, it fails with `server_unreachable` and writes nothing: it never writes beside a server.
- The CLI reads the uid of the server through the peer credentials of the socket before it sends the request (review of Task 11, item 5). A server that is not of the CLI's own uid or root gets nothing: the CLI fails with `forbidden`.
- With no `--app`, the direct path writes a `warn` line: it uses the default password rules and roles. With no public URL (`--public-url` or `FERROBASE_HTTP_PUBLIC_URL`), it fails with `invalid_request`, and the message names `--public-url` (review of Task 11, item 6).
- **Authority.** Access to the data directory is the authority. There is no sign-in, no token and no step-up, so the path also works for recovery when no superuser can sign in. This is not a new power: a person who can write the data directory can already change the database and read the key file.

### 26.2 The control socket

- A Unix domain socket, `<data>/control.sock`, with mode 0600. The server makes it after it holds the data-directory lock and before the HTTP listener opens. It removes a socket file of an earlier process first (the lock proves that no other server uses it), and removes its own at a clean exit.
- The server also reads the uid of the peer (`peer_cred`). A peer that is not the server's own uid or root gets `forbidden`. The server reads its request line first (in the 10 s of a request) and drops it, then answers and closes (the ruling after Task 12): a close with unread bytes resets a Unix socket on Linux, and the client would get no answer. The `busy` answer does the same.
- **One request for each connection.** The client sends one line of JSON, at most 397 312 bytes (part 1e-1: 6 bytes for each of the 65 536 bytes of a secret value, as a control character is escaped, and 4 096 bytes for the rest), that ends with a line feed. The server sends one line of JSON and closes. A request that is not complete after 10 s is closed (`timeout`; a relative wait of the `Timer`, so a change of the wall clock does not stretch it). At most 8 connections are served at a time; the next one waits (it is not accepted until a place is free). Bytes after the line feed are `invalid_request`, and a key given two times in one object is `invalid_request`.
- **The write of an answer (review of Task 11, item 7).** An answer whose write does not end at once (its client does not read) keeps its place only while the accept loop does not need one: when all 8 places are taken and the loop waits for one, such a connection is dropped with no answer. A write that ends at once is never dropped. This is a bound by the places, not by a time.
- **Accept errors (review of Task 11, item 3).** An accept error that says that the process has no free descriptor (`EMFILE`, `ENFILE`, `ENOBUFS`, `ENOMEM`) never makes the loop accept again at once. The loop keeps one reserve descriptor: it closes it, takes the waiting connection, answers it `busy`, and opens the reserve again. With no reserve, the loop waits until a control connection or a busy answer ends, or for 1 s on the server's clock (review of Task 12, item 3: a descriptor that another part of the process frees sends no event), and then tries the accept again; the loop never stops for good. Another accept error loses only its own connection.
- The server binds in a new directory `<data>/control.sock.d` with mode 0700, sets the mode 0600 of the socket there, renames it to `<data>/control.sock`, and removes the directory. No other user can reach the directory, so no link can take the place of the socket between the bind and the change of the mode (review of Task 11, item 5). At SIGINT or SIGTERM `serve` stops and removes the file.
- **A long data path (the ruling after Task 18, and the review of Task 19; the owner can veto).** A socket path has a platform limit (`sun_path`: 104 bytes on macOS and the BSDs, 108 on Linux, with the NUL). The server and the CLI decide from the **canonical** data path whether `<data>/control.sock.d/socket` fits, so they agree whatever path each was given (a relative path, a link). When it does not fit, the server binds in the first short private directory that it can use, in this order: a private directory of the user (`$XDG_RUNTIME_DIR/ferrobase` on Linux, `~/Library/Caches/ferrobase/s` on macOS), then `/tmp/ferrobase-<uid>/` (another local user can make that one first, so it is the last choice). It makes the directory with mode 0700, and skips a symbolic link, a directory of another owner, a directory with a group or other bit, and a directory whose socket path is too long. The name of the socket is the first 16 bytes of the SHA-256 of the data directory's canonical path, in hex, with `.sock`; the lock of the data directory keeps one server on it. The socket gets mode 0600, and the server writes its path to the pointer file `<data>/control.sock.path` (mode 0600, a new file and a rename). The CLI uses the pointer only when it names the socket of this data directory (the name from its canonical path) in one of the same directories: a copied data directory keeps the pointer of another one, and the CLI then ignores it. A link is refused, and the named socket's directory must be owned by the CLI's uid or root and have no group or other bit. When each directory is refused, `serve` starts with no control socket, writes one warning, and writes the cause to `<data>/control.sock.refused`; the CLI then answers `server_unreachable` with that cause. A clean exit removes the socket, the pointer file and the cause file; a start removes those of an earlier process. `serve` never stops only because the path is long.

```json
{"v":1,"op":"user.disable","args":{"user":"01JEXAMPLE0000000000000001"}}
{"ok":true,"result":{"user":{"id":"01JEXAMPLE0000000000000001","disabled":true},"sessionsEnded":2}}
{"v":1,"op":"settings.set","args":{"key":"requireMfa","value":true}}
{"ok":false,"error":{"code":"last_superuser","message":"the last superuser cannot be disabled"}}
```

| Op | Args | Result |
|---|---|---|
| `ping` | | `{version, protocol, pid}` |
| `user.create` | `{id?, email, name?, username?, role, superuser?}` and one of `password`, `passwordHash`, `invite: true` | `{user, created, invite?}` |
| `user.set_password` | `{user, password}` | `{sessionsEnded}` |
| `user.set_role` | `{user, role}` | `{user}` |
| `user.set_superuser` | `{user, on}` | `{user}` |
| `user.disable`, `user.enable` | `{user}` | `{user, sessionsEnded}` |
| `user.delete` | `{user}` | `{}` |
| `user.reset_mfa` | `{user}` | `{sessionsEnded}` |
| `user.end_sessions` | `{user}` | `{sessionsEnded}` |
| `session.token` | `{user, refresh?}` | `{accessToken, expiresAt, refreshToken?}` |
| `key.rotate` | | `{kid}` |
| `key.rotate_master` | `{toEnv?, key?}`: `key` (base64url of 32 bytes) is required with `toEnv` and refused without it | `{rewrapped}`: the count of values; never a key |
| `provider.set` | `{id, kind, name?, issuer?, clientId, clientSecret?, apple?, scopes?, enabled?, force?}` | The provider, with no secret. A disable, a new issuer, a new kind, or a new client id of Microsoft or Apple: `last_sign_in_method` unless `force` when the provider is the only sign-in method of a user (section 20.2) |
| `provider.remove` | `{id, force?}` | `{}`. As R53: `last_sign_in_method` unless `force` when the provider is the only sign-in method of a user |
| `provider.list` | | `{providers}` |
| `settings.get` | | `{requireMfa}` |
| `settings.set` | `{key, value}` | `{key, value}` |
| `events.list` | `{user?, event?, since?, limit?}` | `{events}` |
| `secret.set` | `{key, value}` (part 1e-1; `value` is scrubbed from the request line the CLI keeps) | `{key, source, updatedAt, updatedBy, hiddenBy, unknown, empty}`: `source` is `database` for a set (`hiddenBy` names an env that hides it); `empty` is true when the env value in use has no text; never the value |
| `secret.remove` | `{key}`: a registered key, or a key that has a stored row | `{removed}` |
| `secret.list` | | `{secrets}`: each secret key, and each stored row of a key that the server does not read (`unknown`); never a value |

- `user` is an id or an email. The checks of the routes apply, except the check of the actor: the password rules, the name rules, `conflict`, `invalid_role`, and the last-superuser guard.
- **Errors.** The socket's own codes: `invalid_request` (not one line of JSON, a missing field), `unsupported_version` (`v` is not 1), `unknown_op`, `too_large`, `timeout`, `forbidden` (the uid of the peer). An op answers the codes of section 11.3 that fit it (`not_found`, `conflict`, `weak_password`, `invalid_email`, `invalid_username`, `invalid_role`, `last_superuser`, `busy`, `provider_error`, `storage`), and `key.rotate_master` with `toEnv` has `key_marker_failed` (section 10). The CLI has more, which it makes itself: `server_unreachable`, `server_running` (`reset-secrets` beside a server) and `forbidden` (a socket whose server has another uid).
- A request can hold a password or a client secret. The server never logs a request line. The audit event holds the op and no secret.
- `reset-secrets` is not an op: it needs a stopped server (section 10).

### 26.3 The commands

Each command takes `--data <dir>` and `--json`, and never prompts. The direct path (no server) also reads `--app <dir>` (its `package.json` gives the start-time settings, such as the roles and the password rules), `--public-url <url>` (the issuer of the tokens of `auth token`; also `FERROBASE_HTTP_PUBLIC_URL`) and `--env-file <path>`, with the sources of section 24.1; through the socket the server's own settings apply (Task 11). The direct path runs the pending core migrations (with the checksum check of `serve`), `install`, and `Auth` with no sockets, and opens the database with the core schema only: it writes only `users` and the private tables. `--since` of `auth events` is in milliseconds since 1970. The value of `settings set` is read as JSON (`true`), else as text. A secret comes from stdin or a file, never from an argument. The exit code is 0 for success and 1 for an error; with `--json` the error is the JSON of the socket. "Both" means: through the socket when a server runs, else directly (26.1).

| Command | Does | Mode |
|---|---|---|
| `ferrobase auth create-user --email <a> --role <r> [--id <ulid>] [--name <n>] [--username <u>] [--superuser] (--password-stdin \| --password-hash-stdin \| --invite)` | Makes a user. `--password-hash-stdin` takes an Argon2id PHC text. `--invite` prints an invite token and link. It is idempotent: a user with this email and the same values is success; other values are an error with no change (N7) | Both |
| `ferrobase auth set-password --user <id or email> --password-stdin` | Sets the password, ends the user's sessions and deletes the user's open mail tokens. On an invited user it is an admin act: the user becomes active with no R20 (the ruling after Task 23). On a user with the demo marker it is `demo_user_password` 409: only the seed of the user sets its password (section 22b) | Both |
| `ferrobase auth set-demo --user <id or email> (--package <name> \| --clear)` | Sets or clears the demo marker `users.demo_package` (section 22b), with the actor `cli`. The control op is `user.set_demo` (`{user, package}`; `package` null clears). `--package` and `--clear` together is a usage error | Both |
| `ferrobase auth set-role --user <u> --role <r>`; `set-superuser --user <u> (--on \| --off)`; `disable --user <u>`; `enable --user <u>` | The user operations of R43, with the actor `cli`. `set-role` to a manager role or the first role, and `set-superuser --on`, of a user with the demo marker are `demo_user_role` 409 | Both |
| `ferrobase auth delete-user --user <u> [--transfer-to <id or email>] [--options <json>] [--dry-run]` | The user delete of R44 with the offboard of section 6c, with the actor `cli`. It prints `{reassigned, packages, dryRun}`. With no server it fails with `offboard_unavailable`: only the server runs the offboard of the packages | Running server only |
| `ferrobase auth reset-mfa --user <u>` | Deletes the TOTP enrolment and the recovery codes, also of a superuser; ends the sessions | Both |
| `ferrobase auth end-sessions --user <u>` | Ends each session of the user | Both |
| `ferrobase auth token --user <id or email> [--refresh]` | Makes a session with the method `cli` and prints an access token (and a refresh token with `--refresh`), for tests and scripts. It writes the event `token.cli` | Both |
| `ferrobase auth rotate-key` | Section 10 | Both |
| `ferrobase auth rotate-master-key [--to-env --key-out <file>]` | Section 10 | Both |
| `ferrobase auth reset-secrets --yes` | Section 10 | Stopped server only |
| `ferrobase auth provider set <id> --kind <oidc\|github> [--issuer <url>] --client-id <id> (--client-secret-stdin \| --client-secret-file <path>) [--name <n>] [--scopes <s>] [--enabled \| --disabled] [--force]`; `provider remove <id> [--force]`; `provider list` | The provider rows of R51 to R53 | Both |
| `ferrobase auth settings get`; `settings set <key> <value>` | The org settings of section 24.2 | Both |
| `ferrobase auth events [--user <u>] [--event <e>] [--since <time>] [--limit <n>]` | Reads `_auth_events` | Both |
| `ferrobase serve` | New: `--public-url`, `--trusted-proxy`, `--env-file`, `--set`. Removed: `--insecure-dev-auth`, `--dev-user` | |

On the direct path, the commands make their `users` changes with the system write, so `_seq` and the tombstones are correct for the next start.

The seat rule (section 6b): through the socket, `create-user` (also `--invite`), `set-role`, `set-superuser --on` and `enable` can fail with `seat_refused` (the app's message; the CLI prints `error: seat_refused: <message>` and exits with 1) or `seat_check_failed`. On the direct path the rule does not run, and these commands print `seat rule not checked: server not running` to stderr before the write when the server code has a seat rule.

## 27. Crates

Versions are the newest stable versions on crates.io on 2026-12-10.

| Crate | Version | Why | Stage |
|---|---|---|---|
| `argon2` | 0.6.0 | Argon2id and the PHC text (RustCrypto; it brings `password-hash` 0.6) | 2 |
| `ed25519-dalek` | 3.0.0 | Signs and verifies the access token. 1c writes the JWT itself (three base64url parts, one fixed algorithm), so no code selects an algorithm from a token | 1 |
| `hkdf` | 0.13.0 | The sub-keys | 1 |
| `hmac` | 0.13.0 | Keyed hashes, TOTP | 1 |
| `sha1` | 0.11.0 | TOTP only. (`Cargo.lock` has 0.10.7 through a dependency) | 7 |
| `sha2` | 0.11.3 | The workspace has 0.10. `hkdf` and `hmac` 0.13 need `digest` 0.11, so 1c raises the workspace's `sha2` | 1 |
| `chacha20poly1305` | 0.11.0 | Encryption at rest (XChaCha20-Poly1305) | 1 |
| `subtle` | 2.6.1 | Constant-time comparison | 1 |
| `zeroize` | 1.9.2 | Clears secrets in memory | 1 |
| `getrandom` | 0.4.4 | Random bytes from the OS (in `Cargo.lock` at 0.4.3) | 1 |
| `data-encoding` | 2.11.1 | base64url, base32, Crockford-like alphabets (in `Cargo.lock`) | 1 |
| `unicode-normalization` | 0.1.26 | NFKC for names and passwords | 2 |
| `ipnet` | 2.12.3 | `--trusted-proxy` ranges and address prefixes | 1 |
| `url` | 2.5.9 | The public URL and the templates (in `Cargo.lock`) | 1 |
| `reqwest` | 0.13.5 | The HTTPS client for providers; `default-features = false`, with `rustls`, `json` and `form`; redirects off | 11 |
| `jsonwebtoken` | 12.0.0 | Verifies ID tokens (RS256, PS256, ES256, EdDSA, JWK input) and signs Apple's client secret; the feature `rust_crypto`, no default features | 11 |

Not used, and why: `openidconnect` 4.1.0 (large; it also brings `oauth2`; the checks of section 20.3 are a short list); `totp-rs` 6.0.0 (TOTP is about 30 lines over `hmac` and `sha1`); `rand` (`getrandom` is sufficient); a rate-limit crate and a cookie crate (the sliding window and one `Set-Cookie` line are small).

Checks for the plan: `reqwest`'s `rustls` feature brings `aws-lc-rs`, which has a C build (the workspace builds C already, for SQLite); the plan measures the binary size with it. `jsonwebtoken` 12 and `ed25519-dalek` 3 state a minimum Rust of 1.88 and 1.85; the workspace is at 1.97.

Client: `react-native-keychain` 11.0.0 (native only; section 25; ruling R-h).

## 28. Tests that prove it

Each row is a security property and the test that fails when the property breaks. "Server test" is a Rust integration test against a real server on a temporary directory. "Client test" is vitest against a real server.

### Tokens and sessions

| Property | Test | It fails when |
|---|---|---|
| A refresh token works one time | `refresh_rotates`: refresh with A gets B; B is used; after the late window, A gets `invalid_refresh` | An old token still gets a session |
| Reuse ends the session | `refresh_reuse_ends_session`: refresh with A gets B, and B gets C; after the late window, a request with A ends the session; then C is refused too, an open socket of the session closes with 4003, and the event `session.reuse` exists | Reuse is refused but the thief's token still works |
| The grace time does not sign a user out | `refresh_grace`: A again inside the window gets the same pair as the first answer (cookie: the same cookie again), and no event | A lost answer signs the user out |
| Each window has a replay limit for each channel | `grace_allows_one_replay`, `grace_replays_per_channel`: one replay more than the channel allows gives a new candidate | Racing tabs sign a user out, or replays have no limit |
| A lost answer keeps the session, and a dead pair ends it | The G114 tests in `tests/sessions.rs`, `tests/socket.rs` and `client/tests/auth-refresh.test.ts`: reissue, first confirmed wins, dead pairs, the late window, the cap, the limits, the access token checks on each path | A lost answer signs the user out, or two holders keep the session |
| The family catches old tokens | `reuse_after_two_rotations_ends_the_session`: after two confirmed rotations, A ends the session, and the newest token is refused | A thief who rotates two times keeps the session |
| A made-up token ends nothing | `an_old_generation_is_reuse_only_when_its_secret_verifies`: after 60 rotations, made-up tokens of generations 0, 5, 30, 59, 60 and 61 are `invalid_refresh` and the session goes on; a real token of generation 3 ends it, and its family key is erased | A person who knows a session id ends the session |
| Reuse detection holds over a master key rotation | `rotate_master_key_keeps_reuse_detection`: after a rotation the current token refreshes, and a verified token of generation 0 from before the rotation is reuse and ends the session | A thief who holds an old token is not caught after a rotation |
| A token of another server is refused | `access_token_claims`: a token with another `aud`, `iss`, `typ`, `alg` (`none`, `HS256` with the public key as the secret), an unknown `kid`, a changed payload, or a past `exp`: each is `invalid_token` or `token_expired`, on HTTP and in `hello` | One claim is not checked |
| The limits end a session | `session_limits`: with a test clock, a refresh after 30 idle days and after 180 days is refused, and the socket closes | A session lives for ever |
| The dev mode is gone | `hello_needs_token`: a `hello` with `userId` and no token is `invalid_message`; `serve --insecure-dev-auth` is an unknown argument | The old path is still in the binary |
| The socket takes no cookie | `socket_ignores_cookie`: an upgrade with a valid refresh cookie and a `hello` with no token gets no `ready` | A cookie authenticates a socket |

### Revocation reaches sockets

One test for each row of the table in section 29a. Each test holds an open, subscribed socket (and, where the row says so, a second session and an API token connection), does the event through its route, and requires: the close event with its close code (the test waits on the event, with no limit of time); no `change` frame after the close; an HTTP call with the old access token is `session_ended`; a `hello` with the old access token is refused.

| Property | Test | It fails when |
|---|---|---|
| Each event closes the sockets that the table names, and no other | `revoke_<event>` for: sign-out, sign-out everywhere, password change (the changing session stays open), password reset, disable, delete, role change (4004, then a snapshot with the new role), MFA reset, session end by the user, session end by a manager, API token revoke, the end of the actor session of an impersonation | A path ends rows and forgets the hub |
| A user change by another path also closes | `users_commit_closes_sockets`: a system write that sets `disabled` or `role` with no call of the auth functions closes the sockets | The hub depends on the caller, not on the commit |
| A revoke survives a restart | `ended_set_after_restart`: end a session, restart, use its access token before `exp`: refused | The set is not built again at start |
| A new `hello` cannot race a revoke | `hello_races_revoke`: 1 000 runs of a `hello` and a session end at the same time; never an open socket for an ended session after both return | The index and the session read are in the wrong order |

### Enumeration and limits

| Property | Test | It fails when |
|---|---|---|
| One answer for each sign-in failure | `sign_in_answers_equal`: an unknown name, a wrong password, a user with no password and a disabled user with a wrong password give byte-equal bodies and the same status | A message differs |
| The same work for each case | `sign_in_hashes_once`: a counter in the hash function reads exactly 1 for each of the four cases. No test asserts a time: the measured hash time is a number in the facts file | An unknown name returns with no hash |
| A mail request tells nothing | `reset_request_answers_equal` and `otp_request_answers_equal`: a known and an unknown address give equal answers; the answer comes before the lookup (a hook that blocks the lookup does not delay the answer); the mail limit does not change the answer | The answer or its time depends on the user |
| The throttle works by account and by address | `throttle_account`, `throttle_address`: the 11th failure for one account and the 31st for one address get 429 with `Retry-After`; an unknown name counts; a correct sign-in during the window is still refused | A counter is missing |
| `X-Forwarded-For` is not trusted by default | `forwarded_for_needs_trusted_proxy`: with no `--trusted-proxy`, 31 failures with 31 different header values hit the address limit; with it, the right-most address that is not trusted counts | A client avoids the limit with a header |
| The hash queue has a bound | `hash_queue_bound`: 40 sign-ins at once: at most 2 hashes run, 32 wait, the others get `busy` | A burst uses memory without a limit |
| The log holds no secret | `no_secret_in_logs`: run each flow with marked values; the log lines, `_auth_events` and the error bodies hold no password, token, code or unknown name | A secret reaches a log |

### CSRF and the cookie

| Property | Test | It fails when |
|---|---|---|
| A cookie route needs an allowed origin | `csrf_refresh`: R3 and R4 with a valid cookie and (a) a foreign `Origin`, (b) no `Origin`, (c) `Sec-Fetch-Site: cross-site`, (d) `Content-Type: text/plain` or a form type: each is refused, and the session is not rotated and not ended | One check is missing |
| The cookie has each attribute | `refresh_cookie_attributes`: the `Set-Cookie` line has `__Host-`, `Path=/`, `Secure`, `HttpOnly`, `SameSite=Strict`; a browser request never gets `refreshToken` in the body | The refresh token is readable by a script |
| No cookie on plain HTTP | `no_cookie_on_plain_http`: with `--public-url http://192.168.1.5:8080`, a sign-in with an `Origin` is `insecure_transport` | A token goes over plain HTTP |
| The page cannot be framed, and has a CSP | `html_headers`: each HTML answer has the three headers; the app setting cannot add `'unsafe-inline'` to `script-src` | A header is lost |
| A browser test | e2e `auth.spec.ts`: a page of another origin posts a form and a `fetch` to R3 with the user's cookie present; the session is the same after | The server checks work only in unit tests |

### MFA

| Property | Test | It fails when |
|---|---|---|
| A pending token is not a session | `pending_is_not_a_session`: a pending token as a bearer on each route of section 12 and in `hello`: each is refused; a `mfa_verify` token on R25 and R26 is refused | A flag check is missing |
| No path skips the second factor | `mfa_no_bypass`: a user with TOTP signs in by password, OTP, a provider (the test provider) and an invite accept: each answers Pending, never Session; R3 with no session is refused; the reset flow gives no session and keeps the enrolment | A method forgets rule 1 |
| A code works one time | `totp_no_reuse`: the same code two times, and two requests at once: one session | `last_step` is not checked in the write |
| The window is ±1 step | `totp_window`: with a test clock, the codes of steps −1, 0 and +1 pass, and −2 and +2 fail; the RFC 6238 test vectors pass | The window is wider |
| 5 wrong codes end the step | `pending_tries`: the 5th wrong code ends the step; the correct code then fails | A code can be guessed without a limit |
| A recovery code works one time | `recovery_one_use`: a second use fails; the event and the notice exist; R28 ends the old set | A code is not marked |
| A recovery code is stored with a password hash, and a check hashes one code | `recovery_storage`: each `hash` is an Argon2id PHC text with its own salt; the database file holds no code text. `recovery_hashes_one_code`: the counter of the hash function reads 1 for a correct code, a wrong code, an index with no row and a used code; the answers for the last three are byte-equal | A check costs 10 hashes, or the answer shows which index exists |
| The policy cannot be removed | `require_mfa`: with the setting on, a user with no enrolment gets `mfa_enrol`; R27 is `mfa_required` | The org rule has a hole |
| A superuser's MFA is reset only by a superuser, with a record | `mfa_reset_of_a_superuser`: a manager who is no superuser gets `forbidden` for a superuser target; a superuser with a proof of 11 minutes gets `reauth_required`; a superuser with step-up passes: the TOTP row and the recovery codes of the target are gone, each session of the target ends and its socket closes with 4003, the event `mfa.reset` holds the actor, and the target gets the notice mail; R46 on the own id is `forbidden` | A stolen manager session removes a superuser's second factor, or a reset leaves no trace |
| Step-up is checked | `step_up_each_route`: each `step` route, with a proof of 11 minutes, is `reauth_required`; a refresh does not renew the proof; R8 with the password and no TOTP code, for a user with TOTP, fails | A sensitive route works with an old proof |

### Impersonation

| Property | Test | It fails when |
|---|---|---|
| Only a superuser with step-up starts it | `impersonate_who`: a manager, a superuser with an old proof, an API token with `admin` and an impersonation session are refused | The gate is wide |
| A superuser is never a target | `impersonate_target`: a superuser target and a disabled target are `invalid_target` | Privilege can move sideways |
| It cannot touch credentials | `impersonation_route_list`: each route of section 12 except R4, R6 and R9 is `not_allowed` (the test reads the route table, so a new route is covered); R9 shows one row; the `token` frame is refused | A new route forgets the check |
| It ends in time and with the actor | `impersonation_ends`: the token fails after 60 minutes (test clock); the end of the actor session closes its socket with 4003; there is no refresh token and no cookie | It outlives its limit |
| Each write has a record | `impersonation_commits_marked`: each commit of the session has a row of `_impersonation_commits`; a commit of another session has none; the start, the stop and the notice mail exist | A write has no actor |
| Rules see the truth | `impersonation_rule_values`: a rule on `session.kind` sees `impersonation`, and `user.id` is the target's | A rule cannot refuse impersonation |

### API tokens and scopes

| Property | Test | It fails when |
|---|---|---|
| A scope takes rights away | `scope_read_only`: a `read` token cannot write (`insufficient_scope`); a `write` token cannot subscribe; neither calls an admin route | A scope is not checked on one path |
| `admin` needs a superuser | `scope_admin`: a member cannot make an `admin` token; the token of a user who lost `superuser` is refused | The scope outlives the flag |
| A token cannot grow | `api_token_limits`: with a token: R30, each `step` route, R33, R9 and R12 are refused | A token makes a token |
| A revoke is immediate | `api_token_revoke`: after R31 the next HTTP call fails and the open socket closes; the same for expiry (test clock), R32, a disable | A token works after its end |
| Only the hash is stored | `api_token_storage`: the database file holds no token text; the list never has the secret | A database copy gives tokens |
| The prefix is the app's | `api_token_prefix`: with `tc_pat`, a new token starts with `tc_pat_`; a `fb_pat_` token is refused | The setting is ignored |
| A password change keeps tokens | `api_tokens_survive_password_change` | The Q11 decision is lost |

### Other properties

| Property | Test | It fails when |
|---|---|---|
| No client writes `users` | `users_not_writable`: a `write` to `users` (each field, `superuser` and `role` first) is `rule_denied` for a member, a manager and a superuser | A rule opens the table |
| Private fields are private | `users_field_rules`: a member's snapshot of another user has `id` and `name` only; a manager's has all; a filter on `email` by a member matches as null | A field read rule is wrong |
| A manager acts strictly below the own role | `manager_strictly_below`: with TinyCld's settings, for each pair of roles and each of R40 to R47: an admin can act on a member and a guest, and gets `forbidden` for an admin and an owner; an owner can act on an admin, and gets `forbidden` for an owner; no manager gives the own role or a higher one; no manager sets `superuser` or acts on a superuser; nobody changes the own role | Privilege can rise, or move sideways |
| A superuser can do each operation | `superuser_over_superuser`: with two superusers, one demotes the other (R43 `superuser: false`), disables the other and deletes the other; each works, the sockets of the target close as section 29a says, and each has an event | A superuser cannot remove a bad superuser |
| The last superuser stays | `last_superuser_guard`: with one enabled superuser, R43 `superuser: false`, R43 `disabled: true`, R44, and the same three through the control socket and through the CLI with no server: each is `last_superuser` and changes nothing. The exception: the CLI delete with no server is `offboard_unavailable` (section 6c), and also changes nothing. A disabled second superuser does not count. Two requests at once that each remove one of two superusers: exactly one passes | The org can lock itself out |
| Mail tokens work one time and expire | `mail_token_one_use`, `mail_token_expiry`, `mail_token_replaced` for each kind | A link works two times |
| A reset keeps MFA and ends sessions | `reset_effects` | A reset is a way around MFA |
| The setup route closes | `setup_once`: two requests at once make one superuser; then `not_found`; 5 wrong tokens lock for 10 minutes; the token is not in the log output. `the_setup_lock_is_per_client_address`: the lock holds one address (an IPv6 /64), and another address makes the first superuser | A second person takes the server; a stranger keeps the setup closed |
| A provider links only by issuer and subject | `oidc_no_email_link`: an ID token with the email of a user and `email_verified: true`, and a new subject, gets `identity_not_linked`, and makes no user | An email claim opens an account |
| The ID token is checked | `oidc_id_token_checks`: against a test provider in the process, one test for each check of section 20.3 (a wrong `iss`, `aud`, `nonce`, signature, `alg: none`, an HMAC algorithm, an old `exp`) | One check is missing |
| The flow belongs to its starter | `oauth_flow_binding`: R36 with another browser's cookie, a used `state`, a wrong `clientVerifier` in R37, a code used two times, and a `link` exchange with another user's bearer: each fails | A flow can be moved to a victim |
| The secrets are not in the database | `secrets_wrapped`: the database file holds no TOTP secret, signing key or client secret in clear; a start with another master key fails | A database copy signs tokens |
| The master key rotates with no restart | `rotate_master_key_online`: a server holds a signed-in user with an open socket, a user with TOTP, a provider with a stored client secret, and an API token. `ferrobase auth rotate-master-key` runs beside it. Then, on the same process: the socket is open and gets the next commit; the old access token and a refresh work; a new access token verifies; a TOTP sign-in works; a provider sign-in (the test provider) works; the API token works; `secret.key` holds a new key and no `secret.key.new` is left; a restart with the new key works, and a start with the old key fails. `rotate_master_key_rolls_back`: one sealed value is damaged; the rotation fails, no row and no file changed, and the server still works with the old key. `rotate_master_key_crash_window`: a start with `secret.key.new` beside `secret.key`, before and after the commit, finds the key that matches | A rotation signs users out, loses enrolments, or leaves a database that no key opens |
| Key rotation keeps sessions | `rotate_key`: a token of the old key works for its life; new tokens have the new `kid`; a refresh works | A rotation signs users out |
| Rule values match in SQL and in memory | The differential test of part 1b gets `session.mfa` and `session.kind` | The two evaluators disagree |

### The control socket and the settings sources

| Property | Test | It fails when |
|---|---|---|
| A change through the socket goes through the normal path | `control_disable_closes_sockets_and_audits`: a user holds an open, subscribed socket and an access token. `ferrobase auth disable --user` runs beside the server. Then: the socket closes with 4003; an HTTP call with the token is `session_ended`; the change of `users.disabled` reaches another subscriber as a `change` frame of a new commit; `_auth_events` has `user.disabled` with the actor `cli` | The CLI writes the database beside the server |
| The same for a role and a session | `control_role_change_reconnects` (4004, then a snapshot with the new role); `control_end_sessions`; `control_reset_mfa` | One op forgets the hub |
| A setting changes live | `control_settings_set`: `auth settings set requireMfa true` beside the server; the next sign-in of a user with no enrolment answers `mfa_enrol`; the event `mfa.required_changed` has the actor `cli` | The server reads the setting only at start |
| Only the owner of the data directory can call | `control_socket_file`: the file is in the data directory with mode 0600; a start replaces a file of an earlier process; a clean exit removes it. `control_peer_uid`: the check function refuses another uid and accepts the own uid and root | Another local user changes users |
| A bad request changes nothing | `control_bad_requests`: no JSON, two lines, an unknown op, `v: 2`, a line of 65 KiB, and a request that never ends (with a test clock): each gets its code or a close, and no row changes | The parser trusts its input |
| With no server, the CLI works directly | `cli_without_server`: `create-user`, `disable` and `settings set` with no server; the rows have `_seq` and tombstones as a system write gives; the events have the actor `cli`; a server that starts then serves the result | Recovery needs a server |
| The CLI never writes beside a server | `cli_lock_held_no_socket`: a process holds the lock and has no socket; the command exits 1 with `server_unreachable`, and the database file is unchanged | Two writers |
| No secret in a log | `control_no_secret_in_logs`: `set-password` and `provider set` through the socket; the log has no password and no client secret | A request line is logged |
| The order of the sources | `settings_precedence`: one key set in each of the five sources; the test removes the sources one at a time from the top and reads the value in force each time | A lower source wins |
| Env names | `settings_env_names`: the name of each key of the table of section 24.3 is made by the rule; an unknown `FERROBASE_AUTH_*` name stops the start | A typing error is ignored |
| A secret is never in `package.json` | `secrets_not_in_package_json`: `package.json` with a `secretKey` or a provider `clientSecret`, and `--set` with one: the start fails and names the key | A secret is in the repository and the bundle |
| `.env` is not served and not bundled | `env_file_rules`: a `.env` inside the app directory or the prebuilt directory stops the start; a mode of 0644 stops the start; `GET /.env` and `GET /x/.env` are 404, not the SPA fallback; a build of an app with a `.env` in its directory has no value of the file in its output; only `FERROBASE_` names are read, and the process env does not change | A secret reaches a browser |

## 29. Checks of the research's numbers

The research quotes numbers from memory. Each was checked against the source on 2026-12-10.

| # | Source | The research says | The source says | Effect |
|---|---|---|---|---|
| 1 | OWASP Password Storage Cheat Sheet | Argon2id at least 19 MiB, 2 iterations, 1 lane; or 46 MiB, 1 iteration | The same: `m=19456, t=2, p=1` and `m=47104, t=1, p=1` (and three sets with less memory) | Correct. No change |
| 2 | OWASP ASVS 5.0, 6.2.1 and 6.2.9 | At least 8 characters; 15 with no second factor (it gives this to NIST); at least 64 allowed | 8 at least, and 15 "strongly recommended" for each case; 64 at least | Correct. The default of 12 is above the minimum and below the recommendation |
| 3 | OWASP ASVS 5.0, 6.5.5 and 6.5.4 | A code out of band lives at most 10 minutes | 10 minutes at most; and at least 20 bits (6 digits are sufficient) | Correct. `auth.otp.minutes` cannot go above 10 |
| 4 | OWASP ASVS 5.0, 6.5.2 | Recovery codes "stored hashed" | A lookup secret with less than 112 bits must be stored with a password hash and a salt. A plain hash is correct only from 112 bits | **Correction.** 50-bit codes with a plain hash would not conform. The owner's answer: each code is stored as an Argon2id hash with its own salt, and a clear index digit selects the one row, so a check runs one hash (section 18). This conforms to 6.5.2 |
| 5 | RFC 6238, sections 5.2 and 6 | "A window of one step before and after" | 5.2 recommends "at most one time step" for the network delay, which is one step back. Section 6 permits a drift limit forward and backward and names no number | **Correction.** ±1 is Ferrobase's choice (D22), not the RFC's number. ASVS 6.5.5 gives a TOTP code a life of 30 s at most; with ±1 a code can pass up to 60 s after its step |
| 6 | RFC 6238, sections 4.1, 5.1, 5.2 | SHA-1, 30 s, 160 bits, one use | SHA-1 is the default; 30 s is recommended; the key should have the length of the HMAC output (160 bits); a second use "MUST NOT" be accepted | Correct |
| 7 | RFC 9700, section 2.1.1 | "PKCE for each client" | PKCE is a MUST for a public client and RECOMMENDED for a confidential client; S256 is the only method that does not show the verifier | **Correction.** Ferrobase is a confidential client of each provider and uses PKCE in each flow, so the design does not change |
| 8 | RFC 9700, sections 2.1.2 and 2.4 | "No implicit grant and no password grant" | The implicit grant is a SHOULD NOT. The password grant is a MUST NOT | **Correction** of the wording. Ferrobase uses neither |
| 9 | RFC 9700, sections 2.2.2 and 4.14.2 | Rotation with reuse detection, or sender-constrained; and "RFC 9700 warns" about rotation with no grace time (D7, option C) | The first part is correct (a MUST for a public client). The RFC has no grace time and no such warning in the text that was read, and it names no lifetime in numbers. At a reuse it revokes the active refresh token | **Correction.** The grace time of 60 s (30 s before G114), 10 minutes, 30 days and 180 days are Ferrobase's choices. The grace time is a small step away from strict rotation; D7 accepts it. Ferrobase ends the whole session at a reuse, which is more than the RFC |
| 10 | RFC 9700, section 2.1 | An exact match of the redirect URI | Exact string match, except the port of a localhost URI of a native app | Correct. Ferrobase registers one fixed URI |
| 11 | RFC 8252, sections 5, 7.1, 8.4, 8.12 | A native app uses the system browser; the code comes back "through its URL scheme" | An external user agent is a MUST, an embedded one a MUST NOT. A private-use scheme must be a reversed domain name, and a scheme with no period should be refused | Correct, with one addition: the native return template must have a period in its scheme (section 15.2) |

Two more facts, not numbers of those sources:

- **Correction: the cookie path.** The research (D9) gives the cookie the prefix `__Host-` and the path `/api/auth`. A browser refuses a `__Host-` cookie whose path is not `/`. The decision names `__Host-`, so this spec uses `Path=/`. The browser then sends the cookie with each same-site request; the server reads it in R3 and R4 only.
- RFC 9700 was read to character 100 000 of 124 665 (the sections quoted above are in that part). NIST SP 800-63B was not in the list and was not checked.

## 29a. Revocation: each event and its effect (D12)

| Event | Sessions | Sockets | Pending steps | API tokens | Other |
|---|---|---|---|---|---|
| Sign-out (R4) | This session ends | Its sockets close, 4003 | | | An impersonation session that it started ends |
| The user ends a session (R10) | That session ends | 4003 | | | |
| Sign-out everywhere (R5); a manager's R47 | Each session of the user ends, also each impersonation session on the user | 4003 | All end | Stay; with `apiTokens: true` all are revoked and their sockets close | |
| Password change (R12) | Each session except the one that made the change | 4003 for those | All end | Stay | A notice mail |
| Password reset (R14) | Each session of the user | 4003 | All end | Stay | MFA stays; no sign-in; a notice mail |
| Refresh-token reuse | That session | 4003 | | | The event `session.reuse` |
| The idle or absolute limit | That session | 4003 at the next trim (at most 1 hour late); a refresh is refused at once | | | |
| User disabled (R43, the control socket, the CLI) | Each session of the user, also impersonation on and by the user | 4003, also the sockets of API tokens | All end | Revoked, by the trigger on each path (review 28, item 2): a re-enable does not bring them back | A refresh is refused |
| User deleted (R44, R57, the control socket, the CLI, server code) | All end; the rows stay as ended | 4003 | Deleted | Deleted | The `users` row stays as "deleted" (section 6a); its `group_members` and `app_passwords` rows go; the offboard of section 6c hands over or removes the rows of the packages; other rows of the app stay |
| Role change (R43, the control socket, the CLI) | Stay | 4004: the client connects again; the new `hello` reads the new role; each subscription takes a snapshot | | Their sockets also get 4004 | |
| `superuser` removed | Stay; each impersonation session that the user started ends | 4003 for the impersonation sockets | | `admin` tokens are refused | |
| MFA reset by a manager (R46) or the CLI | Each session of the user | 4003 | All end | Stay | A notice mail |
| MFA enabled by the user (R26), or proved again in a session (R8 with the second factor) | Stay; `mfa_at` of the acting session changes | 4004 for that session when its `mfa` changed | | | |
| MFA disabled by the user (R27) | Stay; `mfa_at` of each session of the user is cleared (review 30, item 1) | 4004 for the acting session and each session whose `mfa` was true | | | |
| API token revoked or expired | | The token's sockets close, 4003 | | That token | |
| Signing key rotated | Stay | Stay | | | Old access tokens verify for 60 minutes |
| `reset-secrets` | All end | (the server is stopped) | All end | Stay | TOTP and provider secrets are deleted |
| A package is removed (section 22b) | Each package session of that package ends (`package_revoked`) | 4003 | | | |
| The demo marker of a user is cleared or changed (section 22b) | Each demo-proof session of the user and the old package ends (`demo_cleared`) | 4003 | | | |
| A package start at the cap `auth.packageSessions.maxPerUser` | The oldest package session of the user and the package ends (`replaced`) | 4003 | | | |
| A route that started a session fails, or its answer does not carry the session | That session ends (`route_failed`) | | | | No cookie goes |

An HTTP request with the access token of an ended session is refused at once through the ended-session set (section 9.4), not after 10 minutes.

## 29b. Risks

- **The existence leaks of the data core** stay (the owner accepts them for now; section 2). A user can learn that a value of a unique index is in use (`conflict`), that a row id is in use (an insert), and that a row exists that the user cannot change (`rule_denied` against `not_found`). With auth, the caller is a known user, but class G does not count socket frames, so a signed-in user can test many values. No unique index holds a private `users` field (section 5.1), so the leaks do not reach emails or usernames.
- **Hidden fields that change are seen through `_version`** (ruling of the Task 5 review; the owner can veto). Each signed-in user reads each `users` row (`id`, `name`), so a member's snapshot or resume delta of another user's row gets a new `_version` when only a field that the member cannot read changed (`email`, `role`, `disabled`, `superuser`). The member learns that something changed, not what. It is the same class as the existence leaks above, and it is in the "later" list of section 2. The code does not change in 1c.
- **An MFA reset by a superuser** lets one stolen superuser session, with step-up, remove the second factor of each other superuser. The event and the mail to the target are the signals.
- **The master key rotation with `--to-env`** leaves a server that restarts only with the new env value. The `--key-out` file holds the key before the rotation starts, and a start without the variable names it. A crash between the commit and the marker leaves the old `secret.key`: that start fails with the message of another key, and the new key is in the `--key-out` file.
- **The size of the part.** 53 routes and 11 stages are much more than 1a or 1b. The stages are ordered so that the work can stop after each one with a server that works.
- **A script on the page (D9).** A script that runs in the app's origin can use the session while the page is open, also through `auth.accessToken()`. It cannot copy the refresh token. Packages are full trust and run in that origin. The CSP is the defence.
- **A missed revoke path.** The property "each event closes the right sockets" depends on a table. The tests of section 28 read the same table; a new event with no row there is the gap.
- **The setup token** is in the server's stderr. A person with access to it before the owner takes the server (D20).
- **The capture mailer.** Until part 1e no deployment sends mail. `captured-mail.jsonl` holds live links and tokens; it is 0600, and the trim does not empty it. An operator must not copy it.
- **The master key.** A backup that holds `secret.key` and the database holds everything. A lost key costs each TOTP enrolment and each provider secret.
- **Counters in memory.** A restart, and the zero-downtime restart, forget the throttle and the setup lock. An attacker who can cause restarts gets more tries.
- **The throttle maps** drop their oldest keys when they are full. A flood of names from many addresses can push a victim's counter out. Class G and the hash queue still bound the work.
- **A previous refresh token lives longer (G114).** Until the owner's new pair is confirmed, a stolen previous token works up to the cap (7 days by default), not only for the grace time.

  | A thief with the previous token | Result |
  |---|---|
  | Uses it inside the window | The same pair as the owner, with no signal |
  | Uses it after the owner confirmed | Inside the late window: nothing, and one event. After it: the session ends |
  | Uses it before the owner confirmed, after the window | Inside the cap and below 3 reissues: a new candidate. The first side to use its pair wins; the next use of the other side ends the session. Else the session ends |
  | The owner never comes back | The thief keeps the session to its idle and absolute limits, when the thief takes it within the cap |

- **After a master key rotation** the sealed pair is gone. A use of the anchor inside the window makes a new candidate, and the event has `cause: "master_rotation"`. This applies inside the cap, with a cap above 0, and below 3 reissues. Else the session ends.
- **A browser with no `navigator.locks` (G114).** Racing tabs, or a delivered copy of an aborted request, can leave the cookie jar on one candidate while a tab confirms another one. The jar then has a dead token, and the next refresh ends the session: a sign-out on web. The Web Lock path prevents this. The server has no cheap fix.
- **The provider flow** is a new attack surface with an outbound HTTP client. The issuer URL comes from a superuser; the client follows no redirect and reads HTTPS only, but it can reach an internal HTTPS host that the superuser names.
- **Apple and Microsoft** each differ from the generic client in one point (section 20.1). A change on their side breaks one provider, not the others.
- **GitHub** has no ID token. The identity depends on one HTTPS call and on GitHub's numeric id.
- **Impersonation writes** look like the target's to each other user. Only the audit tables tell the truth, and no UI shows them in 1c.
- **Safari and `Secure` cookies on `http://localhost`.** Chromium and Firefox accept the `__Host-` refresh cookie on `http://localhost` and on `http://127.0.0.1`. WebKit (Playwright's, on Linux) refuses it on both. Real Safari was not checked; a refusal is likely. So local web development on Safari needs dev TLS, the README says so, and the browser tests run on Chromium.
- **The inline scripts of the web build.** `index.html` of part 5a has four inline scripts. The policy of section 11.2 holds the SHA-256 of each, which the server computes from the built file. A change of the build changes the hashes with no other work.
- **A trigger that calls a function of the connection.** The insert guard of section 5.5 calls `ferrobase_auth_scope()`, which only Ferrobase's writer has. A plain `sqlite3` shell can read `users` and update a name, but its insert into `users` fails with "no such function".
- **The inline-script check** of section 11.2 can show that the 5a build needs a change for the CSP.
- **Each test of 2a and 2b** that sends `userId` changes. The test support gets one helper that makes a user and a token, so the change is mechanical, but it is large.
- **A new store binary** is necessary for each native app, because the native module set changes.
- **The control socket** gives each power over users to a process that can open it. The mode 0600, the directory and the uid check are the only guards. A deployment that gives the data directory to a group gives away the server.
- **The `.env` file** holds secrets in clear. The mode check and the place outside the app directory are the guards. A backup of the data directory holds it, as it holds `secret.key`.
- **A new set of recovery codes** runs 10 hashes in the queue, and sign-ins wait behind it for about 0.3 s.
- **Memory.** Two hashes use 38 MiB. The provider stage adds a TLS client. Measured in plan Task 37 on brokkr (the facts file, part C): 147 MiB at rest, 153 MiB with 100 sockets, and 187 MiB after 6 bursts of 40 sign-ins at once: the 512 MiB goal is met. The release binary is 103 MB (+17.6 MB for 1c). Before the fix of section 13 (each hash slot keeps its memory), the bursts took the server to 1.12 GiB.

## 30. Questions for the owner

### 30.1 The answers of the owner (2026-12-10)

| # | Question | Answer | Where |
|---|---|---|---|
| 1 | The order of roles for managers | A manager acts on, and gives, only roles strictly below the own role. A superuser can do each operation, also on another superuser. The last superuser cannot be removed, demoted or disabled | Section 6 |
| 2 | How long auth events are kept | 1 year (365 days) | Sections 23 and 24 |
| 3 | Recovery codes and ASVS 6.5.2 | Argon2id for each code, with a short index prefix, so that a check hashes one code | Sections 18 and 29 |
| 4 | Second-factor state that does not come from TOTP | Accepted: no "does its own MFA" mark for a provider; `session.mfa` of an impersonation session is false | Sections 20.2 and 21 |
| 5 | Does an invite prove the address? | Accepted: `email_verified` at accept only when the invite was mailed to the user's own address | Section 16.1 |
| 6 | The place of app settings | A flag, then the process env, then a `.env` file, then `package.json`, then the default. Env names `FERROBASE_<SECTION>_<KEY>`. Secrets only from env, `.env` or a file | Section 24 |
| 7 | CLI commands while the server runs | The CLI talks to the running server through a control socket in the data directory. With no server it opens the database | Section 26 |
| 8 | The superuser and the rules | Accepted: on the sync socket a superuser is under the rules; the bypass waits for sub-project 7 | Section 2 |

### 30.2 New questions

1. **A superuser's MFA reset of another superuser.** D23 says that the CLI is the only path to reset the MFA of a superuser. Answer 1 says that a superuser can do each operation on another superuser. The first draft of this question kept D23. **The owner's second answer:** a superuser can reset the MFA of another superuser through R46, with step-up, an event and a mail to the target. This replaces D23's CLI-only rule for this one operation (section 19.4).
2. **The master key while the server runs.** **The owner's second answer:** `rotate-master-key` runs while the server runs, through the control socket; the server encrypts the rows again in one write transaction and swaps the key in memory (section 10). `reset-secrets` stays a command for a stopped server.
3. **Tests with a time in them.** **The owner's second answer:** decision P3 of the plan is accepted. The tests of section 28 use the hash counter and wait on events; none asserts a time.
4. **The existence leaks of the data core** are accepted for now and are in the "later" list (sections 2 and 29b).

### 30.3 Rulings after the pre-flight review of the plan (2026-12-10; the owner can veto)

| Ruling | Contents | Where |
|---|---|---|
| R-a | 1c shares protocol 6 and schema `formatVersion` 5 with the lanes that are not merged; the numbers are read again at the merge | Sections 9.1, 22a |
| R-b | `User` gets `session`; server code that acts as a user has the kind `server` and `mfa` false | Section 22a |
| R-c | The last-superuser guard is a trigger; server code cannot write `superuser`, `disabled`, `email` or `username`; the reaction to each `users` commit ends the sessions in auth, not only the sockets | Sections 5.5, 6, 9.4 |
| R-d | The client keeps the last user id for an offline cold start; `signOut()` calls the queue's `signOut()`; a 4003 keeps the queue | Section 25 |
| R-e | `auth-1c` is rebased onto `origin/main` before Task 1 | The plan |
| R-f | A change of a user reaches auth by triggers and the table `_auth_changes`, which the writer empties after each write path; not by the change capture | Sections 5.2, 9.4 |
| R-g | The shape check skips an explicit list of the core's private objects; `install` checks its objects and makes them again | Section 5.2 |
| R-h | The native key store is `react-native-keychain`, not `expo-secure-store` | Sections 25, 27 |
| R-i | `recursive_triggers` is ON in the writer; at the merge with 3a, one authorizer chains the guard of 1c and the checks of 3a | Section 5.5 |

R-f to R-i came after Task 1 found three facts false (the facts file, B5, B7, B17) and a hole in the guard (B20).

**The reading of R-c is decided (the owner, 2026-12-10; decision P11 of the plan).** A change of `role` by each path, server code included, keeps the sessions and closes the sockets with 4004 (D12). Only `disabled` true, a delete, and the removal of `superuser` end sessions, each as section 29a says: `disabled` and a delete end the sessions of the user; the removal of `superuser` ends the impersonation sessions that the user started. Re-enabling a user and granting `superuser` have no effect in section 29a, so they write no row to `_auth_changes`: its four kinds are `role`, `disabled`, `superuser_removed` and `deleted`.

### 30.4 The questions of the first draft

This text is the record of what the owner answered. Where an answer of 30.1 differs from a recommendation below, the answer and the sections above are in force.

1. **The order of roles for managers.** D3 says "admin cannot change owner", but a role is free text with no order. This spec adds `auth.roles` (highest first) and the rule "a manager acts only on a user at or below the own role, and gives only a role at or below the own role". With it an admin can change another admin. Recommendation: accept this rule. The other option is "strictly below", where an owner cannot change another owner without a superuser.
2. **How long are auth events kept?** The round 3 decision (with D8) says "auth audit 1 year". D29, option A, accepted in round 5, says 400 days. This spec uses 400 days as the default of `auth.eventKeepDays`. Recommendation: 400 days, so that a review after one year still finds the whole year.
3. **Recovery codes and ASVS 6.5.2.** D22 fixes 10 characters (50 bits), "stored as hashes". ASVS 5.0 requires a password hash with a salt for a lookup secret below 112 bits. This spec stores HMAC-SHA-256 with a key that is not in the database: a database copy alone cannot test guesses, but a copy with the key can, fast. Recommendation: keep D22 with the keyed hash and record the difference from ASVS. The options are Argon2id for each code (10 hashes for one check, in the hash queue) or codes of 23 characters (115 bits) with a plain hash.
4. **Second-factor state that does not come from TOTP.** Two cases. (a) D25's recommendation lets an admin mark a provider as "does its own MFA". This spec does not build the mark: the app's MFA applies after each provider sign-in. Recommendation: leave the mark out of 1c; with it, `session.mfa` would be true on the provider's word. (b) An impersonation session: is its `session.mfa` true or false? This spec sets it to false, so a rule that requires MFA hides those rows from support. Recommendation: false; a rule author can add `eq(session.kind, 'impersonation')` where support must read.
5. **Does an invite prove the address?** D18 says that it does. But D19 gives the link to the manager in each answer, so an accept does not prove that the person reads that mailbox. This spec sets `email_verified` at accept only when the invite was sent by mail (`sendMail: true`) to the user's own address, and else leaves it false; R15 lets the user verify later. Nothing in 1c requires a verified address. Recommendation: accept this.
6. **The place of app settings.** The decisions say "app setting" and name no place; the design gives "configuration: a file and env" to part 1e. This spec puts app settings in `"ferrobase": {"auth": {…}}` of the app's `package.json`, puts `requireMfa` in the database (`_settings`), and keeps deployment values as flags. Recommendation: accept; part 1e can move the keys to its configuration file with the same names.
7. **CLI commands while the server runs.** The commands that change a user (`create-user`, `set-password`, `disable`, `reset-mfa`, …) are refused while a server holds the data directory, because a write from a second process does not reach the hub and its sockets. So the recovery of a lost superuser needs a stop of the server. `auth token`, `rotate-key`, `provider` and `events` work beside a server. Recommendation: accept for 1c; sub-project 7 makes the CLI call the admin API of the running server.
8. **The superuser and the rules.** The design says that a superuser token reads each collection (line 480, under the admin API). In 1c the flag opens the routes of section 12.7 and impersonation; on the sync socket a superuser is under the rules, with the own role, as each user. Recommendation: keep the bypass for sub-project 7, as a function of the admin API and not of the socket.

## 31. Stages of the work

Each stage ends with a server that builds, passes its tests and has no half-open path. The plan follows this order.

| # | Stage | Contents |
|---|---|---|
| 1 | Base | The crate `ferrobase-auth`. The master key, the sub-keys, encryption at rest, signing keys, `rotate-key`. A clock-driven timer. The system write. The generated migration for the `users` columns, the `$managerRoles` marker, the private tables and triggers of `install`, and the guards of section 5.5. `--public-url`, `--trusted-proxy`, the client address. The router of `/api/auth` with the error form, the CSRF checks and class G. The CSP headers, with the inline-script check. The settings reader with its five sources, the `.env` rules, and `_settings` |
| 2 | Passwords and sessions | Argon2id with the queue and the rules. Sign-in names. Sessions, the access token, the refresh token with rotation, grace and reuse. R1 to R11; step-up with the password (R8, section 19.3). Classes A and T. The audit table and its events. The trim task. The control socket, and the CLI commands for users, sessions and events on both paths (section 26) |
| 3 | The protocol | The next protocol version: `hello.token`, `ready.user` and `ready.auth`, the `token` frame, the close codes 4002 to 4004. The `Authenticator` trait. The hub's index and its three functions, the reaction to `users` commits, the ended-session set. `--insecure-dev-auth` and `--dev-user` are removed. Each Rust test and each script moves to tokens |
| 4 | The client | `@ferrobase/client/auth`: the token source, the state, refresh, `auth.fetch`, the web path and the native path with `react-native-keychain`. The example app's sign-in page. The client tests and the browser tests move to tokens. The revocation tests |
| 5 | Managers, invites, setup | Section 6 with `auth.roles`. R39 to R44 and R47. Invites (R19, R20). First-run setup (R21) and the setup token. `create-user --superuser` and `--invite` |
| 6 | Mail flows | The `Mailer` and the capture mailer. URL templates. Reset, verification and email change (R12 to R18, R45). Class M. The notices |
| 7 | TOTP and the MFA policy | TOTP, recovery codes, the pending step, R24 to R28. `requireMfa`, R49 and R50, `auth settings`. Step-up with the second factor. R46 and `reset-mfa` |
| 8 | Email OTP | R22 and R23, and OTP as a proof in R8 |
| 9 | API tokens | The table, the prefix setting, R29 to R32, the scopes on the socket and on the routes |
| 10 | Rule values and impersonation | `session.mfa` and `session.kind` (`formatVersion` 5, the fingerprint, the differential tests). Impersonation (R33), its limits and its records |
| 11 | Providers (last) | The HTTPS client. The generic OIDC client with discovery; Google, Microsoft, Apple. GitHub. R34 to R38, R51 to R53, `auth provider`. The native flow. The provider path of invites and of step-up. A test provider in the process |

After stage 11: the design document gets the new state of "Auth" and of the protocol version, part 5b's native modules get `react-native-keychain`, and this spec gets its section "Changes made during the build" (done in plan Task 37: section 32).

## 32. Changes made during the build

Each line is one ruling of the build that changed the first text of this spec. The sections above hold the rule as it was built; the plan's "Corrections" and the ledger of the build give the details. The owner can veto each ruling that says so.

| When | The change | Section |
|---|---|---|
| Facts of Task 1 (B5) | A change of `users` reaches auth by triggers and `_auth_changes`, not by the change capture (ruling R-f) | 5.2, 9.4 |
| Facts of Task 1 (B7) | The shape check skips an explicit list of private objects (ruling R-g) | 5.2 |
| Facts of Task 1 (B17) | The native key store is `react-native-keychain`, not `expo-secure-store` (ruling R-h) | 25, 27 |
| Facts of Task 1 (B20) | `recursive_triggers` is on in the writer, so `INSERT OR REPLACE` runs the last-superuser trigger (ruling R-i) | 5.5 |
| Facts of Task 1 (B9, B14) | The CSP holds the SHA-256 of each inline script of the web build; the browser tests run on Chromium only, because WebKit refuses the `__Host-` cookie on plain HTTP | 11.2, 29b |
| Task 6 | No foreign key from a private table to `users`: the delete trigger deletes the private rows | 5.2 |
| Review of Task 7 | The test route exists only with the feature `test-routes`; the binary never has it | 11 |
| Review of Task 8 | The common list holds 100 000 passwords and each long entry of the top million; one map of class M for each target address (accepted risk); a fair share of the hash queue for each name and address | 13, 14.2 |
| Review of Task 9 | A refresh family with one replay in the grace time; `verify_access` bounds the token life; R4 ends each presented session; a disable ends the sessions at once | 7.1, 8, 12.1, 29a |
| Reviews of Tasks 10 and 11 | The access token has the claim `knd`; the family key (HMAC of the generation) replaces the table of refresh hashes, so a made-up old token ends no session | 7.1, 8 |
| Review of Task 11 | The data directory is private (0700 and 0600); a data directory of another owner stops the start | 1 |
| Task 12 | The master key swaps on the writer, in the transaction of the rotation; a rotation seals the family keys again | 10 |
| Review of Task 12 | `rotate-master-key --to-env` needs `--key-out`; the marker file; an extended ACL on macOS stops `serve` unless `--allow-acl` | 10, 1 |
| Review of Task 13 | `hello` and the `token` frame check the session's absolute and idle limits | 8, 9 |
| After Task 17 | A stale disable is bound by the session sequence `_session_seq` | 5.2, 9.4 |
| Review of Task 17 | A sign-out never waits for the network or a store; each route call has a timeout | 25 |
| After Task 18 | A long control-socket path binds in a short private directory, with a pointer file | 26.2 |
| After Task 20 | The checks of the actor and the target of a manager's act run inside the write transaction | 6 |
| Review of Task 21 | The lock of setup by class S is an accepted risk; the CLI path is the way around it (replaced 2026-12-22: the lock is per client address) | 16.2 |
| Review of Task 22 | Each change of trust ends each open mail token; mails go through a bounded queue | 15.1, 15.3 |
| Review of Task 23 | R45 keeps `revoke_all`; the CLI's `set-password` activates an invited user | 15.3, 15.4 |
| Review of Task 25 | The wrong second-factor codes of a user are counted in `_totp`, across a restart, and a right password never clears them; R26 with a bearer counts its tries and needs step-up | 14.2, 18 |
| Review of Task 26 | Each step route of a TOTP user needs `mfa_at >= proved_at`; a recovery code opens the lock | 19.3, 14.2 |
| After Task 27 | A locked R2 stays refused for each password; the ways out are the mail reset and the MFA reset | 14.2 |
| Review of Task 27 | R22 makes dummy rows for unknown addresses, with the same work and no mail job | 14.1, 17 |
| Review of Task 28 | A disable revokes the user's API tokens; the API token prefix has 2 to 16 characters | 22 |
| After Task 29 | The lookups of R22 are bounded: 32 in all, 4 for each client | 17 |
| Review of Task 30 | `session.mfa` is true only while the user still has the factor; R27 clears it on each session and closes its sockets with 4004 | 22a |
| Review of Task 31 | R4 with an impersonation bearer ignores the refresh cookie; each write of an impersonation session must have its mark | 21, 25 |
| After Task 32 | R53 needs `force` when the provider is the only sign-in method of a user; such a user keeps the account and gets a password by the mail reset | 20.2 |
| Review of Task 33 | A provider `reauth` is allowed for a user with a password; a forced removal ends the sessions of the users that it marks | 19.3, 20.2 |
| Review of Task 34 | A link counts only when its provider is enabled and its issuer is the provider's; a new issuer or kind deletes the provider's links under the force guard | 20.2 |
| After Task 36 | A new client id of Microsoft or Apple is a new issuer (their subject is per application or per team); for other providers a new client id needs no force | 20.2 |
| Task 36 | A wrong method of a path answers 404 `not_found` as JSON, not an empty 405 | 11.3 |
| Review of Task 36 | R34 answers `returnTo`; `finishProvider` refuses a URL that is not the flow's return URL before it takes the verifier; an unknown `#error=` is `provider_error`; a failed `open` removes the verifier; the fragment goes with `history.replaceState` | 12.6, 25 |
| Task 37 | Each hash slot keeps its memory and uses it again: without this, 40 sign-ins at once took the server above 1 GiB | 13 |
| Plan of 2026-12-14 (plain HTTP rule) | `serve` takes a session over plain HTTP only from loopback or a trusted proxy (`http.trustedProxy`); `PlainHttpPeers::Any` is removed and each router refuses by default; the rule covers `/api/auth`, a bearer on the routes and the files (also next to a signed URL), and `/ws` | 4, 11 |
| Plan of 2026-12-22 (read of the audit log by managers) | A manager reads the manager view of the log through R48 and `ctx.auth.events`; R48 takes `since` and `until`; `_auth_events` gets `subject_superuser` and `impersonation`, and an older table stops the start | 5.2, 12.7, 14.2, 23, 25 |
| Plan small-fixes-6, Task 3 | A write of R40 to R47 carries the signed-in caller: its `after` hooks get that user, and its audit rows record it | 12.7 |
| G114 (2026-12-30) | A lost answer of R3 does not sign a client out: an access token has `gen`; reissues up to a cap; first confirmed wins; `refresh_superseded` in the late window; grace default 60 s | 5.2, 7.1, 8, 9.3, 11.3, 23, 24.3, 25, 28, 29b |
