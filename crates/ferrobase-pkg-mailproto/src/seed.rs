//! The seed of the package (spec 28.6; plan mail-2 rulings 32 and 37).
//!
//! The seed has no `PackageData` (ruling 32). It writes each row with `SeedContext::put` and a static statement, with
//! the values that the functions of the pipeline give: the rows of a profile, a personal mailbox, its owner row and its
//! special folders (the same functions as the reconciler, with [`email_name`]); the index row of a message from
//! [`parse_message`]; the thread, state and `thread_states` rows of a delivery. Each id is `cx.id(<key>)`, so a second
//! run writes the same rows again. Each time comes from the `Date` of its corpus message (else
//! `FALLBACK_RECEIVED_MS`), never from the seed clock, so a second run writes the same values: its puts only mark.
//!
//! The seed writes:
//! - for each user of the app who is not a guest, is not deleted (core spec 6a) and has no profile: a profile and a
//!   personal mailbox with its `owner` row;
//! - the domain [`DOMAIN`] (coverage `everyone`);
//! - the shared mailbox [`SUPPORT`] with an `owner`, a `member` and a `reader` (the first users who are not guests, in id
//!   order). When a seed of the app made the core group [`TEAM`] before this seed, the group is the `member` (ruling
//!   37); the seed cannot write a core row, so with no such group a user is the `member`;
//! - the address `support@` and the catch-all `*@` of the domain, to the shared mailbox;
//! - the six special folders of each mailbox (one set for each mailbox: the state is shared);
//! - the twelve messages of [`CORPUS`] in the shared mailbox, with their threads, one shared state row for each message
//!   (in the inbox), one `thread_states` row for each thread, and the counters of the mailbox;
//! - one demo draft of the `owner` of the shared mailbox (its `sent_by`), in its Drafts folder: a message with no thread
//!   and a state row with no thread. Each member reads it. It counts in the quota and in no summary.
//!
//! The seed is a job of the superuser: it writes with static statements and no rule applies. Each row is derived from
//! the users and the corpus as the store, the reconciler and the summaries make it, so it holds the server invariants
//! (`states.thread` is null exactly for the draft).
//!
//! A row that exists with another id (a user or the reconciler made it) is used as it is, and the seed does not write
//! it. A blob is stored only for a message row that has none yet, so a second run stores no new blob.
//!
//! The run gives the files service (`SeedContext::files`); with none the seed fails with `mail_seed_no_files`. It
//! never skips the messages.
use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use ferrobase_data::files::FileRecord;
use ferrobase_data::{Row, Value, WriteError};
use ferrobase_packages::package_data::PackageFiles;
use ferrobase_packages::rust_package::{PackageError, SeedContext};
use rusqlite::OptionalExtension as _;

use crate::DECL;
use crate::folders::{name_of, special_folder_row};
use crate::model::{Direction, MemberRole, SpecialFolder, Verdict};
use crate::reconcile::{MemberTarget, email_name, member_row, owner_member_row, personal_mailbox_row, profile_row};
use crate::store::blob::{RawSource, put_raw};
use crate::store::deliver::{
    CopyMeta, CopyTarget, QuotaMode, StateFields, StateTarget, has_prefix, message_row, new_thread_row, size_of, state_row, thread_update,
};
use crate::store::parse::{ParseLimits, ParsedMessage, parse_message};
use crate::threads::{Summary, thread_state_row};

/// The domain of the seed.
pub const DOMAIN: &str = "example.test";

/// The name of the shared mailbox of the seed, and the local part of its address.
pub const SUPPORT: &str = "support";

/// The name of the core group that is the `member` of [`SUPPORT`] when it exists (ruling 37).
pub const TEAM: &str = "team";

/// The local part of the catch-all address.
const CATCH_ALL: &str = "*";

/// The receipt time of a corpus message with no good `Date` header: 2026-12-15 00:00 UTC, in milliseconds.
const FALLBACK_RECEIVED_MS: i64 = 1_797_292_800_000;

/// The messages of the seed: the name of each corpus fixture (`tests/fixtures/<name>.eml`) and its bytes.
pub const CORPUS: [(&str, &[u8]); 12] = [
    ("alternative", include_bytes!("../tests/fixtures/alternative.eml")),
    ("attachments", include_bytes!("../tests/fixtures/attachments.eml")),
    ("calendar", include_bytes!("../tests/fixtures/calendar.eml")),
    ("charsets", include_bytes!("../tests/fixtures/charsets.eml")),
    ("dkim-signed", include_bytes!("../tests/fixtures/dkim-signed.eml")),
    ("forwarded", include_bytes!("../tests/fixtures/forwarded.eml")),
    ("forwarded-b64", include_bytes!("../tests/fixtures/forwarded-b64.eml")),
    ("nested", include_bytes!("../tests/fixtures/nested.eml")),
    ("plain", include_bytes!("../tests/fixtures/plain.eml")),
    ("related", include_bytes!("../tests/fixtures/related.eml")),
    ("smime-signed", include_bytes!("../tests/fixtures/smime-signed.eml")),
    ("text-parts", include_bytes!("../tests/fixtures/text-parts.eml")),
];

