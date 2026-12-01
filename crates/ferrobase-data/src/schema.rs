//! The collections, their fields, indexes and access rules, read from the compiled schema that the
//! schema builder of `@ferrobase/client/schema` makes.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer};

use crate::{
    database::normalize_value,
    expr::Expr,
    names::{CollectionName, NameError, PackageName, short_name_ok},
    scalar::{Value, value_problem},
};

/// The `formatVersion` of the compiled schema that this crate reads.
pub const FORMAT_VERSION: u64 = 1;

/// The keywords of SQLite 3.50 (<https://www.sqlite.org/lang_keywords.html>), in upper case. A name
/// of a collection, a field or a table must not be one of them. A test compares the list with what SQLite parses.
pub const SQLITE_KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

/// What a relation does when the row that it points to is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDelete {
    /// The delete fails while a row points to the target row.
    Restrict,
    /// The rows that point to the target row are deleted too.
    Cascade,
    /// The field of the rows that point to the target row becomes null.
    SetNull,
}

/// The type of a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldType {
    /// Text.
    Text,
    /// An integer.
    Int,
    /// A floating-point number. An integer value is stored as a real.
    Real,
    /// A boolean.
    Bool,
    /// A point in time: an integer, milliseconds since 1970 UTC.
    Date,
    /// One of the given texts.
    Enum(Vec<String>),
    /// Any JSON value. A rule cannot compare it and an index cannot hold it.
    Json,
    /// The `id` of a row of another collection.
    Relation {
        /// The collection of the rows that the field points to.
        target: CollectionName,
        /// What a delete of the target row does.
        on_delete: OnDelete,
    },
}

impl FieldType {
    /// The name of the type in the compiled schema.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            FieldType::Text => "text",
            FieldType::Int => "int",
            FieldType::Real => "real",
            FieldType::Bool => "bool",
            FieldType::Date => "date",
            FieldType::Enum(_) => "enum",
            FieldType::Json => "json",
            FieldType::Relation { .. } => "relation",
        }
    }
}

/// One field of a collection.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The type.
    pub field_type: FieldType,
    /// True for a field that must have a value (`NOT NULL`). See `nullable` for whether it can hold null.
    pub required: bool,
    /// The value that an insert gets when it leaves the field out.
    pub default: Option<Value>,
}

impl Field {
    /// True when the field can hold null: it is not required and has no default. A field with a
    /// default is `NOT NULL` in the database, also when it is not required.
    #[must_use]
    pub fn nullable(&self) -> bool {
        !self.required && self.default.is_none()
    }
}

/// An index on one or more fields, in the order given.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    /// The fields, in index order.
    pub fields: Vec<String>,
    /// True for a unique index.
    pub unique: bool,
}

/// The access rules of a collection. A missing rule denies: no reads, or no writes of that kind.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// Which rows a user may read.
    pub read: Option<Expr>,
    /// Which rows a user may insert; checked on the new row.
    pub create: Option<Expr>,
    /// Which rows a user may update; checked on the stored row and on the changed row.
    pub update: Option<Expr>,
    /// Which rows a user may delete; checked on the stored row.
    pub delete: Option<Expr>,
}

/// One collection of a schema: its fields, its indexes and its rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Collection {
    /// The fields by name. The field `id` (text, required) is always there: the compiled schema does
    /// not declare it, and `Schema::from_compiled` adds it. The `_version` column is not a field.
    pub fields: BTreeMap<String, Field>,
    /// The indexes, in the order of the compiled schema.
    pub indexes: Vec<Index>,
    /// The access rules.
    pub rules: Rules,
}

/// The collections of an app: the merged compiled schemas of core and of its packages.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Schema {
    /// The collections by name.
    pub collections: BTreeMap<CollectionName, Collection>,
}

/// Why a schema was refused.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SchemaError {
    /// The text is not JSON of the compiled schema's shape.
    #[error("the compiled schema is not valid")]
    Parse(#[source] serde_json::Error),
    /// The `formatVersion` is missing or is one that this server cannot read: the package's
    /// `@ferrobase/client` writes another format than this server reads.
    #[error(
        "the compiled schema of package \"{package}\" has formatVersion {found}; this server reads formatVersion {FORMAT_VERSION}: use a @ferrobase/client version that writes it"
    )]
    FormatVersion {
        /// The package whose schema it is.
        package: String,
        /// The value found, as JSON text (`null` when it is missing).
        found: String,
    },
    /// A collection name that does not parse.
    #[error("collection \"{collection}\": the name is not valid")]
    Name {
        /// The name as written.
        collection: String,
        /// Why it does not parse.
        #[source]
        source: NameError,
    },
    /// A name, a field, an index, a relation or a rule is not valid.
    #[error("collection \"{collection}\"{}: {message}", field.as_ref().map(|f| format!(", field \"{f}\"")).unwrap_or_default())]
    Invalid {
        /// The collection's address.
        collection: String,
        /// The field, when the problem is in one.
        field: Option<String>,
        /// What is wrong.
        message: String,
    },
    /// Two schemas declare the same collection.
    #[error("collection \"{0}\" exists already")]
    Duplicate(CollectionName),
}

