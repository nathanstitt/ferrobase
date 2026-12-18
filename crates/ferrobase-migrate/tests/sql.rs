//! `sql::literal` and `sql::ident`: every literal round-trips through the bundled SQLite, as a value of
//! a `SELECT` and as a column `DEFAULT` of a `STRICT` table, and is already in normal form.
use ferrobase_data::Value;
use ferrobase_migrate::{
    lex::normalize,
    sql::{LiteralError, ident, literal},
};
use proptest::prelude::*;
use rusqlite::types::Value as Sql;

/// `SELECT <literal>, typeof(<literal>)`.
// Allowed text built from a variable in this file: each statement embeds a literal, an identifier or a column type
// that the SQL writer under test produced, and SQLite reads it back as the product's SQL is read.
fn select(literal: &str) -> (Sql, String) {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.query_row(&format!("SELECT {literal}, typeof({literal})"), [], |r| Ok((r.get(0)?, r.get(1)?))).expect("select")
}

/// The value that a row gets from `DEFAULT <literal>` in a `STRICT` column of `sql_type`.
fn default(sql_type: &str, literal: &str) -> Sql {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(&format!(
        "CREATE TABLE t (k INTEGER PRIMARY KEY, v {sql_type} DEFAULT {literal}) STRICT; INSERT INTO t (k) VALUES (1);"
    ))
    .expect("create");
    conn.query_row("SELECT v FROM t", [], |r| r.get(0)).expect("select")
}

fn lit(value: &Value) -> String {
    literal(value).expect("literal")
}

fn assert_text_round_trips(text: &str) {
    let sql = lit(&Value::Text(text.to_string()));
    assert_eq!(select(&sql), (Sql::Text(text.to_string()), "text".to_string()), "{sql}");
    assert_eq!(default("TEXT", &sql), Sql::Text(text.to_string()), "{sql}");
    assert_eq!(normalize(&sql).expect("normalize"), sql);
}

#[test]
fn text_round_trips_with_quotes_comment_marks_and_other_scripts() {
    for text in ["", "it's", "\"q\"", "a;b", "-- not a comment", "/* not a comment */", "two\nlines", "Grüße, 東京", "''", "\\"] {
        assert_text_round_trips(text);
    }
    assert_eq!(lit(&Value::Text("it's".into())), "'it''s'");
}

#[test]
fn text_with_nul_is_refused() {
    assert_eq!(literal(&Value::Text("a\0b".into())), Err(LiteralError::Nul));
}

#[test]
fn integers_round_trip_up_to_both_ends() {
    for int in [0, 1, -1, 42, i64::MIN, i64::MIN + 1, i64::MAX] {
        let sql = lit(&Value::Int(int));
        assert_eq!(sql, int.to_string());
        assert_eq!(select(&sql), (Sql::Integer(int), "integer".to_string()), "{sql}");
        assert_eq!(default("INTEGER", &sql), Sql::Integer(int), "{sql}");
        assert_eq!(normalize(&sql).expect("normalize"), sql);
    }
}

/// The value that a `STRICT` REAL column stores for a bound `f64`: the oracle for a default. A REAL
/// column does not keep the sign of zero (SQLite stores an integral real as an integer in the record).
fn stored_real(real: f64) -> f64 {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t (v REAL) STRICT").expect("create");
    conn.execute("INSERT INTO t VALUES (?1)", [real]).expect("insert");
    conn.query_row("SELECT v FROM t", [], |r| r.get(0)).expect("select")
}

fn assert_real_round_trips(real: f64) {
    let sql = lit(&Value::Real(real));
    let (value, kind) = select(&sql);
    assert_eq!(kind, "real", "{sql}");
    let Sql::Real(back) = value else { panic!("{sql} gave {value:?}") };
    assert_eq!(back.to_bits(), real.to_bits(), "{sql}");
    let Sql::Real(stored) = default("REAL", &sql) else { panic!("{sql}: the default is not a real") };
    assert_eq!(stored.to_bits(), stored_real(real).to_bits(), "{sql} as a default");
    assert_eq!(normalize(&sql).expect("normalize"), sql);
}

#[test]
fn reals_round_trip_exactly_and_read_as_reals() {
    for real in [0.0, -0.0, 1.0, -1.5, 0.1, 1e300, 5e-324, f64::MAX, f64::MIN, f64::MIN_POSITIVE, 1e16, 123_456_789.123, 2.0f64.powi(53)] {
        assert_real_round_trips(real);
    }
    assert_eq!(lit(&Value::Real(1.0)), "1.0");
    assert_eq!(lit(&Value::Real(0.1)), "0.1");
    assert_eq!(lit(&Value::Real(-2.5)), "-2.5");
    assert_eq!(lit(&Value::Real(-0.0)), "-0.0");
}

#[test]
fn a_real_that_sqlite_misreads_in_short_form_is_written_as_another_decimal_text() {
    // SQLite 3.50.2 reads "-1.062975282999931e-308" one unit off (found by the property test below).
    let real = f64::from_bits(9_225_523_522_779_667_430);
    let short = format!("{real:?}");
    let (misread, _) = select(&short);
    assert_ne!(misread, Sql::Real(real), "SQLite now reads {short} exactly; the fallback may no longer be needed");
    let sql = lit(&Value::Real(real));
    assert_ne!(sql, short);
    assert!(sql.starts_with('-') && !sql.contains(' '), "one literal, not an expression: {sql}");
    assert_real_round_trips(real);
    assert_real_round_trips(f64::from_bits(1)); // the smallest subnormal
    assert_real_round_trips(f64::MAX);
}

