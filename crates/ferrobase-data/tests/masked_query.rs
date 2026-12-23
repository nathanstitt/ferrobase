//! The SQL of a query whose filter names fields with read rules: each such field's rule is in the SQL
//! once (a derived table gives the masked value of the field as a column), so a large legal filter stays
//! far below SQLite's limit on bound values, and a filter whose SQL would bind too many values is
//! refused with `invalid_expression` before it runs.
use std::path::Path;

use ferrobase_data::{
    CollectionName, Database, Expr, ExprError, Op, Options, PackageName, QueryError, Row, RowId, Schema, User, Value, test_id,
};
use serde_json::json;

use crate::support;

/// The literals `s0` to `s<n-1>`, as compiled literals.
fn texts(n: usize) -> Vec<serde_json::Value> {
    (0..n).map(|i| json!(format!("s{i}"))).collect()
}

/// `items`: `f` is readable when `status` is one of 40 texts (a rule that reads the row); `g0` to
/// `g<wide-1>` are readable when `level` is one of the 100 numbers 0 to 99. An `in` of numbers binds about
/// 6 values for each literal (the kind guard of `eq` and the integer-or-real form of an integer); an `in`
/// of texts binds one value for each literal.
fn schema(wide: usize) -> Schema {
    let mut fields = serde_json::Map::new();
    fields.insert("status".into(), json!({ "type": "text", "required": true }));
    fields.insert("level".into(), json!({ "type": "int", "required": false }));
    fields.insert("f".into(), json!({ "type": "int", "required": false, "read": { "status": { "_in": texts(40) } } }));
    let numbers: Vec<serde_json::Value> = (0..100).map(|number| json!(number)).collect();
    for i in 0..wide {
        fields.insert(format!("g{i}"), json!({ "type": "int", "required": false, "read": { "level": { "_in": numbers } } }));
    }
    let all = json!({});
    let compiled = json!({
        "formatVersion": 6,
        "collections": { "items": { "fields": fields, "indexes": [], "rules": { "read": all, "create": all, "update": all, "delete": all } } }
    });
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &compiled.to_string()).unwrap()
}

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn open(dir: &Path, wide: usize) -> Database {
    let db = Database::open(&dir.join("data"), schema(wide), Options::default()).unwrap();
    let ddl = support::ddl(&schema(wide));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn item(id: &str, status: &str, f: i64) -> Op {
    let row: Row = [("id", Value::Text(id.into())), ("status", Value::Text(status.into())), ("f", Value::Int(f))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    Op::Insert { collection: items(), row }
}

/// The filter of a test, read from its text as the server reads a frame.
fn expr(json: serde_json::Value) -> Expr {
    ferrobase_data::condition_from_str(&json.to_string()).unwrap()
}

fn ids_of(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id that is not text: {other:?}"),
        })
        .collect()
}

/// `i1`: f 5, visible; `i2`: f 5, hidden; `i3`: f 200, visible; `i4`: f 7, hidden.
fn sample(db: &Database) {
    db.write(
        &alice(),
        vec![item(&test_id("i1"), "s0", 5), item(&test_id("i2"), "zz", 5), item(&test_id("i3"), "s1", 200), item(&test_id("i4"), "zz", 7)],
    )
    .unwrap();
}

fn all_ids() -> Vec<RowId> {
    ["i1", "i2", "i3", "i4"].into_iter().map(|name| RowId::from(test_id(name))).collect()
}

/// The concrete case of the review: inline, each of the 100 literals repeated the 40-literal rule about
/// three times, about 36 000 bound values, over SQLite's limit.
#[test]
fn a_filter_with_100_literals_on_a_field_whose_rule_has_40_literals_runs_in_query_and_query_ids() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), 0);
    sample(&db);
    let literals: Vec<serde_json::Value> = (0..100).map(|i| json!(i)).collect();
    let filter = expr(json!({ "f": { "_in": literals } }));
    // the model: f is visible (status s0..s39) and is one of 0..99
    let rows = db.query(&alice(), &items(), Some(&filter)).unwrap().rows;
    assert_eq!(ids_of(&rows), [test_id("i1")]);
    let rows = db.query_ids(&alice(), &items(), Some(&filter), &all_ids()).unwrap().rows;
    assert_eq!(ids_of(&rows), [test_id("i1")]);
}

