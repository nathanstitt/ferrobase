//! `Expr::eval` and SQLite must give the same answer for every tree and every row, also for nulls.
//!
//! The row that `eval` gets is the row that the server evaluates: the generated values are stored in
//! a `STRICT` table and read back through `Value::from_stored`, the conversion of snapshots and of the
//! change feed. The SQL runs on the same stored row. The trees hold `in` with mixed literals and nulls, the
//! user values `id` and `role`, and the session values `mfa` and `kind` (1c spec section 22a) of a random session.
//!
//! A client filter on a collection with field read rules is evaluated on the masked row: a field that
//! its read rule hides from the user reads as null. `Collection::masked_filter` gives the tree that does
//! this in both evaluators; the properties below check it against SQLite and against a model that masks
//! the row first.
use std::collections::BTreeMap;

use ferrobase_data::{
    Collection, CollectionName, Expr, Field, FieldType, OnDelete, Row, Rules, Scalar, SessionField, SessionKindValue, SessionValues, User,
    Value, test_id, write_condition,
};
use proptest::prelude::*;
use serde_json::json;

use crate::two_valued;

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
/// "user" and "server" are also session kinds, so a role and a kind can be equal.
const ROLES: &[&str] = &["member", "admin", "draft", "a"];

/// The five session kinds.
const KINDS: [SessionKindValue; 5] = [
    SessionKindValue::User,
    SessionKindValue::ApiToken,
    SessionKindValue::Impersonation,
    SessionKindValue::Package,
    SessionKindValue::Server,
];

/// The packages that start a package session. "draft" is also a role, so a package and a role can be equal.
const PACKAGES: &[&str] = &["demo", "draft"];

/// The reasons of a package session. "member" is also a role, so a reason and a role can be equal.
const REASONS: &[&str] = &["support", "member"];

/// The session values of the calling user: each kind, and `mfa` true or false. A package session has a package and a
/// reason, and no second factor; another kind has neither.
fn session() -> impl Strategy<Value = SessionValues> {
    (proptest::sample::select(KINDS.to_vec()), any::<bool>(), proptest::sample::select(PACKAGES), proptest::sample::select(REASONS))
        .prop_map(|(kind, mfa, package, reason)| match kind {
            SessionKindValue::Package => SessionValues { kind, mfa: false, package: Some(package.into()), reason: Some(reason.into()) },
            _ => SessionValues::of(kind, mfa),
        })
}

/// A session value as an operand.
fn session_operand() -> BoxedStrategy<Expr> {
    proptest::sample::select(vec![SessionField::Mfa, SessionField::Kind, SessionField::Package, SessionField::Reason])
        .prop_map(Expr::Session)
        .boxed()
}

/// The texts that a text session value can have: the kinds, the packages and the reasons.
fn session_texts() -> Vec<&'static str> {
    KINDS.iter().map(|kind| kind.as_str()).chain(PACKAGES.iter().copied()).chain(REASONS.iter().copied()).collect()
}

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
        _ => FieldType::Relation { target: CollectionName::parse("demo/parent").unwrap(), on_delete: OnDelete::Restrict },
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

/// A text of a session value as a literal, so that a rule on `session.kind`, `session.package` or `session.reason` can
/// be true.
fn kind_literal() -> BoxedStrategy<Expr> {
    proptest::sample::select(session_texts()).prop_map(|text| Expr::Value(Scalar::Text(text.to_string()))).boxed()
}

/// An operand: a field of `fields`, a literal, and with `allow_user` (a rule) a user value or a session value; a filter
/// has none.
fn operand(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let mut options: Vec<(u32, BoxedStrategy<Expr>)> =
        vec![(2, scalar().prop_map(Expr::Value).boxed()), (1, Just(Expr::Value(Scalar::Null)).boxed())];
    if !fields.is_empty() {
        options.push((3, proptest::sample::select(fields.to_vec()).prop_map(|f| Expr::Field(f.to_string())).boxed()));
    }
    if allow_user {
        options.push((1, Just(Expr::User("id".to_string())).boxed()));
        options.push((1, Just(Expr::User("role".to_string())).boxed()));
        options.push((2, session_operand()));
        options.push((1, kind_literal()));
    }
    proptest::strategy::Union::new_weighted(options).boxed()
}

