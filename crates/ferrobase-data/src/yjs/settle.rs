//! The life of a document row with its record row (spec 10.1): the insert of a row makes the `_yjs_documents` row of
//! each `yjs` field in the same transaction, and the delete of a row deletes its documents with their updates,
//! checkpoints and versions. The document id is fixed for the life of the row.
use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::capture::{Stored, id_in};
use crate::database::{Feed, WriteError, write_storage};
use crate::names::CollectionName;
use crate::scalar::{Row, Value};
use crate::schema::{Collection, FieldType, Schema};

/// The `yjs` fields of each collection that has some.
pub(crate) fn yjs_fields(schema: &Schema) -> BTreeMap<CollectionName, Vec<String>> {
    schema
        .collections
        .iter()
        .filter_map(|(name, collection)| {
            let fields: Vec<String> = collection
                .fields
                .iter()
                .filter(|(_, field)| matches!(field.field_type, FieldType::Yjs(_)))
                .map(|(field, _)| field.clone())
                .collect();
            (!fields.is_empty()).then(|| (name.clone(), fields))
        })
        .collect()
}

/// Fills each `yjs` field that the new row leaves out (or sends as null) with a new document id (fact B3): the write path
/// calls it where it sets the defaults, before the rules and the type check.
pub(crate) fn fill_new(spec: &Collection, row: &mut Row, new_id: &mut dyn FnMut() -> String) {
    for (name, field) in &spec.fields {
        if matches!(field.field_type, FieldType::Yjs(_)) && matches!(row.get(name), None | Some(Value::Null)) {
            row.insert(name.clone(), Value::Text(new_id()));
        }
    }
}

/// What a batch did to one document.
enum Step {
    /// A new row holds it.
    Made { collection: CollectionName, record: String, field: String, document: String },
    /// Its row was deleted.
    Gone { collection: CollectionName, record: String, field: String, document: String },
}

/// The document steps of the batch in the capture (in `finish_batch`, after the files): a new row makes its document
/// rows, a deleted row deletes its document rows, and an update that changes the document id of a row is refused.
///
/// # Errors
///
/// `invalid_row` with the field for a change of a document id, or for a new row whose document id is no ULID (raw SQL);
/// `conflict` (`Taken`, with the field) for a document id that another document has; `storage` for SQLite.
pub(crate) fn settle(conn: &Connection, feed: &Feed<'_>, at: i64) -> Result<(), WriteError> {
    if feed.yjs_fields.is_empty() {
        return Ok(());
    }
    let mut steps = Vec::new();
    let mut refusal = None;
    feed.capture.visit_since(0, |change| {
        let Some(collection) = feed.tables.get(&change.table) else { return };
        let (Some(fields), Some(names)) = (feed.yjs_fields.get(collection), feed.columns.get(collection)) else { return };
        for field in fields {
            let Some(index) = names.iter().position(|name| name == field) else { continue };
            let old = change.old.as_ref().and_then(|values| values.get(index));
            let new = change.new.as_ref().and_then(|values| values.get(index));
            let invalid = |message: &str| WriteError::InvalidRow {
                collection: collection.clone(),
                message: message.to_string(),
                field: Some(field.clone()),
            };
            match (old, new) {
                (Some(old), Some(new)) if old != new => {
                    refusal.get_or_insert_with(|| invalid("the document id of a yjs field is fixed for the life of the row"));
                }
                (Some(_), Some(_)) => {}
                (None, Some(new)) => {
                    let document = text_of(new).filter(|text| crate::names::is_ulid(text));
                    let record = change.new.as_deref().and_then(|values| id_in(values, names));
                    match (document, record) {
                        (Some(document), Some(record)) => steps.push(Step::Made {
                            collection: collection.clone(),
                            record: record.to_string(),
                            field: field.clone(),
                            document: document.to_string(),
                        }),
                        _ => {
                            refusal.get_or_insert_with(|| invalid("a new row needs a document id: a ULID of 26 characters"));
                        }
                    }
                }
                (Some(old), None) => {
                    let record = change.old.as_deref().and_then(|values| id_in(values, names));
                    if let (Some(document), Some(record)) = (text_of(old), record) {
                        steps.push(Step::Gone {
                            collection: collection.clone(),
                            record: record.to_string(),
                            field: field.clone(),
                            document: document.to_string(),
                        });
                    }
                }
                (None, None) => {}
            }
        }
    });
    if let Some(refusal) = refusal {
        return Err(refusal);
    }
    for step in steps {
        match step {
            Step::Made { collection, record, field, document } => {
                let inserted = conn
                    .prepare_cached("INSERT INTO _yjs_documents (id, collection, record, field, created_at) VALUES (?1, ?2, ?3, ?4, ?5)")
                    .and_then(|mut statement| statement.execute(rusqlite::params![document, collection.to_string(), record, field, at]));
                match inserted {
                    Ok(_) => {}
                    Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => {
                        // A load in the open transaction settled this row already (`TxRequest::YjsLoad`).
                        if !holds(conn, &document, (&collection, &record, &field)).map_err(write_storage)? {
                            return Err(WriteError::Taken { collection, fields: vec![field] });
                        }
                    }
                    Err(error) => return Err(write_storage(error)),
                }
            }
            Step::Gone { collection, record, field, document } => {
                delete_document(conn, &document, (&collection, &record, &field)).map_err(write_storage)?;
            }
        }
    }
    Ok(())
}

/// True when the `_yjs_documents` row of `document` is the one of `owner` (collection, record, field).
fn holds(conn: &Connection, document: &str, owner: (&CollectionName, &str, &str)) -> rusqlite::Result<bool> {
    let (collection, record, field) = owner;
    conn.prepare_cached("SELECT 1 FROM _yjs_documents WHERE id = ?1 AND collection = ?2 AND record = ?3 AND field = ?4")?
        .exists(rusqlite::params![document, collection.to_string(), record, field])
}

/// The text of a stored value.
fn text_of(value: &Stored) -> Option<&str> {
    match value {
        Stored::Text(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Deletes the rows of the four tables of a document, only when its `_yjs_documents` row belongs to the deleted row
/// `(collection, record, field)`: a raw SQL row that names the document of another row does not delete that document
/// (review I3a).
fn delete_document(conn: &Connection, document: &str, owner: (&CollectionName, &str, &str)) -> rusqlite::Result<()> {
    let (collection, record, field) = owner;
    let deleted = conn
        .prepare_cached("DELETE FROM _yjs_documents WHERE id = ?1 AND collection = ?2 AND record = ?3 AND field = ?4")?
        .execute(rusqlite::params![document, collection.to_string(), record, field])?;
    if deleted == 0 {
        return Ok(());
    }
    for sql in [
        "DELETE FROM _yjs_updates WHERE document = ?1",
        "DELETE FROM _yjs_checkpoints WHERE document = ?1",
        "DELETE FROM _yjs_versions WHERE document = ?1",
    ] {
        conn.prepare_cached(sql)?.execute([document])?;
    }
    Ok(())
}
