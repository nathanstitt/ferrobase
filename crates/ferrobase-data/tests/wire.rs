//! The JSON form of a filter and a rule (Hasura's spelling): the reader builds the named tree, the writer
//! gives the canonical form, each refusal has its message, and the canonical form reads back to the same tree.
//!
//! `tests/fixtures/wire_vectors.json` is shared with the TypeScript client: each vector holds a tree in the
//! old form (the client's tree form) and its canonical form.
use ferrobase_data::{
    Expr, ExprError, Row, Scalar, SessionField, SessionKindValue, SessionValues, User, Value, condition_from_str, test_id, write_condition,
};
use proptest::prelude::*;

fn vectors() -> Vec<serde_json::Value> {
    let text = include_str!("fixtures/wire_vectors.json");
    serde_json::from_str::<Vec<serde_json::Value>>(text).expect("the vectors file is JSON")
}

#[test]
fn every_vector_is_a_fixed_point() {
    for vector in vectors() {
        let name = &vector["name"];
        let wire = &vector["wire"];
        let tree = condition_from_str(&wire.to_string()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(&write_condition(&tree).unwrap_or_else(|e| panic!("{name}: {e}")), wire, "{name}");
    }
}

/// A literal of the client's tree form.
fn tree_scalar(json: &serde_json::Value) -> Scalar {
    match json {
        serde_json::Value::Null => Scalar::Null,
        serde_json::Value::Bool(value) => Scalar::Bool(*value),
        serde_json::Value::Number(number) => number.as_i64().map_or_else(|| Scalar::Real(number.as_f64().unwrap()), Scalar::Int),
        serde_json::Value::String(value) => Scalar::Text(value.clone()),
        other => panic!("not a literal: {other}"),
    }
}

/// The tree of the client's tree form (`{"eq": [{"field": "a"}, {"value": 1}]}`). The product has no reader
/// of this form; the vectors keep it so that the client checks its own trees against the same wire form.
fn tree_of(json: &serde_json::Value) -> Expr {
    let (key, body) = json.as_object().and_then(|map| map.iter().next()).unwrap_or_else(|| panic!("not a tree: {json}"));
    let pair = || {
        let [left, right] = body.as_array().map_or_default(Vec::as_slice) else { panic!("not a pair: {body}") };
        (Box::new(tree_of(left)), Box::new(tree_of(right)))
    };
    let list = || body.as_array().unwrap().iter().map(tree_of).collect();
    match key.as_str() {
        "field" => Expr::Field(body.as_str().unwrap().into()),
        "user" => Expr::User(body.as_str().unwrap().into()),
        "value" => Expr::Value(tree_scalar(body)),
        "eq" => {
            let (a, b) = pair();
            Expr::Eq(a, b)
        }
        "ne" => {
            let (a, b) = pair();
            Expr::Ne(a, b)
        }
        "lt" => {
            let (a, b) = pair();
            Expr::Lt(a, b)
        }
        "lte" => {
            let (a, b) = pair();
            Expr::Lte(a, b)
        }
        "gt" => {
            let (a, b) = pair();
            Expr::Gt(a, b)
        }
        "gte" => {
            let (a, b) = pair();
            Expr::Gte(a, b)
        }
        "in" => {
            let [field, literals] = body.as_array().map_or_default(Vec::as_slice) else { panic!("not an in: {body}") };
            let literals = literals.as_array().unwrap().iter().map(|literal| tree_scalar(&literal["value"])).collect();
            Expr::In(Box::new(tree_of(field)), literals)
        }
        "isNull" => Expr::IsNull(Box::new(tree_of(body))),
        "and" => Expr::And(list()),
        "or" => Expr::Or(list()),
        "not" => Expr::Not(Box::new(tree_of(body))),
        other => panic!("not a node of the tree form: {other}"),
    }
}

#[test]
fn every_vector_tree_writes_its_wire_form() {
    for vector in vectors() {
        let name = &vector["name"];
        let tree = tree_of(&vector["tree"]);
        assert_eq!(&write_condition(&tree).unwrap_or_else(|e| panic!("{name}: {e}")), &vector["wire"], "{name}");
    }
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.into()))
}

fn user(key: &str) -> Box<Expr> {
    Box::new(Expr::User(key.into()))
}

fn int(value: i64) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Int(value)))
}

fn text(value: &str) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Text(value.into())))
}

