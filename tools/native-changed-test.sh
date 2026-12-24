#!/bin/sh
# The test of tools/native-changed.sh. The stdin cases give one changed path each and compare the output with true or
# false: a case for each path rule, and paths that look like a rule but are not. The git cases make a repository in a
# private temporary directory and give the script two refs.
#
# Usage: tools/native-changed-test.sh
set -eu

script="$(cd "$(dirname "$0")" && pwd)/native-changed.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/native-changed-test.XXXXXX")
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT
failures=0

# expect <want> <name> <paths>: the script reads <paths> (lines in printf form) on stdin and prints <want>.
expect() {
    if ! out=$(printf '%b' "$3" | "$script" 2>&1); then
        echo "FAIL $2: exit not 0: $out" >&2
        failures=$((failures + 1))
    elif [ "$out" != "$1" ]; then
        echo "FAIL $2: printed '$out', not '$1'" >&2
        failures=$((failures + 1))
    fi
}

expect true native-source 'native/android/src/main/java/com/margelo/nitro/ferrobase/FerrobaseNativePackage.kt\n'
expect true native-spec 'native/src/specs/FerrobaseDownload.nitro.ts\n'
expect true native-generator 'native/scripts/new-module.mjs\n'
expect true native-readme 'native/README.md\n'
expect true generator-template 'tools/native-module-templates/Spec.nitro.ts.tmpl\n'
expect true client-files 'client/src/files.ts\n'
expect true client-files-native 'client/src/files.native.ts\n'
expect true client-files-common 'client/src/files-common.ts\n'
expect true fixture-package 'e2e-native/fixture/package.json\n'
expect true fixture-lock 'e2e-native/fixture/pnpm-lock.yaml\n'
expect true fixture-workspace 'e2e-native/fixture/pnpm-workspace.yaml\n'
expect true fixture-patch 'e2e-native/fixture/patches/one@2.24.0.patch\n'
expect true fixture-rn-config 'e2e-native/fixture/react-native.config.cjs\n'
expect true fixture-ios 'e2e-native/fixture/ios/one-link-set.json\n'
expect true fixture-vite-config 'e2e-native/fixture/vite.config.ts\n'
expect true fixture-network 'e2e-native/fixture/e2e-network/debug/AndroidManifest.xml\n'
expect true build-binaries 'e2e-native/build-binaries.sh\n'
expect true lib-android-network 'e2e-native/lib/android-network-config.py\n'
expect true lib-ios-network 'e2e-native/lib/ios-network-config.sh\n'
expect true lib-ios-prebuilt 'e2e-native/lib/ios-prebuilt.sh\n'
expect true workflow '.github/workflows/native.yml\n'
expect true this-script 'tools/native-changed.sh\n'
expect true this-test 'tools/native-changed-test.sh\n'
expect true one-of-many 'client/src/sync.ts\nnative/nitro.json\ndocs/a.md\n'
expect false no-path ''
expect false other-paths 'client/src/sync.ts\ncrates/ferrobase/src/main.rs\n'
expect false native-prefix 'nativex/a.ts\n'
expect false native-not-at-root 'docs/native/a.md\n'
expect false client-other 'client/src/file.ts\n'
expect false client-files-not-src 'client/files.ts\n'
expect false client-test 'client/tests/files.test.ts\n'
expect false fixture-page 'e2e-native/fixture/app/files.tsx\n'
expect false fixture-other-json 'e2e-native/fixture/tsconfig.json\n'
expect false lib-lock 'e2e-native/lib/lock.sh\n'
expect false lib-test 'e2e-native/lib/ios-network-config-test.sh\n'
expect false other-runner 'e2e-native/run.sh\n'
expect false fixture-ios-prefix 'e2e-native/fixture/iosx/a\n'
expect false other-workflow '.github/workflows/site.yml\n'
expect false ci-workflow '.github/workflows/ci.yml\n'
expect false template-prefix 'tools/native-module-templates-old/a\n'

# The git cases. A repository with one base commit; each case is a branch from it.
repo="$work/repo"
git init -q -b main "$repo"
g() { git -C "$repo" -c user.name=t -c user.email=t@t -c commit.gpgsign=false "$@"; }
mkdir -p "$repo/native" "$repo/docs"
echo a > "$repo/native/a.txt"
echo a > "$repo/docs/a.md"
g add -A
g commit -q -m base

# expect_git <want> <name> <base> <head>: the script prints <want> for the two refs.
expect_git() {
    if ! out=$(cd "$repo" && "$script" "$3" "$4" 2>&1); then
        echo "FAIL $2: exit not 0: $out" >&2
        failures=$((failures + 1))
    elif [ "$out" != "$1" ]; then
        echo "FAIL $2: printed '$out', not '$1'" >&2
        failures=$((failures + 1))
    fi
}

(cd "$repo" && g checkout -q -b touch main && echo b > native/a.txt && g commit -q -am touch)
expect_git true git-native-change main touch
(cd "$repo" && g checkout -q -b docs main && echo b > docs/a.md && g commit -q -am docs)
expect_git false git-other-change main docs
# A move out of native/: the path that went away counts.
(cd "$repo" && g checkout -q -b move main && g mv native/a.txt docs/b.txt && g commit -q -m move)
expect_git true git-move-out main move
# A path that is not ASCII: git must not quote it ("native/\303\251.txt" in quotes matches no rule).
(cd "$repo" && g checkout -q -b utf8 main && echo a > "native/é.txt" && g add -A && g commit -q -m utf8)
expect_git true git-non-ascii main utf8
# A native change on the base after the branch point is no change of the branch (the diff starts at the merge base).
(cd "$repo" && g checkout -q -b later main && echo c > native/a.txt && g commit -q -am later)
expect_git false git-base-moved later docs

# A ref that does not exist: no output on stdout and an exit that is not 0 (the CI step fails; it does not skip).
if out=$(cd "$repo" && "$script" main no-such-ref 2> /dev/null); then
    echo "FAIL git-bad-ref: exit 0, printed '$out'" >&2
    failures=$((failures + 1))
elif [ -n "$out" ]; then
    echo "FAIL git-bad-ref: printed '$out'" >&2
    failures=$((failures + 1))
fi
# One argument is bad usage: exit 2.
status=0
(cd "$repo" && "$script" main > /dev/null 2>&1) || status=$?
if [ "$status" != 2 ]; then
    echo "FAIL one-argument: exit $status, not 2" >&2
    failures=$((failures + 1))
fi

if [ "$failures" != 0 ]; then
    echo "native-changed-test: $failures failures" >&2
    exit 1
fi
echo "native-changed-test: all ok"
