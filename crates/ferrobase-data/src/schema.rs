//! The collections, their fields, indexes and access rules, read from the compiled schema that the
//! schema builder of `@ferrobase/client/schema` makes.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use serde::{Deserialize, Deserializer};

use crate::{
    audit::{AUDIT_COLLECTION, AuditSet, is_audit},
    authority::Authority,
    connection::MAX_STORED_VALUE_BYTES,
    database::normalize_value,
    expand::{ExpandError, ExpandPlan},
    expr::{Columns, Expr, ExprError, Sql},
    names::{BUILTIN_PACKAGE, CollectionName, NameError, PackageName, short_name_ok},
    order::{CheckedOrder, Direction, Nulls},
    rule::{AUDIT_TARGET_PLACE, ROW_ALIAS, RowRule, parse_field_rule, parse_row_rule},
    scalar::{Row, Scalar, User, Value, value_problem},
    search::{Analyzer, SearchIndex},
    wire::{Json, shown_key},
};

/// The `formatVersion` of the compiled schema that this crate reads. Format 5 holds the additions of two
/// parts; no release reads 5 yet, so neither changes the number: the `search` of a collection (1d), and a rule's
/// `_in` whose left side is a user value, as the core's manager roles use it (1c, ruling R-a), and the session values
/// `{"_session": "mfa"}`, `{"_session": "kind"}`, `{"_session": "package"}` and `{"_session": "reason"}` of a rule (1c
/// spec section 22a; the last two from the package-sessions plan). Format 4 read a rule with three values for null and refused a null literal. Format 3 used
/// two values for null. Format 6 adds the field type `file` with its options `public`, `maxBytes`, `types` and
/// `thumbs` (part 1e-2); a `text` or `json` field can also have `maxBytes`. Format 7 adds the field type `yjs` with its options `protectedKeys` and `text`, and the
/// flag `derived` of a `text` field (part 2d-3); format 6 is refused.
pub const FORMAT_VERSION: u64 = 7;

/// The most protected keys (root names) of a `yjs` field.
pub const MAX_PROTECTED_KEYS: usize = 32;

/// The most bytes of a protected key and of the root name of an extractor of a `yjs` field.
pub const MAX_YJS_NAME_BYTES: usize = 64;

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
    /// The id of an uploaded file (a ULID of 26 characters). A rule compares it as a relation.
    File(FileOptions),
    /// The id of the Yjs document of the row (a ULID of 26 characters), fixed for the life of the row. A rule
    /// compares it as a relation (spec 10.1).
    Yjs(YjsOptions),
}

/// Where the server reads the text of a Yjs document from: one root of the document, by its name (spec 10.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extractor {
    /// `text:<root>`: the root is a `Y.Text`.
    Text(String),
    /// `xmlFragment:<root>`: the root is a `Y.XmlFragment`.
    XmlFragment(String),
    /// `map:<root>`: the root is a `Y.Map` of text cells.
    Map(String),
}

impl Extractor {
    /// Reads `text:<root>`, `xmlFragment:<root>` or `map:<root>`. The length of the root is checked with the schema
    /// (`check_collection`).
    ///
    /// # Errors
    /// The problem as text: no `:`, or an unknown kind.
    pub fn parse(text: &str) -> Result<Extractor, String> {
        let wrong = || format!("the extractor \"{text}\" is not text:<root>, xmlFragment:<root> or map:<root>");
        let (kind, root) = text.split_once(':').ok_or_else(wrong)?;
        let root = root.to_string();
        match kind {
            "text" => Ok(Extractor::Text(root)),
            "xmlFragment" => Ok(Extractor::XmlFragment(root)),
            "map" => Ok(Extractor::Map(root)),
            _ => Err(wrong()),
        }
    }

    /// The name of the root that the extractor reads.
    #[must_use]
    pub fn root(&self) -> &str {
        match self {
            Extractor::Text(root) | Extractor::XmlFragment(root) | Extractor::Map(root) => root,
        }
    }
}

/// The `text` option of a `yjs` field: the server writes the text of the document into `field` (spec 10.1, 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YjsText {
    /// A `text` field of the same collection with `derived: true`.
    pub field: String,
    /// The root that the text comes from.
    pub from: Extractor,
}

/// The options of a `yjs` field (spec 10.1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct YjsOptions {
    /// The root names that only server code may change: at most [`MAX_PROTECTED_KEYS`], each of 1 to
    /// [`MAX_YJS_NAME_BYTES`] bytes.
    pub protected_keys: Vec<String>,
    /// Where the server writes the text of the document, if anywhere.
    pub text: Option<YjsText>,
}

/// The options of a `file` field (spec 6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOptions {
    /// A file of this field has a URL with no signature (spec 6.1).
    pub public: bool,
    /// The most bytes of a file that the field takes; `None`: the upload limit only.
    pub max_bytes: Option<u64>,
    /// The types that the field takes: `type/subtype` or `type/*`; empty: each type.
    pub types: Vec<String>,
    /// The thumbnail sizes `<w>x<h>` (part 1e-5 serves them).
    pub thumbs: Vec<String>,
}

impl FileOptions {
    /// True when the field takes a file of this type: the list is empty, has an equal entry, or has `type/*` of its type.
    #[must_use]
    pub fn allows_type(&self, file_type: &str) -> bool {
        let kind = file_type.split_once('/').map(|(kind, _)| kind);
        self.types.is_empty()
            || self
                .types
                .iter()
                .any(|entry| entry == file_type || entry.strip_suffix("/*").is_some_and(|entry_kind| Some(entry_kind) == kind))
    }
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
            FieldType::File(_) => "file",
            FieldType::Yjs(_) => "yjs",
        }
    }

    /// The declared type of the column of a field of this type: `TEXT`, `INTEGER` or `REAL`. The DDL of a migration and
    /// the column check of a follow read use it.
    #[must_use]
    pub fn column_type(&self) -> &'static str {
        match self {
            FieldType::Text
            | FieldType::Enum(_)
            | FieldType::Json
            | FieldType::Relation { .. }
            | FieldType::File(_)
            | FieldType::Yjs(_) => "TEXT",
            FieldType::Int | FieldType::Bool | FieldType::Date => "INTEGER",
            FieldType::Real => "REAL",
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
    /// Who may read the field's value: a condition on the user and the row. `None`: every user who may read the row.
    pub read: Option<Expr>,
    /// Who may change the field's value: a condition on the user and the row. `None`: every user who may write the row.
    pub write: Option<Expr>,
    /// True for a `text` field that only the server writes (spec 10.1, 17): it is never sent to a user in a row, a
    /// client write of it is `invalid_row`, and a search index can hold it.
    pub derived: bool,
    /// The most bytes of a value as the store holds it: the UTF-8 text of a text field, the JSON text of a json field;
    /// `None`: no limit. Only a text and a json field have one.
    pub max_bytes: Option<u64>,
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

/// The SQL name of the index on `fields` of the table `table`: `ix_<table>:<field1>,<field2>`. The migration makes
/// each index with this name, and the write path finds an index by it when SQLite names the index in an error.
#[must_use]
pub fn index_name(table: &str, fields: &[String]) -> String {
    format!("ix_{table}:{}", fields.join(","))
}

/// The access rules of a collection. A missing rule denies: no reads, or no writes of that kind.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rules {
    /// Which rows a user may read.
    pub read: Option<RowRule>,
    /// Which rows a user may insert; checked on the new row.
    pub create: Option<RowRule>,
    /// Which rows a user may update; checked on the stored row and on the changed row.
    pub update: Option<RowRule>,
    /// Which rows a user may delete; checked on the stored row.
    pub delete: Option<RowRule>,
}

impl Rules {
    /// Each rule that is set, with its name.
    fn named(&self) -> impl Iterator<Item = (&'static str, &RowRule)> {
        [("read", &self.read), ("create", &self.create), ("update", &self.update), ("delete", &self.delete)]
            .into_iter()
            .filter_map(|(name, rule)| rule.as_ref().map(|rule| (name, rule)))
    }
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
    /// The search index, or `None` for a collection that a user cannot search. A collection with an
    /// index has the table layout with the document key `_doc`.
    pub search: Option<SearchIndex>,
}

impl Collection {
    /// True when a user can get a row of the collection without some of its fields: a field has a read rule, or a
    /// field is `derived`. When false, every user who may read a row may read all of it, and `project` returns the
    /// row as it is (with only its fields and `_version`).
    #[must_use]
    pub fn hides_fields(&self) -> bool {
        self.fields.values().any(|field| field.read.is_some() || field.derived)
    }

    /// True when `field` is the first column of an index that the collection declares: a read by its
    /// value (a back node of an expansion, a key read) then searches the index and never scans the table.
    #[must_use]
    pub fn leads_index(&self, field: &str) -> bool {
        self.indexes.iter().any(|index| index.fields.first().map(String::as_str) == Some(field))
    }

