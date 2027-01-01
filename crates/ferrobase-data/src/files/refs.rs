//! The references of files to the fields that hold them (plan 1e-2, Task 4; rulings 7 to 12 and 26).
//!
//! A file id in a `file` field is true only when `_file_refs` names that field as its place. `attach_new` writes the
//! reference in a record write, after it checked the owner. `settle` runs at each commit, on the change capture, so that
//! a cascade, a set-null action, a hook, a transaction and raw SQL all keep the references true. `sweep_refs` repairs
//! what no capture saw. Every statement is constant text with bound values.
use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension};

use crate::authority::Authority;
use crate::capture::{Stored, id_in};
use crate::database::{Feed, WriteError, read_row, write_storage};
use crate::files::forget;
use crate::names::{CollectionName, RowId};
use crate::scalar::{Row, Value};
use crate::schema::{Collection, FieldType, Schema};

/// The `file` fields of each collection that has some, by name order: `Feed::file_fields`.
pub(crate) fn file_fields(schema: &Schema) -> BTreeMap<CollectionName, Vec<String>> {
    let mut found = BTreeMap::new();
    for (name, collection) in &schema.collections {
        let fields: Vec<String> = collection
            .fields
            .iter()
            .filter(|(_, field)| matches!(field.field_type, FieldType::File(_)))
            .map(|(field, _)| field.clone())
            .collect();
        if !fields.is_empty() {
            found.insert(name.clone(), fields);
        }
    }
    found
}

fn invalid(collection: &CollectionName, field: &str, message: String) -> WriteError {
    WriteError::InvalidRow { collection: collection.clone(), message, field: Some(field.to_string()) }
}

/// The one refusal for no file, a file of another user and a file that is attached (ruling 11): a user cannot tell the
/// three apart.
fn no_such_file(collection: &CollectionName, field: &str) -> WriteError {
    invalid(collection, field, format!("field \"{field}\": no file with this id can be attached here"))
}

/// What `_files` and `_file_refs` hold of one file id: its owner, size, type, and whether a reference names it.
struct Candidate {
    owner: Option<String>,
    size: i64,
    file_type: String,
    referenced: bool,
}

fn candidate(conn: &Connection, file: &str) -> Result<Option<Candidate>, WriteError> {
    conn.prepare_cached(
        "SELECT f.owner, f.size, f.type, EXISTS (SELECT 1 FROM _file_refs r WHERE r.file = f.id) FROM _files f WHERE f.id = ?1",
    )
    .and_then(|mut statement| {
        statement
            .query_row([file], |row| {
                Ok(Candidate { owner: row.get(0)?, size: row.get(1)?, file_type: row.get(2)?, referenced: row.get(3)? })
            })
            .optional()
    })
    .map_err(write_storage)
}

