// Writes the output of React Compiler's Babel plugin (`babel-plugin-react-compiler`) for each file of a
// corpus, the reference of the Rust port in the build (`cargo test -p ferrobase-react-compiler --test
// babel_reference`).
//
// The pair of versions that this reference is for:
//   babel-plugin-react-compiler 1.0.0   (pinned in tools/react-compiler-reference/package.json)
//   oxc_react_compiler 0.143.0          (pinned in crates/ferrobase-react-compiler/Cargo.toml)
// The test compares the two versions with versions.json, and versions.json with the pins. After a change
// of either pin, change this header and OXC_REACT_COMPILER below, then run the tool again.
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
//   versions.json           the installed versions of the Babel packages, and OXC_REACT_COMPILER
// It does not write counts.json or differences.json: the test owns them.
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const OXC_REACT_COMPILER = '0.143.0'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const tool = join(repo, 'tools/react-compiler-reference')
const modules = join(tool, 'node_modules')
const expected = join(repo, 'crates/ferrobase-react-compiler/tests/fixture-babel-expected')
if (!existsSync(modules)) {
    console.error(`${modules} is missing: run \`pnpm install --frozen-lockfile\` in tools/react-compiler-reference/`)
    process.exit(1)
}
const require = createRequire(join(tool, 'package.json'))
const version = (name) => JSON.parse(readFileSync(join(modules, name, 'package.json'), 'utf8')).version

const ROOTS = [
    'crates/ferrobase-react-compiler/tests/corpus',
    'example/app',
    'example/lib',
    'e2e-native/fixture/app',
    'e2e-native/fixture/lib',
    'crates/ferrobase-build/tests/fixture-routes/app',
    'crates/ferrobase-build/tests/fixture-routes/lib',
]

function* walk(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const path = join(dir, entry.name)
        if (entry.isDirectory() && entry.name !== 'node_modules') yield* walk(path)
        else if (entry.isFile()) yield path
    }
}

function scan() {
    const files = []
    for (const root of ROOTS) {
        for (const path of walk(join(repo, root))) {
            if (/\.tsx?$/.test(path) && !/\.d\.ts$/.test(path)) files.push(relative(repo, path).split(sep).join('/'))
        }
    }
    return files.sort()
}

mkdirSync(expected, { recursive: true })
const filesFile = join(expected, 'files.txt')
const files = process.argv.includes('--scan') ? scan() : readFileSync(filesFile, 'utf8').split('\n').filter(Boolean)
if (process.argv.includes('--scan')) writeFileSync(filesFile, `${files.join('\n')}\n`)

const babel = require('@babel/core')
const compiler = require.resolve('babel-plugin-react-compiler')
const typescript = require.resolve('@babel/plugin-syntax-typescript')
// The options of the crate (`ferrobase_react_compiler::options_text`): mode infer, target 19, Reanimated's types.
const options = { target: '19', environment: { enableCustomTypeDefinitionForReanimated: true } }

for (const name of readdirSync(expected).filter((n) => /\.expected\.(txt|err|unchanged)$/.test(n))) rmSync(join(expected, name))
const counts = { compiled: 0, unchanged: 0, error: 0 }
files.forEach((file, index) => {
    const filename = join(repo, file)
    const source = readFileSync(filename, 'utf8')
    const out = join(expected, `${index + 1}.expected`)
    // The syntax plugin only reads: the output keeps TypeScript and JSX, as the crate's output does.
    const syntax = [typescript, { isTSX: file.endsWith('x') }]
    const run = (plugins) => babel.transformSync(source, { filename, babelrc: false, configFile: false, plugins }).code
    let code
    try {
        code = run([[compiler, options], syntax])
    } catch (error) {
        // The message, without the absolute path.
        writeFileSync(`${out}.err`, `${String(error.message).split('\n')[0].replace(`${filename}: `, '')}\n`)
        counts.error++
        return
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

const packages = ['@babel/core', '@babel/plugin-syntax-typescript', 'babel-plugin-react-compiler']
const versions = { ...Object.fromEntries(packages.map((p) => [p, version(p)])), oxc_react_compiler: OXC_REACT_COMPILER }
writeFileSync(join(expected, 'versions.json'), `${JSON.stringify(versions, null, 4)}\n`)
console.log(`wrote ${files.length} files (${JSON.stringify(counts)}) to ${expected}`)
