#!/bin/sh
# q1-compare-codegen.sh <list of spec files> <work dir> — runs @react-native/babel-plugin-codegen (Node, once,
# as the reference) and swc_react_native_codegen (spike-build codegen) on each file, prints both through the
# same SWC printer, and compares. Two known differences are normalised and counted apart:
#   - the crate writes `colorAttribute ?? { process: processColor }`; RN 0.88 writes `colorAttribute`
#     (always set in RN 0.88: ReactNativeStyleAttributes.js:35), and
#   - the crate writes `readonly` on the members of the Flow `NativeCommands` interface (types only).
# Exit 0 only when every file is equal, byte for byte or after the two normalisations.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LIST="$1"; W="$2"
B="$ROOT/target/release/spike-build"
rm -rf "$W" && mkdir -p "$W/in"
i=0
while read -r f; do i=$((i+1)); mkdir -p "$W/in/$i"; cp "$f" "$W/in/$i/"; done < "$LIST"
node "$ROOT/scripts/q1-babel-reference.cjs" "$ROOT/fixture/node_modules" "$W/in"
eq=0; norm=0; differ=0; err=0
for d in $(ls "$W/in" | sort -n); do
    f=$(ls "$W/in/$d" | grep -E '\.(js|ts|tsx)$' | head -1); p="$W/in/$d/$f"; ext=${f##*.}
    if ! "$B" codegen --in "$p" > "$p.rust" 2> "$p.rust.err"; then err=$((err+1)); echo "crate error: $(sed -n ${d}p "$LIST")"; continue; fi
    cp "$p.babel" "$W/babel.$ext"
    "$B" codegen --in "$W/babel.$ext" --reprint > "$p.reprint"
    if cmp -s "$p.rust" "$p.reprint"; then eq=$((eq+1)); continue; fi
    perl -0pe "s/\.colorAttribute \?\? \{\n\s*process: \(\(req\)=>'default' in req \? req\.default : req\)\(require\('react-native\/Libraries\/StyleSheet\/processColor'\)\)\n\s*\}/.colorAttribute/g; s/^(\s*)readonly /\$1/mg" "$p.rust" > "$p.rust.norm"
    perl -0pe "s/^(\s*)readonly /\$1/mg" "$p.reprint" > "$p.reprint.norm"
    if cmp -s "$p.rust.norm" "$p.reprint.norm"; then norm=$((norm+1)); else differ=$((differ+1)); echo "differs: $(sed -n ${d}p "$LIST")"; fi
done
echo "files=$i byte-equal=$eq equal-after-normalising=$norm differ=$differ crate-error=$err"
[ "$differ" = 0 ] && [ "$err" = 0 ]