fn comparison(op: u8, a: Expr, b: Expr) -> Expr {
    // A session value has no order (review 30, item 3): `check` refuses `_lt` and the others with one, so a tree with
    // one gets `_eq` or `_neq`.
    let op = if matches!(a, Expr::Session(_)) || matches!(b, Expr::Session(_)) { op % 2 } else { op };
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

/// `in` on a column of `fields` (not empty), or with `allow_user` (a rule) on a user value (`user.role` in the core's
/// manager roles, part 1c), with 0 to 5 literals of mixed kinds, nulls among them.
fn in_list(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let column = proptest::sample::select(fields.to_vec()).prop_map(|column| Expr::Field(column.to_string()));
    if !allow_user {
        // A filter: the same strategy as before the user value, so the vectors file of filters stays as it is.
        return (column, proptest::collection::vec(scalar(), 0..=5))
            .prop_map(|(operand, literals)| Expr::In(Box::new(operand), literals))
            .boxed();
    }
    let first = prop_oneof![
        3 => column,
        1 => Just(Expr::User("id".to_string())),
        1 => Just(Expr::User("role".to_string())),
        1 => session_operand(),
    ];
    let literal = prop_oneof![
        3 => scalar(),
        1 => proptest::sample::select(session_texts()).prop_map(|text| Scalar::Text(text.to_string())),
    ];
    // Most lists of a rule are texts only: the SQL of such a list is one kind guard and SQL's `IN`, not the OR of `eq`.
    let literals = prop_oneof![
        1 => proptest::collection::vec(literal, 0..=5),
        2 => proptest::collection::vec(text(), 1..=5),
    ];
    (first, literals).prop_map(|(operand, literals)| Expr::In(Box::new(operand), literals)).boxed()
}

/// `IsNull` of a column of `fields`, or with `allow_user` of a user value.
fn is_null(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let mut options: Vec<BoxedStrategy<Expr>> = Vec::new();
    if !fields.is_empty() {
        options.push(proptest::sample::select(fields.to_vec()).prop_map(|f| Expr::Field(f.to_string())).boxed());
    }
    if allow_user {
        options.push(Just(Expr::User("id".to_string())).boxed());
        options.push(session_operand());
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
        prop_oneof![6 => comparisons, 2 => in_list(fields, allow_user), 1 => is_null(fields, allow_user)].boxed()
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
    session: SessionValues,
}

/// A table whose user has the session of a sign-in with no second factor. The vectors file is made from this
/// generator: it draws no session, so the file does not change with the session values.
fn table() -> impl Strategy<Value = Table> {
    let columns = FIELDS.iter().map(|column| cell(column)).collect::<Vec<_>>();
    (columns, proptest::sample::select(user_ids()), proptest::sample::select(ROLES)).prop_map(|(columns, user, role)| {
        let (nullable, cells) = columns.into_iter().unzip();
        Table { nullable, cells, user, role: role.to_string(), session: SessionValues::of(SessionKindValue::User, false) }
    })
}

/// A table whose user has random session values: each of the five kinds, and `mfa` true or false.
fn session_table() -> impl Strategy<Value = Table> {
    (table(), session()).prop_map(|(table, session)| Table { session, ..table })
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
    let db = ferrobase_data::connection::open_in_memory().unwrap();
    db.execute_batch(&ddl(&table.nullable)).unwrap();
    db.execute("INSERT INTO x VALUES (?, ?, ?, ?, ?, ?, ?, ?)", rusqlite::params_from_iter(&table.cells)).unwrap();
    // Allowed text built from a variable: the SQL of this test is the output of the expression compiler under test,
    // run as the product runs it; the field list is a constant of the test.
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
    User { id: table.user.as_str().into(), role: table.role.clone(), session: table.session.clone() }
}

/// The three values of `expr` on a row, read through the public `eval`: `Some(true)`, `Some(false)`, and `None` for unknown.
fn truth(expr: &Expr, row: &Row, user: &User) -> Option<bool> {
    let negated = Expr::Not(Box::new(expr.clone()));
    match (expr.eval(row, user), negated.eval(row, user)) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
        (true, true) => panic!("a condition and its negation are both true: {expr:?}"),
    }
}

/// A value that SQLite gave for a condition: 1, 0 or NULL. Panics for another value.
fn sql_truth(answer: Option<i64>, text: &str) -> Option<bool> {
    match answer {
        None => None,
        Some(0) => Some(false),
        Some(1) => Some(true),
        Some(other) => panic!("the SQL gave {other}: {text}"),
    }
}

/// What SQLite gives for `expr` on the one row of `db`.
fn from_sqlite(db: &rusqlite::Connection, expr: &Expr, user: &User) -> Option<bool> {
    let (sql, params) = expr.to_sql(user);
    let answer: Option<i64> =
        db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    sql_truth(answer, &sql)
}

/// What SQLite gives for a client filter on the one row of `db`, in the SQL form that a query runs
/// (`Collection::filter_sql`: a field with a read rule is read from a derived table that masks it).
fn from_query_sql(db: &rusqlite::Connection, collection: &Collection, filter: &Expr, user: &User) -> Option<bool> {
    let sql = collection.filter_sql("x", filter, user);
    // Here the condition comes before the source in the text, so its values are bound first.
    let params: Vec<Scalar> = [sql.condition_params, sql.source_params].concat();
    let text = format!("SELECT {} FROM {}", sql.condition, sql.source);
    let answer: Option<i64> = db.query_row(&text, rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    sql_truth(answer, &text)
}

/// The value that `eval` and SQLite give for `expr` on the table's stored row.
fn both(expr: &Expr, table: &Table) -> (Option<bool>, Option<bool>) {
    let (db, row) = stored(table);
    let user = user_of(table);
    (truth(expr, &row, &user), from_sqlite(&db, expr, &user))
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
            let field = Field {
                field_type: field_type(column),
                required: false,
                default: None,
                read: read.clone(),
                write: None,
                derived: false,
                max_bytes: None,
            };
            (column.to_string(), field)
        })
        .collect();
    Collection { fields, indexes: Vec::new(), rules: Rules::default(), search: None }
}

