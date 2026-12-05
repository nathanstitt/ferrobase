//! How a row value reads from JSON.
use ferrobase_data::{Expr, Row, Value};

#[test]
fn a_row_reads_from_json_with_exact_integers_and_real_fractions() {
    let text = r#"{"a":1.5,"b":2,"c":-3,"d":true,"e":null,"f":"x","g":9007199254740993,"h":1e3,"i":2.0}"#;
    let row: Row = serde_json::from_str(text).unwrap();
    assert_eq!(row["a"], Value::Real(1.5));
    assert_eq!(row["b"], Value::Int(2));
    assert_eq!(row["c"], Value::Int(-3));
    assert_eq!(row["d"], Value::Bool(true));
    assert_eq!(row["e"], Value::Null);
    assert_eq!(row["f"], Value::Text("x".into()));
    assert_eq!(row["g"], Value::Int(9007199254740993));
    assert_eq!(row["h"], Value::Real(1000.0));
    assert_eq!(row["i"], Value::Real(2.0));
}

#[test]
fn an_array_or_an_object_reads_as_a_json_value_and_the_write_path_checks_it() {
    let row: Row = serde_json::from_str(r#"{"a":[1,{"b":null}],"c":{"d":"x"}}"#).unwrap();
    assert_eq!(row["a"], Value::Json(serde_json::json!([1, {"b": null}])));
    assert_eq!(row["c"], Value::Json(serde_json::json!({"d": "x"})));
}

#[test]
fn a_literal_of_an_expression_cannot_be_an_array_or_an_object() {
    // A list or an object where an operand must be is not a literal: the reader refuses it as an operand.
    let operand = r#"an operand is a literal, {"_field": name} or {"_user": "id" or "role"}"#;
    let error = serde_json::from_str::<Expr>(r#"{"a":{"_eq":[1]}}"#).unwrap_err().to_string();
    assert!(error.contains(operand), "{error}");
    let error = serde_json::from_str::<Expr>(r#"{"a":{"_eq":{"b":1}}}"#).unwrap_err().to_string();
    assert!(error.contains(operand), "{error}");
    let error = serde_json::from_str::<Expr>(r#"{"a":{"_in":[[1],{"b":1}]}}"#).unwrap_err().to_string();
    assert!(error.contains(r#""_in" takes a list of literals"#), "{error}");
}

#[test]
fn a_scalar_writes_to_json_as_before() {
    let row: Row =
        [("a", Value::Real(2.0)), ("b", Value::Int(2)), ("c", Value::Bool(true)), ("d", Value::Null), ("e", Value::Text("x".into()))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
    assert_eq!(serde_json::to_string(&row).unwrap(), r#"{"a":2.0,"b":2,"c":true,"d":null,"e":"x"}"#);
}

#[test]
fn an_expression_value_node_reads_a_fraction() {
    let expr: Expr = serde_json::from_str(r#"{"score":{"_eq":1.5}}"#).unwrap();
    let row: Row = [("score".to_string(), Value::Real(1.5))].into();
    assert!(expr.eval(&row, &ferrobase_data::User { id: ferrobase_data::test_id("u").into(), role: "member".into() }));
}

#[test]
fn a_json_value_writes_as_its_json() {
    let row: Row = [("data".to_string(), Value::Json(serde_json::json!({"a": [1, 2.5, "x"], "b": null})))].into();
    assert_eq!(serde_json::to_string(&row).unwrap(), r#"{"data":{"a":[1,2.5,"x"],"b":null}}"#);
}
