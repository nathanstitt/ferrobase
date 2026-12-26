//! The fragment of a collection for a read as a user (design 4 of plan user-sql-read): a parenthesized `SELECT` of the
//! collection's table that holds the user's read rule and the field rules, so that a statement of server code reads
//! exactly the rows and the values that the rule path (`Database::condition`, `Collection::project`) gives.
//!
//! ```sql
//! (SELECT r."id" AS "id", r."f1" AS "f1", CASE WHEN <field rule> THEN r."f2" END AS "f2", …
//!  FROM main."<table>" AS r WHERE <read rule>)
//! ```
//!
//! The columns of a fragment are `id` and the fields of the collection; it has no `_version` and no `_seq` column.
//!
//! A barrier is `LIMIT -1` at the end of a fragment ([`BARRIER`]). SQLite then does not flatten the fragment and pushes
//! no outer term into it, so an outer expression does not run on a row that the rule hides. A fragment has a barrier in
//! two cases: its rule keeps a correlated subquery after the fold (an `exists` of the correlated form, `_auditTarget`),
//! or the text of the statement can raise an error (`read_scan::ScanFacts::can_raise`) and the folded rule is not true.
//! Without the barrier, an error of an outer term on a hidden row would tell that the row exists.
//!
//! A statement that cannot raise has no barrier on its other fragments, so that its filters are pushed down and keep the
//! index plans (`read_plans`). Its terms can then run on a hidden row, but no term of it can raise, so the row changes
//! nothing that the caller sees. A statement that can raise keeps an index with a seek ([`fragment_where`]): a filter
//! inside the barrier. A timing difference is not covered.
//!
//! The rule parts are the SQL of the rule compiler (`rule_sql.rs`, `Expr::condition_sql`), with two changes, both
//! answered on the connection of the read (one snapshot) and kept in the [`FragmentCache`] of that read only:
//!
//! - (i) A part that reads no row is answered one time: a pure condition by `Expr` evaluation (three-valued), an
//!   `exists` with no row operand by one `SELECT EXISTS(…)`. The part becomes `(1)`, `(0)` or `(NULL)`, and `AND`,
//!   `OR` and `NOT` are simplified by SQLite's three-valued rules only (ruling 23): unknown is never folded to false,
//!   which `NOT` would turn into true.
//! - (ii) An `exists` whose row operands are all fields, each against a field of the same storage class (text or
//!   integer), becomes one filter on those columns: the distinct grant tuples are read one time (`SELECT DISTINCT
//!   o0."g" COLLATE BINARY …`). For one field the part is `(+r."f" COLLATE BINARY IN (?N, …))`. For two or more it is
//!   an `OR` of `+r."f" COLLATE BINARY IS ?N` terms joined by `AND`, one for each tuple; above
//!   [`MAX_LISTED_VALUES`] tuples it is a row value `IN` of the tuples of one JSON value. The unary `+` keeps each
//!   term out of the choice of the index; `COLLATE BINARY` compares by bytes, as the pairs of the rule path do.
//!
//! The text holds only validated schema names (quoted) and numbered parameters `?N`; every value is bound.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
};

use rusqlite::{Connection, params_from_iter, types::Value as SqliteValue};

use crate::{
    database::{QueryError, storage},
    expr::{Columns, Expr, Folded, Sql, Truth},
    names::CollectionName,
    raw_sql::SqlValue,
    rule::{Exists, Operand, ROW_ALIAS, RowRule, RuleTree, cannot_be_null},
    rule_sql::{Class, Context, audit_target_sql, class_of, compiles, exists_parts, exists_sql},
    scalar::{Scalar, User},
    schema::Schema,
};

/// The barrier of a fragment (the module text says which fragments have one). SQLite codes the terms of one loop in no
/// promised order: a term that an index covers first, a term with a subquery last. So in a flattened fragment (or one
/// with the outer terms pushed down) an outer term can run on a row before the rule hides it. SQLite does not flatten a
/// subquery with a `LIMIT` into an outer query with a `WHERE`, a join, an aggregate, `DISTINCT` or a `LIMIT`, and it
/// pushes no outer term into it. `LIMIT -1` has no row limit. A test keeps this true for the bundled SQLite
/// (`the_barrier_is_still_a_barrier_on_the_bundled_sqlite`).
const BARRIER: &str = " LIMIT -1";

/// The most grant tuples (for one row field, values) that the tuple form lists as parameters; above it, one JSON value
/// read with `json_each`.
pub(crate) const MAX_LISTED_VALUES: usize = 64;

/// A bound value as a key: two values with one key bind the same SQLite value (a bool binds as the integer 0 or 1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ValueKey {
    Null,
    Int(i64),
    /// The bits of the real.
    Real(u64),
    Text(String),
}

impl ValueKey {
    fn of(value: &SqlValue) -> ValueKey {
        match value {
            SqlValue::Null => ValueKey::Null,
            SqlValue::Bool(flag) => ValueKey::Int(i64::from(*flag)),
            SqlValue::Int(int) => ValueKey::Int(*int),
            SqlValue::Real(real) => ValueKey::Real(real.to_bits()),
            SqlValue::Text(text) => ValueKey::Text(text.clone()),
        }
    }

    fn of_scalar(value: &Scalar) -> ValueKey {
        match value {
            Scalar::Null => ValueKey::Null,
            Scalar::Bool(flag) => ValueKey::Int(i64::from(*flag)),
            Scalar::Int(int) => ValueKey::Int(*int),
            Scalar::Real(real) => ValueKey::Real(real.to_bits()),
            Scalar::Text(text) => ValueKey::Text(text.clone()),
        }
    }
}

fn sql_value(value: Scalar) -> SqlValue {
    match value {
        Scalar::Null => SqlValue::Null,
        Scalar::Bool(flag) => SqlValue::Bool(flag),
        Scalar::Int(int) => SqlValue::Int(int),
        Scalar::Real(real) => SqlValue::Real(real),
        Scalar::Text(text) => SqlValue::Text(text),
    }
}

/// The values of one statement, numbered from 1: one number for each distinct value, so a collection used many times
/// binds its values (the user id, a grant list) one time.
#[derive(Debug, Default)]
pub(crate) struct Params {
    values: Vec<SqlValue>,
    index: HashMap<ValueKey, usize>,
}

