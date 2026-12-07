// Compares the run of React Compiler on a large app (the report of
// `cargo run --release -p ferrobase-react-compiler --example corpus -- <dir> --report <file>`) with React Compiler's
// Babel plugin, file by file: every file that the Rust port compiled, and every `.tsx` file that it left unchanged.
//
// A developer tool: it needs Node and the Babel packages of the reference test (`pnpm install --frozen-lockfile` in
// tools/react-compiler-reference/), and no build or test runs it:
//   node tools/react-compiler-corpus-compare.mjs <report.json> tools/react-compiler-reference/node_modules
//
// The options are those of tools/regenerate-react-compiler-expected.mjs: mode infer, target 19, Reanimated's types,
// and the plugin's default outlining, as the example compiles (the options of the web build).
//
// For each compiled file, the two ordered lists of memo cache sizes (`_c(<n>)`) are compared:
//   sameCaches   the lists are equal
//   otherSize    the same number of caches, and a size differs
//   otherCount   another number of caches (also: Babel changed nothing)
// For each unchanged `.tsx` file:
//   unchanged    Babel changes nothing too
//   babelOnly    Babel compiles the file
// babelErrors counts the files that Babel cannot read; they are no difference. renamesOnly counts the files in which
// Babel compiled no function but changed names (see `compileWithBabel`); they count as Babel's "changed nothing".
//
// Stdout: one JSON line with the counts, then the path of each file in otherCount and babelOnly, one on each line.
// The exit code is 1 when otherCount or babelOnly is not 0.
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join, resolve } from 'node:path'

const [reportFile, modules] = process.argv.slice(2)
if (!reportFile || !modules) {
    console.error('usage: node tools/react-compiler-corpus-compare.mjs <report.json> <node_modules with Babel>')
    process.exit(2)
}
const report = JSON.parse(readFileSync(reportFile, 'utf8'))
const require = createRequire(join(resolve(modules), 'resolve-from-here.js'))
const babel = require('@babel/core')
const compiler = require.resolve('babel-plugin-react-compiler')
const typescript = require.resolve('@babel/plugin-syntax-typescript')

const options = { target: '19', environment: { enableCustomTypeDefinitionForReanimated: true } }

// The memo cache sizes of compiled code: each call `_c<digits>(<n>)` that no name character comes before. The
// example reads the Rust output in the same way.
const cacheSizes = (code) => [...code.matchAll(/(?<![\w$])_c\d*\((\d+)\)/g)].map((match) => Number(match[1]))

// Babel's output for a file, `null` when the plugin compiled no function, or `{ error }`. The plugin can change the
// text of a file in which it compiled nothing: when it skips a function, the names that it gave to that function's
// bindings stay (`next` becomes `next_0`). Such a file has no compiled function: its `CompileSuccess` events decide,
// and `renamesOnly` counts it.
function compileWithBabel(file) {
    const filename = join(report.root, file)
    const source = readFileSync(filename, 'utf8')
    const syntax = [typescript, { isTSX: file.endsWith('.tsx') }]
    let compiledFunctions = 0
    const logger = { logEvent: (_, event) => event.kind === 'CompileSuccess' && compiledFunctions++ }
    const run = (plugins) => babel.transformSync(source, { filename, babelrc: false, configFile: false, plugins }).code
    try {
        const code = run([[compiler, { ...options, logger }], syntax])
        if (code === run([syntax])) return null
        if (compiledFunctions === 0) {
            counts.renamesOnly++
            return null
        }
        return code
    } catch (error) {
        return { error: String(error.message).split('\n')[0].replace(`${filename}: `, '') }
    }
}

const counts = { compiled: 0, sameCaches: 0, otherSize: 0, otherCount: 0, unchanged: 0, babelOnly: 0, babelErrors: 0, renamesOnly: 0 }
const otherCount = []
const babelOnly = []
const errors = []
for (const { file, caches } of report.compiled) {
    counts.compiled++
    const babelCode = compileWithBabel(file)
    if (babelCode?.error) {
        counts.babelErrors++
        errors.push(`${file}: ${babelCode.error}`)
        continue
    }
    const babelCaches = babelCode === null ? [] : cacheSizes(babelCode)
    if (babelCaches.join() === caches.join()) counts.sameCaches++
    else if (babelCaches.length === caches.length) counts.otherSize++
    else {
        counts.otherCount++
        otherCount.push(`otherCount ${file}: rust [${caches}] babel [${babelCaches}]`)
    }
}
for (const file of report.unchangedTsx) {
    const babelCode = compileWithBabel(file)
    if (babelCode?.error) {
        counts.babelErrors++
        errors.push(`${file}: ${babelCode.error}`)
    } else if (babelCode === null) counts.unchanged++
    else {
        counts.babelOnly++
        babelOnly.push(`babelOnly ${file}: babel [${cacheSizes(babelCode)}]`)
    }
}
console.log(JSON.stringify(counts))
for (const line of [...otherCount, ...babelOnly]) console.log(line)
for (const line of errors) console.error(`babel error: ${line}`)
process.exit(counts.otherCount > 0 || counts.babelOnly > 0 ? 1 : 0)