#[test]
fn a_real_literal_is_one_operand_in_a_larger_expression() {
    let real = f64::from_bits(9_225_523_522_779_667_430);
    let sql = lit(&Value::Real(real));
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let twice: f64 = conn.query_row(&format!("SELECT 2 * {sql}"), [], |r| r.get(0)).expect("select");
    assert_eq!(twice.to_bits(), (2.0 * real).to_bits());
}

#[test]
fn a_negative_zero_keeps_its_sign_as_a_value_and_loses_it_in_a_real_column() {
    let (value, _) = select(&lit(&Value::Real(-0.0)));
    let Sql::Real(back) = value else { panic!("{value:?}") };
    assert!(back.is_sign_negative());
    assert!(stored_real(-0.0).is_sign_positive(), "a SQLite fact: a REAL column stores -0.0 as 0");
}

#[test]
fn nan_and_infinities_are_refused() {
    for real in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(literal(&Value::Real(real)), Err(LiteralError::NotFinite(_))), "{real}");
    }
}

#[test]
fn booleans_are_zero_and_one() {
    assert_eq!(lit(&Value::Bool(false)), "0");
    assert_eq!(lit(&Value::Bool(true)), "1");
    assert_eq!(select("1"), (Sql::Integer(1), "integer".to_string()));
}

#[test]
fn null_is_null() {
    assert_eq!(lit(&Value::Null), "NULL");
    assert_eq!(select("NULL"), (Sql::Null, "null".to_string()));
    assert_eq!(normalize("NULL").expect("normalize"), "NULL");
}

#[test]
fn json_is_its_compact_text_quoted() {
    let json: serde_json::Value = serde_json::from_str(r#"{ "a": [1, 2.50, "it's"], "b": null }"#).expect("json");
    let sql = lit(&Value::Json(json.clone()));
    assert_eq!(sql, r#"'{"a":[1,2.50,"it''s"],"b":null}'"#);
    assert_eq!(select(&sql), (Sql::Text(json.to_string()), "text".to_string()));
    assert_eq!(default("TEXT", &sql), Sql::Text(json.to_string()));
    assert_eq!(normalize(&sql).expect("normalize"), sql);
}

#[test]
fn ident_quotes_any_name() {
    assert_eq!(ident("notes"), "\"notes\"");
    assert_eq!(ident("a\"b"), "\"a\"\"b\"");
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for name in ["a\"b", "select", "two words", "x\"\"y"] {
        conn.execute_batch(&format!("CREATE TABLE {} ({} TEXT)", ident(name), ident(name))).expect("create");
        let column: String =
            conn.query_row("SELECT name FROM pragma_table_info(?1)", [name], |r| r.get(0)).expect("the table exists by that name");
        assert_eq!(column, name);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn any_finite_real_round_trips(bits in any::<u64>()) {
        let real = f64::from_bits(bits);
        prop_assume!(real.is_finite());
        assert_real_round_trips(real);
    }

    #[test]
    fn any_integer_round_trips(int in any::<i64>()) {
        let sql = lit(&Value::Int(int));
        prop_assert_eq!(select(&sql), (Sql::Integer(int), "integer".to_string()));
        prop_assert_eq!(normalize(&sql).expect("normalize"), sql);
    }

    #[test]
    fn any_text_without_nul_round_trips(text in "[^\u{0}]{0,20}") {
        assert_text_round_trips(&text);
    }
}

/// `ALTER TABLE ADD COLUMN v REAL NOT NULL DEFAULT <literal>` on a `STRICT` table with one row, and the
/// value that the row gets.
fn add_column_default(literal: &str) -> rusqlite::Result<f64> {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t (k INTEGER PRIMARY KEY) STRICT; INSERT INTO t (k) VALUES (1);").expect("create");
    conn.execute_batch(&format!("ALTER TABLE t ADD COLUMN v REAL NOT NULL DEFAULT {literal}"))?;
    conn.query_row("SELECT v FROM t", [], |r| r.get(0))
}

#[test]
fn add_column_takes_a_plain_literal_and_refuses_an_arithmetic_default_on_a_table_with_rows() {
    assert_eq!(add_column_default("-1.5").expect("plain literal"), -1.5);
    let error = add_column_default("(5.0 / 4)").expect_err("an arithmetic expression");
    assert!(error.to_string().contains("non-constant default"), "{error}");
}

#[test]
fn every_real_literal_is_a_legal_add_column_default() {
    for bits in [9_225_523_522_779_667_430u64, 1, f64::MAX.to_bits(), 0.1f64.to_bits(), (-2.5f64).to_bits()] {
        let real = f64::from_bits(bits);
        let sql = lit(&Value::Real(real));
        let stored = add_column_default(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(stored.to_bits(), stored_real(real).to_bits(), "{sql}");
    }
}

#[test]
fn how_many_random_reals_need_more_than_the_shortest_form() {
    // A fixed xorshift sequence of 500 finite doubles, as in the property test above.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let (mut total, mut longer) = (0, 0);
    while total < 500 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let real = f64::from_bits(state);
        if !real.is_finite() {
            continue;
        }
        total += 1;
        let sql = literal(&Value::Real(real)).unwrap_or_else(|e| panic!("{real:e}: {e}"));
        if sql != format!("{real:?}") {
            longer += 1;
        }
        assert_real_round_trips(real);
    }
    println!("{longer} of {total} random doubles need a text other than the shortest form; none is not representable");
}
