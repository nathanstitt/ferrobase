// Writes the reference of the native build's Flow strip (`cargo test -p ferrobase-build --test integration
// flow_strip::`): for each Flow file of React Native's `Libraries/`, the import and export-from sources that Metro's Babel keeps after its Flow
// strip, in order. Only the sources are compared, not the code: the printers of Babel and SWC differ.
//
// A developer tool: it needs Node, the example's node_modules (the React Native files that the build bundles;
// `pnpm install --frozen-lockfile` in example/) and the uniwind fixture's node_modules (React Native's Babel preset and
// its Flow parser, dev dependencies of the fixture; `pnpm install --frozen-lockfile` in
// crates/ferrobase-build/tests/fixture-uniwind/). No build or test runs it. Run it from anywhere after a change of
// React Native or of the preset: `node tools/regenerate-flow-strip-expected.mjs`.
//
// The Babel set-up is the Flow part of `@react-native/babel-preset` (src/configs/main.js, `overrides`):
// `@babel/plugin-transform-flow-strip-types`, then `flow-parser/babel-plugin` with `parseLangTypes: 'flow'` and
// `reactRuntimeTarget: '19'`. The files: every `.js` file below `react-native/Libraries/`, outside `__tests__`,
// `__mocks__` and `__flowtests__` directories, sorted by path (the Rust test uses the same rule).
//
// It writes into crates/ferrobase-build/tests/fixture-flow-strip-expected:
//   sources.txt     for each file a line `== <path in react-native>`, then one line for each import or export-from
//                   source that stays, in the order of the output
//   versions.json   the versions of the packages that made the file
import { readdirSync, readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const reactNative = join(repo, 'example/node_modules/react-native')
const fixture = join(repo, 'crates/ferrobase-build/tests/fixture-uniwind')
const expected = join(repo, 'crates/ferrobase-build/tests/fixture-flow-strip-expected')
const require = createRequire(join(fixture, 'package.json'))
const version = (dir) => JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8')).version
const packageDir = (name) => dirname(require.resolve(`${name}/package.json`))

const SKIPPED_DIRS = new Set(['__tests__', '__mocks__', '__flowtests__'])

function* walk(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const path = join(dir, entry.name)
        if (entry.isDirectory() && !SKIPPED_DIRS.has(entry.name)) yield* walk(path)
        else if (entry.isFile() && entry.name.endsWith('.js')) yield path
    }
}

const files = [...walk(join(reactNative, 'Libraries'))].map((p) => relative(reactNative, p).split(sep).join('/')).sort()
if (!files.includes('Libraries/Components/ScrollView/ScrollView.js')) throw new Error('ScrollView.js is not in the sample')

const babel = require('@babel/core')
const plugins = [
    require.resolve('@babel/plugin-transform-flow-strip-types'),
    [require.resolve('flow-parser/babel-plugin'), { parseLangTypes: 'flow', reactRuntimeTarget: '19' }],
]

const lines = []
for (const file of files) {
    const filename = join(reactNative, file)
    const code = readFileSync(filename, 'utf8')
    const { ast } = babel.transformSync(code, { filename, babelrc: false, configFile: false, ast: true, code: false, plugins })
    lines.push(`== ${file}`)
    for (const node of ast.program.body) {
        const withSource = node.type === 'ImportDeclaration' || node.type === 'ExportAllDeclaration' || node.type === 'ExportNamedDeclaration'
        if (withSource && node.source) lines.push(node.source.value)
    }
}

mkdirSync(expected, { recursive: true })
writeFileSync(join(expected, 'sources.txt'), `${lines.join('\n')}\n`)
const tools = ['@babel/core', '@babel/plugin-transform-flow-strip-types', 'flow-parser', '@react-native/babel-preset']
const versions = {
    tools: Object.fromEntries(tools.map((name) => [name, version(packageDir(name))])),
    'react-native': version(reactNative),
    files: files.length,
}
writeFileSync(join(expected, 'versions.json'), `${JSON.stringify(versions, null, 4)}\n`)
console.log(`wrote ${files.length} files to ${expected}`)
