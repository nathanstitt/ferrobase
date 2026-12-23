#!/bin/sh
# The Linux e2e job runs in the image mcr.microsoft.com/playwright:v<version>-noble (ci.yml), which holds the browser
# builds of stock Playwright <version>. The e2e suites run under Flashwright (the npm alias of `@playwright/test` in
# e2e/package.json), a fork of Playwright 1.64.1 that runs the browser builds of a later stock version. This check fails
# unless all of these agree:
#
# 1. One image tag in ci.yml.
# 2. The stock Playwright of e2e/stock/pnpm-lock.yaml (the stock run of the fixture specs) is the version of the tag.
# 3. e2e/pnpm-lock.yaml and playwright/pnpm-lock.yaml lock one and the same Flashwright version, and no stock
#    Playwright: the types that `@ferrobase/playwright` is checked against are those of what e2e runs.
# 4. The browser builds that the installed Flashwright runs are those of the image: its `browsers.json` (the revision and
#    the version of each browser, in flashwright-core, its `playwright-core`) is equal to the `browsers.json` of the
#    installed stock playwright-core of e2e/stock. Flashwright names no stock version in its package metadata (only a
#    constant in its minified code), so the revisions are the field that ties it to the tag. This step needs the
#    installs of e2e/ and e2e/stock/ (`pnpm install`), so the job runs this check after them.
#
# Usage: tools/check-playwright-image.sh [workflow file]; the default is .github/workflows/ci.yml. Run it from the root
# of the repository. A second file lets a test show the failure for a wrong tag.
set -eu

workflow=${1:-.github/workflows/ci.yml}

# The one value of a list of lines, or empty when the list has none or more than one.
only() {
    sort -u | awk 'NR == 1 { v = $0 } END { if (NR == 1) print v }'
}

fail() {
    echo "error: $1" >&2
    exit 1
}

image=$(sed -n 's|.*mcr\.microsoft\.com/playwright:v\([0-9.]*\)-noble.*|\1|p' "$workflow" | only)
[ -n "$image" ] || fail "$workflow does not name exactly one tag of mcr.microsoft.com/playwright"

stock=$(sed -n 's/^  playwright@\([0-9.]*\):$/\1/p' e2e/stock/pnpm-lock.yaml | only)
echo "image: $image; stock Playwright of e2e/stock: ${stock:-none or several}"
[ "$stock" = "$image" ] || fail "set the tag of the Playwright image in $workflow and the @playwright/test of e2e/stock/package.json to one version"

for lock in e2e/pnpm-lock.yaml playwright/pnpm-lock.yaml; do
    if grep -q '^  playwright@' "$lock"; then
        fail "$lock locks stock Playwright: its @playwright/test must be the Flashwright alias"
    fi
done
e2e=$(sed -n 's/^  flashwright@\([0-9A-Za-z.-]*\):$/\1/p' e2e/pnpm-lock.yaml | only)
types=$(sed -n 's/^  flashwright@\([0-9A-Za-z.-]*\):$/\1/p' playwright/pnpm-lock.yaml | only)
echo "Flashwright of e2e: ${e2e:-none or several}; of playwright/: ${types:-none or several}"
[ -n "$e2e" ] || fail "e2e/pnpm-lock.yaml does not lock exactly one Flashwright version"
[ "$e2e" = "$types" ] || fail "set the @playwright/test of playwright/package.json to the alias of e2e/package.json"

# The browsers.json of the playwright-core under the `@playwright/test` of a directory (through the `playwright` package,
# as Playwright itself finds it), printed as one JSON line.
browsers() {
    node --input-type=module -e '
        import { createRequire } from "node:module"
        import { dirname, join } from "node:path"
        import { readFileSync } from "node:fs"
        const test = createRequire(join(process.argv[1], "package.json")).resolve("@playwright/test/package.json")
        const playwright = createRequire(test).resolve("playwright/package.json")
        const core = createRequire(playwright).resolve("playwright-core/package.json")
        const { browsers } = JSON.parse(readFileSync(join(dirname(core), "browsers.json"), "utf8"))
        console.log(JSON.stringify(browsers))
    ' "$1"
}
flashwright=$(browsers "$PWD/e2e")
reference=$(browsers "$PWD/e2e/stock")
if [ "$flashwright" != "$reference" ]; then
    echo "Flashwright: $flashwright" >&2
    echo "Playwright $image: $reference" >&2
    fail "the browser builds of Flashwright $e2e are not those of Playwright $image (the image)"
fi
echo "the browser builds of Flashwright $e2e are those of Playwright $image"
