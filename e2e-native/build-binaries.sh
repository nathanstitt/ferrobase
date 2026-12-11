#!/bin/bash
# build-binaries.sh <ios|android> — the release binary of the native e2e fixture (e2e-native/fixture).
#
# Usage (macOS, from any directory; run the two platforms one after the other, not at the same time):
#   CARGO_HOME=... e2e-native/build-binaries.sh ios
#   JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/build-binaries.sh android
# Then run the flows with e2e-native/run.sh <ios|android>. Build the binary again when run.sh says that it is
# missing or stale: after a change of the fixture's native side (its fingerprint) or, on Android, of its images and
# other assets (they are resources of the APK).
#
# The binary embeds the bundle of `ferrobase build-native` (Hermes bytecode), not One's Metro bundle:
#   iOS      bin/Fixture-release.app   (simulator, arm64 and x86_64; main.jsbundle = bundle.hbc)
#   Android  bin/fixture-release.apk   (four ABIs, signed with the generated project's debug keystore)
# Its runtimeVersion is `ferrobase fingerprint --platform <p>` of the fixture on a clean install, after `ferrobase ota
# patch --check` proved that the installed One has the launcher patch. Its embedded manifest (one-updates-embedded.json)
# is the output of `ferrobase ota embed` (design 5c, section 12): the `id` is the update id of the bundle and the
# `createdAt` 1970-01-01T00:00:00.000Z, so that a server that names this bundle names the binary's own bundle (N2).
# iOS: the fingerprint reads the committed ios/one-link-set.json (the One feature groups and SDK frameworks that the
# Release pod links); `one prebuild` must write the same file again. `ferrobase ota embed` reads what the Release pod
# compiled (ios/Pods/Target Support Files), refuses a compiled set that is not the set of that file or of the embedded
# bundle, and writes the app's link-set record, ferrobase-link-set.json (spec section 6); the binary record
# (lib/record.sh) gets the bundle's set too.
# The fixture's node_modules has the launcher patch of One (patches/one@2.24.0.patch, part 5c): updates are on in
# the release binary, with no build-time update URL.
#
# Needs: pnpm, cargo (the caller's CARGO_HOME is used), Xcode and CocoaPods for iOS, JAVA_HOME (JDK 17) and
# ANDROID_HOME for Android, about 18 GB of free disk. Took about 7 min (iOS) and 9 min (Android) on an M-series Mac.
# The native app name is `Fixture` in two places that must agree: native.app.name in vite.config.ts (One's
# prebuild) and ferrobase.nativeAppName in package.json (build-native); crates/ferrobase-build/tests/native.rs
# checks it. The scheme is `ferrobasefixture`, the bundle identifier `org.ferrobase.e2e.fixture`.
# Not in this script: a build-time update URL (the app writes its URL at run time). The Android binary gets the
# fixture's network security config (fixture/e2e-network/network_security_config.xml): cleartext only to 10.0.2.2
# and localhost, for the local test servers of run.sh (plain ws:// and http:// on the host: the sync server of the
# flow `queue`, the update servers of the flow `ota`). FOR THE FIXTURE ONLY: a product binary or template must not
# copy it; production apps use wss:// and https://.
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
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"
# shellcheck source=lib/fixture-lock.sh
source "$HERE/lib/fixture-lock.sh"
# The script changes the fixture's node_modules in place (a clean install, One's prebuild, Gradle's directories):
# it holds the lock of that tree from here to its end, and refuses to start while tools/ota-patch-check.sh or
# another build uses it.
export FIXTURE_LOCK="${FIXTURE_LOCK:-$HERE/out/fixture-node-modules.lock}"
fixture_lock_take "e2e-native/build-binaries.sh $PLATFORM" || exit 1
trap fixture_lock_release EXIT

# macOS only: the iOS build needs Xcode, and the commands below use the macOS forms (df -g, plutil, codesign).
# The Android half could run on Linux, but it is not tested there, so the script stops.
[ "$(uname -s)" = Darwin ] || { echo "error: build-binaries.sh runs on macOS only (Xcode, df -g, plutil)" >&2; exit 1; }
FREE_GB=$(df -g "$HERE" | awk 'NR == 2 { print $4 }')
echo "free disk: ${FREE_GB} GB (a native build needs about ${NEED_GB} GB)"
if [ "$FREE_GB" -lt "$NEED_GB" ]; then
    echo "error: less than ${NEED_GB} GB free on the volume of $HERE; stop" >&2
    exit 1