    /// The names of the fields that `user` may read in `row`: `id`, each field without a read rule, and each
    /// field whose read rule is true. A read rule that is false or unknown hides the field (spec 3.2). A rule
    /// sees the whole `row`, also the fields that it hides from `user`. A `derived` field is hidden from each user
    /// (spec 10.1).
    /// Give it the full row: a field that the row lacks reads as null, as in `Expr::eval`.
    #[must_use]
    pub fn visible_fields(&self, row: &Row, user: &User) -> BTreeSet<&str> {
        self.fields.iter().filter(|(name, field)| visible(name, field, row, user)).map(|(name, _)| name.as_str()).collect()
    }

    /// The row as `user` may see it: the fields of the collection that `user` may read (`visible_fields`; never a
    /// `derived` field), and `_version`. Every other key is dropped, also one that is not a field of the collection.
    ///
    /// Give it the FULL row. The rules run on the row as given, so a row that was projected already, or that
    /// lacks fields, can give other answers: a missing field reads as null, as in `Expr::eval`. It does not
    /// panic for such a row; it is idempotent only when no rule reads a field that an earlier projection removed.
    #[must_use]
    pub fn project(&self, row: &Row, user: &User) -> Row {
        let mut projected = Row::new();
        for (name, field) in &self.fields {
            if let Some(value) = row.get(name)
                && visible(name, field, row, user)
            {
                projected.insert(name.clone(), value.clone());
            }
        }
        if let Some(version) = row.get("_version") {
            projected.insert("_version".into(), version.clone());
        }
        projected
    }

    /// The filter as it must run for a client: each reference to a field with a read rule becomes an
    /// `Expr::Masked` operand, which reads the field when its read rule is true for the row and the user, and
    /// null when the rule is false or unknown. So a filter never sees a hidden value, in memory and in its inline SQL. A
    /// query runs `filter_sql` instead, which gives the same answer with each rule in the SQL once. The read rule
    /// itself is not masked: it sees the real values. A filter that names no field with a read rule comes
    /// back unchanged. Give it a filter that `check_filter` accepted.
    #[must_use]
    pub fn masked_filter(&self, filter: &Expr) -> Expr {
        let masks = |name: &str| self.fields.get(name).is_some_and(|field| field.read.is_some());
        if !filter.row_fields().into_iter().any(masks) {
            return filter.clone();
        }
        let mask = |name: &str| {
            let rule = self.fields.get(name)?.read.as_ref()?;
            Some(Expr::Masked { field: name.to_string(), rule: Box::new(rule.clone()) })
        };
        replace_fields(filter, &mask)
    }

    /// The SQL that a query runs for a client filter, in the form that keeps each read rule in the text
    /// once. Give it a filter that `check_filter` accepted, and the collection's table name (a validated
    /// name: it goes into the text quoted).
    ///
    /// When the filter names no field with a read rule, the source is the table, aliased [`ROW_ALIAS`],
    /// and the condition is the filter's SQL. Else the source is a derived table that has every column of
    /// the table and, for each such field `f` that the filter names, the masked value as the column
    /// `"__m_f"` (`CASE WHEN <read rule of f> THEN "f" ELSE NULL END`: the value only when its read rule is
    /// true, and NULL when the rule is 0 or NULL); the condition reads `"__m_f"`
    /// where the filter names `f`. So the rule is evaluated once per row, and its values are bound once,
    /// however often the filter names the field: the SQL of a comparison repeats its operands. A schema
    /// name matches `^[a-z]`, so no field is named `__m_...`.
    ///
    /// The source keeps the alias [`ROW_ALIAS`] and the real columns: a read rule and the selected
    /// columns still see the real values. Run it as `SELECT ... FROM <source> WHERE ... <condition>`,
    /// with `source_params` bound before the condition's.
    #[must_use]
    pub fn filter_sql(&self, table: &str, filter: &Expr, user: &User) -> FilterSql {
        self.query_sql(table, Some(filter), CheckedOrder::ID, &Authority::User(user.clone()))
    }

    /// The SQL that an ordered query runs: [`Collection::filter_sql`] for the filter (its condition is
    /// `(1)` when there is none), where the masked columns also hold each order term's field that has a
    /// read rule, and `order_by`: each term as `<column> [COLLATE BINARY] ASC|DESC NULLS FIRST|LAST`,
    /// then `r."id" COLLATE BINARY ASC`. A text kind (`text`, `enum`, `relation`, `id`) gets
    /// `COLLATE BINARY`; a field with a read rule orders by its masked column, so a hidden value sorts as
    /// null. Give it a filter that `check_filter` accepted (or a window's filter built from one); the
    /// order is checked by its type (`CheckedOrder`, made by `check_order`), so no unchecked term reaches
    /// the SQL text.
    ///
    /// With [`Authority::Full`] no field is masked: the source is the table, the filter and the order read
    /// the real values, and the filter has no user (a user value in it is null; `check_filter` refuses one).
    pub(crate) fn query_sql(&self, table: &str, filter: Option<&Expr>, order: CheckedOrder<'_>, authority: &Authority) -> FilterSql {
        let user = authority.user();
        let mut names: BTreeSet<&str> = filter.map_or_default(Expr::row_fields);
        names.extend(order.terms().iter().map(|term| term.field.as_str()));
        let masked: Vec<(&str, &Expr)> = match user {
            Some(_) => names.into_iter().filter_map(|name| Some((name, self.fields.get(name)?.read.as_ref()?))).collect(),
            None => Vec::new(),
        };
        let order_by = self.order_by(order, user.is_some());
        let condition_of = |filter: Option<&Expr>| match filter {
            Some(filter) => filter.condition_sql(user, &Columns::Alias(ROW_ALIAS)),
            None => Sql::new("(1)", Vec::new()),
        };
        if masked.is_empty() {
            let condition = condition_of(filter);
            return FilterSql {
                source: format!("\"{table}\" AS {ROW_ALIAS}"),
                source_params: Vec::new(),
                condition: condition.text,
                condition_params: condition.params,
                order_by,
            };
        }
        let inner = Columns::Alias(MASK_ALIAS);
        let mut columns = Vec::new();
        let mut source_params = Vec::new();
        for (name, rule) in &masked {
            let rule = rule.condition_sql(user, &inner);
            let column = inner.field(name);
            columns.push(format!("(CASE WHEN {} THEN {} ELSE NULL END) AS \"{MASKED_PREFIX}{name}\"", rule.text, column.text));
            source_params.extend(rule.params);
            source_params.extend(column.params);
        }
        let renamed = |name: &str| masked.iter().any(|(masked, _)| *masked == name).then(|| Expr::Field(format!("{MASKED_PREFIX}{name}")));
        let condition = condition_of(filter.map(|filter| replace_fields(filter, &renamed)).as_ref());
        FilterSql {
            source: format!("(SELECT {MASK_ALIAS}.*, {} FROM \"{table}\" AS {MASK_ALIAS}) AS {ROW_ALIAS}", columns.join(", ")),
            source_params,
            condition: condition.text,
            condition_params: condition.params,
            order_by,
        }
    }

    /// The column of `query_sql`'s source that an order term on `field` reads: the masked column for a
    /// field with a read rule when the source masks (`masked`: a user's query), else the field's column.
    /// The name must be a field of the collection.
    pub(crate) fn order_column(&self, field: &str, masked: bool) -> String {
        if masked && self.fields.get(field).is_some_and(|spec| spec.read.is_some()) {
            format!("{ROW_ALIAS}.\"{MASKED_PREFIX}{field}\"")
        } else {
            format!("{ROW_ALIAS}.\"{field}\"")
        }
    }

    /// The `ORDER BY` list of `query_sql`: the terms, then the id.
    fn order_by(&self, order: CheckedOrder<'_>, masked: bool) -> String {
        let mut terms = self.order_terms(order, masked);
        terms.push(format!("{ROW_ALIAS}.\"id\" COLLATE BINARY ASC"));
        terms.join(", ")
    }

