//! The dead properties of a resource (spec 13.5; spec ruling 13; plan ruling 23). A row of `_dav_props` is private to the
//! user who set it: each statement has the user in its key. A name of the namespace `urn:ferrobase:dav` is the server's: a
//! client cannot set or remove it, a PROPFIND does not list it, and it does not count toward the limit of a resource.
//!
//! Each function blocks its thread (`PackageDb`): a caller runs it in `spawn_blocking`.

use std::collections::BTreeSet;

use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{QueryError, WriteError};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};

use crate::auth::server_error;
use crate::error::DavError;
use crate::xml::names::{NS_FERROBASE, PropName};
use crate::xml::read::{PatchOp, XmlValue};

/// The most dead properties of one user on one resource (spec 13.5).
pub const MAX_PROPS: usize = 64;

/// The most bytes of the value of one dead property (spec 13.5).
pub const MAX_VALUE_BYTES: usize = 4096;

/// The most bytes of the stored name `{namespace}local` of one dead property (fix round 1, I2).
pub const MAX_NAME_BYTES: usize = 1024;

/// The status of each op of a request, in op order.
pub type Statuses = Vec<(PropName, u16)>;

/// The name of the private segment of a collection that a client made at a name that is not a ULID (plan ruling 23).
const SEGMENT: &str = "{urn:ferrobase:dav}segment";

/// The status of an op that is good, in a request where another op failed (RFC 4918 section 9.2).
const FAILED_DEPENDENCY: u16 = 424;

/// The stored form of a name: `{namespace}local` (Clark notation).
fn key_of(name: &PropName) -> String {
    format!("{{{}}}{}", name.ns, name.local)
}

/// The name of a stored key; `None` for a key that is not of the form of [`key_of`]. A local name cannot hold `}`, so the
/// last `}` ends the namespace.
fn name_of(key: &str) -> Option<PropName> {
    let rest = key.strip_prefix('{')?;
    let end = rest.rfind('}')?;
    Some(PropName::new(&rest[..end], &rest[end + 1..]))
}

/// True for a name of the server (plan ruling 23).
#[must_use]
pub fn is_protected(name: &PropName) -> bool {
    name.ns == NS_FERROBASE
}

fn encode(value: &XmlValue) -> String {
    json!({ "xml": value.xml, "lang": value.lang }).to_string()
}

fn decode(text: &str) -> Option<XmlValue> {
    let value: Value = ferrobase_json::from_str(text).ok()?;
    let xml = value.get("xml")?.as_str()?.to_string();
    let lang = value.get("lang").and_then(Value::as_str).map(str::to_string);
    Some(XmlValue { xml, lang })
}

fn query_error(error: &QueryError) -> DavError {
    if matches!(error, QueryError::Stopped) {
        return DavError::Busy { retry_after: 1 };
    }
    tracing::error!(event = "dav_props_failed", error = %error, "a read of the dead properties failed");
    server_error()
}

fn write_error(error: &WriteError) -> DavError {
    match error {
        WriteError::Busy => return DavError::Busy { retry_after: 1 },
        WriteError::ReadOnly => return DavError::ReadOnly,
        _ => {}
    }
    tracing::error!(event = "dav_props_failed", code = error.code(), "a write of the dead properties failed");
    server_error()
}

fn storage(error: &rusqlite::Error) -> WriteError {
    WriteError::Storage(error.to_string())
}

