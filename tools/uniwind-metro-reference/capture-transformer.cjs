// The Metro transformer of the reference run: uniwind's own Metro transformer, unchanged, with one spy. uniwind's
// transformer makes the native style module and gives it to `metro-transform-worker` as `<css file>.js`; the spy
// writes that text (what uniwind gives Metro) to $UNIWIND_CAPTURE_DIR/native.<platform>.js before Babel runs.
const fs = require('node:fs')
const path = require('node:path')

const fixture = process.cwd()
const worker = require(require.resolve('metro-transform-worker', { paths: [fixture] }))
const original = worker.transform
worker.transform = async (config, projectRoot, filePath, data, options) => {
    const dir = process.env.UNIWIND_CAPTURE_DIR
    if (dir && filePath.endsWith('.css.js') && data.length > 0) {
        fs.writeFileSync(path.join(dir, `native.${options.platform}.js`), data)
    }
    return original(config, projectRoot, filePath, data, options)
}

module.exports = require(path.join(fixture, 'node_modules/uniwind/dist/metro/transformer.cjs'))
