//! `Expr::eval` and SQLite must give the same answer for every tree and every row, also for nulls.
//!
//! The row that `eval` gets is the row that the server evaluates: the generated values are stored in
//! a `STRICT` table and read back through `Value::from_stored`, the conversion of snapshots and of the
//! change feed. The SQL runs on the same stored row. The trees hold `in` with mixed literals and nulls, and the
//! user values `id` and `role`.
//!
//! A client filter on a collection with field read rules is evaluated on the masked row: a field that
//! its read rule hides from the user reads as null. `Collection::masked_filter` gives the tree that does
//! this in both evaluators; the properties below check it against SQLite and against a model that masks
//! the row first.
use std::collections::BTreeMap;

use ferrobase_data::{Collection, CollectionName, Expr, Field, FieldType, OnDelete, Row, Rules, Scalar, User, Value, test_id};
use proptest::prelude::*;

/// The columns: text, int, real, bool, date, enum, and two relations. Each is nullable or not at random.
const FIELDS: &[&str] = &["t", "n", "r", "b", "d", "e", "p", "q"];

const ENUM_VALUES: &[&str] = &["a", "B", "draft", "é"];

/// Alice's id in lower case: it differs from her id only in case, so that a comparison that a NOCASE
/// collation changes is tested. It is not a ULID; nothing in this test needs one.
fn alice_lower() -> String {
    test_id("alice").to_lowercase()
}

/// Texts that differ only in case, non-ASCII ones (a composed and a decomposed é), and the user ids.
fn texts() -> Vec<String> {
    let mut texts: Vec<String> = ["", "1", "a", "A", "B"].map(String::from).to_vec();
    texts.extend([test_id("alice"), alice_lower()]);
    texts.extend(["Alice", "é", "É", "e\u{301}", "x'y", "draft"].map(String::from));
    texts.extend([test_id("bob"), test_id("p1")]);
    texts
}

/// The ids of the parent rows that a relation can point to; they overlap the texts and the user ids.
fn parent_ids() -> Vec<String> {
    vec![test_id("alice"), alice_lower(), test_id("bob"), test_id("é"), test_id("p1")]
}

/// The calling user: "nobody" is in no row.
fn user_ids() -> Vec<String> {
    vec![test_id("alice"), alice_lower(), test_id("bob"), test_id("é"), test_id("nobody")]
}

/// The role of the calling user; "draft" and "a" are also texts and enum values, so a comparison with a field can be true.
const ROLES: &[&str] = &["member", "admin", "draft", "a"];

const MAX_DATE: i64 = 8_640_000_000_000_000;

/// The largest int: JavaScript's `Number.MAX_SAFE_INTEGER`.
const MAX_INT: i64 = 9_007_199_254_740_991;

fn field_type(column: &str) -> FieldType {
    match column {
        "t" => FieldType::Text,
        "n" => FieldType::Int,
        "r" => FieldType::Real,
        "b" => FieldType::Bool,
        "d" => FieldType::Date,
        "e" => FieldType::Enum(ENUM_VALUES.iter().map(|value| (*value).to_string()).collect()),
        _ => FieldType::Relation { target: CollectionName::parse("app/parent").unwrap(), on_delete: OnDelete::Restrict },
    }
}

fn text() -> impl Strategy<Value = Scalar> {
    proptest::sample::select(texts()).prop_map(Scalar::Text)
}

/// Reals include -0.0 and large magnitudes. NaN is not here: SQLite stores a NaN as NULL, so no
/// stored row holds one.
fn real() -> impl Strategy<Value = f64> {
    prop_oneof![
        (-5i32..5).prop_map(|i| f64::from(i) / 2.0),
        Just(-0.0f64),
        Just(9007199254740992.0),
        Just(9007199254740994.0),
        Just(-9007199254740994.0),
        Just(9.3e18),
        Just(-9.3e18),
        Just(9223372036854775807.0),
        Just(8.64e15),
        Just(1e300),
        Just(-1e300),
        Just(f64::MAX),
        Just(f64::MIN_POSITIVE),
    ]
}