impl Params {
    /// The number of `value`: the number it has, or the next one.
    pub(crate) fn number(&mut self, value: SqlValue) -> usize {
        let key = ValueKey::of(&value);
        if let Some(number) = self.index.get(&key) {
            return *number;
        }
        self.values.push(value);
        let number = self.values.len();
        self.index.insert(key, number);
        number
    }

    /// The values, in the order of their numbers (`?1` first).
    pub(crate) fn values(&self) -> &[SqlValue] {
        &self.values
    }
}

/// The key of a statement that the fragment runs on the reader (a grant read, a folded `exists`): its text and its
/// values. The cache belongs to one read, so to one user: the text and the values name the answer.
pub(crate) type ReadKey = (String, Vec<ValueKey>);
/// The key of a grant read.
pub(crate) type GrantKey = ReadKey;
/// The key of a folded `exists`.
pub(crate) type ExistsKey = ReadKey;

/// What the fragments of ONE read have answered: the fragment of each collection, each grant list and each folded
/// `exists`. It belongs to one read (one user, one snapshot); it is never shared across reads, users or readers.
#[derive(Debug, Default)]
pub(crate) struct FragmentCache {
    by_collection: BTreeMap<CollectionName, Fragment>,
    grants: BTreeMap<GrantKey, Vec<Vec<Scalar>>>,
    folded_exists: BTreeMap<ExistsKey, bool>,
    /// The statements that the fragments ran on the reader (grant reads and folded `exists`).
    pub(crate) reads: usize,
}

/// The fragment of a collection: its text (numbers of a [`Params`]), the tables that the text names, and the
/// collections that it reads (the collection and each collection that its read rule reads).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fragment {
    pub(crate) sql: String,
    pub(crate) tables: BTreeSet<String>,
    pub(crate) collections: BTreeSet<CollectionName>,
}

/// The state of ONE read as a user: the user, the numbered values of its statement, and the cache of its fragments. The
/// three are kept together, so a cached fragment text is never used with other values or for another user.
#[derive(Debug)]
pub(crate) struct ReadScope {
    user: User,
    params: Params,
    cache: FragmentCache,
    /// The text of the statement can raise an error: each fragment with a rule gets a barrier.
    barrier: bool,
}

impl ReadScope {
    /// The scope of a new read of `user`: no value, an empty cache and no barrier.
    pub(crate) fn new(user: User) -> ReadScope {
        ReadScope { user, params: Params::default(), cache: FragmentCache::default(), barrier: false }
    }

    /// The number of `value` among the values of the statement (see [`Params::number`]): a value of the statement shares
    /// the number of an equal value of a fragment.
    pub(crate) fn number(&mut self, value: SqlValue) -> usize {
        self.params.number(value)
    }

    /// Starts the values of the next statement of the read: no value, and no cached fragment text (its numbers are those
    /// of the statement before). The grant lists and the folded `exists` answers stay: they belong to the snapshot of
    /// the read, and the next fragments use them with no new statement on the reader. So each statement binds only its
    /// own values, and the limit of 32,766 values holds for each statement, not for the read. `barrier`: the text of
    /// the statement can raise an error.
    pub(crate) fn next_statement(&mut self, barrier: bool) {
        self.params = Params::default();
        self.cache.by_collection.clear();
        self.barrier = barrier;
    }

    /// The values of the read, in the order of their numbers (`?1` first).
    pub(crate) fn values(&self) -> &[SqlValue] {
        self.params.values()
    }

    /// The statements that the fragments of the read ran on the reader (grant reads and folded `exists`).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reads(&self) -> usize {
        self.cache.reads
    }
}

/// The fragment of `collection` for the user of `scope`, with its values numbered in the values of `scope`. The parts
/// that read no row and the grant lists are read on `conn`, in the snapshot of the read, and kept in the cache of
/// `scope`; a second use of a collection in the same read gives the same fragment.
///
/// # Errors
///
/// [`QueryError::UnknownCollection`]; a failed grant read or folded `exists` read (`storage`): the read fails, it never
/// runs without the rule.
pub(crate) fn fragment(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    scope: &mut ReadScope,
) -> Result<Fragment, QueryError> {
    if let Some(found) = scope.cache.by_collection.get(collection) {
        return Ok(found.clone());
    }
    let made = make(conn, schema, collection, None, scope)?;
    scope.cache.by_collection.insert(collection.clone(), made.clone());
    Ok(made)
}

/// [`fragment`] with the filter `seek` of the statement inside the barrier: `WHERE (<read rule>) AND (<seek>)`. The
/// seek has no `+`, so the index of the table serves it. The caller has checked `seek`: it names only fields of the
/// collection that have no field read rule. The text is not cached: each use has its own filter.
///
/// # Errors
///
/// As [`fragment`].
pub(crate) fn fragment_where(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    seek: &Expr,
    scope: &mut ReadScope,
) -> Result<Fragment, QueryError> {
    make(conn, schema, collection, Some(seek), scope)
}

fn make(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    seek: Option<&Expr>,
    scope: &mut ReadScope,
) -> Result<Fragment, QueryError> {
    let ReadScope { user, params, cache, barrier: raising } = scope;
    let own = schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))?;
    let columns = Columns::Alias(ROW_ALIAS);
    let context = Context { schema, own, own_name: collection, user, columns: &columns, exclude: None, prefix: "main." };
    let table = collection.table();
    let mut fold = Fold { conn, context, cache, tables: BTreeSet::from([table.clone()]), next: 0 };
    let mut select = Vec::with_capacity(own.fields.len());
    for (name, field) in &own.fields {
        let rule = field.read.as_ref().filter(|_| name != "id");
        // A validated schema name: safe as a quoted identifier.
        select.push(format!("{} AS \"{name}\"", fold.field(name, rule, params)?));
    }
    let rule = fold.row_rule(own.rules.read.as_ref())?;
    // After the fold: an `exists` that the fold dropped (`_or` with a true part) gives no barrier.
    let hides = !matches!(rule, Part::Known(Truth::True));
    let barrier = if matches!(rule, Part::Correlated(_)) || (*raising && hides) { BARRIER } else { "" };
    let mut condition = numbered(rule.into_sql(), params)?;
    if let Some(seek) = seek {
        let filter = numbered(seek.condition_sql(None, &columns), params)?;
        condition = format!("({condition}) AND ({filter})");
    }
    let sql = format!("(SELECT {} FROM main.\"{table}\" AS {ROW_ALIAS} WHERE {condition}{barrier})", select.join(", "));
    let mut collections = BTreeSet::from([collection.clone()]);
    collections.extend(schema.read_dependencies(collection));
    Ok(Fragment { sql, tables: fold.tables, collections })
}

