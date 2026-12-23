//! The SQL of a row rule, also of one with `exists`: for a query over the collection's table, and for one
//! candidate row whose fields are bound values.
//!
//! A pair is null-safe: a null matches a null (`IS`), and a null does not match a value. A pair does not
//! mean the same as `Expr::Eq`, which is unknown for a null: `_exists` is never unknown, so `_not` of it is
//! true when no row matches, and a pair with a null that stopped matching would let `_not` allow more
//! (spec 3.3). For two values that are not null a pair is `Expr::Eq`: values of different kinds are never
//! equal, an int equals a real of the same value, a bool is the number 0 or 1, and text compares by bytes. An
//! integer literal against a real column is its nearest double (ties to even), as in `Expr::Eq`.
//!
//! A condition part of the tree is 1, 0 or NULL (unknown); an exists part is 1 or 0. A pair has one of
//! three forms:
//!
//! - Plain, `(o."f" COLLATE BINARY IS <operand>)`, when the operand has the column's storage class or is
//!   null: a row column of the same class (the tables are `STRICT`, so a column holds only its class or
//!   NULL), or a bound value of that class. `IS` is null-safe and, with one class on both sides, no
//!   affinity conversion takes place. SQLite can use an index of the other table for it. The explicit
//!   `COLLATE BINARY` keeps text compared by bytes also on a column declared with another collation
//!   (the migration check refuses one, but the rule does not depend on it), and it does not stop the
//!   index: SQLite skips a `COLLATE` when it matches an index on a column.
//! - False, `(0)`, when the operand is a bound non-null value of another kind: it can never be equal.
//! - Guarded (`expr::pair_equal_sql`) in every other case: a real literal or a row field against an integer
//!   column, an integer row field against a real column (a numeric comparison across classes), and a row
//!   column of another class (both can be null).
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    expr::{Columns, Expr, MAX_NODES, Sql, is_nan, nearest_double, pair_equal_sql},
    names::{CollectionName, RowId},
    rule::{Exists, MAX_EXISTS, MAX_PAIRS, Operand, ROW_ALIAS, RowRule, RuleTree, ThroughOperand, UserValue, cannot_be_null},
    scalar::{Row, Scalar, User},
    schema::{Collection, Field, FieldType, Schema},
};

/// The SQL of a rule that is not valid: false.
fn fails_closed() -> (String, Vec<Scalar>) {
    ("(0)".to_string(), vec![])
}

impl RowRule {
    /// SQL for a query over the table of `collection`, the rule's own collection: a condition that is 1, 0 or NULL (unknown;
    /// only 1 is true), and the values to bind, in the order of the `?` marks. The query must name the table with the alias
    /// [`ROW_ALIAS`] (`SELECT ... FROM "<table>" AS r WHERE <condition>`), so that an `exists` on the same
    /// table can tell the row from the rows that it scans.
    ///
    /// Each `exists` is `(EXISTS (SELECT 1 FROM "<other table>" AS o<N> WHERE <pair> AND ...))`, with
    /// `N` from 0 in tree order. An `exists` with a join step adds `JOIN "<join table>" AS o<N+1> ON <pairs with
    /// _other>`, and its other pairs go in the `WHERE`; each pair of the step is null-safe as a pair of `_on`. The other
    /// collection's read rule is not applied, nor the join collection's. The user's id and role and every literal are
    /// bound values.
    ///
    /// The tables must be `STRICT`, as the migrations make them: a pair whose two sides have one storage
    /// class compiles to a plain `IS` (see the module documentation).
    ///
    /// A rule that `Schema::validate` would refuse fails closed and gives `(0)`: a `collection` that the
    /// schema lacks, a condition that `Expr::check` refuses for its shape or size, too many nodes or
    /// `exists`, an `exists` with no pair or too many, or a pair with a field (of either collection) that
    /// the schema lacks or that is a `json` field; for a join step, a join collection that the schema lacks or that is
    /// `collection`, no pair or too many, no pair with `_other`, or a field of a pair that the schema lacks or that is a
    /// `json` field.
    #[must_use]
    pub fn to_sql(&self, schema: &Schema, collection: &CollectionName, user: &User) -> (String, Vec<Scalar>) {
        self.sql(schema, collection, user, &Columns::Alias(ROW_ALIAS), None)
    }