fn scalar() -> impl Strategy<Value = Scalar> {
    prop_oneof![
        Just(Scalar::Null),
        any::<bool>().prop_map(Scalar::Bool),
        (-5i64..5).prop_map(Scalar::Int),
        prop_oneof![
            Just(9007199254740992i64),
            Just(9007199254740993),
            Just(-9007199254740993),
            Just(i64::MAX),
            Just(i64::MIN),
            Just(i64::MAX - 1),
            Just(MAX_DATE),
            Just(-MAX_DATE),
            Just(1_764_460_800_000),
        ]
        .prop_map(Scalar::Int),
        real().prop_map(Scalar::Real),
        text(),
        proptest::sample::select(user_ids()).prop_map(Scalar::Text),
        proptest::sample::select(ROLES).prop_map(|s| Scalar::Text(s.to_string())),
    ]
}

/// An operand: a field of `fields`, a literal, and with `allow_user` (a rule) a user value; a filter has none.
fn operand(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let mut options: Vec<(u32, BoxedStrategy<Expr>)> =
        vec![(2, scalar().prop_map(Expr::Value).boxed()), (1, Just(Expr::Value(Scalar::Null)).boxed())];
    if !fields.is_empty() {
        options.push((3, proptest::sample::select(fields.to_vec()).prop_map(|f| Expr::Field(f.to_string())).boxed()));
    }
    if allow_user {
        options.push((1, Just(Expr::User("id".to_string())).boxed()));
        options.push((1, Just(Expr::User("role".to_string())).boxed()));
    }
    proptest::strategy::Union::new_weighted(options).boxed()
}

fn comparison(op: u8, a: Expr, b: Expr) -> Expr {
    let (a, b) = (Box::new(a), Box::new(b));
    match op {
        0 => Expr::Eq(a, b),
        1 => Expr::Ne(a, b),
        2 => Expr::Lt(a, b),
        3 => Expr::Lte(a, b),
        4 => Expr::Gt(a, b),
        _ => Expr::Gte(a, b),
    }
}

/// `in` on a column of `fields` (not empty) with 0 to 5 literals of mixed kinds, nulls among them.
fn in_list(fields: &[&'static str]) -> impl Strategy<Value = Expr> + use<> {
    (proptest::sample::select(fields.to_vec()), proptest::collection::vec(scalar(), 0..=5))
        .prop_map(|(column, literals)| Expr::In(Box::new(Expr::Field(column.to_string())), literals))
}

/// `IsNull` of a column of `fields`, or with `allow_user` of a user value.
fn is_null(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let mut options: Vec<BoxedStrategy<Expr>> = Vec::new();
    if !fields.is_empty() {
        options.push(proptest::sample::select(fields.to_vec()).prop_map(|f| Expr::Field(f.to_string())).boxed());
    }
    if allow_user {
        options.push(Just(Expr::User("id".to_string())).boxed());
    }
    proptest::strategy::Union::new(options).prop_map(|operand| Expr::IsNull(Box::new(operand))).boxed()
}

fn expr() -> impl Strategy<Value = Expr> {
    tree(true)
}

/// A tree of comparisons, `in` and `IsNull` under and/or/not, over every column; with `allow_user`, its operands can be user values.
fn tree(allow_user: bool) -> impl Strategy<Value = Expr> {
    tree_over(FIELDS, allow_user)
}

/// A tree as `tree`, whose fields are those of `fields` (which may be empty: then no field and no `in`).
fn tree_over(fields: &[&'static str], allow_user: bool) -> impl Strategy<Value = Expr> + use<> {
    let comparisons = (operand(fields, allow_user), operand(fields, allow_user), 0u8..6).prop_map(|(a, b, op)| comparison(op, a, b));
    let leaf = if fields.is_empty() {
        comparisons.boxed()
    } else {
        prop_oneof![6 => comparisons, 2 => in_list(fields), 1 => is_null(fields, allow_user)].boxed()
    };
    leaf.prop_recursive(3, 16, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::And),
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::Or),
            inner.prop_map(|e| Expr::Not(Box::new(e))),
        ]
    })
}

