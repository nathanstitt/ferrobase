//! The drain of a delete: the table `_drains` and the statements of a step.
//!
//! A relation field with `onDelete: 'setNull'` and `drain: true` can have very many rows that point to one row. A
//! delete of that row as one transaction would change each of them in one commit, which the cap of the changes of one
//! transaction (`writes.maxChangeBytes`) refuses. So a delete with more such rows than one chunk
//! (`writes.drainChunkRows`) is *accepted*: the writer stores one row of `_drains` and deletes nothing. Then each
//! *step* (`Database::drain_step`) is one commit: it nulls the field of one chunk of rows, or, when at most one chunk
//! is left, it deletes the row as an ordinary delete does. The delete is thus not one transaction: other clients see
//! the rows change before the row goes, and a write can add a row in between (the last step nulls it).
//!
//! The table name starts with `_`, so the change capture ignores it: an accept is counted in `Batch::drains_added`.
//! The rows stay through a stop: the drain runner continues at the next open.

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value as Json, json};

use crate::{
    names::{CollectionName, RowId, UserId},
    scalar::{SessionKindValue, SessionValues, User},
    schema::DrainPath,
    session::Origin,
};

/// The table of the deletes that drain. `origin` is the request and the caller of the delete, as JSON; the steps commit
/// with them. `seq` is the commit number of the accept: a tombstone of the row with a higher number says that another
/// write deleted the row after it. `tries` counts the steps that failed with a storage error.
pub(crate) const DRAINS_DDL: &str = "CREATE TABLE IF NOT EXISTS _drains (
    id TEXT PRIMARY KEY, collection TEXT NOT NULL, row TEXT NOT NULL, origin TEXT, created_at INTEGER NOT NULL,
    seq INTEGER NOT NULL, tries INTEGER NOT NULL DEFAULT 0,
    UNIQUE (collection, row)
) STRICT;";

/// The default of [`crate::Options::drain_chunk_rows`]: 1000 rows.
pub const DEFAULT_DRAIN_CHUNK_ROWS: usize = 1000;

/// The steps of one drain that can fail with a storage error before the drain fails. A storage error can pass (a full
/// disk), so the drain stays for the next try; an error that does not pass must not hold the later drains for ever.
pub const DRAIN_STEP_TRIES: i64 = 5;

/// What one step of a drain did ([`crate::Database::drain_step`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainStep {
    /// No delete waits.
    Idle,
    /// One commit set the field of `rows` rows to null. The delete still waits.
    Nulled {
        /// The rows that the commit changed.
        rows: usize,
    },
    /// The row is deleted (one commit, as an ordinary delete), or it was gone already. The drain is done.
    Deleted,
    /// The step failed with this error code (a `restrict` relation, a hook refusal, `write_too_large`), and its
    /// transaction rolled back. The drain is removed: the row stays, and the rows that earlier steps nulled stay null.
    Failed {
        /// The error code of the step, as a client sees it for a write.
        code: String,
    },
    /// The schema has the collection of the row no more, or its table is not there. The drain is removed.
    Dropped,
}

/// A row of `_drains`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub(crate) id: String,
    /// The name of the collection, as text: the schema of now can have it no more.
    pub(crate) collection: String,
    pub(crate) row: String,
    pub(crate) origin: Option<String>,
    /// The commit number of the accept.
    pub(crate) seq: i64,
}

fn waiting(row: &rusqlite::Row<'_>) -> rusqlite::Result<Waiting> {
    Ok(Waiting { id: row.get(0)?, collection: row.get(1)?, row: row.get(2)?, origin: row.get(3)?, seq: row.get(4)? })
}

/// The oldest row of `_drains`.
pub(crate) fn oldest(conn: &Connection) -> rusqlite::Result<Option<Waiting>> {
    conn.query_row("SELECT id, collection, row, origin, seq FROM _drains ORDER BY created_at, id LIMIT 1", [], waiting).optional()
}

/// The row `id` of `_drains`.
pub(crate) fn by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<Waiting>> {
    conn.query_row("SELECT id, collection, row, origin, seq FROM _drains WHERE id = ?1", [id], waiting).optional()
}

/// Counts one step of the drain `id` that failed with a storage error, and gives the count.
pub(crate) fn tried(conn: &Connection, id: &str) -> rusqlite::Result<i64> {
    conn.query_row("UPDATE _drains SET tries = tries + 1 WHERE id = ?1 RETURNING tries", [id], |row| row.get(0))
}

/// True when a write deleted the row `row` of `collection` in a commit after the commit `seq`: the row has a
/// tombstone with a higher number. A row with that id that is there now was made again; it is another row.
pub(crate) fn deleted_since(conn: &Connection, collection: &CollectionName, row: &str, seq: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM _tombstones WHERE collection = ?1 AND id = ?2 AND seq > ?3)",
        rusqlite::params![collection.to_string(), row, seq],
        |found| found.get(0),
    )
}

/// Removes the row `id` of `_drains`.
pub(crate) fn remove(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM _drains WHERE id = ?1", [id]).map(|_| ())
}

/// Stores the delete of the row `row` of `collection`, when `_drains` does not have it. `seq` is the commit number of
/// the transaction. True when it stored a row.
pub(crate) fn add(
    conn: &Connection,
    id: &str,
    (collection, row): (&CollectionName, &RowId),
    origin: &Origin,
    (now_ms, seq): (i64, i64),
) -> rusqlite::Result<bool> {
    conn.execute(
        "INSERT INTO _drains (id, collection, row, origin, created_at, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT (collection, row) DO NOTHING",
        rusqlite::params![id, collection.to_string(), row.as_str(), origin_text(origin), now_ms, seq],
    )
    .map(|added| added == 1)
}