/// Why a name cannot go into SQL text, or `None` when it can. Names go into SQL text as quoted
/// identifiers, so this is the one gate for them.
fn name_problem(name: &str) -> Option<&'static str> {
    if !short_name_ok(name) {
        Some("the name must match ^[a-z][a-z0-9_]*$")
    } else if name.starts_with("sqlite_") {
        Some("the name must not start with sqlite_, which SQLite reserves")
    } else if SQLITE_KEYWORDS.contains(&name.to_ascii_uppercase().as_str()) {
        Some("the name must not be a SQLite keyword")
    } else {
        None
    }
}

/// The compiled form of a schema (see `client/src/schema.ts`). Unknown keys are refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledSchema {
    #[serde(rename = "formatVersion")]
    _format_version: u64,
    collections: BTreeMap<String, CompiledCollection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledCollection {
    fields: BTreeMap<String, CompiledField>,
    indexes: Vec<Index>,
    rules: Rules,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CompiledField {
    #[serde(rename = "type")]
    field_type: String,
    required: bool,
    #[serde(default, deserialize_with = "present")]
    default: Option<serde_json::Value>,
    values: Option<Vec<String>>,
    target: Option<String>,
    on_delete: Option<String>,
}

/// A key that is present is `Some`, also with the value `null`, so that `"default": null` is refused.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

const NULL_DEFAULT: &str = "a default cannot be null; leave the default out";
const RELATION_DEFAULT: &str = "a relation field cannot have a default";

/// The default of a field as a row value, or why it does not fit the field's type.
fn default_value(field_type: &FieldType, json: serde_json::Value) -> Result<Value, String> {
    use serde_json::Value as J;
    let wrong = |json: &J| format!("the default {json} is not a value of type {}", field_type.name());
    match (field_type, json) {
        (_, J::Null) => Err(NULL_DEFAULT.into()),
        (FieldType::Relation { .. }, _) => Err(RELATION_DEFAULT.into()),
        (FieldType::Json, json) => Ok(Value::Json(json)),
        (FieldType::Text, J::String(text)) => Ok(Value::Text(text)),
        (FieldType::Enum(values), J::String(text)) => {
            if values.contains(&text) {
                Ok(Value::Text(text))
            } else {
                Err(format!("the default \"{text}\" is not one of the enum values"))
            }
        }
        (FieldType::Bool, J::Bool(flag)) => Ok(Value::Bool(flag)),
        (FieldType::Int | FieldType::Date, J::Number(number)) => number.as_i64().map(Value::Int).ok_or_else(|| wrong(&J::Number(number))),
        (FieldType::Real, J::Number(number)) => number.as_f64().map(Value::Real).ok_or_else(|| wrong(&J::Number(number))),
        (_, json) => Err(wrong(&json)),
    }
}

/// The resolved field of the compiled schema. `local` holds the short names of the package's collections.
fn compile_field(package: &PackageName, local: &BTreeSet<String>, compiled: CompiledField) -> Result<Field, String> {
    let CompiledField { field_type, required, default, values, target, on_delete } = compiled;
    let only = |key: &str, owner: &str| format!("the key \"{key}\" is only for a field of type {owner}");
    if values.is_some() && field_type != "enum" {
        return Err(only("values", "enum"));
    }
    if field_type != "relation" {
        if target.is_some() {
            return Err(only("target", "relation"));
        }
        if on_delete.is_some() {
            return Err(only("onDelete", "relation"));
        }
    }
    let field_type = match field_type.as_str() {
        "text" => FieldType::Text,
        "int" => FieldType::Int,
        "real" => FieldType::Real,
        "bool" => FieldType::Bool,
        "date" => FieldType::Date,
        "json" => FieldType::Json,
        "enum" => FieldType::Enum(values.ok_or("a field of type enum needs \"values\"")?),
        "relation" => {
            let target = target.ok_or("a field of type relation needs \"target\"")?;
            let on_delete = match on_delete.as_deref() {
                Some("restrict") => OnDelete::Restrict,
                Some("cascade") => OnDelete::Cascade,
                Some("setNull") => OnDelete::SetNull,
                Some(other) => return Err(format!("unknown onDelete \"{other}\"; use restrict, cascade or setNull")),
                None => return Err("a field of type relation needs \"onDelete\"".into()),
            };
            // A short name of this package first, else a core collection.
            let owner = if local.contains(&target) { package.clone() } else { PackageName::core() };
            let target = CollectionName::new(&owner, &target).map_err(|e| format!("the relation target: {e}"))?;
            FieldType::Relation { target, on_delete }
        }
        other => return Err(format!("unknown type \"{other}\"")),
    };
    let default = default.map(|json| default_value(&field_type, json)).transpose()?;
    Ok(Field { field_type, required, default })
}

/// The implicit `id` field of every collection.
fn id_field() -> Field {
    Field { field_type: FieldType::Text, required: true, default: None }
}

/// The checks of one field that need no other collection.
fn field_problem(field: &Field) -> Option<String> {
    if let FieldType::Enum(values) = &field.field_type {
        if values.is_empty() {
            return Some("an enum needs at least one value".into());
        }
        if values.iter().any(String::is_empty) {
            return Some("an enum value cannot be empty".into());
        }
        let mut seen = BTreeSet::new();
        if let Some(duplicate) = values.iter().find(|value| !seen.insert(value.as_str())) {
            return Some(format!("the enum value \"{duplicate}\" is given more than once"));
        }
    }
    if let Some(default) = &field.default {
        if matches!(default, Value::Null | Value::Json(serde_json::Value::Null)) {
            return Some(NULL_DEFAULT.into());
        }
        if matches!(field.field_type, FieldType::Relation { .. }) {
            return Some(RELATION_DEFAULT.into());
        }
        // The rule of a row value: a default is what an insert that leaves the field out writes.
        if let Some(problem) = value_problem(field, &normalize_value(&field.field_type, default.clone())) {
            return Some(format!("the default {problem}"));
        }
    }
    if let FieldType::Relation { on_delete: OnDelete::SetNull, .. } = field.field_type
        && !field.nullable()
    {
        return Some("onDelete setNull needs a field that can hold null: not required and with no default".into());
    }
    None
}

/// The checks of one collection that need no other collection: names, fields, indexes and rules.
fn check_collection(name: &CollectionName, collection: &Collection) -> Result<(), SchemaError> {
    let invalid = |field: Option<&str>, message: String| SchemaError::Invalid {
        collection: name.to_string(),
        field: field.map(str::to_string),
        message,
    };
    if let Some(problem) = name_problem(name.short()) {
        return Err(invalid(None, problem.into()));
    }
    let table = name.table();
    if table.starts_with("sqlite_") || SQLITE_KEYWORDS.contains(&table.to_ascii_uppercase().as_str()) {
        return Err(invalid(None, format!("the table name \"{table}\" is reserved by SQLite")));
    }
    if collection.fields.get("id") != Some(&id_field()) {
        return Err(invalid(Some("id"), "every collection needs the field id: text, required, no default".into()));
    }
    for (field_name, field) in &collection.fields {
        if let Some(problem) = name_problem(field_name) {
            return Err(invalid(Some(field_name), problem.into()));
        }
        if let Some(problem) = field_problem(field) {
            return Err(invalid(Some(field_name), problem));
        }
    }
    for (position, index) in collection.indexes.iter().enumerate() {
        // The generator names an index by its table and fields: a second one would collide.
        if collection.indexes[..position].iter().any(|earlier| earlier.fields == index.fields) {
            return Err(invalid(None, format!("the collection {name} has two indexes on ({})", index.fields.join(", "))));
        }
        if index.fields.is_empty() {
            return Err(invalid(None, "an index needs at least one field".into()));
        }
        let mut seen = BTreeSet::new();
        for field_name in &index.fields {
            if field_name == "id" {
                return Err(invalid(Some(field_name), "an index cannot name id: the primary key indexes it already".into()));
            }
            match collection.fields.get(field_name) {
                None => return Err(invalid(Some(field_name), "an index names a field that does not exist".into())),
                Some(Field { field_type: FieldType::Json, .. }) => {
                    return Err(invalid(Some(field_name), "an index cannot hold a json field".into()));
                }
                Some(_) if !seen.insert(field_name.as_str()) => {
                    return Err(invalid(Some(field_name), "an index names the field more than once".into()));
                }
                Some(_) => {}
            }
        }
    }
    let rules = &collection.rules;
    for (rule_name, rule) in [("read", &rules.read), ("create", &rules.create), ("update", &rules.update), ("delete", &rules.delete)] {
        if let Some(rule) = rule {
            rule.check(&collection.fields, true).map_err(|e| invalid(None, format!("rule \"{rule_name}\": {e}")))?;
        }
    }
    Ok(())
}

impl Schema {
    /// Reads the compiled schema of `package` and checks each of its collections. A relation target is a
    /// short name: a collection of this package when the package declares it, else a core collection.
    /// Whether the target exists is checked by `validate`, on the merged schema.
    ///
    /// # Errors
    ///
    /// Text that is not a compiled schema, an unknown `formatVersion`, a declared `id` field, or a
    /// collection that the checks of `validate` refuse (other than its relation targets).
    pub fn from_compiled(package: &PackageName, json: &str) -> Result<Schema, SchemaError> {
        let document: serde_json::Value = serde_json::from_str(json).map_err(SchemaError::Parse)?;
        match document.get("formatVersion") {
            Some(version) if version.as_u64() == Some(FORMAT_VERSION) => {}
            other => {
                return Err(SchemaError::FormatVersion {
                    package: package.to_string(),
                    found: other.map_or_else(|| "null".into(), ToString::to_string),
                });
            }
        }
        let compiled: CompiledSchema = serde_json::from_value(document).map_err(SchemaError::Parse)?;
        let local: BTreeSet<String> = compiled.collections.keys().cloned().collect();
        let mut collections = BTreeMap::new();
        for (short, CompiledCollection { fields: compiled_fields, indexes, rules }) in compiled.collections {
            let name = CollectionName::new(package, &short).map_err(|source| SchemaError::Name {
                collection: if package.is_core() { short.clone() } else { format!("{package}/{short}") },
                source,
            })?;
            let invalid =
                |field: &str, message: String| SchemaError::Invalid { collection: name.to_string(), field: Some(field.into()), message };
            let mut fields = BTreeMap::new();
            for (field_name, field) in compiled_fields {
                if field_name == "id" {
                    return Err(invalid(&field_name, "id is implicit: every collection has it, and a schema cannot declare it".into()));
                }
                let field = compile_field(package, &local, field).map_err(|message| invalid(&field_name, message))?;
                fields.insert(field_name, field);
            }
            fields.insert("id".into(), id_field());
            let collection = Collection { fields, indexes, rules };
            check_collection(&name, &collection)?;
            collections.insert(name, collection);
        }
        Ok(Schema { collections })
    }

    /// Checks every collection, the table names, and each relation. Names go into SQL text, so a
    /// schema must pass this before use. Run it on the merged schema: a relation target can be a core collection.
    ///
    /// # Errors
    ///
    /// The first collection with a bad name, field, index or rule; two collections with one table name;
    /// or a relation to a collection that does not exist or that belongs to another package.
    pub fn validate(&self) -> Result<(), SchemaError> {
        let mut tables = BTreeMap::new();
        for (name, collection) in &self.collections {
            check_collection(name, collection)?;
            if let Some(other) = tables.insert(name.table(), name) {
                return Err(SchemaError::Invalid {
                    collection: name.to_string(),
                    field: None,
                    message: format!("the table name \"{}\" is the table name of collection \"{other}\" too", name.table()),
                });
            }
        }
        for (name, collection) in &self.collections {
            for (field_name, field) in &collection.fields {
                let FieldType::Relation { target, .. } = &field.field_type else { continue };
                let invalid =
                    |message: String| SchemaError::Invalid { collection: name.to_string(), field: Some(field_name.clone()), message };
                if target.package().is_some() && target.package() != name.package() {
                    return Err(invalid(format!("the relation target \"{target}\" is a collection of another package")));
                }
                if !self.collections.contains_key(target) {
                    return Err(invalid(format!("the relation target \"{target}\" does not exist")));
                }
            }
        }
        Ok(())
    }

    /// Adds the collections of another schema, after the checks that need no other collection.
    /// `validate` on the merged schema checks the relations.
    ///
    /// # Errors
    ///
    /// A collection of `other` that the checks refuse, or that this schema has already. Nothing is added then.
    pub fn merge(&mut self, other: Schema) -> Result<(), SchemaError> {
        for (name, collection) in &other.collections {
            check_collection(name, collection)?;
        }
        if let Some(name) = other.collections.keys().find(|name| self.collections.contains_key(*name)) {
            return Err(SchemaError::Duplicate(name.clone()));
        }
        self.collections.extend(other.collections);
        Ok(())
    }
}