/// The model of a masked row: each field that the user may not read is null.
fn masked_row(collection: &Collection, row: &Row, user: &User) -> Row {
    let visible = collection.visible_fields(row, user);
    row.iter().map(|(name, value)| (name.clone(), if visible.contains(name.as_str()) { value.clone() } else { Value::Null })).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Spec section 9, proof 2 (the Rust pair): for each tree and each row, with nulls, `eval` and the SQL of
    /// `to_sql` give the same one of three values.
    #[test]
    fn eval_agrees_with_sqlite_on_each_of_three_values(expr in expr(), table in session_table()) {
        let (from_eval, from_sqlite) = both(&expr, &table);
        prop_assert_eq!(from_sqlite, from_eval, "expr: {:?}", expr);
    }

    /// 1c spec 22a: each session value is the value of the user's session, in `eval` and in SQL (where it is bound):
    /// `session.mfa` equals the bool and `session.kind` equals the text of the kind; another kind is false.
    /// `session.package` and `session.reason` are texts of a package session and null for another kind.
    #[test]
    fn the_session_values_reach_both_evaluators(table in session_table(), other in proptest::sample::select(KINDS.to_vec())) {
        let session = |field| Box::new(Expr::Session(field));
        let mfa = Expr::Eq(session(SessionField::Mfa), Box::new(Expr::Value(Scalar::Bool(table.session.mfa))));
        let kind = Expr::Eq(session(SessionField::Kind), Box::new(Expr::Value(Scalar::Text(table.session.kind.as_str().into()))));
        let other_kind = Expr::Eq(session(SessionField::Kind), Box::new(Expr::Value(Scalar::Text(other.as_str().into()))));
        prop_assert_eq!(both(&mfa, &table), (Some(true), Some(true)));
        prop_assert_eq!(both(&kind, &table), (Some(true), Some(true)));
        let same = other == table.session.kind;
        prop_assert_eq!(both(&other_kind, &table), (Some(same), Some(same)));
        prop_assert_eq!(both(&Expr::IsNull(session(SessionField::Kind)), &table), (Some(false), Some(false)));
        // The package and the reason are null exactly when the session is not a package session; an `eq` with null is
        // unknown, so it never lets a user pass.
        for (field, value) in [(SessionField::Package, table.session.package.clone()), (SessionField::Reason, table.session.reason.clone())] {
            let is_package = table.session.kind == SessionKindValue::Package;
            prop_assert_eq!(value.is_some(), is_package);
            prop_assert_eq!(both(&Expr::IsNull(session(field)), &table), (Some(!is_package), Some(!is_package)));
            let demo = Expr::Eq(session(field), Box::new(Expr::Value(Scalar::Text("demo".into()))));
            let expected = value.as_ref().map(|value| value == "demo");
            prop_assert_eq!(both(&demo, &table), (expected, expected));
        }
    }

    /// Where a result is used (spec 3.2): "true" in Rust is exactly `IS 1` in SQL, and a `WHERE` keeps the same rows.
    #[test]
    fn a_where_keeps_the_row_exactly_when_eval_is_true(expr in expr(), table in session_table()) {
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let (sql, params) = expr.to_sql(&user);
        let kept: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM x WHERE {sql}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0))
            .unwrap();
        prop_assert_eq!(kept == 1, expr.eval(&row, &user), "expr: {:?}", expr);
    }

    /// The table of spec 3.1, row by row, on a random column and a random literal that is not null.
    #[test]
    fn the_rules_of_section_3_1_hold_in_both_evaluators(column in 0usize..8, literal in scalar(), op in 0u8..6, table in table()) {
        prop_assume!(!matches!(literal, Scalar::Null));
        let is_null = matches!(table.cells[column], Scalar::Null);
        let field = || Expr::Field(FIELDS[column].to_string());
        let value = || Expr::Value(literal.clone());
        let unknown = (None, None);

        // A comparison where one operand is null is unknown, on each side and with each operator.
        prop_assert_eq!(both(&comparison(op, field(), Expr::Value(Scalar::Null)), &table), unknown);
        prop_assert_eq!(both(&comparison(op, Expr::Value(Scalar::Null), value()), &table), unknown);
        let compared = both(&comparison(op, field(), value()), &table);
        prop_assert_eq!(compared.0.is_none(), is_null);
        prop_assert_eq!(compared.0, compared.1);
        // `_neq` is the opposite of `_eq`, or both are unknown.
        let (eq, _) = both(&comparison(0, field(), value()), &table);
        let (ne, _) = both(&comparison(1, field(), value()), &table);
        prop_assert_eq!(ne, eq.map(|eq| !eq));
        // A field against itself: unknown when null, else equal.
        prop_assert_eq!(both(&comparison(0, field(), field()), &table).0, if is_null { None } else { Some(true) });
        // `_is_null` is never unknown.
        let test = Expr::IsNull(Box::new(field()));
        prop_assert_eq!(both(&test, &table), (Some(is_null), Some(is_null)));
        prop_assert_eq!(both(&Expr::Not(Box::new(test)), &table), (Some(!is_null), Some(!is_null)));
        // `_in`: unknown on a null field, also with an empty list; else true or false.
        for literals in [vec![], vec![literal.clone()]] {
            let (in_list, in_sql) = both(&Expr::In(Box::new(field()), literals), &table);
            prop_assert_eq!(in_list.is_none(), is_null);
            prop_assert_eq!(in_list, in_sql);
        }
        prop_assert_eq!(both(&Expr::In(Box::new(field()), vec![]), &table).0, if is_null { None } else { Some(false) });
    }

    /// `_and`, `_or` and `_not` follow the table of spec 3.1 over the values of their parts.
    #[test]
    fn and_or_and_not_combine_three_values(parts in proptest::collection::vec(expr(), 0..4), table in session_table()) {
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let values: Vec<Option<bool>> = parts.iter().map(|part| truth(part, &row, &user)).collect();
        let and = if values.contains(&Some(false)) { Some(false) } else if values.contains(&None) { None } else { Some(true) };
        let or = if values.contains(&Some(true)) { Some(true) } else if values.contains(&None) { None } else { Some(false) };
        for (tree, expected) in [(Expr::And(parts.clone()), and), (Expr::Or(parts.clone()), or)] {
            prop_assert_eq!(truth(&tree, &row, &user), expected);
            prop_assert_eq!(from_sqlite(&db, &tree, &user), expected);
            let negated = Expr::Not(Box::new(tree));
            prop_assert_eq!(truth(&negated, &row, &user), expected.map(|value| !value));
            prop_assert_eq!(from_sqlite(&db, &negated, &user), expected.map(|value| !value));
        }
    }

    /// Review focus 5: a filter sees a hidden field as null, in SQL and in memory. The masked filter gives
    /// one answer in SQLite and in `eval`, and it is the answer of the plain filter on the masked row. The
    /// SQL is the form that a query runs (`from_query_sql`); the inline masked form must agree too.
    #[test]
    fn a_masked_filter_agrees_with_sqlite_and_with_the_filter_on_the_masked_row(
        filter in tree(false),
        rules in read_rules(),
        table in session_table(),
    ) {
        let collection = collection(&rules);
        let masked = collection.masked_filter(&filter);
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let in_memory = truth(&masked, &row, &user);
        prop_assert_eq!(from_query_sql(&db, &collection, &filter, &user), in_memory, "masked: {:?}", masked);
        prop_assert_eq!(from_sqlite(&db, &masked, &user), in_memory, "masked: {:?}", masked);
        prop_assert_eq!(in_memory, truth(&filter, &masked_row(&collection, &row, &user), &user), "masked: {:?}", masked);
        // A field is shown only when its read rule is true: an unknown rule hides it.
        for (column, rule) in FIELDS.iter().zip(&rules) {
            let shown = collection.visible_fields(&row, &user).contains(column);
            prop_assert_eq!(shown, rule.as_ref().is_none_or(|rule| truth(rule, &row, &user) == Some(true)));
        }
    }

    /// Review focus 1: a filter cannot probe a hidden value. Two rows that differ only in a field that is
    /// hidden in both give the same answer to any filter, in SQLite and in memory. It holds for every
    /// schema: a field read rule cannot name a field that has a read rule (the validator refuses it), so
    /// no rule can show or hide a field by a hidden value.
    #[test]
    fn two_rows_that_differ_only_in_a_hidden_field_give_one_answer_to_any_filter(
        filter in tree(false),
        rules in read_rules(),
        table in session_table(),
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
            prop_assert_eq!(truth(&masked, &row, &user), truth(&masked, &second_row, &user), "masked: {:?}", masked);
            prop_assert_eq!(
                from_query_sql(&db, &collection, &filter, &user),
                from_query_sql(&second_db, &collection, &filter, &user),
                "filter: {:?}",
                filter
            );
        }
    }

    /// `in` is the `or` of an `eq` with each literal, in both evaluators, on each of three values; its
    /// negation is the three-valued negation. An empty list is the exception: it is unknown on a null field
    /// (decision D8), and `_or` of no part is false.
    #[test]
    fn in_is_the_or_of_eq_with_each_literal(
        column in 0usize..8,
        // Texts only: the SQL of the list is one kind guard and SQL's `IN`; any other list is the OR of `eq`.
        literals in prop_oneof![
            1 => proptest::collection::vec(scalar(), 0..=5),
            2 => proptest::collection::vec(text(), 1..=5),
        ],
        table in table(),
    ) {
        let field = || Box::new(Expr::Field(FIELDS[column].to_string()));
        let in_list = Expr::In(field(), literals.clone());
        let empty = literals.is_empty();
        let or_of_eq = Expr::Or(literals.into_iter().map(|literal| Expr::Eq(field(), Box::new(Expr::Value(literal)))).collect());
        let (eval, sql) = both(&in_list, &table);
        if empty && matches!(table.cells[column], Scalar::Null) {
            prop_assert_eq!((eval, sql), (None, None));
        } else {
            prop_assert_eq!((eval, sql), both(&or_of_eq, &table));
        }
        prop_assert_eq!(eval, sql);
        prop_assert_eq!(both(&Expr::Not(Box::new(in_list)), &table), (eval.map(|v| !v), sql.map(|v| !v)));
    }
}

