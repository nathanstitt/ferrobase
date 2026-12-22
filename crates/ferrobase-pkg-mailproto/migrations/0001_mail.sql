-- ferrobase migration, format 1
-- up
CREATE TABLE "mailproto_addresses" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "domain" TEXT NOT NULL REFERENCES "mailproto_domains"("id") ON DELETE CASCADE,
    "group_id" TEXT REFERENCES "user_groups"("id") ON DELETE CASCADE,
    "local_part" TEXT NOT NULL,
    "mailbox" TEXT REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "source" TEXT NOT NULL DEFAULT 'manual' CONSTRAINT "ck_mailproto_addresses_source" CHECK ("source" IN ('manual', 'rule')),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_addresses:local_part,domain" ON "mailproto_addresses" ("local_part", "domain");
CREATE INDEX "ix_mailproto_addresses:mailbox" ON "mailproto_addresses" ("mailbox");
CREATE INDEX "ix_mailproto_addresses:group_id" ON "mailproto_addresses" ("group_id");
CREATE INDEX "ix_mailproto_addresses:_seq" ON "mailproto_addresses" ("_seq");
CREATE TABLE "mailproto_deliveries" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "attempts" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_deliveries_attempts" CHECK ("attempts" BETWEEN -9007199254740991 AND 9007199254740991),
    "code" TEXT,
    "detail" TEXT,
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "message" TEXT NOT NULL REFERENCES "mailproto_messages"("id") ON DELETE CASCADE,
    "next_at" INTEGER CONSTRAINT "ck_mailproto_deliveries_next_at" CHECK ("next_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "recipient" TEXT NOT NULL,
    "status" TEXT NOT NULL CONSTRAINT "ck_mailproto_deliveries_status" CHECK ("status" IN ('queued', 'sent', 'delivered', 'deferred', 'bounced', 'complaint', 'refused')),
    "updated_at" INTEGER CONSTRAINT "ck_mailproto_deliveries_updated_at" CHECK ("updated_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_deliveries:message,recipient" ON "mailproto_deliveries" ("message", "recipient");
CREATE INDEX "ix_mailproto_deliveries:mailbox" ON "mailproto_deliveries" ("mailbox");
CREATE INDEX "ix_mailproto_deliveries:_seq" ON "mailproto_deliveries" ("_seq");
CREATE TABLE "mailproto_domain_groups" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "domain" TEXT NOT NULL REFERENCES "mailproto_domains"("id") ON DELETE CASCADE,
    "group_id" TEXT NOT NULL REFERENCES "user_groups"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_domain_groups:domain,group_id" ON "mailproto_domain_groups" ("domain", "group_id");
CREATE INDEX "ix_mailproto_domain_groups:group_id" ON "mailproto_domain_groups" ("group_id");
CREATE INDEX "ix_mailproto_domain_groups:_seq" ON "mailproto_domain_groups" ("_seq");
CREATE TABLE "mailproto_domains" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "checked_at" INTEGER CONSTRAINT "ck_mailproto_domains_checked_at" CHECK ("checked_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "checks" TEXT CONSTRAINT "ck_mailproto_domains_checks" CHECK (json_valid("checks")),
    "coverage" TEXT NOT NULL DEFAULT 'everyone' CONSTRAINT "ck_mailproto_domains_coverage" CHECK ("coverage" IN ('everyone', 'groups', 'manual')),
    "inbound" INTEGER NOT NULL DEFAULT 1 CONSTRAINT "ck_mailproto_domains_inbound" CHECK ("inbound" IN (0, 1)),
    "name" TEXT NOT NULL,
    "outbound" INTEGER NOT NULL DEFAULT 1 CONSTRAINT "ck_mailproto_domains_outbound" CHECK ("outbound" IN (0, 1)),
    "status" TEXT NOT NULL DEFAULT 'pending' CONSTRAINT "ck_mailproto_domains_status" CHECK ("status" IN ('pending', 'active', 'failing')),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_domains:name" ON "mailproto_domains" ("name");
CREATE INDEX "ix_mailproto_domains:_seq" ON "mailproto_domains" ("_seq");
CREATE TABLE "mailproto_folders" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "name" TEXT NOT NULL,
    "special" TEXT CONSTRAINT "ck_mailproto_folders_special" CHECK ("special" IN ('inbox', 'sent', 'drafts', 'archive', 'junk', 'trash')),
    "subscribed" INTEGER NOT NULL DEFAULT 1 CONSTRAINT "ck_mailproto_folders_subscribed" CHECK ("subscribed" IN (0, 1)),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_folders:user,mailbox,name" ON "mailproto_folders" ("user", "mailbox", "name");
CREATE UNIQUE INDEX "ix_mailproto_folders:user,mailbox,special" ON "mailproto_folders" ("user", "mailbox", "special");
CREATE INDEX "ix_mailproto_folders:_seq" ON "mailproto_folders" ("_seq");
CREATE TABLE "mailproto_identities" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "address" TEXT NOT NULL REFERENCES "mailproto_addresses"("id") ON DELETE CASCADE,
    "display_name" TEXT,
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_identities:user,address" ON "mailproto_identities" ("user", "address");
CREATE INDEX "ix_mailproto_identities:_seq" ON "mailproto_identities" ("_seq");
CREATE TABLE "mailproto_mailboxes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "display_name" TEXT,
    "kind" TEXT NOT NULL DEFAULT 'shared' CONSTRAINT "ck_mailproto_mailboxes_kind" CHECK ("kind" IN ('personal', 'shared')),
    "message_count" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_mailboxes_message_count" CHECK ("message_count" BETWEEN -9007199254740991 AND 9007199254740991),
    "name" TEXT,
    "owner" TEXT REFERENCES "users"("id") ON DELETE CASCADE,
    "quota_bytes" INTEGER CONSTRAINT "ck_mailproto_mailboxes_quota_bytes" CHECK ("quota_bytes" BETWEEN -9007199254740991 AND 9007199254740991),
    "used_bytes" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_mailboxes_used_bytes" CHECK ("used_bytes" BETWEEN -9007199254740991 AND 9007199254740991),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_mailproto_mailboxes:owner" ON "mailproto_mailboxes" ("owner");
CREATE INDEX "ix_mailproto_mailboxes:_seq" ON "mailproto_mailboxes" ("_seq");
CREATE TABLE "mailproto_members" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "group_id" TEXT REFERENCES "user_groups"("id") ON DELETE CASCADE,
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "role" TEXT NOT NULL CONSTRAINT "ck_mailproto_members_role" CHECK ("role" IN ('owner', 'member', 'reader')),
    "user" TEXT REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_members:mailbox,user,group_id" ON "mailproto_members" ("mailbox", "user", "group_id");
CREATE INDEX "ix_mailproto_members:group_id" ON "mailproto_members" ("group_id");
CREATE INDEX "ix_mailproto_members:user" ON "mailproto_members" ("user");
CREATE INDEX "ix_mailproto_members:_seq" ON "mailproto_members" ("_seq");
CREATE TABLE "mailproto_messages" (
    "id" TEXT NOT NULL UNIQUE,
    "attachment_text" TEXT,
    "auth" TEXT CONSTRAINT "ck_mailproto_messages_auth" CHECK (json_valid("auth")),
    "body_text" TEXT,
    "cc_text" TEXT,
    "date" INTEGER CONSTRAINT "ck_mailproto_messages_date" CHECK ("date" BETWEEN -8640000000000000 AND 8640000000000000),
    "delivered_to" TEXT REFERENCES "mailproto_addresses"("id") ON DELETE SET NULL,
    "direction" TEXT NOT NULL CONSTRAINT "ck_mailproto_messages_direction" CHECK ("direction" IN ('in', 'out', 'draft')),
    "envelope_from" TEXT,
    "from_address" TEXT,
    "from_name" TEXT,
    "has_attachments" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_messages_has_attachments" CHECK ("has_attachments" IN (0, 1)),
    "html" TEXT CONSTRAINT "ck_mailproto_messages_html" CHECK (length("html") = 26),
    "html_version" INTEGER CONSTRAINT "ck_mailproto_messages_html_version" CHECK ("html_version" BETWEEN -9007199254740991 AND 9007199254740991),
    "in_reply_to" TEXT,
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "message_id" TEXT,
    "parts" TEXT CONSTRAINT "ck_mailproto_messages_parts" CHECK (json_valid("parts")),
    "raw" TEXT NOT NULL CONSTRAINT "ck_mailproto_messages_raw" CHECK (length("raw") = 26),
    "reasons" TEXT,
    "received_at" INTEGER NOT NULL CONSTRAINT "ck_mailproto_messages_received_at" CHECK ("received_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "reference_ids" TEXT,
    "reply_to" TEXT,
    "score" REAL,
    "sent_by" TEXT REFERENCES "users"("id") ON DELETE SET NULL,
    "size" INTEGER NOT NULL CONSTRAINT "ck_mailproto_messages_size" CHECK ("size" BETWEEN -9007199254740991 AND 9007199254740991),
    "snippet" TEXT,
    "subject" TEXT,
    "thread" TEXT NOT NULL REFERENCES "mailproto_threads"("id") ON DELETE CASCADE,
    "to_text" TEXT,
    "verdict" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
CREATE INDEX "ix_mailproto_messages:mailbox,message_id" ON "mailproto_messages" ("mailbox", "message_id");
CREATE INDEX "ix_mailproto_messages:thread,date" ON "mailproto_messages" ("thread", "date");
CREATE INDEX "ix_mailproto_messages:mailbox,received_at" ON "mailproto_messages" ("mailbox", "received_at");
CREATE INDEX "ix_mailproto_messages:mailbox,id" ON "mailproto_messages" ("mailbox", "id");
CREATE INDEX "ix_mailproto_messages:raw" ON "mailproto_messages" ("raw");
CREATE INDEX "ix_mailproto_messages:_seq" ON "mailproto_messages" ("_seq");
CREATE VIRTUAL TABLE "_mailproto_messages:fts" USING fts5(
    "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text",
    content='mailproto_messages', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
CREATE TRIGGER "_mailproto_messages:fts_ai" AFTER INSERT ON "mailproto_messages" BEGIN
    INSERT INTO "_mailproto_messages:fts"(rowid, "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text") VALUES (new."_doc", new."subject", new."from_address", new."from_name", new."to_text", new."body_text", new."attachment_text");
END;
CREATE TRIGGER "_mailproto_messages:fts_ad" AFTER DELETE ON "mailproto_messages" BEGIN
    INSERT INTO "_mailproto_messages:fts"("_mailproto_messages:fts", rowid, "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text") VALUES ('delete', old."_doc", old."subject", old."from_address", old."from_name", old."to_text", old."body_text", old."attachment_text");
END;
CREATE TRIGGER "_mailproto_messages:fts_au" AFTER UPDATE OF "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text", "_doc" ON "mailproto_messages"
WHEN old."subject" IS NOT new."subject" OR old."from_address" IS NOT new."from_address" OR old."from_name" IS NOT new."from_name" OR old."to_text" IS NOT new."to_text" OR old."body_text" IS NOT new."body_text" OR old."attachment_text" IS NOT new."attachment_text" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_mailproto_messages:fts"("_mailproto_messages:fts", rowid, "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text") VALUES ('delete', old."_doc", old."subject", old."from_address", old."from_name", old."to_text", old."body_text", old."attachment_text");
    INSERT INTO "_mailproto_messages:fts"(rowid, "subject", "from_address", "from_name", "to_text", "body_text", "attachment_text") VALUES (new."_doc", new."subject", new."from_address", new."from_name", new."to_text", new."body_text", new."attachment_text");
END;
CREATE TABLE "mailproto_profiles" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "default_identity" TEXT REFERENCES "mailproto_identities"("id") ON DELETE SET NULL,
    "email_name" TEXT,
    "inbox" TEXT REFERENCES "mailproto_mailboxes"("id") ON DELETE SET NULL,
    "notify" TEXT NOT NULL DEFAULT 'all' CONSTRAINT "ck_mailproto_profiles_notify" CHECK ("notify" IN ('all', 'off')),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_profiles:user" ON "mailproto_profiles" ("user");
CREATE UNIQUE INDEX "ix_mailproto_profiles:email_name" ON "mailproto_profiles" ("email_name");
CREATE INDEX "ix_mailproto_profiles:_seq" ON "mailproto_profiles" ("_seq");
CREATE TABLE "mailproto_states" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "answered" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_states_answered" CHECK ("answered" IN (0, 1)),
    "deleted" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_states_deleted" CHECK ("deleted" IN (0, 1)),
    "draft" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_states_draft" CHECK ("draft" IN (0, 1)),
    "flagged" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_states_flagged" CHECK ("flagged" IN (0, 1)),
    "folder" TEXT NOT NULL REFERENCES "mailproto_folders"("id") ON DELETE CASCADE,
    "keywords" TEXT NOT NULL DEFAULT '',
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "message" TEXT NOT NULL REFERENCES "mailproto_messages"("id") ON DELETE CASCADE,
    "received_at" INTEGER NOT NULL CONSTRAINT "ck_mailproto_states_received_at" CHECK ("received_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "seen" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_states_seen" CHECK ("seen" IN (0, 1)),
    "thread" TEXT NOT NULL REFERENCES "mailproto_threads"("id") ON DELETE CASCADE,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "user_mailbox" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_states:message,user" ON "mailproto_states" ("message", "user");
CREATE INDEX "ix_mailproto_states:folder,received_at" ON "mailproto_states" ("folder", "received_at");
CREATE INDEX "ix_mailproto_states:user,thread" ON "mailproto_states" ("user", "thread");
CREATE INDEX "ix_mailproto_states:user_mailbox" ON "mailproto_states" ("user_mailbox");
CREATE INDEX "ix_mailproto_states:_seq" ON "mailproto_states" ("_seq");
CREATE TABLE "mailproto_thread_states" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "flagged" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_thread_states_flagged" CHECK ("flagged" BETWEEN -9007199254740991 AND 9007199254740991),
    "folders" TEXT NOT NULL DEFAULT '',
    "latest_at" INTEGER CONSTRAINT "ck_mailproto_thread_states_latest_at" CHECK ("latest_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "thread" TEXT NOT NULL REFERENCES "mailproto_threads"("id") ON DELETE CASCADE,
    "total" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_thread_states_total" CHECK ("total" BETWEEN -9007199254740991 AND 9007199254740991),
    "unread" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_thread_states_unread" CHECK ("unread" BETWEEN -9007199254740991 AND 9007199254740991),
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_mailproto_thread_states:thread,user" ON "mailproto_thread_states" ("thread", "user");
CREATE INDEX "ix_mailproto_thread_states:user,mailbox,latest_at" ON "mailproto_thread_states" ("user", "mailbox", "latest_at");
CREATE INDEX "ix_mailproto_thread_states:_seq" ON "mailproto_thread_states" ("_seq");
CREATE TABLE "mailproto_threads" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "has_attachments" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_threads_has_attachments" CHECK ("has_attachments" IN (0, 1)),
    "latest_at" INTEGER CONSTRAINT "ck_mailproto_threads_latest_at" CHECK ("latest_at" BETWEEN -8640000000000000 AND 8640000000000000),
    "mailbox" TEXT NOT NULL REFERENCES "mailproto_mailboxes"("id") ON DELETE CASCADE,
    "message_count" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_mailproto_threads_message_count" CHECK ("message_count" BETWEEN -9007199254740991 AND 9007199254740991),
    "participants" TEXT,
    "snippet" TEXT,
    "subject" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_mailproto_threads:mailbox,latest_at" ON "mailproto_threads" ("mailbox", "latest_at");
CREATE INDEX "ix_mailproto_threads:_seq" ON "mailproto_threads" ("_seq");
-- mailproto: the private tables, written by hand (spec 9.3, rulings 5 and 40)
CREATE TABLE "_mailproto_dkim_keys" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "domain" TEXT NOT NULL,
    "selector" TEXT NOT NULL,
    "algorithm" TEXT NOT NULL,
    "private_key" BLOB,
    "public_key" TEXT NOT NULL,
    "state" TEXT NOT NULL,
    "created_at" INTEGER NOT NULL,
    "active_at" INTEGER,
    "retire_at" INTEGER,
    UNIQUE ("domain", "selector")
) STRICT;
CREATE TABLE "_mailproto_queue" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "message" TEXT,
    "blob" TEXT NOT NULL,
    "sender" TEXT NOT NULL,
    "user" TEXT,
    "created_at" INTEGER NOT NULL,
    "expires_at" INTEGER NOT NULL,
    "require_tls" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE "_mailproto_queue_rcpts" (
    "queue" TEXT NOT NULL,
    "recipient" TEXT NOT NULL,
    "domain" TEXT NOT NULL,
    "status" TEXT NOT NULL,
    "attempts" INTEGER NOT NULL DEFAULT 0,
    "next_at" INTEGER,
    "last_code" TEXT,
    "last_at" INTEGER,
    "warned" INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY ("queue", "recipient")
) STRICT;
CREATE INDEX "_mailproto_queue_rcpts_status_next_at" ON "_mailproto_queue_rcpts" ("status", "next_at");
CREATE INDEX "_mailproto_queue_rcpts_domain" ON "_mailproto_queue_rcpts" ("domain");
CREATE TABLE "_mailproto_imap_folders" (
    "user" TEXT NOT NULL,
    "folder" TEXT NOT NULL,
    "uid_validity" INTEGER NOT NULL,
    "uid_next" INTEGER NOT NULL,
    "synced_seq" INTEGER NOT NULL DEFAULT 0,
    "database_id" INTEGER NOT NULL,
    PRIMARY KEY ("user", "folder")
) STRICT;
CREATE TABLE "_mailproto_imap_uids" (
    "user" TEXT NOT NULL,
    "folder" TEXT NOT NULL,
    "uid" INTEGER NOT NULL,
    "state" TEXT NOT NULL,
    "message" TEXT NOT NULL,
    "modseq" INTEGER NOT NULL,
    PRIMARY KEY ("user", "folder", "uid"),
    UNIQUE ("user", "folder", "state")
) STRICT;
CREATE TABLE "_mailproto_imap_vanished" (
    "user" TEXT NOT NULL,
    "folder" TEXT NOT NULL,
    "uid" INTEGER NOT NULL,
    "modseq" INTEGER NOT NULL,
    "at" INTEGER NOT NULL,
    PRIMARY KEY ("user", "folder", "uid")
) STRICT;
CREATE TABLE "_mailproto_send_log" (
    "user" TEXT NOT NULL,
    "at" INTEGER NOT NULL,
    "recipients" INTEGER NOT NULL
) STRICT;
CREATE INDEX "_mailproto_send_log_user_at" ON "_mailproto_send_log" ("user", "at");
CREATE INDEX "_mailproto_send_log_at" ON "_mailproto_send_log" ("at");
CREATE TABLE "_mailproto_mta_sts" (
    "domain" TEXT PRIMARY KEY NOT NULL,
    "policy_id" TEXT NOT NULL,
    "mode" TEXT NOT NULL,
    "mx" TEXT NOT NULL,
    "max_age" INTEGER NOT NULL,
    "fetched_at" INTEGER NOT NULL
) STRICT;
CREATE TABLE "_mailproto_webhook_events" (
    "provider" TEXT NOT NULL,
    "event_id" TEXT NOT NULL,
    "at" INTEGER NOT NULL,
    PRIMARY KEY ("provider", "event_id")
) STRICT;
CREATE TABLE "_mailproto_cursors" (
    "name" TEXT NOT NULL PRIMARY KEY,
    "seq" INTEGER NOT NULL
) STRICT;
CREATE TABLE "_mailproto_after_commit" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "kind" TEXT NOT NULL,
    "message" TEXT NOT NULL,
    "mailbox" TEXT NOT NULL,
    "user" TEXT NOT NULL DEFAULT '',
    "created_at" INTEGER NOT NULL,
    "attempts" INTEGER NOT NULL DEFAULT 0,
    "next_at" INTEGER NOT NULL,
    UNIQUE ("kind", "message", "user")
) STRICT;
CREATE INDEX "_mailproto_after_commit_next_at" ON "_mailproto_after_commit" ("next_at");
-- down
-- This step loses the data of: mailproto_addresses, mailproto_deliveries, mailproto_domain_groups, mailproto_domains, mailproto_folders, mailproto_identities, mailproto_mailboxes, mailproto_members, mailproto_messages, mailproto_profiles, mailproto_states, mailproto_thread_states, mailproto_threads
-- This step frees the files of: mailproto/messages.html
-- This step frees the files of: mailproto/messages.raw
DROP TABLE "mailproto_addresses";
DROP TABLE "mailproto_deliveries";
DROP TABLE "mailproto_domain_groups";
DROP TABLE "mailproto_domains";
DROP TABLE "mailproto_folders";
DROP TABLE "mailproto_identities";
DROP TABLE "mailproto_mailboxes";
DROP TABLE "mailproto_members";
DROP TRIGGER "_mailproto_messages:fts_ad";
DROP TRIGGER "_mailproto_messages:fts_ai";
DROP TRIGGER "_mailproto_messages:fts_au";
DROP TABLE "_mailproto_messages:fts";
DROP TABLE "mailproto_messages";
DROP TABLE "mailproto_profiles";
DROP TABLE "mailproto_states";
DROP TABLE "mailproto_thread_states";
DROP TABLE "mailproto_threads";
-- mailproto: the private tables, written by hand (spec 9.3, rulings 5 and 40)
DROP TABLE "_mailproto_after_commit";
DROP TABLE "_mailproto_cursors";
DROP TABLE "_mailproto_webhook_events";
DROP TABLE "_mailproto_mta_sts";
DROP TABLE "_mailproto_send_log";
DROP TABLE "_mailproto_imap_vanished";
DROP TABLE "_mailproto_imap_uids";
DROP TABLE "_mailproto_imap_folders";
DROP TABLE "_mailproto_queue_rcpts";
DROP TABLE "_mailproto_queue";
DROP TABLE "_mailproto_dkim_keys";