/// One column: whether it is nullable, and its value: null (only when nullable), or a value of the column's type.
fn cell(column: &'static str) -> BoxedStrategy<(bool, Scalar)> {
    let value: BoxedStrategy<Scalar> = match column {
        "t" => text().boxed(),
        // An int column holds JavaScript's safe integers: its CHECK refuses any other.
        "n" => prop_oneof![
            (-5i64..5),
            Just(MAX_INT),
            Just(-MAX_INT),
            Just(MAX_INT - 1),
            Just(MAX_DATE),
            Just(-MAX_DATE),
            Just(1_764_460_800_000),
            (-MAX_INT..=MAX_INT)
        ]
        .prop_map(Scalar::Int)
        .boxed(),
        "r" => real().prop_map(Scalar::Real).boxed(),
        "b" => any::<bool>().prop_map(Scalar::Bool).boxed(),
        "d" => prop_oneof![(-MAX_DATE..=MAX_DATE), Just(MAX_DATE), Just(-MAX_DATE), Just(0i64), (-5i64..5)].prop_map(Scalar::Int).boxed(),
        "e" => proptest::sample::select(ENUM_VALUES).prop_map(|s| Scalar::Text(s.to_string())).boxed(),
        _ => proptest::sample::select(parent_ids()).prop_map(Scalar::Text).boxed(),
    };
    (any::<bool>(), proptest::bool::weighted(0.4), value)
        .prop_map(|(nullable, null, value)| (nullable, if nullable && null { Scalar::Null } else { value }))
        .boxed()
}

/// A one-row table: for each column of `FIELDS`, whether it is nullable and the value to store; and the calling user and role.
#[derive(Debug, Clone)]
struct Table {
    nullable: Vec<bool>,
    cells: Vec<Scalar>,
    user: String,
    role: String,
}

fn table() -> impl Strategy<Value = Table> {
    let columns = FIELDS.iter().map(|column| cell(column)).collect::<Vec<_>>();
    (columns, proptest::sample::select(user_ids()), proptest::sample::select(ROLES)).prop_map(|(columns, user, role)| {
        let (nullable, cells) = columns.into_iter().unzip();
        Table { nullable, cells, user, role: role.to_string() }
    })
}

/// The DDL: `STRICT`, as the generator writes it; a column is `NOT NULL` when it is not nullable.
/// A declared collation must not change a comparison: the rules compare text by bytes.
fn ddl(nullable: &[bool]) -> String {
    let columns = [
        "t TEXT COLLATE NOCASE",
        "n INTEGER CHECK (n BETWEEN -9007199254740991 AND 9007199254740991)",
        "r REAL",
        "b INTEGER CHECK (b IN (0, 1))",
        "d INTEGER CHECK (d BETWEEN -8640000000000000 AND 8640000000000000)",
        "e TEXT CHECK (e IN ('a', 'B', 'draft', 'é'))",
        "p TEXT REFERENCES parent(id) ON DELETE RESTRICT",
        "q TEXT COLLATE NOCASE REFERENCES parent(id) ON DELETE RESTRICT",
    ];
    let columns: Vec<String> = columns
        .iter()
        .zip(nullable)
        .map(|(column, null)| if *null { (*column).to_string() } else { format!("{column} NOT NULL") })
        .collect();
    let parents: Vec<String> = parent_ids().iter().map(|id| format!("('{id}')")).collect();
    format!(
        "PRAGMA foreign_keys = ON; CREATE TABLE parent (id TEXT PRIMARY KEY) STRICT; INSERT INTO parent VALUES {};
         CREATE TABLE x ({}) STRICT;",
        parents.join(", "),
        columns.join(", ")
    )
}

/// The table in a new database, and its row as stored and read back through `Value::from_stored`.
fn stored(table: &Table) -> (rusqlite::Connection, Row) {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&ddl(&table.nullable)).unwrap();
    db.execute("INSERT INTO x VALUES (?, ?, ?, ?, ?, ?, ?, ?)", rusqlite::params_from_iter(&table.cells)).unwrap();
    let row: Row = db
        .query_row(&format!("SELECT {} FROM x", FIELDS.join(", ")), [], |stored| {
            Ok(FIELDS
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    let value = Value::from_stored(&field_type(column), stored.get_ref(index).unwrap()).expect("a stored value converts");
                    (column.to_string(), value)
                })
                .collect())
        })
        .unwrap();
    (db, row)
}

fn user_of(table: &Table) -> User {
    User { id: table.user.as_str().into(), role: table.role.clone() }
}

/// What SQLite gives for `expr` on the one row of `db`. Panics when the SQL gives NULL or another value than 0 or 1.
fn from_sqlite(db: &rusqlite::Connection, expr: &Expr, user: &User) -> bool {
    let (sql, params) = expr.to_sql(user);
    let answer: Option<i64> =
        db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    let answer = answer.unwrap_or_else(|| panic!("the SQL gave NULL: {sql}"));
    assert!(answer == 0 || answer == 1, "the SQL gave {answer}: {sql}");
    answer == 1
}

