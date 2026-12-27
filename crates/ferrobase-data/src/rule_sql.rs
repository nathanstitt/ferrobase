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
    audit::{AUDIT_EVENT_OP, AuditReaders, is_audit},
    expr::{Columns, Expr, MAX_NODES, Sql, is_nan, nearest_double, pair_equal_sql},
    names::{CollectionName, PackageName, RowId},
    rule::{Exists, MAX_EXISTS, MAX_PAIRS, Operand, ROW_ALIAS, RowRule, RuleTree, ThroughOperand, UserValue, cannot_be_null},
    scalar::{Row, Scalar, SessionKindValue, User},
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
                if tree.holds_audit_target() {
                    names.extend(AUDIT_ROW_FIELDS);
                }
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
        match self.compiled(schema, collection, user, columns, exclude, &mut 0, "") {
            Some(sql) => (sql.text, sql.params),
            None => fails_closed(),
        }
    }

    /// The condition of the rule of `collection` on the row of `columns`, inside a larger rule: its `exists` aliases are
    /// numbered from `next`, which it moves past them, so that they never meet the aliases of the rule around it, and its
    /// tables take the schema `prefix` of the rule around it. `None` when the rule does not compile (the caller fails
    /// closed). The branches of `_auditTarget` use it.
    pub(crate) fn sql_on(
        &self,
        schema: &Schema,
        collection: &CollectionName,
        user: &User,
        columns: &Columns<'_>,
        next: &mut usize,
        prefix: &'static str,
    ) -> Option<Sql> {
        self.compiled(schema, collection, user, columns, None, next, prefix)
    }

    #[expect(clippy::too_many_arguments, reason = "each argument is one input of the rule; a struct would only rename them")]
    fn compiled(
        &self,
        schema: &Schema,
        collection: &CollectionName,
        user: &User,
        columns: &Columns<'_>,
        exclude: Option<&RowId>,
        next: &mut usize,
        prefix: &'static str,
    ) -> Option<Sql> {
        let own = schema.collections.get(collection)?;
        match self {
            RowRule::Pure(expr) if expr.check_shape().is_ok() => Some(expr.condition_sql(Some(user), columns)),
            RowRule::WithExists(tree) if compiles(tree, schema, own, collection) => {
                let context = Context { schema, own, own_name: collection, user, columns, exclude, prefix };
                Some(tree_sql(tree, &context, next))
            }
            RowRule::Pure(_) | RowRule::WithExists(_) => None,
        }
    }
}

/// A field that a pair can compare: it exists and is not a `json` field.
fn comparable(fields: &std::collections::BTreeMap<String, Field>, name: &str) -> bool {
    fields.get(name).is_some_and(|field| field.field_type != FieldType::Json)
}

/// The fields of the audit row that `_auditTarget` reads.
const AUDIT_ROW_FIELDS: [&str; 3] = ["collection", "record", "parent"];

/// True when the tree has the shape that `RowRule::check` and `check_targets` accept against `schema`,
/// for the collection `own` (named `own_name`). An `_auditTarget` compiles only in a rule of the built-in `audit`, with the
/// fields that it reads (the schema check allows it only in its read rule).
pub(crate) fn compiles(tree: &RuleTree, schema: &Schema, own: &Collection, own_name: &CollectionName) -> bool {
    if tree.holds_audit_target() && !(is_audit(own_name) && AUDIT_ROW_FIELDS.iter().all(|field| comparable(&own.fields, field))) {
        return false;
    }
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
        FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_) => Some(Class::Text),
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
    pub(crate) alias: String,
    /// `<prefix>"<table>" AS o<N>`, with ` JOIN <prefix>"<join table>" AS o<N+1> ON <pairs with _other>` for a join step.
    pub(crate) from: Sql,
    /// The pairs of `_on` (without the pairs `skip`) and the other pairs of the step, joined by ` AND `.
    pub(crate) condition: Sql,
}