/// The name of the demo draft among the stored messages of a run.
const DRAFT_NAME: &str = "draft";

/// The demo draft of the owner of the shared mailbox (task S7): a reply that is not sent yet.
const DRAFT: &[u8] = b"Message-ID: <seed-draft@example.test>\r\n\
Date: Tue, 15 Dec 2026 09:30:00 +0000\r\n\
From: Support <support@example.test>\r\n\
To: customer@example.org\r\n\
Subject: Your question about the invoice\r\n\
MIME-Version: 1.0\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Hello,\r\n\
\r\n\
Thank you for your message. We will send the corrected invoice soon.\r\n";

/// Each message that the seed stores: the corpus, then the demo draft.
fn seed_messages() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    CORPUS.into_iter().chain([(DRAFT_NAME, DRAFT)])
}

/// The core role of a guest: a guest gets no profile and no place in the shared mailbox.
const GUEST: &str = "guest";

/// The statements of one row shape: `columns[0]` is `id`; `insert` binds the columns in order as `?1`..`?n`, and
/// `update` sets each other column from the same numbers `WHERE id = ?1`.
struct Table {
    collection: &'static str,
    columns: &'static [&'static str],
    insert: &'static str,
    update: &'static str,
}

const DOMAINS: Table = Table {
    collection: "mailproto/domains",
    columns: &["id", "name", "coverage", "status", "inbound", "outbound"],
    insert: "INSERT INTO \"mailproto_domains\" (\"id\", \"name\", \"coverage\", \"status\", \"inbound\", \"outbound\") \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    update: "UPDATE \"mailproto_domains\" SET \"name\" = ?2, \"coverage\" = ?3, \"status\" = ?4, \"inbound\" = ?5, \
             \"outbound\" = ?6 WHERE \"id\" = ?1",
};

const PERSONAL_MAILBOXES: Table = Table {
    collection: "mailproto/mailboxes",
    columns: &["id", "kind", "owner", "name", "display_name"],
    insert: "INSERT INTO \"mailproto_mailboxes\" (\"id\", \"kind\", \"owner\", \"name\", \"display_name\") VALUES (?1, ?2, ?3, ?4, ?5)",
    update: "UPDATE \"mailproto_mailboxes\" SET \"kind\" = ?2, \"owner\" = ?3, \"name\" = ?4, \"display_name\" = ?5 WHERE \"id\" = ?1",
};

const SHARED_MAILBOXES: Table = Table {
    collection: "mailproto/mailboxes",
    columns: &["id", "kind", "name", "display_name", "used_bytes", "message_count"],
    insert: "INSERT INTO \"mailproto_mailboxes\" (\"id\", \"kind\", \"name\", \"display_name\", \"used_bytes\", \"message_count\") \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    update: "UPDATE \"mailproto_mailboxes\" SET \"kind\" = ?2, \"name\" = ?3, \"display_name\" = ?4, \"used_bytes\" = ?5, \
             \"message_count\" = ?6 WHERE \"id\" = ?1",
};

const MEMBERS: Table = Table {
    collection: "mailproto/members",
    columns: &["id", "mailbox", "user", "group_id", "role"],
    insert: "INSERT INTO \"mailproto_members\" (\"id\", \"mailbox\", \"user\", \"group_id\", \"role\") VALUES (?1, ?2, ?3, ?4, ?5)",
    update: "UPDATE \"mailproto_members\" SET \"mailbox\" = ?2, \"user\" = ?3, \"group_id\" = ?4, \"role\" = ?5 WHERE \"id\" = ?1",
};

const PROFILES: Table = Table {
    collection: "mailproto/profiles",
    columns: &["id", "user", "email_name", "inbox"],
    insert: "INSERT INTO \"mailproto_profiles\" (\"id\", \"user\", \"email_name\", \"inbox\") VALUES (?1, ?2, ?3, ?4)",
    update: "UPDATE \"mailproto_profiles\" SET \"user\" = ?2, \"email_name\" = ?3, \"inbox\" = ?4 WHERE \"id\" = ?1",
};

const FOLDERS: Table = Table {
    collection: "mailproto/folders",
    columns: &["id", "mailbox", "name", "special"],
    insert: "INSERT INTO \"mailproto_folders\" (\"id\", \"mailbox\", \"name\", \"special\") VALUES (?1, ?2, ?3, ?4)",
    update: "UPDATE \"mailproto_folders\" SET \"mailbox\" = ?2, \"name\" = ?3, \"special\" = ?4 WHERE \"id\" = ?1",
};

