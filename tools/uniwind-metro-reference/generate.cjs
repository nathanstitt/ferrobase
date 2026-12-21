// Writes the reference of uniwind's native style module (`cargo test -p ferrobase-build --test integration
// uniwind_native::`): the module that uniwind's own Metro transformer gives for the CSS entry of crates/ferrobase-build/tests/fixture-uniwind.
//
// A developer tool: it needs Node and the fixture's node_modules (`pnpm install --frozen-lockfile` in the fixture;
// Metro, @react-native/metro-config, react-native and react are dev dependencies of the fixture for this tool only),
// and no build or test runs it. Run it from anywhere after a change of the fixture or of the pinned uniwind, Tailwind
// or Metro version: `node tools/uniwind-metro-reference/generate.cjs`.
//
// With `--dev`, the Metro run is a dev build (`dev: true`), and the tool writes only native-dev.<platform>.js: the
// module of uniwind's transformer in Metro's dev mode, which starts with a `require` of each stylesheet that the CSS
// entry imports from the app (so that Metro watches it). Run it after each run with no flag.
//
// It runs a real `Metro.runBuild` of the fixture's `native.js` (the CSS entry and the Q6 screen) for iOS and for
// Android, with `@react-native/metro-config`'s default config wrapped by uniwind's `withUniwindConfig` (the options
// from the `uniwind` key of the fixture's package.json). The transformer is uniwind's own with one spy
// (`capture-transformer.cjs`). It writes into crates/ferrobase-build/tests/fixture-uniwind-expected:
//   native.<platform>.js               the module text that uniwind's transformer gives Metro for global.css
//   native.<platform>.resolutions.txt  each request of app code or a package that uniwind's resolver sent to its
//                                      components (`<importer> <request> -> <file>`)
//   native.<platform>.kept.txt         each request that uniwind's resolver could send to its components but did not
//                                      (from uniwind itself, or from React Native outside `Animated/components/`): a
//                                      request of `react-native`, or one whose file in `react-native/Libraries` is
//                                      named as one of uniwind's `SUPPORTED_COMPONENTS` (the same form)
//   native.uniwind.css                 the theme artifact (`node_modules/uniwind/uniwind.css`) after the run
//   native.versions.json               the versions of the packages that made the files, and the SHA-256 of each
//                                      file of the fixture outside node_modules (the scan of uniwind's native path
//                                      reads the whole directory of the CSS entry)
// Like uniwind's Vite plugin in tools/regenerate-uniwind-expected.mjs, the transformer rewrites
// `node_modules/uniwind/uniwind.css` in the fixture when its text differs. Its `.d.ts` file goes to a temporary
// directory, so that no file of the fixture changes.
const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')

const dev = process.argv.includes('--dev')
// With `--dev --sheet` (Review 11, item 8): the Metro dev run is of a temporary copy of the fixture with the files of
// crates/ferrobase-build/tests/fixture-uniwind-sheet and two `@import`s of them in global.css (the shared fixture does not
// change), and the tool writes only native-dev-sheet.<platform>.js: the `require` lines of stylesheets of the app.
const sheet = process.argv.includes('--sheet')
if (sheet && !dev) throw new Error('--sheet is a dev run: give --dev too')
const repo = path.join(__dirname, '../..')
const fixture = path.join(repo, 'crates/ferrobase-build/tests/fixture-uniwind')
const expected = path.join(repo, 'crates/ferrobase-build/tests/fixture-uniwind-expected')
const from = (name) => require(require.resolve(name, { paths: [fixture] }))
const version = (dir) => JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8')).version

/** The lines that the sheet copy puts after `@import 'uniwind';` (tests/uniwind_native.rs has the same). */
const SHEET_IMPORTS = "@import './styles/a.css';\n@import './sheet-b.css';\n"