/// A part of a rule after folding: its exact value, or SQL that reads the row, with a `?` for each of its values. The
/// marks are numbered only in the text that stays (`numbered`), so a part that the simplifier drops binds nothing.
enum Part {
    Known(Truth),
    /// SQL with no correlated subquery.
    Sql(Sql),
    /// SQL that holds a correlated subquery (an `exists` of the correlated form, `_auditTarget`).
    Correlated(Sql),
}

impl Part {
    fn into_sql(self) -> Sql {
        match self {
            Part::Known(truth) => Sql::new(known_text(truth), vec![]),
            Part::Sql(sql) | Part::Correlated(sql) => sql,
        }
    }

    fn not(self) -> Part {
        let negated = |sql: Sql| Sql::new(format!("(NOT {})", sql.text), sql.params);
        match self {
            Part::Known(truth) => Part::Known(truth.not()),
            Part::Sql(sql) => Part::Sql(negated(sql)),
            Part::Correlated(sql) => Part::Correlated(negated(sql)),
        }
    }
}

fn known_text(truth: Truth) -> &'static str {
    match truth {
        Truth::True => "(1)",
        Truth::False => "(0)",
        Truth::Unknown => "(NULL)",
    }
}

/// `AND` (when `and`) or `OR` of the parts by SQLite's rules: the absorbing value (0 for `AND`, 1 for `OR`) gives
/// itself; the neutral value is dropped; unknown stays as `(NULL)` beside the SQL parts, or is the value when no SQL part
/// is left; no part left gives the neutral value. The result is correlated when a kept part is.
fn combine(parts: Vec<Part>, and: bool) -> Part {
    let (absorbing, neutral, glue) = if and { (Truth::False, Truth::True, " AND ") } else { (Truth::True, Truth::False, " OR ") };
    let mut kept: Vec<Sql> = Vec::new();
    let mut unknown = false;
    let mut correlated = false;
    for part in parts {
        match part {
            Part::Known(truth) if truth == absorbing => return Part::Known(absorbing),
            Part::Known(Truth::Unknown) => unknown = true,
            Part::Known(_) => {}
            Part::Sql(sql) => kept.push(sql),
            Part::Correlated(sql) => {
                correlated = true;
                kept.push(sql);
            }
        }
    }
    if kept.is_empty() {
        return Part::Known(if unknown { Truth::Unknown } else { neutral });
    }
    if unknown {
        kept.push(Sql::new(known_text(Truth::Unknown), vec![]));
    }
    let sql = if kept.len() == 1 {
        kept.remove(0)
    } else {
        let text = kept.iter().map(|sql| sql.text.as_str()).collect::<Vec<_>>().join(glue);
        Sql::new(format!("({text})"), kept.into_iter().flat_map(|sql| sql.params).collect())
    };
    if correlated { Part::Correlated(sql) } else { Part::Sql(sql) }
}

/// The text of `sql` with each `?` replaced by its number in `params`. The text of the rule compiler holds a `?` only as
/// a parameter: its strings are fixed type names and its quoted names are validated schema names.
fn numbered(sql: Sql, params: &mut Params) -> Result<String, QueryError> {
    let mut out = String::with_capacity(sql.text.len() + 8);
    let mut values = sql.params.into_iter();
    let mut quote: Option<char> = None;
    for ch in sql.text.chars() {
        match quote {
            Some(open) => {
                out.push(ch);
                // A doubled quote closes and opens again: the same text.
                if ch == open {
                    quote = None;
                }
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                out.push(ch);
            }
            None if ch == '?' => {
                let value = values.next().ok_or_else(|| QueryError::Internal("a rule's SQL has more marks than values".into()))?;
                let _ = write!(out, "?{}", params.number(sql_value(value)));
            }
            None => out.push(ch),
        }
    }
    if values.next().is_some() {
        return Err(QueryError::Internal("a rule's SQL has more values than marks".into()));
    }
    Ok(out)
}

/// The folding of the rules of one fragment.
struct Fold<'a, 'c> {
    conn: &'c Connection,
    context: Context<'a>,
    cache: &'a mut FragmentCache,
    /// The tables that the fragment's text names.
    tables: BTreeSet<String>,
    /// The number of the next alias of a correlated `exists`.
    next: usize,
}

impl Fold<'_, '_> {
    /// The value of the field `name` under its read rule: the column when the rule folds to true (or there is none),
    /// `NULL` when it folds to false or unknown or does not compile, else `CASE WHEN <rule> THEN r."name" END`.
    fn field(&self, name: &str, rule: Option<&Expr>, params: &mut Params) -> Result<String, QueryError> {
        // A validated schema name: safe as a quoted identifier.
        let column = format!("{ROW_ALIAS}.\"{name}\"");
        let part = match rule {
            None => Part::Known(Truth::True),
            Some(rule) if rule.check_shape().is_ok() => self.expr(rule),
            Some(_) => Part::Known(Truth::False),
        };
        Ok(match part {
            Part::Known(Truth::True) => column,
            Part::Known(Truth::False | Truth::Unknown) => "NULL".to_string(),
            Part::Sql(condition) | Part::Correlated(condition) => {
                format!("CASE WHEN {} THEN {column} END", numbered(condition, params)?)
            }
        })
    }

    /// The read rule: `(0)` for none and for a rule that does not compile (fail closed, as `rule_sql`).
    fn row_rule(&mut self, rule: Option<&RowRule>) -> Result<Part, QueryError> {
        match rule {
            Some(RowRule::Pure(expr)) if expr.check_shape().is_ok() => Ok(self.expr(expr)),
            Some(RowRule::WithExists(tree)) if compiles(tree, self.context.schema, self.context.own, self.context.own_name) => {
                self.tree(tree)
            }
            None | Some(RowRule::Pure(_) | RowRule::WithExists(_)) => Ok(Part::Known(Truth::False)),
        }
    }

    /// A pure condition that passed `check_shape`.
    fn expr(&self, expr: &Expr) -> Part {
        match expr {
            Expr::And(items) => combine(items.iter().map(|item| self.expr(item)).collect(), true),
            Expr::Or(items) => combine(items.iter().map(|item| self.expr(item)).collect(), false),
            Expr::Not(inner) => self.expr(inner).not(),
            leaf => match leaf.fold_user(self.context.user) {
                Folded::Known(truth) => Part::Known(truth),
                Folded::Row => Part::Sql(leaf.condition_sql(Some(self.context.user), self.context.columns)),
            },
        }
    }