// ---- The change never allows more (null design, section 3.3) ----
//
// For each tree with no null literal, each row and each user: when the new result is true, the two-valued
// result of before is true. So a filter only loses rows, and an access rule can deny more and cannot allow more.
// This is the proof for a pure tree: a row rule without `_exists`, and each field rule. `tests/exists.rs` has
// the proof for a rule with `_exists` (`a_rule_with_exists_never_allows_more`). A filter on a field with a read rule is outside the claim (spec 3.3).

/// True when the tree holds a literal for which `test` is true.
fn has_literal(expr: &Expr, test: &dyn Fn(&Scalar) -> bool) -> bool {
    match expr {
        Expr::Value(value) => test(value),
        Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Masked { .. } | Expr::IsNull(_) => false,
        Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
            has_literal(a, test) || has_literal(b, test)
        }
        Expr::In(_, literals) => literals.iter().any(test),
        Expr::And(items) | Expr::Or(items) => items.iter().any(|item| has_literal(item, test)),
        Expr::Not(inner) => has_literal(inner, test),
    }
}

/// True when the tree holds a null literal, which `check` refuses.
fn has_null_literal(expr: &Expr) -> bool {
    has_literal(expr, &|value| matches!(value, Scalar::Null))
}

/// True for an integer that no double holds. Against a real field, such a literal compares as its nearest double
/// (`Expr::eval`); the two-valued reference of the proof is older than that rule and compares it exactly.
#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "the round trip tests whether a double holds the integer")]
fn not_a_double(value: &Scalar) -> bool {
    matches!(value, Scalar::Int(int) if (*int as f64) as i64 != *int || *int == i64::MAX)
}

