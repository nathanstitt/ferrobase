#!/usr/bin/env bash
# The Linux e2e job runs in the image mcr.microsoft.com/playwright:v<version>-noble (ci.yml), which holds the browser
# builds of stock Playwright <version>. The e2e suites run under Flashwright (the npm alias of `@playwright/test` in
# e2e/package.json), a fork of Playwright 1.64.1 that runs the browser builds of a later stock version. This check fails
# unless all of these agree:
#
# 1. One image tag in ci.yml.
# 2. The stock Playwright of e2e/stock/pnpm-lock.yaml (the stock run of the fixture specs) is the version of the tag.
# 3. e2e/pnpm-lock.yaml and playwright/pnpm-lock.yaml lock one and the same Flashwright version (`flashwright-test`, the
#    package of the alias, and `flashwright`, its runner), and no stock Playwright: the types that
#    `@ferrobase/playwright` is checked against are those of what e2e runs.
# 4. The browser builds that the installed Flashwright runs are those of the image: the name, the revision and the
#    revision overrides of each browser in its `browsers.json` (in flashwright-core, its `playwright-core`) are those of
#    the `browsers.json` of the installed stock playwright-core of e2e/stock. Flashwright names no stock version in its
#    package metadata (only a constant in its minified code), so the revisions are the field that ties it to the tag.
#    A file with no list of browsers, or an empty one, fails the check. This step needs the installs of e2e/ and
#    e2e/stock/ (`pnpm install`), so the job runs this check after them.
#
# Usage: tools/check-playwright-image.sh [workflow file] [browsers.json of Flashwright]. Run it from the root of the
# repository. The defaults are .github/workflows/ci.yml and the file of the installed Flashwright; another file lets a
# test show the failure for a wrong tag or for other browser builds.
set -euo pipefail

workflow=${1:-.github/workflows/ci.yml}

# The one value of a list of lines, or empty when the list has none or more than one.
only() {
    sort -u | awk 'NR == 1 { v = $0 } END { if (NR == 1) print v }'
}

fail() {
    echo "error: $1" >&2
    exit 1
}

# The version of package `$1` in lock file `$2`, or empty when it locks none or more than one. sed exits 0 with no match.
locked() {
    sed -n "s/^  $1@\([0-9A-Za-z.-]*\):\$/\1/p" "$2" | only
}

image=$(sed -n 's|.*mcr\.microsoft\.com/playwright:v\([0-9.]*\)-noble.*|\1|p' "$workflow" | only)
[ -n "$image" ] || fail "$workflow does not name exactly one tag of mcr.microsoft.com/playwright"

stock=$(locked playwright e2e/stock/pnpm-lock.yaml)
echo "image: $image; stock Playwright of e2e/stock: ${stock:-none or several}"
[ "$stock" = "$image" ] ||
    fail "set the tag of the Playwright image in $workflow and the @playwright/test of e2e/stock/package.json to one version"

for lock in e2e/pnpm-lock.yaml playwright/pnpm-lock.yaml; do
    if grep -q '^  playwright@' "$lock"; then
        fail "$lock locks stock Playwright: its @playwright/test must be the Flashwright alias"
    fi
done
e2e=$(locked flashwright e2e/pnpm-lock.yaml)
types=$(locked flashwright playwright/pnpm-lock.yaml)
e2eTest=$(locked flashwright-test e2e/pnpm-lock.yaml)
typesTest=$(locked flashwright-test playwright/pnpm-lock.yaml)
echo "Flashwright of e2e: ${e2eTest:-none or several} (runner ${e2e:-none or several});" \
    "of playwright/: ${typesTest:-none or several} (runner ${types:-none or several})"
[ -n "$e2e" ] && [ -n "$e2eTest" ] || fail "e2e/pnpm-lock.yaml does not lock exactly one version of flashwright-test and of flashwright"
[ "$e2e" = "$e2eTest" ] || fail "e2e/pnpm-lock.yaml locks flashwright-test $e2eTest with the runner flashwright $e2e"
[ "$e2e" = "$types" ] && [ "$e2eTest" = "$typesTest" ] ||
    fail "set the @playwright/test of playwright/package.json to the alias of e2e/package.json"

# The browsers of a browsers.json, one line `<name> <revision> <revision overrides>` for each, sorted. The file is `$2`,
# or (when `$2` is empty) the browsers.json of the playwright-core under the `@playwright/test` of directory `$1`,
# found through the `playwright` package as Playwright itself finds it. A file with no list of browsers, an empty
# list, or an entry with no name or revision throws.
browsers() {
    node --input-type=module -e '
        import { createRequire } from "node:module"
        import { dirname, join } from "node:path"
        import { readFileSync } from "node:fs"
        const [dir, given] = process.argv.slice(1)
        let file = given
        if (!file) {
            const test = createRequire(join(dir, "package.json")).resolve("@playwright/test/package.json")
            const playwright = createRequire(test).resolve("playwright/package.json")
            const core = createRequire(playwright).resolve("playwright-core/package.json")
            file = join(dirname(core), "browsers.json")
        }
        const { browsers } = JSON.parse(readFileSync(file, "utf8"))
        if (!Array.isArray(browsers) || browsers.length === 0) throw new Error(`${file} has no list of browsers`)
        const lines = browsers.map((entry) => {
            if (typeof entry?.name !== "string" || typeof entry.revision !== "string") {
                throw new Error(`${file} has a browser with no name or revision: ${JSON.stringify(entry)}`)
            }
            return `${entry.name} ${entry.revision} ${JSON.stringify(entry.revisionOverrides ?? {})}`
        })
        console.log(lines.sort().join("\n"))
    ' "$1" "${2:-}"
}
flashwright=$(browsers "$PWD/e2e" "${2:-}")
reference=$(browsers "$PWD/e2e/stock" "")
if [ "$flashwright" != "$reference" ]; then
    echo "Flashwright:" >&2
    echo "$flashwright" >&2
    echo "Playwright $image:" >&2
    echo "$reference" >&2
    fail "the browser builds of Flashwright $e2eTest are not those of Playwright $image (the image)"
fi
echo "the browser builds of Flashwright $e2eTest are those of Playwright $image:"
echo "$flashwright"