/// `(EXISTS (SELECT 1 FROM "<table>" AS o<N> WHERE <pair> AND ...))`. With a join step:
/// `(EXISTS (SELECT 1 FROM "<table>" AS o<N> JOIN "<join table>" AS o<N+1> ON <pairs with _other> WHERE <pairs of _on>
/// AND <other pairs of the step>))`. `next` is the number of the next alias.
pub(crate) fn exists_sql(exists: &Exists, context: &Context<'_>, next: &mut usize) -> Sql {
    let parts = exists_parts(exists, context, next, &[]);
    let text = format!("(EXISTS (SELECT 1 FROM {} WHERE {}))", parts.from.text, parts.condition.text);
    Sql::new(text, [parts.from.params, parts.condition.params].concat())
}

/// The parts of [`exists_sql`]; the pairs of `_on` at the indexes `skip` are left out of the condition (the tuple form
/// of `read_fragment` reads those pairs' columns instead).
pub(crate) fn exists_parts(exists: &Exists, context: &Context<'_>, next: &mut usize, skip: &[usize]) -> ExistsParts {
    let alias = format!("o{next}");
    *next += 1;
    let other = Columns::Alias(&alias);
    let mut pairs: Vec<Sql> = exists
        .pairs
        .iter()
        .enumerate()
        .filter(|(index, _)| !skip.contains(index))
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
        RuleTree::AuditTarget => audit_target_sql(context, next),
    }
}