/// The attach check of a record write (ruling 7): for each `file` field of `row` whose value is a file id that differs
/// from `old`, the checks of rulings 11 and 12, then the `_file_refs` row. The checks that name the limits of the
/// field come after the owner check, so that an id of another user looks like no id.
pub(crate) fn attach_new(
    conn: &Connection,
    authority: &Authority,
    collection: &CollectionName,
    spec: &Collection,
    row: &Row,
    old: Option<&Row>,
) -> Result<(), WriteError> {
    let Some(Value::Text(record)) = row.get("id") else {
        return Err(write_storage("a row has no id when its files are attached"));
    };
    for (field, definition) in &spec.fields {
        let FieldType::File(options) = &definition.field_type else { continue };
        let Some(Value::Text(file)) = row.get(field) else { continue };
        if old.is_some_and(|old| old.get(field) == row.get(field)) {
            continue;
        }
        let owner_may = |owner: &Option<String>| match authority.user() {
            None => true,
            Some(user) => owner.as_deref() == Some(user.id.as_str()),
        };
        let found = candidate(conn, file)?.filter(|found| !found.referenced && owner_may(&found.owner));
        let Some(found) = found else {
            tracing::debug!(collection = %collection, field = %field, "a file cannot be attached here");
            return Err(no_such_file(collection, field));
        };
        let size = u64::try_from(found.size).map_err(|_| write_storage("a stored file has a negative size"))?;
        if let Some(max) = options.max_bytes.filter(|max| size > *max) {
            return Err(invalid(
                collection,
                field,
                format!("field \"{field}\": the file has {size} bytes; the field takes at most {max} bytes"),
            ));
        }
        if !options.allows_type(&found.file_type) {
            return Err(invalid(
                collection,
                field,
                format!("field \"{field}\": the type {} is not one of {}", found.file_type, options.types.join(", ")),
            ));
        }
        let address = collection.to_string();
        // The reference of the value that this write replaces moves to a mark of its own: it frees the key of the place,
        // and it still names the file, so no other write of the batch can attach that file again (a file does not move,
        // ruling 10). The settle frees the file at the commit. The mark starts with `!`, which no field name can.
        conn.prepare_cached(
            "UPDATE _file_refs SET field = '!' || field || ':' || file WHERE collection = ?1 AND record = ?2 AND field = ?3",
        )
        .and_then(|mut statement| statement.execute(rusqlite::params![address, record, field]))
        .map_err(write_storage)?;
        let inserted = conn
            .prepare_cached("INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, ?2, ?3, ?4)")
            .and_then(|mut statement| statement.execute(rusqlite::params![file, address, record, field]));
        match inserted {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(failure, _)) if failure.code == rusqlite::ErrorCode::ConstraintViolation => {
                return Err(no_such_file(collection, field));
            }
            Err(error) => return Err(write_storage(error)),
        }
        // The attach time is the time of the commit: the settle sets it. The flag follows the field now, and the sweep
        // repairs it when a migration changes the field.
        conn.prepare_cached("UPDATE _files SET public = ?1 WHERE id = ?2")
            .and_then(|mut statement| statement.execute(rusqlite::params![i64::from(options.public), file]))
            .map_err(write_storage)?;
    }
    Ok(())
}

/// A place of a file: the record and the field that hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    collection: CollectionName,
    record: String,
    field: String,
}

/// One change of the holder of a file id, from the capture.
enum Move {
    Left(Place),
    Came(Place),
}

fn only_by_record_write(place: &Place) -> WriteError {
    invalid(&place.collection, &place.field, format!("field \"{}\": a file field is set only by a record write", place.field))
}

/// The moves of the file ids in the capture, in order. A stored value that is not UTF-8 is an id that has no
/// reference: refused.
fn moves(feed: &Feed<'_>) -> Result<Vec<(String, Move)>, WriteError> {
    let mut found = Vec::new();
    let mut refusal = None;
    feed.capture.visit_since(0, |change| {
        let Some(collection) = feed.tables.get(&change.table) else { return };
        let (Some(fields), Some(names)) = (feed.file_fields.get(collection), feed.columns.get(collection)) else { return };
        for field in fields {
            let Some(index) = names.iter().position(|name| name == field) else { continue };
            let old = change.old.as_ref().and_then(|values| values.get(index));
            let new = change.new.as_ref().and_then(|values| values.get(index));
            if old == new {
                continue;
            }
            let place = |values: &Option<crate::capture::Image>| {
                values.as_deref().and_then(|values| id_in(values, names)).map(|record| Place {
                    collection: collection.clone(),
                    record: record.to_string(),
                    field: field.clone(),
                })
            };
            if let (Some(Stored::Text(bytes)), Some(place)) = (old, place(&change.old))
                && let Ok(file) = std::str::from_utf8(bytes)
            {
                found.push((file.to_string(), Move::Left(place)));
            }
            if let Some(Stored::Text(bytes)) = new {
                let place =
                    place(&change.new).unwrap_or(Place { collection: collection.clone(), record: String::new(), field: field.clone() });
                match std::str::from_utf8(bytes) {
                    Ok(file) => found.push((file.to_string(), Move::Came(place))),
                    Err(_) => {
                        refusal.get_or_insert(only_by_record_write(&place));
                    }
                }
            }
        }
    });
    refusal.map_or(Ok(found), Err)
}