    /// SQL for one candidate row, which is not in the table or whose stored version does not count:
    /// the condition of `to_sql`, where each field of the row is a bound value from `row` and not a
    /// column. Run it as `SELECT <condition>`; it is 1, 0 or NULL (unknown; only 1 is true). A key that `row` lacks, and `Value::Null`,
    /// bind null; a bool binds as the integer 0 or 1 that a stored bool is. So for a rule whose `exists`
    /// read other tables, the answer is the answer of `to_sql` for the row once it is stored. An `exists`
    /// on the rule's own table reads the table as it is: it does not see the candidate.
    ///
    /// With `exclude`, an `exists` whose collection is `collection` itself leaves out the row with that
    /// id: its subquery gets `AND o<N>."id" IS NOT ?`, bound to the id. The two checks of an update pass
    /// the id of the row being updated, so that "no other row has my room and hour" asks about the
    /// other rows and not about the stored version of this one. A create check (the row is not stored
    /// yet) and a delete check (the row counts itself, as in a read) pass `None`.
    ///
    /// A `json` value in a field that the rule reads cannot be bound as an operand (a rule cannot
    /// compare a json field): the rule then fails closed and gives `(0)`. It fails closed as `to_sql` does, too.
    #[must_use]
    pub fn to_candidate_sql(
        &self,
        schema: &Schema,
        collection: &CollectionName,
        user: &User,
        row: &Row,
        exclude: Option<&RowId>,
    ) -> (String, Vec<Scalar>) {
        let mut values = BTreeMap::new();
        for name in self.row_fields() {
            let value = match row.get(name) {
                None => Scalar::Null,
                Some(value) => match Scalar::try_from(value) {
                    Ok(scalar) => scalar,
                    Err(_) => return fails_closed(),
                },
            };
            values.insert(name.to_string(), value);
        }
        self.sql(schema, collection, user, &Columns::Bound(&values), exclude)
    }

    /// The fields of the row that the rule reads: in its pure conditions and in its pairs.
    fn row_fields(&self) -> BTreeSet<&str> {
        match self {
            RowRule::Pure(expr) => expr.row_fields(),
            RowRule::WithExists(tree) => {
                let mut names: BTreeSet<&str> = tree.conditions().into_iter().flat_map(Expr::row_fields).collect();
                for exists in tree.exists_nodes() {
                    names.extend(exists.operands().filter_map(|operand| match operand {
                        Operand::Field(name) => Some(name.as_str()),
                        Operand::User(_) | Operand::Value(_) => None,
                    }));
                }
                names
            }
        }
    }

    fn sql(
        &self,
        schema: &Schema,
        collection: &CollectionName,
        user: &User,
        columns: &Columns<'_>,
        exclude: Option<&RowId>,
    ) -> (String, Vec<Scalar>) {
        let Some(own) = schema.collections.get(collection) else { return fails_closed() };
        let sql = match self {
            RowRule::Pure(expr) if expr.check_shape().is_ok() => expr.condition_sql(Some(user), columns),
            RowRule::WithExists(tree) if compiles(tree, schema, own, collection) => {
                let context = Context { schema, own, own_name: collection, user, columns, exclude, prefix: "" };
                tree_sql(tree, &context, &mut 0)
            }
            RowRule::Pure(_) | RowRule::WithExists(_) => return fails_closed(),
        };
        (sql.text, sql.params)
    }
}

/// A field that a pair can compare: it exists and is not a `json` field.
fn comparable(fields: &std::collections::BTreeMap<String, Field>, name: &str) -> bool {
    fields.get(name).is_some_and(|field| field.field_type != FieldType::Json)
}

