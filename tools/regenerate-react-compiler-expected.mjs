// Writes the output and the events of React Compiler's Babel plugin (`babel-plugin-react-compiler`) for each
// file of a corpus, the reference of the Rust port in the build (`cargo test -p ferrobase-react-compiler --test
// integration babel_reference::`).
//
// The pair of versions that this reference is for:
//   oxc_react_compiler 0.158.0
//       vendored in vendor/oxc_react_compiler from the Oxc tag crates_v0.158.0 (74e5e665, 2026-11-09); see its
//       VENDORED.md. Its compiler core was vendored into Oxc from oxc-project/forked-react-compiler, whose last
//       vendor commit (0473869, 2026-06-18) takes React's Rust port from facebook/react main @ 560db51408f4
//       (2026-06-17), plus one fork commit (58d13c6, tagged templates with interpolation). The tag holds no
//       record of a later vendor commit: the changes of Oxc 0.144.0 to 0.158.0 are Oxc's own (its changelogs:
//       source spans, diagnostic spans and codes, ESLint suppressions as in 1.0.0, inline enums, `memo`
//       callbacks as nameless functions, and more). So the upstream revision stays 560db51408f4.
//   babel-plugin-react-compiler 0.0.0-experimental-a1856f3-20260507
//       pinned in tools/react-compiler-reference/package.json. The last build that React published before the
//       port's revision (no build is published after 2026-05-08; checked again on 2026-12-06). It is built from
//       facebook/react @ d5736f098ede (2026-05-07), an ancestor of 560db51408f4 by 40 commits. Three of the 40
//       change the plugin's source: 008a6d4 (no runtime import for discarded functions), 03e7755 (the Rust port
//       and its debug printers), 0ca9d20 (a loop reassignment counts as a reassignment of the enclosing scope).
// The test compares the two versions with versions.json, and versions.json with the pins and the lockfile.
// REVISIONS.for is the oxc_react_compiler version that the revisions were found for: the tool stops when it
// is not OXC_REACT_COMPILER, and the test fails when it is not the crate's COMPILER_VERSION.
//
// To upgrade oxc_react_compiler:
//   1. Vendor the new source (vendor/oxc_react_compiler/VENDORED.md), or change the pin in
//      crates/ferrobase-react-compiler/Cargo.toml, and change COMPILER_VERSION in its src/lib.rs and
//      OXC_REACT_COMPILER below.
//   2. Find the port's new upstream revision: the facebook/react commit of the last vendor commit of
//      oxc-project/forked-react-compiler that the new version contains, and the fork's own commits after it.
//   3. Choose the newest babel-plugin-react-compiler build that is built from a commit at or before that
//      revision (an ancestor of it). Pin it, exactly, in tools/react-compiler-reference/package.json, and run
//      `pnpm install` there.
//   4. Write the revisions, the gap (the commits between the two, and which of them change the plugin's
//      source) and REVISIONS.for below, and the pair in this header.
//   5. Run this tool, then `cargo test -p ferrobase-react-compiler --test integration babel_reference::`.
//   6. Check again each reason in differences.json that names a version gap: a difference that the new pair
//      does not have fails the test as a record that no file uses; a reason that is no longer true must be
//      written again.
// To change only the plugin build, do steps 3 to 6.
//
// A developer tool: it needs Node and its own packages (`pnpm install --frozen-lockfile` in
// tools/react-compiler-reference/), and no build or test runs it. Run it from anywhere:
//   node tools/regenerate-react-compiler-expected.mjs --scan   finds the files again and writes files.txt
//   node tools/regenerate-react-compiler-expected.mjs          uses the files of files.txt
// It writes into crates/ferrobase-react-compiler/tests/fixture-babel-expected:
//   files.txt               one file on each line, as a path from the repository root, sorted
//   <n>.expected.txt        Babel's output for the file on line n (TypeScript and JSX stay, as in the input)
//   <n>.expected.unchanged  in its place, an empty marker when the compiler plugin changes nothing
//   <n>.expected.err        in its place, the first line of Babel's error
//   events.json             for each file, the plugin's logger events (see `event` below)
//   versions.json           the versions of the Babel packages that made the files, the Rust crate, and the
//                           revisions above
// It does not write counts.json or differences.json: the test owns them.
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const OXC_REACT_COMPILER = '0.158.0'
const REVISIONS = {
    for: '0.158.0',
    port: "facebook/react 560db51408f4c186016ccdd8062af75a77c22104 (2026-06-17), through oxc-project/forked-react-compiler 0473869 and 58d13c6, then Oxc's own changes to crates_v0.158.0 (74e5e665)",
    plugin: 'facebook/react d5736f098edee62c44f27b053e6e48f5fa443803 (2026-05-07)',
    gap: '40 commits; 3 change the plugin source: 008a6d4, 03e7755, 0ca9d20',
}

