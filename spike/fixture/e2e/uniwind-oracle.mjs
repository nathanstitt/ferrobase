// Oracle (Node permitted): runs uniwind's own CSS compile, as its Metro transformer does, and writes the result.
// Usage: node e2e/uniwind-oracle.mjs <ios|android|web> <out file>
// uniwind does not export compileCSS, so this script loads a copy of its transformer with one more export.
import fs from 'node:fs'
import { createHash } from 'node:crypto'
import path from 'node:path'
import { createRequire } from 'node:module'

const [platform, outFile] = process.argv.slice(2)
const require = createRequire(import.meta.url)
const dist = path.resolve('node_modules/uniwind/dist/metro')
const copy = path.join(dist, 'transformer.oracle.cjs')
fs.writeFileSync(copy, `${fs.readFileSync(path.join(dist, 'transformer.cjs'), 'utf8')}\nexports.compileCSS = compileCSS\n`)
const { compileCSS } = require(copy)
const shared = fs.readdirSync(path.resolve(dist, '../shared')).find((name) => name.endsWith('.cjs'))
const { UniwindBundlerConfig } = require(path.resolve(dist, '../shared', shared))
fs.rmSync(copy)

const config = UniwindBundlerConfig.fromMetroConfig({ cssEntryFile: './global.css' }, platform)
const code = await compileCSS(config, () => {})
const output =
    platform === 'web'
        ? code
        : `const { Uniwind } = require('uniwind');Uniwind.__reinit(rt => ${code}, ${config.stringifiedThemes}, '${createHash('sha256').update(code).update('\0').update(config.stringifiedThemes).digest('hex')}');`
fs.mkdirSync(path.dirname(outFile), { recursive: true })
fs.writeFileSync(outFile, output)
console.log(`${platform}: ${output.length} bytes`)