/// True when the tree has the shape that `RowRule::check` and `check_targets` accept against `schema`,
/// for the collection `own` (named `own_name`).
pub(crate) fn compiles(tree: &RuleTree, schema: &Schema, own: &Collection, own_name: &CollectionName) -> bool {
    let nodes = tree.exists_nodes();
    let operand_ok = |operand: &Operand| {
        !matches!(operand, Operand::Field(field) if !comparable(&own.fields, field))
            && !matches!(operand, Operand::Value(value) if is_nan(value))
    };
    tree.node_count() <= MAX_NODES
        && tree.exists_count() <= MAX_EXISTS
        && tree.conditions().into_iter().all(|condition| condition.check_shape().is_ok())
        && nodes.into_iter().all(|exists| {
            let Some(other) = schema.collections.get(&exists.collection) else { return false };
            let step_ok = exists.through.as_ref().is_none_or(|through| {
                let Some(join) = schema.collections.get(&through.collection) else { return false };
                through.collection != *own_name
                    && (1..=MAX_PAIRS).contains(&through.pairs.len())
                    && through.pairs.iter().any(|(_, operand)| matches!(operand, ThroughOperand::Other(_)))
                    && through.pairs.iter().all(|(name, operand)| {
                        comparable(&join.fields, name)
                            && match operand {
                                ThroughOperand::Other(field) => {
                                    comparable(&other.fields, field)
                                        && (cannot_be_null(&join.fields, name) || cannot_be_null(&other.fields, field))
                                }
                                ThroughOperand::Operand(operand) => operand_ok(operand),
                            }
                    })
            });
            (1..=MAX_PAIRS).contains(&exists.pairs.len())
                && exists.pairs.iter().all(|(name, operand)| comparable(&other.fields, name) && operand_ok(operand))
                && step_ok
        })
}

/// What one rule's SQL is generated for.
pub(crate) struct Context<'a> {
    pub(crate) schema: &'a Schema,
    /// The rule's own collection.
    pub(crate) own: &'a Collection,
    /// The name of the rule's own collection.
    pub(crate) own_name: &'a CollectionName,
    pub(crate) user: &'a User,
    /// Where a field of the rule's row is read.
    pub(crate) columns: &'a Columns<'a>,
    /// The id of a row that an `exists` on the rule's own collection leaves out (`to_candidate_sql`).
    pub(crate) exclude: Option<&'a RowId>,
    /// The schema before each table name of an `exists`: empty, or `main.` for the fragment of a read as a user
    /// (`read_fragment`), where a name of the statement must not take the place of a table.
    pub(crate) prefix: &'static str,
}

/// SQLite's storage class of a value in a `STRICT` table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Integer,
    Real,
    Text,
}

/// The class of a column of this type. `None` for `json`, which a pair cannot compare.
fn column_class(field_type: &FieldType) -> Option<Class> {
    match field_type {
        FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } | FieldType::File(_) => Some(Class::Text),
        FieldType::Int | FieldType::Date | FieldType::Bool => Some(Class::Integer),
        FieldType::Real => Some(Class::Real),
        FieldType::Json => None,
    }
}

/// What is known of the operand side of a pair, for the choice of its form.
enum Side {
    /// A bound null.
    Null,
    /// A bound value of this class (a bool binds as an integer).
    Value(Class),
    /// A column of the row, of this class; it may also hold null.
    Column(Class),
    /// Nothing that the plain form can rely on.
    Unknown,
}

fn value_side(value: &Scalar) -> Side {
    match value {
        Scalar::Null => Side::Null,
        Scalar::Bool(_) | Scalar::Int(_) => Side::Value(Class::Integer),
        Scalar::Real(_) => Side::Value(Class::Real),
        Scalar::Text(_) => Side::Value(Class::Text),
    }
}

