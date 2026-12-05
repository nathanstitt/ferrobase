// Writes the output of React Native's own view-config codegen (`@react-native/babel-plugin-codegen`, run with
// Babel) for each component spec in example/node_modules, the reference of the native build's codegen
// step (`cargo test -p ferrobase-build --test codegen`).
//
// A developer tool: it needs Node and the example's node_modules (`pnpm install --frozen-lockfile` in
// example/), and no build or test runs it. Run it from anywhere after a change of React Native, a
// package with component specs, or the `swc_react_native_codegen` crate:
//   node tools/regenerate-codegen-expected.mjs --scan   finds the specs again and writes specs.txt
//   node tools/regenerate-codegen-expected.mjs          uses the specs of specs.txt
// It writes into crates/ferrobase-build/tests/fixture-codegen-expected:
//   specs.txt          one spec on each line, as a path in example/node_modules (through the package name)
//   <n>.expected.js    Babel's output for the spec on line n (Flow or TypeScript stays, as in the input)
//   <n>.expected.err   in its place, Babel's error when React Native's generator rejects the spec
//   <n>.expected.unchanged  in its place, an empty marker when the codegen plugin changes nothing
//   versions.json      the versions of the packages that made the files
//   counts.json        how many specs are in each of the three groups
// A spec is a file that passes One's file test, the same test as the build's (`is_codegen_spec`): a
// `*NativeComponent.{js,jsx,ts,tsx}` file, or a script in a `spec` or `specs` directory, with a
// `codegenNativeComponent` call.
import { readdirSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const modules = join(repo, 'example/node_modules')
const expected = join(repo, 'crates/ferrobase-build/tests/fixture-codegen-expected')
const require = createRequire(join(repo, 'example/package.json'))
const resolve = (name) => require.resolve(name)
const version = (name) => JSON.parse(readFileSync(join(modules, name, 'package.json'), 'utf8')).version

function isSpec(path, code) {
    const id = path.split(sep).join('/')
    const named = ['NativeComponent.js', 'NativeComponent.ts', 'NativeComponent.tsx', 'NativeComponent.jsx'].some((s) => id.endsWith(s))
    const inSpecDir = id.includes('/spec/') || id.includes('/specs/')
    const isSource = ['.js', '.ts', '.tsx', '.jsx'].some((s) => id.endsWith(s))
    return (named || inSpecDir) && isSource && (code.includes('codegenNativeComponent<') || code.includes('codegenNativeComponent('))
}

// Real directories only: a link (`link:` packages, `.bin`) leads out of node_modules or to a copy.
function* walk(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const path = join(dir, entry.name)
        if (entry.isDirectory() && entry.name !== '.bin' && entry.name !== '.cache') yield* walk(path)
        else if (entry.isFile()) yield path
    }
}

function scan() {
    const specs = []
    for (const path of walk(modules)) {
        if (!/\.(js|jsx|ts|tsx)$/.test(path) || path.endsWith('.d.ts')) continue
        const id = relative(modules, path).split(sep).join('/')
        if (isSpec(`/node_modules/${id}`, readFileSync(path, 'utf8'))) specs.push(id)
    }
    return specs.sort()
}

mkdirSync(expected, { recursive: true })
const specsFile = join(expected, 'specs.txt')
const specs = process.argv.includes('--scan') ? scan() : readFileSync(specsFile, 'utf8').split('\n').filter(Boolean)
if (process.argv.includes('--scan')) writeFileSync(specsFile, `${specs.join('\n')}\n`)

const babel = require('@babel/core')
for (const name of readdirSync(expected).filter((n) => /\.expected\.(js|err|unchanged)$/.test(n))) rmSync(join(expected, name))
const counts = { transformed: 0, unchanged: 0, rejected: 0 }
specs.forEach((spec, index) => {
    const filename = join(modules, spec)
    const code = readFileSync(filename, 'utf8')
    const ts = /\.tsx?$/.test(spec)
    // React Native's Flow uses syntax (`as` casts) that only the Hermes parser reads.
    const syntax = ts
        ? [resolve('@babel/plugin-syntax-typescript'), { isTSX: spec.endsWith('x') }]
        : [resolve('babel-plugin-syntax-hermes-parser'), { parseLangTypes: 'flow' }]
    const run = (plugins) => babel.transformSync(code, { filename, babelrc: false, configFile: false, plugins }).code
    const out = `${index + 1}.expected`
    let generated
    try {
        generated = run([syntax, resolve('@react-native/babel-plugin-codegen')])
    } catch (error) {
        // A spec that React Native's generator rejects (a package's compiled `lib/`, whose props type is
        // gone): the build's codegen must reject it too. The message, without the absolute path.
        const message = String(error.message).split('\n')[0].replace(`${filename}: `, '')
        writeFileSync(join(expected, `${out}.err`), `${message}\n`)
        counts.rejected++
        return
    }
    // The plugin changed nothing (a file that passes the file test but has no view config): the build's
    // codegen must change nothing either. Babel's own print of the source is no reference for that,
    // because the Hermes parser rewrites `x as T` as `(x: T)`.
    if (generated === run([syntax])) {
        writeFileSync(join(expected, `${out}.unchanged`), '')
        counts.unchanged++
        return
    }
    writeFileSync(join(expected, `${out}.js`), `${generated}\n`)
    counts.transformed++
})

const packages = ['@babel/core', 'babel-plugin-syntax-hermes-parser', '@babel/plugin-syntax-typescript', '@react-native/babel-plugin-codegen', '@react-native/codegen']
writeFileSync(join(expected, 'versions.json'), `${JSON.stringify(Object.fromEntries(packages.map((p) => [p, version(p)])), null, 4)}\n`)
writeFileSync(join(expected, 'counts.json'), `${JSON.stringify(counts, null, 4)}\n`)
console.log(`wrote ${specs.length} specs (${JSON.stringify(counts)}) to ${expected}`)
