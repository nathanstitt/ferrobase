#!/bin/sh
# The host proof of the launcher patch of One (design 5c, section 10), on macOS with Xcode, a JDK, the
# Kotlin compiler of a Gradle distribution, org.json and an Android SDK platform.
#
# 1. The installed files of the patch in e2e-native/fixture (the two launcher files, and the three files of One's
#    iOS link-set analysis and the three of its link-set plugin, change 11) are the patched files of the lock
#    (crates/ferrobase/src/ota/one-ota-patch.lock);
#    each launcher file has the marker line and one pair of pure markers.
# 2. Swift: `swiftc -parse` of the whole file; a type check of the whole file against the stubs in
#    tools/ota-patch-check/stubs (Nitro, React, the generated types), with warnings as errors; the pure
#    block with tools/ota-patch-check/main.swift gives each value of ota-vectors.json.
# 3. Kotlin: a compile of the whole file against android.jar, the stubs and One's own two helper files,
#    with warnings as errors; the pure block with tools/ota-patch-check/Main.kt on the JVM gives each value
#    of ota-vectors.json.
# 4. pnpm: the patch applies to the published files and gives the lock's patched files; when one hunk of
#    one file does not fit, the install fails and no file is changed (no part of the patch applies).
#
# Tool locations (each can be set): KOTLIN_LIB (the lib directory of a Gradle distribution, with
# kotlin-compiler-embeddable-*.jar), ORG_JSON_JAR, ANDROID_JAR. A missing tool is an error, not a skip.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
here="$root/tools/ota-patch-check"
one="$root/e2e-native/fixture/node_modules/one"
swift_path='ios/Nitro/OneUpdatesLauncher.swift'
kotlin_dir='android/src/main/java/com/margelo/nitro/one'
kotlin_path="$kotlin_dir/OneUpdatesLauncher.kt"
swift_file="$one/$swift_path"
kotlin_file="$one/$kotlin_path"
lock="$root/crates/ferrobase/src/ota/one-ota-patch.lock"
patch_file="$root/crates/ferrobase/src/ota/one-2.24.0.patch"
vectors="$root/crates/ferrobase-build/tests/fixture-ota/ota-vectors.json"
# e2e-native/build-binaries.sh deletes, installs and patches the fixture's node_modules in place: the check reads
# the installed files only while it holds the lock of that tree (e2e-native/lib/fixture-lock.sh), and refuses to
# start while a build holds it.
. "$root/e2e-native/lib/fixture-lock.sh"
FIXTURE_LOCK="${FIXTURE_LOCK:-$root/e2e-native/out/fixture-node-modules.lock}"
export FIXTURE_LOCK
fixture_lock_take tools/ota-patch-check.sh || exit 1
trap fixture_lock_release EXIT
marker='// ferrobase-ota-patch 1'
begin='// ferrobase-ota-pure-begin'
end='// ferrobase-ota-pure-end'

fail() {
    echo "error: $*" >&2
    exit 1
}

count_lines() {
    # Whole lines, with the indent of the file before them.
    grep -Ec "^[[:space:]]*$2[[:space:]]*\$" "$1" || true
}

sha() {
    shasum -a 256 "$1" | cut -d ' ' -f 1
}

# The lock: "one <version>", then "<path>\t<published sha256>\t<patched sha256>" for each file.
lock_field() {
    awk -F '\t' -v path="$1" -v field="$2" 'NR > 1 && $1 == path { print $field }' "$lock"
}

pure_block() {
    awk -v begin="$begin" -v end="$end" '
        { line = $0; sub(/^[[:space:]]+/, "", line); sub(/[[:space:]]+$/, "", line) }
        line == end { inside = 0 }
        inside { print }
        line == begin { inside = 1 }
    ' "$1"
}

# --- 1. the installed files ---------------------------------------------------------------------------

cmp -s "$patch_file" "$root/e2e-native/fixture/patches/one@2.24.0.patch" ||
    fail "$patch_file and e2e-native/fixture/patches/one@2.24.0.patch differ: they must be the same bytes"
[ -f "$swift_file" ] || fail "$swift_file is absent: run pnpm install --frozen-lockfile in e2e-native/fixture"
[ -f "$kotlin_file" ] || fail "$kotlin_file is absent: run pnpm install --frozen-lockfile in e2e-native/fixture"
version=$(sed -n 's/^one //p' "$lock" | head -n 1)
installed=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$one/package.json")
[ "$installed" = "$version" ] || fail "the installed one is $installed, the lock is for $version"
[ "$(awk 'NR > 1' "$lock" | wc -l | tr -d ' ')" = 11 ] || fail "$lock must list eleven files"
for path in "$swift_path" "$kotlin_path"; do
    file="$one/$path"
    [ "$(count_lines "$file" "$marker")" = 1 ] || fail "$file has no line \"$marker\""
    [ "$(count_lines "$file" "$begin")" = 1 ] || fail "$file must have one line \"$begin\""
    [ "$(count_lines "$file" "$end")" = 1 ] || fail "$file must have one line \"$end\""