fn reference_of(conn: &Connection, file: &str) -> Result<Option<(String, String, String)>, WriteError> {
    conn.prepare_cached("SELECT collection, record, field FROM _file_refs WHERE file = ?1")
        .and_then(|mut statement| statement.query_row([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional())
        .map_err(write_storage)
}

fn names_place(reference: &(String, String, String), place: &Place) -> bool {
    reference.0 == place.collection.to_string() && reference.1 == place.record && reference.2 == place.field
}

/// True when the reference of `file` is the mark that `attach_new` left at `place` when it replaced the file there.
fn is_replaced_at(reference: &(String, String, String), file: &str, place: &Place) -> bool {
    reference.0 == place.collection.to_string() && reference.1 == place.record && reference.2 == format!("!{}:{file}", place.field)
}

/// The settle of a commit (ruling 8), from the capture of the batch. The last move of each file id decides: it left
/// its place, so its rows go, but only when its reference names that place (or the mark of a replace there); a stray
/// value in another field never frees a file that a record holds. Or it came to a place, so its reference must name
/// that place. A reference that names another place refuses the batch whatever the order, so that no raw statement can
/// leave a record that holds a file which a reference of another record names.
pub(crate) fn settle(conn: &Connection, feed: &Feed<'_>, at: i64) -> Result<(), WriteError> {
    if feed.file_fields.is_empty() {
        return Ok(());
    }
    let mut last: BTreeMap<String, Move> = BTreeMap::new();
    for (file, step) in moves(feed)? {
        if let Move::Came(place) = &step
            && reference_of(conn, &file)?
                .is_some_and(|reference| !names_place(&reference, place) && !is_replaced_at(&reference, &file, place))
        {
            return Err(only_by_record_write(place));
        }
        last.insert(file, step);
    }
    for (file, step) in last {
        match step {
            Move::Left(place) => {
                let held = reference_of(conn, &file)?
                    .is_some_and(|reference| names_place(&reference, &place) || is_replaced_at(&reference, &file, &place));
                if held {
                    forget(conn, &file, at).map_err(write_storage)?;
                }
            }
            Move::Came(place) => {
                if !reference_of(conn, &file)?.is_some_and(|reference| names_place(&reference, &place)) {
                    return Err(only_by_record_write(&place));
                }
                conn.prepare_cached("UPDATE _files SET attached_at = ?1 WHERE id = ?2")
                    .and_then(|mut statement| statement.execute(rusqlite::params![at, file]))
                    .map_err(write_storage)?;
            }
        }
    }
    Ok(())
}

/// True when the database has the table of references. A scratch database (the generator's, a bare test database) has
/// none, and so has no file to move or free.
fn has_refs(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_file_refs')")?
        .query_row([], |row| row.get(0))
}

/// The step of a migration that renames a `file` field or its collection: the references (and the replace marks) of
/// `from`/`from_field` name `to`/`to_field` after it. It runs in the transaction of the migration, after its SQL. Gives
/// the count of references that it moved; 0 on a database with no table of references.
///
/// # Errors
///
/// SQLite's error, such as a reference that names the new place already.
pub fn move_field_refs(
    conn: &Connection,
    from: &CollectionName,
    from_field: &str,
    to: &CollectionName,
    to_field: &str,
) -> rusqlite::Result<usize> {
    if !has_refs(conn)? {
        return Ok(0);
    }
    let (from, to) = (from.to_string(), to.to_string());
    let moved = conn
        .prepare_cached("UPDATE _file_refs SET collection = ?3, field = ?4 WHERE collection = ?1 AND field = ?2")?
        .execute(rusqlite::params![from, from_field, to, to_field])?;
    let marks = conn
        .prepare_cached(
            "UPDATE _file_refs SET collection = ?3, field = '!' || ?4 || ':' || file WHERE collection = ?1 AND field = '!' || ?2 || ':' || file",
        )?
        .execute(rusqlite::params![from, from_field, to, to_field])?;
    Ok(moved + marks)
}

/// The step of a migration that drops a `file` field or its collection (or casts the field to another type): each file
/// that the field holds is freed (its row and its reference go, its hash goes to the trash), as a record write that
/// clears the field would. It runs in the transaction of the migration, after its SQL. Gives the count of files freed;
/// 0 on a database with no table of references.
///
/// # Errors
///
/// SQLite's error.
pub fn free_field_refs(conn: &Connection, collection: &CollectionName, field: &str, now_ms: i64) -> rusqlite::Result<usize> {
    if !has_refs(conn)? {
        return Ok(0);
    }
    let files: Vec<String> = conn
        .prepare_cached("SELECT file FROM _file_refs WHERE collection = ?1 AND (field = ?2 OR field = '!' || ?2 || ':' || file)")?
        .query_map(rusqlite::params![collection.to_string(), field], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for file in &files {
        forget(conn, file, now_ms)?;
    }
    Ok(files.len())
}

/// The sweep of references at a start (ruling 26): the count of references that it freed, which is the count of files
/// freed too, because a file has one reference (`file` is the key). A replace mark that no commit settled, and a
/// reference whose record is gone or whose field holds another value, go with their file; `public` of the other files
/// follows the field. A reference whose collection or field the schema does not name as a `file` field stays: the sweep
/// cannot tell a rename from a drop, and a migration carries both to the references in its own transaction
/// (`move_field_refs`, `free_field_refs`). It is logged at each start.
pub(crate) fn sweep_refs(conn: &Connection, schema: &Schema, now: i64) -> Result<usize, WriteError> {
    let pairs: Vec<(String, String)> = conn
        .prepare_cached("SELECT DISTINCT collection, field FROM _file_refs")
        .and_then(|mut statement| statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect())
        .map_err(write_storage)?;
    let mut freed = 0;
    for (address, field) in pairs {
        let refs: Vec<(String, String)> = conn
            .prepare_cached("SELECT file, record FROM _file_refs WHERE collection = ?1 AND field = ?2")
            .and_then(|mut statement| statement.query_map([&address, &field], |row| Ok((row.get(0)?, row.get(1)?)))?.collect())
            .map_err(write_storage)?;
        let target = CollectionName::parse(&address).ok().and_then(|name| {
            let spec = schema.collections.get(&name)?;
            let FieldType::File(options) = &spec.fields.get(&field)?.field_type else { return None };
            Some((name, spec, options.public))
        });
        if field.starts_with('!') {
            for (file, _) in &refs {
                forget(conn, file, now).map_err(write_storage)?;
                freed += 1;
            }
            continue;
        }
        let Some((name, spec, public)) = target else {
            tracing::warn!(
                collection = %address,
                field = %field,
                references = refs.len(),
                "the schema has no file field for these file references; they are kept"
            );
            continue;
        };
        for (file, record) in &refs {
            let held = read_row(conn, &name, spec, &RowId::from(record.clone()))?.and_then(|row| row.get(&field).cloned());
            if held != Some(Value::Text(file.clone())) {
                forget(conn, file, now).map_err(write_storage)?;
                freed += 1;
            }
        }
        conn.prepare_cached("UPDATE _files SET public = ?1 WHERE id IN (SELECT file FROM _file_refs WHERE collection = ?2 AND field = ?3)")
            .and_then(|mut statement| statement.execute(rusqlite::params![i64::from(public), address, field]))
            .map_err(write_storage)?;
    }
    Ok(freed)
}