/// The review found no test of this combination: `query_ids` with a filter on a field whose rule reads
/// the row gives `query` restricted to the ids.
#[test]
fn query_ids_with_a_filter_on_a_row_dependent_hidden_field_is_query_restricted_to_the_ids() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), 0);
    sample(&db);
    let filters = [
        json!({ "f": { "_is_null": true } }),
        json!({ "f": { "_eq": 5 } }),
        json!({ "f": { "_gt": 6 } }),
        json!({ "_or": [{ "f": { "_eq": 7 } }, { "status": { "_eq": "zz" } }] }),
        json!({ "_and": [{ "f": { "_nin": [5] } }, { "f": { "_is_null": false } }] }),
    ];
    for filter in filters {
        let filter = expr(filter);
        let full = db.query(&alice(), &items(), Some(&filter)).unwrap().rows;
        for subset in [
            all_ids(),
            vec![test_id("i2").into(), test_id("i3").into()],
            vec![test_id("i4").into(), test_id("i1").into(), test_id("i4").into()],
        ] {
            let expected: Vec<Row> =
                full.iter().filter(|row| subset.iter().any(|id| row["id"] == Value::Text(id.to_string()))).cloned().collect();
            assert_eq!(db.query_ids(&alice(), &items(), Some(&filter), &subset).unwrap().rows, expected, "{filter:?} {subset:?}");
        }
    }
    // the hidden values read as null: i2 and i4 match the null test, not their real values
    let null = expr(json!({ "f": { "_is_null": true } }));
    assert_eq!(ids_of(&db.query(&alice(), &items(), Some(&null)).unwrap().rows), [test_id("i2"), test_id("i4")]);
}

/// Each of 70 fields has a rule of 100 numbers (about 600 bound values), so a filter that names all of
/// them would bind about 42 000 values: over the budget, refused before it runs. 30 of them pass.
#[test]
fn a_filter_whose_sql_would_bind_too_many_values_is_invalid_expression() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), 70);
    sample(&db);
    let filter = |n: usize| expr(json!({ "_and": (0..n).map(|i| json!({ format!("g{i}"): { "_is_null": true } })).collect::<Vec<_>>() }));
    let refused = db.query(&alice(), &items(), Some(&filter(70))).unwrap_err();
    assert!(matches!(refused, QueryError::InvalidExpression(ExprError::FilterTooLarge { .. })), "{refused:?}");
    assert_eq!(refused.code(), "invalid_expression");
    assert!(refused.to_string().contains("the filter is too large for this collection"), "{refused}");
    assert_eq!(db.query_ids(&alice(), &items(), Some(&filter(70)), &all_ids()).unwrap_err(), refused);
    // the g fields are null in every row
    assert_eq!(
        ids_of(&db.query(&alice(), &items(), Some(&filter(30))).unwrap().rows),
        [test_id("i1"), test_id("i2"), test_id("i3"), test_id("i4")]
    );
    assert_eq!(db.query_ids(&alice(), &items(), Some(&filter(30)), &all_ids()).unwrap().rows.len(), 4);
}

/// The derived table is flattened: the `id IN (...)` of `query_ids` still searches the primary key, and
/// an `exists` of the read rule still searches the other table's index. The statement has the shape of
/// `select_rows`: the selected columns, the source, the read rule, the filter, the id chunk.
#[test]
fn the_derived_table_keeps_the_search_by_id_and_the_index_of_an_exists() {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch(&support::ddl(&schema(0))).unwrap();
    conn.execute_batch("CREATE TABLE mem (id TEXT PRIMARY KEY, status TEXT) STRICT; CREATE INDEX mem_status ON mem (status);").unwrap();
    let schema = schema(0);
    let filter = expr(json!({ "f": { "_in": [1, 2] } }));
    let sql = schema.collections[&items()].filter_sql("demo_items", &filter, &alice());
    assert!(sql.source.starts_with("(SELECT m.*,"), "{}", sql.source);
    // Allowed text built from a variable: the statement joins the source and the condition that the filter compiler
    // under test generates, to read the plan of the product's own statement.
    let plan = |rule: &str| -> Vec<String> {
        let text = format!(
            "EXPLAIN QUERY PLAN SELECT r.\"f\", r.\"_version\" FROM {} WHERE ({rule}) AND ({}) AND r.\"id\" IN (?, ?) ORDER BY r.\"id\" COLLATE BINARY",
            sql.source, sql.condition
        );
        let ids = vec![ferrobase_data::Scalar::Text("a".into()), ferrobase_data::Scalar::Text("b".into())];
        let params: Vec<ferrobase_data::Scalar> = [sql.source_params.clone(), sql.condition_params.clone(), ids].concat();
        let mut statement = conn.prepare(&text).unwrap();
        statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect()
    };
    let by_id = "SEARCH m USING INDEX sqlite_autoindex_demo_items_1 (id=?)";
    assert_eq!(plan("(1)"), [by_id]);
    let with_exists = plan(r#"(EXISTS (SELECT 1 FROM "mem" AS o0 WHERE o0."status" COLLATE BINARY IS r."status"))"#);
    assert_eq!(with_exists[0], by_id, "{with_exists:#?}");
    assert!(with_exists.iter().any(|detail| detail.starts_with("SEARCH o0 USING COVERING INDEX mem_status")), "{with_exists:#?}");
}
