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
# - a path to `serde_json::Deserializer` or `serde_json::StreamDeserializer` (also by `serde_json::de::`);
# - a `use serde_json::` that names `from_str`, `from_slice`, `from_reader`, `from_value`, `Deserializer`,
#   `StreamDeserializer` or `de`, or that has `*` or `self as`; `serde_json as` (a name for the crate hides the path);
# - a serde_json Value read from text: `parse::<V>`, `V::from_str`, or `: V = ….parse(`, where V is
#   `serde_json::Value`, or `Value` or its `as` name in a file with a `use serde_json::` that names it;
# - axum's `Json` as an extractor: `Json<` (also `axum::Json<`, `extract::Json<`) before any `->` of the line, so in a
#   parameter and not in an answer type; `Json::from_request`, `Json::from_bytes`, `JsonRejection`, or `Json as` in a
#   `use`. `Json(value)` as an answer is not an extractor;
# - a parse of a third-party crate that runs serde_json inside it: `jsonwebtoken::decode` with any type other than
#   `IgnoredAny` (also with no turbofish, where the type is inferred), `jsonwebtoken::insecure_decode`, a
#   `use jsonwebtoken::` that names `decode`, `insecure_decode` or `*`, `jsonwebtoken as`; reqwest's `.json::<` and
#   `.json().await`. A builder call `.json()` with no `.await` on its line (tracing) and `.json(&body)` are not reads.
#
# What the check does not see: `T::deserialize(value)` with a serde_json `Value` as the deserializer (the Value was
# made by a parse that the check does see, or by code); a reqwest `.json()` whose `.await` is on the next line; a parse
# of any other third-party crate that runs serde_json inside it.
#
# A test-only item: a line `#[cfg(test)]` or `#[cfg(feature = "test-support")]` (the shipped build has no
# `test-support`), then after more attribute lines the line of an item (`mod`, `fn`, `impl`, `struct`, `enum`, `union`,
# `use`, `const`, `static`, `type`, `trait`, `macro_rules!`, `extern crate`, after `pub…`, `async`, `unsafe`, `const`,
# `extern`). The item ends at its `;` when that comes before a `{` (`mod tests;`), else at the `}` that closes its first
# `{`, so production code after a test module is checked. When the line after the attribute is not an item (a field, an
# argument, a statement, a match arm), only that line is skipped. Braces are counted without string and char literals
# and comments (each can go on over lines). A raw string with a `"` in it can still end an item early (more is checked)
# or late: the test of this check runs it on the real tree too.
#
# An allowed line is in `allowed` below: `file|line text with no indent|reason`. A changed line is checked again. A site
# goes on the list only for one of these reasons: `g118 adopts` (the stored json reads of lane g118, which moves them),
# `custom visitor, no Value` (a seed or `IgnoredAny` that builds no Value, so no token key has a meaning) or
# `own Deserializer after check_text` (ferrobase_json::check_text runs on the same bytes first).
# A file that cannot be listed or read is an error (exit 2), never a pass.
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
crates/ferrobase-convert/src/service.rs|let mut probe = serde_json::Deserializer::from_str(text);|custom visitor, no Value (is_one_json_value)
crates/ferrobase-convert/src/service.rs|let mut deserializer = serde_json::Deserializer::from_str(text);|own Deserializer after check_text (parse_value)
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