fi
if [ "$PLATFORM" = android ]; then
    [ -n "${JAVA_HOME:-}" ] || { echo "error: set JAVA_HOME to a JDK 17 (Gradle)" >&2; exit 1; }
    JAVA_RELEASE=$(sed -n 's/^JAVA_VERSION="\(.*\)"$/\1/p' "$JAVA_HOME/release" 2>/dev/null || true)
    case "$JAVA_RELEASE" in
        17 | 17.*) ;;
        *) echo "error: JAVA_HOME ($JAVA_HOME) is not a JDK 17 (its release file says '${JAVA_RELEASE:-nothing}')" >&2; exit 1 ;;
    esac
    [ -n "${ANDROID_HOME:-}" ] || { echo "error: set ANDROID_HOME to the Android SDK" >&2; exit 1; }
fi
mkdir -p "$BIN" "$LOGS"
# The binary record (lib/record.sh) is written last, after every check: a binary with no record is not usable by
# run.sh, so a build that stops halfway cannot leave a binary that looks good.
if [ "$PLATFORM" = ios ]; then RECORD="$BIN/Fixture-release.app.record"; else RECORD="$BIN/fixture-release.apk.record"; fi
rm -f "$RECORD"

step() { echo "== $*"; }

step "ferrobase (debug build)"
(cd "$REPO" && cargo build -p ferrobase)

step "clean install of the fixture"
# One's prebuild and its bundle phases patch node_modules in place: start from a clean install, so that the
# fingerprint and the bundle are those of the source.
cd "$FIXTURE"
rm -rf node_modules
pnpm install --frozen-lockfile
# From here on, node_modules can be changed: `one prebuild` writes One's dependency patches into it (each patched
# file keeps a `*.vxrn.original` copy), and Gradle writes `android/build` and `.cxx` directories into the native
# packages. When the script stops before its own clean install at the end, the trap makes the clean install, so
# that the Rust tests and the next run read the packages as pnpm installed them.
restore_node_modules() {
    status=$?
    if [ "$status" != 0 ]; then
        echo "== the script failed (exit $status): restore a clean install of the fixture" >&2
        (cd "$FIXTURE" && rm -rf node_modules && pnpm install --frozen-lockfile > /dev/null) \
            || echo "error: the clean install failed; run 'rm -rf node_modules && pnpm install --frozen-lockfile' in $FIXTURE" >&2
    fi
    fixture_lock_release
    exit "$status"
}
trap restore_node_modules EXIT
trap 'exit 130' INT TERM

step "ota patch --check, fingerprint and bundle (no Node in the build: PATH has only the system directories)"
# The installed One must have the launcher patch (patchedDependencies of pnpm-workspace.yaml): else the binary has
# One's own launcher, which does not read the URL file of the app.
env PATH=/usr/bin:/bin "$FERROBASE" ota patch --app "$FIXTURE" --check
RV=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint --app "$FIXTURE" --platform "$PLATFORM")
echo "fingerprint ($PLATFORM): $RV"
env PATH=/usr/bin:/bin "$FERROBASE" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$OUT" \
    --fingerprint "$RV" --json > "$OUT.json"
BUNDLE_ID=$(sed -n 's/.*"bundleId":"\([0-9a-f]*\)".*/\1/p' "$OUT.json")
[ -n "$BUNDLE_ID" ] || { echo "error: no bundleId in $OUT.json" >&2; exit 1; }
[ -f "$OUT/bundle.hbc" ] || { echo "error: no $OUT/bundle.hbc" >&2; exit 1; }
echo "bundle id ($PLATFORM): $BUNDLE_ID"
UPDATE_ID=$(sed -n 's/.*"updateId":"\([0-9a-f]*\)".*/\1/p' "$OUT.json")
[ ${#UPDATE_ID} = 32 ] || { echo "error: no updateId in $OUT.json" >&2; exit 1; }
echo "update id ($PLATFORM): $UPDATE_ID"
# The embedded manifest of One.Updates (One's bundle phase would write a random UUID as the id) is the output of
# `ota embed`. On iOS it reads what the Release pod compiled, so it runs after xcodebuild (below).
if [ "$PLATFORM" = android ]; then
    EMBEDDED=$(env PATH=/usr/bin:/bin "$FERROBASE" ota embed --app "$FIXTURE" --bundle "$OUT")
    case "$EMBEDDED" in
        *"\"id\":\"$UPDATE_ID\""*) ;;
        *) echo "error: ota embed gives the manifest $EMBEDDED, whose id is not $UPDATE_ID" >&2; exit 1 ;;
    esac