// The copy of the fixture for `--sheet`: each file outside node_modules, the files of fixture-uniwind-sheet, the two
// imports, and node_modules as a link to the fixture's.
function sheetCopy() {
    const copy = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'uniwind-sheet-')))
    const copyTree = (from, to) => {
        for (const entry of fs.readdirSync(from, { withFileTypes: true })) {
            if (entry.name === 'node_modules') continue
            const source = path.join(from, entry.name)
            const target = path.join(to, entry.name)
            if (entry.isDirectory()) {
                fs.mkdirSync(target, { recursive: true })
                copyTree(source, target)
            } else {
                fs.copyFileSync(source, target)
            }
        }
    }
    copyTree(fixture, copy)
    copyTree(path.join(repo, 'crates/ferrobase-build/tests/fixture-uniwind-sheet'), copy)
    const entry = path.join(copy, 'global.css')
    const css = fs.readFileSync(entry, 'utf8')
    if (!css.includes("@import 'uniwind';\n")) throw new Error("the fixture's global.css has no @import 'uniwind';")
    fs.writeFileSync(entry, css.replace("@import 'uniwind';\n", "@import 'uniwind';\n" + SHEET_IMPORTS))
    fs.symlinkSync(path.join(fixture, 'node_modules'), path.join(copy, 'node_modules'))
    return copy
}

const project = sheet ? sheetCopy() : fixture
// uniwind's transformer reads its CSS entry relative to the working directory.
process.chdir(project)
const Metro = from('metro')
const { getDefaultConfig } = from('@react-native/metro-config')
const { withUniwindConfig } = from('uniwind/metro')

// uniwind's list of the React Native components that it wraps, read from its resolver.
const resolvers = fs.readFileSync(path.join(fixture, 'node_modules/uniwind/src/bundler/adapters/metro/resolvers.ts'), 'utf8')
const listText = /const SUPPORTED_COMPONENTS = \[([^\]]*)\]/.exec(resolvers)
if (!listText) throw new Error("uniwind's resolvers.ts has no SUPPORTED_COMPONENTS")
const SUPPORTED_COMPONENTS = [...listText[1].matchAll(/'([^']+)'/g)].map((m) => m[1])

// A request that uniwind's resolver sends to its components when the importer allows it (`nativeResolver`,
// resolvers.ts 92-105).
const isCandidate = (moduleName, filePath) => {
    if (moduleName === 'react-native') return true
    if (!filePath.includes('/react-native/Libraries/')) return false
    return SUPPORTED_COMPONENTS.includes(path.basename(filePath).split('.')[0])
}

const work = fs.mkdtempSync(path.join(os.tmpdir(), 'uniwind-metro-'))
process.env.UNIWIND_CAPTURE_DIR = work
const { extraThemes = [] } = JSON.parse(fs.readFileSync(path.join(fixture, 'package.json'), 'utf8')).uniwind ?? {}
const uniwindOptions = { cssEntryFile: './global.css', extraThemes, dtsFile: path.join(work, 'uniwind-types.d.ts') }

async function build(platform) {
    const base = getDefaultConfig(project)
    const loaded = await Metro.loadConfig({ cwd: project, config: undefined }, base)
    const config = withUniwindConfig(
        {
            ...loaded,
            projectRoot: project,
            watchFolders: sheet ? [project, fs.realpathSync(path.join(fixture, 'node_modules'))] : [fixture],
            maxWorkers: 1,
            resolver: { ...loaded.resolver, useWatchman: false },
        },
        uniwindOptions
    )
    // uniwind's redirects: a request whose result is one of uniwind's components, from outside uniwind. The requests
    // that it kept: a candidate whose result is not one of uniwind's components.
    const resolutions = new Set()
    const kept = new Set()
    const resolveRequest = config.resolver.resolveRequest
    config.resolver.resolveRequest = (context, moduleName, p) => {
        const result = resolveRequest(context, moduleName, p)
        const origin = context.originModulePath
        if (result.type === 'sourceFile') {
            const line = `${path.relative(fixture, origin)} ${moduleName} -> ${path.relative(fixture, result.filePath)}`
            if (result.filePath.includes('/uniwind/src/components/')) {
                if (!origin.includes('/node_modules/uniwind/')) resolutions.add(line)
            } else if (isCandidate(moduleName, result.filePath)) {
                kept.add(line)
            }
        }
        return result
    }
    config.transformerPath = path.join(__dirname, 'capture-transformer.cjs')
    config.cacheStores = []
    config.resetCache = true
    await Metro.runBuild(config, {
        entry: path.join(project, 'native.js'),
        platform,
        dev,
        minify: false,
        out: path.join(work, `${platform}.bundle.js`),
    })
    const module = path.join(work, `native.${platform}.js`)
    if (!fs.existsSync(module)) throw new Error(`${platform}: uniwind's transformer gave no module for global.css`)
    if (dev) {
        fs.copyFileSync(module, path.join(expected, sheet ? `native-dev-sheet.${platform}.js` : `native-dev.${platform}.js`))
        console.log(`${platform}: uniwind dev module ${fs.statSync(module).size} bytes`)
        return
    }
    fs.copyFileSync(module, path.join(expected, `native.${platform}.js`))
    fs.writeFileSync(path.join(expected, `native.${platform}.resolutions.txt`), `${[...resolutions].sort().join('\n')}\n`)
    fs.writeFileSync(path.join(expected, `native.${platform}.kept.txt`), `${[...kept].sort().join('\n')}\n`)
    console.log(`${platform}: uniwind module ${fs.statSync(module).size} bytes, ${resolutions.size} redirects, ${kept.size} kept`)
}