const ADDRESSES: Table = Table {
    collection: "mailproto/addresses",
    columns: &["id", "domain", "local_part", "mailbox", "source"],
    insert: "INSERT INTO \"mailproto_addresses\" (\"id\", \"domain\", \"local_part\", \"mailbox\", \"source\") VALUES (?1, ?2, ?3, ?4, ?5)",
    update: "UPDATE \"mailproto_addresses\" SET \"domain\" = ?2, \"local_part\" = ?3, \"mailbox\" = ?4, \"source\" = ?5 WHERE \"id\" = ?1",
};

const THREADS: Table = Table {
    collection: "mailproto/threads",
    columns: &[
        "id",
        "mailbox",
        "subject",
        "snippet",
        "latest_at",
        "message_count",
        "has_attachments",
        "participants",
        "latest_subject",
        "senders",
    ],
    insert: "INSERT INTO \"mailproto_threads\" (\"id\", \"mailbox\", \"subject\", \"snippet\", \"latest_at\", \"message_count\", \
             \"has_attachments\", \"participants\", \"latest_subject\", \"senders\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    update: "UPDATE \"mailproto_threads\" SET \"mailbox\" = ?2, \"subject\" = ?3, \"snippet\" = ?4, \"latest_at\" = ?5, \
             \"message_count\" = ?6, \"has_attachments\" = ?7, \"participants\" = ?8, \"latest_subject\" = ?9, \"senders\" = ?10 \
             WHERE \"id\" = ?1",
};

const MESSAGES: Table = Table {
    collection: "mailproto/messages",
    columns: &[
        "id",
        "mailbox",
        "thread",
        "raw",
        "size",
        "direction",
        "message_id",
        "in_reply_to",
        "reference_ids",
        "subject",
        "from_name",
        "from_address",
        "reply_to",
        "to_text",
        "cc_text",
        "date",
        "received_at",
        "snippet",
        "has_attachments",
        "parts",
        "auth",
        "verdict",
        "score",
        "reasons",
        "envelope_from",
        "delivered_to",
        "sent_by",
        "body_text",
    ],
    insert: "INSERT INTO \"mailproto_messages\" (\"id\", \"mailbox\", \"thread\", \"raw\", \"size\", \"direction\", \"message_id\", \
             \"in_reply_to\", \"reference_ids\", \"subject\", \"from_name\", \"from_address\", \"reply_to\", \"to_text\", \"cc_text\", \
             \"date\", \"received_at\", \"snippet\", \"has_attachments\", \"parts\", \"auth\", \"verdict\", \"score\", \"reasons\", \
             \"envelope_from\", \"delivered_to\", \"sent_by\", \"body_text\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, \
             ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)",
    update: "UPDATE \"mailproto_messages\" SET \"mailbox\" = ?2, \"thread\" = ?3, \"raw\" = ?4, \"size\" = ?5, \"direction\" = ?6, \
             \"message_id\" = ?7, \"in_reply_to\" = ?8, \"reference_ids\" = ?9, \"subject\" = ?10, \"from_name\" = ?11, \
             \"from_address\" = ?12, \"reply_to\" = ?13, \"to_text\" = ?14, \"cc_text\" = ?15, \"date\" = ?16, \"received_at\" = ?17, \
             \"snippet\" = ?18, \"has_attachments\" = ?19, \"parts\" = ?20, \"auth\" = ?21, \"verdict\" = ?22, \"score\" = ?23, \
             \"reasons\" = ?24, \"envelope_from\" = ?25, \"delivered_to\" = ?26, \"sent_by\" = ?27, \"body_text\" = ?28 WHERE \"id\" = ?1",
};

const STATES: Table = Table {
    collection: "mailproto/states",
    columns: &["id", "message", "mailbox", "thread", "folder", "seen", "flagged", "draft", "received_at"],
    insert: "INSERT INTO \"mailproto_states\" (\"id\", \"message\", \"mailbox\", \"thread\", \"folder\", \"seen\", \"flagged\", \
             \"draft\", \"received_at\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    update: "UPDATE \"mailproto_states\" SET \"message\" = ?2, \"mailbox\" = ?3, \"thread\" = ?4, \"folder\" = ?5, \"seen\" = ?6, \
             \"flagged\" = ?7, \"draft\" = ?8, \"received_at\" = ?9 WHERE \"id\" = ?1",
};

const THREAD_STATES: Table = Table {
    collection: "mailproto/thread_states",
    columns: &["id", "thread", "mailbox", "unread", "total", "flagged", "latest_at", "folders"],
    insert: "INSERT INTO \"mailproto_thread_states\" (\"id\", \"thread\", \"mailbox\", \"unread\", \"total\", \"flagged\", \
             \"latest_at\", \"folders\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    update: "UPDATE \"mailproto_thread_states\" SET \"thread\" = ?2, \"mailbox\" = ?3, \"unread\" = ?4, \"total\" = ?5, \
             \"flagged\" = ?6, \"latest_at\" = ?7, \"folders\" = ?8 WHERE \"id\" = ?1",
};