    fn tree(&mut self, tree: &RuleTree) -> Result<Part, QueryError> {
        Ok(match tree {
            RuleTree::Condition(expr) => self.expr(expr),
            RuleTree::Exists(exists) => self.exists(exists)?,
            RuleTree::And(items) => combine(items.iter().map(|item| self.tree(item)).collect::<Result<_, _>>()?, true),
            RuleTree::Or(items) => combine(items.iter().map(|item| self.tree(item)).collect::<Result<_, _>>()?, false),
            RuleTree::Not(inner) => self.tree(inner)?.not(),
            RuleTree::AuditTarget => self.audit_target(),
        })
    }

    /// The `_auditTarget` of the read rule of `audit` (`compiles` allows it nowhere else), as the rule compiler writes it.
    /// Its branches read `users` and each registered collection, its parent and the tables of their read rules: the
    /// collections of [`Schema::read_dependencies`].
    fn audit_target(&mut self) -> Part {
        let schema = self.context.schema;
        self.tables.extend(schema.read_dependencies(self.context.own_name).iter().map(CollectionName::table));
        Part::Correlated(audit_target_sql(&self.context, &mut self.next))
    }

    fn exists(&mut self, exists: &Exists) -> Result<Part, QueryError> {
        let row_operands = exists.operands().filter(|operand| matches!(operand, Operand::Field(_))).count();
        if row_operands == 0 {
            return self.folded_exists(exists);
        }
        let row: Vec<(usize, &str, &str)> = exists
            .pairs
            .iter()
            .enumerate()
            .filter_map(|(index, (other, operand))| match operand {
                Operand::Field(own) => Some((index, other.as_str(), own.as_str())),
                Operand::User(_) | Operand::Value(_) => None,
            })
            .collect();
        let one_class = row.iter().all(|(_, other, own)| {
            let own_class = class_of(self.context.schema, self.context.own_name, own);
            own_class == class_of(self.context.schema, &exists.collection, other) && matches!(own_class, Some(Class::Text | Class::Integer))
        });
        // A row operand of a join step is not in `row`: it keeps the correlated form.
        if row.len() == row_operands && one_class {
            return self.tuple_form(exists, &row);
        }
        let sql = exists_sql(exists, &self.context, &mut self.next);
        self.tables.insert(exists.collection.table());
        if let Some(through) = &exists.through {
            self.tables.insert(through.collection.table());
        }
        Ok(Part::Correlated(sql))
    }

    /// An `exists` with no row operand: one `SELECT EXISTS(…)` for the read.
    fn folded_exists(&mut self, exists: &Exists) -> Result<Part, QueryError> {
        let sql = exists_sql(exists, &self.context, &mut 0);
        let key = (sql.text.clone(), sql.params.iter().map(ValueKey::of_scalar).collect());
        let found = match self.cache.folded_exists.get(&key) {
            Some(found) => *found,
            None => {
                let found: i64 = self
                    .conn
                    .query_row(&format!("SELECT {}", sql.text), params_from_iter(sql.params.iter()), |row| row.get(0))
                    .map_err(storage)?;
                self.cache.reads += 1;
                self.cache.folded_exists.insert(key, found != 0);
                found != 0
            }
        };
        Ok(Part::Known(if found { Truth::True } else { Truth::False }))
    }

    /// The tuple form of an `exists` whose row operands are the pairs `row` (the index of the pair, the field `other`
    /// of the `exists` collection and the row field `own`, one storage class): the distinct tuples of the `other`
    /// fields among the rows that match the other pairs, read one time, as a filter on the `own` columns. The pairs
    /// are null-safe, so a null in a tuple matches a null field; the part is never unknown, as an `exists` is never
    /// unknown.
    fn tuple_form(&mut self, exists: &Exists, row: &[(usize, &str, &str)]) -> Result<Part, QueryError> {
        let tuples = self.grant(exists, row)?;
        if tuples.is_empty() {
            return Ok(Part::Known(Truth::False));
        }
        // Validated schema names: safe as quoted identifiers.
        let columns: Vec<(String, &str)> = row.iter().map(|&(_, _, own)| (format!("{ROW_ALIAS}.\"{own}\""), own)).collect();
        match columns.as_slice() {
            [(column, own)] => Ok(self.column_part(column, own, tuples.into_iter().flatten().collect())),
            _ if tuples.len() <= MAX_LISTED_VALUES => {
                // `IS` is null-safe: a null tuple needs no term of its own, and no term is unknown.
                let pairs: Vec<String> = columns.iter().map(|(column, _)| format!("+{column} COLLATE BINARY IS ?")).collect();
                let term = format!("({})", pairs.join(" AND "));
                let text = vec![term; tuples.len()].join(" OR ");
                Ok(Part::Sql(Sql::new(format!("({text})"), tuples.into_iter().flatten().collect())))
            }
            _ => Ok(Part::Sql(self.row_lists(&columns, tuples))),
        }
    }

    /// The part of the one row column `column` (the field `own`) against the grant `values`.
    fn column_part(&self, column: &str, own: &str, values: Vec<Scalar>) -> Part {
        let has_null = values.iter().any(|value| matches!(value, Scalar::Null));
        let listed: Vec<Scalar> = values.into_iter().filter(|value| !matches!(value, Scalar::Null)).collect();
        // `COLLATE BINARY`, as the pair of the rule path: a column declared with another collation still compares by
        // bytes.
        let list = match listed.len() {
            0 => None,
            count if count <= MAX_LISTED_VALUES => {
                Some(Sql::new(format!("+{column} COLLATE BINARY IN ({})", vec!["?"; count].join(", ")), listed))
            }
            _ => {
                let json: Vec<serde_json::Value> = listed.into_iter().map(json_of).collect();
                let list = Scalar::Text(serde_json::Value::Array(json).to_string());
                Some(Sql::new(format!("+{column} COLLATE BINARY IN (SELECT value FROM json_each(?))"), vec![list]))
            }
        };
        match (list, has_null) {
            (None, false) => Part::Known(Truth::False),
            (None, true) => Part::Sql(Sql::new(format!("({column} IS NULL)"), vec![])),
            (Some(list), true) => Part::Sql(Sql::new(format!("({} OR {column} IS NULL)", list.text), list.params)),
            (Some(list), false) if cannot_be_null(&self.context.own.fields, own) => {
                Part::Sql(Sql::new(format!("({})", list.text), list.params))
            }
            // A null field is not in the set: `IN` would be unknown, and `NOT` of it would not pass the row as the
            // correlated form does.
            (Some(list), false) => Part::Sql(Sql::new(format!("(({}) IS 1)", list.text), list.params)),
        }
    }

