//! The private tables of the auth crate, the triggers on `users`, and the guard of the writer (spec 5.2, 5.5 and 6).
//!
//! [`install`] makes each object at each start, after the migrations, and makes a trigger again when it is missing or
//! its SQL text is not the expected text (ruling R-g): a table rebuild of `users` drops its triggers. The shape check of
//! the migration tools skips exactly the names of [`PRIVATE_OBJECTS`].
//!
//! A private table has no foreign key to `users`. The guard refuses each read of a private table outside the auth scope,
//! and a foreign key makes SQLite read the child table for each delete of a `users` row: a delete by server code would
//! then be refused. So the trigger `users_auth_change_delete` deletes the private rows of a user who goes, as the
//! cascade of spec 5.2 would, and `users_auth_change_deleted` does the same for a row that takes the state "deleted"
//! (spec 6a); their statements pass the guard as statements of a listed trigger.
use ferrobase_data::{AuthGuard, Database, WriteError};
use rusqlite::OptionalExtension;

use crate::{AuthError, AuthResult};

/// The `revoked_at` that the trigger `users_auth_change_disabled` writes to each live API token of the user (review 28,
/// item 2): a trigger has no clock, so the change worker writes the time of its run in place of it. Each check of a
/// token reads `revoked_at IS NULL`, so the token is refused from the commit of the disable.
pub const DISABLE_REVOKED: i64 = 0;
/// The private tables of spec 5.2, `_auth_changes` and `_session_seq` included.
pub const PRIVATE_TABLES: &[&str] = &[
    "_credentials",
    "_sessions",
    "_auth_tokens",
    "_pending",
    "_otp",
    "_totp",
    "_recovery_codes",
    "_api_tokens",
    "_signing_keys",
    "_oauth_providers",
    "_oauth_identities",
    "_oauth_flows",
    "_auth_events",
    "_impersonation_commits",
    "_settings",
    "_auth_changes",
    "_push_devices",
    "_session_seq",
    "_secrets",
    "_tls_certs",
    "_acme_accounts",
    "_tls_names",
    "_operator_grants",
    "_user_tags",
    "_session_dead_pairs",
];