if (REVISIONS.for !== OXC_REACT_COMPILER) {
    console.error(`REVISIONS are for oxc_react_compiler ${REVISIONS.for}, not ${OXC_REACT_COMPILER}: do the upgrade steps of the header`)
    process.exit(1)
}

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const tool = join(repo, 'tools/react-compiler-reference')
const modules = join(tool, 'node_modules')
const expected = join(repo, 'crates/ferrobase-react-compiler/tests/fixture-babel-expected')
if (!existsSync(modules)) {
    console.error(`${modules} is missing: run \`pnpm install --frozen-lockfile\` in tools/react-compiler-reference/`)
    process.exit(1)
}
const require = createRequire(join(tool, 'package.json'))
// The packages that make the records: the direct ones, and Babel's own parser, traverse, types and generator.
const fromCore = createRequire(require.resolve('@babel/core'))
const version = (from, name) => from(`${name}/package.json`).version

// The test walks the same roots with the same filter (`babel_reference.rs`, `ROOTS`).
const ROOTS = [
    'crates/ferrobase-react-compiler/tests/corpus',
    'example/app',
    'example/lib',
    'e2e-native/fixture/app',
    'e2e-native/fixture/lib',
    'crates/ferrobase-build/tests/fixture-routes/app',
    'crates/ferrobase-build/tests/fixture-routes/lib',
]

// A symbolic link is skipped (a file or a directory), as in the test's walk.
function* walk(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.isSymbolicLink()) continue
        const path = join(dir, entry.name)
        if (entry.isDirectory() && entry.name !== 'node_modules') yield* walk(path)
        else if (entry.isFile()) yield path
    }
}

function scan() {
    const files = []
    for (const root of ROOTS) {
        for (const path of walk(join(repo, root))) {
            if (/\.[jt]sx?$/.test(path) && !/\.d\.ts$/.test(path)) files.push(relative(repo, path).split(sep).join('/'))
        }
    }
    return files.sort()
}

// A place as [line, column], both from 1; the column in UTF-16 code units, as the crate gives it.
const place = (loc) => (loc && typeof loc === 'object' && loc.start ? [loc.start.line, loc.start.column + 1] : null)

// The places of a diagnostic: its own `loc`, and the `loc` of each detail of the kind `error`.
function places(options) {
    const found = [place(options.loc), ...(options.details ?? []).filter((d) => d.kind === 'error').map((d) => place(d.loc))]
    return found.filter(Boolean)
}

