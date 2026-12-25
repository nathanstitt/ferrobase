#!/bin/sh
# Production code parses JSON only through ferrobase_json (crates/ferrobase-json). serde_json with `raw_value` or
# `arbitrary_precision` on reads an object key `$serde_json::private::RawValue` or `$serde_json::private::Number` as its
# own marker, so a client could give a value that parses again as other JSON. ferrobase_json refuses those keys.
#
# The check reads each .rs file under crates/<crate>/src (not crates/ferrobase-json, not crates/ferrobase-pkg-fbtest,
# which is built only with `test-support`, not a file named test_support.rs, not a file in `excluded` below). Files in
# tests/, benches/ and examples/ are test code. It fails when a line, other than a comment line and other than the code
# of a test-only item, has:
#
# - `serde_json::from_str`, `from_slice`, `from_reader` or `from_value` (also by `serde_json::de::`);
# - `serde_json::Deserializer::from_` (also by `serde_json::de::`);
# - a `use serde_json::` that names `from_str`, `from_slice`, `from_reader`, `from_value` or `Deserializer`, or that has
#   `self as`; `serde_json as` (a name for the crate hides the path);
# - `parse::<serde_json::Value>`, or `parse::<Value>` in a file that has a `use serde_json::` that names `Value`;
# - axum's `Json` as an extractor: `: Json<` (also `axum::Json`, `extract::Json`), `Option<Json<`, `Result<Json<`,
#   `Json::from_request`, `Json::from_bytes` or `JsonRejection`. `Json(value)` as an answer is not an extractor.
#
# A test-only item starts at a line `#[cfg(test)]` or `#[cfg(feature = "test-support")]` (the shipped build has no
# `test-support`), and ends at the `;` of the item when it comes before a `{` (`mod tests;`), else at the `}` that closes
# its first `{`, so production code after a test module is checked. The braces are counted by line, without the text of
# string and char literals (a string can go on over lines); a brace in a comment line is not counted. A raw string with
# a `"` in it can end the item early (more is checked) or late: the test of this check runs it on the real tree too.
#
# An allowed line is in `allowed` below: `file|line text with no indent|reason`. A changed line is checked again. A site
# goes on the list only for one of these reasons: `g118 adopts` (the stored json reads of lane g118, which moves them),
# `custom visitor, no Value` (a seed or `IgnoredAny` that builds no Value, so no token key has a meaning) or
# `own Deserializer after check_text` (ferrobase_json::check_text runs on the same bytes first).
# tools/check-json-boundary-test.sh is the test of this check.
#
# Usage: tools/check-json-boundary.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}
if [ ! -d "$root/crates" ]; then
    echo "error: $root has no crates directory" >&2
    exit 2
fi