/// A rule tree (with user values) that holds no null literal, and no integer literal that a double cannot hold.
fn checked_tree() -> impl Strategy<Value = Expr> {
    tree(true).prop_filter("no null literal, no integer that a double cannot hold", |expr| {
        !has_null_literal(expr) && !has_literal(expr, &not_a_double)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn a_tree_that_is_true_now_was_true_before(expr in checked_tree(), table in session_table()) {
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        if expr.eval(&row, &user) {
            prop_assert!(two_valued::eval_two_valued(&expr, &row, &user), "allowed only after the change: {:?}", expr);
        }
    }

    /// The step of the proof in spec 3.3: the two engines agree on each tree whose new value is not unknown.
    #[test]
    fn the_two_engines_agree_where_the_new_value_is_not_unknown(expr in checked_tree(), table in session_table()) {
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        if let Some(now) = truth(&expr, &row, &user) {
            prop_assert_eq!(two_valued::eval_two_valued(&expr, &row, &user), now, "{:?}", expr);
        }
    }
}

/// The generator must make trees that are true, false and unknown, and trees that were true and are unknown
/// now: a proof over trees that are never true, or that never lose a row, would pass and prove nothing.
#[test]
fn the_generator_of_the_proof_reaches_each_case() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut now_true, mut now_false, mut unknown, mut lost, mut seen) = (0, 0, 0, 0, 0);
    while seen < 2000 {
        let expr = tree(true).new_tree(&mut runner).unwrap().current();
        if has_null_literal(&expr) {
            continue;
        }
        seen += 1;
        let table = table().new_tree(&mut runner).unwrap().current();
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        match truth(&expr, &row, &user) {
            Some(true) => now_true += 1,
            Some(false) => now_false += 1,
            None => {
                unknown += 1;
                lost += usize::from(two_valued::eval_two_valued(&expr, &row, &user));
            }
        }
    }
    eprintln!("trees of the proof: {now_true} true, {now_false} false, {unknown} unknown, {lost} lost a row");
    assert!(now_true >= 100 && now_false >= 100 && unknown >= 50 && lost >= 10, "{now_true} {now_false} {unknown} {lost}");
}

