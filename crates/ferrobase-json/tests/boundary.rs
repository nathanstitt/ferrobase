//! The parse boundary refuses JSON with a serde_json token key (`TOKEN_KEYS`) anywhere, in any spelling, and parses
//! every other JSON as serde_json does. Each text case runs through `from_str`, `from_slice` and `from_reader`, into a
//! `Value` and into an internally tagged enum with a `Value` field.
use serde::Deserialize;
use serde_json::{Value, json};

const RAW: &str = "$serde_json::private::RawValue";
const NUMBER: &str = "$serde_json::private::Number";

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "t")]
enum Tagged {
    #[serde(rename = "v")]
    V { v: Value },
}

fn tagged(json: &str) -> String {
    format!(r#"{{"t":"v","v":{json}}}"#)
}

fn untag(result: Result<Tagged, serde_json::Error>) -> Result<Value, serde_json::Error> {
    result.map(|Tagged::V { v }| v)
}

/// A parse result, with the error as its message.
type Parsed = Result<Value, String>;

/// The result of each boundary function for `json`, next to the result of the serde_json function of the same name
/// and target type.
fn both(json: &str) -> Vec<(&'static str, Parsed, Parsed)> {
    let text = |result: Result<Value, serde_json::Error>| result.map_err(|error| error.to_string());
    let wrapped = tagged(json);
    vec![
        ("from_str Value", text(ferrobase_json::from_str(json)), text(serde_json::from_str(json))),
        ("from_slice Value", text(ferrobase_json::from_slice(json.as_bytes())), text(serde_json::from_slice(json.as_bytes()))),
        ("from_reader Value", text(ferrobase_json::from_reader(json.as_bytes())), text(serde_json::from_reader(json.as_bytes()))),
        ("from_str Tagged", text(untag(ferrobase_json::from_str(&wrapped))), text(untag(serde_json::from_str(&wrapped)))),
        (
            "from_slice Tagged",
            text(untag(ferrobase_json::from_slice(wrapped.as_bytes()))),
            text(untag(serde_json::from_slice(wrapped.as_bytes()))),
        ),
        (
            "from_reader Tagged",
            text(untag(ferrobase_json::from_reader(wrapped.as_bytes()))),
            text(untag(serde_json::from_reader(wrapped.as_bytes()))),
        ),
    ]
}

fn refusal(token: &str) -> String {
    format!("the JSON has a key that is reserved: \"{token}\"")
}

fn assert_refused(json: &str, token: &str) {
    for (name, ours, _) in both(json) {
        assert_eq!(ours, Err(refusal(token)), "{name}: {json}");
    }
}

fn assert_accepted(json: &str) {
    for (name, ours, theirs) in both(json) {
        assert!(ours.is_ok(), "{name}: {json}: {ours:?}");
        assert_eq!(ours, theirs, "{name}: {json}");
    }
}

/// The attack path: plain serde_json (with `raw_value` and `arbitrary_precision`, as the dev-dependency turns on) reads
/// the token keys as its markers; the boundary refuses both.
#[test]
fn plain_serde_json_honors_the_tokens_and_the_boundary_refuses_them() {
    let raw = r#"{"$serde_json::private::RawValue":"{\"a\":1}"}"#;
    let number = r#"{"$serde_json::private::Number":"12"}"#;
    let plain = |json: &str| serde_json::from_str::<Value>(json).map_err(|error| error.to_string());
    assert_eq!(plain(raw), Ok(json!({ "a": 1 })));
    assert_eq!(plain(number), Ok(json!(12)));
    let ours = |json: &str| ferrobase_json::from_str::<Value>(json).map_err(|error| error.to_string());
    assert_eq!(ours(raw), Err(refusal(RAW)));
    assert_eq!(ours(number), Err(refusal(NUMBER)));
}

#[test]
fn a_token_key_is_refused() {
    assert_refused(r#"{"$serde_json::private::RawValue":"{\"a\":1}"}"#, RAW);
    assert_refused(r#"{"$serde_json::private::Number":"12"}"#, NUMBER);
}

#[test]
fn a_token_key_after_another_key_is_refused() {
    assert_refused(r#"{"a":1,"$serde_json::private::RawValue":"2"}"#, RAW);
}

#[test]
fn a_token_key_after_a_string_that_ends_in_an_escaped_backslash_is_refused() {
    assert_refused(r#"{"a":"x\\","$serde_json::private::RawValue":"1"}"#, RAW);
    assert_refused(r#"["\\",{"$serde_json::private::Number":"1"}]"#, NUMBER);
}

#[test]
fn a_token_key_nested_three_deep_is_refused() {
    assert_refused(r#"[{"a":[{"$serde_json::private::Number":"1"}]}]"#, NUMBER);
    assert_refused(r#"{"a":[{"b":{"$serde_json::private::RawValue":"1"}}]}"#, RAW);
}

#[test]
fn a_token_key_with_whitespace_before_the_colon_is_refused() {
    for space in [" ", "\t", "\n", "\r", " \t\n\r "] {
        assert_refused(&format!("{{\"{RAW}\"{space}:\"1\"}}"), RAW);
        assert_refused(&format!("{{\"a\":1, \"{NUMBER}\"{space}:\"1\"}}"), NUMBER);
    }
}

#[test]
fn an_escaped_spelling_of_a_token_key_is_refused() {
    assert_refused(r#"{"\u0024serde_json::private::RawValue":"1"}"#, RAW);
    assert_refused(r#"{"$serde_json::private::Raw\u0056alue":"1"}"#, RAW);
    assert_refused(r#"{"$serde_json::private::\u004eumber":"12"}"#, NUMBER);
    assert_refused(r#"{"\u0024serde_json::private::\u004eumber" :"12"}"#, NUMBER);
}

#[test]
fn a_key_like_a_token_and_a_token_value_are_accepted_unchanged() {
    assert_accepted(r#"{"$serde_json::private::RawValue ":1}"#);
    assert_accepted(r#"{"$serde_json::private::rawvalue":1}"#);
    assert_accepted(r#"{"a":"$serde_json::private::RawValue"}"#);
    assert_accepted(r#"["$serde_json::private::Number"]"#);
    assert_accepted(r#"{"a":"x\": \"$serde_json::private::Number"}"#);
    assert_accepted(r#"{"a\"b":"$serde_json::private::Number","c":["\\",{"d":"\\\""}]}"#);
}

/// arbitrary_precision keeps each number's digits (serde_json writes the exponent of `1e400` as `e+400`; an `f64`
/// would have no value for it).
#[test]
fn floats_and_big_integers_keep_their_text() {
    let json = "[1.5, -0.0, 1e400, 123456789012345678901234567890]";
    assert_accepted(json);
    for (name, ours, _) in both(json) {
        let value = ours.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(value.to_string(), "[1.5,-0.0,1e+400,123456789012345678901234567890]", "{name}");
    }
}

/// `text` with the character at `index` written as a `\uXXXX` escape (`index` `None`: every character).
fn escape_at(text: &str, index: Option<usize>) -> String {
    text.chars()
        .enumerate()
        .map(|(at, character)| match index {
            Some(index) if index != at => character.to_string(),
            _ => format!("\\u{:04x}", u32::from(character)),
        })
        .collect()
}

/// Each token in each spelling: plain, each character escaped on its own, and every character escaped.
fn spellings() -> Vec<(&'static str, String)> {
    let mut spellings = Vec::new();
    for token in [RAW, NUMBER] {
        spellings.push((token, token.to_owned()));
        spellings.push((token, escape_at(token, None)));
        spellings.extend((0..token.chars().count()).map(|index| (token, escape_at(token, Some(index)))));
    }
    spellings
}

#[test]
fn a_token_key_with_any_character_escaped_is_refused() {
    for (token, spelling) in spellings() {
        assert_refused(&format!(r#"{{"{spelling}":"1"}}"#), token);
        assert_refused(&format!(r#"{{"a":[1,{{"b":2,"{spelling}" :"1"}}]}}"#), token);
    }
}

#[test]
fn a_token_in_any_spelling_as_a_string_value_is_accepted() {
    for (_, spelling) in spellings() {
        assert_accepted(&format!(r#"{{"a":"{spelling}"}}"#));
        assert_accepted(&format!(r#"["{spelling}"]"#));
        assert_accepted(&format!(r#"{{"a":["x","{spelling}"],"b":{{"c":"{spelling}"}}}}"#));
    }
}

#[test]
fn a_key_similar_to_a_token_is_accepted() {
    for key in [
        " $serde_json::private::RawValue",
        "$serde_json::private::RawValu",
        "$serde_json::private::RawValueX",
        "serde_json::private::RawValue",
        "$serde_json::private::NUMBER",
        "$serde_json::private::number",
        "$serde_json::private::Number\\u0000",
        "\\u0024serde_json::private::Numbe",
        "$serde_json::private::RawValue\\n",
        "$serde_json::private:RawValue",
    ] {
        assert_accepted(&format!(r#"{{"{key}":1}}"#));
        assert_accepted(&format!(r#"[{{"a":{{"{key}":"x"}}}}]"#));
    }
}

/// `depth` levels of arrays and objects in turn around `inner`.
fn nested_text(depth: usize, inner: &str) -> String {
    (0..depth).fold(inner.to_owned(), |text, level| if level % 2 == 0 { format!(r#"{{"k":{text},"z":0}}"#) } else { format!("[0,{text}]") })
}

#[test]
fn a_token_key_nested_120_deep_is_refused() {
    assert_refused(&nested_text(120, r#"{"$serde_json::private::RawValue":"1"}"#), RAW);
    assert_refused(&nested_text(120, r#"{"a":1,"$serde_json::private::\u004eumber":"1"}"#), NUMBER);
    assert_accepted(&nested_text(120, r#"{"a":"$serde_json::private::RawValue"}"#));
}

fn nested_arrays(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

/// serde_json's own limit of 128 stays the limit of a parse: the boundary does not parse a second time.
#[test]
fn serde_json_depth_limit_holds() {
    let deep = nested_arrays(130);
    assert_eq!(ferrobase_json::check_text(deep.as_bytes()).map_err(|error| error.to_string()), Ok(()));
    let results: [Result<Value, serde_json::Error>; 3] =
        [ferrobase_json::from_str(&deep), ferrobase_json::from_slice(deep.as_bytes()), ferrobase_json::from_reader(deep.as_bytes())];
    for result in results {
        let error = result.map(|_| ()).map_err(|error| error.to_string());
        assert!(error.as_ref().is_err_and(|text| text.starts_with("recursion limit exceeded")), "{error:?}");
    }
    let shallow = nested_arrays(127);
    let results: [Result<Value, serde_json::Error>; 3] = [
        ferrobase_json::from_str(&shallow),
        ferrobase_json::from_slice(shallow.as_bytes()),
        ferrobase_json::from_reader(shallow.as_bytes()),
    ];
    for result in results {
        assert!(result.is_ok(), "{result:?}");
    }
}

/// The generator of `crates/ferrobase-sync/tests/protocol.rs`: `levels` levels of the `RawValue` token, each holding the
/// next level as a JSON string inside `inner` arrays.
fn token_nested(levels: usize, inner: usize) -> String {
    (0..levels).fold("1".to_owned(), |text, _| {
        let quoted = Value::String(text).to_string();
        format!("{}{{\"$serde_json::private::RawValue\":{quoted}}}{}", "[".repeat(inner), "]".repeat(inner))
    })
}

#[test]
fn a_value_nested_through_the_token_is_refused_with_only_the_token_in_the_message() {
    let json = token_nested(17, 126);
    assert_refused(&json, RAW);
    let error = ferrobase_json::from_str::<Value>(&json).map(|_| ()).map_err(|error| error.to_string());
    assert_eq!(error, Err(refusal(RAW)));
}

/// A `Value` `depth` levels deep (objects and arrays in turn) with `bottom` at the bottom, built by a loop.
fn deep_value(depth: usize, bottom: Value) -> Value {
    (0..depth).fold(bottom, |inner, level| if level % 2 == 0 { json!({ "k": inner }) } else { json!([0, inner]) })
}

/// Drops a `Value` with a heap stack, so that a deep test value does not depend on the stack of the test thread.
fn drop_flat(value: Value) {
    let mut stack = vec![value];
    while let Some(mut value) = stack.pop() {
        match &mut value {
            Value::Object(map) => stack.extend(std::mem::take(map).into_iter().map(|(_, inner)| inner)),
            Value::Array(items) => stack.append(items),
            _ => {}
        }
    }
}

#[test]
fn check_value_refuses_a_token_key_at_any_depth() {
    for (token, bottom) in [(RAW, json!({ RAW: "1" })), (NUMBER, json!({ "a": 1, NUMBER: "1" }))] {
        let deep = deep_value(1_000, bottom);
        let error = ferrobase_json::check_value(&deep).map_err(|error| error.to_string());
        assert_eq!(error, Err(refusal(token)));
        drop_flat(deep);
    }
}

#[test]
fn check_value_accepts_a_value_without_a_token_key() {
    let deep = deep_value(1_000, json!({ "a": RAW, "b": [NUMBER], "$serde_json::private::RawValue ": 1 }));
    assert_eq!(ferrobase_json::check_value(&deep).map_err(|error| error.to_string()), Ok(()));
    drop_flat(deep);
}

/// `from_value` drops a refused `Value` with its own (recursive) drop; 1 000 levels drop safely on the test thread.
#[test]
fn from_value_refuses_a_token_key_and_accepts_a_value_without_one() {
    let deep = deep_value(1_000, json!({ NUMBER: "1" }));
    let error = ferrobase_json::from_value::<Value>(deep).map(|_| ()).map_err(|error| error.to_string());
    assert_eq!(error, Err(refusal(NUMBER)));
    let error =
        ferrobase_json::from_value::<Tagged>(json!({ "t": "v", "v": [{ RAW: "1" }] })).map(|_| ()).map_err(|error| error.to_string());
    assert_eq!(error, Err(refusal(RAW)));

    let plain = json!({ "a": [1, { "b": NUMBER }], "c": 1.5 });
    assert_eq!(ferrobase_json::from_value::<Value>(plain.clone()).map_err(|error| error.to_string()), Ok(plain.clone()));
    let wrapped = json!({ "t": "v", "v": plain.clone() });
    assert_eq!(ferrobase_json::from_value::<Tagged>(wrapped).map_err(|error| error.to_string()), Ok(Tagged::V { v: plain }));
}

#[derive(Debug, Deserialize)]
struct Borrowed<'a> {
    #[serde(borrow)]
    t: &'a str,
}

#[test]
fn a_borrowed_target_parses_with_from_str() {
    let text = String::from(r#"{"t":"abc"}"#);
    let parsed: Result<Borrowed<'_>, _> = ferrobase_json::from_str(&text);
    assert_eq!(parsed.map(|borrowed| borrowed.t).map_err(|error| error.to_string()), Ok("abc"));
}

#[test]
fn check_text_refuses_a_token_key_and_accepts_a_token_value() {
    let error = ferrobase_json::check_text(br#"{"a":{"$serde_json::private::Number":"1"}}"#).map_err(|error| error.to_string());
    assert_eq!(error, Err(refusal(NUMBER)));
    let ok = ferrobase_json::check_text(br#"{"a":"$serde_json::private::Number"}"#).map_err(|error| error.to_string());
    assert_eq!(ok, Ok(()));
}