done
# Each file of the patch is a file of the lock, and each file of the lock is installed patched.
patched_paths=$(sed -n 's,^diff --git a/\([^ ]*\) b/.*,\1,p' "$patch_file" | sort)
lock_paths=$(awk -F '\t' 'NR > 1 { print $1 }' "$lock" | sort)
[ "$patched_paths" = "$lock_paths" ] || fail "the files of $patch_file are not the files of $lock"
for path in $lock_paths; do
    file="$one/$path"
    [ -f "$file" ] || fail "$file is absent: run pnpm install --frozen-lockfile in e2e-native/fixture"
    want=$(lock_field "$path" 3)
    [ -n "$want" ] || fail "$lock has no line for $path"
    [ "$(sha "$file")" = "$want" ] ||
        fail "$file is not the patched file of the lock: run pnpm install --frozen-lockfile in e2e-native/fixture, or update the lock"
done
echo "lock: the installed files are the patched files"

work=$(mktemp -d)
trap 'rm -rf "$work"; fixture_lock_release' EXIT

# --- 2. Swift -----------------------------------------------------------------------------------------

xcrun swiftc -parse "$swift_file" || fail "swiftc -parse refused $swift_file"
echo "swift: parse ok"

# The two modules that the stubs replace must be the imports of the file, so that the check sees all of it.
[ "$(grep -c '^import NitroModules$' "$swift_file")" = 1 ] || fail "$swift_file has no line \"import NitroModules\""
[ "$(grep -c '^import React$' "$swift_file")" = 1 ] || fail "$swift_file has no line \"import React\""
grep -v -e '^import NitroModules$' -e '^import React$' "$swift_file" > "$work/OneUpdatesLauncher.swift"
# One's own helper (oneNativeError), with the same import taken out.
grep -v -e '^import NitroModules$' "$one/ios/Nitro/OneNativeError.swift" > "$work/OneNativeError.swift"
xcrun swiftc -typecheck -warnings-as-errors "$here/stubs/Nitro.swift" "$work/OneNativeError.swift" \
    "$work/OneUpdatesLauncher.swift" 2> "$work/swift-typecheck.log" ||
    { cat "$work/swift-typecheck.log" >&2; fail "the type check of $swift_file failed"; }
echo "swift: type check ok"

{
    printf 'import Foundation\nimport CryptoKit\n\n'
    pure_block "$swift_file"
} > "$work/pure.swift"
grep -q 'enum FerrobaseOta' "$work/pure.swift" || fail "the pure block of $swift_file has no enum FerrobaseOta"
xcrun swiftc -O -warnings-as-errors -o "$work/swift-vectors" "$work/pure.swift" "$here/main.swift" ||
    fail "the pure block of $swift_file does not compile with tools/ota-patch-check/main.swift"
"$work/swift-vectors" "$vectors"

# --- 3. Kotlin ----------------------------------------------------------------------------------------

newest() {
    # The last of the files that the pattern names, in version order; nothing when none exists.
    # The pattern is expanded here on purpose.
    # shellcheck disable=SC2086
    for found in $1; do
        if [ -e "$found" ]; then echo "$found"; fi
    done | sort -V | tail -n 1
}

kotlin_lib=${KOTLIN_LIB:-$(dirname "$(newest "$HOME/.gradle/wrapper/dists/gradle-*/*/gradle-*/lib/kotlin-compiler-embeddable-*.jar")")}
compiler=$(newest "$kotlin_lib/kotlin-compiler-embeddable-*.jar")
[ -n "$compiler" ] ||
    fail "no Kotlin compiler: install a Gradle distribution (a Gradle wrapper run puts one in ~/.gradle/wrapper/dists), or set KOTLIN_LIB to its lib directory"
classpath="$compiler"
for jar in kotlin-stdlib kotlin-reflect kotlin-script-runtime kotlin-daemon-embeddable kotlinx-coroutines-core-jvm annotations; do
    found=$(newest "$kotlin_lib/$jar-[0-9]*.jar")
    [ -n "$found" ] || fail "$kotlin_lib has no $jar jar, which the Kotlin compiler needs"
    classpath="$classpath:$found"
done
stdlib=$(newest "$kotlin_lib/kotlin-stdlib-[0-9]*.jar")
org_json=${ORG_JSON_JAR:-$(newest "$HOME/.m2/repository/org/json/json/*/json-*.jar")}
[ -n "$org_json" ] && [ -f "$org_json" ] ||
    fail "no org.json jar: put org.json (for example json-20231013.jar) in ~/.m2/repository/org/json/json, or set ORG_JSON_JAR"