/// The condition of the rows of `path` for the deleted row `?2`: the field names that row, or a row that the delete
/// reaches through the `cascade` relations of `path.via`. The names come from a validated schema, so they are safe as
/// quoted identifiers.
fn condition(path: &DrainPath) -> String {
    let mut set = String::from("?2");
    for (collection, field) in &path.via {
        set = format!("SELECT \"id\" FROM \"{}\" WHERE \"{field}\" IN ({set})", collection.table());
    }
    format!("\"{}\" IN ({set})", path.field)
}

/// The number of rows that `paths` name for the deleted row `row`, counted up to `limit`: a row with two such fields
/// counts two times.
pub(crate) fn count(conn: &Connection, paths: &[DrainPath], row: &str, limit: usize) -> rusqlite::Result<usize> {
    let mut total = 0_usize;
    for path in paths {
        if total >= limit {
            break;
        }
        let text = format!("SELECT count(*) FROM (SELECT 1 FROM \"{}\" WHERE {} LIMIT ?1)", path.child.table(), condition(path));
        let left = i64::try_from(limit - total).unwrap_or(i64::MAX);
        let found: i64 = conn.prepare_cached(&text)?.query_row(rusqlite::params![left, row], |r| r.get(0))?;
        total = total.saturating_add(usize::try_from(found).unwrap_or(0));
    }
    Ok(total)
}

/// The statement that nulls the field of at most `?3` rows of `path` for the deleted row `?2`, raises their `_version`
/// by one and sets their `_seq` to `?1`.
pub(crate) fn null_statement(path: &DrainPath) -> String {
    let table = path.child.table();
    format!(
        "UPDATE \"{table}\" SET \"{field}\" = NULL, \"_version\" = \"_version\" + 1, \"_seq\" = ?1 \
         WHERE \"id\" IN (SELECT \"id\" FROM \"{table}\" WHERE {condition} LIMIT ?3)",
        field = path.field,
        condition = condition(path)
    )
}

/// The text of `_drains.origin`: the request id and the caller of `origin`.
fn origin_text(origin: &Origin) -> String {
    let user = origin.caller.as_ref().map_or(Json::Null, |user| {
        let session = &user.session;
        json!({
            "id": user.id.as_str(),
            "role": user.role,
            "kind": session.kind.as_str(),
            "mfa": session.mfa,
            "package": session.package,
            "reason": session.reason,
        })
    });
    json!({ "request_id": origin.request_id, "user": user }).to_string()
}

/// The origin of the steps of a drain, from `_drains.origin`: the request id and the caller of the delete. A text
/// that does not parse gives an origin with no request id and no caller.
pub(crate) fn step_origin(text: Option<&str>) -> Origin {
    let stored: Json = text.and_then(|text| ferrobase_json::from_str(text).ok()).unwrap_or(Json::Null);
    let request_id = stored["request_id"].as_str().unwrap_or_default().to_string();
    let user = &stored["user"];
    let kinds = [
        SessionKindValue::User,
        SessionKindValue::ApiToken,
        SessionKindValue::Impersonation,
        SessionKindValue::Package,
        SessionKindValue::Server,
    ];
    let caller =
        match (user["id"].as_str(), user["role"].as_str(), kinds.into_iter().find(|kind| Some(kind.as_str()) == user["kind"].as_str())) {
            (Some(id), Some(role), Some(kind)) => Some(User {
                id: UserId::from(id.to_string()),
                role: role.to_string(),
                session: SessionValues {
                    kind,
                    mfa: user["mfa"].as_bool().unwrap_or(false),
                    package: user["package"].as_str().map(str::to_string),
                    reason: user["reason"].as_str().map(str::to_string),
                },
            }),
            _ => None,
        };
    Origin::new(request_id, caller)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(field: &str, via: &[(&str, &str)]) -> DrainPath {
        let name = |short: &str| CollectionName::parse(&format!("mail/{short}")).unwrap();
        DrainPath {
            child: name("messages"),
            field: field.into(),
            via: via.iter().map(|(collection, field)| (name(collection), (*field).to_string())).collect(),
        }
    }

    #[test]
    fn the_condition_of_a_direct_path_names_the_row() {
        assert_eq!(condition(&path("delivered_to", &[])), "\"delivered_to\" IN (?2)");
    }

    #[test]
    fn the_condition_of_a_nested_path_goes_down_the_cascade_relations() {
        let nested = path("delivered_to", &[("addresses", "domain")]);
        assert_eq!(condition(&nested), "\"delivered_to\" IN (SELECT \"id\" FROM \"mail_addresses\" WHERE \"domain\" IN (?2))");
    }

    #[test]
    fn the_origin_of_the_steps_has_the_request_and_the_caller_of_the_delete() {
        let mut user = crate::scalar::test_user(crate::names::test_id("alice"), "member");
        user.session.package = Some("mail".into());
        let origin = Origin::new("r1".into(), Some(user.clone()));
        let back = step_origin(Some(&origin_text(&origin)));
        assert_eq!((back.request_id.as_str(), back.caller), ("r1", Some(user)));
        let none = step_origin(Some(&origin_text(&Origin::new(String::new(), None))));
        assert_eq!((none.request_id.as_str(), none.caller), ("", None));
        assert_eq!(step_origin(Some("not json")).caller, None);
        assert_eq!(step_origin(None).caller, None);
    }
}
