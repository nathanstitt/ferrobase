//! `Expr::eval` and SQLite must give the same answer for every tree and every row.
use ferrobase_data::{Expr, Row, Scalar, User, Value};
use proptest::prelude::*;

const FIELDS: &[&str] = &["t", "n", "r", "b"];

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
        ]
        .prop_map(Scalar::Real),
        prop_oneof![Just(""), Just("1"), Just("a"), Just("A"), Just("B"), Just("alice"), Just("ALICE"), Just("é"), Just("x'y")]
            .prop_map(|s| Scalar::Text(s.to_string())),
    ]
}

fn operand() -> impl Strategy<Value = Expr> {
    prop_oneof![
        proptest::sample::select(FIELDS).prop_map(|f| Expr::Field(f.to_string())),
        Just(Expr::User("id".to_string())),
        scalar().prop_map(Expr::Value),
    ]
}

fn expr() -> impl Strategy<Value = Expr> {
    let comparison = (operand(), operand(), 0u8..6).prop_map(|(a, b, op)| {
        let (a, b) = (Box::new(a), Box::new(b));
        match op {
            0 => Expr::Eq(a, b),
            1 => Expr::Ne(a, b),
            2 => Expr::Lt(a, b),
            3 => Expr::Lte(a, b),
            4 => Expr::Gt(a, b),
            _ => Expr::Gte(a, b),
        }
    });
    comparison.prop_recursive(3, 16, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::And),
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::Or),
            inner.prop_map(|e| Expr::Not(Box::new(e))),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn eval_agrees_with_sqlite(expr in expr(), t in scalar(), n in scalar(), r in scalar(), b in scalar()) {
        // each column holds a value of its own type, or null, as a real table does
        let t = if matches!(t, Scalar::Text(_)) { t } else { Scalar::Null };
        let n = if matches!(n, Scalar::Int(_)) { n } else { Scalar::Null };
        let r = if matches!(r, Scalar::Real(_)) { r } else { Scalar::Null };
        let b = if let Scalar::Bool(value) = b { Scalar::Int(i64::from(value)) } else { Scalar::Null };
        let row: Row = [("t", t.clone()), ("n", n.clone()), ("r", r.clone()), ("b", b.clone())]
            .into_iter().map(|(k, v)| (k.to_string(), Value::from(v))).collect();
        let user = User { id: "alice".into() };

        let db = rusqlite::Connection::open_in_memory().unwrap();
        // A declared collation must not change a comparison: the rules compare text by bytes.
        db.execute_batch("CREATE TABLE x (t TEXT COLLATE NOCASE, n INTEGER, r REAL, b INTEGER)").unwrap();
        db.execute("INSERT INTO x VALUES (?, ?, ?, ?)", rusqlite::params![t, n, r, b]).unwrap();
        let (sql, params) = expr.to_sql(&user);
        let from_sqlite: Option<i64> = db
            .query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0))
            .unwrap();

        prop_assert_eq!(from_sqlite, Some(i64::from(expr.eval(&row, &user))), "sql: {}", sql);
    }
}
