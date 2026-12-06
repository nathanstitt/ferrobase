#!/bin/sh
# q6-device.sh <ios|android> — Q6 (spike 2): the uniwind screen (app/q6.tsx) on a device, with the bundle of
# q6-bundle.sh (no Node; Hermes bytecode 99) put into a copy of the release binary (as ios-try.sh / android-try.sh).
# Each step reads the app's log lines "Q6 ..." (console.error; os_log / logcat) and asserts them with
# tools/q6-assert.py; screenshots go to answers2/evidence/q6/<platform>-<n>-<what>.png (small, for a person).
# Steps: open (system light) / system dark / system light / setTheme ocean / system dark while ocean (no change) /
# system light / setTheme sunset / setTheme dark / setTheme system / press and hold (active:) / tap disabled /
# landscape (md: breakpoint) / portrait. Exits non-zero when a check fails.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"; BUNDLE="${BUNDLE:-$TMPDIR/q6b-$P/bundle.hbc}"
OUT="${OUT:-/tmp/claude-501/q6dev-$P}"; EV="$ROOT/answers2/evidence/q6"
APP=org.ferrobase.spike.fixture; U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB; AD=emulator-5554
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
[ -f "$BUNDLE" ] || { echo "no bundle $BUNDLE (run q6-bundle.sh $P <dir>)"; exit 2; }
rm -rf "$OUT"; mkdir -p "$OUT" "$EV"
FAIL=0

appearance() { if [ "$P" = ios ]; then xcrun simctl ui $U appearance "$1"; else adb -s $AD shell cmd uimode night "$([ "$1" = dark ] && echo yes || echo no)" >/dev/null; fi; }
maestro_run() { # maestro_run <flow> [-e K=V ...]
    FLOW=$1; shift
    (cd "$OUT" && maestro --device "$DEVICE" test -e APP_ID=$APP "$@" "$ROOT/e2e/maestro/$FLOW.yaml") >> "$OUT/maestro.log" 2>&1
}
shot() { # shot <name>
    if [ "$P" = ios ]; then xcrun simctl io $U screenshot "$OUT/full.png" >/dev/null 2>&1; else adb -s $AD exec-out screencap -p > "$OUT/full.png"; fi
    sips -Z 640 "$OUT/full.png" --out "$EV/$P-$1.png" >/dev/null && echo "  shot $P-$1.png"
}
mark() { MARK=$(wc -l < "$OUT/stream.txt" | tr -d ' '); }
collect() { # collect <step>: the Q6 lines since the last mark
    sleep "${WAIT:-3}"
    tail -n +"$((MARK + 1))" "$OUT/stream.txt" | grep -o 'Q6 .*' | sed 's/[[:space:]]*$//' > "$OUT/$1.log"
    cat "$OUT/$1.log" >> "$OUT/all.log"
}
check() { python3 -I "$ROOT/tools/q6-assert.py" "$@" > "$OUT/check.tmp"; S=$?; tee -a "$OUT/result.txt" < "$OUT/check.tmp"; [ $S = 0 ] || FAIL=1; }

# Install: a clean copy of the release binary with the Q6 bundle. iOS: the copy also allows landscape
# (Info.plist; the iPhone build of One's prebuild is portrait only), for the breakpoint step.
appearance light
if [ "$P" = ios ]; then
    cp -R "$ROOT/reference/bin/Fixture-release.app" "$OUT/Fixture.app"
    cp "$BUNDLE" "$OUT/Fixture.app/main.jsbundle"
    plutil -replace UISupportedInterfaceOrientations -json '["UIInterfaceOrientationPortrait","UIInterfaceOrientationLandscapeLeft","UIInterfaceOrientationLandscapeRight"]' "$OUT/Fixture.app/Info.plist"
    xcrun simctl terminate $U $APP >/dev/null 2>&1; xcrun simctl uninstall $U $APP >/dev/null 2>&1
    xcrun simctl install $U "$OUT/Fixture.app" || exit 1
    DEVICE=$U
    xcrun simctl spawn $U log stream --predicate 'process == "Fixture"' --style compact > "$OUT/stream.txt" 2>/dev/null & STREAM=$!
