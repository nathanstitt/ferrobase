#!/bin/sh
# q2-depfix-e2e.sh <ios|android> — One's whatwg-url-without-unicode patch as an in-memory transform.
# Builds the fixture's bundle twice (no Node): without the patch, and with SPIKE_DEPFIX=whatwg-punycode.
# For each: checks the bundle text, installs it in the release binary, runs the depfix and smoke flows.
# Exit 0 only when: the patched text is in the second bundle and not in the first, both runs pass,
# and the file in node_modules is byte-identical before and after (no change on disk).
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"
OUT=/tmp/s2-depfix-$P
FILE="$ROOT/fixture/node_modules/whatwg-url-without-unicode/lib/url-state-machine.js"
# minified form: (x.ucs2decode||x.ucs2.decode)
PATCHED_RE='[(][A-Za-z_$][A-Za-z0-9_$]*[.]ucs2decode[|][|][A-Za-z_$][A-Za-z0-9_$]*[.]ucs2[.]decode[)]'
rm -rf "$OUT" && mkdir -p "$OUT"
BEFORE=$(shasum -a 256 "$FILE" | cut -d' ' -f1)
"$ROOT/scripts/no-node.sh" "$ROOT/target/release/spike-build" uniwind-probe --app "$ROOT/fixture" --platform "$P" --out "$OUT/uniwind.out"
if [ "$P" = ios ]; then DEVICE=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB; else DEVICE=emulator-5554; fi
STATUS=0
for MODE in without with; do
    if [ $MODE = with ]; then FIX=whatwg-punycode; else FIX=none; fi
    "$ROOT/scripts/no-node.sh" /usr/bin/env SPIKE_DEPFIX=$FIX SPIKE_DEPFIX_LOG=1 "$ROOT/target/release/spike-build" native --platform "$P" \
        --app "$ROOT/fixture" --out "$OUT/$MODE/bundle.js" --css-module "$ROOT/fixture/global.css=$OUT/uniwind.out" > "$OUT/$MODE.build.log" 2>&1
    N=$(grep -oE "$PATCHED_RE" "$OUT/$MODE/bundle.js" | wc -l | tr -d ' ')
    echo "$MODE patch: occurrences of the patched expression in the bundle: $N; $(grep -c 'depfix: applied' "$OUT/$MODE.build.log" || true) module(s) changed in memory"
    if [ $MODE = with ] && [ "$N" = 0 ]; then echo "FAIL: patched text missing"; STATUS=1; fi
    if [ $MODE = without ] && [ "$N" != 0 ]; then echo "FAIL: patched text present without the patch"; STATUS=1; fi
    if [ "$P" = ios ]; then "$ROOT/scripts/ios-try.sh" "$OUT/$MODE/bundle.js" >/dev/null; else "$ROOT/scripts/android-try.sh" "$OUT/$MODE/bundle.js" >/dev/null 2>&1; fi
    for FLOW in depfix smoke; do
        if (cd /tmp && maestro --device "$DEVICE" test -e APP_ID=org.ferrobase.spike.fixture "$ROOT/e2e/maestro/$FLOW.yaml") > "$OUT/$MODE.$FLOW.log" 2>&1; then R=pass; else R=FAIL; STATUS=1; fi
        echo "$MODE patch: flow $FLOW $R ($(grep -c COMPLETED "$OUT/$MODE.$FLOW.log") steps completed)"
    done
done
AFTER=$(shasum -a 256 "$FILE" | cut -d' ' -f1)
if [ "$BEFORE" = "$AFTER" ] && [ ! -e "$FILE.vxrn.original" ]; then echo "node_modules file unchanged: $AFTER"; else echo "FAIL: node_modules file changed"; STATUS=1; fi
echo "$P: exit $STATUS"
exit $STATUS