/// An `in` of text literals only (one kind guard and SQL's `IN`) compares by bytes on the NOCASE columns `t` and `q`:
/// a literal that differs only in case does not match, in SQLite and in `eval`; the literal of the same case matches.
#[test]
fn an_in_of_texts_compares_by_bytes_on_a_nocase_column() {
    let alice = test_id("alice");
    for (column, stored_value, other_case) in [("t", "a".to_string(), "A".to_string()), ("q", alice_lower(), alice.clone())] {
        let index = FIELDS.iter().position(|field| *field == column).unwrap();
        let mut cells = vec![
            Scalar::Text("a".into()),
            Scalar::Int(0),
            Scalar::Real(0.0),
            Scalar::Bool(false),
            Scalar::Int(0),
            Scalar::Text(ENUM_VALUES[0].into()),
            Scalar::Text(alice.clone()),
            Scalar::Text(alice.clone()),
        ];
        cells[index] = Scalar::Text(stored_value.clone());
        let session = SessionValues::of(SessionKindValue::User, false);
        let table = Table { nullable: vec![false; FIELDS.len()], cells, user: alice.clone(), role: ROLES[0].to_string(), session };
        let in_list = |literals: &[&str]| {
            Expr::In(Box::new(Expr::Field(column.into())), literals.iter().map(|literal| Scalar::Text((*literal).into())).collect())
        };
        assert_eq!(both(&in_list(&[&other_case]), &table), (Some(false), Some(false)), "{column}: the other case");
        assert_eq!(both(&in_list(&[&other_case, "B"]), &table), (Some(false), Some(false)), "{column}: the other case in a list");
        assert_eq!(both(&in_list(&[&other_case, &stored_value]), &table), (Some(true), Some(true)), "{column}: the same case");
        let negated = Expr::Not(Box::new(in_list(&[&other_case])));
        assert_eq!(both(&negated, &table), (Some(true), Some(true)), "{column}: not in the other case");
    }
}

