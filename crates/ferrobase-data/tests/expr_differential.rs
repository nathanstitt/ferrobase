//! `Expr::eval` and SQLite must give the same answer for every tree and every row, also for nulls.
use ferrobase_data::{Expr, Row, Scalar, User, Value};
use proptest::prelude::*;

/// The columns: text, int, real, bool, date, enum. Each is nullable or not at random.
const FIELDS: &[&str] = &["t", "n", "r", "b", "d", "e"];

const ENUM_VALUES: &[&str] = &["a", "B", "draft", "é"];

const MAX_DATE: i64 = 8_640_000_000_000_000;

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
        (-5i32..5).prop_map(|i| Scalar::Real(f64::from(i) / 2.0)),
        prop_oneof![
            Just(9007199254740992.0f64),
            Just(9007199254740994.0),
            Just(-9007199254740994.0),
            Just(9.3e18),
            Just(-9.3e18),
            Just(9223372036854775807.0),
            Just(8.64e15),
        ]
        .prop_map(Scalar::Real),
        prop_oneof![
            Just(""),
            Just("1"),
            Just("a"),
            Just("A"),
            Just("B"),
            Just("alice"),
            Just("ALICE"),
            Just("é"),
            Just("x'y"),
            Just("draft")
        ]
        .prop_map(|s| Scalar::Text(s.to_string())),
    ]
}

fn operand() -> impl Strategy<Value = Expr> {
    prop_oneof![
        proptest::sample::select(FIELDS).prop_map(|f| Expr::Field(f.to_string())),
        Just(Expr::User("id".to_string())),
        scalar().prop_map(Expr::Value),
        Just(Expr::Value(Scalar::Null)),
    ]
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

fn expr() -> impl Strategy<Value = Expr> {
    let leaf = (operand(), operand(), 0u8..6).prop_map(|(a, b, op)| comparison(op, a, b));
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
        "t" => scalar().prop_filter("text", |s| matches!(s, Scalar::Text(_))).boxed(),
        "n" => scalar().prop_filter("int", |s| matches!(s, Scalar::Int(_))).boxed(),
        "r" => scalar().prop_filter("real", |s| matches!(s, Scalar::Real(_))).boxed(),
        // a bool is stored as 0 or 1, and a row holds it as an integer read back from SQLite
        "b" => any::<bool>().prop_map(|b| Scalar::Int(i64::from(b))).boxed(),
        "d" => prop_oneof![(-MAX_DATE..=MAX_DATE), Just(MAX_DATE), Just(-MAX_DATE), Just(0i64), (-5i64..5)].prop_map(Scalar::Int).boxed(),
        _ => proptest::sample::select(ENUM_VALUES).prop_map(|s| Scalar::Text(s.to_string())).boxed(),
    };
    (any::<bool>(), proptest::bool::weighted(0.4), value)
        .prop_map(|(nullable, null, value)| (nullable, if nullable && null { Scalar::Null } else { value }))
        .boxed()
}

/// A one-row table: for each column of `FIELDS`, whether it is nullable and its value.
#[derive(Debug, Clone)]
struct Table {
    nullable: Vec<bool>,
    cells: Vec<Scalar>,
}

fn table() -> impl Strategy<Value = Table> {
    FIELDS.iter().map(|column| cell(column)).collect::<Vec<_>>().prop_map(|columns| {
        let (nullable, cells) = columns.into_iter().unzip();
        Table { nullable, cells }
    })
}

/// The DDL: `STRICT`, as the generator writes it; a column is `NOT NULL` when it is not nullable.
/// A declared collation must not change a comparison: the rules compare text by bytes.
fn ddl(nullable: &[bool]) -> String {
    let columns = [
        "t TEXT COLLATE NOCASE",
        "n INTEGER",
        "r REAL",
        "b INTEGER CHECK (b IN (0, 1))",
        "d INTEGER",
        "e TEXT CHECK (e IN ('a', 'B', 'draft', 'é'))",
    ];
    let columns: Vec<String> = columns
        .iter()
        .zip(nullable)
        .map(|(column, null)| if *null { (*column).to_string() } else { format!("{column} NOT NULL") })
        .collect();
    format!("CREATE TABLE x ({}) STRICT", columns.join(", "))
}

/// The value that `eval` and SQLite give for `expr` on the table's row. Panics when the SQL gives NULL.
fn both(expr: &Expr, table: &Table) -> (bool, bool) {
    let row: Row = FIELDS.iter().zip(&table.cells).map(|(k, v)| (k.to_string(), Value::from(v.clone()))).collect();
    let user = User { id: "alice".into() };
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&ddl(&table.nullable)).unwrap();
    db.execute("INSERT INTO x VALUES (?, ?, ?, ?, ?, ?)", rusqlite::params_from_iter(&table.cells)).unwrap();
    let (sql, params) = expr.to_sql(&user);
    let from_sqlite: Option<i64> =
        db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    let from_sqlite = from_sqlite.unwrap_or_else(|| panic!("the SQL gave NULL: {sql}"));
    assert!(from_sqlite == 0 || from_sqlite == 1, "the SQL gave {from_sqlite}: {sql}");
    (expr.eval(&row, &user), from_sqlite == 1)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn eval_agrees_with_sqlite(expr in expr(), table in table()) {
        let (from_eval, from_sqlite) = both(&expr, &table);
        prop_assert_eq!(from_sqlite, from_eval, "expr: {:?}", expr);
    }

    /// Two-valued null: `eq(field, null)` is true exactly for NULL; `eq(field, value)` is false for NULL;
    /// `ne` is the negation of `eq`; an ordering with NULL on either side is false; `not` of a false comparison is true.
    #[test]
    fn null_is_two_valued_in_both_evaluators(column in 0usize..6, literal in scalar(), op in 2u8..6, table in table()) {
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
