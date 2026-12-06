#!/bin/sh
# t5-repro.sh <app dir 1> <app dir 2> — Task 5 of spike 2: build the same fixture in two directories with spike-build
# (no Node) and compare the bundle id, the JS bundle, the bytecode and the asset files. Exits non-zero on a difference.
# Each directory must hold a copy of the fixture with its own `pnpm install --offline --frozen-lockfile`.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD="$ROOT/scripts/no-node.sh $ROOT/target/release/spike-build"
STATUS=0
for P in ios android; do
    for N in 1 2; do
        eval "APP=\$$N"
        W="/tmp/spike2-repro-out-$P-$N"; rm -rf "$W"; mkdir -p "$W"
        $BUILD uniwind-probe --app "$APP" --platform "$P" --out "$W/uniwind.out" 2>/dev/null
        $BUILD native --platform "$P" --app "$APP" --out "$W/bundle.js" --css-module "$APP/global.css=$W/uniwind.out" > /dev/null 2>&1
        $BUILD hermes --bytecode-version 99 --in "$W/bundle.js" --out "$W/main.jsbundle"
        $BUILD bundle-id --app "$APP" --platform "$P" --bytecode-version 99 > "$W/bundle-id"
    done
    A="/tmp/spike2-repro-out-$P-1"; B="/tmp/spike2-repro-out-$P-2"
    echo "$P bundle id: $(cat "$A/bundle-id") / $(cat "$B/bundle-id")"
    for F in uniwind.out bundle.js main.jsbundle; do
        echo "$P $F: $(shasum -a 256 "$A/$F" | cut -c1-16) / $(shasum -a 256 "$B/$F" | cut -c1-16) ($(wc -c < "$A/$F" | tr -d ' ') bytes)"
        cmp -s "$A/$F" "$B/$F" || { echo "  DIFFERENT: $P $F"; STATUS=1; }
    done
    if diff -r "$A/update-assets" "$B/update-assets" > /dev/null; then echo "$P assets: same ($(find "$A/update-assets" -type f | wc -l | tr -d ' ') files)"; else echo "  DIFFERENT: $P assets"; STATUS=1; fi
    cmp -s "$A/bundle-id" "$B/bundle-id" || { echo "  DIFFERENT: $P bundle id"; STATUS=1; }
    # does an absolute path of the build machine end up in the bundle?
    for N in 1 2; do eval "APP=\$$N"; grep -c "$APP" "/tmp/spike2-repro-out-$P-$N/bundle.js" | sed "s|^|$P bundle.js lines with the app path $N: |"; done
done
exit $STATUS
