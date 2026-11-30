#!/bin/sh
# android-try.sh <bundle file> — put a JS or bytecode bundle in a copy of the release APK, sign it, install and start it
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BT="$ANDROID_HOME/build-tools/$(ls "$ANDROID_HOME/build-tools" | tail -1)"
rm -rf /tmp/apk && mkdir -p /tmp/apk/assets
cp "$1" /tmp/apk/assets/index.android.bundle
cp "$ROOT/reference/bin/fixture-release.apk" /tmp/f.apk
(cd /tmp/apk && zip -q -0 ../f.apk assets/index.android.bundle)
"$BT/zipalign" -f 4 /tmp/f.apk /tmp/f-aligned.apk
"$BT/apksigner" sign --ks "$ROOT/fixture/android/app/debug.keystore" --ks-pass pass:android /tmp/f-aligned.apk
adb -s emulator-5554 uninstall org.ferrobase.spike.fixture >/dev/null 2>&1 || true
adb -s emulator-5554 install /tmp/f-aligned.apk | tail -1
