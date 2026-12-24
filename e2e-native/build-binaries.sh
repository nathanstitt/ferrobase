#!/bin/bash
# build-binaries.sh <ios|android> [release|debug] — a binary of the native e2e fixture (e2e-native/fixture).
#
# Usage (macOS, from any directory; the device lock of lib/lock.sh lets one device run or binary build run at a time):
#   CARGO_HOME=... e2e-native/build-binaries.sh ios
#   JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/build-binaries.sh android
#   CARGO_HOME=... e2e-native/build-binaries.sh ios debug
# Then run the flows with e2e-native/run.sh <ios|android>. Build the binary again when run.sh says that it is
# missing or stale: after a change of the fixture's native side (its fingerprint) or, on Android, of its images and
# other assets (they are resources of the APK).
#
# release (the default) embeds the bundle of `ferrobase build-native` (Hermes bytecode), not One's Metro bundle:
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
# debug is the stock React Native debug binary (part 5e, native dev mode): it has no embedded bundle and loads its
# bundle from the dev server on the stock dev port 8081.
#   iOS      bin/Fixture-debug.app     (simulator, Debug configuration)
#   Android  bin/fixture-debug.apk     (assembleDebug, arm64-v8a only, signed with the debug keystore)
# Its runtimeVersion is `ferrobase fingerprint --platform <p> --configuration debug` (a debug iOS binary links every
# One feature group, so its value is not the release value): a native client sends it in `hello`, and the dev server
# compares it with the value that it computes for the app (the fingerprint warning, part 5e Task 36).
# Its record has the line `fingerprint <runtime version> debug` and, on Android, the hash of each file of the debug
# network overlay (lib/record.sh), so that run-dev.sh finds a debug binary stale after a change of the overlay.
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
# The Android debug binary also gets the debug overlay (fixture/e2e-network/debug/, copied to src/debug/): clear text
# to each host and user CAs, for a dev server on the LAN. The script checks that the debug APK has it and the release
# APK does not. Both iOS binaries get NSLocalNetworkUsageDescription in Info.plist (the LAN permission prompt); only
# the iOS debug binary keeps NSAllowsLocalNetworking (lib/ios-network-config.sh), and the script checks both.
set -euo pipefail

PLATFORM="${1:-}"
CONFIG="${2:-release}"
case "$PLATFORM:$CONFIG" in
    ios:release | ios:debug | android:release | android:debug) ;;
    *) echo "usage: e2e-native/build-binaries.sh <ios|android> [release|debug]" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
# One device run or binary build at a time on this machine (lib/lock.sh): a held lock stops this build (code 75).
# shellcheck source=lib/lock.sh
source "$HERE/lib/lock.sh"
device_lock "$@"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
BIN="$HERE/bin"
OUT="$HERE/out/$PLATFORM"
LOGS="$HERE/out/logs"
FERROBASE="$REPO/target/debug/ferrobase"
NEED_GB=18
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"
# shellcheck source=lib/ios-network-config.sh
source "$HERE/lib/ios-network-config.sh"
# shellcheck source=lib/fixture-lock.sh
source "$HERE/lib/fixture-lock.sh"
# shellcheck source=lib/ios-prebuilt.sh
source "$HERE/lib/ios-prebuilt.sh"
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
if [ "$PLATFORM" = ios ]; then DST="$BIN/Fixture-$CONFIG.app"; else DST="$BIN/fixture-$CONFIG.apk"; fi
RECORD="$DST.record"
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

step "Nitro version rule (native/scripts/check-nitro.mjs)"
# One Nitro version and one copy in the fixture, before any native build. The Node of the caller's PATH runs it, as it
# runs pnpm above; the native build below has no Node.
node "$REPO/native/scripts/check-nitro.mjs" --app "$FIXTURE"