    /// The SQL of each order term, over the source of `query_sql` (`masked` as in `order_column`). SQLite puts
    /// nulls first in an ascending order and last in a descending one; each term states its nulls, so the
    /// default never decides.
    pub(crate) fn order_terms(&self, order: CheckedOrder<'_>, masked: bool) -> Vec<String> {
        order
            .terms()
            .iter()
            .map(|term| {
                let text = self.fields.get(&term.field).is_some_and(|spec| {
                    matches!(
                        spec.field_type,
                        FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_)
                    )
                });
                let collate = if text { " COLLATE BINARY" } else { "" };
                let direction = match term.direction {
                    Direction::Asc => "ASC",
                    Direction::Desc => "DESC",
                };
                let nulls = match term.nulls {
                    Nulls::First => "NULLS FIRST",
                    Nulls::Last => "NULLS LAST",
                };
                format!("{}{collate} {direction} {nulls}", self.order_column(&term.field, masked))
            })
            .collect()
    }

    /// Checks a client filter for `user`: `Expr::check` against the fields with no user values, and no
    /// field that is hidden from `user` in every row (`statically_hidden`). The error names the field
    /// and nothing of a row.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn check_filter(&self, filter: &Expr, user: &User) -> Result<(), ExprError> {
        self.check_filter_for(filter, &Authority::User(user.clone()))
    }

    /// `check_filter` for an authority: with [`Authority::Full`] no field is refused as hidden; the rest of
    /// the check (no user value, known fields, no json field, no null literal) is the same.
    pub(crate) fn check_filter_for(&self, filter: &Expr, authority: &Authority) -> Result<(), ExprError> {
        filter.check(&self.fields, false)?;
        match filter.row_fields().into_iter().find(|name| self.hidden_for(name, authority)) {
            Some(field) => Err(ExprError::HiddenField { field: field.to_string() }),
            None => Ok(()),
        }
    }

    /// `statically_hidden` for an authority: never for [`Authority::Full`].
    pub(crate) fn hidden_for(&self, field: &str, authority: &Authority) -> bool {
        authority.user().is_some_and(|user| self.statically_hidden(field, user))
    }

    /// True when `field` is hidden from `user` in every row: a `derived` field (no user reads it), or a field with a
    /// read rule that names no field of the row (it reads only the user and literals) and is false for `user`. False
    /// when the field has no read rule and is not derived, when its rule names a row field, and when the collection
    /// has no such field. A filter or an order of a user cannot name such a field: its result would show the value.
    #[must_use]
    pub fn statically_hidden(&self, field: &str, user: &User) -> bool {
        self.fields.get(field).is_some_and(|field| {
            field.derived || field.read.as_ref().is_some_and(|rule| rule.row_fields().is_empty() && !rule.eval(&Row::new(), user))
        })
    }
}

/// True when `user` may read the field `name` in `row`: `id`, a field with no read rule, or a field whose read rule
/// is true; never a `derived` field.
fn visible(name: &str, field: &Field, row: &Row, user: &User) -> bool {
    name == "id" || (!field.derived && field.read.as_ref().is_none_or(|rule| rule.eval(row, user)))
}

/// The prefix of the column of a masked field in the source of `Collection::filter_sql`.
const MASKED_PREFIX: &str = "__m_";

/// The alias of the table inside the derived table of `Collection::filter_sql`.
const MASK_ALIAS: &str = "m";

/// The tree with each `Field` operand for which `replace` gives a node replaced by that node.
fn replace_fields(expr: &Expr, replace: &dyn Fn(&str) -> Option<Expr>) -> Expr {
    let boxed = |inner: &Expr| Box::new(replace_fields(inner, replace));
    match expr {
        Expr::Field(name) => replace(name).unwrap_or_else(|| expr.clone()),
        Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => expr.clone(),
        Expr::Eq(a, b) => Expr::Eq(boxed(a), boxed(b)),
        Expr::Ne(a, b) => Expr::Ne(boxed(a), boxed(b)),
        Expr::Lt(a, b) => Expr::Lt(boxed(a), boxed(b)),
        Expr::Lte(a, b) => Expr::Lte(boxed(a), boxed(b)),
        Expr::Gt(a, b) => Expr::Gt(boxed(a), boxed(b)),
        Expr::Gte(a, b) => Expr::Gte(boxed(a), boxed(b)),
        Expr::In(a, literals) => Expr::In(boxed(a), literals.clone()),
        Expr::And(items) => Expr::And(items.iter().map(|item| replace_fields(item, replace)).collect()),
        Expr::Or(items) => Expr::Or(items.iter().map(|item| replace_fields(item, replace)).collect()),
        Expr::Not(inner) => Expr::Not(boxed(inner)),
        Expr::IsNull(a) => Expr::IsNull(boxed(a)),
    }
}

/// The SQL of a client filter for a query: `Collection::filter_sql`.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterSql {
    /// What follows `FROM`: the table or a derived table, aliased [`ROW_ALIAS`].
    pub source: String,
    /// The values that `source` binds, in the order of its `?` marks.
    pub source_params: Vec<Scalar>,
    /// The filter's condition over the source, 0 or 1.
    pub condition: String,
    /// The values that `condition` binds, in the order of its `?` marks.
    pub condition_params: Vec<Scalar>,
    /// The `ORDER BY` list (no values): the order terms, then `r."id" COLLATE BINARY ASC`. It names the
    /// masked column of a field with a read rule.
    pub order_by: String,
}

/// The collections of an app: the merged compiled schemas of core and of its packages.
///
/// It holds nothing that is computed from the collections, so a change of `collections` can never
/// leave such a value stale: `dependents_of` and `is_dependent` read the rules on each call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Schema {
    /// The collections by name. Run `validate` after a change.
    pub collections: BTreeMap<CollectionName, Collection>,
    /// The peers of each package whose schema was read; `validate` lets a collection name only a collection of its
    /// own package, of core, or of a required peer. A package with no entry has no peers.
    peers: BTreeMap<PackageName, Peers>,
    /// The extra fields of `users` that the app's `users.ts` declares (empty with no `users.ts`); the fields of `users`
    /// that are not built-in.
    app_user_fields: BTreeSet<String>,
    /// The fields with `offboard: 'reassign'`: a user delete with a transfer writes the new user into them. It is kept
    /// apart from `Field`, so that the option is not a field attribute that the migration generator compares.
    offboard: BTreeSet<(CollectionName, String)>,
    /// The relation fields with `drain: true` (each has `onDelete: 'setNull'`): a delete of the target row with many
    /// such rows nulls them in separate commits before it deletes the row ([`Schema::drains`]). Kept apart from
    /// `Field`, as `offboard`: the column is the same with and without the option.
    drain: BTreeSet<(CollectionName, String)>,
    /// The collections that the audit log records (empty: none). The loader of the app sets it after the merge.
    audit: AuditSet,
}

/// One relation that a delete of a row drains ([`Schema::drains`]): the field `field` of `child` has
/// `onDelete: 'setNull'` and `drain: true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainPath {
    /// The collection whose rows are nulled.
    pub child: CollectionName,
    /// The relation field of `child`.
    pub field: String,
    /// The chain of `cascade` relations from the deleted row down to the collection that `field` points to: each
    /// entry is a collection and its field that points to the level above. Empty when `field` points to the
    /// collection of the deleted row itself.
    pub via: Vec<(CollectionName, String)>,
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
    #[error("collection \"{collection}\"{}: {message}", field.as_ref().map_or_default(|f| format!(", field \"{f}\"")))]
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
    /// A second schema of one package: the peers of the first would be replaced, and with them its checks.
    #[error("the schema of the package {0} was merged before; a package has one schema")]
    DuplicatePackage(String),
    /// `schema_foreign_collection`: a relation or an `_exists` names a collection of a package that is not a required peer.
    #[error(
        "schema_foreign_collection: collection \"{collection}\" names \"{target}\" of the package {owner}, which is not a required peer of {package}"
    )]
    ForeignCollection {
        /// The package whose schema has the reference.
        package: String,
        /// The collection that has the reference.
        collection: String,
        /// The collection that it names, as written.
        target: String,
        /// The package of that collection.
        owner: String,
    },
    /// `optional_peer_reference`: a relation or an `_exists` names a collection of an optional peer.
    #[error(
        "optional_peer_reference: collection \"{collection}\" names \"{target}\"; {owner} is an optional peer of {package}, so its table can be absent; make it a required peer"
    )]
    OptionalPeerReference {
        /// The package whose schema has the reference.
        package: String,
        /// The collection that has the reference.
        collection: String,
        /// The collection that it names, as written.
        target: String,
        /// The package of that collection.
        owner: String,
    },
    /// `yjs_field_rule`: a `yjs` field has a field rule; the rules of the row give the access to its document
    /// (spec 10.1, 14).
    #[error(
        "yjs_field_rule: collection \"{collection}\", field \"{field}\": a yjs field cannot have a field rule; the read and update rules of the row give the access to its document"
    )]
    YjsFieldRule {
        /// The collection's address.
        collection: String,
        /// The `yjs` field.
        field: String,
    },
    /// `offboard_field_invalid`: a field has the key `offboard` with a value other than `reassign`, or is not a relation
    /// to the core collection `users`.
    #[error("offboard_field_invalid: collection \"{collection}\", field \"{field}\": {message}")]
    OffboardField {
        /// The collection's address.
        collection: String,
        /// The field that has the key.
        field: String,
        /// What is wrong.
        message: String,
    },
}

