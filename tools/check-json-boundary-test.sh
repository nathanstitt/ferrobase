#!/bin/sh
# The test of tools/check-json-boundary.sh. Each case writes one file in a new tree and runs the check on the tree: a
# case that parses JSON past ferrobase_json must fail and name the line; a case that does not, or that is test code, an
# excluded file or an allowed line, must pass. The last case runs the check on the real tree, which must pass: the brace
# count of the test-only items is right for the code that is there.
#
# Usage: tools/check-json-boundary-test.sh
set -eu

check="$(cd "$(dirname "$0")" && pwd)/check-json-boundary.sh"
work=$(mktemp -d)
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT
failures=0
count=0

# The tree of one case: `path` holds `text` (lines separated by "\n" in printf form).
tree() {
    count=$((count + 1))
    root="$work/$count"
    mkdir -p "$root/crates" "$(dirname "$root/$1")"
    printf "$2" >"$root/$1"
}

# expect_fail <name> <path> <text> <line>: the check exits 1 and names `<path>:<line>:`.
expect_fail() {
    tree "$2" "$3"
    if out=$("$check" "$root" 2>&1); then
        echo "FAIL $1: the check passed" >&2
        failures=$((failures + 1))
    elif ! printf '%s\n' "$out" | grep -q "^$2:$4: "; then
        echo "FAIL $1: no line $2:$4 in: $out" >&2
        failures=$((failures + 1))
    fi
}

# expect_pass <name> <path> <text>: the check exits 0.
expect_pass() {
    tree "$2" "$3"
    if ! out=$("$check" "$root" 2>&1); then
        echo "FAIL $1: the check failed: $out" >&2
        failures=$((failures + 1))
    fi
}

# expect_error <name> <path> <text> <closed>: with `closed` (the file or a directory above it) not readable, the check
# exits 2 (an error, never a pass), also when a readable file comes after it.
expect_error() {
    tree "$2" "$3"
    mkdir -p "$root/crates/zz/src"
    printf 'fn b() {}\n' >"$root/crates/zz/src/lib.rs"
    chmod 000 "$root/$4"
    status=0
    out=$("$check" "$root" 2>&1) || status=$?
    chmod 700 "$root/$4"
    if [ "$status" -ne 2 ]; then
        echo "FAIL $1: the check exited $status, not 2: $out" >&2
        failures=$((failures + 1))
    fi
}