fi

step "one prebuild --platform $PLATFORM"
# vite.config.ts reads the runtimeVersion from FIXTURE_RUNTIME_VERSION (the fingerprint hashes vite.config.ts).
FIXTURE_RUNTIME_VERSION="$RV" pnpm exec one prebuild --platform "$PLATFORM"
if [ "$PLATFORM" = ios ]; then
    # The iOS fingerprint above read the committed ios/one-link-set.json. One's prebuild writes that file again from
    # One's own analysis of the production bundle: it must be the committed file, or the binary links another set than
    # its runtimeVersion says.
    git -C "$REPO" diff --quiet -- e2e-native/fixture/ios/one-link-set.json \
        || { git -C "$REPO" diff -- e2e-native/fixture/ios/one-link-set.json >&2
             echo "error: one prebuild wrote another ios/one-link-set.json than the committed one; commit One's file and build again" >&2
             exit 1; }
fi
if [ "$PLATFORM" = android ]; then
    step "the fixture's network security config (test server only; see the header)"
    mkdir -p "$FIXTURE/android/app/src/main/res/xml"
    cp "$FIXTURE/e2e-network/network_security_config.xml" "$FIXTURE/android/app/src/main/res/xml/network_security_config.xml"
    python3 -I "$HERE/lib/android-network-config.py" set "$FIXTURE/android/app/src/main/AndroidManifest.xml"
fi