else
    BT="$ANDROID_HOME/build-tools/$(ls "$ANDROID_HOME/build-tools" | tail -1)"
    mkdir -p "$OUT/apk/assets"; cp "$BUNDLE" "$OUT/apk/assets/index.android.bundle"
    cp "$ROOT/reference/bin/fixture-release.apk" "$OUT/f.apk"
    (cd "$OUT/apk" && zip -q -0 ../f.apk assets/index.android.bundle)
    "$BT/zipalign" -f 4 "$OUT/f.apk" "$OUT/f-aligned.apk" && "$BT/apksigner" sign --ks "$ROOT/fixture/android/app/debug.keystore" --ks-pass pass:android "$OUT/f-aligned.apk" || exit 1
    adb -s $AD uninstall $APP >/dev/null 2>&1; adb -s $AD install "$OUT/f-aligned.apk" >/dev/null || exit 1
    adb -s $AD shell settings put system accelerometer_rotation 0
    DEVICE=$AD
    adb -s $AD logcat -c; adb -s $AD logcat -v raw -s ReactNativeJS:V > "$OUT/stream.txt" 2>/dev/null & STREAM=$!
fi
trap 'kill $STREAM 2>/dev/null' EXIT
: > "$OUT/result.txt"; : > "$OUT/all.log"; sleep 1

echo "== 1 open, system light"
mark; maestro_run q6-open || { echo "  FAIL open: maestro (see $OUT/maestro.log)"; FAIL=1; }
collect open; shot 1-light-system
BOOT=$(grep -o 'Q6 boot id=[0-9]*' "$OUT/open.log" | head -1 | sed 's/.*=//')
echo "  boot id $BOOT" | tee -a "$OUT/result.txt"
check open "$OUT/open.log" "line:^Q6 theme light adaptive=true boot=$BOOT" \
    'style:root:light:backgroundColor="#ffffff"' 'style:root:light:paddingTop=64' 'style:root:light:gap=12' \
    'style:title:light:fontSize=24' 'style:title:light:fontWeight=700' 'style:title:light:color="#111827"' \
    'style:sub:light:color="#6a7282"' 'style:sub:light:fontStyle="italic"' \
    'style:card:light:borderColor="#2563eb"' 'style:card:light:borderWidth=2' 'style:card:light:backgroundColor="#ffffff"' 'style:card:light:borderRadius=16' \
    'style:boxA:light:opacity=0.75' 'style:boxA:light:backgroundColor="#fb2c36"' \
    'style:boxB:light:transform=[{"rotateZ":"45deg"}]' 'style:boxC:light:transform=[{"scaleX":1.1},{"scaleY":1.1}]' 'style:boxC:light:borderRadius=99999' \
    'style:badge:light:position="absolute"' 'style:badgeText:light:textTransform="uppercase"' \
    'style:body:light:textDecorationLine="underline"' 'style:body:light:textAlign="center"' 'style:body:light:lineHeight=24' \
    'style:border:light:borderStyle="dashed"' 'style:themeRow:light:flexWrap="wrap"' \
    'style:bp:light:width=80' 'style:bp:light:backgroundColor="#f6339a"' \
    'layout:boxA:w=64:h=64' 'layout:boxB:w=48:h=48' 'layout:boxC:w=40:h=40' 'layout:bp:w=80:h=32' \
    'layout:press:w=160:h=48' 'layout:disabled:w=128:h=48'

echo "== 2 system dark (no tap; the device setting)"
mark; appearance dark; collect sysdark; shot 2-dark-system
check sysdark "$OUT/sysdark.log" "line:^Q6 theme dark adaptive=true boot=$BOOT" 'noline:^Q6 boot' \
    'style:root:dark:backgroundColor="#0b1120"' 'style:card:dark:backgroundColor="#1d293d"' 'style:card:dark:borderColor="#60a5fa"' \
    'style:sub:dark:color="#99a1af"' 'style:body:dark:color="#f9fafb"' 'style:themeBtn:dark:backgroundColor="#364153"'

echo "== 3 system light"
mark; appearance light; collect syslight
check syslight "$OUT/syslight.log" "line:^Q6 theme light adaptive=true boot=$BOOT" 'noline:^Q6 boot'

echo "== 4 Uniwind.setTheme('ocean') (tap)"
mark; maestro_run q6-theme -e THEME=ocean -e EXPECT=ocean || { echo "  FAIL ocean: maestro"; FAIL=1; }
collect ocean; shot 3-ocean-runtime
check ocean "$OUT/ocean.log" "line:^Q6 theme ocean adaptive=false boot=$BOOT" 'noline:^Q6 boot' \
    'style:root:ocean:backgroundColor="#cffafe"' 'style:card:ocean:borderColor="#0891b2"' 'style:title:ocean:color="#164e63"' 'style:card:ocean:backgroundColor="#ffffff"'