/// A failure of the seed with `code`.
fn failure(code: &'static str, message: impl Into<String>) -> PackageError {
    PackageError { code, message: message.into() }
}

/// A failed read or write of the seed.
fn failed(error: &dyn std::fmt::Display) -> PackageError {
    failure("mail_seed_failed", error.to_string())
}

/// `cx.id(key)`: each key of the seed is a valid id key.
fn keyed(cx: &SeedContext, key: &str) -> Result<String, PackageError> {
    cx.id(key).ok_or_else(|| failure("mail_seed_key", "a key of the seed is not an id key"))
}

/// Runs the blocking work of the seed on the blocking pool (`PackageDb` and `SeedContext::put` block their thread).
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, PackageError> + Send + 'static) -> Result<T, PackageError> {
    ferrobase_spawn::spawn_blocking(work).await.map_err(|_| failure("mail_seed_failed", "a blocking step of the seed did not end"))?
}

/// The default of the integer key `key` of the decl: the seed run has no settings of the package.
fn decl_default(key: &str) -> Option<u64> {
    DECL.config.iter().find(|decl| decl.key == key)?.default?.parse().ok()
}

/// The parse limits of the default settings, and the most bytes of one message.
fn default_limits() -> Result<ParseLimits, PackageError> {
    let missing = || failure("mail_seed_failed", "the decl has no default of a parse limit");
    let size = |key: &str| decl_default(key).and_then(|value| usize::try_from(value).ok()).ok_or_else(missing);
    Ok(ParseLimits {
        max_parts: size("maxIndexedParts")?,
        max_text_bytes: size("maxIndexedTextBytes")?,
        max_message_bytes: decl_default("maxMessageBytes").ok_or_else(missing)?,
    })
}

/// A user of the app.
#[derive(Clone)]
struct User {
    id: String,
    /// A guest or a deleted user (core spec 6a): the seed gives it nothing.
    no_mail: bool,
    name: Option<String>,
    email: Option<String>,
    username: Option<String>,
}

/// The rows that exist when the seed starts.
#[derive(Default)]
struct World {
    /// Each user, in id order.
    users: Vec<User>,
    /// The id and the email name of the profile of each user, by user.
    profiles: BTreeMap<String, (String, Option<String>)>,
    /// The id of the personal mailbox of each user, by user.
    personal: BTreeMap<String, String>,
    /// The email names of the profiles and the local parts of the addresses: a new profile does not take them.
    taken: BTreeSet<String>,
    /// The id of each special folder, by (mailbox, special).
    folders: BTreeMap<(String, String), String>,
    /// The id of the domain [`DOMAIN`].
    domain: Option<String>,
    /// The id of each address of the domain, by local part.
    addresses: BTreeMap<String, String>,
    /// The id of the group [`TEAM`].
    team: Option<String>,
    /// The `raw` of each message of the seed that exists, by message id.
    raws: BTreeMap<String, String>,
    /// The id and the size of each message of the shared mailbox.
    support_sizes: BTreeMap<String, i64>,
}

/// The text column `index` of a row.
fn column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<String>> {
    row.get(index)
}

impl World {
    /// Reads the rows of the world with static statements.
    fn read(cx: &SeedContext, messages: Vec<String>, support: String) -> Result<World, PackageError> {
        let domain = DOMAIN.to_string();
        cx.db()
            .read(move |conn| {
                let mut world = World::default();
                let mut users = conn.prepare("SELECT id, role, name, email, username, deleted FROM users ORDER BY id")?;
                world.users = users
                    .query_map([], |row| {
                        Ok(User {
                            id: row.get(0)?,
                            no_mail: column(row, 1)?.as_deref() == Some(GUEST) || row.get::<_, bool>(5)?,
                            name: column(row, 2)?,
                            email: column(row, 3)?,
                            username: column(row, 4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let mut profiles = conn.prepare("SELECT user, id, email_name FROM mailproto_profiles")?;
                for profile in profiles.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, column(row, 2)?)))? {
                    let (user, id, name) = profile?;
                    world.taken.extend(name.clone());
                    world.profiles.insert(user, (id, name));
                }
                let mut personal =
                    conn.prepare("SELECT owner, id FROM mailproto_mailboxes WHERE kind = 'personal' AND owner IS NOT NULL ORDER BY id")?;
                for mailbox in personal.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
                    let (owner, id) = mailbox?;
                    world.personal.entry(owner).or_insert(id);
                }
                let mut locals = conn.prepare("SELECT local_part FROM mailproto_addresses")?;
                for local in locals.query_map([], |row| row.get::<_, String>(0))? {
                    world.taken.insert(local?);
                }
                let mut folders = conn.prepare("SELECT mailbox, special, id FROM mailproto_folders WHERE special IS NOT NULL")?;
                for folder in folders.query_map([], |row| Ok(((row.get(0)?, row.get(1)?), row.get::<_, String>(2)?)))? {
                    let (key, id) = folder?;
                    world.folders.insert(key, id);
                }
                world.domain = conn
                    .query_row("SELECT id FROM mailproto_domains WHERE name = ?1", [&domain], |row| row.get::<_, String>(0))
                    .optional()?;
                if let Some(domain) = &world.domain {
                    let mut addresses = conn.prepare("SELECT local_part, id FROM mailproto_addresses WHERE domain = ?1")?;
                    for address in addresses.query_map([domain], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
                        let (local, id) = address?;
                        world.addresses.insert(local, id);
                    }
                }
                world.team =
                    conn.query_row("SELECT id FROM user_groups WHERE name = ?1", [TEAM], |row| row.get::<_, String>(0)).optional()?;
                for message in messages {
                    let raw = conn
                        .query_row("SELECT raw FROM mailproto_messages WHERE id = ?1", [&message], |row| row.get::<_, String>(0))
                        .optional()?;
                    if let Some(raw) = raw {
                        world.raws.insert(message, raw);
                    }
                }
                let mut sizes = conn.prepare("SELECT id, size FROM mailproto_messages WHERE mailbox = ?1")?;
                for size in sizes.query_map([&support], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))? {
                    let (id, size) = size?;
                    world.support_sizes.insert(id, size);
                }
                Ok(world)
            })
            .map_err(|error| failed(&error))
    }

