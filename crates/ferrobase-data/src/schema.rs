//! The collections, their fields and their access rules.
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::expr::Expr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    Int,
    Real,
    Bool,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default)]
    pub read: Option<Expr>,
    #[serde(default)]
    pub create: Option<Expr>,
    #[serde(default)]
    pub update: Option<Expr>,
    #[serde(default)]
    pub delete: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collection {
    pub fields: BTreeMap<String, FieldType>,
    #[serde(default)]
    pub rules: Rules,
}

impl Collection {
    pub fn field_names(&self) -> BTreeSet<String> {
        self.fields.keys().cloned().collect()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub collections: BTreeMap<String, Collection>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum SchemaError {
    #[error("the schema is not valid JSON for a schema: {0}")]
    Parse(String),
    #[error("collection \"{collection}\": {message}")]
    Invalid { collection: String, message: String },
    #[error("collection \"{0}\" exists already")]
    Duplicate(String),
}

/// Names go into SQL text as quoted identifiers, so this is the one gate for them.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

impl Schema {
    pub fn from_json(text: &str) -> Result<Schema, SchemaError> {
        let schema: Schema = serde_json::from_str(text).map_err(|e| SchemaError::Parse(e.to_string()))?;
        schema.validate()?;
        Ok(schema)
    }

    /// Checks every name and rule. Names go into SQL text, so a schema must pass this before use.
    pub fn validate(&self) -> Result<(), SchemaError> {
        for (name, collection) in &self.collections {
            let invalid = |message: String| SchemaError::Invalid { collection: name.clone(), message };
            if !valid_name(name) {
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

    pub fn merge(&mut self, other: Schema) -> Result<(), SchemaError> {
        other.validate()?;
        if let Some(name) = other.collections.keys().find(|name| self.collections.contains_key(*name)) {
            return Err(SchemaError::Duplicate(name.clone()));
        }
        self.collections.extend(other.collections);
        Ok(())
    }
}