/// The SQL of `_auditTarget` (design of the audit log, section 5.1): the `OR` of these branches, from the audit set of the
/// schema, in address order.
///
/// - The superuser: `((? IN (?, ?, ?)) AND (EXISTS (SELECT 1 FROM "users" AS o<N> WHERE o<N>."id" IS ? AND
///   o<N>."superuser" IS ?)))`: the session kind may read the audit log ([`audit_session_sql`]), and the `exists` node of
///   `users` with `id = _user.id` and `superuser = true`.
/// - For each registered collection `c` with the read rule `R`:
///   `(<collection> IS ? AND EXISTS (SELECT 1 FROM "<c>" AS t WHERE t."id" IS <record> AND <R on t>))`.
/// - For each registered `c` with a parent field into `p`, whose read rule is `P`: `(<collection> IS ? AND NOT EXISTS
///   (SELECT 1 FROM "<c>" AS t WHERE t."id" IS <record>) AND EXISTS (SELECT 1 FROM "<p>" AS t WHERE t."id" IS <parent>
///   AND <P on t>))`.
/// - For each registered `c` with `readers: managers`, when the set has manager roles ([`crate::AuditSet::managers`], the roles
///   that `is_manager` of auth accepts): `(<collection> IS ? AND (? IN (SELECT value FROM json_each(?))))`, with the role
///   of the user and the JSON list of the roles bound. It reads no record, so it covers a deleted record with no parent.
///   An empty list gives no such branch.
/// - When the set has manager roles: `((<op> COLLATE BINARY IS ?) AND (<collection> IS NULL) AND (? IN (SELECT value FROM
///   json_each(?))))`, with `event`, the role and the list bound: each manager reads each event of a package that names no
///   collection. An empty list gives no such branch.
/// - Each manager branch also has the session term `(? IN (?, ?, ?))` ([`audit_session_sql`]): an API token of a manager
///   or of a superuser reads no row through these branches, as the read API refuses it. It still reads the rows that a
///   record branch or a parent branch gives it.
///
/// The record branch and the parent branch also have `(<op> COLLATE BINARY IS NOT ?)` with `event` bound
/// ([`not_event`]): the readers of a record do not read an event that names it. The superuser branch and the manager
/// branch read events too.
///
/// The address of `c` is a bound value. Each table name comes from a validated collection name, as in `exists_sql`, and
/// takes the schema prefix of the context (`main.` in a read as a user, `read_fragment`). The rules on `t` take their `exists` aliases from the same counter as the rest of the rule, so no alias appears twice. The
/// branches fail closed: a collection that the schema lacks, or whose rule does not compile (its record branch and its
/// parent branch both go: only a superuser reads its rows), and a parent whose collection or rule does not compile, give
/// no branch. A collection with no read rule has none either. The rule of a collection other than `audit` never
/// compiles here (`compiles`), so no rule reads itself. These exits remove only the record and parent branches: for a
/// `managers` collection, each manager also reads its rows when its record rule does not compile, or when it has no
/// read rule, because the manager branch reads no rule of the collection.
pub(crate) fn audit_target_sql(context: &Context<'_>, next: &mut usize) -> Sql {
    let mut branches = Vec::new();
    if let Some(superuser) = superuser_sql(context, next) {
        branches.push(joined(vec![audit_session_sql(context.user), superuser], " AND ").wrapped());
    }
    let managers = manager_list(context.schema.audit().managers());
    // An event of a package with no collection: each manager reads it. An event of a `managers` collection is read through
    // the manager branch of its collection below; an event of a `rule` collection passes no record or parent branch
    // (`not_event`), so only a superuser reads it.
    if let Some(list) = &managers {
        branches.push(
            joined(vec![only_event(context.columns), no_collection(context.columns), manager_sql(context.user, list)], " AND ").wrapped(),
        );
    }
    for (collection, entry) in context.schema.audit().iter() {
        // A package registers only its own collections, so `audit` is never in the set; if it were, its branch would
        // compile this rule again without end. It gives no branch.
        if is_audit(collection) {
            continue;
        }
        // The address is a bound value, never text of the statement.
        let same = || plain(&context.columns.field("collection"), &Sql::new("?", vec![Scalar::Text(collection.to_string())]));
        // The manager branch needs no record and no parent: it covers the rows of a deleted record too. A collection that
        // the schema lacks gives none.
        if let (AuditReaders::Managers, Some(list)) = (entry.readers, &managers)
            && context.schema.collections.contains_key(collection)
        {
            branches.push(joined(vec![same(), manager_sql(context.user, list)], " AND ").wrapped());
        }
        let Some(own) = target_sql(context, collection, "record", next) else { continue };
        branches.push(joined(vec![same(), not_event(context.columns), own], " AND ").wrapped());
        let Some(parent) = &entry.parent else { continue };
        let target =
            context.schema.collections.get(collection).and_then(|c| c.fields.get(parent)).and_then(|field| match &field.field_type {
                FieldType::Relation { target, .. } => Some(target),
                _ => None,
            });
        // The audit row keeps the value of the parent field in its column `parent`.
        let Some(parent_rule) = target.filter(|target| !is_audit(target)).and_then(|target| target_sql(context, target, "parent", next))
        else {
            continue;
        };
        let record = context.columns.field("record");
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let gone = Sql::new(
            format!(
                "(NOT EXISTS (SELECT 1 FROM {}\"{}\" AS {TARGET_ALIAS} WHERE {TARGET_ALIAS}.\"id\" COLLATE BINARY IS {}))",
                context.prefix,
                collection.table(),
                record.text
            ),
            record.params,
        );
        branches.push(joined(vec![same(), not_event(context.columns), gone, parent_rule], " AND ").wrapped());
    }
    if branches.is_empty() {
        return Sql::new("(0)", vec![]);
    }
    joined(branches, " OR ").wrapped()
}

/// `(<op> COLLATE BINARY IS NOT ?)` with `event` bound: the row is a record row, not an event. An event of a package
/// can name a record, but the record's readers do not read it; only a superuser and a manager branch do.
fn not_event(columns: &Columns<'_>) -> Sql {
    let op = columns.field("op");
    Sql::new(format!("({} COLLATE BINARY IS NOT ?)", op.text), [op.params, vec![Scalar::Text(AUDIT_EVENT_OP.to_string())]].concat())
}

/// `(<op> COLLATE BINARY IS ?)` with `event` bound: the row is an event of a package.
fn only_event(columns: &Columns<'_>) -> Sql {
    let op = columns.field("op");
    Sql::new(format!("({} COLLATE BINARY IS ?)", op.text), [op.params, vec![Scalar::Text(AUDIT_EVENT_OP.to_string())]].concat())
}

