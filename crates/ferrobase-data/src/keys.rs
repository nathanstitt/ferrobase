//! The key field of a key subscription (spec section 9.2): the field whose value a key read matches
//! against a set of values.
//!
//! The check reads the schema alone, so a refusal is the same for every user and reveals no row.
use crate::{
    names::CollectionName,
    schema::{FieldType, Schema},
};

/// The reason of a refusal: the field is not of type `relation`.
const NOT_A_RELATION: &str = "it is not a relation";

/// The reason of a refusal: the field has a field read rule (a read by its value would show which rows hold a hidden value).
const READ_RULE: &str = "it has a field read rule";

/// The reason of a refusal: no declared index starts with the field (a read by its value would scan the table).
const NO_INDEX: &str = "it is not the first column of an index";

/// A field that a key subscription may match on: `id`, or a `relation` field with no field read rule that
/// is the first column of an index of its collection. Only `Schema::key_field` makes one:
///
/// ```compile_fail,E0451
/// let key = ferrobase_data::KeyField { collection: todo!(), field: String::new() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyField {
    collection: CollectionName,
    field: String,
}

impl KeyField {
    /// The collection of the rows that a key read gives.
    #[must_use]
    pub fn collection(&self) -> &CollectionName {
        &self.collection
    }

    /// The name of the field: a name of the schema, so it is safe as a quoted identifier in SQL.
    #[must_use]
    pub fn field(&self) -> &str {
        &self.field
    }
}

/// Why a field cannot be the key of a key subscription. The message names the collection or the field,
/// never a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The collection has no field of this name.
    #[error("unknown field \"{field}\"")]
    UnknownField {
        /// The name of the field.
        field: String,
    },
    /// The field exists, but a key read on it is not allowed.
    #[error("the field \"{field}\" cannot be a key: {reason}")]
    NotAllowed {
        /// The name of the field.
        field: String,
        /// Why: not a relation, a field read rule, or no index that starts with it.
        reason: &'static str,
    },
}

impl Schema {
    /// The key field `field` of `collection` (spec section 9.2): `id`, or a field of type `relation` that
    /// has no field read rule and is the first column of an index that the collection declares.
    ///
    /// # Errors
    ///
    /// An unknown collection or field, or a field that is not allowed, with the reason.
    pub fn key_field(&self, collection: &CollectionName, field: &str) -> Result<KeyField, KeyError> {
        let definition = self.collections.get(collection).ok_or_else(|| KeyError::UnknownCollection(collection.clone()))?;
        let Some(spec) = definition.fields.get(field) else {
            return Err(KeyError::UnknownField { field: field.to_string() });
        };
        let refused = |reason| Err(KeyError::NotAllowed { field: field.to_string(), reason });
        if field != "id" {
            if !matches!(spec.field_type, FieldType::Relation { .. }) {
                return refused(NOT_A_RELATION);
            }
            if spec.read.is_some() {
                return refused(READ_RULE);
            }
            if !definition.leads_index(field) {
                return refused(NO_INDEX);
            }
        }
        Ok(KeyField { collection: collection.clone(), field: field.to_string() })
    }
}
