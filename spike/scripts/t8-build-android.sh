#!/bin/sh
# t8-build-android.sh [http|tls] — Task 8 of spike 2: the fixture's Android Release APK for a real phone (arm64-v8a only,
# signed with the fixture's debug keystore). The argument selects the network security config (t8-native-config.sh):
#   http (default)  clear text permitted (development binary) -> reference/bin/fixture-phone.apk
#   tls             clear text off, user CAs trusted          -> reference/bin/fixture-phone-tls.apk
# Both are the Release build type (the bundle is embedded; a debug build loads JS from a dev server). The product's
# mapping (debug build type: clear text allowed; release: not) is in answers2/Q7-phones.md.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="${1:-http}"
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
RV=$(TRANSPORT="$T" "$ROOT/scripts/t8-native-config.sh" | sed -n 's/^android //p')
[ -n "$RV" ] || { echo "t8-native-config.sh failed" >&2; exit 1; }
echo "transport $T, fingerprint (runtimeVersion): $RV"
case "$T" in http) DST="$ROOT/reference/bin/fixture-phone.apk" ;; *) DST="$ROOT/reference/bin/fixture-phone-tls.apk" ;; esac
cd "$ROOT/fixture/android"
LOG=build/t8-android-$T.log; mkdir -p build
{ ./gradlew generateCodegenArtifactsFromSchema && ./gradlew assembleRelease -PreactNativeArchitectures=arm64-v8a; } > "$LOG" 2>&1 \
    || { grep -E "error|FAILURE|What went wrong" -A3 "$LOG" | head -40; exit 1; }
cp app/build/outputs/apk/release/app-release.apk "$DST"
unzip -p "$DST" assets/one-updates-embedded.json | grep -q "\"runtimeVersion\":\"$RV\"" || { echo "embedded runtimeVersion is not $RV" >&2; exit 1; }
AAPT2=$(ls -d "${ANDROID_HOME:-$HOME/Library/Android/sdk}"/build-tools/*/aapt2 | tail -1)
# the release build shortens resource paths: find the file of xml/network_security_config
NSC_RES=$("$AAPT2" dump resources "$DST" | grep -A1 "xml/network_security_config" | sed -n 's/.*(file) \(res[^ ]*\).*/\1/p')
"$AAPT2" dump xmltree --file "$NSC_RES" "$DST" | grep -E "cleartextTrafficPermitted|src="
"$AAPT2" dump xmltree --file AndroidManifest.xml "$DST" | grep -E "usesCleartextTraffic|networkSecurityConfig"
ls -la "$DST"