step "ota patch --check, fingerprint and bundle (no Node in the build: PATH has only the system directories)"
# The installed One must have the launcher patch (patchedDependencies of pnpm-workspace.yaml): else the binary has
# One's own launcher, which does not read the URL file of the app.
env PATH=/usr/bin:/bin "$FERROBASE" ota patch --app "$FIXTURE" --check
# The configuration the binary is built with: a debug iOS binary links every One feature group.
FINGERPRINT_ARGS=(--app "$FIXTURE" --platform "$PLATFORM" --configuration "$CONFIG")
RV=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint "${FINGERPRINT_ARGS[@]}")
echo "fingerprint ($PLATFORM, $CONFIG): $RV"
if [ "$CONFIG" = release ]; then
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
fi

step "one prebuild --platform $PLATFORM"
# vite.config.ts reads the runtimeVersion from FIXTURE_RUNTIME_VERSION (the fingerprint hashes vite.config.ts).
FIXTURE_RUNTIME_VERSION="$RV" pnpm exec one prebuild --platform "$PLATFORM"
if [ "$PLATFORM" = ios ]; then
    # The iOS release fingerprint above read the committed ios/one-link-set.json. One's prebuild writes that file again
    # from One's own analysis of the production bundle: it must be the committed file, or the binary links another set
    # than its runtimeVersion says.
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
    # The debug build type only (src/debug beats src/main in the merge): clear text to each host and user CAs, for
    # a dev server on the LAN. Not listed in ferrobase.nativeFiles, so no input of the release fingerprint. A
    # release build gets no src/debug files (the check of check_android_apk would stop it).
    DEBUG_SRC="$FIXTURE/android/app/src/debug"
    rm -rf "$DEBUG_SRC"
    if [ "$CONFIG" = debug ]; then
        mkdir -p "$DEBUG_SRC/res/xml"
        cp "$FIXTURE/e2e-network/debug/network_security_config.xml" "$DEBUG_SRC/res/xml/network_security_config.xml"
        cp "$FIXTURE/e2e-network/debug/AndroidManifest.xml" "$DEBUG_SRC/AndroidManifest.xml"
    fi
else
    # The local network permission of iOS 14 and later: a debug binary on a phone reaches the dev server on the LAN
    # only when the user allows it once. The text is in both configurations (the key is no part of the fingerprint).
    plutil -replace NSLocalNetworkUsageDescription -string \
        'The development server of this app is on your local network.' "$FIXTURE/ios/Fixture/Info.plist"
    # One's prebuild writes NSAllowsLocalNetworking into the Info.plist of both configurations: a release binary
    # loses it (CA review of Task 31, item 3); check_ios_app checks the built app.
    ios_network_for_config "$CONFIG" "$FIXTURE/ios/Fixture/Info.plist"
fi