/// The status of each op of `ops` on a resource whose client names are `names`, in op order, and the names after the ops.
/// When an op fails, each other op that passed gets 424 (RFC 4918 section 9.2: all or nothing).
fn judge(mut names: BTreeSet<String>, ops: &[PatchOp]) -> (Vec<(PropName, u16)>, BTreeSet<String>) {
    let mut statuses = Vec::with_capacity(ops.len());
    for op in ops {
        let (name, status) = match op {
            PatchOp::Set(name, _) | PatchOp::Remove(name) if is_protected(name) => (name, 403),
            // The stored name and `xml:lang` are bounded too: else a long name would store up to `maxXmlBytes`.
            PatchOp::Set(name, value)
                if key_of(name).len() > MAX_NAME_BYTES
                    || value.xml.len() + value.lang.as_ref().map_or(0, String::len) > MAX_VALUE_BYTES =>
            {
                (name, 507)
            }
            PatchOp::Set(name, _) => {
                let key = key_of(name);
                if names.contains(&key) || names.len() < MAX_PROPS {
                    names.insert(key);
                    (name, 200)
                } else {
                    (name, 507)
                }
            }
            PatchOp::Remove(name) => {
                names.remove(&key_of(name));
                (name, 200)
            }
        };
        statuses.push((name.clone(), status));
    }
    if statuses.iter().any(|(_, status)| *status != 200) {
        for (_, status) in &mut statuses {
            if *status == 200 {
                *status = FAILED_DEPENDENCY;
            }
        }
    }
    (statuses, names)
}

/// The client names of `user` on `resource` (no name of the server).
fn client_names(conn: &rusqlite::Connection, user: &str, resource: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut statement = conn.prepare("SELECT name FROM _dav_props WHERE user = ?1 AND resource = ?2")?;
    let rows = statement.query_map([user, resource], |row| row.get::<_, String>(0))?;
    let mut names = BTreeSet::new();
    for name in rows {
        let name = name?;
        if name_of(&name).is_some_and(|name| !is_protected(&name)) {
            names.insert(name);
        }
    }
    Ok(names)
}

/// The statements on `_dav_props`.
pub struct DeadProps;

impl DeadProps {
    /// The dead properties of `user` on `resource` (`<entry>:<row id>`), in name order, with no name of the server. A
    /// stored value that does not decode is left out, with an `error` line.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub fn get(db: &PackageDb, user: &str, resource: &str) -> Result<Vec<(PropName, XmlValue)>, DavError> {
        let (user, resource) = (user.to_string(), resource.to_string());
        let rows = db
            .read(move |conn| {
                let mut statement = conn.prepare("SELECT name, value FROM _dav_props WHERE user = ?1 AND resource = ?2 ORDER BY name")?;
                let rows = statement.query_map([&user, &resource], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|error| query_error(&error))?;
        let mut props = Vec::with_capacity(rows.len());
        for (key, value) in rows {
            let Some(name) = name_of(&key) else { continue };
            if is_protected(&name) {
                continue;
            }
            match decode(&value) {
                Some(value) => props.push((name, value)),
                None => tracing::error!(event = "dav_props_unreadable", "a stored dead property does not decode"),
            }
        }
        Ok(props)
    }

    /// The statuses that [`DeadProps::apply`] would give `ops` now, with no write.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub fn check(db: &PackageDb, user: &str, resource: &str, ops: &[PatchOp]) -> Result<Vec<(PropName, u16)>, DavError> {
        let (user, resource) = (user.to_string(), resource.to_string());
        let names = db.read(move |conn| client_names(conn, &user, &resource)).map_err(|error| query_error(&error))?;
        Ok(judge(names, ops).0)
    }

    /// Applies `ops` of `user` on `resource` in one transaction, all or nothing: each op in order; a name of the server is
    /// 403; more than 64 properties, a value over 4 KiB (its `xml:lang` included), or a stored name over 1 KiB, is 507
    /// for that property. When an op fails, nothing is written
    /// and each other op is 424. `now` is the `updated_at` of each written row.
    ///
    /// # Errors
    /// 503 when the writer is busy; 500 for a fault of the storage.
    pub fn apply(db: &PackageDb, user: &str, resource: &str, ops: &[PatchOp], now: i64) -> Result<Vec<(PropName, u16)>, DavError> {
        let (user, resource, ops) = (user.to_string(), resource.to_string(), ops.to_vec());
        db.write(move |tx| DeadProps::write_in(tx, &user, &resource, &ops, now))
            .map(|statuses| statuses.unwrap_or_else(|refused| refused))
            .map_err(|error| write_error(&error))
    }