# The awk program reads each file two times: the first pass finds the names of serde_json's Value in its `use` lines.
program='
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
    sp = "[[:space:]]*"
    word_start = "(^|[^[:alnum:]_])"
    word_end = "([^[:alnum:]_]|$)"
    sj = "(::)?serde_json" sp "::" sp "(de" sp "::" sp ")?"
    parse_fn = sj "(from_str|from_slice|from_reader|from_value)" word_end
    own_de = sj "(Deserializer|StreamDeserializer)" word_end
    use_any = word_start "use[[:space:]]"
    use_start = word_start "use[[:space:]]+(::)?serde_json" sp "::"
    use_bad = word_start "(from_str|from_slice|from_reader|from_value|Deserializer|StreamDeserializer|de|self[[:space:]]+as)" word_end "|\\*"
    crate_alias = word_start "serde_json[[:space:]]+as[[:space:]]"
    json_alias = word_start "Json[[:space:]]+as[[:space:]]"
    value_word = word_start "Value" word_end
    sj_value = sj "(value" sp "::" sp ")?Value"
    json_type = "(^|[^[:alnum:]_:])(axum" sp "::" sp ")?(extract" sp "::" sp ")?Json" sp "<"
    json_call = word_start "Json" sp "(::" sp "<.*>" sp ")?::" sp "from_(request|bytes)|JsonRejection"
    jwt = "(::)?jsonwebtoken" sp "::" sp
    jwt_decode = jwt "(decode|insecure_decode)" word_end
    jwt_ignored = jwt "decode" sp "::" sp "<" sp "(serde" sp "::" sp "de" sp "::" sp ")?IgnoredAny" sp ">"
    jwt_use_start = word_start "use[[:space:]]+(::)?jsonwebtoken" sp "::"
    jwt_use_bad = word_start "(decode|insecure_decode)" word_end "|\\*"
    jwt_alias = word_start "jsonwebtoken[[:space:]]+as[[:space:]]"
    json_read = "\\." sp "json" sp "(::" sp "<|\\(" sp "\\)" sp "\\." sp "await" word_end ")"
    test_only = "^[[:space:]]*#\\[cfg\\((test|feature[[:space:]]*=[[:space:]]*\"test-support\")\\)\\]"
    attribute = "^[[:space:]]*#\\[[^]]*\\][[:space:]]*"
    item_start = "^[[:space:]]*(pub(\\([^)]*\\))?[[:space:]]+)?((const|async|unsafe|extern([[:space:]]+\"[^\"]*\")?)[[:space:]]+)*(mod|fn|impl|struct|enum|union|use|const|static|type|trait|macro_rules!|extern[[:space:]]+crate)" word_end
}
# The regexes of a serde_json Value read from text, with `v` (the names of the Value).
function value_reads(v) {
    parse_value = "parse" sp "::" sp "<" sp v sp ">"
    ascribed_value = ":" sp v sp "=[^;]*\\.parse" sp "\\("
    from_str_value = word_start v sp "::" sp "from_str" word_end
}
# The text of a line with no string or char literal and no comment in it, for counting braces. `in_str` and `in_block`
# are 1 when a string or a block comment goes on to the next line.
function bare(s,    out, token, j) {
    gsub(/\\\\/, "", s)
    gsub("\047[^\047\\\\]\047|\047\\\\.\047", "", s)
    gsub(/\\"/, "", s)
    out = ""
    if (in_block) {
        j = index(s, "*/")
        if (j == 0) { return "" }
        s = substr(s, j + 2)
        in_block = 0
    }
    if (in_str) {
        j = index(s, "\"")
        if (j == 0) { return "" }
        s = substr(s, j + 1)
        in_str = 0
    }
    while (match(s, /"|\/\/|\/\*/)) {
        token = substr(s, RSTART, RLENGTH)
        out = out substr(s, 1, RSTART - 1)
        s = substr(s, RSTART + RLENGTH)
        if (token == "//") { s = ""; break }
        if (token == "/*") {
            j = index(s, "*/")
            if (j == 0) { in_block = 1; s = ""; break }
            s = substr(s, j + 2)
            continue
        }
        j = index(s, "\"")
        if (j == 0) { in_str = 1; s = ""; break }
        s = substr(s, j + 1)
    }
    return out s
}
# Follows the test-only item over the text `s` of one line; `skip` is 0 at its end.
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
# After a test-only attribute: the line `s` is skipped, and when it starts an item, the item to its end.
function after_attribute(s) {
    if (s !~ item_start) { return }
    skip = 1
    opened = 0
    depth = 0
    in_str = 0
    in_block = 0
    follow(s)
}
NR == FNR {
    if ($0 ~ /^[[:space:]]*\/\//) { next }
    if ($0 ~ use_start) { in_use = 1 }
    if (in_use) {
        s = $0
        while (match(s, /Value[[:space:]]+as[[:space:]]+[[:alnum:]_]+/)) {
            name = substr(s, RSTART, RLENGTH)
            sub(/^Value[[:space:]]+as[[:space:]]+/, "", name)
            names = names (names == "" ? "" : "|") name
            s = substr(s, 1, RSTART - 1) substr(s, RSTART + RLENGTH)
        }
        if (s ~ value_word && !has_value) {
            has_value = 1
            names = names (names == "" ? "" : "|") "Value"
        }
    }
    if (in_use && index($0, ";")) { in_use = 0 }
    next
}
FNR == 1 {
    in_use = 0
    in_any_use = 0
    in_jwt_use = 0
    skip = 0
    pending = 0
    has_names = names != ""
    if (has_names) { value_reads("(" names ")") }
    sj_parse_value = "parse" sp "::" sp "<" sp sj_value sp ">"
    sj_ascribed_value = ":" sp sj_value sp "=[^;]*\\.parse" sp "\\("
    sj_from_str_value = sj_value sp "::" sp "from_str" word_end
}
/^[[:space:]]*\/\// { next }
skip { follow($0); next }
pending {
    if ($0 ~ /^[[:space:]]*$/) { next }
    rest = $0
    while (rest ~ attribute) { sub(attribute, "", rest) }
    if (rest ~ /^[[:space:]]*$/) { next }
    pending = 0
    after_attribute(rest)
    next
}
$0 ~ test_only {
    rest = $0
    sub(test_only, "", rest)
    while (rest ~ attribute) { sub(attribute, "", rest) }
    if (rest ~ /^[[:space:]]*$/) { pending = 1; next }
    after_attribute(rest)
    next
}
{
    bad = 0
    if ($0 ~ use_any) { in_any_use = 1 }
    if ($0 ~ use_start) { in_use = 1 }
    if (in_use && $0 ~ use_bad) { bad = 1 }
    if (in_any_use && $0 ~ json_alias) { bad = 1 }
    if ($0 ~ jwt_use_start) { in_jwt_use = 1 }
    if (in_jwt_use && $0 ~ jwt_use_bad) { bad = 1 }
    if (index($0, ";")) { in_use = 0; in_any_use = 0; in_jwt_use = 0 }
    if ($0 ~ parse_fn || $0 ~ own_de || $0 ~ crate_alias || $0 ~ json_call) { bad = 1 }
    if ($0 ~ jwt_alias || $0 ~ json_read) { bad = 1 }
    # A decode into `IgnoredAny` builds no Value; each other decode of the line is a read.
    decodes = $0
    gsub(jwt_ignored, "", decodes)
    if (decodes ~ jwt_decode) { bad = 1 }
    if ($0 ~ sj_parse_value || $0 ~ sj_ascribed_value || $0 ~ sj_from_str_value) { bad = 1 }
    if (has_names && ($0 ~ parse_value || $0 ~ ascribed_value || $0 ~ from_str_value)) { bad = 1 }
    head = $0
    i = index(head, "->")
    if (i > 0) { head = substr(head, 1, i - 1) }
    if (head ~ json_type) { bad = 1 }
    if (!bad) { next }
    text = $0
    sub(/^[[:space:]]+/, "", text)
    sub(/[[:space:]]+$/, "", text)
    if ((file "|" text) in allow) { next }
    print file ":" FNR ": " $0
}
'

work=$(mktemp -d)
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT
if ! find -H "$root/crates" -name '*.rs' -print >"$work/listed"; then
    echo "error: cannot list each file under $root/crates" >&2
    exit 2
fi
sort "$work/listed" >"$work/files"
: >"$work/found"
while IFS= read -r file; do
    rel=${file#"$root"/}
    crate=${rel#crates/}
    crate=${crate%%/*}
    case $rel in
    (crates/ferrobase-json/* | crates/ferrobase-pkg-fbtest/* | */test_support.rs) continue ;;
    ("crates/$crate/src/"*) ;;
    (*) continue ;;
    esac
    if [ ! -r "$file" ] || ! awk -v file="$rel" "$program" "$file" "$file" >>"$work/found"; then
        echo "error: cannot check $rel" >&2
        exit 2
    fi
done <"$work/files"

if [ -s "$work/found" ]; then
    cat "$work/found" >&2
    echo "error: production code parses JSON only through ferrobase_json (from_str, from_slice, from_reader, from_value, check_text), which refuses the token keys of serde_json" >&2
    exit 1
fi
echo "production code parses JSON only through ferrobase_json"
