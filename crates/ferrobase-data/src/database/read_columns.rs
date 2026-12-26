//! The columns of a read (lane g123): a field list of server code (`fields` of get and find) narrows the columns that
//! the statement selects. [`field_list`] checks the names of a request against the schema (ruling R1); [`ReadColumns`]
//! holds the columns that the statement reads, in `Collection::fields` order, and the keys that the row keeps.
use std::collections::BTreeSet;

use super::QueryError;
use crate::{
    authority::Authority,
    expand::{ExpandPlan, Link},
    names::CollectionName,
    scalar::Row,
    schema::{Collection, Field},
};

/// Why an option of a read (a field list, an expand path with a field list, `maxBytes`) is refused. Its code is
/// `invalid_request` (`QueryError::InvalidReadOption`). A message names the collection and the option, never a value
/// of a row.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ReadOptionError {
    /// A name of `fields` is not a field of the collection.
    #[error("fields: collection \"{collection}\" has no field \"{field}\"")]
    UnknownField {
        /// The collection of the read.
        collection: CollectionName,
        /// The name as the request gave it, cut to 64 characters.
        field: String,
    },
    /// A name of `fields` is given more than once.
    #[error("fields: the field \"{field}\" is given more than once")]
    DuplicateField {
        /// The name given twice, cut to 64 characters.
        field: String,
    },
    /// An expand path with a field list is given more than once.
    #[error("expand: the path \"{path}\" with a field list is given more than once")]
    PathTwice {
        /// The path given twice.
        path: String,
    },
    /// `maxBytes` is not an integer from 1 to 2^53 - 1.
    #[error("maxBytes must be an integer from 1 to {max}")]
    MaxBytesRange {
        /// The largest value that `maxBytes` can have.
        max: u64,
    },
    /// `maxBytes` and `expand` are given together.
    #[error("maxBytes cannot be given with expand")]
    MaxBytesWithExpand,
    /// `maxBytes` is above the memory limit of the call that reads (owner answer O3): an answer of that size cannot fit.
    #[error("maxBytes must be at most {memory_bytes}, the memory limit of the call")]
    MaxBytesAboveMemory {
        /// The memory limit of the call, in bytes.
        memory_bytes: u64,
    },
}

/// The shape options of a server read (`fields`, the field lists of expand paths, `maxBytes`), as the request gave them.
/// The data core checks `fields` and each list of `expand_fields` against the schema (`field_list`), so a bad name is
/// refused, never ignored; a path of `expand_fields` must be a node of the read's expand plan. `max_bytes` bounds the
/// stored bytes of the selected columns of a find (`server_read::find_shaped_on`); `memory_bytes` gives the default
/// bounds and the ceiling of `max_bytes`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadShape {
    /// The field list of the root rows; `None`: every field.
    pub fields: Option<Vec<String>>,
    /// The field list of the last node of each expand path, by path.
    pub expand_fields: Vec<(String, Vec<String>)>,
    /// The most stored bytes of the rows of a find.
    pub max_bytes: Option<u64>,
    /// The memory limit of the server code call that reads (owner answer O3, ruling T8-a). With no `max_bytes`, the rows
    /// are bounded by a quarter of it; with an expand plan, the root rows by an eighth and the related rows by an eighth
    /// (at most `MAX_EXPANDED_BYTES`). A `max_bytes` above it is refused. `None`: no default bound (a read of Rust code).
    pub memory_bytes: Option<std::num::NonZeroU64>,
}

/// The name of the version column, which a field list may give with no effect (owner answer O5): it is always returned.
const VERSION: &str = "_version";

/// The key of a row of a server read that holds its related records. A collection of an expand plan cannot have a field
/// of this name (`server_read::check_reserved`).
pub(crate) const EXPAND_KEY: &str = "expand";

/// The most characters of a request's name that an error message repeats.
const MAX_ECHOED_CHARS: usize = 64;

/// `name` as an error message repeats it: at most [`MAX_ECHOED_CHARS`] characters, with "..." when it is cut, so a long
/// name of a request cannot make a long message.
fn echoed(name: &str) -> String {
    match name.char_indices().nth(MAX_ECHOED_CHARS) {
        Some((cut, _)) => format!("{}...", &name[..cut]),
        None => name.to_string(),
    }
}

/// A field list that [`field_list`] checked: each name is a key of `Collection::fields`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldList {
    names: BTreeSet<String>,
}

/// Checks the names of a field list against the collection (ruling R1): each name must be a field of the collection,
/// given once. `id` and `_version` are allowed and change nothing (they are always returned).
///
/// # Errors
/// `QueryError::InvalidReadOption` with `UnknownField` or `DuplicateField`.
pub(crate) fn field_list(collection: &CollectionName, definition: &Collection, names: &[String]) -> Result<FieldList, QueryError> {
    let mut seen = BTreeSet::new();
    let mut list = BTreeSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            return Err(QueryError::InvalidReadOption(ReadOptionError::DuplicateField { field: echoed(name) }));
        }
        if name == VERSION {
            continue;
        }
        // The kept name is the schema's key, never the request's string.
        let Some((key, _)) = definition.fields.get_key_value(name) else {
            return Err(QueryError::InvalidReadOption(ReadOptionError::UnknownField {
                collection: collection.clone(),
                field: echoed(name),
            }));
        };
        list.insert(key.clone());
    }
    Ok(FieldList { names: list })
}

