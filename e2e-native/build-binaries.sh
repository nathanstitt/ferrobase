#!/bin/bash
# build-binaries.sh <ios|android> — the release binary of the native e2e fixture (e2e-native/fixture).
#
# The binary embeds the bundle of `ferrobase build-native` (Hermes bytecode), not One's Metro bundle:
#   iOS      bin/Fixture-release.app   (simulator, arm64 and x86_64; main.jsbundle = bundle.hbc)
#   Android  bin/fixture-release.apk   (four ABIs, signed with the generated project's debug keystore)
# Its runtimeVersion is `ferrobase fingerprint --platform <p>` of the fixture on a clean install, and the `id` of
# its embedded manifest (one-updates-embedded.json) is the bundle id of `ferrobase build-native`.
#
# Needs: pnpm, cargo (the caller's CARGO_HOME is used), Xcode and CocoaPods for iOS, JAVA_HOME (JDK 17) and
# ANDROID_HOME for Android, about 18 GB of free disk. Took about 7 min (iOS) and 9 min (Android) on an M-series Mac.
# The native app name is `Fixture` in two places that must agree: native.app.name in vite.config.ts (One's
# prebuild) and ferrobase.nativeAppName in package.json (build-native); crates/ferrobase-build/tests/native.rs
# checks it. The scheme is `ferrobasefixture`, the bundle identifier `org.ferrobase.e2e.fixture`.
# Not in this script: the update URL (no updates are served; part 5c) and the Android network config by build
# type (open decision): the Android binary has the network config of One's generated project.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) ;;
    *) echo "usage: e2e-native/build-binaries.sh <ios|android>" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
BIN="$HERE/bin"
OUT="$HERE/out/$PLATFORM"
LOGS="$HERE/out/logs"
FERROBASE="$REPO/target/debug/ferrobase"
NEED_GB=18

FREE_GB=$(df -g "$HERE" | awk 'NR == 2 { print $4 }')
echo "free disk: ${FREE_GB} GB (a native build needs about ${NEED_GB} GB)"
if [ "$FREE_GB" -lt "$NEED_GB" ]; then
    echo "error: less than ${NEED_GB} GB free on the volume of $HERE; stop" >&2
    exit 1
fi
if [ "$PLATFORM" = android ]; then
    [ -n "${JAVA_HOME:-}" ] || { echo "error: set JAVA_HOME to a JDK 17 (Gradle)" >&2; exit 1; }
    [ -n "${ANDROID_HOME:-}" ] || { echo "error: set ANDROID_HOME to the Android SDK" >&2; exit 1; }
fi
mkdir -p "$BIN" "$LOGS"

step() { echo "== $*"; }

step "ferrobase (debug build)"
(cd "$REPO" && cargo build -p ferrobase)

step "clean install of the fixture"
# One's prebuild and its bundle phases patch node_modules in place: start from a clean install, so that the
# fingerprint and the bundle are those of the source.
cd "$FIXTURE"
rm -rf node_modules
pnpm install --frozen-lockfile

step "fingerprint and bundle (no Node in the build: PATH has only the system directories)"
RV=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint --app "$FIXTURE" --platform "$PLATFORM")
echo "fingerprint ($PLATFORM): $RV"
env PATH=/usr/bin:/bin "$FERROBASE" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$OUT" \
    --fingerprint "$RV" --json > "$OUT.json"
BUNDLE_ID=$(sed -n 's/.*"bundleId":"\([0-9a-f]*\)".*/\1/p' "$OUT.json")
[ -n "$BUNDLE_ID" ] || { echo "error: no bundleId in $OUT.json" >&2; exit 1; }
[ -f "$OUT/bundle.hbc" ] || { echo "error: no $OUT/bundle.hbc" >&2; exit 1; }
echo "bundle id ($PLATFORM): $BUNDLE_ID"
# The embedded manifest of One.Updates; One's bundle phase would write a random UUID as the id.
CREATED_AT=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
EMBEDDED="{\"id\":\"$BUNDLE_ID\",\"createdAt\":\"$CREATED_AT\",\"runtimeVersion\":\"$RV\"}"

step "one prebuild --platform $PLATFORM"
# vite.config.ts reads the runtimeVersion from FIXTURE_RUNTIME_VERSION (the fingerprint hashes vite.config.ts).
FIXTURE_RUNTIME_VERSION="$RV" pnpm exec one prebuild --platform "$PLATFORM"