    /// The users who are not guests and not deleted, in id order.
    fn members(&self) -> Vec<&User> {
        self.users.iter().filter(|user| !user.no_mail).collect()
    }
}

/// One row to put: its statements and its values.
struct Put {
    table: &'static Table,
    row: Row,
}

/// The id of a row of the seed: the id of the row that exists, else `cx.id(key)`. The row is the seed's own (to put)
/// when it has the keyed id.
fn slot(cx: &SeedContext, key: &str, found: Option<&String>) -> Result<(String, bool), PackageError> {
    let ours = keyed(cx, key)?;
    Ok(match found {
        Some(id) if *id != ours => (id.clone(), false),
        _ => (ours, true),
    })
}

/// Writes `row` with the statements of `table`: `INSERT` for a new row, `UPDATE` for a row that exists. A row whose
/// fields are not the columns of the statements is refused, so a field that a builder adds is never dropped.
fn write_row(tx: &rusqlite::Transaction<'_>, exists: bool, table: &Table, row: &Row) -> Result<(), WriteError> {
    let same = row.len() == table.columns.len() && table.columns.iter().all(|column| row.contains_key(*column));
    if !same {
        return Err(WriteError::Storage(format!("a seed row of {} does not have the columns of its statement", table.collection)));
    }
    let values: Vec<&Value> = table.columns.iter().filter_map(|column| row.get(*column)).collect();
    let sql = if exists { table.update } else { table.insert };
    tx.execute(sql, rusqlite::params_from_iter(values)).map(drop).map_err(|error| WriteError::Storage(error.to_string()))
}

/// Puts each row in order: one reentrant write for each row (`SeedContext::put`).
fn put_all(cx: &SeedContext, puts: Vec<Put>) -> Result<(), PackageError> {
    for Put { table, row } in puts {
        let Some(Value::Text(id)) = row.get("id").cloned() else {
            return Err(failure("mail_seed_failed", "a seed row has no id"));
        };
        cx.put(table.collection, &id, move |tx, exists| write_row(tx, exists, table, &row))
            .map_err(|error| failure(error.code(), error.to_string()))?;
    }
    Ok(())
}

/// The rows of the seed, in the order of their references.
#[derive(Default)]
struct Plan {
    puts: Vec<Put>,
}

impl Plan {
    fn put(&mut self, table: &'static Table, row: Row, ours: bool) {
        if ours {
            self.puts.push(Put { table, row });
        }
    }

