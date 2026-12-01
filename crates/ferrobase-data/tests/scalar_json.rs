//! How a row value reads from JSON.
use ferrobase_data::{Expr, Row, Scalar};

#[test]
fn a_row_reads_from_json_with_exact_integers_and_real_fractions() {
    let text = r#"{"a":1.5,"b":2,"c":-3,"d":true,"e":null,"f":"x","g":9007199254740993,"h":1e3,"i":2.0}"#;
    let row: Row = serde_json::from_str(text).unwrap();
    assert_eq!(row["a"], Scalar::Real(1.5));
    assert_eq!(row["b"], Scalar::Int(2));
    assert_eq!(row["c"], Scalar::Int(-3));
    assert_eq!(row["d"], Scalar::Bool(true));
    assert_eq!(row["e"], Scalar::Null);
    assert_eq!(row["f"], Scalar::Text("x".into()));
    assert_eq!(row["g"], Scalar::Int(9007199254740993));
    assert_eq!(row["h"], Scalar::Real(1000.0));
    assert_eq!(row["i"], Scalar::Real(2.0));
}

#[test]
fn an_array_or_an_object_is_not_a_row_value() {
    let error = serde_json::from_str::<Row>(r#"{"a":[1]}"#).unwrap_err().to_string();
    assert!(error.contains("a row value must be a string, a number, a boolean or null"), "{error}");
    assert!(serde_json::from_str::<Row>(r#"{"a":{"b":1}}"#).is_err());
}

#[test]
fn a_scalar_writes_to_json_as_before() {
    let row: Row =
        [("a", Scalar::Real(2.0)), ("b", Scalar::Int(2)), ("c", Scalar::Bool(true)), ("d", Scalar::Null), ("e", Scalar::Text("x".into()))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
    assert_eq!(serde_json::to_string(&row).unwrap(), r#"{"a":2.0,"b":2,"c":true,"d":null,"e":"x"}"#);
}

#[test]
fn an_expression_value_node_reads_a_fraction() {
    let expr: Expr = serde_json::from_str(r#"{"eq":[{"field":"score"},{"value":1.5}]}"#).unwrap();
    let row: Row = [("score".to_string(), Scalar::Real(1.5))].into();
    assert!(expr.eval(&row, &ferrobase_data::User { id: "u".into() }));
}
