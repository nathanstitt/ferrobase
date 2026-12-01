//! The collections, their fields and their access rules.
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{expr::Expr, names::CollectionName};

/// The type of a field, as `schema.json` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    /// Text.
    Text,
    /// An integer.
    Int,
    /// A floating-point number. An integer value is stored as a real.
    Real,
    /// A boolean.
    Bool,
}

/// The access rules of a collection. A missing rule denies: no reads, or no writes of that kind.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// Which rows a user may read.
    #[serde(default)]
    pub read: Option<Expr>,
    /// Which rows a user may insert; checked on the new row.
    #[serde(default)]
    pub create: Option<Expr>,
    /// Which rows a user may update; checked on the stored row and on the changed row.
    #[serde(default)]
    pub update: Option<Expr>,
    /// Which rows a user may delete; checked on the stored row.
    #[serde(default)]
    pub delete: Option<Expr>,
}

/// One collection of a schema: its fields and its rules.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collection {
    /// The fields by name. Each collection has an `id` field of type text.
    pub fields: BTreeMap<String, FieldType>,
    /// The access rules.
    #[serde(default)]
    pub rules: Rules,
}

impl Collection {
    /// The names of the fields, for `Expr::check`.
    pub fn field_names(&self) -> BTreeSet<String> {
        self.fields.keys().cloned().collect()
    }
}

/// The collections of an app: the merged `schema.json` files of its packages.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    /// The collections by name.
    pub collections: BTreeMap<CollectionName, Collection>,
}

/// Why a schema was refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum SchemaError {
    /// The text is not JSON of a schema's shape.
    #[error("the schema is not valid JSON for a schema: {0}")]
    Parse(String),
    /// A name, the `id` field or a rule is not valid.
    #[error("collection \"{collection}\": {message}")]
    Invalid {
        /// The collection.
        collection: CollectionName,
        /// What is wrong.
        message: String,
    },
    /// Two packages declare the same collection.
    #[error("collection \"{0}\" exists already")]
    Duplicate(CollectionName),
}

/// Names go into SQL text as quoted identifiers, so this is the one gate for them.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

impl Schema {
    /// Parses a `schema.json` text and validates it.
    ///
    /// # Errors
    ///
    /// Text that is not a schema, or a schema that `validate` refuses.
    pub fn from_json(text: &str) -> Result<Schema, SchemaError> {
        let schema: Schema = serde_json::from_str(text).map_err(|e| SchemaError::Parse(e.to_string()))?;
        schema.validate()?;
        Ok(schema)
    }

    /// Checks every name and rule. Names go into SQL text, so a schema must pass this before use.
    ///
    /// # Errors
    ///
    /// The first collection with a bad name, a missing or wrong `id` field, or a rule that `Expr::check` refuses.
    pub fn validate(&self) -> Result<(), SchemaError> {
        for (name, collection) in &self.collections {
            let invalid = |message: String| SchemaError::Invalid { collection: name.clone(), message };
            if !valid_name(name.as_str()) {
                return Err(invalid("the name must match ^[a-z][a-z0-9_]*$".into()));
            }
            for field in collection.fields.keys() {
                if !valid_name(field) {
                    return Err(invalid(format!("field \"{field}\": the name must match ^[a-z][a-z0-9_]*$")));
                }
            }
            if collection.fields.get("id") != Some(&FieldType::Text) {
                return Err(invalid("it needs a field \"id\" of type text".into()));
            }
            let fields = collection.field_names();
            let rules = &collection.rules;
            for (rule_name, rule) in
                [("read", &rules.read), ("create", &rules.create), ("update", &rules.update), ("delete", &rules.delete)]
            {
                if let Some(rule) = rule {
                    rule.check(&fields, true).map_err(|e| invalid(format!("rule \"{rule_name}\": {e}")))?;
                }
            }
        }
        Ok(())
    }

    /// Adds the collections of another package's schema.
    ///
    /// # Errors
    ///
    /// An invalid `other`, or a collection that this schema has already. Nothing is added then.
    pub fn merge(&mut self, other: Schema) -> Result<(), SchemaError> {
        other.validate()?;
        if let Some(name) = other.collections.keys().find(|name| self.collections.contains_key(*name)) {
            return Err(SchemaError::Duplicate(name.clone()));
        }
        self.collections.extend(other.collections);
        Ok(())
    }
}