/// Spec 3.3 states the behavior of a filter on a field with a read rule: it can match more of the rows that
/// the user can already read, and the value stays hidden. This is not an access gain: the row rule decides
/// which rows the user reads, and Task 6 (test M3) shows on a real server that no row outside the read rule appears.
#[test]
fn a_filter_on_a_masked_field_can_match_more_and_shows_no_value() {
    let rule = Expr::Ne(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
    let text = |read: Option<Expr>| Field {
        field_type: FieldType::Text,
        required: false,
        default: None,
        read,
        write: None,
        derived: false,
        max_bytes: None,
    };
    let fields: BTreeMap<String, Field> = [("owner".to_string(), text(None)), ("secret".to_string(), text(Some(rule.clone())))].into();
    let collection = Collection { fields, indexes: Vec::new(), rules: Rules::default(), search: None };
    let row: Row = [("owner".to_string(), Value::Null), ("secret".to_string(), Value::from(Scalar::Text("s".into())))].into();
    let user = ferrobase_data::test_user(test_id("alice"), "member");
    let filter = Expr::IsNull(Box::new(Expr::Field("secret".into())));

    // The field was shown before and is hidden now.
    assert!(two_valued::eval_two_valued(&rule, &row, &user));
    assert!(!rule.eval(&row, &user));
    // The value is hidden.
    assert!(!collection.visible_fields(&row, &user).contains("secret"));
    assert!(!collection.project(&row, &user).contains_key("secret"));
    // The filter matches now, in memory and in SQL.
    assert!(collection.masked_filter(&filter).eval(&row, &user));
    let db = ferrobase_data::connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE x (owner TEXT, secret TEXT) STRICT; INSERT INTO x VALUES (NULL, 's');").unwrap();
    assert_eq!(from_query_sql(&db, &collection, &filter, &user), Some(true));
}

// ---- The shared vectors of the three evaluators (null design, section 9, proof 2) ----
//
// `Expr::eval`, the SQL of `Expr::to_sql` in SQLite, and the client's `holds`. The test makes 400 vectors from
// a deterministic generator and 36 written out (integers that no double holds, against a real field), checks that `eval` and SQLite agree on each, and compares them with the file that
// the client reads (`client/tests/null-vectors.test.ts`). To write the file after a change of the generator:
// `FERROBASE_WRITE_VECTORS=1 cargo test -p ferrobase-data --test integration expr_differential::the_vectors_file`.

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/null_vectors.json");
const VECTORS: usize = 400;

/// The largest integer that a JavaScript number holds exactly.
const MAX_SAFE: i64 = 9_007_199_254_740_991;

/// True for a literal that the client's number holds exactly, so that the client evaluates the same value.
fn client_safe(value: &Scalar) -> bool {
    match value {
        Scalar::Int(int) => (-MAX_SAFE..=MAX_SAFE).contains(int),
        Scalar::Real(real) => real.is_finite(),
        Scalar::Null | Scalar::Bool(_) | Scalar::Text(_) => true,
    }
}

/// True for a literal of a vector's tree. An integer that a JavaScript number does not hold is in: the client reads
/// it as its nearest double. The row's fields hold safe integers, and a real field compares an integer literal as its
/// nearest double, so the client and the server agree on it.
fn literal_fits(value: &Scalar) -> bool {
    matches!(value, Scalar::Int(_)) || client_safe(value)
}

/// The tree in the client's form (`client/src/protocol.ts`, `Expr`); `None` for a tree that the client cannot hold.
fn client_tree(expr: &Expr) -> Option<serde_json::Value> {
    let pair = |name: &str, a: &Expr, b: &Expr| Some(json!({ name: [client_tree(a)?, client_tree(b)?] }));
    let list = |items: &[Expr]| items.iter().map(client_tree).collect::<Option<Vec<_>>>();
    match expr {
        Expr::Field(name) => Some(json!({ "field": name })),
        Expr::Value(value) if literal_fits(value) => Some(json!({ "value": value })),
        Expr::Value(_) | Expr::User(_) | Expr::Session(_) | Expr::Masked { .. } => None,
        Expr::Eq(a, b) => pair("eq", a, b),
        Expr::Ne(a, b) => pair("ne", a, b),
        Expr::Lt(a, b) => pair("lt", a, b),
        Expr::Lte(a, b) => pair("lte", a, b),
        Expr::Gt(a, b) => pair("gt", a, b),
        Expr::Gte(a, b) => pair("gte", a, b),
        Expr::In(a, literals) if literals.iter().all(literal_fits) => {
            Some(json!({ "in": [client_tree(a)?, literals.iter().map(|literal| json!({ "value": literal })).collect::<Vec<_>>()] }))
        }
        Expr::In(..) => None,
        Expr::IsNull(a) => Some(json!({ "isNull": client_tree(a)? })),
        Expr::And(items) => Some(json!({ "and": list(items)? })),
        Expr::Or(items) => Some(json!({ "or": list(items)? })),
        Expr::Not(inner) => Some(json!({ "not": client_tree(inner)? })),
    }
}

#[test]
fn the_vectors_file_holds_what_eval_and_sqlite_give() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut vectors = Vec::new();
    let mut counts = [0usize; 3];
    // Vectors whose tree compares an integer that no double holds with the real field `r`, and whose row holds a real
    // in it: the case where the nearest double and the exact integer can differ.
    let mut inexact_against_real = 0usize;
    while vectors.len() < VECTORS {
        // A filter: no user value. A tree with a null literal or with two literals has no wire form; it is left out.
        let expr = tree(false).new_tree(&mut runner).unwrap().current();
        let table = table().new_tree(&mut runner).unwrap().current();
        let (Some(client), Ok(wire)) = (client_tree(&expr), write_condition(&expr)) else { continue };
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let row_json = serde_json::to_value(&row).unwrap();
        // The client's row holds numbers: leave out a row with an integer that a JavaScript number cannot hold.
        if row.values().any(|value| Scalar::try_from(value).is_ok_and(|scalar| !client_safe(&scalar))) {
            continue;
        }
        let value = truth(&expr, &row, &user);
        assert_eq!(from_sqlite(&db, &expr, &user), value, "{expr:?}");
        counts[match value {
            Some(true) => 0,
            Some(false) => 1,
            None => 2,
        }] += 1;
        inexact_against_real += usize::from(
            has_literal(&expr, &not_a_double) && expr.row_fields().contains("r") && matches!(row.get("r"), Some(Value::Real(_))),
        );
        vectors.push(json!({ "tree": client, "wire": wire, "row": row_json, "truth": value }));
    }
    // Written out: integers that no double holds (as a JavaScript client writes `4611686018427390976`) against reals
    // at and near their nearest doubles, by `eq`, `lt` and `in`.
    let reals = [4_611_686_018_427_390_976.0, 9_007_199_254_740_992.0, 9_007_199_254_740_994.0, 9_223_372_036_854_775_807.0];
    let integers = [4_611_686_018_427_391_000, 9_007_199_254_740_993, i64::MAX];
    for real in reals {
        for int in integers {
            let r = || Box::new(Expr::Field("r".into()));
            let literal = || Box::new(Expr::Value(Scalar::Int(int)));
            for expr in [Expr::Eq(r(), literal()), Expr::Lt(r(), literal()), Expr::In(r(), vec![Scalar::Int(int)])] {
                let cells = vec![
                    Scalar::Text("a".into()),
                    Scalar::Int(1),
                    Scalar::Real(real),
                    Scalar::Bool(true),
                    Scalar::Int(0),
                    Scalar::Text("a".into()),
                    Scalar::Text(parent_ids()[0].clone()),
                    Scalar::Text(parent_ids()[0].clone()),
                ];
                let session = SessionValues::of(SessionKindValue::User, false);
                let table =
                    Table { nullable: vec![false; FIELDS.len()], cells, user: user_ids()[0].clone(), role: ROLES[0].into(), session };
                let (db, row) = stored(&table);
                let user = user_of(&table);
                let value = truth(&expr, &row, &user);
                assert_eq!(from_sqlite(&db, &expr, &user), value, "{expr:?}");
                inexact_against_real += 1;
                let (client, wire) = (client_tree(&expr).unwrap(), write_condition(&expr).unwrap());
                vectors.push(json!({ "tree": client, "wire": wire, "row": serde_json::to_value(&row).unwrap(), "truth": value }));
            }
        }
    }
    assert!(counts.iter().all(|count| *count >= 40), "true, false, unknown: {counts:?}");
    assert!(inexact_against_real >= 10, "vectors with an integer that no double holds, against a real: {inexact_against_real}");
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    if std::env::var_os("FERROBASE_WRITE_VECTORS").is_some() {
        std::fs::write(FILE, &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(FILE).unwrap_or_default();
    assert!(
        on_disk == text,
        "tests/fixtures/null_vectors.json is not what the generator gives; write it with FERROBASE_WRITE_VECTORS=1 and commit it"
    );
}