    /// The six special folders of `mailbox`; gives the id of each by special.
    fn folders(&mut self, cx: &SeedContext, world: &World, mailbox: &str) -> Result<BTreeMap<&'static str, String>, PackageError> {
        let mut ids = BTreeMap::new();
        for special in SpecialFolder::ALL.iter().copied() {
            let found = world.folders.get(&(mailbox.to_string(), special.as_str().to_string()));
            let (id, ours) = slot(cx, &format!("folder:{mailbox}:{}", special.as_str()), found)?;
            self.put(&FOLDERS, special_folder_row(&id, mailbox, special, name_of(special)), ours);
            ids.insert(special.as_str(), id);
        }
        Ok(ids)
    }

    /// The profile, the personal mailbox with its owner row and the folders of each user who is not a guest.
    fn profiles(&mut self, cx: &SeedContext, world: &mut World) -> Result<(), PackageError> {
        let users: Vec<User> = world.members().into_iter().cloned().collect();
        for User { id: user, name: display, email, username, .. } in users {
            let profile = world.profiles.get(&user).cloned();
            let name = match profile.as_ref().and_then(|(_, name)| name.clone()) {
                Some(name) => name,
                None => email_name(email.as_deref(), username.as_deref(), &|name| world.taken.contains(name))
                    .map_err(|error| failure("mail_no_free_name", error.to_string()))?,
            };
            world.taken.insert(name.clone());
            let (mailbox, ours) = slot(cx, &format!("mailbox:{user}"), world.personal.get(&user))?;
            self.put(&PERSONAL_MAILBOXES, personal_mailbox_row(&mailbox, &user, &name, display.as_deref()), ours);
            if ours {
                self.put(&MEMBERS, owner_member_row(&keyed(cx, &format!("member:{user}"))?, &mailbox, &user), true);
            }
            let (profile, ours) = slot(cx, &format!("profile:{user}"), profile.as_ref().map(|(id, _)| id))?;
            self.put(&PROFILES, profile_row(&profile, &user, &name, &mailbox), ours);
            self.folders(cx, world, &mailbox)?;
        }
        Ok(())
    }
}

/// One message of the corpus with its blob and its parse.
struct Stored {
    name: &'static str,
    id: String,
    blob: FileRecord,
    parsed: ParsedMessage,
}

