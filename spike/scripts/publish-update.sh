#!/bin/sh
# publish-update.sh <ios|android> <label> <out root> — builds the fixture with build label <label> (spike-build, no Node),
# compiles it to Hermes bytecode 99, and writes a One.Updates update under <out root>/<platform>/<RV>/.
# Spike 2 (env): RV (runtimeVersion, default spike-1); CREATED_AT (default now); ID_FROM_INPUTS=1: the manifest id and
# metadata.bundleId are the bundle id, a hash of the build inputs (spike-build bundle-id).
# Task 8: HBC=js publishes the plain JS bundle (no Hermes step; Hermes runs JS source too). Its id gets the suffix -js.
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
if [ "$HBC" = js ]; then
    cp "$WORK/bundle.js" "$WORK/main.jsbundle"
else
    $BUILD hermes --bytecode-version "${HBC:-99}" --in "$WORK/bundle.js" --out "$WORK/main.jsbundle"
fi
BUNDLE_ID="fixture-$LABEL"; ID_ARGS=
if [ -n "$ID_FROM_INPUTS" ]; then
    if [ "$HBC" = js ]; then
        BUNDLE_ID=$($BUILD bundle-id --app "$ROOT/fixture" --platform "$PLATFORM" --bytecode-version 99)-js
    else
        BUNDLE_ID=$($BUILD bundle-id --app "$ROOT/fixture" --platform "$PLATFORM" --bytecode-version "${HBC:-99}")
    fi
    ID_ARGS="--id $BUNDLE_ID"
fi
[ -n "$CREATED_AT" ] && ID_ARGS="$ID_ARGS --created-at $CREATED_AT"
$BUILD publish --platform "$PLATFORM" --runtime-version "${RV:-spike-1}" --bundle "$WORK/main.jsbundle" --assets-dir "$WORK/update-assets" --bundle-id "$BUNDLE_ID" $ID_ARGS --out "$OUT"