impl SchemaError {
    /// The code of the error: `schema_foreign_collection`, `optional_peer_reference`, `yjs_field_rule`,
    /// `offboard_field_invalid`, else `schema_invalid`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            SchemaError::ForeignCollection { .. } => "schema_foreign_collection",
            SchemaError::OptionalPeerReference { .. } => "optional_peer_reference",
            SchemaError::YjsFieldRule { .. } => "yjs_field_rule",
            SchemaError::OffboardField { .. } => "offboard_field_invalid",
            _ => "schema_invalid",
        }
    }
}

/// The packages that a package names in its manifest (spec 7.2): its required peers and its optional peers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Peers {
    /// The keys of `peerVersions` but `ferrobase` and the optional peers.
    pub required: BTreeSet<PackageName>,
    /// `optionalPeers`.
    pub optional: BTreeSet<PackageName>,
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
    collections: Entries<CompiledCollection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledCollection {
    fields: Entries<CompiledField>,
    indexes: Vec<Index>,
    rules: CompiledRules,
    #[serde(default, deserialize_with = "present_search")]
    search: Option<CompiledSearch>,
}

/// The compiled `search` of a collection. The builder always writes the three keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CompiledSearch {
    fields: Vec<String>,
    analyzer: String,
    prefix_index: bool,
}

/// A key `search` that is present must be a search, so that `"search": null` is refused.
fn present_search<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<CompiledSearch>, D::Error> {
    CompiledSearch::deserialize(deserializer).map(Some)
}

/// The entries of a JSON object in their order, a key that appears twice included. A `BTreeMap` would
/// keep only the last entry of a key, so a field given twice would lose the rules of the first without a
/// word; `unique` refuses it where the collection's name is known for the message.
struct Entries<T>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entries<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visit<T> {
            type Value = Entries<T>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(Visit(std::marker::PhantomData))
    }
}

impl<T> Entries<T> {
    /// The entries as a map; a key that appears twice is refused with `the <what> "<key>" appears twice`.
    fn unique(self, what: &str) -> Result<BTreeMap<String, T>, String> {
        let mut map = BTreeMap::new();
        for (key, value) in self.0 {
            if map.contains_key(&key) {
                return Err(format!("the {what} {} appears twice", shown_key(&key)));
            }
            map.insert(key, value);
        }
        Ok(map)
    }
}

/// The `formatVersion` of a compiled schema, read before its shape; every other key is skipped.
#[derive(Deserialize)]
struct VersionProbe {
    #[serde(rename = "formatVersion")]
    format_version: Option<serde_json::Value>,
}

/// The rule trees, read by `rule::parse_row_rule` once the collection's name is known. They are `Json`,
/// read in the one parse of the schema's text, so that a duplicate key in a rule is seen (a
/// `serde_json::Value` would keep only its last entry) and refused with the collection and the rule.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledRules {
    read: Option<Json>,
    create: Option<Json>,
    update: Option<Json>,
    delete: Option<Json>,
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
    public: Option<bool>,
    /// `null` is a value here (no limit of the field), so the key is `Some` when it is present.
    #[serde(default, deserialize_with = "present")]
    max_bytes: Option<serde_json::Value>,
    types: Option<Vec<String>>,
    thumbs: Option<Vec<String>>,
    protected_keys: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_yjs_text")]
    text: Option<CompiledYjsText>,
    derived: Option<bool>,
    read: Option<Json>,
    write: Option<Json>,
    /// Not a part of the `Field`: `from_compiled_with_peers` takes it out before `compile_field`.
    offboard: Option<String>,
    /// Not a part of the `Field`, as `offboard`.
    drain: Option<bool>,
}

/// The `text` option of a compiled `yjs` field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledYjsText {
    field: String,
    from: String,
}

/// A key `text` that is present must be the option, so that `"text": null` is refused.
fn present_yjs_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<CompiledYjsText>, D::Error> {
    CompiledYjsText::deserialize(deserializer).map(Some)
}

/// A key that is present is `Some`, also with the value `null`, so that `"default": null` is refused.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

const NULL_DEFAULT: &str = "a default cannot be null; leave the default out";
const RELATION_DEFAULT: &str = "a relation field cannot have a default";
const FILE_DEFAULT: &str = "a file field cannot have a default";
const YJS_DEFAULT: &str = "a field of type yjs cannot have a default: each row has its own document";

/// The largest `maxBytes` of a file field and of a server find: 2^53 - 1, the largest integer that a JavaScript number
/// holds exactly.
pub(crate) const MAX_SAFE_INTEGER_BYTES: u64 = 9_007_199_254_740_991;

/// The largest `maxBytes` of a text or json field: no value of a row is larger than [`MAX_STORED_VALUE_BYTES`].
const MAX_VALUE_FIELD_BYTES: u64 = MAX_STORED_VALUE_BYTES as u64;

/// The `maxBytes` of a file field: null (no limit of the field) or an integer from 1 to 2^53 - 1.
fn file_max_bytes(json: serde_json::Value) -> Result<Option<u64>, String> {
    max_bytes_up_to(json, MAX_SAFE_INTEGER_BYTES)
        .ok_or_else(|| format!("\"maxBytes\" must be null or an integer from 1 to {MAX_SAFE_INTEGER_BYTES}"))
}

/// The `maxBytes` of a text or json field: null or an integer from 1 to the store limit of a row.
fn value_max_bytes(json: serde_json::Value) -> Result<Option<u64>, String> {
    max_bytes_up_to(json, MAX_VALUE_FIELD_BYTES).ok_or_else(value_max_bytes_refusal)
}

fn value_max_bytes_refusal() -> String {
    format!("\"maxBytes\" must be null or an integer from 1 to {MAX_VALUE_FIELD_BYTES}, the most bytes that a row of the store holds")
}

/// `Some(None)` for null, `Some(Some(bytes))` for an integer from 1 to `most`, `None` for any other value.
fn max_bytes_up_to(json: serde_json::Value, most: u64) -> Option<Option<u64>> {
    match json {
        serde_json::Value::Null => Some(None),
        serde_json::Value::Number(number) => number.as_u64().filter(|bytes| (1..=most).contains(bytes)).map(Some),
        _ => None,
    }
}

/// The most entries of `types` of a file field.
const MAX_FILE_TYPES: usize = 32;
/// The most entries of `thumbs` of a file field.
const MAX_FILE_THUMBS: usize = 4;
/// The largest side of a thumbnail size.
const MAX_THUMB_SIDE: u32 = 2048;

/// True for a lower-case name of a type or a subtype: `[a-z0-9][a-z0-9!#$&^_.+-]*`.
fn type_token(text: &str) -> bool {
    let mut characters = text.chars();
    characters.next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "!#$&^_.+-".contains(c))
}

/// The problem of the `types` of a file field, or `None`.
fn file_types_problem(types: &[String]) -> Option<String> {
    if types.len() > MAX_FILE_TYPES {
        return Some(format!("at most {MAX_FILE_TYPES} types"));
    }
    let mut seen = BTreeSet::new();
    for entry in types {
        let fits = entry.split_once('/').is_some_and(|(kind, subtype)| type_token(kind) && (subtype == "*" || type_token(subtype)));
        if !fits {
            return Some(format!("the type \"{entry}\" is not type/subtype"));
        }
        if !seen.insert(entry.as_str()) {
            return Some(format!("the type \"{entry}\" is given more than once"));
        }
    }
    None
}

/// One side of a thumbnail size: decimal digits, no sign, no leading zero (`0` itself is allowed). `None`: not that form.
fn thumb_side(text: &str) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    // More digits than the largest side have: far over the limit, and no parse can overflow.
    Some(if text.len() > 5 { u32::MAX } else { text.parse().ok()? })
}

/// The problem of the `thumbs` of a file field, or `None`.
fn file_thumbs_problem(thumbs: &[String]) -> Option<String> {
    if thumbs.len() > MAX_FILE_THUMBS {
        return Some(format!("at most {MAX_FILE_THUMBS} thumbnail sizes"));
    }
    let mut seen = BTreeSet::new();
    for entry in thumbs {
        let sides = entry.split_once('x').and_then(|(width, height)| Some((thumb_side(width)?, thumb_side(height)?)));
        let Some((width, height)) = sides else {
            return Some(format!("the thumbnail size \"{entry}\" is not <w>x<h> of decimal integers with no sign and no leading zero"));
        };
        if width == 0 && height == 0 {
            return Some(format!("the thumbnail size \"{entry}\" needs a side that is not 0"));
        }
        if width > MAX_THUMB_SIDE || height > MAX_THUMB_SIDE {
            return Some(format!("the thumbnail size \"{entry}\" is too large: a thumbnail side is at most {MAX_THUMB_SIDE}"));
        }
        if !seen.insert(entry.as_str()) {
            return Some(format!("the thumbnail size \"{entry}\" is given more than once"));
        }
    }
    None
}