// The files of the fixture outside node_modules, sorted, with their SHA-256.
function inputs() {
    const files = []
    const walk = (dir) => {
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
            if (entry.name === 'node_modules') continue
            const full = path.join(dir, entry.name)
            if (entry.isDirectory()) walk(full)
            else files.push(path.relative(fixture, full))
        }
    }
    walk(fixture)
    files.sort()
    return Object.fromEntries(files.map((file) => [file, crypto.createHash('sha256').update(fs.readFileSync(path.join(fixture, file))).digest('hex')]))
}

async function main() {
    const before = inputs()
    for (const platform of ['ios', 'android']) await build(platform)
    if (JSON.stringify(inputs()) !== JSON.stringify(before)) throw new Error('the Metro run changed a file of the fixture')
    if (dev) {
        // The run with no flag wrote native.versions.json for these inputs; the dev run must have read the same.
        const recorded = JSON.parse(fs.readFileSync(path.join(expected, 'native.versions.json'), 'utf8')).inputs
        if (JSON.stringify(recorded) !== JSON.stringify(before)) throw new Error('the fixture changed after the last run with no flag: run it first')
        fs.rmSync(work, { recursive: true, force: true })
        if (sheet) fs.rmSync(project, { recursive: true, force: true })
        console.log(`wrote the dev modules into ${expected}`)
        return
    }
    fs.copyFileSync(path.join(fixture, 'node_modules/uniwind/uniwind.css'), path.join(expected, 'native.uniwind.css'))
    const uniwind = path.join(fixture, 'node_modules/uniwind')
    // uniwind's own packages: in its node_modules, else beside it (the package manager decides).
    const nested = (name) =>
        [path.join(uniwind, 'node_modules', name), path.join(uniwind, '..', name)].find((dir) => fs.existsSync(path.join(dir, 'package.json')))
    const versions = {
        uniwind: version(uniwind),
        'lightningcss (of uniwind)': version(nested('lightningcss')),
        'tailwindcss (of uniwind\'s @tailwindcss/node)': JSON.parse(fs.readFileSync(path.join(nested('@tailwindcss/node'), 'package.json'), 'utf8')).dependencies.tailwindcss,
        metro: version(path.join(fixture, 'node_modules/metro')),
        '@react-native/metro-config': version(path.join(fixture, 'node_modules/@react-native/metro-config')),
        'react-native': version(path.join(fixture, 'node_modules/react-native')),
        inputs: before,
    }
    fs.writeFileSync(path.join(expected, 'native.versions.json'), `${JSON.stringify(versions, null, 4)}\n`)
    fs.rmSync(work, { recursive: true, force: true })
    console.log(`wrote ${expected}`)
}

main().catch((error) => {
    console.error(error)
    process.exit(1)
})