fn side(operand: &Operand, context: &Context<'_>) -> Side {
    match (operand, context.columns) {
        (Operand::Field(name), Columns::Bound(values)) => values.get(name).map_or(Side::Null, value_side),
        (Operand::Field(name), Columns::Alias(_) | Columns::Bare) => {
            context.own.fields.get(name).and_then(|field| column_class(&field.field_type)).map_or(Side::Unknown, Side::Column)
        }
        // The user's id and role are text.
        (Operand::User(_), _) => Side::Value(Class::Text),
        (Operand::Value(value), _) => value_side(value),
    }
}

/// The operand of a pair as an `Expr` operand, so that it gets the SQL of an `eq` operand.
fn operand_expr(operand: &Operand) -> Expr {
    match operand {
        Operand::Field(name) => Expr::Field(name.clone()),
        Operand::User(UserValue::Id) => Expr::User("id".into()),
        Operand::User(UserValue::Role) => Expr::User("role".into()),
        Operand::Value(value) => Expr::Value(value.clone()),
    }
}

/// One pair, in the form of the module documentation. `other` is the column of the other table and
/// `class` its class. As in `eq`, an integer literal against a real column is its nearest double, so that it
/// gets the plain form.
fn pair_sql(other: &Sql, class: Option<Class>, operand: &Operand, context: &Context<'_>) -> Sql {
    let nearest;
    let operand = match (class, operand) {
        (Some(Class::Real), Operand::Value(Scalar::Int(int))) => {
            nearest = Operand::Value(Scalar::Real(nearest_double(*int)));
            &nearest
        }
        _ => operand,
    };
    let value = operand_expr(operand).operand_sql(Some(context.user), context.columns);
    let numeric = |a: Class, b: Class| matches!((a, b), (Class::Integer, Class::Real) | (Class::Real, Class::Integer));
    match (class, side(operand, context)) {
        (Some(_), Side::Null) => plain(other, &value),
        (Some(column), Side::Value(found) | Side::Column(found)) if column == found => plain(other, &value),
        (Some(column), Side::Value(found)) if !numeric(column, found) => Sql::new("(0)", vec![]),
        _ => pair_equal_sql(other, &value),
    }
}

fn plain(other: &Sql, value: &Sql) -> Sql {
    Sql::new(format!("({} COLLATE BINARY IS {})", other.text, value.text), [other.params.clone(), value.params.clone()].concat())
}

/// The class of the column `name` of `collection`; `None` when the schema lacks it or it is a `json` field.
pub(crate) fn class_of(schema: &Schema, collection: &CollectionName, name: &str) -> Option<Class> {
    schema.collections.get(collection).and_then(|collection| collection.fields.get(name)).and_then(|field| column_class(&field.field_type))
}

/// A pair of two columns, a column of the join table and a column of the `exists` table: plain `IS` when the two have
/// one class, else guarded. Both are null-safe.
fn columns_pair_sql(join: &Sql, join_class: Option<Class>, other: &Sql, other_class: Option<Class>) -> Sql {
    match (join_class, other_class) {
        (Some(a), Some(b)) if a == b => plain(join, other),
        _ => pair_equal_sql(join, other),
    }
}

/// The parts of SQL glued with `glue`, and their values in the same order.
fn joined(parts: Vec<Sql>, glue: &str) -> Sql {
    let text = parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(glue);
    Sql::new(text, parts.into_iter().flat_map(|part| part.params).collect())
}

/// The parts of the SQL of an `exists`: the alias of its table, the `FROM` text (the table and the join step) with the
/// values of the join, and its other pairs joined by `AND` (empty text for none), with their values.
pub(crate) struct ExistsParts {
    /// The alias of the `exists` table, `o<N>`.
    #[cfg_attr(
        not(feature = "test-support"),
        expect(dead_code, reason = "no reader outside the test entries until the assembly of a read")
    )]
    pub(crate) alias: String,
    /// `<prefix>"<table>" AS o<N>`, with ` JOIN <prefix>"<join table>" AS o<N+1> ON <pairs with _other>` for a join step.
    pub(crate) from: Sql,
    /// The pairs of `_on` (without the pair `skip`) and the other pairs of the step, joined by ` AND `.
    pub(crate) condition: Sql,
}