/// `(<collection> IS NULL)`: the event names no collection.
fn no_collection(columns: &Columns<'_>) -> Sql {
    let collection = columns.field("collection");
    Sql::new(format!("({} IS NULL)", collection.text), collection.params)
}

/// The roles of a manager as one JSON list for a bound `json_each`; `None` for no role (no manager branch).
fn manager_list(managers: &[String]) -> Option<String> {
    if managers.is_empty() {
        return None;
    }
    serde_json::to_string(managers).ok()
}

/// `(? IN (SELECT value FROM json_each(?))) AND (? IN (?, ?, ?))`: the role of the user (`_user.role`, bound as in each
/// rule) is in `list`, the bound JSON list of the roles of a manager, and the session may read the audit log
/// ([`audit_session_sql`]).
fn manager_sql(user: &User, list: &str) -> Sql {
    let role = Sql::new("(? IN (SELECT value FROM json_each(?)))", vec![Scalar::Text(user.role.clone()), Scalar::Text(list.to_string())]);
    joined(vec![role, audit_session_sql(user)], " AND ")
}

// The text of `audit_session_sql` has one `?` for each kind of the list.
const _: () = assert!(SessionKindValue::AUDIT_READERS.len() == 3);

/// `(? IN (?, ?, ?))`: the session kind of the user (`_session.kind`, bound as a `_session` rule binds it) is one of
/// [`SessionKindValue::AUDIT_READERS`], each bound. The read API refuses each other kind (an API token) with the same
/// list, so the manager and superuser branches give a token no row that `auditLog` refuses it.
fn audit_session_sql(user: &User) -> Sql {
    let kinds = SessionKindValue::AUDIT_READERS.iter().map(|kind| Scalar::Text(kind.as_str().to_string()));
    Sql::new("(? IN (?, ?, ?))", std::iter::once(Scalar::Text(user.session.kind.as_str().to_string())).chain(kinds).collect())
}

/// The branch of a superuser: the `exists` node on `users` with `id = _user.id` and `superuser = true`; `None` when the
/// schema has no such collection or field.
fn superuser_sql(context: &Context<'_>, next: &mut usize) -> Option<Sql> {
    let users = CollectionName::new(&PackageName::builtin(), "users").ok()?;
    let found = context.schema.collections.get(&users)?;
    if !comparable(&found.fields, "superuser") || !comparable(&found.fields, "id") {
        return None;
    }
    let pairs = vec![("id".to_string(), Operand::User(UserValue::Id)), ("superuser".to_string(), Operand::Value(Scalar::Bool(true)))];
    Some(exists_sql(&Exists { collection: users, pairs, through: None }, context, next))
}

/// `EXISTS (SELECT 1 FROM "<collection>" AS t WHERE t."id" IS <the field key of the audit row> AND <the read rule of
/// collection on t>)`; `None` when the schema lacks the collection, it has no read rule, or the rule does not compile.
fn target_sql(context: &Context<'_>, collection: &CollectionName, key: &str, next: &mut usize) -> Option<Sql> {
    let found = context.schema.collections.get(collection)?;
    let rule = found.rules.read.as_ref()?;
    let target = Columns::Alias(TARGET_ALIAS);
    let condition = rule.sql_on(context.schema, collection, context.user, &target, next, context.prefix)?;
    let key = context.columns.field(key);
    let id = plain(&target.field("id"), &key);
    let inner = joined(vec![id, condition], " AND ");
    // The table name comes from a validated schema name, so it is safe as a quoted identifier.
    Some(Sql::new(
        format!("(EXISTS (SELECT 1 FROM {}\"{}\" AS {TARGET_ALIAS} WHERE {}))", context.prefix, collection.table(), inner.text),
        inner.params,
    ))
}

/// The alias of the row of a registered collection (or of its parent) in a branch of `_auditTarget`. Each branch is its
/// own subquery, so one alias serves all; the `exists` aliases inside are `o<N>`, and the audit row is [`ROW_ALIAS`].
const TARGET_ALIAS: &str = "t";

impl Sql {
    /// The text in parentheses.
    fn wrapped(self) -> Sql {
        Sql::new(format!("({})", self.text), self.params)
    }
}