/// The default of a field as a row value, or why it does not fit the field's type.
fn default_value(field_type: &FieldType, json: serde_json::Value) -> Result<Value, String> {
    use serde_json::Value as J;
    let wrong = |json: &J| format!("the default {json} is not a value of type {}", field_type.name());
    match (field_type, json) {
        (_, J::Null) => Err(NULL_DEFAULT.into()),
        (FieldType::Relation { .. }, _) => Err(RELATION_DEFAULT.into()),
        (FieldType::File(_), _) => Err(FILE_DEFAULT.into()),
        (FieldType::Yjs(_), _) => Err(YJS_DEFAULT.into()),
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

/// A reference to a collection of another package that the peers of the package do not allow.
struct PeerRefusal {
    /// The reference as written, `<package>/<collection>`.
    target: String,
    /// The package of the collection.
    owner: PackageName,
    /// True when the owner is an optional peer, false when it is no peer.
    optional: bool,
}

impl PeerRefusal {
    fn into_error(self, package: &PackageName, collection: &CollectionName) -> SchemaError {
        let (package, collection) = (package.to_string(), collection.to_string());
        let (target, owner) = (self.target, self.owner.to_string());
        if self.optional {
            SchemaError::OptionalPeerReference { package, collection, target, owner }
        } else {
            SchemaError::ForeignCollection { package, collection, target, owner }
        }
    }
}

/// The reading of the references of one compiled schema to collections of other packages. A refusal that is about
/// the peers is kept in `refusal`, so that the caller can give it as its own error, not as a text.
struct References<'a> {
    package: &'a PackageName,
    peers: &'a Peers,
    refusal: RefCell<Option<PeerRefusal>>,
}

impl References<'_> {
    /// The collection that `text` names, when `text` has a `/`: `ferrobase/<x>` is a built-in collection, `<package>/<x>`
    /// a collection of the package itself or of a required peer (`core/<x>` too: `core` is a package name).
    ///
    /// # Errors
    /// The problem as text. A package that is not a required peer is kept in `refusal`.
    fn address(&self, text: &str) -> Result<CollectionName, String> {
        if let Some(short) = text.strip_prefix(BUILTIN_PACKAGE).and_then(|rest| rest.strip_prefix('/')) {
            return CollectionName::new(&PackageName::builtin(), short).map_err(|e| e.to_string());
        }
        let name = CollectionName::parse(text).map_err(|e| e.to_string())?;
        let Some(owner) = name.package() else { return Ok(name) };
        if owner == self.package {
            return Ok(name);
        }
        let optional = self.peers.optional.contains(owner);
        if !optional && self.peers.required.contains(owner) {
            return Ok(name);
        }
        let message = format!("names \"{text}\" of the package {owner}, which is not a required peer of {}", self.package);
        *self.refusal.borrow_mut() = Some(PeerRefusal { target: text.to_string(), owner: owner.clone(), optional });
        Err(message)
    }

    /// The error of a refusal about the peers, if there is one, else `other`.
    fn error(&self, collection: &CollectionName, other: impl FnOnce() -> SchemaError) -> SchemaError {
        match self.refusal.take() {
            Some(refusal) => refusal.into_error(self.package, collection),
            None => other(),
        }
    }
}

/// The resolved field of the compiled schema. `local` holds the short names of the package's collections.
/// An error of a field rule names the rule (`<field>.read`, `<field>.write`); `name` is the field's name.
fn compile_field(
    package: &PackageName,
    references: &References<'_>,
    local: &BTreeSet<String>,
    name: &str,
    compiled: CompiledField,
) -> Result<Field, String> {
    let CompiledField {
        field_type,
        required,
        default,
        values,
        target,
        on_delete,
        public,
        max_bytes,
        types,
        thumbs,
        protected_keys,
        text,
        derived,
        read,
        write,
        offboard: _,
        drain: _,
    } = compiled;
    let field_rule = |kind: &str, json: Option<Json>| {
        json.map(|json| parse_field_rule(&json).map_err(|e| format!("rule \"{name}.{kind}\": {e}"))).transpose()
    };
    let (read, write) = (field_rule("read", read)?, field_rule("write", write)?);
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
    if field_type != "file" {
        if public.is_some() {
            return Err(only("public", "file"));
        }
        if max_bytes.is_some() && field_type != "text" && field_type != "json" {
            return Err(only("maxBytes", "text, json or file"));
        }
        if types.is_some() {
            return Err(only("types", "file"));
        }
        if thumbs.is_some() {
            return Err(only("thumbs", "file"));
        }
    }
    if field_type != "yjs" {
        if protected_keys.is_some() {
            return Err(only("protectedKeys", "yjs"));
        }
        if text.is_some() {
            return Err(only("text", "yjs"));
        }
    }
    if derived.is_some() && field_type != "text" {
        return Err(only("derived", "text"));
    }
    // A file field takes its own `maxBytes` into its options below.
    let value_limit = match &max_bytes {
        Some(json) if field_type == "text" || field_type == "json" => value_max_bytes(json.clone())?,
        _ => None,
    };
    let field_type = match field_type.as_str() {
        "text" => FieldType::Text,
        "int" => FieldType::Int,
        "real" => FieldType::Real,
        "bool" => FieldType::Bool,
        "date" => FieldType::Date,
        "json" => FieldType::Json,
        "file" => FieldType::File(FileOptions {
            public: public.ok_or("a field of type file needs \"public\"")?,
            max_bytes: file_max_bytes(max_bytes.ok_or("a field of type file needs \"maxBytes\"")?)?,
            types: types.ok_or("a field of type file needs \"types\"")?,
            thumbs: thumbs.ok_or("a field of type file needs \"thumbs\"")?,
        }),
        "yjs" => FieldType::Yjs(YjsOptions {
            protected_keys: protected_keys.ok_or("a field of type yjs needs \"protectedKeys\"")?,
            text: text.map(|CompiledYjsText { field, from }| Extractor::parse(&from).map(|from| YjsText { field, from })).transpose()?,
        }),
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
            // An address `<package>/<collection>`; else a short name of this package first, else a core collection.
            let target = if target.contains('/') {
                references.address(&target)
            } else {
                let owner = if local.contains(&target) { package.clone() } else { PackageName::builtin() };
                CollectionName::new(&owner, &target).map_err(|e| e.to_string())
            }
            .map_err(|e| format!("the relation target: {e}"))?;
            FieldType::Relation { target, on_delete }
        }
        other => return Err(format!("unknown type \"{other}\"")),
    };
    let default = default.map(|json| default_value(&field_type, json)).transpose()?;
    Ok(Field { field_type, required, default, read, write, derived: derived == Some(true), max_bytes: value_limit })
}

/// The refusal of `drain: true` on a field that is not a set-null relation; the client compiler has the same text.
const DRAIN_ONLY: &str = "drain is only for a relation with onDelete setNull";

/// Refuses an `offboard` value other than `reassign`, and the option on a field that is not a relation to the core
/// collection `users`: a transfer writes a user id into the field, so another target would get a wrong row.
fn check_offboard(field: &Field, option: &str) -> Result<(), String> {
    const ONLY: &str = "offboard \"reassign\" is only for a relation to the core collection users";
    if option != "reassign" {
        return Err(format!("unknown offboard {}; use reassign", shown_key(option)));
    }
    match &field.field_type {
        FieldType::Relation { target, .. } if target.package().is_none() && target.short() == "users" => Ok(()),
        FieldType::Relation { target, .. } => Err(format!("{ONLY}; this field is a relation to \"{target}\"")),
        _ => Err(format!("{ONLY}; this field is not a relation")),
    }
}

/// The implicit `id` field of every collection. It has no field rules.
fn id_field() -> Field {
    Field { field_type: FieldType::Text, required: true, default: None, read: None, write: None, derived: false, max_bytes: None }
}

/// The checks of one field that need no other collection.
fn field_problem(field: &Field) -> Option<String> {
    // The compiler makes neither case; a field that code builds fails closed here.
    if let Some(max_bytes) = field.max_bytes {
        if !matches!(field.field_type, FieldType::Text | FieldType::Json) {
            return Some("\"maxBytes\" is only for a field of type text or json; the limit of a file is in its options".into());
        }
        if !(1..=MAX_VALUE_FIELD_BYTES).contains(&max_bytes) {
            return Some(value_max_bytes_refusal());
        }
    }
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
        if matches!(field.field_type, FieldType::File(_)) {
            return Some(FILE_DEFAULT.into());
        }
        // The rule of a row value: a default is what an insert that leaves the field out writes.
        if let Some(problem) = value_problem(field, &normalize_value(&field.field_type, default.clone())) {
            return Some(format!("the default {problem}"));
        }
    }
    if let FieldType::File(options) = &field.field_type
        && let Some(problem) = file_types_problem(&options.types).or_else(|| file_thumbs_problem(&options.thumbs))
    {
        return Some(problem);
    }
    if let FieldType::Relation { on_delete: OnDelete::SetNull, .. } = field.field_type
        && !field.nullable()
    {
        return Some("onDelete setNull needs a field that can hold null: not required and with no default".into());
    }
    None
}