    /// The step of [`DeadProps::apply`] on an open transaction, which the caller runs in the scope of the package: the
    /// count and the bounds are judged in `tx`, so no other write can come between the judgement and the write. `Ok` holds
    /// the statuses (each 200) of a write; `Err` the statuses of a refusal, which wrote nothing. A PROPPATCH with a rename
    /// runs it in the transaction of the rename (`PackageData::batch_also`), so that both commit or neither does.
    ///
    /// # Errors
    /// A storage error of a statement.
    pub fn write_in(
        tx: &rusqlite::Transaction<'_>,
        user: &str,
        resource: &str,
        ops: &[PatchOp],
        now: i64,
    ) -> Result<Result<Statuses, Statuses>, WriteError> {
        let names = client_names(tx, user, resource).map_err(|error| storage(&error))?;
        let (statuses, _) = judge(names, ops);
        if statuses.iter().any(|(_, status)| *status != 200) {
            return Ok(Err(statuses));
        }
        for op in ops {
            match op {
                PatchOp::Set(name, value) => tx.execute(
                    "INSERT INTO _dav_props (user, resource, name, value, updated_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT (user, resource, name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    rusqlite::params![user, resource, key_of(name), encode(value), now],
                ),
                PatchOp::Remove(name) => tx.execute(
                    "DELETE FROM _dav_props WHERE user = ?1 AND resource = ?2 AND name = ?3",
                    rusqlite::params![user, resource, key_of(name)],
                ),
            }
            .map_err(|error| storage(&error))?;
        }
        Ok(Ok(statuses))
    }

    /// Deletes the properties of each user on `resource`: `dav` deleted the row (spec 13.5).
    ///
    /// # Errors
    /// 503 when the writer is busy; 500 for a fault of the storage.
    pub fn delete_resource(db: &PackageDb, resource: &str) -> Result<(), DavError> {
        let resource = resource.to_string();
        db.write(move |tx| DeadProps::delete_resource_in(tx, &resource)).map_err(|error| write_error(&error))
    }

    /// The step of [`DeadProps::delete_resource`] on an open transaction in the scope of the package: a DELETE and the walk
    /// below a deleted folder run it in the transaction of the row write (`PackageData::batch_also`), so that both commit
    /// or neither does.
    ///
    /// # Errors
    /// A storage error of the statement.
    pub fn delete_resource_in(tx: &rusqlite::Transaction<'_>, resource: &str) -> Result<(), WriteError> {
        tx.execute("DELETE FROM _dav_props WHERE resource = ?1", [resource]).map(drop).map_err(|error| storage(&error))
    }

    /// Copies the client properties of `user` on `from` to `to` in the open transaction `tx` (spec 13.2: a COPY copies
    /// the user's properties of each copied row). The names of the server (plan ruling 23: the private segment) are not
    /// copied, and the properties of other users stay with their resource.
    ///
    /// # Errors
    /// A storage error of the statement.
    pub fn copy_resource_in(tx: &rusqlite::Transaction<'_>, user: &str, from: &str, to: &str, now: i64) -> Result<(), WriteError> {
        tx.execute(
            "INSERT OR REPLACE INTO _dav_props (user, resource, name, value, updated_at) \
             SELECT user, ?3, name, value, ?4 FROM _dav_props WHERE user = ?1 AND resource = ?2 AND name NOT LIKE '{urn:ferrobase:dav}%'",
            rusqlite::params![user, from, to, now],
        )
        .map(drop)
        .map_err(|error| storage(&error))
    }