/// The columns that a read statement selects, in `Collection::fields` order (always with `id`; `_version` follows them),
/// and the keys that a row of the read keeps. Every name is a key of `Collection::fields`, so it is safe as a quoted
/// identifier.
#[derive(Debug, Clone)]
pub(crate) struct ReadColumns<'a> {
    /// The selected fields, in `Collection::fields` order.
    columns: Vec<(&'a str, &'a Field)>,
    /// The names of `columns`, in the same order.
    names: Vec<&'a str>,
    /// The fields that the row keeps; `None`: every key (a read with no list).
    returned: Option<BTreeSet<&'a str>>,
}

impl<'a> ReadColumns<'a> {
    /// Every field of the collection: a read with no list.
    pub(crate) fn all(definition: &'a Collection) -> Self {
        let columns: Vec<(&'a str, &'a Field)> = definition.fields.iter().map(|(name, field)| (name.as_str(), field)).collect();
        let names = columns.iter().map(|(name, _)| *name).collect();
        ReadColumns { columns, names, returned: None }
    }

    /// The fields of `list` and `id`, which the row keeps, and the columns that the read needs but does not return: for a
    /// user, each field that the read rule of a listed field reads (ruling R4), so `Collection::project` judges the same
    /// row as in a read with no list; and each field of `links` (ruling R6), the link columns of an expansion.
    pub(crate) fn of(definition: &'a Collection, list: &FieldList, authority: &Authority, links: &[&str]) -> Self {
        let mut returned: BTreeSet<&'a str> = definition
            .fields
            .keys()
            .filter(|name| name.as_str() == "id" || list.names.contains(name.as_str()))
            .map(String::as_str)
            .collect();
        returned.insert("id");
        let mut selected = returned.clone();
        if authority.user().is_some() {
            for name in &returned {
                if let Some(rule) = definition.fields.get(*name).and_then(|field| field.read.as_ref()) {
                    selected.extend(rule.row_fields());
                }
            }
        }
        selected.extend(links.iter().copied());
        // Only a key of the schema is selected: a rule or a link name that is not a field of the collection is not a column.
        let columns: Vec<(&'a str, &'a Field)> = definition
            .fields
            .iter()
            .filter(|(name, _)| selected.contains(name.as_str()))
            .map(|(name, field)| (name.as_str(), field))
            .collect();
        let names = columns.iter().map(|(name, _)| *name).collect();
        ReadColumns { columns, names, returned: Some(returned) }
    }

    /// The columns of the node `index` of `plan` with the field list `list`: as `of`, with the link columns that the
    /// node's rows need (ruling R6): the forward link field of each child node, and the node's own link field when it is a
    /// back node, by which its rows are grouped and ordered (`children_statement`).
    pub(crate) fn of_node(definition: &'a Collection, list: &FieldList, authority: &Authority, plan: &ExpandPlan, index: usize) -> Self {
        let mut links = plan.link_fields(Some(index));
        if let Some(Link::Back { field }) = plan.nodes().get(index).map(|node| &node.link) {
            links.push(field);
        }
        Self::of(definition, list, authority, &links)
    }

    /// The names of the selected fields, in `Collection::fields` order.
    pub(crate) fn names(&self) -> &[&'a str] {
        &self.names
    }

    /// The selected fields with their definitions, in `Collection::fields` order.
    pub(crate) fn columns(&self) -> &[(&'a str, &'a Field)] {
        &self.columns
    }

    /// True when a row of the read keeps `key`: a listed field, `id`, `_version`, and the key `expand` of the related
    /// records; every key for a read with no list. A schema field named `expand` is a column like any other: when only a
    /// rule reads it, it is not kept. Such a field and related records never meet: `check_reserved` refuses a plan over
    /// a collection with a field named `expand`.
    pub(crate) fn keeps(&self, key: &str) -> bool {
        match &self.returned {
            None => true,
            Some(returned) => returned.contains(key) || key == VERSION || (key == EXPAND_KEY && !self.names.contains(&EXPAND_KEY)),
        }
    }

    /// Removes from `row` each key that the read does not return (the rule and link columns of `of`).
    pub(crate) fn strip(&self, row: &mut Row) {
        if self.returned.is_some() {
            row.retain(|key, _| self.keeps(key));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_echoed_name_is_at_most_64_characters() {
        assert_eq!(echoed("title"), "title");
        let exact = "a".repeat(MAX_ECHOED_CHARS);
        assert_eq!(echoed(&exact), exact);
        assert_eq!(echoed(&"a".repeat(MAX_ECHOED_CHARS + 1)), format!("{exact}..."));
        // A cut falls on a character boundary: 64 characters of two bytes each, then "...".
        let wide = "é".repeat(100);
        assert_eq!(echoed(&wide), format!("{}...", "é".repeat(MAX_ECHOED_CHARS)));
    }
}
