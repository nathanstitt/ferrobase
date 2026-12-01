// Metro transformer for the reference run: uniwind's own Metro transformer, unchanged, with one spy.
// uniwind's transformer builds the native style module and hands it to `metro-transform-worker` as
// `<css file>.js`; the spy writes that text (what uniwind "writes") to $Q6_CAPTURE_DIR before Babel.
const fs = require('node:fs')
const path = require('node:path')

const fixture = process.cwd()
const worker = require(require.resolve('metro-transform-worker', { paths: [fixture] }))
const original = worker.transform
worker.transform = async (config, projectRoot, filePath, data, options) => {
    const dir = process.env.Q6_CAPTURE_DIR
    if (dir && filePath.endsWith('.css.js')) {
        fs.mkdirSync(dir, { recursive: true })
        fs.writeFileSync(path.join(dir, `${options.platform}.uniwind-module.js`), data)
    }
    return original(config, projectRoot, filePath, data, options)
}

module.exports = require(path.join(fixture, 'node_modules/uniwind/dist/metro/transformer.cjs'))