    /// The tuple form of two or more columns above [`MAX_LISTED_VALUES`] tuples: the tuples of one null pattern give
    /// one term, `IS NULL` for their null fields and one JSON list for the others.
    fn row_lists(&self, columns: &[(String, &str)], tuples: Vec<Vec<Scalar>>) -> Sql {
        let mut groups: BTreeMap<Vec<bool>, Vec<Vec<Scalar>>> = BTreeMap::new();
        for tuple in tuples {
            let nulls = tuple.iter().map(|value| matches!(value, Scalar::Null)).collect();
            groups.entry(nulls).or_default().push(tuple);
        }
        let mut terms = Vec::with_capacity(groups.len());
        let mut params = Vec::new();
        for (nulls, group) in groups {
            let mut parts: Vec<String> = Vec::new();
            let mut listed = Vec::new();
            for ((column, own), null) in columns.iter().zip(&nulls) {
                if *null {
                    parts.push(format!("{column} IS NULL"));
                } else {
                    listed.push((column, *own));
                }
            }
            if !listed.is_empty() {
                // A list of one column is a list of values, not of rows.
                let rows: Vec<serde_json::Value> = group
                    .into_iter()
                    .map(|tuple| {
                        let mut values: Vec<serde_json::Value> =
                            tuple.into_iter().filter(|value| !matches!(value, Scalar::Null)).map(json_of).collect();
                        match values.len() {
                            1 => values.remove(0),
                            _ => serde_json::Value::Array(values),
                        }
                    })
                    .collect();
                params.push(Scalar::Text(serde_json::Value::Array(rows).to_string()));
                let term = match listed.as_slice() {
                    [(column, _)] => format!("+{column} COLLATE BINARY IN (SELECT value FROM json_each(?))"),
                    _ => {
                        let left: Vec<String> = listed.iter().map(|(column, _)| format!("+{column} COLLATE BINARY")).collect();
                        let right: Vec<String> = (0..listed.len()).map(|at| format!("value ->> {at}")).collect();
                        format!("({}) IN (SELECT {} FROM json_each(?))", left.join(", "), right.join(", "))
                    }
                };
                // A null field is not in a list: see `column_part`.
                let not_null = listed.iter().all(|(_, own)| cannot_be_null(&self.context.own.fields, own));
                parts.push(if not_null { term } else { format!("(({term}) IS 1)") });
            }
            terms.push(format!("({})", parts.join(" AND ")));
        }
        Sql::new(format!("({})", terms.join(" OR ")), params)
    }

    /// The distinct tuples of the `other` fields of `row` of the `exists` collection among the rows that match the
    /// other pairs (and the join step), read on the reader one time for the read; sorted.
    fn grant(&mut self, exists: &Exists, row: &[(usize, &str, &str)]) -> Result<Vec<Vec<Scalar>>, QueryError> {
        let skip: Vec<usize> = row.iter().map(|&(index, _, _)| index).collect();
        let parts = exists_parts(exists, &self.context, &mut 0, &skip);
        // Validated schema names: safe as quoted identifiers. `COLLATE BINARY`: `DISTINCT` keeps each value that
        // differs by bytes, as the pairs compare.
        let list: Vec<String> = row.iter().map(|(_, other, _)| format!("{}.\"{other}\" COLLATE BINARY", parts.alias)).collect();
        let mut text = format!("SELECT DISTINCT {} FROM {}", list.join(", "), parts.from.text);
        if !parts.condition.text.is_empty() {
            let _ = write!(text, " WHERE {}", parts.condition.text);
        }
        let values = [parts.from.params, parts.condition.params].concat();
        let key = (text, values.iter().map(ValueKey::of_scalar).collect::<Vec<_>>());
        if let Some(found) = self.cache.grants.get(&key) {
            return Ok(found.clone());
        }
        let mut statement = self.conn.prepare(&key.0).map_err(storage)?;
        let mut rows = statement.query(params_from_iter(values.iter())).map_err(storage)?;
        let mut found = Vec::new();
        while let Some(read) = rows.next().map_err(storage)? {
            let mut tuple = Vec::with_capacity(row.len());
            for at in 0..row.len() {
                tuple.push(match read.get::<_, SqliteValue>(at).map_err(storage)? {
                    SqliteValue::Null => Scalar::Null,
                    SqliteValue::Integer(int) => Scalar::Int(int),
                    SqliteValue::Real(real) => Scalar::Real(real),
                    SqliteValue::Text(text) => Scalar::Text(text),
                    SqliteValue::Blob(_) => return Err(QueryError::Internal("a grant read gave a blob".into())),
                });
            }
            found.push(tuple);
        }
        drop(rows);
        drop(statement);
        let key_of = |tuple: &Vec<Scalar>| tuple.iter().map(ValueKey::of_scalar).collect::<Vec<_>>();
        found.sort_by_cached_key(key_of);
        found.dedup_by_key(|tuple| key_of(tuple));
        self.cache.reads += 1;
        self.cache.grants.insert(key, found.clone());
        Ok(found)
    }
}

fn json_of(value: Scalar) -> serde_json::Value {
    match value {
        Scalar::Null => serde_json::Value::Null,
        Scalar::Bool(flag) => serde_json::Value::from(i64::from(flag)),
        Scalar::Int(int) => serde_json::Value::from(int),
        Scalar::Real(real) => serde_json::Value::from(real),
        Scalar::Text(text) => serde_json::Value::from(text),
    }
}

