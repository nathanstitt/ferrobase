// node tools/npm-range-vectors.cjs <semver package directory> <cases file>
// Writes what npm's `semver` (as pnpm calls it for a `patchedDependencies` key) says for each case: one line
// `<version>\t<range as JSON>\t<true|false|invalid>`. The cases file has one `<version>\t<range>` line for each case.
// Its output is crates/ferrobase-build/src/npm-range-vectors.tsv (with semver 7.8.6), the reference of the range
// reader of crates/ferrobase-build/src/pnpm_patches.rs (review 19).
const semver = require(process.argv[2])
const fs = require('fs')
for (const line of fs.readFileSync(process.argv[3], 'utf8').split('\n')) {
    const at = line.indexOf('\t')
    if (at === -1) continue
    const version = line.slice(0, at)
    const range = line.slice(at + 1)
    let shown
    if (semver.valid(range)) shown = String(semver.eq(version, range))
    else if (semver.validRange(range) === null) shown = 'invalid'
    else shown = String(semver.satisfies(version, range))
    console.log(`${version}\t${JSON.stringify(range)}\t${shown}`)
}