s=crates/x/src/lib.rs
expect_fail from_str "$s" 'fn a(t: &str) {\n    let v: T = serde_json::from_str(t)?;\n}\n' 2
expect_fail from_slice_turbofish "$s" 'fn a(b: &[u8]) {\n    let v = serde_json::from_slice::<T>(b);\n}\n' 2
expect_fail from_reader "$s" 'fn a(r: R) {\n    let v: T = serde_json::from_reader(r)?;\n}\n' 2
expect_fail from_value "$s" 'fn a(v: Value) {\n    let t: T = serde_json :: from_value(v)?;\n}\n' 2
expect_fail de_from_str "$s" 'fn a(t: &str) {\n    let v: T = serde_json::de::from_str(t)?;\n}\n' 2
expect_fail own_deserializer "$s" 'fn a(b: &[u8]) {\n    let mut d = serde_json::Deserializer::from_slice(b);\n}\n' 2
expect_fail use_from_str "$s" 'use serde_json::from_str;\n' 1
expect_fail use_block "$s" 'use serde_json::{\n    Value,\n    from_slice,\n};\n' 3
expect_fail use_deserializer "$s" 'use serde_json::{Deserializer, Value};\n' 1
expect_fail use_self_as "$s" 'use serde_json::{self as j, Value};\n' 1
expect_fail crate_alias "$s" 'extern crate serde_json as j;\n' 1
expect_fail parse_json_value "$s" 'fn a(t: &str) {\n    let v = t.parse::<serde_json::Value>();\n}\n' 2
expect_fail parse_value "$s" 'use serde_json::{Map, Value};\nfn a(t: &str) {\n    let v = t.parse::<Value>();\n}\n' 3
expect_fail json_extractor "$s" 'async fn a(Json(body): Json<T>) -> Response {\n    todo!()\n}\n' 1
expect_fail axum_json_extractor "$s" 'fn r() {\n    post(|axum::Json(body): axum::Json<Value>| async move { body });\n}\n' 2
expect_fail extract_json_arg "$s" 'async fn a(\n    body: extract::Json<T>,\n) {}\n' 2
expect_fail option_json "$s" 'async fn a(body: Option<Json<T>>) {}\n' 1
expect_fail json_from_request "$s" 'async fn a(r: Request) {\n    let b = Json::<T>::from_request(r, &()).await;\n}\n' 2
expect_fail json_from_bytes "$s" 'fn a(b: &[u8]) {\n    let v = Json::<T>::from_bytes(b);\n}\n' 2
expect_fail json_rejection "$s" 'fn a(r: JsonRejection) {}\n' 1
expect_fail after_a_test_module "$s" '#[cfg(test)]\nmod tests {\n    fn b() {\n        let s = "{";\n        let c = '"'"'}'"'"';\n    }\n}\nfn a(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 9
expect_fail after_a_string_of_two_lines "$s" '#[cfg(test)]\nmod tests {\n    const S: &str = "a {\n    b";\n}\nfn a(v: Value) {\n    serde_json::from_value::<T>(v);\n}\n' 7
expect_fail after_mod_tests_semicolon "$s" '#[cfg(test)]\nmod tests;\nfn a(b: &[u8]) {\n    serde_json::from_slice::<T>(b);\n}\n' 4
expect_fail after_a_test_support_item "$s" '#[cfg(feature = "test-support")]\nfn t() {}\nfn a(b: &[u8]) {\n    serde_json::from_slice::<T>(b);\n}\n' 4
expect_fail other_cfg "$s" '#[cfg(unix)]\nfn a(b: &[u8]) {\n    serde_json::from_slice::<T>(b);\n}\n' 3
expect_fail trailing_comment "$s" 'fn a(b: &[u8]) {\n    serde_json::from_slice::<T>(b); // a comment\n}\n' 2
expect_fail a_changed_allowed_line crates/ferrobase-data/src/kv.rs 'fn a() {\n    if serde_json::from_str::<serde::de::IgnoredAny>(value).is_err() {\n    }\n}\n' 2
expect_fail an_allowed_line_in_another_file "$s" 'fn a() {\n    if value.len() > MAX_KV_VALUE_BYTES || serde_json::from_str::<serde::de::IgnoredAny>(value).is_err() {\n    }\n}\n' 2
expect_fail an_excluded_name_in_another_crate crates/x/src/testnet.rs 'fn a(t: &str) {\n    let v: T = serde_json::from_str(t)?;\n}\n' 2
expect_fail cfg_field_then_fn "$s" 'struct S {\n    #[cfg(test)]\n    t: u8,\n}\nfn a(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 6
expect_fail cfg_field_of_a_struct_expression "$s" 'fn a(t: &str) -> S {\n    S {\n        #[cfg(feature = "test-support")]\n        t: 1,\n        v: serde_json::from_str(t).unwrap(),\n    }\n}\n' 5
expect_fail cfg_clap_arg "$s" '#[derive(Parser)]\nstruct Args {\n    #[cfg(feature = "test-support")]\n    #[arg(long)]\n    fake: bool,\n}\nfn a(b: &[u8]) {\n    serde_json::from_slice::<T>(b);\n}\n' 8
expect_fail cfg_statement "$s" 'fn a() -> u8 {\n    #[cfg(test)]\n    return 1\n}\nfn b(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 6
expect_fail cfg_match_arm "$s" 'fn a(x: X, t: &str) -> u8 {\n    match x {\n        #[cfg(test)]\n        X::A => 1,\n        X::B => 2,\n    }\n}\nfn b(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 9
expect_fail brace_in_a_trailing_comment "$s" '#[cfg(test)]\nmod tests {\n    fn b() {} // a {\n}\nfn a(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 6
expect_fail brace_in_a_block_comment "$s" '#[cfg(test)]\nmod tests {\n    fn b() {} /* { */\n}\nfn a(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' 6
expect_fail ascribed_json_value_parse "$s" 'fn a(t: &str) {\n    let v: serde_json::Value = t.parse()?;\n}\n' 2
expect_fail ascribed_value_parse "$s" 'use serde_json::Value;\nfn a(t: &str) {\n    let v: Value = t.parse().unwrap();\n}\n' 3
expect_fail json_value_from_str "$s" 'fn a(t: &str) {\n    let v = serde_json::Value::from_str(t);\n}\n' 2
expect_fail value_from_str "$s" 'use serde_json::{Map, Value};\nfn a(t: &str) {\n    let v = Value::from_str(t);\n}\n' 3
expect_fail value_alias_parse "$s" 'use serde_json::Value as J;\nfn a(t: &str) {\n    let v = t.parse::<J>();\n}\n' 3
expect_fail use_de "$s" 'use serde_json::de;\nfn a(t: &str) {\n    let v: T = de::from_str(t)?;\n}\n' 1
expect_fail use_glob "$s" 'use serde_json::*;\n' 1
expect_fail deserializer_new "$s" 'fn a(r: R) {\n    let d = serde_json::Deserializer::new(serde_json::de::IoRead::new(r));\n}\n' 2
expect_fail stream_deserializer "$s" 'fn a(read: R) {\n    let s = serde_json::StreamDeserializer::new(read);\n}\n' 2
expect_fail use_json_as "$s" 'use axum::Json as J;\nasync fn a(J(body): J<T>) {}\n' 1
expect_fail use_json_as_in_a_block "$s" 'use axum::{\n    Json as J,\n    Router,\n};\n' 2
expect_fail with_rejection "$s" 'async fn a(WithRejection(Json(b), _): WithRejection<Json<T>, E>) {}\n' 1
expect_fail json_in_a_tuple "$s" 'async fn a((State(s), Json(b)): (State<S>, Json<T>)) {}\n' 1
expect_fail jwt_decode_value "$s" 'fn a(t: &str) {\n    let d = jsonwebtoken::decode::<Value>(t, &key, &v)?;\n}\n' 2
expect_fail jwt_decode_claims "$s" 'fn a(t: &str) {\n    let d = jsonwebtoken :: decode :: <Claims>(t, &key, &v)?;\n}\n' 2
expect_fail jwt_decode_inferred "$s" 'fn a(t: &str) {\n    let d: TokenData<Value> = jsonwebtoken::decode(t, &key, &v)?;\n}\n' 2
expect_fail jwt_insecure_decode "$s" 'fn a(t: &str) {\n    let d = jsonwebtoken::insecure_decode::<Value>(t)?;\n}\n' 2
expect_fail jwt_use_decode "$s" 'use jsonwebtoken::{DecodingKey, decode};\n' 1
expect_fail jwt_use_block "$s" 'use jsonwebtoken::{\n    DecodingKey,\n    decode,\n};\n' 3
expect_fail jwt_use_glob "$s" 'use jsonwebtoken::*;\n' 1
expect_fail jwt_crate_alias "$s" 'use jsonwebtoken as jwt;\n' 1
expect_fail reqwest_json_await "$s" 'async fn a(r: Response) {\n    let v: Value = r.json().await?;\n}\n' 2
expect_fail reqwest_json_turbofish "$s" 'async fn a(r: Response) {\n    let v = r.json::<Value>().await?;\n}\n' 2
expect_fail reqwest_json_turbofish_alone "$s" 'fn a(r: Response) {\n    let f = r\n        .json ::<T>();\n}\n' 3
expect_error a_file_that_cannot_be_read "$s" 'fn a() {}\n' "$s"
expect_error a_directory_that_cannot_be_read crates/x/src/sub/a.rs 'fn a(t: &str) {\n    serde_json::from_str::<T>(t);\n}\n' crates/x/src/sub