/// The rows of `text` with `values` (`?1` first), each column as the JSON value that `db.sql` gives: for the test entries
/// of `Database`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn rows_for_tests(conn: &Connection, text: &str, values: &[SqlValue]) -> Result<Vec<crate::raw_sql::SqlRow>, QueryError> {
    use rusqlite::types::ValueRef;
    let mut statement = conn.prepare(text).map_err(storage)?;
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_string).collect();
    let mut rows = statement.query(params_from_iter(values.iter())).map_err(storage)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(storage)? {
        let mut object = crate::raw_sql::SqlRow::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index).map_err(storage)? {
                ValueRef::Null => serde_json::Value::Null,
                ValueRef::Integer(int) => serde_json::Value::from(int),
                ValueRef::Real(real) => serde_json::Value::from(real),
                ValueRef::Text(bytes) => serde_json::Value::from(String::from_utf8_lossy(bytes).into_owned()),
                ValueRef::Blob(_) => return Err(QueryError::Internal(format!("the column \"{name}\" is a blob"))),
            };
            object.insert(name.clone(), value);
        }
        out.push(object);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    //! The folding against the current rule path, on trees built in Rust (no `Schema::validate`, so a null literal can
    //! appear): for each row, the folded condition has the value (1, 0 or NULL) of `RowRule::to_sql`, and a folded field
    //! rule gives the value of `Expr::Masked`.
    use std::collections::BTreeMap;

    use proptest::prelude::*;
    use rusqlite::types::Value as Cell;

    use super::*;
    use crate::{
        expr::SessionField,
        names::PackageName,
        scalar::{SessionKindValue, SessionValues},
    };

    const SCHEMA: &str = r#"{
        "formatVersion": 7,
        "collections": {
            "items": {
                "fields": { "f": { "type": "int", "required": false }, "g": { "type": "text", "required": false } },
                "indexes": [], "rules": {}
            },
            "extras": {
                "fields": {
                    "h": { "type": "int", "required": false },
                    "owner": { "type": "text", "required": false },
                    "k": { "type": "text", "required": false }
                },
                "indexes": [], "rules": {}
            }
        }
    }"#;

    /// Test DDL: a library test cannot use the canonical DDL of `ferrobase-migrate` (another build of this crate).
    const DDL: &str = r#"
        CREATE TABLE "t_items" ("id" TEXT PRIMARY KEY NOT NULL, "f" INTEGER, "g" TEXT) STRICT;
        CREATE TABLE "t_extras" ("id" TEXT PRIMARY KEY NOT NULL, "h" INTEGER, "owner" TEXT, "k" TEXT) STRICT;
        INSERT INTO "t_items" VALUES ('i0', 1, 'x'), ('i1', NULL, 'y'), ('i2', 2, NULL), ('i3', NULL, NULL), ('i4', 3, 'x');
    "#;

    const ME: &str = "01000000000000000000000000";

    fn items() -> CollectionName {
        CollectionName::parse("t/items").unwrap()
    }

    fn others() -> CollectionName {
        CollectionName::parse("t/extras").unwrap()
    }

    fn schema() -> Schema {
        Schema::from_compiled(&PackageName::parse("t").unwrap(), SCHEMA).unwrap()
    }

    /// A row of `extras`: `(id, h, owner, k)`.
    type Extra = (&'static str, Option<i64>, Option<&'static str>, Option<&'static str>);

    /// The rows of `extras`; a row is in the table when its flag is set.
    const OTHERS: [Extra; 5] = [
        ("o0", Some(1), Some(ME), Some("x")),
        ("o1", None, Some(ME), None),
        ("o2", Some(3), Some("someone"), Some("y")),
        ("o3", Some(2), None, Some("x")),
        ("o4", None, Some("someone"), None),
    ];

    fn open(present: &[bool]) -> Connection {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(DDL).unwrap();
        for ((id, h, owner, k), _) in OTHERS.iter().zip(present).filter(|(_, present)| **present) {
            conn.execute(r#"INSERT INTO "t_extras" VALUES (?1, ?2, ?3, ?4)"#, rusqlite::params![id, h, owner, k]).unwrap();
        }
        conn
    }

    fn user(role: &str, kind: SessionKindValue, mfa: bool) -> User {
        User { id: ME.to_string().into(), role: role.to_string(), session: SessionValues::of(kind, mfa) }
    }

    fn eq(a: Expr, b: Expr) -> Expr {
        Expr::Eq(Box::new(a), Box::new(b))
    }

    fn role() -> Expr {
        Expr::User("role".into())
    }

    fn null_part() -> Expr {
        eq(role(), Expr::Value(Scalar::Null))
    }

    fn field(name: &str) -> Expr {
        Expr::Field(name.into())
    }

    fn value(scalar: Scalar) -> Expr {
        Expr::Value(scalar)
    }

    fn text(value: &str) -> Scalar {
        Scalar::Text(value.into())
    }

    fn exists(pairs: Vec<(&str, Operand)>) -> RuleTree {
        RuleTree::Exists(Exists {
            collection: others(),
            pairs: pairs.into_iter().map(|(name, operand)| (name.to_string(), operand)).collect(),
            through: None,
        })
    }

    /// The parts of the trees: user-only parts, `exists` with no row operand, row parts, and `exists` with row operands
    /// (the column form of each class, a grant of another class, and two row operands).
    fn leaves() -> Vec<RuleTree> {
        let condition = RuleTree::Condition;
        let me = || Operand::User(crate::rule::UserValue::Id);
        vec![
            condition(null_part()),
            condition(eq(role(), value(text("admin")))),
            condition(eq(Expr::Session(SessionField::Kind), value(text("server")))),
            condition(eq(Expr::Session(SessionField::Mfa), value(Scalar::Bool(true)))),
            condition(eq(field("f"), value(Scalar::Int(1)))),
            condition(eq(field("f"), value(Scalar::Null))),
            condition(Expr::IsNull(Box::new(field("g")))),
            condition(eq(field("g"), value(text("x")))),
            exists(vec![("owner", me())]),
            exists(vec![("k", Operand::Value(text("none")))]),
            exists(vec![("h", Operand::Field("f".into()))]),
            exists(vec![("k", Operand::Field("g".into())), ("owner", me())]),
            exists(vec![("h", Operand::Field("g".into()))]),
            exists(vec![("h", Operand::Field("f".into())), ("k", Operand::Field("g".into()))]),
            exists(vec![("h", Operand::Field("f".into())), ("k", Operand::Field("g".into())), ("owner", me())]),
            exists(vec![("h", Operand::Field("f".into())), ("k", Operand::Field("g".into())), ("owner", Operand::Field("g".into()))]),
        ]
    }

    fn tree() -> impl Strategy<Value = RuleTree> {
        let leaf = proptest::sample::select(leaves());
        leaf.prop_recursive(4, 24, 3, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..4).prop_map(RuleTree::And),
                proptest::collection::vec(inner.clone(), 0..4).prop_map(RuleTree::Or),
                inner.prop_map(|item| RuleTree::Not(Box::new(item))),
            ]
        })
    }

    /// A pure condition over the same parts, for a field rule.
    fn pure() -> impl Strategy<Value = Expr> {
        let leaf = proptest::sample::select(leaves().into_iter().filter_map(|leaf| leaf.to_expr()).collect::<Vec<_>>());
        leaf.prop_recursive(4, 24, 3, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..4).prop_map(Expr::And),
                proptest::collection::vec(inner.clone(), 0..4).prop_map(Expr::Or),
                inner.prop_map(|item| Expr::Not(Box::new(item))),
            ]
        })
    }

    fn users() -> impl Strategy<Value = User> {
        let kind = prop_oneof![Just(SessionKindValue::User), Just(SessionKindValue::Server), Just(SessionKindValue::ApiToken)];
        (prop_oneof![Just("admin"), Just("member")], kind, any::<bool>()).prop_map(|(role, kind, mfa)| user(role, kind, mfa))
    }

    /// The value of `condition` (with `values`, numbered or positional) for each row of `items`.
    fn values_by_row<P: rusqlite::ToSql>(conn: &Connection, condition: &str, values: &[P]) -> BTreeMap<String, Cell> {
        let sql = format!(r#"SELECT r."id", {condition} FROM main."t_items" AS r"#);
        let mut statement = conn.prepare(&sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        let rows =
            statement.query_map(params_from_iter(values.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, Cell>(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The folding of the rules of `items` (named `name`).
    fn fold<'a>(
        conn: &'a Connection,
        (schema, name): (&'a Schema, &'a CollectionName),
        user: &'a User,
        columns: &'a Columns<'a>,
        cache: &'a mut FragmentCache,
    ) -> Fold<'a, 'a> {
        let own = &schema.collections[name];
        let context = Context { schema, own, own_name: name, user, columns, exclude: None, prefix: "main." };
        Fold { conn, context, cache, tables: BTreeSet::new(), next: 0 }
    }

    /// The folded condition of `rule` and the condition of the rule path, each for every row.
    fn both(conn: &Connection, rule: &RowRule, user: &User) -> (BTreeMap<String, Cell>, BTreeMap<String, Cell>, String) {
        let schema = schema();
        let name = items();
        let columns = Columns::Alias(ROW_ALIAS);
        let mut cache = FragmentCache::default();
        let mut params = Params::default();
        let part = fold(conn, (&schema, &name), user, &columns, &mut cache).row_rule(Some(rule)).unwrap();
        let folded = numbered(part.into_sql(), &mut params).unwrap();
        let (path, path_values) = rule.to_sql(&schema, &items(), user);
        (values_by_row(conn, &folded, params.values()), values_by_row(conn, &path, &path_values), folded)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]

        #[test]
        fn folded_parts_keep_three_valued_logic(tree in tree(), user in users(), present in proptest::array::uniform5(any::<bool>())) {
            let conn = open(&present);
            let rule = RowRule::new(tree);
            let (folded, path, text) = both(&conn, &rule, &user);
            prop_assert_eq!(folded, path, "{:?} folded to {}", rule, text);
        }

        #[test]
        fn a_folded_field_rule_is_the_masked_value(rule in pure(), user in users()) {
            let conn = open(&[true; 5]);
            let schema = schema();
            let name = items();
            let columns = Columns::Alias(ROW_ALIAS);
            let mut cache = FragmentCache::default();
            let mut params = Params::default();
            let column = fold(&conn, (&schema, &name), &user, &columns, &mut cache).field("g", Some(&rule), &mut params).unwrap();
            let masked = Expr::Masked { field: "g".into(), rule: Box::new(rule.clone()) }.operand_sql(Some(&user), &columns);
            prop_assert_eq!(
                values_by_row(&conn, &column, params.values()),
                values_by_row(&conn, &masked.text, &masked.params),
                "{:?} gave {}", rule, column
            );
        }
    }

    /// Fixed cases of ruling 23: an unknown part stays unknown under `NOT`.
    #[test]
    fn unknown_is_never_folded_to_false() {
        let conn = open(&[true; 5]);
        let member = user("member", SessionKindValue::User, false);
        let not_null = RowRule::Pure(Expr::Not(Box::new(null_part())));
        let (folded, path, sql) = both(&conn, &not_null, &member);
        assert_eq!(sql, "(NULL)");
        assert_eq!(folded, path);
        assert!(folded.values().all(|value| *value == Cell::Null), "{folded:?}");

        let not_and = RowRule::Pure(Expr::Not(Box::new(Expr::And(vec![null_part(), eq(field("f"), value(Scalar::Int(1)))]))));
        let (folded, path, sql) = both(&conn, &not_and, &member);
        assert_eq!(folded, path, "{sql}");
        // f = 1: NOT (NULL AND 1) is NULL; f = 2: NOT (NULL AND 0) is 1; f null: NULL
        assert_eq!(folded["i0"], Cell::Null);
        assert_eq!(folded["i2"], Cell::Integer(1));

        let or = RowRule::Pure(Expr::Or(vec![null_part(), eq(field("g"), value(text("x")))]));
        let (folded, path, sql) = both(&conn, &or, &member);
        assert_eq!(folded, path, "{sql}");
        assert_eq!(folded["i0"], Cell::Integer(1));
        assert_eq!(folded["i1"], Cell::Null);
    }

    /// A rule that `Schema::validate` would refuse gives `(0)`, and a field rule that does not compile hides the field.
    #[test]
    fn a_rule_that_does_not_compile_fails_closed() {
        let conn = open(&[true; 5]);
        let member = user("admin", SessionKindValue::User, false);
        let broken_exists = RuleTree::Or(vec![
            RuleTree::Condition(eq(role(), value(text("admin")))),
            RuleTree::Exists(Exists {
                collection: CollectionName::parse("t/nowhere").unwrap(),
                pairs: vec![("x".into(), Operand::Field("f".into()))],
                through: None,
            }),
        ]);
        let not_a_condition = RowRule::Pure(eq(Expr::And(vec![]), value(Scalar::Int(1))));
        for rule in [RowRule::new(broken_exists), not_a_condition] {
            let mut schema = schema();
            if let Some(own) = schema.collections.get_mut(&items()) {
                own.rules.read = Some(rule);
                if let Some(g) = own.fields.get_mut("g") {
                    g.read = Some(eq(Expr::Or(vec![]), value(Scalar::Int(1))));
                }
            }
            let made = fragment(&conn, &schema, &items(), &mut ReadScope::new(member.clone())).unwrap();
            assert!(made.sql.ends_with(r#" WHERE (0))"#), "{}", made.sql);
            assert!(made.sql.contains(r#"NULL AS "g""#), "{}", made.sql);
        }
    }

    #[test]
    fn a_fragment_is_qualified_and_parenthesized() {
        let conn = open(&[true; 5]);
        let mut schema = schema();
        if let Some(own) = schema.collections.get_mut(&items()) {
            let me = Operand::User(crate::rule::UserValue::Id);
            own.rules.read = Some(RowRule::new(exists(vec![("h", Operand::Field("g".into())), ("owner", me)])));
        }
        let member = user("member", SessionKindValue::User, false);
        let mut scope = ReadScope::new(member);
        let made = fragment(&conn, &schema, &items(), &mut scope).unwrap();
        // a value of the statement equal to a value of the fragment shares its number
        let id = SqlValue::Text(ME.into());
        let number = scope.values().iter().position(|value| *value == id).map(|index| index + 1);
        assert_eq!(Some(scope.number(id)), number);
        assert!(made.sql.starts_with("(SELECT ") && made.sql.ends_with(')'), "{}", made.sql);
        assert!(made.sql.contains(r#" FROM main."t_items" AS r WHERE "#), "{}", made.sql);
        assert!(made.sql.contains(r#"FROM main."t_extras" AS o0"#), "{}", made.sql);
        assert_eq!(made.tables, BTreeSet::from(["t_items".to_string(), "t_extras".to_string()]));
        assert_eq!(made.collections, BTreeSet::from([items(), others()]));
    }

    /// The next statement of a read binds only its own values: the numbers start again at 1, and the fragment is made
    /// again with them, from the grant answers of the read (no new statement on the reader).
    #[test]
    fn the_next_statement_numbers_its_values_again_and_keeps_the_grants() {
        let conn = open(&[true; 5]);
        let mut schema = schema();
        if let Some(own) = schema.collections.get_mut(&items()) {
            let me = Operand::User(crate::rule::UserValue::Id);
            own.rules.read = Some(RowRule::new(exists(vec![("h", Operand::Field("f".into())), ("owner", me)])));
        }
        let mut scope = ReadScope::new(user("member", SessionKindValue::User, false));
        assert_eq!(scope.number(SqlValue::Text("first".into())), 1);
        fragment(&conn, &schema, &items(), &mut scope).unwrap();
        let reads = scope.reads();
        assert!(reads > 0, "the grant is read once");
        let fragment_values = scope.values()[1..].to_vec();
        assert!(!fragment_values.is_empty(), "the fragment binds the grant list");
        scope.next_statement(false);
        assert!(scope.values().is_empty());
        let second = fragment(&conn, &schema, &items(), &mut scope).unwrap();
        assert_eq!(scope.reads(), reads, "the grant answer of the read is used again");
        assert_eq!(scope.values(), fragment_values, "only the values of the fragment, from ?1");
        assert!(second.sql.contains("?1") && !second.sql.contains(&format!("?{}", fragment_values.len() + 1)), "{}", second.sql);
    }

    /// Test DDL with `COLLATE NOCASE` text columns: the pairs of the rule path compare by bytes (`COLLATE BINARY`), so
    /// the column form must too, in its list and in its grant read.
    const NOCASE_DDL: &str = r#"
        CREATE TABLE "t_items" ("id" TEXT PRIMARY KEY NOT NULL, "f" INTEGER, "g" TEXT COLLATE NOCASE) STRICT;
        CREATE TABLE "t_extras" ("id" TEXT PRIMARY KEY NOT NULL, "h" INTEGER, "owner" TEXT, "k" TEXT COLLATE NOCASE) STRICT;
        INSERT INTO "t_items" VALUES ('i0', 1, 'abc'), ('i1', 1, 'ABC'), ('i2', 1, 'Abc'), ('i3', 1, NULL);
    "#;

    /// The ids of the rows of `items` that the fragment gives, and those that `to_sql` gives, for grant values `abc`,
    /// `ABC` and `extra` more distinct values (to reach the `json_each` form). With `two`, the rule has two row fields.
    fn nocase_rows(extra: usize, two: bool) -> (BTreeSet<String>, BTreeSet<String>, String) {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(NOCASE_DDL).unwrap();
        let mut grants: Vec<String> = vec!["abc".into(), "ABC".into()];
        grants.extend((0..extra).map(|n| format!("v{n}")));
        for (n, k) in grants.iter().enumerate() {
            conn.execute(r#"INSERT INTO "t_extras" VALUES (?1, 1, ?2, ?3)"#, rusqlite::params![format!("e{n}"), ME, k]).unwrap();
        }
        let mut pairs = vec![("k", Operand::Field("g".into())), ("owner", Operand::User(crate::rule::UserValue::Id))];
        if two {
            pairs.push(("h", Operand::Field("f".into())));
        }
        let rule = RowRule::new(exists(pairs));
        let mut schema = schema();
        if let Some(own) = schema.collections.get_mut(&items()) {
            own.rules.read = Some(rule.clone());
        }
        let member = user("member", SessionKindValue::User, false);
        let mut scope = ReadScope::new(member.clone());
        let made = fragment(&conn, &schema, &items(), &mut scope).unwrap();
        let ids = |sql: &str, values: &[SqlValue]| -> BTreeSet<String> {
            let mut statement = conn.prepare(sql).unwrap();
            statement.query_map(params_from_iter(values.iter()), |row| row.get(0)).unwrap().map(Result::unwrap).collect()
        };
        let folded = ids(&format!(r#"SELECT "id" FROM {}"#, made.sql), scope.values());
        let (path, path_values) = rule.to_sql(&schema, &items(), &member);
        let path_values: Vec<SqlValue> = path_values.into_iter().map(sql_value).collect();
        let expected = ids(&format!(r#"SELECT r."id" FROM "t_items" AS r WHERE {path}"#), &path_values);
        (folded, expected, made.sql)
    }

    #[test]
    fn the_column_form_compares_by_bytes_on_a_nocase_column() {
        for (extra, two) in [(0, false), (MAX_LISTED_VALUES, false), (0, true), (MAX_LISTED_VALUES, true)] {
            let (folded, expected, sql) = nocase_rows(extra, two);
            assert_eq!(expected, BTreeSet::from(["i0".to_string(), "i1".to_string()]));
            assert_eq!(folded, expected, "{extra} more grant values, two fields {two}: {sql}");
            assert!(!sql.contains("(EXISTS ("), "{sql}");
        }
    }
}