    /// The private segment of `user` for the collection `resource` (plan ruling 23), if the user has one.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub fn segment_of(db: &PackageDb, user: &str, resource: &str) -> Result<Option<String>, DavError> {
        let (user, resource) = (user.to_string(), resource.to_string());
        db.read(move |conn| {
            conn.query_row(
                "SELECT value FROM _dav_props WHERE user = ?1 AND resource = ?2 AND name = ?3",
                [&user, &resource, SEGMENT],
                |row| row.get::<_, String>(0),
            )
            .optional()
        })
        .map_err(|error| query_error(&error))
    }

    /// Sets the private segment of `user` for the collection `resource` to `segment` (plan ruling 23).
    ///
    /// # Errors
    /// 503 when the writer is busy; 500 for a fault of the storage.
    pub fn set_segment(db: &PackageDb, user: &str, resource: &str, segment: &str, now: i64) -> Result<(), DavError> {
        let (user, resource, segment) = (user.to_string(), resource.to_string(), segment.to_string());
        db.write(move |tx| DeadProps::set_segment_in(tx, &user, &resource, &segment, now)).map_err(|error| write_error(&error))
    }

    /// The step of [`DeadProps::set_segment`] on an open transaction in the scope of the package: MKCALENDAR runs it in
    /// the transaction of the insert of the calendar row (`PackageData::batch_also`; plan ruling 11), so that both commit
    /// or neither does.
    ///
    /// # Errors
    /// A storage error of the statement.
    pub fn set_segment_in(tx: &rusqlite::Transaction<'_>, user: &str, resource: &str, segment: &str, now: i64) -> Result<(), WriteError> {
        tx.execute(
            "INSERT INTO _dav_props (user, resource, name, value, updated_at) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (user, resource, name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![user, resource, SEGMENT, segment, now],
        )
        .map(drop)
        .map_err(|error| storage(&error))
    }

    /// Removes the private segment of `user` for the collection `resource` in the open transaction `tx`: MKCALENDAR clears
    /// the keys of a segment whose row is not a calendar of the home any more, so that the segment names one row.
    ///
    /// # Errors
    /// A storage error of the statement.
    pub fn clear_segment_in(tx: &rusqlite::Transaction<'_>, user: &str, resource: &str) -> Result<(), WriteError> {
        tx.execute("DELETE FROM _dav_props WHERE user = ?1 AND resource = ?2 AND name = ?3", [user, resource, SEGMENT])
            .map(drop)
            .map_err(|error| storage(&error))
    }

    /// Each resource of the entry `entry` whose private segment of `user` is `segment` (plan ruling 23), in key order. A
    /// key of another entry is not given. More than one key can match: a row that the user cannot read now keeps its key
    /// until the trim, so the caller reads each row.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage.
    pub fn find_segment(db: &PackageDb, user: &str, entry: &str, segment: &str) -> Result<Vec<String>, DavError> {
        let (user, entry, segment) = (user.to_string(), entry.to_string(), segment.to_string());
        db.read(move |conn| segment_rows(conn, &user, &entry, &segment)).map_err(|error| query_error(&error))
    }

    /// The step of [`DeadProps::find_segment`] on an open transaction: MKCALENDAR reads the keys of a segment in the
    /// transaction of its insert, so two requests for one segment cannot both see no key (S23).
    ///
    /// # Errors
    /// A storage error of the statement.
    pub fn find_segment_in(tx: &rusqlite::Transaction<'_>, user: &str, entry: &str, segment: &str) -> Result<Vec<String>, WriteError> {
        segment_rows(tx, user, entry, segment).map_err(|error| storage(&error))
    }
}