android_home=${ANDROID_HOME:-$HOME/Library/Android/sdk}
android_jar=${ANDROID_JAR:-$(newest "$android_home/platforms/android-*/android.jar")}
[ -n "$android_jar" ] && [ -f "$android_jar" ] ||
    fail "no android.jar: install an Android SDK platform in $android_home, or set ANDROID_JAR"
command -v java > /dev/null || fail "no java: install a JDK"

kotlinc() {
    java -cp "$classpath" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler -no-stdlib -no-reflect -Werror "$@" \
        > "$work/kotlinc.log" 2>&1 || { grep -v '^WARNING' "$work/kotlinc.log" >&2; return 1; }
}

kotlinc -classpath "$android_jar:$stdlib" -d "$work/kotlin-whole" "$kotlin_file" \
    "$one/$kotlin_dir/OneNativeError.kt" "$one/$kotlin_dir/OneAtomicWrite.kt" "$here"/stubs/kotlin/*.kt ||
    fail "the compile of $kotlin_file failed"
echo "kotlin: compile ok"

{
    printf 'package com.margelo.nitro.one\n\nimport java.security.MessageDigest\nimport org.json.JSONArray\nimport org.json.JSONObject\n\n'
    pure_block "$kotlin_file"
} > "$work/Pure.kt"
grep -q 'object FerrobaseOta' "$work/Pure.kt" || fail "the pure block of $kotlin_file has no object FerrobaseOta"
kotlinc -classpath "$stdlib:$org_json" -d "$work/kotlin-vectors" "$work/Pure.kt" "$here/Main.kt" ||
    fail "the pure block of $kotlin_file does not compile with tools/ota-patch-check/Main.kt"
java -cp "$work/kotlin-vectors:$stdlib:$org_json" com.margelo.nitro.one.MainKt "$vectors"

# --- 4. pnpm applies the patch whole or not at all ----------------------------------------------------

# The published files: the patched files with the patch taken out again, which must give the lock's hashes.
published="$work/published"
for path in $lock_paths; do
    mkdir -p "$published/$(dirname "$path")"
    cp "$one/$path" "$published/$path"
done
patch -R -p1 -s -d "$published" < "$patch_file" || fail "the patch does not come out of the installed files"
for path in $lock_paths; do
    [ "$(sha "$published/$path")" = "$(lock_field "$path" 2)" ] ||
        fail "$path without the patch is not the published file of the lock"
done
printf '{"name":"one","version":"%s"}\n' "$version" > "$published/package.json"

changed="$work/changed"
cp -R "$published" "$changed"
python3 -I "$here/change-context.py" "$patch_file" "$changed/$kotlin_path" "$kotlin_path" > "$work/changed-line"

# An install of a tarball of the package, offline, with its own store, and with the patch of the fixture.
install_with_patch() {
    package=$1
    project="$work/project-$2"
    mkdir -p "$project/patches"
    (cd "$package" && tar -czf "$work/$2.tgz" -s ',^\.,package,' .)
    cp "$patch_file" "$project/patches/one@$version.patch"
    printf '{"name":"ota-patch-check","private":true,"dependencies":{"one":"file:../%s.tgz"}}\n' "$2" > "$project/package.json"
    printf 'patchedDependencies:\n  one@%s: patches/one@%s.patch\n' "$version" "$version" > "$project/pnpm-workspace.yaml"
    (cd "$project" && pnpm install --offline --store-dir "$work/store" --config.cache-dir="$work/cache") \
        > "$work/install-$2.log" 2>&1
}

install_with_patch "$published" published || { cat "$work/install-published.log" >&2; fail "pnpm did not apply the patch to the published files"; }
for path in $lock_paths; do
    [ "$(sha "$work/project-published/node_modules/one/$path")" = "$(lock_field "$path" 3)" ] ||
        fail "pnpm's patch of the published $path is not the patched file of the lock"
done
if install_with_patch "$changed" changed; then
    fail "pnpm applied the patch to a file with a changed hunk context"
fi
grep -q 'error applying hunk' "$work/install-changed.log" ||
    { cat "$work/install-changed.log" >&2; fail "the failed install did not name the hunk"; }
installed_dir=$(find "$work/project-changed/node_modules/.pnpm" -type d -path '*/node_modules/one' | head -n 1)
[ -n "$installed_dir" ] || fail "the failed install left no package to compare"
for path in $lock_paths; do
    [ "$path" = "$kotlin_path" ] && continue
    [ "$(sha "$installed_dir/$path")" = "$(sha "$published/$path")" ] ||
        fail "the failed install changed $path: the patch applied in part"
done
[ "$(sha "$installed_dir/$kotlin_path")" = "$(sha "$changed/$kotlin_path")" ] ||
    fail "the failed install changed $kotlin_path: the patch applied in part"
echo "pnpm: the patch applies whole, and not at all when one hunk does not fit"