/// What SQLite gives for a client filter on the one row of `db`, in the SQL form that a query runs
/// (`Collection::filter_sql`: a field with a read rule is read from a derived table that masks it).
fn from_query_sql(db: &rusqlite::Connection, collection: &Collection, filter: &Expr, user: &User) -> bool {
    let sql = collection.filter_sql("x", filter, user);
    // Here the condition comes before the source in the text, so its values are bound first.
    let params: Vec<Scalar> = [sql.condition_params, sql.source_params].concat();
    let text = format!("SELECT {} FROM {}", sql.condition, sql.source);
    let answer: Option<i64> = db.query_row(&text, rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    let answer = answer.unwrap_or_else(|| panic!("the SQL gave NULL: {text}"));
    assert!(answer == 0 || answer == 1, "the SQL gave {answer}: {text}");
    answer == 1
}

/// The value that `eval` and SQLite give for `expr` on the table's stored row. Panics when the SQL gives NULL.
fn both(expr: &Expr, table: &Table) -> (bool, bool) {
    let (db, row) = stored(table);
    let user = user_of(table);
    (expr.eval(&row, &user), from_sqlite(&db, expr, &user))
}

/// A read rule over `free`, the columns without a read rule, and the user: any rule tree, or a role test.
fn read_rule(free: &[&'static str]) -> BoxedStrategy<Expr> {
    prop_oneof![
        3 => tree_over(free, true),
        1 => proptest::sample::select(ROLES).prop_map(|role| comparison(0, Expr::User("role".into()), Expr::Value(Scalar::Text(role.into())))),
    ]
    .boxed()
}

/// A read rule or none for each column of `FIELDS`, in order. As the schema validator requires, a read
/// rule names no column that has a read rule (itself included): the columns with a rule are chosen
/// first, and each rule is built over the others.
fn read_rules() -> impl Strategy<Value = Vec<Option<Expr>>> {
    proptest::collection::vec(proptest::bool::weighted(0.6), FIELDS.len()).prop_flat_map(|ruled| {
        let free: Vec<&'static str> = FIELDS.iter().zip(&ruled).filter(|(_, ruled)| !**ruled).map(|(column, _)| *column).collect();
        ruled.iter().map(|ruled| if *ruled { read_rule(&free).prop_map(Some).boxed() } else { Just(None).boxed() }).collect::<Vec<_>>()
    })
}

/// A collection with the columns of `FIELDS` and these read rules.
fn collection(rules: &[Option<Expr>]) -> Collection {
    let fields: BTreeMap<String, Field> = FIELDS
        .iter()
        .zip(rules)
        .map(|(column, read)| {
            let field = Field { field_type: field_type(column), required: false, default: None, read: read.clone(), write: None };
            (column.to_string(), field)
        })
        .collect();
    Collection { fields, indexes: Vec::new(), rules: Rules::default() }
}

/// The model of a masked row: each field that the user may not read is null.
fn masked_row(collection: &Collection, row: &Row, user: &User) -> Row {
    let visible = collection.visible_fields(row, user);
    row.iter().map(|(name, value)| (name.clone(), if visible.contains(name.as_str()) { value.clone() } else { Value::Null })).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn eval_agrees_with_sqlite(expr in expr(), table in table()) {
        let (from_eval, from_sqlite) = both(&expr, &table);
        prop_assert_eq!(from_sqlite, from_eval, "expr: {:?}", expr);
    }

    /// Review focus 5: a filter sees a hidden field as null, in SQL and in memory. The masked filter gives
    /// one answer in SQLite and in `eval`, and it is the answer of the plain filter on the masked row. The
    /// SQL is the form that a query runs (`from_query_sql`); the inline masked form must agree too.
    #[test]
    fn a_masked_filter_agrees_with_sqlite_and_with_the_filter_on_the_masked_row(
        filter in tree(false),
        rules in read_rules(),
        table in table(),
    ) {
        let collection = collection(&rules);
        let masked = collection.masked_filter(&filter);
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let in_memory = masked.eval(&row, &user);
        prop_assert_eq!(from_query_sql(&db, &collection, &filter, &user), in_memory, "masked: {:?}", masked);
        prop_assert_eq!(from_sqlite(&db, &masked, &user), in_memory, "masked: {:?}", masked);
        prop_assert_eq!(in_memory, filter.eval(&masked_row(&collection, &row, &user), &user), "masked: {:?}", masked);
    }

    /// Review focus 1: a filter cannot probe a hidden value. Two rows that differ only in a field that is
    /// hidden in both give the same answer to any filter, in SQLite and in memory. It holds for every
    /// schema: a field read rule cannot name a field that has a read rule (the validator refuses it), so
    /// no rule can show or hide a field by a hidden value.
    #[test]
    fn two_rows_that_differ_only_in_a_hidden_field_give_one_answer_to_any_filter(
        filter in tree(false),
        rules in read_rules(),
        table in table(),
        other in table(),
        column in 0usize..8,
    ) {
        let collection = collection(&rules);
        let masked = collection.masked_filter(&filter);
        let mut second = table.clone();
        // A column that cannot hold null keeps a value.
        if table.nullable[column] || !matches!(other.cells[column], Scalar::Null) {
            second.cells[column] = other.cells[column].clone();
        }
        let ((db, row), (second_db, second_row)) = (stored(&table), stored(&second));
        let user = user_of(&table);
        let hidden = |row: &Row| !collection.visible_fields(row, &user).contains(FIELDS[column]);
        let ruled = |name: &str| FIELDS.iter().position(|column| *column == name).is_some_and(|index| rules[index].is_some());
        prop_assert!(rules.iter().flatten().all(|rule| !rule.row_fields().into_iter().any(ruled)), "an invalid schema: {:?}", rules);
        if hidden(&row) && hidden(&second_row) {
            prop_assert_eq!(masked.eval(&row, &user), masked.eval(&second_row, &user), "masked: {:?}", masked);
            prop_assert_eq!(
                from_query_sql(&db, &collection, &filter, &user),
                from_query_sql(&second_db, &collection, &filter, &user),
                "filter: {:?}",
                filter
            );
        }
    }

    /// `in` is the `or` of an `eq` with each literal, in both evaluators; its negation is the plain negation.
    #[test]
    fn in_is_the_or_of_eq_with_each_literal(column in 0usize..8, literals in proptest::collection::vec(scalar(), 0..=5), table in table()) {
        let field = || Box::new(Expr::Field(FIELDS[column].to_string()));
        let in_list = Expr::In(field(), literals.clone());
        let or_of_eq = Expr::Or(literals.into_iter().map(|literal| Expr::Eq(field(), Box::new(Expr::Value(literal)))).collect());
        let (eval, sql) = both(&in_list, &table);
        prop_assert_eq!((eval, sql), both(&or_of_eq, &table));
        prop_assert_eq!(eval, sql);
        prop_assert_eq!(both(&Expr::Not(Box::new(in_list)), &table), (!eval, !sql));
    }

    /// Two-valued null: `eq(field, null)` is true exactly for NULL; `eq(field, value)` is false for NULL;
    /// `ne` is the negation of `eq`; an ordering with NULL on either side is false; `not` of a false comparison is true.
    #[test]
    fn null_is_two_valued_in_both_evaluators(column in 0usize..8, literal in scalar(), op in 2u8..6, table in table()) {
        let is_null = matches!(table.cells[column], Scalar::Null);
        let field = || Expr::Field(FIELDS[column].to_string());
        let null = || Expr::Value(Scalar::Null);
        let value = || Expr::Value(literal.clone());

        prop_assert_eq!(both(&comparison(0, field(), null()), &table), (is_null, is_null));
        prop_assert_eq!(both(&comparison(1, null(), field()), &table), (!is_null, !is_null));
        let (eq_eval, eq_sql) = both(&comparison(0, field(), value()), &table);
        let (ne_eval, ne_sql) = both(&comparison(1, field(), value()), &table);
        prop_assert_eq!((ne_eval, ne_sql), (!eq_eval, !eq_sql));
        if is_null {
            let literal_null = matches!(literal, Scalar::Null);
            prop_assert_eq!((eq_eval, eq_sql), (literal_null, literal_null));
        }
        for ordered in [comparison(op, field(), value()), comparison(op, value(), field())] {
            let (eval, sql) = both(&ordered, &table);
            if is_null || matches!(literal, Scalar::Null) {
                prop_assert_eq!((eval, sql), (false, false));
                prop_assert_eq!(both(&Expr::Not(Box::new(ordered)), &table), (true, true));
            } else {
                prop_assert_eq!(eval, sql);
            }
        }
    }
}