allowed='
crates/ferrobase-data/src/scalar.rs|(ValueRef::Text(t), FieldType::Json) => Value::Json(serde_json::from_str(text(t)?).map_err(StoredValueError::Json)?),|g118 adopts
crates/ferrobase-data/src/database.rs||text| serde_json::from_str(text).map_err(|e| write_storage(format!("the stored answer of a write key does not parse: {e}"))),|g118 adopts
crates/ferrobase-data/src/database.rs|let created: Vec<(String, String)> = serde_json::from_str(&created)|g118 adopts
crates/ferrobase-migrate/src/decisions.rs|serde_json::from_str::<serde_json::Value>(text).map_or_else(|_| Value::Text(text.to_string()), Value::from_json);|g118 adopts
crates/ferrobase-pkg-mailproto/src/http/parts.rs|Some(ferrobase_data::Value::Json(parts)) => serde_json::from_value(parts.clone()).unwrap_or_default(),|g118 adopts
crates/ferrobase-sync/src/protocol.rs|let _ = serde::de::DeserializeSeed::deserialize(HeadSeed(&mut head), &mut serde_json::Deserializer::from_str(text));|custom visitor, no Value
crates/ferrobase-js/src/convert.rs|let mut deserializer = serde_json::Deserializer::from_str(text);|custom visitor, no Value
crates/ferrobase-data/src/kv.rs|if value.len() > MAX_KV_VALUE_BYTES || serde_json::from_str::<serde::de::IgnoredAny>(value).is_err() {|custom visitor, no Value
crates/ferrobase-build/src/output.rs|let mut deserializer = serde_json::Deserializer::from_str(text);|custom visitor, no Value
crates/ferrobase-convert/src/service.rs|let mut deserializer = serde_json::Deserializer::from_str(text);|custom visitor, no Value (is_one_json_value); own Deserializer after check_text (parse_value)
crates/ferrobase-convert/src/worker.rs|let mut deserializer = serde_json::Deserializer::from_slice(model);|own Deserializer after check_text
crates/ferrobase-packages/src/manifest.rs|let mut deserializer = serde_json::Deserializer::from_str(json);|own Deserializer after check_text
crates/ferrobase-auth/src/json.rs|serde_json::from_slice::<Unique>(bytes).map(|Unique(value)| value)|own Deserializer after check_text
'

# `file|reason`: a file of test code that the rule of the path does not find. A file named test_support.rs is not
# checked either (auth, log, router, sync, mailproto: each is compiled only with the feature `test-support`).
excluded='
crates/ferrobase-pkg-mailproto/src/testnet.rs|test-support feature only
crates/ferrobase-push/src/test_server.rs|test-support feature only
crates/ferrobase-tls/src/test_acme.rs|test-support feature only
crates/ferrobase-packages/src/npm/fake.rs|test-support feature only
crates/ferrobase-data/src/audit_tests.rs|#[cfg(test)] module of audit.rs (#[path])
crates/ferrobase-data/src/audit_read_tests.rs|#[cfg(test)] module of audit_read.rs (#[path])
'
export allowed excluded

if ! printf '%s\n' "$allowed" | awk -F'|' 'NF > 0 && (NF < 3 || $NF == "") { print "error: no reason: " $0 >"/dev/stderr"; bad = 1 } END { exit bad }' ||
    ! printf '%s\n' "$excluded" | awk -F'|' 'NF > 0 && (NF != 2 || $2 == "") { print "error: no reason: " $0 >"/dev/stderr"; bad = 1 } END { exit bad }'; then
    exit 2
fi

found=$(
    find "$root/crates" -name '*.rs' -print |
        sort |
        while IFS= read -r file; do
            rel=${file#"$root"/}
            crate=${rel#crates/}
            crate=${crate%%/*}
            case $rel in
            (crates/ferrobase-json/* | crates/ferrobase-pkg-fbtest/* | */test_support.rs) continue ;;
            ("crates/$crate/src/"*) ;;
            (*) continue ;;
            esac
            awk -v file="$rel" '
                BEGIN {
                    n = split(ENVIRON["allowed"], lines, "\n")
                    for (i = 1; i <= n; i++) {
                        if (lines[i] == "") { continue }
                        # The reason is after the last "|"; the text of the line can hold a "|".
                        key = lines[i]
                        sub(/\|[^|]*$/, "", key)
                        allow[key] = 1
                    }
                    n = split(ENVIRON["excluded"], lines, "\n")
                    for (i = 1; i <= n; i++) {
                        split(lines[i], parts, "|")
                        if (parts[1] == file) { exit }
                    }
                    word_end = "([^[:alnum:]_]|$)"
                    parse_fn = "serde_json[[:space:]]*::[[:space:]]*(de[[:space:]]*::[[:space:]]*)?(from_str|from_slice|from_reader|from_value)" word_end
                    own_de = "serde_json[[:space:]]*::[[:space:]]*(de[[:space:]]*::[[:space:]]*)?Deserializer[[:space:]]*::[[:space:]]*from_"
                    use_start = "(^|[^[:alnum:]_])use[[:space:]]+(::)?serde_json[[:space:]]*::"
                    use_bad = "(^|[^[:alnum:]_])(from_str|from_slice|from_reader|from_value|Deserializer|self[[:space:]]+as)" word_end
                    crate_alias = "(^|[^[:alnum:]_])serde_json[[:space:]]+as[[:space:]]"
                    test_only = "^[[:space:]]*#\\[cfg\\((test|feature[[:space:]]*=[[:space:]]*\"test-support\")\\)\\]"
                    value_word = "(^|[^[:alnum:]_])Value" word_end
                    parse_json_value = "parse[[:space:]]*::[[:space:]]*<[[:space:]]*(::)?serde_json[[:space:]]*::[[:space:]]*Value[[:space:]]*>"
                    parse_value = "parse[[:space:]]*::[[:space:]]*<[[:space:]]*Value[[:space:]]*>"
                    json_path = "(axum[[:space:]]*::[[:space:]]*)?(extract[[:space:]]*::[[:space:]]*)?Json"
                    extractor = "(^|[^:]):[[:space:]]*" json_path "[[:space:]]*<|(Option|Result)[[:space:]]*<[[:space:]]*" json_path "[[:space:]]*<|(^|[^[:alnum:]_])Json[[:space:]]*(::[[:space:]]*<.*>[[:space:]]*)?::[[:space:]]*from_(request|bytes)|JsonRejection"
                }
                # The text of a line with no string or char literal in it, for counting braces. `in_str` is 1 when a
                # string goes on to the next line.
                function bare(s,    i) {
                    gsub(/\\\\/, "", s)
                    gsub("\047[^\047\\\\]\047|\047\\\\.\047", "", s)
                    gsub(/\\"/, "", s)
                    if (in_str) {
                        i = index(s, "\"")
                        if (i == 0) { return "" }
                        s = substr(s, i + 1)
                        in_str = 0
                    }
                    gsub(/"[^"]*"/, "", s)
                    i = index(s, "\"")
                    if (i > 0) {
                        s = substr(s, 1, i - 1)
                        in_str = 1
                    }
                    return s
                }
                # Follows the `#[cfg(test)]` item over the text `s` of one line; `skip` is 0 at its end.
                function follow(s,    b, c) {
                    s = bare(s)
                    if (!opened) {
                        b = index(s, "{")
                        c = index(s, ";")
                        if (c > 0 && (b == 0 || c < b)) { skip = 0; return }
                        if (b == 0) { return }
                        opened = 1
                    }
                    depth += gsub(/\{/, "{", s) - gsub(/\}/, "}", s)
                    if (depth <= 0) { skip = 0 }
                }
                # The first pass: does the file have a `use serde_json::` that names Value?
                NR == FNR {
                    if ($0 ~ /^[[:space:]]*\/\//) { next }
                    if ($0 ~ use_start) { in_use = 1 }
                    if (in_use && $0 ~ value_word) { imports_value = 1 }
                    if (in_use && index($0, ";")) { in_use = 0 }
                    next
                }
                FNR == 1 { in_use = 0; skip = 0 }
                /^[[:space:]]*\/\// { next }
                skip { follow($0); next }
                $0 ~ test_only {
                    skip = 1
                    opened = 0
                    depth = 0
                    in_str = 0
                    rest = $0
                    sub(test_only, "", rest)
                    follow(rest)
                    next
                }
                {
                    bad = 0
                    if ($0 ~ use_start) { in_use = 1 }
                    if (in_use && $0 ~ use_bad) { bad = 1 }
                    if (in_use && index($0, ";")) { in_use = 0 }
                    if ($0 ~ parse_fn || $0 ~ own_de || $0 ~ crate_alias || $0 ~ parse_json_value || $0 ~ extractor) { bad = 1 }
                    if (imports_value && $0 ~ parse_value) { bad = 1 }
                    if (!bad) { next }
                    text = $0
                    sub(/^[[:space:]]+/, "", text)
                    sub(/[[:space:]]+$/, "", text)
                    if ((file "|" text) in allow) { next }
                    print file ":" FNR ": " $0
                }
            ' "$file" "$file"
        done
)

if [ -n "$found" ]; then
    echo "$found" >&2
    echo "error: production code parses JSON only through ferrobase_json (from_str, from_slice, from_reader, from_value, check_text), which refuses the token keys of serde_json" >&2
    exit 1
fi
echo "production code parses JSON only through ferrobase_json"
