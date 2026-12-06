#!/bin/sh
# q6-bundle.sh <ios|android> <out dir> — Q6: the fixture's native bundle with uniwind's native style module made by
# the adapter (spike-build uniwind-native), all with no Node; then Hermes bytecode 99. Writes <out>/bundle.hbc,
# <out>/uniwind-module.js and <out>/redirects.txt (each request that uniwind's resolver rule sent to its components).
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"; OUT="$2"; B="$ROOT/target/release/spike-build"
rm -rf "$OUT"; mkdir -p "$OUT"
scripts_nn() { "$ROOT/scripts/no-node.sh" /usr/bin/env TMPDIR="$OUT" "$@"; }
scripts_nn "$B" uniwind-native --app "$ROOT/fixture" --platform "$P" --out "$OUT/uniwind-module.js"
scripts_nn SPIKE_UNIWIND_REDIRECTS="$OUT/redirects.raw" "$B" native --platform "$P" --app "$ROOT/fixture" --out "$OUT/bundle.js" \
    --css-module "$ROOT/fixture/global.css=$OUT/uniwind-module.js" 2>&1 | tail -1
sed "s#$ROOT/fixture/##g" "$OUT/redirects.raw" | sort -u > "$OUT/redirects.txt"
scripts_nn "$B" hermes --bytecode-version 99 --in "$OUT/bundle.js" --out "$OUT/bundle.hbc"
echo "$P: bytecode version $(od -A n -t u4 -j 8 -N 4 "$OUT/bundle.hbc" | tr -d ' '), $(wc -c < "$OUT/bundle.hbc" | tr -d ' ') bytes; $(wc -l < "$OUT/redirects.txt" | tr -d ' ') redirects"