START=$(date +%s)
if [ "$PLATFORM" = ios ]; then
    step "xcodebuild (Release, simulator)"
    # Clean rule: delete only the derived data of this build. Deleting all of ios/build also deletes files that
    # pod install wrote there.
    rm -rf "$FIXTURE/ios/build/dd"
    cd "$FIXTURE/ios"
    # SKIP_BUNDLING: React Native's bundle phase does not run Metro; the bundle comes from build-native below.
    SKIP_BUNDLING=1 xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Release -sdk iphonesimulator \
        -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build > "$LOGS/ios-xcodebuild.log" 2>&1 \
        || { grep -E "error:|BUILD FAILED" "$LOGS/ios-xcodebuild.log" | sort -u | head -40; exit 1; }
    DST="$BIN/Fixture-release.app"
    rm -rf "$DST"
    cp -R build/dd/Build/Products/Release-iphonesimulator/Fixture.app "$DST"
    [ ! -e "$DST/main.jsbundle" ] || { echo "error: the bundle phase wrote main.jsbundle (SKIP_BUNDLING ignored)" >&2; exit 1; }
    cp "$OUT/bundle.hbc" "$DST/main.jsbundle"
    [ ! -d "$OUT/assets" ] || cp -R "$OUT/assets" "$DST/"
    printf '%s' "$EMBEDDED" > "$DST/one-updates-embedded.json"
    # The files above changed the app after Xcode signed it: sign it again (ad hoc, as Xcode does for the simulator).
    codesign --force --sign - --timestamp=none "$DST" > /dev/null
    step "check the app"
    cmp "$OUT/bundle.hbc" "$DST/main.jsbundle"
    [ "$(plutil -extract OneUpdatesRuntimeVersion raw "$DST/Info.plist")" = "$RV" ] \
        || { echo "error: Info.plist OneUpdatesRuntimeVersion is not $RV" >&2; exit 1; }
    ! plutil -extract OneUpdatesURL raw "$DST/Info.plist" > /dev/null 2>&1 \
        || { echo "error: the app has an update URL" >&2; exit 1; }
    codesign --verify "$DST"
else
    step "gradle (assembleRelease)"
    # Clean rule: delete Gradle's state and every build output (a stale one can hide a change of the project).
    rm -rf "$FIXTURE/android/.gradle"
    find "$FIXTURE/android" "$FIXTURE/node_modules" -type d \( -name build -path '*/android/*' -o -name .cxx \) -prune \
        -exec rm -rf {} +
    cd "$FIXTURE/android"
    # The bundle, its images and the embedded manifest go into the app's sources. The task that runs Metro (and
    # writes One's embedded manifest) is disabled, not left out with -x: the resource merge reads its output
    # directory, which Gradle refuses for a task that is not in the graph.
    INIT="$HERE/out/skip-metro-bundle.gradle"
    cat > "$INIT" <<'GRADLE'
allprojects {
    tasks.matching { it.name == 'createBundleReleaseJsAndAssets' }.configureEach { enabled = false }
}
GRADLE
    ASSETS=app/src/main/assets
    mkdir -p "$ASSETS"
    cp "$OUT/bundle.hbc" "$ASSETS/index.android.bundle"
    printf '%s' "$EMBEDDED" > "$ASSETS/one-updates-embedded.json"
    for dir in "$OUT"/drawable-*; do
        [ -d "$dir" ] || continue
        mkdir -p "app/src/main/res/$(basename "$dir")"
        cp "$dir"/* "app/src/main/res/$(basename "$dir")/"
    done
    { ./gradlew generateCodegenArtifactsFromSchema && ./gradlew --init-script "$INIT" assembleRelease; } \
        > "$LOGS/android-gradle.log" 2>&1 \
        || { grep -E "error|FAILURE|What went wrong" -A3 "$LOGS/android-gradle.log" | head -40; exit 1; }
    grep -q "Task :app:createBundleReleaseJsAndAssets SKIPPED" "$LOGS/android-gradle.log" \
        || { echo "error: the Metro bundle task was not skipped" >&2; exit 1; }
    DST="$BIN/fixture-release.apk"
    cp app/build/outputs/apk/release/app-release.apk "$DST"
    step "check the APK"
    unzip -p "$DST" assets/index.android.bundle | cmp - "$OUT/bundle.hbc"
    [ "$(unzip -p "$DST" assets/one-updates-embedded.json)" = "$EMBEDDED" ] \
        || { echo "error: the APK's embedded manifest is not the one of this script" >&2; exit 1; }
    AAPT2=$(ls -d "$ANDROID_HOME"/build-tools/*/aapt2 | tail -1)
    "$AAPT2" dump resources "$DST" > "$LOGS/android-resources.txt"
    grep -A1 "string/one_updates_runtime_version" "$LOGS/android-resources.txt" | grep -q "\"$RV\"" \
        || { echo "error: the APK's runtime version is not $RV" >&2; exit 1; }
    for image in "$OUT"/drawable-*/*; do
        grep -q " drawable/$(basename "${image%.*}")$" "$LOGS/android-resources.txt" \
            || { echo "error: the APK has no resource for $image" >&2; exit 1; }
    done
    ! "$AAPT2" dump xmltree --file AndroidManifest.xml "$DST" | grep -q "dev.onejs.updates.url" \
        || { echo "error: the APK has an update URL" >&2; exit 1; }
fi
echo "native build: $(( $(date +%s) - START )) s"

step "restore a clean install"
# prebuild patched node_modules (`*.vxrn.original`); the next build and the Rust tests read a clean install.
cd "$FIXTURE"
rm -rf node_modules
pnpm install --frozen-lockfile
AFTER=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint --app "$FIXTURE" --platform "$PLATFORM")
[ "$AFTER" = "$RV" ] || { echo "error: the fingerprint changed from $RV to $AFTER" >&2; exit 1; }
du -sh "$DST" | sed 's/^/size: /'
echo "$PLATFORM: $DST runtimeVersion=$RV bundleId=$BUNDLE_ID"
