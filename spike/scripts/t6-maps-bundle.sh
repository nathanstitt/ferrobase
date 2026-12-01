#!/bin/sh
# t6-maps-bundle.sh <app copy> <out root> — Task 6 of spike 2: in a COPY of the fixture (own pnpm install), add
# react-native-maps and a screen that imports it, compute the fingerprint of that project, and publish its bundle for
# both platforms under <out root>/hbc-99/<platform>/<fingerprint>/ (no Node in the build). Prints the fingerprint.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$(cd "$1" && pwd)"; OUT="$2"
BUILD="$ROOT/scripts/no-node.sh $ROOT/target/release/spike-build"
grep -q '"react-native-maps"' "$APP/package.json" || (cd "$APP" && pnpm add react-native-maps@1.29.11 >/dev/null)
cat > "$APP/app/maps.tsx" <<'EOF'
// Spike 2, Task 6: a screen that imports a native module the installed binary does not have.
import MapView from 'react-native-maps'

export default function Maps() {
    return <MapView style={{ flex: 1 }} />
}
EOF
echo "export const buildLabel = 'M'" > "$APP/lib/build-label.ts"
FP=$("$ROOT/target/release/fingerprint" --app "$APP" --bytecode-version 99 2>/dev/null)
for P in ios android; do
    W="/tmp/spike2-maps-$P"; rm -rf "$W"; mkdir -p "$W"
    $BUILD uniwind-probe --app "$APP" --platform "$P" --out "$W/uniwind.out" 2>/dev/null
    $BUILD native --platform "$P" --app "$APP" --out "$W/bundle.js" --css-module "$APP/global.css=$W/uniwind.out" >/dev/null 2>&1
    $BUILD hermes --bytecode-version 99 --in "$W/bundle.js" --out "$W/main.jsbundle"
    grep -q "RNMapsAirModule\|RNMapsMapView" "$W/bundle.js" || { echo "maps code not in the $P bundle" >&2; exit 1; }
    ID=$($BUILD bundle-id --app "$APP" --platform "$P" --bytecode-version 99)
    $BUILD publish --platform "$P" --runtime-version "$FP" --bundle "$W/main.jsbundle" --assets-dir "$W/update-assets" --bundle-id "$ID" --id "$ID" --out "$OUT/hbc-99" >/dev/null
done
echo "$FP"