/// The tables, each `STRICT`, and their indexes (spec 5.2). Times are milliseconds.
///
/// The state of an open refresh anchor (G114 spec 4.2 and 4.3), in `_sessions`:
///
/// - `high_generation`: the highest generation ever minted. It never goes down.
/// - `anchor_generation`: the generation of the anchor, null when no anchor is open (with `prev_hash`).
/// - `anchor_low`: the first generation minted from the open anchor, null with `prev_hash`.
/// - `rotated_at`: the time of the rotation from the anchor; the cap counts from it, and a reissue keeps it.
/// - `reissues`: the reissues from the open anchor.
/// - `late1_generation`, `late2_generation`: the anchors that the last two confirmations closed (two late slots).
/// - `late1_until`, `late2_until`: the end of the late window of each slot.
/// - `late1_seen`, `late2_seen`: the late copies seen in the window of each slot.
///
/// A row of `_session_dead_pairs` is a range `low..=high` of generations that are never live again, kept until `until`.
const TABLES: &str = r#"
CREATE TABLE IF NOT EXISTS "_credentials" (
    "user" TEXT PRIMARY KEY NOT NULL, "email" TEXT, "username" TEXT, "password" TEXT, "password_at" INTEGER NOT NULL,
    "lost_method_at" INTEGER, "package_made_at" INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_credentials_email" ON "_credentials" ("email");
CREATE UNIQUE INDEX IF NOT EXISTS "_credentials_username" ON "_credentials" ("username");
CREATE TABLE IF NOT EXISTS "_sessions" (
    "id" TEXT PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "kind" TEXT NOT NULL, "actor" TEXT, "actor_session" TEXT,
    "method" TEXT NOT NULL, "created_at" INTEGER NOT NULL, "last_used_at" INTEGER NOT NULL, "proved_at" INTEGER NOT NULL,
    "mfa_at" INTEGER, "refresh_hash" BLOB, "prev_hash" BLOB, "prev_until" INTEGER, "expires_at" INTEGER NOT NULL,
    "ended_at" INTEGER, "ended_reason" TEXT, "user_agent" TEXT NOT NULL, "ip" TEXT NOT NULL, "grace_pair" BLOB,
    "tokens_until" INTEGER NOT NULL, "grace_replays" INTEGER NOT NULL DEFAULT 0, "generation" INTEGER NOT NULL DEFAULT 0,
    "family_key" BLOB, "seq" INTEGER NOT NULL, "package" TEXT, "reason" TEXT,
    "high_generation" INTEGER NOT NULL DEFAULT 0, "anchor_generation" INTEGER, "anchor_low" INTEGER, "rotated_at" INTEGER,
    "reissues" INTEGER NOT NULL DEFAULT 0, "late1_generation" INTEGER, "late1_until" INTEGER,
    "late1_seen" INTEGER NOT NULL DEFAULT 0, "late2_generation" INTEGER, "late2_until" INTEGER,
    "late2_seen" INTEGER NOT NULL DEFAULT 0,
    CHECK (("kind" = 'package') = ("package" IS NOT NULL) AND ("kind" = 'package') = ("reason" IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_sessions_refresh_hash" ON "_sessions" ("refresh_hash");
CREATE INDEX IF NOT EXISTS "_sessions_prev_hash" ON "_sessions" ("prev_hash");
CREATE INDEX IF NOT EXISTS "_sessions_user_ended_at" ON "_sessions" ("user", "ended_at");
CREATE INDEX IF NOT EXISTS "_sessions_ended_at" ON "_sessions" ("ended_at");
CREATE INDEX IF NOT EXISTS "_sessions_actor_session" ON "_sessions" ("actor_session");
CREATE INDEX IF NOT EXISTS "_sessions_grace_pair" ON "_sessions" ("prev_until") WHERE "grace_pair" IS NOT NULL;
CREATE TABLE IF NOT EXISTS "_session_dead_pairs" (
    "session" TEXT NOT NULL, "low" INTEGER NOT NULL, "high" INTEGER NOT NULL, "until" INTEGER NOT NULL,
    PRIMARY KEY ("session", "low")
) STRICT;
CREATE INDEX IF NOT EXISTS "_session_dead_pairs_until" ON "_session_dead_pairs" ("until");
CREATE TABLE IF NOT EXISTS "_auth_tokens" (
    "hash" BLOB PRIMARY KEY NOT NULL, "kind" TEXT NOT NULL, "user" TEXT NOT NULL, "sent_to" TEXT NOT NULL, "new_email" TEXT,
    "created_by" TEXT, "created_at" INTEGER NOT NULL, "expires_at" INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_auth_tokens_user_kind" ON "_auth_tokens" ("user", "kind");
CREATE INDEX IF NOT EXISTS "_auth_tokens_expires_at" ON "_auth_tokens" ("expires_at");
CREATE TABLE IF NOT EXISTS "_pending" (
    "hash" BLOB PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "purpose" TEXT NOT NULL, "method" TEXT NOT NULL,
    "tries" INTEGER NOT NULL, "secret" BLOB, "created_at" INTEGER NOT NULL, "expires_at" INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "_pending_user" ON "_pending" ("user");
CREATE INDEX IF NOT EXISTS "_pending_expires_at" ON "_pending" ("expires_at");
CREATE TABLE IF NOT EXISTS "_otp" (
    "id" TEXT PRIMARY KEY NOT NULL, "user" TEXT, "code_mac" BLOB NOT NULL, "tries" INTEGER NOT NULL,
    "name_key" BLOB NOT NULL, "known" INTEGER NOT NULL, "expires_at" INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_otp_user" ON "_otp" ("user");
CREATE INDEX IF NOT EXISTS "_otp_expires_at" ON "_otp" ("expires_at");
CREATE TABLE IF NOT EXISTS "_totp" (
    "user" TEXT PRIMARY KEY NOT NULL, "secret" BLOB NOT NULL, "last_step" INTEGER, "confirmed_at" INTEGER,
    "tries" INTEGER NOT NULL DEFAULT 0, "tries_since" INTEGER, "expires_at" INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS "_recovery_codes" (
    "user" TEXT NOT NULL, "idx" INTEGER NOT NULL CHECK ("idx" BETWEEN 0 AND 9), "hash" TEXT NOT NULL, "used_at" INTEGER,
    PRIMARY KEY ("user", "idx")
) STRICT;
CREATE TABLE IF NOT EXISTS "_api_tokens" (
    "id" TEXT PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "kind" TEXT NOT NULL, "name" TEXT NOT NULL, "hash" BLOB NOT NULL,
    "scopes" TEXT NOT NULL, "created_at" INTEGER NOT NULL, "expires_at" INTEGER, "last_used_at" INTEGER, "revoked_at" INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS "_api_tokens_user" ON "_api_tokens" ("user");
CREATE TABLE IF NOT EXISTS "_signing_keys" (
    "kid" TEXT PRIMARY KEY NOT NULL, "public" BLOB NOT NULL, "secret" BLOB, "created_at" INTEGER NOT NULL, "retired_at" INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS "_oauth_providers" (
    "id" TEXT PRIMARY KEY NOT NULL, "kind" TEXT NOT NULL, "name" TEXT NOT NULL, "issuer" TEXT NOT NULL, "client_id" TEXT NOT NULL,
    "client_secret" BLOB, "apple" TEXT, "scopes" TEXT NOT NULL, "enabled" INTEGER NOT NULL, "updated_at" INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS "_oauth_identities" (
    "issuer" TEXT NOT NULL, "subject" TEXT NOT NULL, "provider" TEXT NOT NULL, "user" TEXT NOT NULL, "created_at" INTEGER NOT NULL,
    PRIMARY KEY ("issuer", "subject")
) STRICT;
CREATE INDEX IF NOT EXISTS "_oauth_identities_user" ON "_oauth_identities" ("user");
CREATE TABLE IF NOT EXISTS "_oauth_flows" (
    "state_hash" BLOB PRIMARY KEY NOT NULL, "provider" TEXT NOT NULL, "purpose" TEXT NOT NULL, "user" TEXT, "invite_hash" BLOB,
    "nonce" TEXT NOT NULL, "verifier" BLOB NOT NULL, "browser_hash" BLOB, "client_challenge" TEXT NOT NULL,
    "native" INTEGER NOT NULL CHECK ("native" IN (0, 1)), "code_hash" BLOB, "result" TEXT, "expires_at" INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_oauth_flows_code_hash" ON "_oauth_flows" ("code_hash");
CREATE INDEX IF NOT EXISTS "_oauth_flows_expires_at" ON "_oauth_flows" ("expires_at");
CREATE TABLE IF NOT EXISTS "_auth_events" (
    "id" INTEGER PRIMARY KEY, "at" INTEGER NOT NULL, "event" TEXT NOT NULL, "user" TEXT, "actor" TEXT, "session" TEXT,
    "api_token" TEXT, "ip" TEXT NOT NULL, "user_agent" TEXT NOT NULL, "detail" TEXT NOT NULL,
    "subject_superuser" INTEGER NOT NULL CHECK ("subject_superuser" IN (0, 1)),
    "impersonation" INTEGER NOT NULL CHECK ("impersonation" IN (0, 1))
) STRICT;
CREATE INDEX IF NOT EXISTS "_auth_events_user_at" ON "_auth_events" ("user", "at");
CREATE INDEX IF NOT EXISTS "_auth_events_at" ON "_auth_events" ("at");
CREATE TABLE IF NOT EXISTS "_impersonation_commits" (
    "seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL, "user" TEXT NOT NULL, "at" INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "_impersonation_commits_session" ON "_impersonation_commits" ("session");
CREATE TABLE IF NOT EXISTS "_settings" (
    "key" TEXT PRIMARY KEY NOT NULL, "value" TEXT NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT
) STRICT;
CREATE TABLE IF NOT EXISTS "_auth_changes" ("n" INTEGER PRIMARY KEY, "user" TEXT NOT NULL, "kind" TEXT NOT NULL, "upto" INTEGER) STRICT;
CREATE TABLE IF NOT EXISTS "_user_tags" ("user" TEXT PRIMARY KEY NOT NULL, "tag" TEXT NOT NULL UNIQUE) STRICT;
CREATE TABLE IF NOT EXISTS "_secrets" (
    "key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS "_push_devices" (
    "id" TEXT PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "platform" TEXT NOT NULL CHECK ("platform" IN ('ios', 'android')),
    "token" TEXT NOT NULL, "bundle" TEXT NOT NULL, "environment" TEXT NOT NULL CHECK ("environment" IN ('production', 'sandbox')),
    "created_at" INTEGER NOT NULL, "last_seen_at" INTEGER NOT NULL, "disabled_at" INTEGER, "disabled_reason" TEXT,
    "session" TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "_push_devices_platform_token" ON "_push_devices" ("platform", "token");
CREATE INDEX IF NOT EXISTS "_push_devices_user" ON "_push_devices" ("user");
CREATE INDEX IF NOT EXISTS "_push_devices_session" ON "_push_devices" ("session");
CREATE TABLE IF NOT EXISTS "_tls_certs" (
    "name" TEXT PRIMARY KEY NOT NULL, "directory" TEXT NOT NULL, "chain" TEXT NOT NULL, "key" BLOB NOT NULL,
    "not_after" INTEGER NOT NULL, "updated_at" INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS "_acme_accounts" (
    "directory" TEXT PRIMARY KEY NOT NULL, "credentials" BLOB NOT NULL, "updated_at" INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS "_tls_names" (
    "name" TEXT PRIMARY KEY NOT NULL, "package" TEXT NOT NULL, "added_at" INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS "_operator_grants" (
    "id" TEXT PRIMARY KEY NOT NULL, "user" TEXT NOT NULL, "hash" BLOB NOT NULL, "group_name" TEXT NOT NULL, "function" TEXT,
    "single_use" INTEGER NOT NULL CHECK ("single_use" IN (0, 1)), "session" TEXT NOT NULL, "created_at" INTEGER NOT NULL,
    "expires_at" INTEGER NOT NULL, "used_at" INTEGER, "revoked_at" INTEGER, "ended_at" INTEGER, "ended_reason" TEXT
) STRICT;
CREATE INDEX IF NOT EXISTS "_operator_grants_user" ON "_operator_grants" ("user");
CREATE TABLE IF NOT EXISTS "_session_seq" ("one" INTEGER PRIMARY KEY NOT NULL CHECK ("one" = 1), "last" INTEGER NOT NULL) STRICT;
INSERT OR IGNORE INTO "_session_seq" ("one", "last") VALUES (1, 0);
"#;

/// Each auth trigger (on `users`, on `user_groups`, and on `app_passwords`): its name and the text that SQLite keeps for it (the text of
/// `CREATE TRIGGER` with no `IF NOT EXISTS` and no `;`). The texts are fixed: no value is formatted in.
pub const TRIGGERS: &[(&str, &str)] = &[
    (
        "users_last_superuser_update",
        r#"CREATE TRIGGER "users_last_superuser_update" BEFORE UPDATE OF "superuser", "disabled" ON "users"
WHEN OLD."superuser" = 1 AND OLD."disabled" = 0 AND (NEW."superuser" = 0 OR NEW."disabled" = 1)
 AND NOT EXISTS (SELECT 1 FROM "users" WHERE "superuser" = 1 AND "disabled" = 0 AND "id" IS NOT OLD."id")
BEGIN SELECT RAISE(ABORT, 'last_superuser'); END"#,
    ),
    (
        "users_last_superuser_delete",
        r#"CREATE TRIGGER "users_last_superuser_delete" BEFORE DELETE ON "users"
WHEN OLD."superuser" = 1 AND OLD."disabled" = 0
 AND NOT EXISTS (SELECT 1 FROM "users" WHERE "superuser" = 1 AND "disabled" = 0 AND "id" IS NOT OLD."id")
BEGIN SELECT RAISE(ABORT, 'last_superuser'); END"#,
    ),
    // The last owner (plan mail-1b, rulings R19, R20, R21; item M9): no path (an op, a route, raw SQL of server code, a
    // seed) disables, gives another role to or deletes an enabled owner who accepted the invite (a password, the mark
    // `lost_method_at`, or a provider identity: `invite::active`) while no other enabled owner has accepted it. A pending
    // owner invite is not guarded, so stale invites can always go. The owner role is the value of
    // `ferrobase_owner_role()` (the setting `auth.firstRole`, when it is set); NULL turns the rule off. No value is
    // formatted into the text.
    (
        "users_last_owner_update",
        r#"CREATE TRIGGER "users_last_owner_update" BEFORE UPDATE OF "role", "disabled" ON "users"
WHEN ferrobase_owner_role() IS NOT NULL AND OLD."role" = ferrobase_owner_role() AND OLD."disabled" = 0
 AND (NEW."disabled" = 1 OR NEW."role" IS NOT OLD."role")
 AND (EXISTS (SELECT 1 FROM "_credentials" AS "t" WHERE "t"."user" = OLD."id"
   AND ("t"."password" IS NOT NULL OR "t"."lost_method_at" IS NOT NULL))
  OR EXISTS (SELECT 1 FROM "_oauth_identities" AS "j" WHERE "j"."user" = OLD."id"))
 AND NOT EXISTS (SELECT 1 FROM "users" AS "o" WHERE "o"."role" = ferrobase_owner_role() AND "o"."disabled" = 0
  AND "o"."id" IS NOT OLD."id"
  AND (EXISTS (SELECT 1 FROM "_credentials" AS "c" WHERE "c"."user" = "o"."id"
    AND ("c"."password" IS NOT NULL OR "c"."lost_method_at" IS NOT NULL))
   OR EXISTS (SELECT 1 FROM "_oauth_identities" AS "i" WHERE "i"."user" = "o"."id")))
BEGIN SELECT RAISE(ABORT, 'last_owner'); END"#,
    ),
    (
        "users_last_owner_delete",
        r#"CREATE TRIGGER "users_last_owner_delete" BEFORE DELETE ON "users"
WHEN ferrobase_owner_role() IS NOT NULL AND OLD."role" = ferrobase_owner_role() AND OLD."disabled" = 0
 AND (EXISTS (SELECT 1 FROM "_credentials" AS "t" WHERE "t"."user" = OLD."id"
   AND ("t"."password" IS NOT NULL OR "t"."lost_method_at" IS NOT NULL))
  OR EXISTS (SELECT 1 FROM "_oauth_identities" AS "j" WHERE "j"."user" = OLD."id"))
 AND NOT EXISTS (SELECT 1 FROM "users" AS "o" WHERE "o"."role" = ferrobase_owner_role() AND "o"."disabled" = 0
  AND "o"."id" IS NOT OLD."id"
  AND (EXISTS (SELECT 1 FROM "_credentials" AS "c" WHERE "c"."user" = "o"."id"
    AND ("c"."password" IS NOT NULL OR "c"."lost_method_at" IS NOT NULL))
   OR EXISTS (SELECT 1 FROM "_oauth_identities" AS "i" WHERE "i"."user" = "o"."id")))
BEGIN SELECT RAISE(ABORT, 'last_owner'); END"#,
    ),
    (
        "users_auth_columns_insert",
        r#"CREATE TRIGGER "users_auth_columns_insert" BEFORE INSERT ON "users"
WHEN (NEW."superuser" = 1 OR NEW."disabled" = 1 OR NEW."email" IS NOT NULL OR NEW."username" IS NOT NULL OR NEW."deleted" = 1
  OR NEW."demo_package" IS NOT NULL)
 AND ferrobase_auth_scope() = 0
BEGIN SELECT RAISE(ABORT, 'auth_column'); END"#,
    ),
    // A change of role and the loss of `superuser` change the trust in the account: on each path, in the commit of the
    // change, each open mail token and the live OTP code of the user go (review 23, item 1; final review of 1c, item 5),
    // so that a caller reads the effect after its own write. The change worker does the rest (sockets, impersonation).
    (
        "users_auth_change_role",
        r#"CREATE TRIGGER "users_auth_change_role" AFTER UPDATE OF "role" ON "users" WHEN OLD."role" IS NOT NEW."role"
BEGIN
 INSERT INTO "_auth_changes" ("user", "kind") VALUES (OLD."id", 'role');
 DELETE FROM "_auth_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_otp" WHERE "user" = OLD."id";
END"#,
    ),
    (
        // A disable on each path also ends each open mail token and the live OTP code of the user (review 22, item 1;
        // the ruling after Task 27), and revokes each API token of the user (review 28, item 2), so a re-enable does not
        // bring them back. A trigger has no clock: `revoked_at` is `DISABLE_REVOKED` until the change worker writes the
        // time of its run. This trigger does not end the step-up grants of the user. A trigger has no clock, and the end
        // of a grant needs a real time. The end of each session ends its grants at the time of the auth timer.
        "users_auth_change_disabled",
        r#"CREATE TRIGGER "users_auth_change_disabled" AFTER UPDATE OF "disabled" ON "users" WHEN OLD."disabled" = 0 AND NEW."disabled" = 1
BEGIN
 INSERT INTO "_auth_changes" ("user", "kind", "upto") VALUES (OLD."id", 'disabled', (SELECT "last" FROM "_session_seq" WHERE "one" = 1));
 DELETE FROM "_auth_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_otp" WHERE "user" = OLD."id";
 UPDATE "_api_tokens" SET "revoked_at" = 0 WHERE "user" = OLD."id" AND "revoked_at" IS NULL;
END"#,
    ),
    (
        "users_auth_change_superuser",
        r#"CREATE TRIGGER "users_auth_change_superuser" AFTER UPDATE OF "superuser" ON "users" WHEN OLD."superuser" = 1 AND NEW."superuser" = 0
BEGIN
 INSERT INTO "_auth_changes" ("user", "kind") VALUES (OLD."id", 'superuser_removed');
 DELETE FROM "_auth_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_otp" WHERE "user" = OLD."id";
END"#,
    ),
    // The tag of a new user (G147), on each path that makes a row.
    (
        "users_user_tag",
        r#"CREATE TRIGGER "users_user_tag" AFTER INSERT ON "users"
BEGIN INSERT INTO "_user_tags" ("user", "tag") VALUES (NEW."id", ferrobase_user_tag()); END"#,
    ),
    // The private rows of the user go too: the "cascade" of spec 5.2 (see the module documentation).
    (
        "users_auth_change_delete",
        r#"CREATE TRIGGER "users_auth_change_delete" AFTER DELETE ON "users"
BEGIN
 INSERT INTO "_auth_changes" ("user", "kind") VALUES (OLD."id", 'deleted');
 DELETE FROM "_credentials" WHERE "user" = OLD."id";
 DELETE FROM "_auth_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_pending" WHERE "user" = OLD."id";
 DELETE FROM "_otp" WHERE "user" = OLD."id";
 DELETE FROM "_totp" WHERE "user" = OLD."id";
 DELETE FROM "_recovery_codes" WHERE "user" = OLD."id";
 DELETE FROM "_api_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_oauth_identities" WHERE "user" = OLD."id";
 DELETE FROM "_push_devices" WHERE "user" = OLD."id";
 DELETE FROM "_operator_grants" WHERE "user" = OLD."id";
 DELETE FROM "_user_tags" WHERE "user" = OLD."id";
 DELETE FROM "_session_dead_pairs" WHERE "session" IN (SELECT "id" FROM "_sessions" WHERE "user" = OLD."id");
 UPDATE "_sessions" SET "refresh_hash" = NULL, "prev_hash" = NULL, "prev_until" = NULL, "grace_pair" = NULL,
 "family_key" = NULL WHERE "user" = OLD."id";
END"#,
    ),
    // The state "deleted" (spec 6a) keeps the row and does what `users_auth_change_delete` does for a removed row, on
    // each path that sets it (only the auth scope can: `deleted` is a guarded column). Keep the two texts equal; the
    // test of the private tables with a user column checks both.
    (
        "users_auth_change_deleted",
        r#"CREATE TRIGGER "users_auth_change_deleted" AFTER UPDATE OF "deleted" ON "users" WHEN OLD."deleted" = 0 AND NEW."deleted" = 1
BEGIN
 INSERT INTO "_auth_changes" ("user", "kind") VALUES (OLD."id", 'deleted');
 DELETE FROM "_credentials" WHERE "user" = OLD."id";
 DELETE FROM "_auth_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_pending" WHERE "user" = OLD."id";
 DELETE FROM "_otp" WHERE "user" = OLD."id";
 DELETE FROM "_totp" WHERE "user" = OLD."id";
 DELETE FROM "_recovery_codes" WHERE "user" = OLD."id";
 DELETE FROM "_api_tokens" WHERE "user" = OLD."id";
 DELETE FROM "_oauth_identities" WHERE "user" = OLD."id";
 DELETE FROM "_push_devices" WHERE "user" = OLD."id";
 DELETE FROM "_operator_grants" WHERE "user" = OLD."id";
 DELETE FROM "_user_tags" WHERE "user" = OLD."id";
 DELETE FROM "_session_dead_pairs" WHERE "session" IN (SELECT "id" FROM "_sessions" WHERE "user" = OLD."id");
 UPDATE "_sessions" SET "refresh_hash" = NULL, "prev_hash" = NULL, "prev_until" = NULL, "grace_pair" = NULL,
 "family_key" = NULL WHERE "user" = OLD."id";
END"#,
    ),
    // Deleted is final (spec 6a), on each path, the auth scope included: a deleted row never gets its power, its
    // address, its sign-in name or a verified mark back. Only `name` and the app's extra fields change.
    (
        "users_deleted_final",
        r#"CREATE TRIGGER "users_deleted_final" BEFORE UPDATE ON "users"
WHEN OLD."deleted" = 1 AND (NEW."deleted" IS NOT OLD."deleted" OR NEW."disabled" IS NOT OLD."disabled"
 OR NEW."superuser" IS NOT OLD."superuser" OR NEW."role" IS NOT OLD."role" OR NEW."email" IS NOT OLD."email"
 OR NEW."username" IS NOT OLD."username" OR NEW."email_verified" IS NOT OLD."email_verified")
BEGIN SELECT RAISE(ABORT, 'user_deleted'); END"#,
    ),
    // Outside the auth scope no statement removes a `users` row (spec 6a, Q3): a delete is the state "deleted", and only
    // the purge of the seeds removes a row, in the scope. `INSERT OR REPLACE` deletes the old row first (ruling R-i), so
    // it is refused too.
    (
        "users_no_raw_delete",
        r#"CREATE TRIGGER "users_no_raw_delete" BEFORE DELETE ON "users" WHEN ferrobase_auth_scope() = 0
BEGIN SELECT RAISE(ABORT, 'user_delete_refused'); END"#,
    ),
    // The length of a group name (1 to 100 characters, counted in characters): the schema builder has no length option.
    // The refusal is `invalid_row` (`CHECK_TRIGGER_MESSAGES` in `ferrobase-data`).
    (
        "user_groups_name_check_insert",
        r#"CREATE TRIGGER "user_groups_name_check_insert" BEFORE INSERT ON "user_groups"
BEGIN SELECT RAISE(ABORT, 'group_name_length') WHERE length(NEW."name") NOT BETWEEN 1 AND 100; END"#,
    ),
    (
        "user_groups_name_check_update",
        r#"CREATE TRIGGER "user_groups_name_check_update" BEFORE UPDATE OF "name" ON "user_groups"
BEGIN SELECT RAISE(ABORT, 'group_name_length') WHERE length(NEW."name") NOT BETWEEN 1 AND 100; END"#,
    ),
    // A delete of a row of `app_passwords` revokes its secret on each path (plan dav-1a, ruling 11): a sync delete, a
    // record write of server code, raw SQL, and the cascade of a `users` delete. A trigger has no clock: the change
    // worker writes the time of its run in place of `DISABLE_REVOKED`, and the event `app_password.revoked`.
    (
        "app_passwords_revoke",
        r#"CREATE TRIGGER "app_passwords_revoke" AFTER DELETE ON "app_passwords"
BEGIN
 UPDATE "_api_tokens" SET "revoked_at" = 0 WHERE "id" = OLD."id" AND "kind" = 'app_password' AND "revoked_at" IS NULL;
 INSERT INTO "_auth_changes" ("user", "kind") VALUES (OLD."user", 'app_password_revoked');
END"#,
    ),
];

/// The names of the triggers that [`install`] makes (ruling R-g; the triggers on `users` and on `user_groups`, and the
/// trigger on `app_passwords` of plan dav-1a, ruling 11); the names of [`TRIGGERS`].
pub const PRIVATE_OBJECTS: &[&str] = &[
    "users_last_superuser_update",
    "users_last_superuser_delete",
    "users_last_owner_update",
    "users_last_owner_delete",
    "users_auth_columns_insert",
    "users_auth_change_role",
    "users_auth_change_disabled",
    "users_auth_change_superuser",
    "users_user_tag",
    "users_auth_change_delete",
    "users_auth_change_deleted",
    "users_deleted_final",
    "users_no_raw_delete",
    "user_groups_name_check_insert",
    "user_groups_name_check_update",
    "app_passwords_revoke",
];

/// The triggers of [`TRIGGERS`] on a core table that a core migration makes (after `users`): the trigger and its table.
/// [`install`] makes such a trigger only when its table exists.
const CORE_TABLE_TRIGGERS: &[(&str, &str)] = &[
    ("user_groups_name_check_insert", "user_groups"),
    ("user_groups_name_check_update", "user_groups"),
    ("app_passwords_revoke", "app_passwords"),
];

/// The guard of the writer and the readers (spec 5.5).
pub const AUTH_GUARD: AuthGuard = AuthGuard {
    private_tables: PRIVATE_TABLES,
    // Sign-in reads the names in `_credentials`, so only auth writes `email` and `username`, in both tables at once. Only
    // the delete op of auth sets `deleted` (spec 6a). Only auth sets the demo marker `demo_package` (the package-sessions
    // design, R10): it lets the route of a package start a session with no proof.
    users_columns: &["superuser", "disabled", "email", "username", "deleted", "demo_package"],
    changes_table: "_auth_changes",
    // The trigger `users_user_tag` gives a new user its tag.
    trigger_insert_tables: &["_user_tags"],
    marks_table: "_impersonation_commits",
    triggers: PRIVATE_OBJECTS,
    // The table of the trigger `app_passwords_revoke` (plan dav-1a, ruling 11; review I1 of Task 2), and the table of
    // the triggers `user_groups_name_check_*` (plan mail-1b, Task 0): a drop, a rename or a shadow of it would remove
    // the name-length check that runs with the rights of auth writes.
    trigger_tables: &["app_passwords", "user_groups"],
    // The trigger matches the secret by the id of the row, and the change by its user (review R2-1 of Task 2). The
    // group name triggers match no private row: they only read `NEW.name`, which a normal rename of a group sets, so
    // `user_groups` has no entry here.
    trigger_columns: &[("app_passwords", "id"), ("app_passwords", "user")],
};

/// Drops each trigger on a private table: `install` makes none, so a migration made it, and it would run with the rights
/// of each auth write (review 8, item 5). The log names each. A name that is not plain text (`[A-Za-z0-9_]`) is not
/// put into SQL text: the start stops and names it.
fn drop_unlisted_triggers(tx: &rusqlite::Transaction<'_>) -> Result<(), WriteError> {
    let found: Vec<(String, String)> = tx
        .prepare("SELECT name, tbl_name FROM sqlite_schema WHERE type = 'trigger'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (name, table) in found {
        if !PRIVATE_TABLES.iter().any(|private| private.eq_ignore_ascii_case(&table)) {
            continue;
        }
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(WriteError::Storage(format!(
                "the database has a trigger {name:?} on the private table {table}; drop it with a migration"
            )));
        }
        tracing::warn!(trigger = %name, table = %table, "dropped a trigger on a private auth table: auth makes none");
        // The name is plain text (checked above).
        tx.execute_batch(&format!("DROP TRIGGER \"{name}\""))?;
    }
    Ok(())
}

/// Makes the private tables, their indexes and the auth triggers (each of [`TRIGGERS`]), makes again each trigger that
/// is missing or changed, and then sets the guard. All of it is one system write with no op: it makes no commit number.
/// A second call changes nothing. A trigger of `CORE_TABLE_TRIGGERS` is made only when the core migrations made its
/// table.
///
/// # Errors
///
/// `storage` on a database error.
pub fn install(db: &Database) -> AuthResult<()> {
    db.system_write(Vec::new(), |tx| {
        // An object that is not a trigger and has a listed name (a view) would read the private tables as the trigger:
        // the guard takes a statement's accessor by its name (review of Task 6, item 2). SQLite's names ignore ASCII case,
        // so each look-up by name does too (review of Task 7, item 2).
        let mut other = tx.prepare("SELECT type, name FROM sqlite_schema WHERE type <> 'trigger' AND name = ?1 COLLATE NOCASE")?;
        for name in PRIVATE_OBJECTS {
            let found: Option<(String, String)> = other.query_row([name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if let Some((kind, name)) = found {
                return Err(WriteError::Storage(format!(
                    "the database has a {kind} named {name}, the name of an auth trigger; drop it with a migration"
                )));
            }
        }
        drop(other);
        tx.execute_batch(TABLES)?;
        // `CREATE TABLE IF NOT EXISTS` keeps a table of an older shape. The product has no upgrade path: such a table
        // stops the start (the plan of the read by managers, ruling 6).
        let marked: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('_auth_events') \
             WHERE name = 'subject_superuser' AND type = 'INTEGER' AND \"notnull\" = 1)",
            [],
            |r| r.get(0),
        )?;
        if !marked {
            return Err(WriteError::Storage(
                "the table _auth_events has an older shape (no subject_superuser); start with a new data directory".into(),
            ));
        }
        let impersonation: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('_auth_events') \
             WHERE name = 'impersonation' AND type = 'INTEGER' AND \"notnull\" = 1)",
            [],
            |r| r.get(0),
        )?;
        if !impersonation {
            return Err(WriteError::Storage(
                "the table _auth_events has an older shape (no impersonation); start with a new data directory".into(),
            ));
        }
        // The package sessions: the kind `package` is read with its package and reason, so a table without them stops
        // the start.
        let packaged: bool = tx.query_row(
            "SELECT count(*) = 2 FROM pragma_table_xinfo('_sessions') WHERE name IN ('package', 'reason') AND type = 'TEXT'",
            [],
            |r| r.get(0),
        )?;
        if !packaged {
            return Err(WriteError::Storage("the table _sessions has an older shape (no package); start with a new data directory".into()));
        }
        // The state of an open refresh anchor (G114): each refresh reads it, so a table without it stops the start.
        let generations: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('_sessions') WHERE name = 'high_generation' AND type = 'INTEGER')",
            [],
            |r| r.get(0),
        )?;
        if !generations {
            return Err(WriteError::Storage(
                "the table _sessions has an older shape (no high_generation); start with a new data directory".into(),
            ));
        }
        // A user that a package made has no password and the mark `package_made_at`, which makes it no pending invite.
        let package_made: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('_credentials') WHERE name = 'package_made_at' AND type = 'INTEGER')",
            [],
            |r| r.get(0),
        )?;
        if !package_made {
            return Err(WriteError::Storage(
                "the table _credentials has an older shape (no package_made_at); start with a new data directory".into(),
            ));
        }
        drop_unlisted_triggers(tx)?;
        for (name, text) in TRIGGERS {
            // A database that is older than the table has none yet when `install` runs before the core migrations: at a
            // start-time change of the package set (the hold runs the migrations after `install`) and at a direct CLI
            // operation that applies the migrations. The migration makes the table, and the `install` of the next normal
            // start, which runs after the migrations, makes the trigger.
            if let Some((_, table)) = CORE_TABLE_TRIGGERS.iter().find(|(trigger, _)| trigger == name) {
                let made: bool =
                    tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [table], |r| r.get(0))?;
                if !made {
                    continue;
                }
            }
            let stored: Option<Option<String>> = tx
                .query_row("SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1 COLLATE NOCASE", [name], |r| r.get(0))
                .optional()?;
            match stored {
                Some(Some(sql)) if sql == *text => continue,
                Some(_) => {
                    tracing::warn!(trigger = name, "an auth trigger has another text; it is made again");
                    // The name is a constant of this module.
                    tx.execute_batch(&format!("DROP TRIGGER \"{name}\""))?;
                }
                None => {}
            }
            tx.execute_batch(text)?;
        }
        // A row that a migration wrote before this start made the trigger, or while a rebuild of `users` had dropped it.
        // At a start-time change of the package set, `users` can be older than its column `deleted` (the core migrations
        // run after `install`): then no user is deleted.
        let marks_deleted: bool =
            tx.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('users') WHERE name = 'deleted')", [], |r| r.get(0))?;
        tx.execute(
            if marks_deleted {
                "INSERT INTO _user_tags (user, tag) SELECT id, ferrobase_user_tag() FROM users \
                 WHERE deleted = 0 AND id NOT IN (SELECT user FROM _user_tags)"
            } else {
                "INSERT INTO _user_tags (user, tag) SELECT id, ferrobase_user_tag() FROM users \
                 WHERE id NOT IN (SELECT user FROM _user_tags)"
            },
            [],
        )?;
        Ok::<(), WriteError>(())
    })
    .map_err(|error| AuthError::storage(format!("the auth tables cannot be made: {error}")))?;
    db.guard_auth(AUTH_GUARD).map_err(|error| AuthError::storage(format!("the auth guard cannot be set: {error}")))
}
