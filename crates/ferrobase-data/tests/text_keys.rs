//! The SQL functions `fold` and `natural` (`ferrobase_data::text_keys`): the shared vectors of
//! `client/tests/fixtures/text-keys.json` (the JS tests read the same file), the order that `natural` gives, and a
//! raw statement of server code that calls them. One test generates the fold table of the client from the same
//! Unicode data.
use std::fmt::Write as _;

use crate::support;

use ferrobase_data::{Database, Options, Origin, PackageName, Schema, SqlValue, connection};
use rusqlite::Connection;

/// The one vector file of the Rust and the JS tests.
const VECTORS: &str = include_str!("../../../client/tests/fixtures/text-keys.json");

/// The pairs of `section`: each side is a text or `null`.
fn pairs(section: &str) -> Vec<(Option<String>, Option<String>)> {
    let vectors: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
    let list = vectors[section].as_array().unwrap_or_else(|| panic!("no section {section}"));
    let side = |value: &serde_json::Value| match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) => Some(text.clone()),
        other => panic!("{section}: {other:?} is not a text or null"),
    };
    list.iter()
        .map(|pair| {
            let pair = pair.as_array().unwrap();
            assert_eq!(pair.len(), 2, "{section}: {pair:?}");
            (side(&pair[0]), side(&pair[1]))
        })
        .collect()
}

/// `function(input)` in SQL, `None` for NULL.
fn call(conn: &Connection, function: &str, input: Option<&str>) -> Option<String> {
    let text = match function {
        "fold" => "SELECT fold(?1)",
        "natural" => "SELECT natural(?1)",
        other => panic!("{other}"),
    };
    conn.query_row(text, [input], |r| r.get(0)).unwrap_or_else(|error| panic!("{function}({input:?}): {error}"))
}

#[test]
fn the_shared_vectors_hold_in_sqlite() {
    let conn = connection::open_in_memory().unwrap();
    for function in ["fold", "natural"] {
        let vectors = pairs(function);
        assert!(!vectors.is_empty(), "{function}");
        for (input, output) in vectors {
            assert_eq!(call(&conn, function, input.as_deref()), output, "{function}({input:?})");
        }
    }
    let number: String = conn.query_row("SELECT fold(12)", [], |r| r.get(0)).unwrap();
    assert_eq!(number, "12");
    let number: String = conn.query_row("SELECT natural(12)", [], |r| r.get(0)).unwrap();
    assert_eq!(number, "0212");
    let blob: String = conn.query_row("SELECT fold(CAST('ẞ' AS BLOB))", [], |r| r.get(0)).unwrap();
    assert_eq!(blob, "ss");
    let error = conn.query_row("SELECT fold(x'ff')", [], |r| r.get::<_, String>(0)).unwrap_err();
    assert!(error.to_string().contains("UTF-8"), "{error}");
    let order = pairs("order");
    assert!(!order.is_empty());
    for (a, b) in order {
        let less: bool = conn.query_row("SELECT natural(?1) < natural(?2)", [a.as_deref(), b.as_deref()], |r| r.get(0)).unwrap();
        assert!(less, "natural({a:?}) < natural({b:?})");
    }
}

/// A real argument fails, as a blob that is not UTF-8 does: Rust, SQLite and JS each write a real as other text, so
/// the caller casts it first.
#[test]
fn a_real_argument_fails() {
    let conn = connection::open_in_memory().unwrap();
    for text in ["SELECT fold(1.5)", "SELECT natural(1e20)"] {
        let error = conn.query_row(text, [], |r| r.get::<_, String>(0)).unwrap_err();
        assert!(error.to_string().contains("CAST"), "{text}: {error}");
    }
    let cast: String = conn.query_row("SELECT natural(CAST(1.5 AS TEXT))", [], |r| r.get(0)).unwrap();
    assert_eq!(cast, "011.015");
}

/// Both functions are deterministic and innocuous (the flags of `pragma_function_list`).
#[test]
fn both_functions_are_deterministic_and_innocuous() {
    const DETERMINISTIC: i64 = 0x800;
    const INNOCUOUS: i64 = 0x0020_0000;
    let conn = connection::open_in_memory().unwrap();
    for function in ["fold", "natural"] {
        let flags: i64 = conn.query_row("SELECT flags FROM pragma_function_list WHERE name = ?1", [function], |r| r.get(0)).unwrap();
        assert_eq!(flags & DETERMINISTIC, DETERMINISTIC, "{function}: {flags:#x}");
        assert_eq!(flags & INNOCUOUS, INNOCUOUS, "{function}: {flags:#x}");
    }
}