/// The `member` and the `reader` of the shared mailbox, and its owner: see the module text.
struct Roles {
    /// (role, key, who) of each member row.
    rows: Vec<(MemberRole, &'static str, Target)>,
    /// The `owner` user: the author of the demo draft.
    owner: Option<String>,
}

/// Who a member row of the shared mailbox names.
enum Target {
    User(String),
    Group(String),
}

/// The roles of the shared mailbox (ruling 37): the first user who is not a guest is the `owner`, the group [`TEAM`]
/// (else the second user) is the `member`, and the next user is the `reader`.
fn roles(world: &World) -> Roles {
    let members: Vec<String> = world.members().iter().map(|user| user.id.clone()).collect();
    let mut direct = members.iter();
    let mut rows = Vec::new();
    let owner = direct.next().cloned();
    if let Some(owner) = &owner {
        rows.push((MemberRole::Owner, "owner", Target::User(owner.clone())));
    }
    match &world.team {
        Some(team) => rows.push((MemberRole::Member, "member", Target::Group(team.clone()))),
        None => {
            if let Some(member) = direct.next() {
                rows.push((MemberRole::Member, "member", Target::User(member.clone())));
            }
        }
    }
    if let Some(reader) = direct.next() {
        rows.push((MemberRole::Reader, "reader", Target::User(reader.clone())));
    }
    Roles { rows, owner }
}

/// The thread of `parsed` among the threads of the seed (spec 15.2 step 2): the thread of the message of
/// `In-Reply-To`, else of the newest known id of `References`, else (for a subject with a prefix) the newest thread with
/// the same key. The fixture dates of the seed are on one day, so the window of `threadSubjectDays` holds each one.
fn thread_index(threads: &[Row], by_message_id: &BTreeMap<String, usize>, parsed: &ParsedMessage) -> Option<usize> {
    let ids = parsed.in_reply_to.iter().chain(parsed.references.iter().rev());
    for id in ids {
        if let Some(index) = by_message_id.get(id) {
            return Some(*index);
        }
    }
    if parsed.thread_key.is_empty() || !has_prefix(&parsed.subject) {
        return None;
    }
    threads.iter().rposition(|row| row.get("subject") == Some(&Value::Text(parsed.thread_key.clone())))
}

/// The id of the text field `name` of `row`.
fn id_of(row: &Row) -> String {
    match row.get("id") {
        Some(Value::Text(id)) => id.clone(),
        _ => String::new(),
    }
}

/// The rows of the domain, the shared mailbox, its members, folders and addresses, and the messages with their threads,
/// states and `thread_states`.
fn support(cx: &SeedContext, world: &World, plan: &mut Plan, stored: &[Stored]) -> Result<(), PackageError> {
    let (domain, ours) = slot(cx, &format!("domain:{DOMAIN}"), world.domain.as_ref())?;
    let domain_row = [
        ("id", Value::Text(domain.clone())),
        ("name", Value::Text(DOMAIN.to_string())),
        ("coverage", Value::Text("everyone".to_string())),
        ("status", Value::Text("active".to_string())),
        ("inbound", Value::Bool(true)),
        ("outbound", Value::Bool(true)),
    ];
    plan.put(&DOMAINS, domain_row.into_iter().map(|(key, value)| (key.to_string(), value)).collect(), ours);

    let mailbox = keyed(cx, &format!("mailbox:{SUPPORT}"))?;
    let roles = roles(world);
    // The demo draft needs an author: with no user, it is not written and does not count.
    let written: Vec<&Stored> = stored.iter().filter(|message| message.name != DRAFT_NAME || roles.owner.is_some()).collect();
    let seeded: BTreeSet<&str> = written.iter().map(|message| message.id.as_str()).collect();
    let others: i64 = world.support_sizes.iter().filter(|(id, _)| !seeded.contains(id.as_str())).map(|(_, size)| *size).sum();
    let used = written.iter().map(|message| size_of(&message.blob)).sum::<i64>().saturating_add(others);
    let count =
        i64::try_from(world.support_sizes.keys().filter(|id| !seeded.contains(id.as_str())).count() + written.len()).unwrap_or(i64::MAX);
    let mailbox_row = [
        ("id", Value::Text(mailbox.clone())),
        ("kind", Value::Text("shared".to_string())),
        ("name", Value::Text(SUPPORT.to_string())),
        ("display_name", Value::Text("Support".to_string())),
        ("used_bytes", Value::Int(used)),
        ("message_count", Value::Int(count)),
    ];
    plan.put(&SHARED_MAILBOXES, mailbox_row.into_iter().map(|(key, value)| (key.to_string(), value)).collect(), true);

    for (role, key, target) in &roles.rows {
        let who = match target {
            Target::User(user) => MemberTarget::User(user),
            Target::Group(group) => MemberTarget::Group(group),
        };
        plan.put(&MEMBERS, member_row(&keyed(cx, &format!("member:{SUPPORT}:{key}"))?, &mailbox, who, *role), true);
    }
    let folders = plan.folders(cx, world, &mailbox)?;
    let folder = |special: SpecialFolder| {
        folders.get(special.as_str()).cloned().ok_or_else(|| failure("mail_seed_failed", "a special folder of the seed has no id"))
    };
    let (inbox, drafts) = (folder(SpecialFolder::Inbox)?, folder(SpecialFolder::Drafts)?);

    let mut delivered_to = None;
    for local in [SUPPORT, CATCH_ALL] {
        let (address, ours) = slot(cx, &format!("address:{local}@{DOMAIN}"), world.addresses.get(local))?;
        let row = [
            ("id", Value::Text(address.clone())),
            ("domain", Value::Text(domain.clone())),
            ("local_part", Value::Text(local.to_string())),
            ("mailbox", Value::Text(mailbox.clone())),
            ("source", Value::Text("manual".to_string())),
        ];
        plan.put(&ADDRESSES, row.into_iter().map(|(key, value)| (key.to_string(), value)).collect(), ours);
        delivered_to.get_or_insert(address);
    }

    let (drafts_stored, corpus): (Vec<&Stored>, Vec<&Stored>) = written.into_iter().partition(|message| message.name == DRAFT_NAME);
    messages(cx, plan, &corpus, (&mailbox, delivered_to), &inbox)?;
    if let (Some(author), Some(draft)) = (&roles.owner, drafts_stored.first()) {
        demo_draft(cx, plan, draft, (&mailbox, &drafts), author)?;
    }
    Ok(())
}

/// The demo draft of `author` (the owner of the shared mailbox; its `sent_by`) in the Drafts folder `drafts` of
/// `mailbox`: a message with no thread, and its state row with no thread. Each member reads it, as each other message of
/// the mailbox. It counts in the quota of the mailbox, and in no thread summary.
fn demo_draft(
    cx: &SeedContext,
    plan: &mut Plan,
    draft: &Stored,
    (mailbox, drafts): (&str, &str),
    author: &str,
) -> Result<(), PackageError> {
    let received_at = draft.parsed.date.unwrap_or(FALLBACK_RECEIVED_MS);
    let state = StateTarget { folder: SpecialFolder::Drafts, seen: true, flagged: false };
    let target = CopyTarget { mailbox: mailbox.to_string(), delivered_to: None, state };
    let meta = CopyMeta {
        id: draft.id.clone(),
        direction: Direction::Draft,
        verdict: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        auth: None,
        envelope_from: None,
        sent_by: Some(author.to_string()),
        received_at,
        quota: QuotaMode::Grace,
    };
    plan.put(&MESSAGES, message_row(&draft.blob, &draft.parsed, &target, &meta, None).map_err(|error| failed(&error))?, true);
    let id = keyed(cx, &format!("state:{}", draft.name))?;
    let fields = StateFields { id: &id, message: &draft.id, mailbox, thread: None, folder: drafts, received_at };
    plan.put(&STATES, state_row(fields, &state), true);
    Ok(())
}

/// The threads, the messages, the shared states (one for each message, in `inbox`) and the `thread_states` (one for each
/// thread) of the corpus in `mailbox`.
fn messages(
    cx: &SeedContext,
    plan: &mut Plan,
    stored: &[&Stored],
    (mailbox, delivered_to): (&str, Option<String>),
    inbox: &str,
) -> Result<(), PackageError> {
    let mut threads: Vec<Row> = Vec::new();
    let mut by_message_id = BTreeMap::new();
    let mut message_rows = Vec::new();
    let mut state_rows = Vec::new();
    let mut summaries: BTreeMap<String, Summary> = BTreeMap::new();
    let state = StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false };
    let target = CopyTarget { mailbox: mailbox.to_string(), delivered_to, state };
    for (index, message) in stored.iter().enumerate() {
        let parsed = &message.parsed;
        // The time comes from the fixture, never from the seed clock: a second run then writes the same values.
        let received_at = parsed.date.unwrap_or(FALLBACK_RECEIVED_MS);
        let thread = match thread_index(&threads, &by_message_id, parsed) {
            Some(index) => {
                let set = thread_update(&threads[index], parsed, received_at);
                threads[index].extend(set);
                index
            }
            None => {
                threads.push(new_thread_row(&keyed(cx, &format!("thread:{}", message.name))?, mailbox, parsed, received_at));
                threads.len() - 1
            }
        };
        let thread_id = id_of(&threads[thread]);
        if let Some(message_id) = &parsed.message_id {
            by_message_id.insert(message_id.clone(), thread);
        }
        let meta = CopyMeta {
            id: message.id.clone(),
            direction: Direction::In,
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: None,
            sent_by: None,
            received_at,
            quota: QuotaMode::Grace,
        };
        message_rows.push(message_row(&message.blob, parsed, &target, &meta, Some(&thread_id)).map_err(|error| failed(&error))?);
        // A fixed pattern of flags, so that the app shows read, unread and flagged mail.
        let state = StateTarget { folder: SpecialFolder::Inbox, seen: index % 3 == 0, flagged: index % 4 == 1 };
        let id = keyed(cx, &format!("state:{}", message.name))?;
        let fields = StateFields { id: &id, message: &message.id, mailbox, thread: Some(&thread_id), folder: inbox, received_at };
        state_rows.push(state_row(fields, &state));
        summaries.entry(thread_id.clone()).or_default().add(state.seen, state.flagged, Some(received_at), inbox);
    }
    let specials = BTreeMap::from([(inbox.to_string(), SpecialFolder::Inbox)]);
    for thread in threads {
        plan.put(&THREADS, thread, true);
    }
    for row in message_rows {
        plan.put(&MESSAGES, row, true);
    }
    for row in state_rows {
        plan.put(&STATES, row, true);
    }
    for (thread, summary) in &summaries {
        let id = keyed(cx, &format!("thread-state:{thread}"))?;
        plan.put(&THREAD_STATES, thread_state_row(&id, (thread, mailbox), summary, &specials), true);
    }
    Ok(())
}