START=$(date +%s)
if [ "$PLATFORM" = ios ]; then
    step "xcodebuild (Release, simulator)"
    # Clean rule: delete only the derived data of this build. Deleting all of ios/build also deletes files that
    # pod install wrote there.
    rm -rf "$FIXTURE/ios/build/dd"
    cd "$FIXTURE/ios"
    # SKIP_BUNDLING: React Native's bundle phase does not run Metro; the bundle comes from build-native below.
    # xcodebuild and its child processes run with the fixture lock (descriptor 7, lib/fixture-lock.sh): they change
    # node_modules only while it is held. The probe of review 19 showed that no process of Xcode keeps it after the end.
    SKIP_BUNDLING=1 xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Release -sdk iphonesimulator \
        -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build > "$LOGS/ios-xcodebuild.log" 2>&1 \
        || { grep -E "error:|BUILD FAILED" "$LOGS/ios-xcodebuild.log" | sort -u | head -40; exit 1; }
    DST="$BIN/Fixture-release.app"
    rm -rf "$DST"
    cp -R build/dd/Build/Products/Release-iphonesimulator/Fixture.app "$DST"
    [ ! -e "$DST/main.jsbundle" ] || { echo "error: the bundle phase wrote main.jsbundle (SKIP_BUNDLING ignored)" >&2; exit 1; }
    cp "$OUT/bundle.hbc" "$DST/main.jsbundle"
    [ ! -d "$OUT/assets" ] || cp -R "$OUT/assets" "$DST/"
    # The embedded manifest and the binary's link-set record (spec section 6): what the Release pod compiled. `ota
    # embed` refuses it when it is not the set of ios/one-link-set.json or of the bundle that the binary embeds
    # (ios_link_set_mismatch).
    EMBEDDED=$(env PATH=/usr/bin:/bin "$FERROBASE" ota embed --app "$FIXTURE" --bundle "$OUT" \
        --record-out "$DST/ferrobase-link-set.json")
    case "$EMBEDDED" in
        *"\"id\":\"$UPDATE_ID\""*) ;;
        *) echo "error: ota embed gives the manifest $EMBEDDED, whose id is not $UPDATE_ID" >&2; exit 1 ;;
    esac
    printf '%s' "$EMBEDDED" > "$DST/one-updates-embedded.json"
    LINKED=$(cat "$DST/ferrobase-link-set.json")
    echo "link set (ios): $LINKED"
    # The files above changed the app after Xcode signed it: sign it again (ad hoc, as Xcode does for the simulator).
    codesign --force --sign - --timestamp=none "$DST" > /dev/null
    step "check the app"
    cmp "$OUT/bundle.hbc" "$DST/main.jsbundle"
    [ "$(plutil -extract OneUpdatesRuntimeVersion raw "$DST/Info.plist")" = "$RV" ] \
        || { echo "error: Info.plist OneUpdatesRuntimeVersion is not $RV" >&2; exit 1; }
    # The whole plist first (a plutil failure stops the script), then the test of its text.
    PLIST_JSON=$(plutil -convert json -o - "$DST/Info.plist")
    case "$PLIST_JSON" in
        *'"OneUpdatesURL"'*) echo "error: the app has an update URL" >&2; exit 1 ;;
    esac
    [ "$(cat "$DST/ferrobase-link-set.json")" = "$LINKED" ] || { echo "error: the app has no link-set record" >&2; exit 1; }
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
    # The assets of build-native are Android resources: images in drawable-<density>/, other types in raw/.
    for dir in "$OUT"/drawable-* "$OUT"/raw; do
        [ -d "$dir" ] || continue
        mkdir -p "app/src/main/res/$(basename "$dir")"
        cp "$dir"/* "app/src/main/res/$(basename "$dir")/"
    done
    # --no-daemon: each build runs in a new JVM. A Gradle daemon that earlier builds of the fixture left running keeps
    # their heap (one daemon had 3 GB after a day of clean builds), and the next assembleRelease then failed with
    # "Java heap space" in :one:bundleReleaseAar, lint and the dex merge. The clean rule above deletes Gradle's state
    # on the disk; this one leaves none in memory. Gradle and its child processes run with the fixture lock (descriptor
    # 7, lib/fixture-lock.sh): they change node_modules only while it is held. The probe of review 19 showed that no
    # process of Gradle keeps it after the end.
    { ./gradlew --no-daemon generateCodegenArtifactsFromSchema && ./gradlew --no-daemon --init-script "$INIT" assembleRelease; } \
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
    # The newest build-tools by version order (a text sort puts 9.0.0 after 36.0.0).
    BUILD_TOOLS=$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)
    AAPT2="$BUILD_TOOLS/aapt2"
    "$AAPT2" dump resources "$DST" > "$LOGS/android-resources.txt"
    grep -A1 "string/one_updates_runtime_version" "$LOGS/android-resources.txt" | grep -q "\"$RV\"" \
        || { echo "error: the APK's runtime version is not $RV" >&2; exit 1; }
    for asset in "$OUT"/drawable-*/* "$OUT"/raw/*; do
        [ -e "$asset" ] || continue
        kind=drawable
        [ "$(basename "$(dirname "$asset")")" = raw ] && kind=raw
        grep -q " $kind/$(basename "${asset%.*}")$" "$LOGS/android-resources.txt" \
            || { echo "error: the APK has no $kind resource for $asset" >&2; exit 1; }
    done
    # The manifest first (an aapt2 failure stops the script), then the test of its text.
    "$AAPT2" dump xmltree --file AndroidManifest.xml "$DST" > "$LOGS/android-manifest-tree.txt"
    case "$(cat "$LOGS/android-manifest-tree.txt")" in
        *dev.onejs.updates.url*) echo "error: the APK has an update URL" >&2; exit 1 ;;
    esac
    python3 -I "$HERE/lib/android-network-config.py" check "$LOGS/android-manifest-tree.txt"
fi
echo "native build: $(( $(date +%s) - START )) s"

step "restore a clean install"
# prebuild patched node_modules (`*.vxrn.original`); the next build and the Rust tests read a clean install.
cd "$FIXTURE"
rm -rf node_modules
pnpm install --frozen-lockfile
AFTER=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint --app "$FIXTURE" --platform "$PLATFORM")
[ "$AFTER" = "$RV" ] || { echo "error: the fingerprint changed from $RV to $AFTER" >&2; exit 1; }
binary_record "$PLATFORM" "$RV" "$OUT" > "$RECORD.tmp"
mv "$RECORD.tmp" "$RECORD"
echo "record: $RECORD ($(grep -c . "$RECORD") lines)"
du -sh "$DST" | sed 's/^/size: /'
echo "$PLATFORM: $DST runtimeVersion=$RV bundleId=$BUNDLE_ID updateId=$UPDATE_ID"