# The checks of both configurations: the runtime version, no update URL, a valid signature.
check_ios_app() {
    [ "$(plutil -extract OneUpdatesRuntimeVersion raw "$DST/Info.plist")" = "$RV" ] \
        || { echo "error: Info.plist OneUpdatesRuntimeVersion is not $RV" >&2; exit 1; }
    # The whole plist first (a plutil failure stops the script), then the test of its text.
    [ -n "$(plutil -extract NSLocalNetworkUsageDescription raw "$DST/Info.plist")" ] \
        || { echo "error: Info.plist has no NSLocalNetworkUsageDescription" >&2; exit 1; }
    # check-release of iOS: no NSAllowsLocalNetworking in a release app; a debug app has it.
    ios_network_check "$CONFIG" "$DST/Info.plist" || exit 1
    PLIST_JSON=$(plutil -convert json -o - "$DST/Info.plist")
    case "$PLIST_JSON" in
        *'"OneUpdatesURL"'*) echo "error: the app has an update URL" >&2; exit 1 ;;
    esac
    codesign --verify "$DST"
}
check_android_apk() {
    # The newest build-tools by version order (a text sort puts 9.0.0 after 36.0.0).
    BUILD_TOOLS=$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)
    AAPT2="$BUILD_TOOLS/aapt2"
    "$AAPT2" dump resources "$DST" > "$LOGS/android-resources.txt"
    grep -A1 "string/one_updates_runtime_version" "$LOGS/android-resources.txt" | grep -q "\"$RV\"" \
        || { echo "error: the APK's runtime version is not $RV" >&2; exit 1; }
    # The manifest first (an aapt2 failure stops the script), then the test of its text.
    "$AAPT2" dump xmltree --file AndroidManifest.xml "$DST" > "$LOGS/android-manifest-tree.txt"
    case "$(cat "$LOGS/android-manifest-tree.txt")" in
        *dev.onejs.updates.url*) echo "error: the APK has an update URL" >&2; exit 1 ;;
    esac
    # The config file of the APK as the build type merged it: debug has the clear text config of the dev server on
    # the LAN, release must not (S20: a release binary with the debug file would ship with clear text on).
    # A release APK has shortened resource paths (res/8G.xml), so the path comes from the resource table.
    CONFIG_PATH=$(grep -A1 'xml/network_security_config$' "$LOGS/android-resources.txt" | grep -o 'res/[^ ]*\.xml' | head -1)
    [ -n "$CONFIG_PATH" ] || { echo "error: the APK has no network security config resource" >&2; exit 1; }
    "$AAPT2" dump xmltree --file "$CONFIG_PATH" "$DST" > "$LOGS/android-network-config-tree.txt"
    if [ "$CONFIG" = debug ]; then
        python3 -I "$HERE/lib/android-network-config.py" check-debug "$LOGS/android-manifest-tree.txt" "$LOGS/android-network-config-tree.txt"
    else
        python3 -I "$HERE/lib/android-network-config.py" check-release "$LOGS/android-manifest-tree.txt" "$LOGS/android-network-config-tree.txt"
    fi
}

START=$(date +%s)
if [ "$PLATFORM" = ios ]; then
    XCODE_CONFIG=Release
    [ "$CONFIG" = release ] || XCODE_CONFIG=Debug
    step "xcodebuild ($XCODE_CONFIG, simulator)"
    # Clean rule: delete only the derived data of this build. Deleting all of ios/build also deletes files that
    # pod install wrote there.
    rm -rf "$FIXTURE/ios/build/dd"
    # The prebuilt React Native pods can hold the files of the other configuration with no marker that says so (a
    # copied release prebuild; the markers were gone in the NB-1 debug build, cause not found). A marker that is no
    # configuration makes each pod's build phase extract the flavor of this build (lib/ios-prebuilt.sh).
    ios_prebuilt_flavor_unknown "$FIXTURE/ios/Pods" || exit 1
    cd "$FIXTURE/ios"
    # SKIP_BUNDLING: React Native's bundle phase does not run Metro. A release binary gets the bundle of build-native
    # below; a debug binary gets its bundle from the dev server. xcodebuild and its child processes run with the
    # fixture lock (descriptor 7, lib/fixture-lock.sh): they change node_modules only while it is held. The probe of
    # review 19 showed that no process of Xcode keeps it after the end.
    SKIP_BUNDLING=1 xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration "$XCODE_CONFIG" -sdk iphonesimulator \
        -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build > "$LOGS/ios-xcodebuild-$CONFIG.log" 2>&1 \
        || { grep -E "error:|BUILD FAILED" "$LOGS/ios-xcodebuild-$CONFIG.log" | sort -u | head -40; exit 1; }
    rm -rf "$DST"
    cp -R "build/dd/Build/Products/$XCODE_CONFIG-iphonesimulator/Fixture.app" "$DST"
    [ ! -e "$DST/main.jsbundle" ] || { echo "error: the bundle phase wrote main.jsbundle (SKIP_BUNDLING ignored)" >&2; exit 1; }
    if [ "$CONFIG" = release ]; then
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
    else
        step "check the app"
        # The debug binary loads its bundle from the dev server on the stock port: no other port in Info.plist.
        METRO_PORT=$(plutil -extract RCT_METRO_PORT raw "$DST/Info.plist" 2> /dev/null || echo 8081)
        [ "$METRO_PORT" = 8081 ] || { echo "error: the debug app has RCT_METRO_PORT $METRO_PORT, not 8081" >&2; exit 1; }
        [ ! -e "$DST/one-updates-embedded.json" ] || { echo "error: the debug app has an embedded manifest" >&2; exit 1; }
    fi
    check_ios_app
    if [ "$CONFIG" = release ]; then
        [ "$(cat "$DST/ferrobase-link-set.json")" = "$LINKED" ] || { echo "error: the app has no link-set record" >&2; exit 1; }
    fi