// One logger event in a stable form. `function` is the place of the function (null when the plugin gives
// none). An event of a kind that this tool does not know is kept with its kind only, and the test fails on it.
function event(e) {
    const at = place(e.fnLoc)
    switch (e.kind) {
        case 'CompileSuccess':
            return { kind: 'compiled', function: at, name: e.fnName ?? null, memoSlots: e.memoSlots }
        case 'CompileError':
        case 'CompileDiagnostic': {
            const options = e.detail?.options ?? e.detail ?? {}
            return {
                kind: e.kind === 'CompileError' ? 'error' : 'diagnostic',
                function: at,
                category: options.category ?? null,
                reason: options.reason ?? null,
                places: places(options),
            }
        }
        case 'CompileSkip':
            return { kind: 'opted-out', function: at, reason: e.reason }
        case 'PipelineError':
        case 'CompileUnexpectedThrow':
            return { kind: 'pipeline-error', function: at, reason: String(e.data).split('\n')[0] }
        default:
            return { kind: e.kind }
    }
}

mkdirSync(expected, { recursive: true })
const filesFile = join(expected, 'files.txt')
const files = process.argv.includes('--scan') ? scan() : readFileSync(filesFile, 'utf8').split('\n').filter(Boolean)
if (process.argv.includes('--scan')) writeFileSync(filesFile, `${files.join('\n')}\n`)

const babel = require('@babel/core')
const compiler = require.resolve('babel-plugin-react-compiler')
const typescript = require.resolve('@babel/plugin-syntax-typescript')
const jsx = require.resolve('@babel/plugin-syntax-jsx')

for (const name of readdirSync(expected).filter((n) => /\.expected\.(txt|err|unchanged)$/.test(n))) rmSync(join(expected, name))
const counts = { compiled: 0, unchanged: 0, error: 0 }
const events = {}
files.forEach((file, index) => {
    const filename = join(repo, file)
    const source = readFileSync(filename, 'utf8')
    const out = join(expected, `${index + 1}.expected`)
    const logged = []
    // The options of the crate (`ferrobase_react_compiler::options_text`): mode infer, target 19, Reanimated's types.
    const options = {
        target: '19',
        environment: { enableCustomTypeDefinitionForReanimated: true },
        logger: { logEvent: (_, e) => e.kind !== 'Timing' && logged.push(event(e)) },
    }
    // The syntax plugin only reads: the output keeps TypeScript and JSX, as the crate's output does. A `.js` file
    // is read with JSX, as the crate reads it.
    const syntax = /\.jsx?$/.test(file) ? [jsx, {}] : [typescript, { isTSX: file.endsWith('x') }]
    const run = (plugins) => babel.transformSync(source, { filename, babelrc: false, configFile: false, plugins }).code
    let code
    try {
        code = run([[compiler, options], syntax])
    } catch (error) {
        // The message, without the absolute path.
        writeFileSync(`${out}.err`, `${String(error.message).split('\n')[0].replace(`${filename}: `, '')}\n`)
        counts.error++
        return
    } finally {
        events[file] = logged
    }
    // The plugin changed nothing. A file with no runtime import can still be changed: the compiler moves the
    // callbacks of a hook with no memo cache out to `_temp` functions.
    if (code === run([syntax])) {
        writeFileSync(`${out}.unchanged`, '')
        counts.unchanged++
        return
    }
    writeFileSync(`${out}.txt`, `${code}\n`)
    counts.compiled++
})
writeFileSync(join(expected, 'events.json'), `${JSON.stringify(events, null, 4)}\n`)

const direct = ['@babel/core', '@babel/plugin-syntax-jsx', '@babel/plugin-syntax-typescript', 'babel-plugin-react-compiler']
const ofCore = ['@babel/generator', '@babel/parser', '@babel/traverse', '@babel/types']
const babelVersions = Object.fromEntries(
    [...direct.map((p) => [p, version(require, p)]), ...ofCore.map((p) => [p, version(fromCore, p)])].sort(([a], [b]) => a.localeCompare(b))
)
const versions = { babel: babelVersions, rust: { oxc_react_compiler: OXC_REACT_COMPILER }, revisions: REVISIONS }
writeFileSync(join(expected, 'versions.json'), `${JSON.stringify(versions, null, 4)}\n`)
console.log(`wrote ${files.length} files (${JSON.stringify(counts)}) to ${expected}`)