/// `(EXISTS (SELECT 1 FROM "<table>" AS o<N> WHERE <pair> AND ...))`. With a join step:
/// `(EXISTS (SELECT 1 FROM "<table>" AS o<N> JOIN "<join table>" AS o<N+1> ON <pairs with _other> WHERE <pairs of _on>
/// AND <other pairs of the step>))`. `next` is the number of the next alias.
pub(crate) fn exists_sql(exists: &Exists, context: &Context<'_>, next: &mut usize) -> Sql {
    let parts = exists_parts(exists, context, next, None);
    let text = format!("(EXISTS (SELECT 1 FROM {} WHERE {}))", parts.from.text, parts.condition.text);
    Sql::new(text, [parts.from.params, parts.condition.params].concat())
}

/// The parts of [`exists_sql`]; the pair of `_on` at the index `skip` is left out of the condition (the column form of
/// `read_fragment` reads that pair's column instead).
pub(crate) fn exists_parts(exists: &Exists, context: &Context<'_>, next: &mut usize, skip: Option<usize>) -> ExistsParts {
    let alias = format!("o{next}");
    *next += 1;
    let other = Columns::Alias(&alias);
    let mut pairs: Vec<Sql> = exists
        .pairs
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != skip)
        .map(|(_, (name, operand))| pair_sql(&other.field(name), class_of(context.schema, &exists.collection, name), operand, context))
        .collect();
    if let Some(id) = context.exclude.filter(|_| exists.collection == *context.own_name) {
        let column = other.field("id");
        pairs.push(Sql::new(format!("{} IS NOT ?", column.text), [column.params, vec![Scalar::Text(id.to_string())]].concat()));
    }
    let mut join_text = String::new();
    let mut join_params = Vec::new();
    if let Some(through) = &exists.through {
        let join_alias = format!("o{next}");
        *next += 1;
        let join = Columns::Alias(&join_alias);
        let mut on = Vec::new();
        for (name, operand) in &through.pairs {
            let column = join.field(name);
            let class = class_of(context.schema, &through.collection, name);
            match operand {
                ThroughOperand::Other(field) => {
                    on.push(columns_pair_sql(&column, class, &other.field(field), class_of(context.schema, &exists.collection, field)));
                }
                ThroughOperand::Operand(operand) => pairs.push(pair_sql(&column, class, operand, context)),
            }
        }
        let on = joined(on, " AND ");
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        join_text = format!(" JOIN {}\"{}\" AS {join_alias} ON {}", context.prefix, through.collection.table(), on.text);
        join_params = on.params;
    }
    let condition = joined(pairs, " AND ");
    // The table name comes from a validated schema name, so it is safe as a quoted identifier.
    let from = format!("{}\"{}\" AS {alias}{join_text}", context.prefix, exists.collection.table());
    ExistsParts { alias, from: Sql::new(from, join_params), condition }
}

fn tree_sql(tree: &RuleTree, context: &Context<'_>, next: &mut usize) -> Sql {
    let mut list = |items: &[RuleTree], glue: &str| {
        let parts: Vec<Sql> = items.iter().map(|item| tree_sql(item, context, next)).collect();
        let text = parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(glue);
        Sql::new(format!("({text})"), parts.into_iter().flat_map(|part| part.params).collect())
    };
    match tree {
        RuleTree::Condition(expr) => expr.condition_sql(Some(context.user), context.columns),
        RuleTree::Exists(exists) => exists_sql(exists, context, next),
        RuleTree::And(items) if items.is_empty() => Sql::new("(1)", vec![]),
        RuleTree::Or(items) if items.is_empty() => Sql::new("(0)", vec![]),
        RuleTree::And(items) => list(items, " AND "),
        RuleTree::Or(items) => list(items, " OR "),
        RuleTree::Not(inner) => {
            let inner = tree_sql(inner, context, next);
            Sql::new(format!("(NOT {})", inner.text), inner.params)
        }
    }
}