else
    # Clean rule: delete Gradle's state and every build output (a stale one can hide a change of the project).
    rm -rf "$FIXTURE/android/.gradle"
    find "$FIXTURE/android" "$FIXTURE/node_modules" -type d \( -name build -path '*/android/*' -o -name .cxx \) -prune \
        -exec rm -rf {} +
    cd "$FIXTURE/android"
    ASSETS=app/src/main/assets
    if [ "$CONFIG" = release ]; then
        step "gradle (assembleRelease)"
        # The bundle, its images and the embedded manifest go into the app's sources. The task that runs Metro (and
        # writes One's embedded manifest) is disabled, not left out with -x: the resource merge reads its output
        # directory, which Gradle refuses for a task that is not in the graph.
        INIT="$HERE/out/skip-metro-bundle.gradle"
        cat > "$INIT" <<'GRADLE'
allprojects {
    tasks.matching { it.name == 'createBundleReleaseJsAndAssets' }.configureEach { enabled = false }
}
GRADLE
        mkdir -p "$ASSETS"
        cp "$OUT/bundle.hbc" "$ASSETS/index.android.bundle"
        printf '%s' "$EMBEDDED" > "$ASSETS/one-updates-embedded.json"
        # The assets of build-native are Android resources: images in drawable-<density>/, other types in raw/.
        for dir in "$OUT"/drawable-* "$OUT"/raw; do
            [ -d "$dir" ] || continue
            mkdir -p "app/src/main/res/$(basename "$dir")"
            cp "$dir"/* "app/src/main/res/$(basename "$dir")/"
        done
        # --no-daemon: each build runs in a new JVM. A Gradle daemon that earlier builds of the fixture left running
        # keeps their heap (one daemon had 3 GB after a day of clean builds), and the next assembleRelease then failed
        # with "Java heap space" in :one:bundleReleaseAar, lint and the dex merge. The clean rule above deletes
        # Gradle's state on the disk; this one leaves none in memory. Gradle and its child processes run with the
        # fixture lock (descriptor 7, lib/fixture-lock.sh): they change node_modules only while it is held. The
        # probe of review 19 showed that no process of Gradle keeps it after the end.
        { ./gradlew --no-daemon generateCodegenArtifactsFromSchema && ./gradlew --no-daemon --init-script "$INIT" assembleRelease; } \
            > "$LOGS/android-gradle.log" 2>&1 \
            || { grep -E "error|FAILURE|What went wrong" -A3 "$LOGS/android-gradle.log" | head -40; exit 1; }
        grep -q "Task :app:createBundleReleaseJsAndAssets SKIPPED" "$LOGS/android-gradle.log" \
            || { echo "error: the Metro bundle task was not skipped" >&2; exit 1; }
        cp app/build/outputs/apk/release/app-release.apk "$DST"
        step "check the APK"
        unzip -p "$DST" assets/index.android.bundle | cmp - "$OUT/bundle.hbc"
        [ "$(unzip -p "$DST" assets/one-updates-embedded.json)" = "$EMBEDDED" ] \
            || { echo "error: the APK's embedded manifest is not the one of this script" >&2; exit 1; }
        check_android_apk
        for asset in "$OUT"/drawable-*/* "$OUT"/raw/*; do
            [ -e "$asset" ] || continue
            kind=drawable
            [ "$(basename "$(dirname "$asset")")" = raw ] && kind=raw
            grep -q " $kind/$(basename "${asset%.*}")$" "$LOGS/android-resources.txt" \
                || { echo "error: the APK has no $kind resource for $asset" >&2; exit 1; }
        done
    else
        step "gradle (assembleDebug)"
        # A bundle or an embedded manifest that an earlier release build left in the sources would go into the APK.
        rm -f "$ASSETS/index.android.bundle" "$ASSETS/one-updates-embedded.json"
        # React Native's Gradle plugin does not bundle a debuggable variant: the debug APK has no bundle.
        # One ABI: the debug binary runs on the arm64 emulator of an M-series Mac and on arm64 phones. With the four ABIs
        # the APK is 473 MB, and the emulator's data partition (6 GB) refused it (INSTALL_FAILED_INSUFFICIENT_STORAGE).
        { ./gradlew --no-daemon generateCodegenArtifactsFromSchema \
            && ./gradlew --no-daemon -PreactNativeArchitectures=arm64-v8a assembleDebug; } \
            > "$LOGS/android-gradle-debug.log" 2>&1 \
            || { grep -E "error|FAILURE|What went wrong" -A3 "$LOGS/android-gradle-debug.log" | head -40; exit 1; }
        cp app/build/outputs/apk/debug/app-debug.apk "$DST"
        step "check the APK"
        APK_FILES=$(unzip -Z1 "$DST")
        if grep -qx 'assets/index.android.bundle' <<< "$APK_FILES"; then
            echo "error: the debug APK has an embedded bundle" >&2; exit 1
        fi
        if grep -qx 'assets/one-updates-embedded.json' <<< "$APK_FILES"; then
            echo "error: the debug APK has an embedded manifest" >&2; exit 1
        fi
        check_android_apk
        # The debug binary loads its bundle from the dev server on the stock port.
        if grep -q "integer/react_native_dev_server_port" "$LOGS/android-resources.txt"; then
            grep -A1 "integer/react_native_dev_server_port" "$LOGS/android-resources.txt" | grep -Eq '(^|[^0-9])(8081|0x00001f91)([^0-9]|$)' \
                || { echo "error: the debug APK's dev server port is not 8081" >&2; exit 1; }
        fi
    fi
fi
echo "native build: $(( $(date +%s) - START )) s"

step "restore a clean install"
# prebuild patched node_modules (`*.vxrn.original`); the next build and the Rust tests read a clean install.
cd "$FIXTURE"
rm -rf node_modules
pnpm install --frozen-lockfile
AFTER=$(env PATH=/usr/bin:/bin "$FERROBASE" fingerprint "${FINGERPRINT_ARGS[@]}")
[ "$AFTER" = "$RV" ] || { echo "error: the fingerprint changed from $RV to $AFTER" >&2; exit 1; }
if [ "$CONFIG" = debug ]; then RECORD_DIR="$FIXTURE/e2e-network/debug"; else RECORD_DIR="$OUT"; fi
binary_record "$PLATFORM" "$RV" "$RECORD_DIR" "$CONFIG" > "$RECORD.tmp"
mv "$RECORD.tmp" "$RECORD"
echo "record: $RECORD ($(grep -c . "$RECORD") lines)"
du -sh "$DST" | sed 's/^/size: /'
if [ "$CONFIG" = release ]; then
    echo "$PLATFORM: $DST runtimeVersion=$RV bundleId=$BUNDLE_ID updateId=$UPDATE_ID"
else
    echo "$PLATFORM: $DST runtimeVersion=$RV (debug, no embedded bundle)"
fi
