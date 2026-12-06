// Q6 reference generator (a developer tool; Node and Metro; never part of the build path).
// Runs a real Metro build of the fixture's Q6 screen and CSS entry with uniwind's Metro config wrapper
// (`withUniwindConfig`) and its transformer, and records:
//   <out>/<platform>.uniwind-module.js  the module text that uniwind's transformer gives Metro for global.css
//   <out>/<platform>.resolutions.txt    every request that uniwind's resolver sent to its components
//   <out>/uniwind.css                   the artifact that uniwind wrote (node_modules/uniwind/uniwind.css)
//   <out>/<platform>.bundle.js          Metro's bundle (not kept in git)
// Usage (from spike/fixture): node ../tools/uniwind-metro-reference/generate.cjs <ios|android> <out dir>
const fs = require('node:fs')
const path = require('node:path')

const [platform, outArg] = process.argv.slice(2)
const out = path.resolve(outArg)
const fixture = process.cwd()
const tools = __dirname
process.env.Q6_CAPTURE_DIR = out
fs.mkdirSync(out, { recursive: true })

const Metro = require(require.resolve('metro', { paths: [fixture] }))
const { getDefaultConfig } = require(require.resolve('@react-native/metro-config', { paths: [fixture] }))
const { withUniwindConfig } = require(require.resolve('uniwind/metro', { paths: [fixture] }))

const pkg = JSON.parse(fs.readFileSync(path.join(fixture, 'package.json'), 'utf8'))
const uniwindOptions = { cssEntryFile: './global.css', extraThemes: pkg.uniwind?.extraThemes ?? [] }

async function main() {
    const base = getDefaultConfig(fixture)
    const loaded = await Metro.loadConfig({ cwd: fixture, config: undefined }, base)
    const config = withUniwindConfig(
        {
            ...loaded,
            watchFolders: [fixture, tools],
            maxWorkers: 1,
            resolver: {
                ...loaded.resolver,
                useWatchman: false,
                blockList: [new RegExp(`^${fixture}/(ios|android|dist)/`)],
            },
        },
        uniwindOptions,
    )
    // Record uniwind's redirects: a request whose result is in uniwind's components.
    const resolutions = new Set()
    const resolveRequest = config.resolver.resolveRequest
    config.resolver.resolveRequest = (context, moduleName, p) => {
        const result = resolveRequest(context, moduleName, p)
        if (result.type === 'sourceFile' && result.filePath.includes('/uniwind/src/components/') && !context.originModulePath.includes('/node_modules/uniwind/')) {
            resolutions.add(`${path.relative(fixture, context.originModulePath)} ${moduleName} -> ${path.relative(fixture, result.filePath)}`)
        }
        return result
    }
    config.transformerPath = path.join(tools, 'capture-transformer.cjs')
    config.cacheStores = []
    config.resetCache = true
    const started = Date.now()
    await Metro.runBuild(config, {
        entry: path.join(tools, 'entry.js'),
        platform,
        dev: false,
        minify: false,
        out: path.join(out, `${platform}.bundle.js`),
    })
    fs.writeFileSync(path.join(out, `${platform}.resolutions.txt`), `${[...resolutions].sort().join('\n')}\n`)
    fs.copyFileSync(path.join(fixture, 'node_modules/uniwind/uniwind.css'), path.join(out, 'uniwind.css'))
    const module = fs.readFileSync(path.join(out, `${platform}.uniwind-module.js`), 'utf8')
    console.log(`${platform}: uniwind module ${module.length} bytes, ${resolutions.size} redirects, ${Date.now() - started} ms`)
}

main().catch((error) => {
    console.error(error)
    process.exit(1)
})
