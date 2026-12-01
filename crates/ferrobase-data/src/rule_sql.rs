//! The SQL of a row rule, also of one with `exists`: for a query over the collection's table, and for one
//! candidate row whose fields are bound values.
//!
//! A pair of an `exists` is the SQL of `eq` (`expr::equal_sql`): the column of the other table is one
//! operand, and a field of the row, a user value or a literal is the other. So a pair has the semantics
//! of `Expr::Eq`: null equals null, values of different kinds are never equal, an int equals a real of
//! the same value, a bool is the number 0 or 1, and text compares by bytes.
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    expr::{Columns, Expr, MAX_NODES, Sql, equal_sql},
    rule::{Exists, MAX_EXISTS, MAX_PAIRS, Operand, ROW_ALIAS, RowRule, RuleTree, UserValue},
    scalar::{Row, Scalar, User},
    schema::{FieldType, Schema},
};

/// The SQL of a rule that is not valid: false.
fn fails_closed() -> (String, Vec<Scalar>) {
    ("(0)".to_string(), vec![])
}

impl RowRule {
    /// SQL for a query over the collection's table: a condition that is 0 or 1, never NULL, and the
    /// values to bind, in the order of the `?` marks. The query must name the table with the alias
    /// [`ROW_ALIAS`] (`SELECT ... FROM "<table>" AS r WHERE <condition>`), so that an `exists` on the same
    /// table can tell the row from the rows that it scans.
    ///
    /// Each `exists` is `(EXISTS (SELECT 1 FROM "<other table>" AS o<N> WHERE <pair> AND ...))`, with
    /// `N` from 0 in tree order. The other collection's read rule is not applied. The user's id and role
    /// and every literal are bound values.
    ///
    /// A rule that `Schema::validate` would refuse fails closed and gives `(0)`: a condition that
    /// `Expr::check` refuses for its shape or size, too many nodes or `exists`, an `exists` with no pair
    /// or too many, or one whose collection or field the schema lacks or whose field is a `json` field.
    #[must_use]
    pub fn to_sql(&self, schema: &Schema, user: &User) -> (String, Vec<Scalar>) {
        self.sql(schema, user, &Columns::Alias(ROW_ALIAS))
    }

    /// SQL for one candidate row, which is not in the table or whose stored version does not count:
    /// the condition of `to_sql`, where each field of the row is a bound value from `row` and not a
    /// column. Run it as `SELECT <condition>`; it is 0 or 1. A key that `row` lacks, and `Value::Null`,
    /// bind null; a bool binds as the integer 0 or 1 that a stored bool is. So for a rule whose `exists`
    /// read other tables, the answer is the answer of `to_sql` for the row once it is stored. An `exists`
    /// on the rule's own table reads the table as it is: it does not see the candidate.
    ///
    /// A `json` value in a field that the rule reads cannot be bound as an operand (a rule cannot
    /// compare a json field): the rule then fails closed and gives `(0)`. It fails closed as `to_sql` does, too.
    #[must_use]
    pub fn to_candidate_sql(&self, schema: &Schema, user: &User, row: &Row) -> (String, Vec<Scalar>) {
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
        self.sql(schema, user, &Columns::Bound(&values))
    }

    /// The fields of the row that the rule reads: in its pure conditions and in its pairs.
    fn row_fields(&self) -> BTreeSet<&str> {
        match self {
            RowRule::Pure(expr) => expr.row_fields(),
            RowRule::WithExists(tree) => {
                let mut names: BTreeSet<&str> = tree.conditions().into_iter().flat_map(Expr::row_fields).collect();
                for exists in tree.exists_nodes() {
                    names.extend(exists.pairs.iter().filter_map(|(_, operand)| match operand {
                        Operand::Field(name) => Some(name.as_str()),
                        Operand::User(_) | Operand::Value(_) => None,
                    }));
                }
                names
            }
        }
    }

    fn sql(&self, schema: &Schema, user: &User, columns: &Columns<'_>) -> (String, Vec<Scalar>) {
        let sql = match self {
            RowRule::Pure(expr) if expr.check_shape().is_ok() => expr.condition_sql(user, columns),
            RowRule::WithExists(tree) if compiles(tree, schema) => tree_sql(tree, user, columns, &mut 0),
            RowRule::Pure(_) | RowRule::WithExists(_) => return fails_closed(),
        };
        (sql.text, sql.params)
    }
}

/// True when the tree has the shape that `RowRule::check` and `check_targets` accept against `schema`.
fn compiles(tree: &RuleTree, schema: &Schema) -> bool {
    let nodes = tree.exists_nodes();
    tree.node_count() <= MAX_NODES
        && nodes.len() <= MAX_EXISTS
        && tree.conditions().into_iter().all(|condition| condition.check_shape().is_ok())
        && nodes.into_iter().all(|exists| {
            let Some(other) = schema.collections.get(&exists.collection) else { return false };
            (1..=MAX_PAIRS).contains(&exists.pairs.len())
                && exists.pairs.iter().all(|(name, _)| other.fields.get(name).is_some_and(|field| field.field_type != FieldType::Json))
        })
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

/// `(EXISTS (SELECT 1 FROM "<table>" AS o<N> WHERE <pair> AND ...))`. `next` is the number of the next alias.
fn exists_sql(exists: &Exists, user: &User, columns: &Columns<'_>, next: &mut usize) -> Sql {
    let alias = format!("o{next}");
    *next += 1;
    let other = Columns::Alias(&alias);
    let pairs: Vec<Sql> = exists
        .pairs
        .iter()
        .map(|(name, operand)| equal_sql(&other.field(name), &operand_expr(operand).operand_sql(user, columns)))
        .collect();
    let condition = pairs.iter().map(|pair| pair.text.as_str()).collect::<Vec<_>>().join(" AND ");
    // The table name comes from a validated schema name, so it is safe as a quoted identifier.
    let text = format!("(EXISTS (SELECT 1 FROM \"{}\" AS {alias} WHERE {condition}))", exists.collection.table());
    Sql::new(text, pairs.into_iter().flat_map(|pair| pair.params).collect())
}

fn tree_sql(tree: &RuleTree, user: &User, columns: &Columns<'_>, next: &mut usize) -> Sql {
    let mut list = |items: &[RuleTree], glue: &str| {
        let parts: Vec<Sql> = items.iter().map(|item| tree_sql(item, user, columns, next)).collect();
        let text = parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(glue);
        Sql::new(format!("({text})"), parts.into_iter().flat_map(|part| part.params).collect())
    };
    match tree {
        RuleTree::Condition(expr) => expr.condition_sql(user, columns),
        RuleTree::Exists(exists) => exists_sql(exists, user, columns, next),
        RuleTree::And(items) if items.is_empty() => Sql::new("(1)", vec![]),
        RuleTree::Or(items) if items.is_empty() => Sql::new("(0)", vec![]),
        RuleTree::And(items) => list(items, " AND "),
        RuleTree::Or(items) => list(items, " OR "),
        RuleTree::Not(inner) => {
            let inner = tree_sql(inner, user, columns, next);
            Sql::new(format!("(NOT {})", inner.text), inner.params)
        }
    }
}