#[test]
fn the_reader_builds_the_named_tree() {
    let cases = [
        (
            r#"{"a":{"_gt":1,"_lt":5},"b":{"_eq":2}}"#,
            Expr::And(vec![Expr::And(vec![Expr::Gt(field("a"), int(1)), Expr::Lt(field("a"), int(5))]), Expr::Eq(field("b"), int(2))]),
        ),
        (r#"{"b":{"_eq":2},"a":{"_eq":1}}"#, Expr::And(vec![Expr::Eq(field("a"), int(1)), Expr::Eq(field("b"), int(2))])),
        (
            r#"{"_user":{"role":{"_eq":"admin"},"id":{"_neq":"x"}}}"#,
            Expr::And(vec![Expr::Ne(user("id"), text("x")), Expr::Eq(user("role"), text("admin"))]),
        ),
        (r#"{"_and":[]}"#, Expr::And(vec![])),
        (r#"{}"#, Expr::And(vec![])),
        (r#"{"a":{"_eq":{"_field":"b"}}}"#, Expr::Eq(field("a"), field("b"))),
        (
            r#"{"user":{"_eq":"_field"},"value":{"_in":["id"]}}"#,
            Expr::And(vec![Expr::Eq(field("user"), text("_field")), Expr::In(field("value"), vec![Scalar::Text("id".into())])]),
        ),
        (r#"{"a":{"_nin":[2,1]}}"#, Expr::Not(Box::new(Expr::In(field("a"), vec![Scalar::Int(2), Scalar::Int(1)])))),
        // A user value in a list: the core's manager roles (spec 1c, section 5.1).
        (
            r#"{"_user":{"role":{"_in":["owner","admin"]}}}"#,
            Expr::In(user("role"), vec![Scalar::Text("owner".into()), Scalar::Text("admin".into())]),
        ),
        (r#"{"_user":{"id":{"_nin":[]}}}"#, Expr::Not(bx(Expr::In(user("id"), vec![])))),
        (r#"{"a":{"_is_null":true}}"#, Expr::IsNull(field("a"))),
        (r#"{"a":{"_is_null":false}}"#, Expr::Not(bx(Expr::IsNull(field("a"))))),
        (r#"{"_not":{"a":{"_is_null":true}}}"#, Expr::Not(bx(Expr::IsNull(field("a"))))),
        (r#"{"_user":{"id":{"_is_null":true}}}"#, Expr::IsNull(user("id"))),
        (r#"{"_not":{}}"#, Expr::Not(Box::new(Expr::And(vec![])))),
        (r#"{"a":{"_eq":{"_user":"role"}}}"#, Expr::Eq(field("a"), user("role"))),
        (
            r#"{"a":{"_gte":1.5,"_neq":9007199254740993}}"#,
            Expr::And(vec![
                Expr::Gte(field("a"), Box::new(Expr::Value(Scalar::Real(1.5)))),
                Expr::Ne(field("a"), int(9_007_199_254_740_993)),
            ]),
        ),
    ];
    for (json, tree) in cases {
        assert_eq!(condition_from_str(json), Ok(tree), "{json}");
    }
}

/// The text literals of a JSON value (not its keys).
fn text_literals(json: &serde_json::Value, out: &mut Vec<String>) {
    match json {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| text_literals(item, out)),
        serde_json::Value::Object(entries) => entries.values().for_each(|value| text_literals(value, out)),
        _ => {}
    }
}

/// Asserts that reading `json` fails with an error that contains `message`, and that the error does not
/// quote a text literal of the input (a literal that the message itself names, such as "id", is allowed).
fn assert_refused(json: &str, message: &str) {
    let error = match condition_from_str(json) {
        Ok(tree) => panic!("{json} was read as {tree:?}"),
        Err(error) => error,
    };
    assert!(error.contains(message), "{json}: {error:?} does not contain {message:?}");
    // A duplicate key does not parse into a `serde_json::Value` with both entries, nor does a deep tree; the
    // other inputs do.
    let mut literals = Vec::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
        text_literals(&value, &mut literals);
    }
    for literal in literals {
        let quoted = format!("\"{literal}\"");
        assert!(message.contains(&quoted) || !error.contains(&quoted), "{json}: {error:?} holds the literal {quoted}");
    }
}

/// The names of spec section 5.6: refused as "not supported", as a key of a condition and as an operator.
const RESERVED: [&str; 21] = [
    "_like",
    "_nlike",
    "_ilike",
    "_nilike",
    "_similar",
    "_nsimilar",
    "_regex",
    "_nregex",
    "_iregex",
    "_niregex",
    "_contains",
    "_contained_in",
    "_has_key",
    "_has_keys_any",
    "_has_keys_all",
    "_ceq",
    "_cne",
    "_cgt",
    "_clt",
    "_cgte",
    "_clte",
];

const COMPARISONS: [&str; 6] = ["_eq", "_neq", "_gt", "_gte", "_lt", "_lte"];

const OPERAND: &str = r#"an operand is a literal, {"_field": name} or {"_user": "id" or "role"}"#;

#[test]
fn each_refusal_has_its_message() {
    for json in ["[1]", r#""a""#, "null", "1", "true"] {
        assert_refused(json, "a condition is an object");
    }
    assert_refused(r#"{"a":{"_eq":1},"a":{"_eq":2}}"#, r#"the key "a" appears twice"#);
    assert_refused(r#"{"a":{"_eq":1,"_eq":2}}"#, r#"the key "_eq" appears twice"#);
    assert_refused(r#"{"_or":[{"b":{"_eq":"x","_eq":"y"}}]}"#, r#"the key "_eq" appears twice"#);
    assert_refused(r#"{"a":1}"#, r#"the field "a" takes an object of operators"#);
    assert_refused(r#"{"a":[]}"#, r#"the field "a" takes an object of operators"#);
    assert_refused(r#"{"a":{}}"#, r#"the field "a" has no operator"#);
    for json in [r#"{"A":{"_eq":1}}"#, r#"{"a-b":{"_eq":1}}"#, r#"{"":{"_eq":1}}"#, r#"{"1a":{"_eq":1}}"#] {
        assert_refused(json, "is not a field name");
    }
    assert_refused(r#"{"_foo":{}}"#, r#""_foo" is not a key of a condition"#);
    assert_refused(r#"{"_field":"a"}"#, r#""_field" is not a key of a condition"#);
    for name in RESERVED {
        let not_supported = format!("\"{name}\" is not supported");
        assert_refused(&format!(r#"{{"{name}":{{}}}}"#), &not_supported);
        assert_refused(&format!(r#"{{"a":{{"{name}":"x"}}}}"#), &not_supported);
    }
    for json in [r#"{"a":{"_foo":1}}"#, r#"{"a":{"eq":1}}"#, r#"{"a":{"_and":[]}}"#] {
        assert_refused(json, "is not an operator");
    }
    for operator in COMPARISONS {
        assert_refused(&format!(r#"{{"a":{{"{operator}":null}}}}"#), &format!(r#""{operator}" cannot take null; use "_is_null""#));
    }
    for json in [
        r#"{"a":{"_eq":[1]}}"#,
        r#"{"a":{"_eq":{"_field":1}}}"#,
        r#"{"a":{"_eq":{"_field":"b","_user":"id"}}}"#,
        r#"{"a":{"_eq":{"x":1}}}"#,
        r#"{"a":{"_eq":{}}}"#,
        r#"{"a":{"_lt":{"_value":1}}}"#,
    ] {
        assert_refused(json, OPERAND);
    }
    assert_refused(r#"{"a":{"_eq":{"_user":"name"}}}"#, r#""_user" takes "id" or "role""#);
    assert_refused(r#"{"a":{"_eq":{"_user":1}}}"#, r#""_user" takes "id" or "role""#);
    assert_refused(r#"{"a":{"_eq":{"_field":"Bad"}}}"#, "is not a field name");
    for json in [r#"{"a":{"_in":1}}"#, r#"{"a":{"_in":[{"_field":"b"}]}}"#, r#"{"a":{"_nin":[[1]]}}"#, r#"{"a":{"_in":{}}}"#] {
        assert_refused(json, "takes a list of literals");
    }
    for json in [r#"{"a":{"_in":[1,null]}}"#, r#"{"a":{"_nin":[null]}}"#] {
        assert_refused(json, r#"a list cannot hold null: use "_is_null""#);
    }
    let too_many = format!(r#"{{"a":{{"_in":[{}]}}}}"#, (0..=100).map(|n| n.to_string()).collect::<Vec<_>>().join(","));
    assert_refused(&too_many, r#""_in" takes at most 100 literals"#);
    for json in [r#"{"a":{"_is_null":1}}"#, r#"{"a":{"_is_null":null}}"#, r#"{"a":{"_is_null":"true"}}"#] {
        assert_refused(json, r#""_is_null" takes true or false"#);
    }
    for json in [r#"{"_and":{}}"#, r#"{"_or":1}"#] {
        assert_refused(json, "takes a list of conditions");
    }
    assert_refused(r#"{"_and":[1]}"#, "a condition is an object");
    for json in [r#"{"_not":[]}"#, r#"{"_not":null}"#] {
        assert_refused(json, r#""_not" takes a condition"#);
    }
    for json in [r#"{"_user":{"name":{"_eq":1}}}"#, r#"{"_user":"id"}"#, r#"{"_user":{}}"#] {
        assert_refused(json, r#""_user" takes "id" or "role""#);
    }
    assert_refused(r#"{"_user":{"id":1}}"#, r#"the user value "id" takes an object of operators"#);
    assert_refused(r#"{"_user":{"role":{"_in":["a",null]}}}"#, "a list cannot hold null");
    assert_refused(r#"{"_user":{"role":{"_nin":"x"}}}"#, r#""_nin" takes a list of literals"#);
    let exists = r#"{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"}}}}"#;
    assert_refused(exists, r#"cannot use "_exists""#);
    assert_refused(&format!(r#"{{"_or":[{exists}]}}"#), r#"cannot use "_exists""#);
}

/// Each place that names a key of the input: a duplicate key, a key of a condition, a field name, an operator.
fn key_messages(key: &str) -> Vec<String> {
    let key = serde_json::to_string(key).unwrap();
    [
        format!(r#"{{{key}:{{"_eq":1}},{key}:{{"_eq":2}}}}"#),
        format!(r#"{{"a":{{{key}:1,{key}:2}}}}"#),
        format!(r#"{{{key}:1}}"#),
        format!(r#"{{"_{}:{{}}}}"#, &key[1..]),
        format!(r#"{{"a":{{{key}:1}}}}"#),
        format!(r#"{{"a":{{"_{}:1}}}}"#, &key[1..]),
    ]
    .iter()
    .map(|json| condition_from_str(json).expect_err(json))
    .collect()
}

#[test]
fn an_echoed_key_is_escaped_and_cut() {
    for message in key_messages(&"a".repeat(10_000)) {
        assert!(message.len() < 200, "{} bytes: {message}", message.len());
        assert!(message.contains(&format!("{}…\"", "a".repeat(63))), "{message}");
    }
    for message in key_messages("a\nb\0c") {
        assert!(!message.contains('\n') && !message.contains('\0'), "{message:?}");
        assert!(message.contains(r"\n") && message.contains(r"\u0000"), "{message:?}");
    }
    let wide = "é".repeat(100);
    for message in key_messages(&wide) {
        assert!(message.contains(&format!("{}…\"", "é".repeat(63))), "{message}");
    }
}

#[test]
fn a_deep_tree_is_an_error_and_no_panic() {
    let deep = format!("{}{{}}{}", r#"{"_not":"#.repeat(200), "}".repeat(200));
    assert!(condition_from_str(&deep).is_err());
    let deep_list = format!("{}{{}}{}", r#"{"_and":["#.repeat(200), "]}".repeat(200));
    assert!(condition_from_str(&deep_list).is_err());
}

fn bx(expr: Expr) -> Box<Expr> {
    Box::new(expr)
}

#[test]
fn write_refuses_what_has_no_form() {
    let null = || bx(Expr::Value(Scalar::Null));
    let two_literals = "a comparison of two literals has no JSON form";
    assert_eq!(write_condition(&Expr::Eq(int(1), int(1))), Err(two_literals.into()));
    assert_eq!(write_condition(&Expr::Ne(null(), text("x"))), Err(two_literals.into()));
    assert_eq!(write_condition(&Expr::Lt(int(1), int(2))), Err(two_literals.into()));
    let null_comparison = "a comparison with null has no JSON form";
    for comparison in [Expr::Eq, Expr::Ne, Expr::Lt, Expr::Lte, Expr::Gt, Expr::Gte] {
        assert_eq!(write_condition(&comparison(field("a"), null())), Err(null_comparison.into()));
        assert_eq!(write_condition(&comparison(null(), user("id"))), Err(null_comparison.into()));
    }
    assert_eq!(write_condition(&Expr::Eq(field("a"), null())), Err(null_comparison.into()));
    assert_eq!(write_condition(&Expr::Ne(null(), field("a"))), Err(null_comparison.into()));
    assert_eq!(write_condition(&Expr::Lt(field("a"), null())), Err(null_comparison.into()));
    let null_list = Err("a list with null has no JSON form".to_string());
    assert_eq!(write_condition(&Expr::In(field("a"), vec![Scalar::Null])), null_list);
    assert_eq!(write_condition(&Expr::Not(bx(Expr::In(field("a"), vec![Scalar::Int(1), Scalar::Null])))), null_list);
    let masked = || bx(Expr::Masked { field: "a".into(), rule: bx(Expr::And(vec![])) });
    let masked_error = Err("a masked operand has no JSON form".to_string());
    assert_eq!(write_condition(&Expr::Eq(masked(), int(1))), masked_error);
    assert_eq!(write_condition(&Expr::Or(vec![Expr::Ne(field("b"), masked())])), masked_error);
    assert_eq!(write_condition(&Expr::In(masked(), vec![])), masked_error);
    assert_eq!(write_condition(&Expr::IsNull(masked())), masked_error);
    assert_eq!(write_condition(&Expr::Not(bx(Expr::IsNull(masked())))), masked_error);
    let not_finite = Err("a number that is not finite has no JSON form".to_string());
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let real = || bx(Expr::Value(Scalar::Real(number)));
        assert_eq!(write_condition(&Expr::In(field("a"), vec![Scalar::Int(1), Scalar::Real(number)])), not_finite);
        assert_eq!(write_condition(&Expr::Not(bx(Expr::In(field("a"), vec![Scalar::Real(number)])))), not_finite);
        assert_eq!(write_condition(&Expr::Eq(field("a"), real())), not_finite);
        assert_eq!(write_condition(&Expr::Lt(real(), field("a"))), not_finite);
        assert_eq!(write_condition(&Expr::Ne(user("id"), real())), not_finite);
    }
    let not_valid = Err("the tree is not valid".to_string());
    let condition = || bx(Expr::Eq(field("a"), int(1)));
    for bad in [
        Expr::Eq(condition(), int(1)),
        Expr::Lt(field("a"), condition()),
        Expr::In(int(1), vec![]),
        Expr::In(user("name"), vec![Scalar::Int(1)]),
        Expr::Not(bx(Expr::In(int(1), vec![]))),
        Expr::Field("a".into()),
        Expr::Not(bx(Expr::Value(Scalar::Bool(true)))),
        Expr::And(vec![Expr::User("id".into())]),
        Expr::Eq(user("name"), int(1)),
        Expr::Eq(field("Bad"), int(1)),
        Expr::Eq(field("a"), field("_b")),
        Expr::IsNull(int(1)),
        Expr::IsNull(condition()),
        Expr::Not(bx(Expr::IsNull(int(1)))),
        Expr::IsNull(field("Bad")),
        Expr::IsNull(user("name")),
    ] {
        assert_eq!(write_condition(&bad), not_valid, "{bad:?}");
    }
}

const FIELDS: [&str; 5] = ["a", "b", "owner", "due", "state"];

fn literal() -> impl Strategy<Value = Scalar> {
    prop_oneof![
        any::<bool>().prop_map(Scalar::Bool),
        any::<i64>().prop_map(Scalar::Int),
        (-9_007_199_254_740_993i64..=9_007_199_254_740_993).prop_map(Scalar::Int),
        any::<f64>().prop_filter("a finite real", |real| real.is_finite()).prop_map(Scalar::Real),
        proptest::sample::select(vec!["", "x", "_user", "_field", "id", "A b", "é", "a\"b", "a\\b", "a\nb", "\u{1}\u{1f}", "\u{1F600}"])
            .prop_map(|s| Scalar::Text(s.into())),
        any::<String>().prop_map(Scalar::Text),
    ]
}

fn a_field() -> impl Strategy<Value = Expr> {
    proptest::sample::select(FIELDS.to_vec()).prop_map(|name| Expr::Field(name.into()))
}

fn a_user() -> impl Strategy<Value = Expr> {
    proptest::sample::select(vec!["id", "role"]).prop_map(|key| Expr::User(key.into()))
}

fn a_session() -> impl Strategy<Value = Expr> {
    proptest::sample::select(vec![SessionField::Mfa, SessionField::Kind, SessionField::Package, SessionField::Reason])
        .prop_map(Expr::Session)
}

fn compare(op: u8, a: Expr, b: Expr) -> Expr {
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

/// A comparison in the canonical shape: a field on the left, else a user value, else a session value (the order of
/// the left side is field, user value, session value, literal), never two literals, and no null literal. An is-null
/// test is `IsNull` or `Not(IsNull)` of a field, a user value or a session value.
fn canonical_comparison() -> impl Strategy<Value = Expr> {
    let right_of_field = prop_oneof![a_field(), a_user(), a_session(), literal().prop_map(Expr::Value)];
    let right_of_user = prop_oneof![a_user(), a_session(), literal().prop_map(Expr::Value)];
    let right_of_session = prop_oneof![a_session(), literal().prop_map(Expr::Value)];
    let with_field = (a_field(), right_of_field, 0u8..6).prop_map(|(a, b, op)| compare(op, a, b));
    let with_user = (a_user(), right_of_user, 0u8..6).prop_map(|(a, b, op)| compare(op, a, b));
    let with_session = (a_session(), right_of_session, 0u8..6).prop_map(|(a, b, op)| compare(op, a, b));
    let is_null = (prop_oneof![a_field(), a_user(), a_session()], any::<bool>()).prop_map(|(a, negated)| {
        let is_null = Expr::IsNull(Box::new(a));
        if negated { Expr::Not(Box::new(is_null)) } else { is_null }
    });
    let in_list = (prop_oneof![3 => a_field(), 1 => a_session()], proptest::collection::vec(literal(), 0..5))
        .prop_map(|(a, literals)| Expr::In(Box::new(a), literals));
    prop_oneof![3 => with_field, 2 => with_user, 2 => with_session, 1 => is_null, 1 => in_list]
}

fn canonical_tree() -> impl Strategy<Value = Expr> {
    canonical_comparison().prop_recursive(4, 32, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Expr::And),
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Expr::Or),
            inner.prop_map(|tree| Expr::Not(Box::new(tree))),
        ]
    })
}

/// A comparison with the field on the right and a literal, a user value or a session value on the left, or with a
/// session value on the right and a literal on the left; no null literal.
fn turned_comparison() -> impl Strategy<Value = Expr> {
    let left = prop_oneof![a_user(), a_session(), literal().prop_map(Expr::Value)];
    let of_field = (left, a_field(), 0u8..6).prop_map(|(a, b, op)| compare(op, a, b));
    let of_session = (literal().prop_map(Expr::Value), a_session(), 0u8..6).prop_map(|(a, b, op)| compare(op, a, b));
    prop_oneof![3 => of_field, 1 => of_session]
}

/// A value of the row: null, a number, a boolean or text, with texts that equal a user's id or role.
fn cell() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-3i64..=3).prop_map(Value::Int),
        any::<i64>().prop_map(Value::Int),
        (-3.0f64..3.0).prop_map(Value::Real),
        proptest::sample::select(vec!["", "x", "A b", "member", "admin"]).prop_map(|s| Value::Text(s.into())),
        Just(Value::Text(test_id("alice"))),
    ]
}

fn row() -> impl Strategy<Value = Row> {
    proptest::collection::vec(cell(), FIELDS.len()).prop_map(|cells| FIELDS.iter().map(ToString::to_string).zip(cells).collect())
}

fn the_user() -> impl Strategy<Value = User> {
    let kinds = vec![
        SessionKindValue::User,
        SessionKindValue::ApiToken,
        SessionKindValue::Impersonation,
        SessionKindValue::Package,
        SessionKindValue::Server,
    ];
    (
        proptest::sample::select(vec!["alice", "bob"]),
        proptest::sample::select(vec!["member", "admin", "x"]),
        proptest::sample::select(kinds),
        any::<bool>(),
        proptest::sample::select(vec!["demo", "x"]),
        proptest::sample::select(vec!["support", "member"]),
    )
        .prop_map(|(id, role, kind, mfa, package, reason)| {
            // Only a package session has a package and a reason, and it has no second factor.
            let session = match kind {
                SessionKindValue::Package => SessionValues { kind, mfa: false, package: Some(package.into()), reason: Some(reason.into()) },
                _ => SessionValues::of(kind, mfa),
            };
            User { id: test_id(id).as_str().into(), role: role.into(), session }
        })
}

/// 1c spec 22a: the two spellings of a session value read to the named tree and write back to the same text: as the
/// left side (`{"_session": {"mfa": {"_eq": true}}}`) and as an operand (`{"a": {"_eq": {"_session": "kind"}}}`).
#[test]
fn the_session_values_read_and_write() {
    let session = |field| Box::new(Expr::Session(field));
    let cases = [
        (r#"{"_session":{"mfa":{"_eq":true}}}"#, Expr::Eq(session(SessionField::Mfa), bx(Expr::Value(Scalar::Bool(true))))),
        (r#"{"_session":{"kind":{"_eq":"user"}}}"#, Expr::Eq(session(SessionField::Kind), text("user"))),
        (r#"{"a":{"_eq":{"_session":"kind"}}}"#, Expr::Eq(field("a"), session(SessionField::Kind))),
        (r#"{"_user":{"role":{"_neq":{"_session":"kind"}}}}"#, Expr::Ne(user("role"), session(SessionField::Kind))),
        (
            r#"{"_session":{"kind":{"_in":["api_token","impersonation"]}}}"#,
            Expr::In(session(SessionField::Kind), vec![Scalar::Text("api_token".into()), Scalar::Text("impersonation".into())]),
        ),
        (r#"{"_session":{"mfa":{"_is_null":false}}}"#, Expr::Not(bx(Expr::IsNull(session(SessionField::Mfa))))),
    ];
    for (json, tree) in cases {
        assert_eq!(condition_from_str(json), Ok(tree.clone()), "{json}");
        let written = write_condition(&tree).unwrap_or_else(|e| panic!("{json}: {e}"));
        assert_eq!(written, serde_json::from_str::<serde_json::Value>(json).unwrap(), "{json}");
    }
    // Two session values in one object read as `And` of both, as two user values do; the canonical form is `_and`.
    let both = Expr::And(vec![
        Expr::Eq(session(SessionField::Kind), text("user")),
        Expr::Eq(session(SessionField::Mfa), bx(Expr::Value(Scalar::Bool(true)))),
    ]);
    assert_eq!(condition_from_str(r#"{"_session":{"mfa":{"_eq":true},"kind":{"_eq":"user"}}}"#), Ok(both.clone()));
    let canonical = r#"{"_and":[{"_session":{"kind":{"_eq":"user"}}},{"_session":{"mfa":{"_eq":true}}}]}"#;
    assert_eq!(write_condition(&both), Ok(serde_json::from_str::<serde_json::Value>(canonical).unwrap()));
    assert_eq!(condition_from_str(canonical), Ok(both));
    // A literal on the left of a session value turns, as it does for a user value.
    let turned = Expr::Eq(bx(Expr::Value(Scalar::Bool(true))), session(SessionField::Mfa));
    assert_eq!(write_condition(&turned), Ok(serde_json::json!({"_session": {"mfa": {"_eq": true}}})));
}

/// 1c spec 22a: an unknown session field is refused in each spelling, and a session value in a filter is refused by
/// the check (the server answers `invalid_expression`, as for `_user`). The positive control: a rule may use it.
#[test]
fn an_unknown_session_field_and_a_session_value_in_a_filter_are_refused() {
    for json in [r#"{"_session":{"verified":{"_eq":true}}}"#, r#"{"_session":"mfa"}"#, r#"{"_session":{}}"#] {
        assert_refused(json, r#""_session" takes "mfa", "kind", "package" or "reason""#);
    }
    for json in [r#"{"a":{"_eq":{"_session":"verified"}}}"#, r#"{"a":{"_eq":{"_session":1}}}"#] {
        assert_refused(json, r#""_session" takes "mfa", "kind", "package" or "reason""#);
    }
    let fields: std::collections::BTreeMap<String, ferrobase_data::Field> = [(
        "a".to_string(),
        ferrobase_data::Field {
            field_type: ferrobase_data::FieldType::Text,
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: None,
        },
    )]
    .into();
    for json in [r#"{"_session":{"mfa":{"_eq":true}}}"#, r#"{"a":{"_eq":{"_session":"kind"}}}"#] {
        let tree = condition_from_str(json).unwrap();
        assert_eq!(tree.check(&fields, false), Err(ExprError::SessionNotAllowed), "{json}");
        assert_eq!(tree.check(&fields, true), Ok(()), "{json}: the positive control");
    }
    // Review 30, item 3: a session value has no order; the client types give no ordering overload, and the server
    // refuses one, so both sides agree. `_neq`, `_in` and an ordering of a field are the positive controls.
    for (json, operator) in [
        (r#"{"_session":{"kind":{"_lt":"z"}}}"#, "_lt"),
        (r#"{"_session":{"mfa":{"_gte":true}}}"#, "_gte"),
        (r#"{"a":{"_gt":{"_session":"kind"}}}"#, "_gt"),
        (r#"{"a":{"_lte":{"_session":"kind"}}}"#, "_lte"),
    ] {
        let tree = condition_from_str(json).unwrap();
        assert_eq!(tree.check(&fields, true), Err(ExprError::SessionOrdering { operator: operator.into() }), "{json}");
    }
    for json in [r#"{"_session":{"kind":{"_neq":"user"}}}"#, r#"{"_session":{"kind":{"_in":["user"]}}}"#, r#"{"a":{"_lt":"z"}}"#] {
        assert_eq!(condition_from_str(json).unwrap().check(&fields, true), Ok(()), "{json}: the positive control");
    }
}

/// The package-sessions plan, Task 2: `session.package` and `session.reason` read and write back in both spellings,
/// as `session.kind` does. An unknown name gives the message that names the four keys, and an ordering on either is
/// refused by the check. `_eq` and `_is_null` are the positive controls of the check.
#[test]
fn session_package_and_reason_parse_and_print() {
    let session = |field| Box::new(Expr::Session(field));
    let cases = [
        (r#"{"_session":{"package":{"_eq":"demo"}}}"#, Expr::Eq(session(SessionField::Package), text("demo"))),
        (r#"{"_session":{"reason":{"_eq":"support"}}}"#, Expr::Eq(session(SessionField::Reason), text("support"))),
        (r#"{"a":{"_eq":{"_session":"package"}}}"#, Expr::Eq(field("a"), session(SessionField::Package))),
        (r#"{"a":{"_neq":{"_session":"reason"}}}"#, Expr::Ne(field("a"), session(SessionField::Reason))),
        (r#"{"_session":{"package":{"_is_null":true}}}"#, Expr::IsNull(session(SessionField::Package))),
        (r#"{"_session":{"reason":{"_is_null":false}}}"#, Expr::Not(bx(Expr::IsNull(session(SessionField::Reason))))),
        (
            r#"{"_session":{"package":{"_in":["demo","other"]}}}"#,
            Expr::In(session(SessionField::Package), vec![Scalar::Text("demo".into()), Scalar::Text("other".into())]),
        ),
    ];
    for (json, tree) in cases {
        assert_eq!(condition_from_str(json), Ok(tree.clone()), "{json}");
        let written = write_condition(&tree).unwrap_or_else(|e| panic!("{json}: {e}"));
        assert_eq!(written, serde_json::from_str::<serde_json::Value>(json).unwrap(), "{json}");
    }
    let message = r#""_session" takes "mfa", "kind", "package" or "reason""#;
    for json in [r#"{"_session":{"other":{"_eq":"x"}}}"#, r#"{"a":{"_eq":{"_session":"other"}}}"#] {
        assert_refused(json, message);
    }
    let fields: std::collections::BTreeMap<String, ferrobase_data::Field> = [(
        "a".to_string(),
        ferrobase_data::Field {
            field_type: ferrobase_data::FieldType::Text,
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: None,
        },
    )]
    .into();
    for (json, operator) in [
        (r#"{"_session":{"package":{"_lt":"z"}}}"#, "_lt"),
        (r#"{"_session":{"reason":{"_lt":"z"}}}"#, "_lt"),
        (r#"{"a":{"_gte":{"_session":"package"}}}"#, "_gte"),
    ] {
        let tree = condition_from_str(json).unwrap();
        assert_eq!(tree.check(&fields, true), Err(ExprError::SessionOrdering { operator: operator.into() }), "{json}");
    }
    for json in [r#"{"_session":{"package":{"_eq":"demo"}}}"#, r#"{"_session":{"reason":{"_is_null":true}}}"#] {
        assert_eq!(condition_from_str(json).unwrap().check(&fields, true), Ok(()), "{json}: the positive control");
    }
    // In a filter (`allow_user` false), as for `kind` and `mfa`: the check refuses both spellings.
    for json in [
        r#"{"_session":{"package":{"_eq":"demo"}}}"#,
        r#"{"a":{"_eq":{"_session":"package"}}}"#,
        r#"{"_session":{"reason":{"_is_null":true}}}"#,
    ] {
        assert_eq!(condition_from_str(json).unwrap().check(&fields, false), Err(ExprError::SessionNotAllowed), "{json}");
    }
}

#[test]
fn a_double_negation_of_is_null_reads_back_as_itself() {
    let tree = Expr::Not(bx(Expr::Not(bx(Expr::IsNull(field("a"))))));
    let wire = write_condition(&tree).unwrap();
    assert_eq!(wire, serde_json::json!({"_not": {"a": {"_is_null": false}}}));
    assert_eq!(condition_from_str(&wire.to_string()), Ok(tree));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn a_canonical_tree_survives_write_then_read(tree in canonical_tree()) {
        let wire = write_condition(&tree).map_err(TestCaseError::fail)?;
        prop_assert_eq!(condition_from_str(&wire.to_string()).map_err(TestCaseError::fail)?, tree);
    }

    #[test]
    fn a_turned_comparison_keeps_its_meaning(tree in turned_comparison(), row in row(), user in the_user()) {
        let wire = write_condition(&tree).map_err(TestCaseError::fail)?;
        let read = condition_from_str(&wire.to_string()).map_err(TestCaseError::fail)?;
        prop_assert_eq!(read.eval(&row, &user), tree.eval(&row, &user), "{:?} as {}", tree, wire);
    }
}