echo "== 5 system dark while the theme is ocean (uniwind: no adaptive theme, so no change)"
mark; appearance dark; collect ocean-sysdark
check ocean-sysdark "$OUT/ocean-sysdark.log" 'noline:^Q6 theme ' 'noline:^Q6 boot'
appearance light; WAIT=2 collect ocean-syslight

echo "== 6 Uniwind.setTheme('sunset')"
mark; maestro_run q6-theme -e THEME=sunset -e EXPECT=sunset || { echo "  FAIL sunset: maestro"; FAIL=1; }
collect sunset; shot 4-sunset-runtime
check sunset "$OUT/sunset.log" "line:^Q6 theme sunset adaptive=false boot=$BOOT" 'noline:^Q6 boot' \
    'style:root:sunset:backgroundColor="#ffedd5"' 'style:card:sunset:borderColor="#ea580c"' 'style:title:sunset:color="#7c2d12"'

echo "== 7 Uniwind.setTheme('dark')"
mark; maestro_run q6-theme -e THEME=dark -e EXPECT=dark || { echo "  FAIL dark: maestro"; FAIL=1; }
collect dark
check dark "$OUT/dark.log" "line:^Q6 theme dark adaptive=false boot=$BOOT" 'style:root:dark:backgroundColor="#0b1120"' 'noline:^Q6 boot'

echo "== 8 Uniwind.setTheme('system') (the device is light)"
mark; maestro_run q6-theme -e THEME=system -e EXPECT=light || { echo "  FAIL system: maestro"; FAIL=1; }
collect system
check system "$OUT/system.log" "line:^Q6 theme light adaptive=true boot=$BOOT" 'noline:^Q6 boot'

echo "== 9 press and hold q6-press (active:bg-amber-500 active:w-56)"
mark; maestro_run q6-hold & HOLD=$!
for _ in $(seq 1 120); do tail -n +"$((MARK + 1))" "$OUT/stream.txt" | grep -q 'Q6 press in' && break; sleep 0.25; done
sleep 0.3; shot 5-pressed-active
wait $HOLD || { echo "  FAIL hold: maestro"; FAIL=1; }
collect hold
check hold "$OUT/hold.log" 'order:^Q6 press in|^Q6 layout press w=224 h=48|^Q6 press out|^Q6 layout press w=160 h=48' 'noline:^Q6 boot'

echo "== 10 tap the disabled button (disabled: no press; disabled:w-32)"
mark; maestro_run q6-tap-disabled || { echo "  FAIL disabled: maestro"; FAIL=1; }
collect disabled
check disabled "$OUT/disabled.log" 'noline:^Q6 press' 'noline:^Q6 boot'

echo "== 11 landscape (md: is 768 wide)"
mark; maestro_run q6-orientation -e ORIENTATION=LANDSCAPE_LEFT || { echo "  FAIL landscape: maestro"; FAIL=1; }
collect landscape; shot 6-landscape-breakpoint
check landscape "$OUT/landscape.log" 'line:^Q6 window w=(7[7-9][0-9]|[89][0-9][0-9]|1[0-9]{3}) ' 'last-layout:bp:w=256' \
    'style:bp:light:width=256' 'style:bp:light:backgroundColor="#7f22fe"' 'noline:^Q6 boot'

echo "== 12 portrait"
mark; maestro_run q6-orientation -e ORIENTATION=PORTRAIT || { echo "  FAIL portrait: maestro"; FAIL=1; }
collect portrait
check portrait "$OUT/portrait.log" 'last-layout:bp:w=80' 'style:bp:light:width=80' 'noline:^Q6 boot'

[ "$P" = android ] && adb -s $AD shell settings put system accelerometer_rotation 1
appearance light
cp "$OUT/all.log" "$EV/$P-app-log.txt"; cp "$OUT/result.txt" "$EV/$P-result.txt"
echo "$P: $(grep -c '^  ok' "$OUT/result.txt") checks ok, $(grep -c '^  FAIL' "$OUT/result.txt") failed" | tee -a "$EV/$P-result.txt"
exit $FAIL