/// The keys `<entry>:<id>` of `user` whose private segment is `segment`, in key order.
fn segment_rows(conn: &rusqlite::Connection, user: &str, entry: &str, segment: &str) -> rusqlite::Result<Vec<String>> {
    let prefix = format!("{entry}:");
    let mut statement = conn.prepare(
        "SELECT resource FROM _dav_props WHERE user = ?1 AND name = ?2 AND value = ?3 \
         AND substr(resource, 1, length(?4)) = ?4 ORDER BY resource",
    )?;
    let rows = statement.query_map(rusqlite::params![user, SEGMENT, segment, prefix], |row| row.get::<_, String>(0))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(local: &str, bytes: usize) -> PatchOp {
        PatchOp::Set(PropName::new("urn:x", local), XmlValue { xml: "a".repeat(bytes), lang: None })
    }

    fn statuses(names: BTreeSet<String>, ops: &[PatchOp]) -> Vec<u16> {
        judge(names, ops).0.into_iter().map(|(_, status)| status).collect()
    }

    fn full() -> BTreeSet<String> {
        (0..MAX_PROPS).map(|index| key_of(&PropName::new("urn:x", &format!("p{index}")))).collect()
    }

    #[test]
    fn a_key_parses_back() {
        for name in [PropName::new("urn:x", "a"), PropName::new("", "b"), PropName::new("http://x/{y}", "c")] {
            assert_eq!(name_of(&key_of(&name)), Some(name));
        }
        assert_eq!(name_of("no-brace"), None);
    }

    /// The limits of spec 13.5: the 64th passes and the 65th is 507; an overwrite at 64 passes; 4096 bytes pass and 4097 do
    /// not. Each other op of a failed request is 424.
    #[test]
    fn the_limits_hold() {
        let mut almost = full();
        almost.pop_first();
        assert_eq!(statuses(almost, &[set("new", 1)]), [200]);
        assert_eq!(statuses(full(), &[set("new", 1), set("p1", 1)]), [507, 424]);
        assert_eq!(statuses(full(), &[set("p1", MAX_VALUE_BYTES)]), [200]);
        assert_eq!(statuses(BTreeSet::new(), &[set("a", MAX_VALUE_BYTES + 1), set("b", 1)]), [507, 424]);
        let remove = PatchOp::Remove(PropName::new("urn:x", "p1"));
        assert_eq!(statuses(full(), &[remove, set("new", 1)]), [200, 200], "a remove makes room");
    }

    /// Plan ruling 23: a name of the server is 403 for a set and a remove, and the other ops are 424.
    #[test]
    fn a_name_of_the_server_is_protected() {
        let segment = PropName::new(NS_FERROBASE, "segment");
        let ops = [PatchOp::Set(segment.clone(), XmlValue { xml: "x".to_string(), lang: None }), set("a", 1)];
        assert_eq!(statuses(BTreeSet::new(), &ops), [403, 424]);
        assert_eq!(statuses(BTreeSet::new(), &[PatchOp::Remove(segment)]), [403]);
    }

    /// Fix round 1, I2: the stored name has at most 1024 bytes, and `xml:lang` counts toward the 4 KiB of the value. Each
    /// twin at the bound passes.
    #[test]
    fn the_name_and_the_language_are_bounded() {
        // `{urn:x}` is 7 bytes.
        assert_eq!(statuses(BTreeSet::new(), &[set(&"n".repeat(MAX_NAME_BYTES - 7), 1)]), [200]);
        assert_eq!(statuses(BTreeSet::new(), &[set(&"n".repeat(MAX_NAME_BYTES - 6), 1), set("b", 1)]), [507, 424]);
        let with_lang = |lang: usize| {
            PatchOp::Set(PropName::new("urn:x", "a"), XmlValue { xml: "a".repeat(MAX_VALUE_BYTES - 10), lang: Some("e".repeat(lang)) })
        };
        assert_eq!(statuses(BTreeSet::new(), &[with_lang(10)]), [200]);
        assert_eq!(statuses(BTreeSet::new(), &[with_lang(11)]), [507]);
        let remove = PatchOp::Remove(PropName::new("urn:x", &"n".repeat(2 * MAX_NAME_BYTES)));
        assert_eq!(statuses(BTreeSet::new(), &[remove]), [200], "a remove stores nothing");
    }

    #[test]
    fn a_value_keeps_its_language() {
        let value = XmlValue { xml: "<b xmlns=\"urn:x\">x</b>".to_string(), lang: Some("en".to_string()) };
        assert_eq!(decode(&encode(&value)), Some(value));
        let plain = XmlValue { xml: String::new(), lang: None };
        assert_eq!(decode(&encode(&plain)), Some(plain));
    }

    // A PROPPATCH value that holds the text of a serde_json token is a string value in the stored JSON: it round-trips.
    // A stored text with the token as a key does not parse a second time; it reads as no value.
    #[test]
    fn a_token_key_in_a_stored_value_is_refused() {
        let value = XmlValue { xml: "<a xmlns=\"urn:x\">$serde_json::private::RawValue</a>".to_string(), lang: None };
        assert_eq!(decode(&encode(&value)), Some(value));
        assert_eq!(decode(r#"{"xml":"<a/>"}"#), Some(XmlValue { xml: "<a/>".to_string(), lang: None }), "the twin passes");
        assert_eq!(decode(r#"{"$serde_json::private::RawValue":"{\"xml\":\"<a/>\"}"}"#), None);
    }
}
