//! The JSON text of the context of a hook call or an `after` run. A row can hold megabytes of JSON, and a parse of it
//! costs far more than a scan of its text. So a `json` value of a row goes as its text: the row has `{"t":i}` in its
//! place, and `texts[i]` of the context is the text, which the runtime parses at the first read (`hookRecord` of
//! `server_module.js`). No other value of a row is an object, so the marker cannot be read as data. The writer of the
//! stored payload of an `after` run (`after_rows`) and the JS runtime both use it.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

use serde::ser::{Error, Serialize, SerializeMap, Serializer};

use crate::scalar::{Row, Value as RowValue};
use crate::session::RecordChange;

/// The value of one key of a context.
pub enum Part<'a> {
    /// A value that holds no row.
    Value(serde_json::Value),
    /// A row, or null when there is none.
    Row(Option<&'a Row>),
    /// The changes of a `beforeCommit` hook.
    Changes(&'a [RecordChange]),
}

/// The context with the keys of `parts` in their order, then `texts` when a row has a `json` value.
///
/// # Errors
///
/// A value does not convert to JSON.
pub fn context_text(parts: &[(&str, Part<'_>)]) -> Result<String, serde_json::Error> {
    serde_json::to_string(&Context(parts))
}

/// The rows of one change as separate JSON texts with one `texts` list, so that an `after` run can store each apart: a
/// context with `record`, `old` and `texts` set to these values is the context that [`context_text`] gives for the rows.
pub(crate) struct RowTexts {
    pub(crate) record: String,
    /// `None` when the context has no `old`.
    pub(crate) old: Option<String>,
    /// `None` when no row has a `json` value.
    pub(crate) texts: Option<String>,
}

/// The texts of `record`, of `old` (`None`: the context has no `old`) and of their `json` values.
///
/// # Errors
///
/// A value does not convert to JSON.
pub(crate) fn row_texts(record: Option<&Row>, old: Option<Option<&Row>>) -> Result<RowTexts, serde_json::Error> {
    let texts = Texts::default();
    let record = serde_json::to_string(&WrittenRow { row: record, texts: &texts })?;
    let old = old.map(|row| serde_json::to_string(&WrittenRow { row, texts: &texts })).transpose()?;
    let texts = texts.into_list();
    let texts = (!texts.is_empty()).then(|| serde_json::to_string(&texts)).transpose()?;
    Ok(RowTexts { record, old, texts })
}

/// The texts of one context, each with its index. Equal texts are sent once: the `old` and the `record` of an update
/// hold the same text for each field that the write does not change.
#[derive(Default)]
struct Texts<'a>(RefCell<HashMap<Cow<'a, str>, usize>>);

impl<'a> Texts<'a> {
    fn index(&self, text: Cow<'a, str>) -> usize {
        let mut texts = self.0.borrow_mut();
        let next = texts.len();
        *texts.entry(text).or_insert(next)
    }

    /// The texts in the order of their indexes.
    fn into_list(self) -> Vec<Cow<'a, str>> {
        let mut list: Vec<(Cow<'a, str>, usize)> = self.0.into_inner().into_iter().collect();
        list.sort_unstable_by_key(|(_, index)| *index);
        list.into_iter().map(|(text, _)| text).collect()
    }
}

struct Context<'p, 'a>(&'p [(&'p str, Part<'a>)]);

impl Serialize for Context<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let texts = Texts::default();
        let mut map = serializer.serialize_map(None)?;
        for (key, part) in self.0 {
            match part {
                Part::Value(value) => map.serialize_entry(key, value)?,
                Part::Row(row) => map.serialize_entry(key, &WrittenRow { row: *row, texts: &texts })?,
                Part::Changes(changes) => map.serialize_entry(key, &WrittenChanges { changes, texts: &texts })?,
            }
        }
        let list = texts.into_list();
        if !list.is_empty() {
            map.serialize_entry("texts", &list)?;
        }
        map.end()
    }
}

struct WrittenChanges<'t, 'a> {
    changes: &'a [RecordChange],
    texts: &'t Texts<'a>,
}

impl Serialize for WrittenChanges<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.changes.iter().map(|change| WrittenChange {
            operation: change.operation.as_str(),
            id: change.id.as_str(),
            record: WrittenRow { row: change.record.as_ref(), texts: self.texts },
            old: WrittenRow { row: change.old.as_ref(), texts: self.texts },
        }))
    }
}

#[derive(serde::Serialize)]
struct WrittenChange<'t, 'a> {
    operation: &'static str,
    id: &'a str,
    record: WrittenRow<'t, 'a>,
    old: WrittenRow<'t, 'a>,
}

struct WrittenRow<'t, 'a> {
    row: Option<&'a Row>,
    texts: &'t Texts<'a>,
}

impl Serialize for WrittenRow<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Some(row) = self.row else { return serializer.serialize_unit() };
        let mut map = serializer.serialize_map(Some(row.len()))?;
        for (name, value) in row {
            let text = match value {
                RowValue::Json(json) => Cow::Owned(serde_json::to_string(json).map_err(S::Error::custom)?),
                RowValue::StoredJson(stored) => Cow::Borrowed(stored.text()),
                scalar => {
                    map.serialize_entry(name, scalar)?;
                    continue;
                }
            };
            map.serialize_entry(name, &Marker { t: self.texts.index(text) })?;
        }
        map.end()
    }
}

#[derive(serde::Serialize)]
struct Marker {
    t: usize,
}
