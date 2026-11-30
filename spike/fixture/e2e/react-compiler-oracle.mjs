// Oracle (Node permitted): runs babel-plugin-react-compiler on a sample of the files that the Rust compiler changed,
// and compares the memo cache sizes (`_c(<n>)`) of the two outputs.
// Usage: node e2e/react-compiler-oracle.mjs <report.json from spike-build compile-bench> <node_modules with Babel> <sample size>
import fs from 'node:fs'
import { createRequire } from 'node:module'

const [reportFile, modules, sampleSize] = process.argv.slice(2)
const require = createRequire(`${modules}/`)
const babel = require('@babel/core')
const report = JSON.parse(fs.readFileSync(reportFile, 'utf8'))
const files = Object.keys(report.compiled).sort()
const step = Math.max(1, Math.floor(files.length / Number(sampleSize)))
const sample = files.filter((_, index) => index % step === 0).slice(0, Number(sampleSize))
const slots = (code) => [...code.matchAll(/_c\((\d+)\)/g)].map((m) => Number(m[1]))

let same = 0
const differences = []
for (const file of sample) {
    let babelSlots
    try {
        const result = babel.transformSync(fs.readFileSync(file, 'utf8'), {
            filename: file,
            babelrc: false,
            configFile: false,
            plugins: [[require.resolve('babel-plugin-react-compiler'), {}], require.resolve('@babel/plugin-syntax-jsx')],
            presets: [[require.resolve('@babel/preset-typescript'), { isTSX: file.endsWith('.tsx'), allExtensions: true, onlyRemoveTypeImports: true }]],
        })
        babelSlots = slots(result.code)
    } catch (error) {
        babelSlots = `error: ${String(error.message).slice(0, 120)}`
    }
    const rustSlots = report.compiled[file]
    if (JSON.stringify(babelSlots) === JSON.stringify(rustSlots)) same++
    else differences.push({ file: file.replace(/^.*\/code\/tinycld\//, ''), rust: rustSlots, babel: babelSlots })
}
// The other direction: files that the Rust compiler did not change. Babel must not memoize anything in them.
const unchanged = (report.unchangedTsx ?? []).sort()
const unchangedStep = Math.max(1, Math.floor(unchanged.length / Number(sampleSize)))
const unchangedSample = unchanged.filter((_, index) => index % unchangedStep === 0).slice(0, Number(sampleSize))
const babelOnly = []
for (const file of unchangedSample) {
    try {
        const result = babel.transformSync(fs.readFileSync(file, 'utf8'), {
            filename: file,
            babelrc: false,
            configFile: false,
            plugins: [[require.resolve('babel-plugin-react-compiler'), {}], require.resolve('@babel/plugin-syntax-jsx')],
            presets: [[require.resolve('@babel/preset-typescript'), { isTSX: true, allExtensions: true, onlyRemoveTypeImports: true }]],
        })
        const babelSlots = slots(result.code)
        if (babelSlots.length > 0) babelOnly.push({ file: file.replace(/^.*\/code\/tinycld\//, ''), babel: babelSlots })
    } catch (error) {
        babelOnly.push({ file, babel: `error: ${String(error.message).slice(0, 120)}` })
    }
}
console.log(
    JSON.stringify(
        { sample: sample.length, same, differences, unchangedSample: unchangedSample.length, memoizedByBabelOnly: babelOnly },
        null,
        1
    )
)
