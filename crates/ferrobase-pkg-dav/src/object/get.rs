//! The text of a calendar object or a contact that GET answers (spec 16.2, 16.3, 16.4; rulings 7, 8, 17, P3; S32, S33).
//!
//! - A row with a stored raw text whose mark is the mark of its current index values: the raw text, byte for byte.
//! - A row with a stored raw text whose mark is not current (an empty mark is never current, P3): the merge of the
//!   current values into the raw text. When no value differs, or the stored text no longer parses, the raw text (S32).
//! - A row with no raw text (the web app made it): the text built from its index values, after the `read` hook of the
//!   entry's package (ruling 17). A failed hook gives no text: 500 with an error id (S33).
//!
//! A read writes nothing: the built or merged text is not stored. The ETag is the hash of the answer text (spec 16.4).
//! Each parse, index, mark and merge runs in `resolve::blocking` (spec 7.3; S35: a panic is a 500 of this request).

use chrono_tz::Tz;
use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::{Row, Value};
use serde_json::{Map, Value as Json, json};

use super::etag::etag_of;
use super::mark::{mark_is_current, mark_of};
use super::put::values_of;
use super::{CodecCtx, IndexValues, ObjectCodec, ObjectEntry};
use crate::caldav::home::CalendarRef;
use crate::carddav::home::BookRef;
use crate::error::DavError;
use crate::hooks::{HookEvent, call_hook};
use crate::mapping::Mapping;
use crate::methods::Target;
use crate::resolve::{blocking, text_of};
use crate::state::DavState;

/// The text that GET answers, with its ETag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectText {
    /// The bytes of the text.
    pub bytes: Vec<u8>,
    /// The ETag: the hash of `bytes` (spec 16.4), or of the stored bytes and the current mark when a merge failed.
    pub etag: String,
}

impl ObjectText {
    fn of(bytes: Vec<u8>) -> ObjectText {
        ObjectText { etag: etag_of(&bytes), bytes }
    }
}

/// The `objects.modified` value of `row` in ms UTC: the `DTSTAMP` of a built text (ruling 8).
fn modified_of(entry: &ObjectEntry, row: &Row) -> Option<i64> {
    entry.map.modified.as_ref().and_then(|column| match row.get(column) {
        Some(Value::Int(ms)) => Some(*ms),
        _ => None,
    })
}

/// The text of `row` of `entry`, as `user` reads it with the mapping `mapping` of the request (S24). `zone` is the zone
/// of the calendar of the row (the zone of a floating time; `None` for UTC or for a contact).
///
/// # Errors
/// 500 with an error id for a failed `read` hook (S33), and the refusal of a hook; 500 for a panic of the parse (S35).
pub async fn object_text(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &ObjectEntry,
    zone: Option<Tz>,
    row: &Row,
) -> Result<ObjectText, DavError> {
    let id = text_of(row, "id").unwrap_or_default().to_string();
    let ctx = CodecCtx {
        calendar_tz: zone,
        max_series_instances: state.settings.max_series_instances,
        modified: modified_of(entry, row),
        components: entry.components.clone(),
        subject: (entry.name.clone(), id.clone()),
    };
    let current = values_of(entry, row);
    let codec = entry.codec.clone();
    if entry.raw_of(row).is_empty() {
        let values = read_hook(state, user, mapping, entry, row, current).await?;
        let built = blocking(move || Ok(codec.build(&values, &ctx))).await?;
        return Ok(ObjectText::of(built.into_bytes()));
    }
    let stored = Stored {
        raw: entry.raw_of(row).to_string(),
        mark: text_of(row, &entry.map.mark).unwrap_or_default().to_string(),
        keys: entry.mapped_keys(),
        name: entry.name.clone(),
    };
    blocking(move || Ok(stored_text(codec.as_ref(), stored, &current, &ctx))).await
}

/// A stored text with what [`stored_text`] needs of its row.
#[derive(Debug, Clone)]
pub struct Stored {
    /// The stored raw text (not empty).
    pub raw: String,
    /// The stored mark.
    pub mark: String,
    /// The spec keys that the entry maps.
    pub keys: Vec<&'static str>,
    /// The name of the entry, for the log lines.
    pub name: String,
}

/// The text of a row with a stored text `stored` and the current index values `current` (spec 16.3, P3, S32):
///
/// - a current mark: the stored bytes;
/// - else the merge of `current` into the stored text; the stored bytes when no value differs;
/// - a stored text that does not parse (its index fails): the stored bytes with their ETag, and a `warn` line
///   `dav_text_unreadable` (S32);
/// - a text that parses but whose merge fails: the stored bytes, a `warn` line `dav_merge_failed`, and an ETag that is
///   not the ETag of the stored bytes (fix round 1, I3): it changes with the web values, so a client that holds the ETag
///   of the stored text cannot write over the web edit with `If-Match`.
///
/// Each line names the entry and the row id only (`ctx.subject`).
#[must_use]
pub fn stored_text(codec: &dyn ObjectCodec, stored: Stored, current: &IndexValues, ctx: &CodecCtx) -> ObjectText {
    let Stored { raw, mark, keys, name } = stored;
    let id = &ctx.subject.1;
    let mark_now = mark_of(current, &keys);
    if mark_is_current(&mark, &mark_now) {
        return ObjectText::of(raw.into_bytes());
    }
    let Ok(index) = codec.index(&raw, ctx) else {
        tracing::warn!(event = "dav_text_unreadable", entry = %name, row = %id, "a stored text does not parse: GET gives it as stored");
        return ObjectText::of(raw.into_bytes());
    };
    match codec.merge(&raw, &index, current, ctx) {
        Ok(text) if text != raw => ObjectText::of(text.into_bytes()),
        Ok(_) => ObjectText::of(raw.into_bytes()),
        Err(_) => {
            tracing::warn!(event = "dav_merge_failed", entry = %name, row = %id, "the web values do not merge into a stored text: GET gives it as stored");
            let etag = etag_of(format!("{raw}\0{mark_now}").as_bytes());
            ObjectText { bytes: raw.into_bytes(), etag }
        }
    }
}

