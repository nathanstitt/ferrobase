//! A differential test of the normal form against the bundled SQLite: an expression and its normal form
//! give the same result on every sample row, and two expressions with one normal form do too. This is
//! the guard against a false equality from normalization.
use ferrobase_migrate::lex::normalize;
use rusqlite::{Connection, types::Value};

fn sample() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(
        r#"CREATE TABLE r (x INTEGER, y TEXT, "key" INTEGER, z REAL);
           INSERT INTO r VALUES (0, 'a', 1, 0.5), (1, 'ab', -2, -1.5), (5, NULL, NULL, NULL), (NULL, 'b%', 3, 2.0), (-3, '', 0, 1e10);"#,
    )
    .expect("sample");
    conn
}

// Allowed text built from a variable in this file: the expression is the input of the normal-form code under test, and
// SQLite evaluates the same text, to compare the two.
fn results(conn: &Connection, expression: &str) -> Vec<Value> {
    let mut statement =
        conn.prepare(&format!("SELECT {expression}\nFROM r ORDER BY rowid")).unwrap_or_else(|e| panic!("{expression}: {e}"));
    statement.query_map([], |r| r.get(0)).expect("query").collect::<Result<_, _>>().expect("rows")
}

/// Pairs with one normal form.
const EQUAL: [(&str, &str); 26] = [
    ("x IN (0,1)", "((x in (0, 1)))"),
    ("x + 1 > 0", "x+1>0"),
    ("key + 1 > 0", "KEY+1 > 0"),
    ("x - -1", "x- -1"),
    ("-x", "- x"),
    ("x * -2", "x*-2"),
    ("x == 1", "x = 1"),
    ("x <> 1", "x != 1"),
    ("y || 'a'", "y||'a'"),
    ("y IS NULL", "y is null"),
    ("x BETWEEN 1 AND 3", "x between 1 and 3"),
    ("CASE WHEN x > 1 THEN -1 ELSE +2 END", "case when x>1 then - 1 else 2 end"),
    ("length(y) > 1", "LENGTH ( y ) > 1"),
    ("json_valid(y)", "JSON_VALID( y )"),
    ("x IS NOT NULL AND x > 0", "(x is not null and x > 0)"),
    ("x IN (-1, +2)", "x in (- 1, 2)"),
    ("CAST(x AS TEXT)", "cast ( x as text )"),
    ("coalesce(x, -1)", "COALESCE(x,-1)"),
    ("NOT -x", "not - x"),
    ("x--1", "x -- a comment"),
    ("abs(-x) % 2", "ABS(- x)%2"),
    ("y LIKE 'a%'", "y like 'a%'"),
    ("z / 2", "z/2"),
    ("x << 1 | 4", "x<<1|4"),
    ("`x` + [key]", "\"x\" + \"key\""),
    ("NULL - 1", "null-1"),
];

/// Pairs with different normal forms (most of them also mean different things).
const DIFFERENT: [(&str, &str); 16] = [
    ("x - 1", "x - -1"),
    ("key + 1", "key"),
    ("x > 0 OR y = 'b'", "(x > 0) OR (y = 'b')"),
    ("y = 'A'", "y = 'a'"),
    ("y = \"A\"", "y = 'A'"),
    ("x IN (0, 1)", "x IN (0, 1, 2)"),
    ("x IN (0, 1)", "x = 0 OR x = 1"),
    ("x + 1 * 2", "(x + 1) * 2"),
    ("-x", "x"),
    ("~x", "x"),
    ("x >> 1", "x > 1"),
    ("y LIKE 'a%'", "y GLOB 'a%'"),
    ("x IS NULL", "x IS NOT NULL"),
    ("z", "z + 0"),
    ("\"order\"", "y"),
    ("x - -1", "x--1"),
];

#[test]
fn an_expression_and_its_normal_form_give_the_same_results() {
    let conn = sample();
    for expression in EQUAL.iter().chain(&DIFFERENT).flat_map(|(a, b)| [*a, *b]) {
        let normal = normalize(expression).expect("normalize");
        // A double-quoted name that is no column of `r` is an error, as double-quoted text is off (decision 33 of the
        // 1d spec): SQLite refuses both forms.
        if ["\"order\"", "\"A\""].iter().any(|name| expression.contains(name)) {
            for sql in [expression, normal.as_str()] {
                assert!(conn.prepare(&format!("SELECT {sql} FROM r")).is_err(), "{sql} names no column and must be refused");
            }
            continue;
        }
        assert_eq!(results(&conn, &normal), results(&conn, expression), "{expression} -> {normal}");
    }
}

#[test]
fn pairs_with_one_normal_form_give_the_same_results() {
    let conn = sample();
    for (a, b) in EQUAL {
        assert_eq!(normalize(a).expect("a"), normalize(b).expect("b"), "{a} | {b}");
        assert_eq!(results(&conn, a), results(&conn, b), "{a} | {b}");
    }
}

#[test]
fn pairs_with_different_normal_forms_stay_different() {
    for (a, b) in DIFFERENT {
        assert_ne!(normalize(a).expect("a"), normalize(b).expect("b"), "{a} | {b}");
    }
}
