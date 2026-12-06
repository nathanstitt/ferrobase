#!/bin/sh
# q6-compare.sh — Q6: uniwind's native style module from the adapter (spike-build, no Node) against the module
# that uniwind's own Metro transformer wrote (spike/tools/uniwind-metro-reference, stored in evidence/q6/reference).
# Also writes the differences of the crate's plain AST JSON (NPM_FORM=0), which the adapter must correct.
# Exits non-zero when a platform is not byte-equal.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
E="$ROOT/answers2/evidence/q6"; OUT="${OUT:-$TMPDIR/q6-compare}"
mkdir -p "$OUT"
cd "$ROOT" && CARGO_HOME="${CARGO_HOME:-$HOME/code/vendor/cargo}" cargo build --release -p spike-build 2>&1 | tail -1
STATUS=0
for P in ios android; do
    scripts/no-node.sh /usr/bin/env TMPDIR="$OUT" "$ROOT/target/release/spike-build" uniwind-native --app "$ROOT/fixture" --platform $P --out "$OUT/$P.uniwind-module.js" --debug-dir "$OUT"
    if cmp -s "$OUT/$P.uniwind-module.js" "$E/reference/$P.uniwind-module.js"; then
        echo "$P: byte-equal to uniwind's Metro transformer ($(wc -c < "$OUT/$P.uniwind-module.js" | tr -d ' ') bytes, sha256 $(shasum -a 256 "$OUT/$P.uniwind-module.js" | cut -c1-16))"
    else
        echo "$P: DIFFERENT"; python3 -I "$ROOT/tools/q6-diff.py" "$E/reference/$P.uniwind-module.js" "$OUT/$P.uniwind-module.js" || true; STATUS=1
    fi
done
cmp -s "$OUT/uniwind.css" "$E/reference/uniwind.css" && echo "artifact uniwind.css: byte-equal" || { echo "artifact uniwind.css: DIFFERENT"; STATUS=1; }
scripts/no-node.sh /usr/bin/env TMPDIR="$OUT" NPM_FORM=0 "$ROOT/target/release/spike-build" uniwind-native --app "$ROOT/fixture" --platform ios --out "$OUT/ios.crate-json.js" 2>/dev/null
python3 -I "$ROOT/tools/q6-diff.py" "$E/reference/ios.uniwind-module.js" "$OUT/ios.crate-json.js" > "$E/diff-without-npm-form.txt" || true
echo "without the npm form of the AST: $(grep -c '^-' "$E/diff-without-npm-form.txt") changed lines (evidence/q6/diff-without-npm-form.txt)"
exit $STATUS