expect_pass cfg_item_after_attributes "$s" '#[cfg(test)]\n#[allow(dead_code)]\n\nmod tests {\n    fn b(t: &str) {\n        serde_json::from_str::<T>(t).unwrap();\n    }\n}\n'
expect_pass cfg_pub_async_fn "$s" '#[cfg(feature = "test-support")]\npub(crate) async fn b(t: &str) {\n    serde_json::from_str::<T>(t).unwrap();\n}\n'
expect_pass cfg_field_only "$s" 'struct S {\n    #[cfg(test)]\n    t: Option<Json<T>>,\n}\n'
expect_pass answer_types "$s" 'async fn a() -> Result<Json<T>, E> {\n    todo!()\n}\nfn b() -> AuthResult<Json<Value>> {\n    todo!()\n}\n'
expect_pass header_value_from_str "$s" 'use serde_json::Value;\nfn a(t: &str) {\n    let h = HeaderValue::from_str(t);\n}\n'
expect_pass ferrobase_json "$s" 'fn a(t: &str, v: Value) {\n    let a: T = ferrobase_json::from_str(t)?;\n    let b: T = ferrobase_json::from_value(v)?;\n    ferrobase_json::check_text(t.as_bytes())?;\n}\n'
expect_pass comment "$s" '// serde_json::from_str does not refuse a token key.\n/// serde_json::Deserializer::from_slice too.\n'
expect_pass test_module "$s" 'fn a() {}\n\n#[cfg(test)]\nmod tests {\n    fn b(t: &str) {\n        let v: Value = serde_json::from_str(t).unwrap();\n    }\n}\n'
expect_pass test_fn_one_line "$s" '#[cfg(test)] fn b(t: &str) { let v: Value = serde_json::from_str(t).unwrap(); }\nfn a() {}\n'
expect_pass test_support_item "$s" '#[cfg(feature = "test-support")]\nfn t() -> axum::Router {\n    post(|axum::Json(body): axum::Json<Value>| async move { body })\n}\n'
expect_pass json_answer "$s" 'async fn a() -> Json<Value> {\n    Json(json!({}))\n}\nfn b() -> Response {\n    (StatusCode::OK, axum::Json(json!({}))).into_response()\n}\n'
expect_pass value_rename "$s" 'use serde_json::Value as J;\nuse serde_json::{Map, Value as Json, json};\n'
expect_pass parse_other_value "$s" 'use ferrobase_data::Value;\nfn a(t: &str) {\n    let v = t.parse::<Value>();\n}\n'
expect_pass tests_dir crates/x/tests/a.rs 'fn a(t: &str) {\n    let v: Value = serde_json::from_str(t).unwrap();\n}\n'
expect_pass benches_dir crates/x/benches/a.rs 'fn a(t: &str) {\n    let v: Value = serde_json::from_str(t).unwrap();\n}\n'
expect_pass examples_dir crates/x/examples/a.rs 'fn a(t: &str) {\n    let v: Value = serde_json::from_str(t).unwrap();\n}\n'
expect_pass the_boundary crates/ferrobase-json/src/lib.rs 'pub fn from_str(t: &str) {\n    serde_json::from_str(t)\n}\n'
expect_pass fbtest crates/ferrobase-pkg-fbtest/src/lib.rs 'fn a(t: &str) {\n    let v: Value = serde_json::from_str(t).unwrap();\n}\n'
expect_pass test_support_file crates/x/src/test_support.rs 'fn a(t: &str) {\n    let v: Value = serde_json::from_str(t).unwrap();\n}\n'
expect_pass excluded_file crates/ferrobase-push/src/test_server.rs 'fn a(b: &[u8]) {\n    let v: Value = serde_json::from_slice(b).unwrap();\n}\n'
expect_pass jwt_ignored_any "$s" 'fn a(t: &str) {\n    jsonwebtoken::decode::<serde::de::IgnoredAny>(t, &key, &v)?;\n    jsonwebtoken::decode::<IgnoredAny>(t, &key, &v)?;\n    let h = jsonwebtoken::decode_header(t)?;\n}\n'
expect_pass jwt_use_other "$s" 'use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode_header, jwk::JwkSet};\n'
expect_pass json_builders "$s" 'fn a(c: Client, b: &T) {\n    let l = tracing_subscriber::fmt::layer()\n        .json()\n        .with_current_span(true);\n    let s = tracing_subscriber::fmt().json().finish();\n    c.post(u).json(b).send();\n}\n'
expect_pass a_split_service_entry crates/ferrobase-convert/src/service.rs 'fn a(text: &str) {\n    let mut probe = serde_json::Deserializer::from_str(text);\n    let mut deserializer = serde_json::Deserializer::from_str(text);\n}\n'
expect_pass an_allowed_line crates/ferrobase-data/src/kv.rs 'fn a() {\n        if value.len() > MAX_KV_VALUE_BYTES || serde_json::from_str::<serde::de::IgnoredAny>(value).is_err() {\n    }\n}\n'

count=$((count + 1))
if ! out=$("$check" 2>&1); then
    echo "FAIL the_real_tree: the check failed: $out" >&2
    failures=$((failures + 1))
fi

if [ "$failures" -ne 0 ]; then
    echo "error: $failures of $count cases of tools/check-json-boundary.sh failed" >&2
    exit 1
fi
echo "each of the $count cases of tools/check-json-boundary.sh passed"