/// An index on `natural(x)` works with `trusted_schema` off, which allows only innocuous functions in the schema.
#[test]
fn an_index_on_natural_works_with_an_untrusted_schema() {
    let conn = connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA trusted_schema = OFF; CREATE TABLE t (x TEXT); CREATE INDEX t_natural ON t (natural(x));").unwrap();
    for x in ["A-10", "A-2"] {
        conn.execute("INSERT INTO t (x) VALUES (?1)", [x]).unwrap();
    }
    let first: String = conn.query_row("SELECT x FROM t ORDER BY natural(x) LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(first, "A-2");
}

/// The Rust functions give the keys of the shared vectors too (a `null` vector is SQL only).
#[test]
fn the_rust_functions_give_the_shared_vectors() {
    type Key = fn(&str) -> String;
    let functions: [(&str, Key); 2] = [("fold", ferrobase_data::text_keys::fold), ("natural", ferrobase_data::text_keys::natural)];
    for (name, function) in functions {
        for (input, output) in pairs(name) {
            if let (Some(input), Some(output)) = (input, output) {
                assert_eq!(function(&input), output, "{name}({input:?})");
            }
        }
    }
}

/// The fold table of the client: `fold` of `client/src/text.ts` maps each code point through it.
const FOLD_TABLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../client/src/text-fold-table.ts");

/// The text of `client/src/text-fold-table.ts`: one entry for each Unicode scalar value that the default case fold
/// changes, in code point order. Each text is written as `\u{…}` escapes, so the file is ASCII.
fn fold_table() -> String {
    let mut text = String::from(
        "// Generated by `the_js_fold_table_is_the_generation_of_caseless` in `crates/ferrobase-data/tests/text_keys.rs`\n\
         // from the Unicode data of the `caseless` crate (the server's `fold`). Do not edit: write it again with\n\
         // FERROBASE_WRITE_FOLD_TABLE=1. Each entry is a code point that the default case fold changes, and its fold.\n\
         export const foldTable: ReadonlyMap<number, string> = new Map([\n",
    );
    let mut count = 0;
    for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
        let folded = caseless::default_case_fold_str(c.encode_utf8(&mut [0; 4]));
        if folded.chars().eq(std::iter::once(c)) {
            continue;
        }
        write!(text, "    [0x{:x}, '", u32::from(c)).unwrap();
        for f in folded.chars() {
            write!(text, "\\u{{{:x}}}", u32::from(f)).unwrap();
        }
        text.push_str("'],\n");
        count += 1;
    }
    assert!(count > 1000, "the default case fold changes {count} code points");
    text.push_str("])\n");
    text
}

#[test]
fn the_js_fold_table_is_the_generation_of_caseless() {
    let text = fold_table();
    if std::env::var_os("FERROBASE_WRITE_FOLD_TABLE").is_some() {
        std::fs::write(FOLD_TABLE, &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(FOLD_TABLE).unwrap_or_default();
    assert!(
        on_disk == text,
        "client/src/text-fold-table.ts is not what the generator gives; write it with FERROBASE_WRITE_FOLD_TABLE=1 and commit it"
    );
}

#[test]
fn order_by_natural_sorts_numbers_by_value() {
    let conn = connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE t (x TEXT)").unwrap();
    for x in ["A-10", "A-2", "a-1", "A-02"] {
        conn.execute("INSERT INTO t (x) VALUES (?1)", [x]).unwrap();
    }
    let sorted: Vec<String> =
        conn.prepare("SELECT x FROM t ORDER BY natural(x), x").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    // `A-02` and `A-2` have the same key: the second term (`x`, by bytes) puts `A-02` first.
    assert_eq!(sorted, vec!["a-1", "A-02", "A-2", "A-10"]);
}

#[test]
fn db_sql_can_call_fold_and_natural() {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), r#"{"formatVersion": 6, "collections": {}}"#).unwrap();
    let ddl = support::ddl(&schema);
    let db =
        Database::open(&dir.path().join("data"), schema, Options { durability: ferrobase_data::Durability::Off, ..Options::default() })
            .unwrap();
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let origin = Origin { request_id: "text-keys".into(), caller: None, depth: 0, chain: Vec::new(), mark: None };
    let rows =
        db.sql(origin, "SELECT fold(?) AS f, natural(?) AS n", &[SqlValue::Text("Straße".into()), SqlValue::Text("A-007".into())]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("f"), Some(&serde_json::Value::from("strasse")));
    assert_eq!(rows[0].get("n"), Some(&serde_json::Value::from("a-017")));
}