/// The blob of each message of the seed: the blob of the message row when it exists, else a new blob of its bytes.
async fn blobs(cx: &SeedContext, files: &PackageFiles, world: &World, limits: &ParseLimits) -> Result<Vec<Stored>, PackageError> {
    let mut stored = Vec::new();
    for (name, raw) in seed_messages() {
        let id = keyed(cx, &format!("message:{name}"))?;
        let found = match world.raws.get(&id).cloned() {
            Some(file) => {
                let files = files.clone();
                blocking(move || files.get(&file).map_err(|error| failure("mail_seed_failed", error.code.to_string()))).await?
            }
            None => None,
        };
        let blob = match found {
            Some(blob) => blob,
            None => put_raw(files, None, RawSource::Bytes(Bytes::from_static(raw)), limits.max_message_bytes)
                .await
                .map_err(|error| failure("mail_seed_failed", format!("the blob of a corpus message was not stored: {error:?}")))?,
        };
        stored.push(Stored { name, id, blob, parsed: parse_message(raw, limits) });
    }
    Ok(stored)
}

/// The seed of the package: see the module text.
///
/// # Errors
/// `mail_seed_no_files` when the run gave no files service; `mail_seed_failed` for a failed read, blob or write; the
/// code of a refused put (`seed_row_not_seeded` and the others of `SeedContext::put`).
pub async fn run(cx: SeedContext) -> Result<(), PackageError> {
    let Some(files) = cx.files().cloned() else {
        return Err(failure("mail_seed_no_files", "the seed run gave no files service; the seed stores the corpus messages as files"));
    };
    let limits = default_limits()?;
    let messages = seed_messages().map(|(name, _)| keyed(&cx, &format!("message:{name}"))).collect::<Result<Vec<_>, _>>()?;
    let shared = keyed(&cx, &format!("mailbox:{SUPPORT}"))?;
    let reader = cx.clone();
    let mut world = blocking(move || World::read(&reader, messages, shared)).await?;
    let stored = blobs(&cx, &files, &world, &limits).await?;
    blocking(move || {
        let mut plan = Plan::default();
        plan.profiles(&cx, &mut world)?;
        support(&cx, &world, &mut plan, &stored)?;
        put_all(&cx, plan.puts)
    })
    .await
}
