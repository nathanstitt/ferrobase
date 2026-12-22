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
use super::{CodecCtx, IndexValues, ObjectEntry};
use crate::caldav::entry::IndexKey;
use crate::caldav::home::CalendarRef;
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
    /// The ETag: the hash of `bytes` (spec 16.4).
    pub etag: String,
    /// True when `bytes` are the stored raw text.
    pub stored: bool,
}

impl ObjectText {
    fn of(bytes: Vec<u8>, stored: bool) -> ObjectText {
        ObjectText { etag: etag_of(&bytes), bytes, stored }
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
        return Ok(ObjectText::of(built.into_bytes(), false));
    }
    let raw = entry.raw_of(row).to_string();
    let mark = text_of(row, &entry.map.mark).unwrap_or_default().to_string();
    let (keys, name) = (entry.mapped_keys(), entry.name.clone());
    let (raw, merged) = blocking(move || {
        if mark_is_current(&mark, &mark_of(&current, &keys)) {
            return Ok((raw, None));
        }
        let merged = codec.index(&raw, &ctx).and_then(|stored| codec.merge(&raw, &stored, &current, &ctx));
        match merged {
            Ok(text) if text != raw => Ok((raw, Some(text))),
            Ok(_) => Ok((raw, None)),
            Err(_) => {
                // S32: the client gets the stored bytes; the line names the entry and the row only.
                tracing::warn!(event = "dav_text_unreadable", entry = %name, row = %id, "a stored text does not parse: GET gives it as stored");
                Ok((raw, None))
            }
        }
    })
    .await?;
    Ok(match merged {
        Some(text) => ObjectText::of(text.into_bytes(), false),
        None => ObjectText::of(raw.into_bytes(), true),
    })
}

/// The text of the calendar object `row` of `calendar`, as the user of `target` reads it with the mapping of the request.
///
/// # Errors
/// As [`object_text`].
pub async fn calendar_text(target: &Target<'_>, calendar: &CalendarRef, row: &Row) -> Result<ObjectText, DavError> {
    let entry = ObjectEntry::of_calendar(&calendar.entry);
    object_text(target.state, target.user, target.mapping, &entry, calendar.zone(), row).await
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
    let mut values = current;
    for (key, value) in answer.index {
        if let Some(key) = IndexKey::ALL.iter().map(|known| known.spec_key()).find(|known| *known == key) {
            values.0.insert(key, value);
        }
    }
    Ok(values)
}
