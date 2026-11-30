#!/bin/sh
# publish-update.sh <ios|android> <label> <out root> — builds the fixture with build label <label> (spike-build, no Node),
# compiles it to Hermes bytecode 99, and writes a One.Updates update under <out root>/<platform>/spike-1/.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="$1"; LABEL="$2"; OUT="$3"
WORK=/tmp/spike-update-$PLATFORM-$LABEL
rm -rf "$WORK" && mkdir -p "$WORK" /tmp/uniwind
trap 'echo "export const buildLabel = '"'"'v1'"'"'" > "$ROOT/fixture/lib/build-label.ts"' EXIT
echo "export const buildLabel = '$LABEL'" > "$ROOT/fixture/lib/build-label.ts"
BUILD="$ROOT/scripts/no-node.sh $ROOT/target/release/spike-build"
$BUILD uniwind-probe --app "$ROOT/fixture" --platform "$PLATFORM" --out /tmp/uniwind/$PLATFORM.out 2>/dev/null
$BUILD native --platform "$PLATFORM" --app "$ROOT/fixture" --out "$WORK/bundle.js" --css-module "$ROOT/fixture/global.css=/tmp/uniwind/$PLATFORM.out" 2>&1 | tail -1
$BUILD hermes --bytecode-version 99 --in "$WORK/bundle.js" --out "$WORK/main.jsbundle"
$BUILD publish --platform "$PLATFORM" --runtime-version spike-1 --bundle "$WORK/main.jsbundle" --assets-dir "$WORK/update-assets" --bundle-id "fixture-$LABEL" --out "$OUT"