/// The checks of a `yjs` field and of a `derived` field against the fields of their collection (spec 10.1), other
/// than the field rules of a `yjs` field (`SchemaError::YjsFieldRule`) and the indexes.
fn yjs_problem(name: &str, field: &Field, fields: &BTreeMap<String, Field>) -> Option<String> {
    // `derived` on a field that is not text is refused where the field compiles (`compile_field`).
    if field.derived {
        // The server writes the field and no user reads it, so a rule, a default or `required` has no meaning.
        if field.read.is_some() {
            return Some("a derived field cannot have a read rule: no user reads it".into());
        }
        if field.write.is_some() {
            return Some("a derived field cannot have a write rule: no user writes it".into());
        }
        if field.default.is_some() {
            return Some("a derived field cannot have a default".into());
        }
        if field.required {
            return Some("a derived field cannot be required: the server writes it after the insert".into());
        }
    }
    // A default of a yjs field is refused where the field compiles (`default_value`).
    let FieldType::Yjs(options) = &field.field_type else { return None };
    if !field.required {
        return Some("a field of type yjs must be required: each row has a document".into());
    }
    if options.protected_keys.len() > MAX_PROTECTED_KEYS {
        return Some(format!("a yjs field has at most {MAX_PROTECTED_KEYS} protected keys"));
    }
    if let Some(key) = options.protected_keys.iter().find(|key| key.is_empty() || key.len() > MAX_YJS_NAME_BYTES) {
        return Some(format!("the protected key \"{key}\" must have 1 to {MAX_YJS_NAME_BYTES} bytes"));
    }
    let mut seen = BTreeSet::new();
    if let Some(key) = options.protected_keys.iter().find(|key| !seen.insert(key.as_str())) {
        return Some(format!("the protected key \"{key}\" is given twice"));
    }
    let text = options.text.as_ref()?;
    let root = text.from.root();
    if root.is_empty() || root.len() > MAX_YJS_NAME_BYTES {
        return Some(format!("the root \"{root}\" of the extractor must have 1 to {MAX_YJS_NAME_BYTES} bytes"));
    }
    let target = &text.field;
    if !fields.get(target).is_some_and(|f| f.field_type == FieldType::Text && f.derived) {
        return Some(format!("text.field \"{target}\" must be a text field of this collection with derived: true"));
    }
    let other = fields.iter().find(|(other, f)| {
        other.as_str() != name && matches!(&f.field_type, FieldType::Yjs(o) if o.text.as_ref().is_some_and(|t| &t.field == target))
    });
    if let Some((other, _)) = other {
        return Some(format!("the yjs field \"{other}\" also writes its text to \"{target}\"; a derived field has one source"));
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
        // The read and update rules of the row give the access to its document (spec 14).
        if matches!(field.field_type, FieldType::Yjs(_)) && (field.read.is_some() || field.write.is_some()) {
            return Err(SchemaError::YjsFieldRule { collection: name.to_string(), field: field_name.clone() });
        }
        if let Some(problem) = yjs_problem(field_name, field, &collection.fields) {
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
        let mut after_seq = false;
        for (place, field_name) in index.fields.iter().enumerate() {
            // The unique index of `id` serves a read by `id`, and a unique index that holds `id` is always unique. A
            // plain index can end with `id`: a read with equalities on its other fields then reads in `id` order from
            // the index, with no sort and no read of the rows before a cursor (a read in pages by `id`).
            if field_name == "id" {
                // Right after `_seq`, `id` ends the keys of the full order, and covering fields can follow it.
                let after_seq_now = place > 0 && index.fields.get(place - 1).is_some_and(|before| before == "_seq");
                let last = place + 1 == index.fields.len();
                if place == 0 || index.unique || !(after_seq_now || (last && !after_seq)) {
                    return Err(invalid(
                        Some(field_name),
                        "an index names id only as the last field of a plain index of two or more fields, or right after _seq: the primary key indexes it already"
                            .into(),
                    ));
                }
                continue;
            }
            // `_seq` is the sequence number of the commit, a column but not a field: rows with equal values of the fields
            // before it (the rows of one ms) then read in commit order from the index. Two rows of one commit share it,
            // so a read that needs a full order ends with `id`. The rule of its place protects three things:
            // - It is not the first field: the system index `ix_<table>:_seq` already reads by `_seq` alone.
            // - The index is not unique: the rows of one commit share `_seq`, so a unique index would refuse the writes
            //   of one commit, and a `conflict` on a column that no client reads would tell something about other rows.
            // - No second `_seq`, and `id` only right after it: (`_seq`, `id`) ends the full order of the rows, and an
            //   `id` after a covering field would not be a key of that order.
            // Fields after `_seq` are allowed. `_seq` has a new value at each commit, so a field after it is never a key
            // of a read or of the order: it only covers a term, which a read then takes from the index with no read of
            // the row (`audit`: the collection of the rows of one actor). Such a field changes none of the three: the
            // index stays plain (no `conflict`, so nothing to learn), and each field after `_seq` has the checks of each
            // field of an index below.
            if field_name == "_seq" {
                if place == 0 || index.unique || after_seq {
                    return Err(invalid(
                        Some(field_name),
                        "an index names _seq once, after another field, in a plain index; only id and fields can come after it".into(),
                    ));
                }
                after_seq = true;
                continue;
            }
            match collection.fields.get(field_name) {
                None => return Err(invalid(Some(field_name), "an index names a field that does not exist".into())),
                Some(Field { field_type: FieldType::Json, .. }) => {
                    return Err(invalid(Some(field_name), "an index cannot hold a json field".into()));
                }
                Some(Field { field_type: FieldType::Yjs(_), .. }) => {
                    return Err(invalid(Some(field_name), "an index cannot hold a yjs field".into()));
                }
                Some(_) if !seen.insert(field_name.as_str()) => {
                    return Err(invalid(Some(field_name), "an index names the field more than once".into()));
                }
                // The server writes the text of each document edit: a `conflict` would refuse an edit because some
                // other document holds the same text, and the user would learn that.
                Some(Field { derived: true, .. }) if index.unique => {
                    return Err(invalid(Some(field_name), "a unique index cannot hold a derived field (a plain index can)".into()));
                }
                // A user who cannot read the field could write a guessed value and learn from `conflict`
                // that some row holds it.
                Some(Field { read: Some(_), .. }) if index.unique => {
                    return Err(invalid(
                        Some(field_name),
                        format!(
                            "the unique index on ({}) holds the field \"{field_name}\", which has a read rule; a unique index cannot hold one (a plain index can)",
                            index.fields.join(", ")
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    for (rule_name, rule) in collection.rules.named() {
        rule.check(&collection.fields).map_err(|e| invalid(None, format!("rule \"{rule_name}\": {e}")))?;
        // A package schema never names the built-in `audit`, so this refuses the node in each package schema too.
        if rule.holds_audit_target() && !(rule_name == "read" && is_audit(name)) {
            return Err(invalid(None, format!("rule \"{rule_name}\": {AUDIT_TARGET_PLACE}")));
        }
    }
    for (field_name, field) in &collection.fields {
        for (kind, rule) in [("read", &field.read), ("write", &field.write)] {
            if let Some(rule) = rule {
                rule.check(&collection.fields, true)
                    .map_err(|e| invalid(Some(field_name), format!("rule \"{field_name}.{kind}\": {e}")))?;
                // A field rule that reads a hidden value would leak a predicate on it: through the key's
                // presence (a read rule) or through the answer to a write (a write rule).
                if let Some(named) =
                    rule.row_fields().into_iter().find(|named| collection.fields.get(*named).is_some_and(|f| f.read.is_some()))
                {
                    return Err(invalid(
                        Some(field_name),
                        format!(
                            "rule \"{field_name}.{kind}\" names the field \"{named}\", which has a read rule; a field rule can name only id, fields without a read rule, and the user"
                        ),
                    ));
                }
            }
        }
    }
    if let Some(search) = &collection.search {
        search.check(&collection.fields).map_err(|(field, message)| invalid(field.as_deref(), message))?;
    }
    Ok(())
}

/// The checks of each `exists` of the collection's row rules against the collections that `only` accepts.
fn check_exists_targets(
    collections: &BTreeMap<CollectionName, Collection>,
    name: &CollectionName,
    collection: &Collection,
    only: impl Fn(&CollectionName) -> bool,
) -> Result<(), SchemaError> {
    for (rule_name, rule) in collection.rules.named() {
        rule.check_targets(name, |target| collections.get(target).map(|c| &c.fields), &only).map_err(|message| SchemaError::Invalid {
            collection: name.to_string(),
            field: None,
            message: format!("rule \"{rule_name}\": {message}"),
        })?;
    }
    Ok(())
}

impl Schema {
    /// Reads the compiled schema of `package` and checks each of its collections. A relation target is a
    /// short name: a collection of this package when the package declares it, else a core collection.
    /// Whether the target exists is checked by `validate`, on the merged schema.
    ///
    /// The collection of an `exists` is a short name, a collection of this package that must be in this
    /// compiled schema (it is checked here), or `ferrobase/<name>`, a built-in collection that `validate` checks. In
    /// the built-in schema a short name is a built-in collection.
    ///
    /// # Errors
    ///
    /// Text that is not a compiled schema, an unknown `formatVersion`, a declared `id` field, a rule that
    /// does not parse, or a collection that the checks of `validate` refuse (other than its relation
    /// targets and the core collections of its `exists`).
    pub fn from_compiled(package: &PackageName, json: &str) -> Result<Schema, SchemaError> {
        Schema::from_compiled_with_peers(package, json, &Peers::default())
    }

    /// As [`Schema::from_compiled`], where a relation target and an `_exists` can name `<peer>/<collection>` of a
    /// required peer (ruling 13 of plan 4a-1). The schema keeps `peers` for `validate`.
    ///
    /// # Errors
    /// Those of `from_compiled`, `ForeignCollection` and `OptionalPeerReference`.
    pub fn from_compiled_with_peers(package: &PackageName, json: &str, peers: &Peers) -> Result<Schema, SchemaError> {
        // The version first, so that a schema of another format gets the version message, not an error of its shape.
        let version: VersionProbe = ferrobase_json::from_str(json).map_err(SchemaError::Parse)?;
        match version.format_version {
            Some(version) if version.as_u64() == Some(FORMAT_VERSION) => {}
            other => {
                return Err(SchemaError::FormatVersion {
                    package: package.to_string(),
                    found: other.map_or_else(|| "null".into(), |version| version.to_string()),
                });
            }
        }
        // From the text, not from a `serde_json::Value`: the rules keep a duplicate key (see `CompiledRules`).
        let compiled: CompiledSchema = ferrobase_json::from_str(json).map_err(SchemaError::Parse)?;
        let compiled_collections = compiled.collections.unique("collection").map_err(|message| SchemaError::Invalid {
            collection: package.to_string(),
            field: None,
            message,
        })?;
        let local: BTreeSet<String> = compiled_collections.keys().cloned().collect();
        let references = References { package, peers, refusal: RefCell::new(None) };
        let resolve = |text: &str| -> Result<CollectionName, String> {
            let named =
                if text.contains('/') { references.address(text) } else { CollectionName::new(package, text).map_err(|e| e.to_string()) };
            named.map_err(|e| format!("\"_exists\" names the collection {}: {e}", shown_key(text)))
        };
        let mut collections = BTreeMap::new();
        let mut offboard = BTreeSet::new();
        let mut drain = BTreeSet::new();
        for (short, CompiledCollection { fields: compiled_fields, indexes, rules, search }) in compiled_collections {
            let name = CollectionName::new(package, &short).map_err(|source| SchemaError::Name {
                collection: if package.is_builtin() { short.clone() } else { format!("{package}/{short}") },
                source,
            })?;
            let invalid =
                |field: &str, message: String| SchemaError::Invalid { collection: name.to_string(), field: Some(field.into()), message };
            let compiled_fields = compiled_fields.unique("field").map_err(|message| SchemaError::Invalid {
                collection: name.to_string(),
                field: None,
                message,
            })?;
            let mut fields = BTreeMap::new();
            for (field_name, mut field) in compiled_fields {
                if field_name == "id" {
                    return Err(invalid(&field_name, "id is implicit: every collection has it, and a schema cannot declare it".into()));
                }
                let option = field.offboard.take();
                let drains = field.drain.take() == Some(true);
                let field = compile_field(package, &references, &local, &field_name, field)
                    .map_err(|message| references.error(&name, || invalid(&field_name, message)))?;
                if drains {
                    if !matches!(field.field_type, FieldType::Relation { on_delete: OnDelete::SetNull, .. }) {
                        return Err(invalid(&field_name, DRAIN_ONLY.into()));
                    }
                    drain.insert((name.clone(), field_name.clone()));
                }
                // After `compile_field`: only the resolved target tells a core `users` from a local collection of that name.
                if let Some(option) = option {
                    check_offboard(&field, &option).map_err(|message| SchemaError::OffboardField {
                        collection: name.to_string(),
                        field: field_name.clone(),
                        message,
                    })?;
                    offboard.insert((name.clone(), field_name.clone()));
                }
                fields.insert(field_name, field);
            }
            fields.insert("id".into(), id_field());
            let row_rule = |rule_name: &str, json: Option<Json>| {
                json.map(|json| {
                    parse_row_rule(&json, &resolve).map_err(|message| {
                        references.error(&name, || SchemaError::Invalid {
                            collection: name.to_string(),
                            field: None,
                            message: format!("rule \"{rule_name}\": {message}"),
                        })
                    })
                })
                .transpose()
            };
            let rules = Rules {
                read: row_rule("read", rules.read)?,
                create: row_rule("create", rules.create)?,
                update: row_rule("update", rules.update)?,
                delete: row_rule("delete", rules.delete)?,
            };
            let search = search
                .map(|CompiledSearch { fields, analyzer, prefix_index }| {
                    let analyzer = Analyzer::parse(&analyzer).ok_or_else(|| SchemaError::Invalid {
                        collection: name.to_string(),
                        field: None,
                        message: format!("unknown analyzer {}; use words, english or trigram", shown_key(&analyzer)),
                    })?;
                    Ok(SearchIndex { fields, analyzer, prefix_index })
                })
                .transpose()?;
            let collection = Collection { fields, indexes, rules, search };
            check_collection(&name, &collection)?;
            collections.insert(name, collection);
        }
        // An exists on a collection of this package must name one of this compiled schema.
        for (name, collection) in &collections {
            check_exists_targets(&collections, name, collection, |target| target.package() == name.package())?;
        }
        Ok(Schema {
            collections,
            peers: BTreeMap::from([(package.clone(), peers.clone())]),
            app_user_fields: BTreeSet::new(),
            offboard,
            drain,
            audit: AuditSet::default(),
        })
    }

    /// The relations that a delete of a row of `target` drains: each field with `onDelete: 'setNull'` and
    /// `drain: true` that points to `target`, or to a collection that the delete reaches through `cascade` relations.
    /// The paths are in the order of the child collections and their fields at each level, a level before the
    /// levels below it. A cascade chain that comes back to a collection of the chain ends there: the rows below that
    /// point are left to the delete itself.
    #[must_use]
    pub fn drains(&self, target: &CollectionName) -> Vec<DrainPath> {
        let mut paths = Vec::new();
        if !self.drain.is_empty() {
            self.drains_below(target, &mut vec![target.clone()], &mut Vec::new(), &mut paths);
        }
        paths
    }

    /// Adds the drain paths of the level `current` and of the levels below it; `chain` holds the collections from
    /// the target to `current`, and `via` the relations between them.
    fn drains_below(
        &self,
        current: &CollectionName,
        chain: &mut Vec<CollectionName>,
        via: &mut Vec<(CollectionName, String)>,
        paths: &mut Vec<DrainPath>,
    ) {
        let mut cascades = Vec::new();
        for (child, collection) in &self.collections {
            for (name, field) in &collection.fields {
                match &field.field_type {
                    FieldType::Relation { target, on_delete: OnDelete::SetNull }
                        if target == current && self.drain.contains(&(child.clone(), name.clone())) =>
                    {
                        paths.push(DrainPath { child: child.clone(), field: name.clone(), via: via.clone() });
                    }
                    FieldType::Relation { target, on_delete: OnDelete::Cascade } if target == current && !chain.contains(child) => {
                        cascades.push((child.clone(), name.clone()));
                    }
                    _ => {}
                }
            }
        }
        for (child, field) in cascades {
            chain.push(child.clone());
            via.push((child.clone(), field));
            self.drains_below(&child, chain, via, paths);
            via.pop();
            chain.pop();
        }
    }

    /// The fields with `offboard: 'reassign'`, in package, table, field order (the built-in package first).
    pub fn offboard_fields(&self) -> impl Iterator<Item = (&CollectionName, &str)> {
        self.offboard.iter().map(|(collection, field)| (collection, field.as_str()))
    }

    /// The extra fields of `users` that the app's `users.ts` declares; empty when the app has none.
    #[must_use]
    pub fn app_user_fields(&self) -> &BTreeSet<String> {
        &self.app_user_fields
    }

    /// Records the extra fields of `users` (see [`crate::merge_user_fields`]); the loader of the app calls it after the
    /// merge of `users.ts`.
    pub fn set_app_user_fields(&mut self, fields: BTreeSet<String>) {
        self.app_user_fields = fields;
    }

    /// The collections that the audit log records.
    #[must_use]
    pub fn audit(&self) -> &AuditSet {
        &self.audit
    }

    /// Records the collections that the audit log records; the loader of the app calls it after the merge. A merge keeps
    /// the set of this schema.
    pub fn set_audit(&mut self, audit: AuditSet) {
        self.audit = audit;
    }

    /// Checks every collection, the table names, each relation and each `exists`. Names go into SQL text, so a schema must pass this
    /// before use, and again after a change. Run it on the merged schema: a relation target or the
    /// collection of an `exists` can be a core collection.
    ///
    /// # Errors
    ///
    /// The first collection with a bad name, field, index or rule; two collections with one table name;
    /// a relation to a collection that does not exist or that belongs to another package; or an `exists`
    /// on a collection that does not exist, that belongs to another package, or that lacks a field of a pair.
    pub fn validate(&mut self) -> Result<(), SchemaError> {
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
                if let Some(refusal) = self.peer_refusal(name, target) {
                    return Err(refusal);
                }
                // An `expand` would reach `audit` through it, and the read rule of `audit` reads the registered
                // collections (design 4.4).
                if is_audit(target) {
                    return Err(invalid(format!(
                        "a relation cannot target the built-in collection {AUDIT_COLLECTION}: only the core reads and writes it"
                    )));
                }
                if !self.collections.contains_key(target) {
                    return Err(invalid(format!("the relation target \"{target}\" does not exist")));
                }
            }
            for (rule_name, rule) in collection.rules.named() {
                if let Some(refusal) = rule.dependencies().iter().find_map(|target| self.peer_refusal(name, target)) {
                    return Err(refusal);
                }
                // The compile of `_auditTarget` puts the read rule of each registered collection in the rule of `audit`:
                // a rule that reads `audit` would make it recurse (design 4.4).
                if rule.dependencies().iter().any(is_audit) {
                    return Err(SchemaError::Invalid {
                        collection: name.to_string(),
                        field: None,
                        message: format!(
                            "rule \"{rule_name}\": an \"_exists\" or a \"_through\" cannot name the built-in collection {AUDIT_COLLECTION}"
                        ),
                    });
                }
            }
            check_exists_targets(&self.collections, name, collection, |_| true)?;
        }
        Ok(())
    }

    /// The refusal of a reference from `from` to `target`, or `None` when it is allowed: `target` is a core collection,
    /// a collection of the package of `from`, or a collection of a required peer of that package.
    fn peer_refusal(&self, from: &CollectionName, target: &CollectionName) -> Option<SchemaError> {
        let owner = target.package().filter(|owner| from.package() != Some(*owner))?;
        let peers = from.package().and_then(|package| self.peers.get(package));
        let optional = peers.is_some_and(|peers| peers.optional.contains(owner));
        if !optional && peers.is_some_and(|peers| peers.required.contains(owner)) {
            return None;
        }
        let package = from.package().map_or_else(|| PackageName::builtin().to_string(), ToString::to_string);
        let (collection, target, owner) = (from.to_string(), target.to_string(), owner.to_string());
        Some(if optional {
            SchemaError::OptionalPeerReference { package, collection, target, owner }
        } else {
            SchemaError::ForeignCollection { package, collection, target, owner }
        })
    }

    /// The collections whose read rule names `collection` in an `exists`, sorted. A change to a row of
    /// `collection` can change which of their rows a user may read. It reads the rules on each call, so
    /// it is right also for a schema that was not validated or that changed after `validate`; the cost
    /// is one pass over the read rules.
    #[must_use]
    pub fn dependents_of(&self, collection: &CollectionName) -> Vec<CollectionName> {
        self.collections
            .iter()
            .filter(|(_, definition)| definition.rules.read.as_ref().is_some_and(|rule| self.rule_dependencies(rule).contains(collection)))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The collections whose update rule names `collection` in an `exists`, sorted. A change to a row of `collection`
    /// can change which of their rows a user may edit: a Yjs room checks the edit right of its connections again
    /// (plan 2d-3 Task 12). As `dependents_of`, it reads the rules on each call.
    #[must_use]
    pub fn update_dependents_of(&self, collection: &CollectionName) -> Vec<CollectionName> {
        self.collections
            .iter()
            .filter(|(_, definition)| {
                definition.rules.update.as_ref().is_some_and(|rule| self.rule_dependencies(rule).contains(collection))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The collections that the read rule of `collection` reads: those of its `exists` nodes, and for an `_auditTarget`
    /// those of [`Schema::audit_scope`] for each registered collection. Empty for a pure rule or an unknown collection.
    #[must_use]
    pub fn read_dependencies(&self, collection: &CollectionName) -> BTreeSet<CollectionName> {
        self.collections.get(collection).and_then(|c| c.rules.read.as_ref()).map_or_default(|rule| self.rule_dependencies(rule))
    }

    fn rule_dependencies(&self, rule: &RowRule) -> BTreeSet<CollectionName> {
        let mut dependencies = rule.dependencies();
        if rule.holds_audit_target() {
            dependencies.extend(Schema::users());
            for (collection, _) in self.audit.iter() {
                dependencies.extend(self.audit_scope_of(collection));
            }
        }
        dependencies
    }

    /// The collections whose change can change which `audit` rows of the collection with the address `target` a user
    /// reads: `users` (the superuser branch), and for a registered collection its own table, the table of its parent and
    /// the tables that their read rules read. For an address that is not registered (or not an address): `users` only.
    #[must_use]
    pub fn audit_scope(&self, target: &str) -> BTreeSet<CollectionName> {
        let mut scope: BTreeSet<CollectionName> = Schema::users().into_iter().collect();
        if let Ok(collection) = CollectionName::parse(target) {
            scope.extend(self.audit_scope_of(&collection));
        }
        scope
    }

    /// For a registered `collection`: itself, the target of its parent field, and the tables of the read rules of both
    /// (the tables of their `exists` nodes). Empty when it is not registered.
    fn audit_scope_of(&self, collection: &CollectionName) -> BTreeSet<CollectionName> {
        let Some(entry) = self.audit.get(collection) else { return BTreeSet::new() };
        let found = self.collections.get(collection);
        let parent = entry.parent.as_ref().and_then(|parent| match found.and_then(|c| c.fields.get(parent)).map(|f| &f.field_type) {
            Some(FieldType::Relation { target, .. }) => Some(target.clone()),
            _ => None,
        });
        let mut scope = BTreeSet::new();
        for name in std::iter::once(collection.clone()).chain(parent) {
            if let Some(rule) = self.collections.get(&name).and_then(|c| c.rules.read.as_ref()) {
                scope.extend(rule.dependencies());
            }
            scope.insert(name);
        }
        scope
    }

    /// The built-in collection `users`, which the superuser branch of `_auditTarget` reads.
    fn users() -> Option<CollectionName> {
        CollectionName::new(&PackageName::builtin(), "users").ok()
    }

    /// True when the read rule of `collection` has an `exists`: a dependent collection.
    #[must_use]
    pub fn is_dependent(&self, collection: &CollectionName) -> bool {
        self.collections.get(collection).and_then(|c| c.rules.read.as_ref()).is_some_and(|rule| rule.pure().is_none())
    }

    /// The expand plan of `paths` for subscriptions on `root` (spec section 6.2): the nodes in
    /// breadth-first order, with prefixes added and repeats merged. It reads the schema and the paths
    /// only, so a refusal is the same for every user.
    ///
    /// # Errors
    ///
    /// `ExpandError` for a list or a path that the rules of section 6.2 refuse.
    pub fn expand_plan(&self, root: &CollectionName, paths: &[String]) -> Result<ExpandPlan, ExpandError> {
        crate::expand::plan(self, root, paths)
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
        if let Some(package) = other.peers.keys().find(|package| self.peers.contains_key(*package)) {
            return Err(SchemaError::DuplicatePackage(package.to_string()));
        }
        self.collections.extend(other.collections);
        self.peers.extend(other.peers);
        self.offboard.extend(other.offboard);
        self.drain.extend(other.drain);
        Ok(())
    }
}