/// The text of the calendar object `row` of `calendar`, as the user of `target` reads it with the mapping of the request.
/// A row of a listing has no raw text column (fix round 1, C1: a listing keeps no texts): it is read again, alone.
///
/// # Errors
/// As [`object_text`]; 404 when the row is gone; 507 `dav_row_too_large` (P7).
pub async fn calendar_text(target: &Target<'_>, calendar: &CalendarRef, row: &Row) -> Result<ObjectText, DavError> {
    let entry = ObjectEntry::of_calendar(&calendar.entry);
    if row.contains_key(&entry.map.raw) {
        return object_text(target.state, target.user, target.mapping, &entry, calendar.zone(), row).await;
    }
    let data = crate::parent::data_of(target.state, target.user)?;
    let (read, parent, id) = (entry.clone(), calendar.parent_id.clone(), text_of(row, "id").unwrap_or_default().to_string());
    let full = blocking(move || super::object_by_id(&data, &read, &parent, &id)).await?.ok_or_else(crate::resolve::not_found)?;
    object_text(target.state, target.user, target.mapping, &entry, calendar.zone(), &full).await
}

/// The text of the card `row` of `book`, as the user of `target` reads it with the mapping of the request, as
/// [`calendar_text`]: a row of a listing has no raw text column and is read again, alone. A card has no zone.
///
/// # Errors
/// As [`object_text`]; 404 when the row is gone; 507 `dav_row_too_large` (P7).
pub async fn book_text(target: &Target<'_>, book: &BookRef, row: &Row) -> Result<ObjectText, DavError> {
    let entry = ObjectEntry::of_book(&book.entry);
    if row.contains_key(&entry.map.raw) {
        return object_text(target.state, target.user, target.mapping, &entry, None, row).await;
    }
    let data = crate::parent::data_of(target.state, target.user)?;
    let (read, parent, id) = (entry.clone(), book.parent_id.clone(), text_of(row, "id").unwrap_or_default().to_string());
    let full = blocking(move || super::object_by_id(&data, &read, &parent, &id)).await?.ok_or_else(crate::resolve::not_found)?;
    object_text(target.state, target.user, target.mapping, &entry, None, &full).await
}

/// True when the `read` hook of the package of `entry` refuses `row` to `user` (S33): the user gets no text of the row,
/// so it is not a member for the user. Only a row with no stored text runs the hook, as in [`object_text`]. A failed hook
/// does not hide the row: it is a fault, not a refusal (final review A, I1).
///
/// # Errors
/// Each fault of the hook call other than a failed hook.
pub(crate) async fn read_hook_hides(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &ObjectEntry,
    row: &Row,
) -> Result<bool, DavError> {
    if !entry.raw_of(row).is_empty() {
        return Ok(false);
    }
    match read_hook(state, user, mapping, entry, row, values_of(entry, row)).await {
        Ok(_) | Err(DavError::HookFailed { .. }) => Ok(false),
        Err(DavError::HookRefused { .. }) => Ok(true),
        Err(error) => Err(error),
    }
}

/// The index values that a built text of `row` uses: `current` with the `index` of the `read` hook of the entry's package
/// (spec 9.5, ruling 17). The hook gets the kind, the entry, the user, the row id, the row as the user reads it, and the
/// index values. `call_hook` checks the type of each `index` value (S8).
async fn read_hook(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &ObjectEntry,
    row: &Row,
    current: IndexValues,
) -> Result<IndexValues, DavError> {
    let columns: Map<String, Json> =
        row.iter().map(|(column, value)| (column.clone(), serde_json::to_value(value).unwrap_or(Json::Null))).collect();
    let index: Map<String, Json> = current.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
    let input = json!({
        "kind": entry.hook_kind(),
        "entry": entry.name,
        "user": user.id.as_str(),
        "resource": text_of(row, "id"),
        "row": columns,
        "index": index,
    });
    let answer = call_hook(state, mapping, &entry.package, HookEvent::Read, input, &user.user()).await?;
    // `call_hook` refused each key that is not an index key of the entry kind; a key that the entry does not map has no
    // column and is not used.
    let mapped = entry.mapped_keys();
    let mut values = current;
    for (key, value) in answer.index {
        if let Some(key) = mapped.iter().copied().find(|known| *known == key) {
            values.0.insert(key, value);
        }
    }
    Ok(values)
}
