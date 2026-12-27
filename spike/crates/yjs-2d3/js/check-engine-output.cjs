// Spike 2d-3 S7 (task 1b): JavaScript `yjs` reads the full states that each Rust engine encoded, and compares
// them with what JavaScript read from the fixture (<fixture>.expect.json).
//
//   node check-engine-output.cjs <node_modules dir of tinycld> <fixtures dir> <engine output dir>
//
// The engine output dir holds <engine>.<fixture>.state files. For each, one line:
//   js-check engine=<engine> fixture=<fixture> result=<ok|differs|refused> roots=<n> differ=<root names|->
//            state_vector=<equal|differs> pending=<yes|no>
// No document content is printed (the fixtures are made up, but the format is the same as for real data).
'use strict'
const fs = require('node:fs')
const path = require('node:path')
const { read, canonical } = require('./canon.cjs')

const [modules, fixtures, outputs] = process.argv.slice(2)
if (!modules || !fixtures || !outputs) {
    throw new Error('usage: check-engine-output.cjs <node_modules dir> <fixtures dir> <engine output dir>')
}
const Y = require(path.join(modules, 'yjs'))

const files = fs
    .readdirSync(outputs)
    .filter((f) => f.endsWith('.state'))
    .sort()
if (files.length === 0) {
    process.stdout.write('js-check no-files\n')
}
for (const file of files) {
    const [engine, fixture] = file.slice(0, -'.state'.length).split('.')
    const expect = JSON.parse(fs.readFileSync(path.join(fixtures, `${fixture}.expect.json`), 'utf8'))
    const doc = new Y.Doc()
    let result = 'ok'
    const differ = []
    let vector = 'differs'
    let pending = 'no'
    try {
        Y.applyUpdate(doc, fs.readFileSync(path.join(outputs, file)))
        for (const [name, { kind, value }] of Object.entries(expect.roots)) {
            if (canonical(read(Y, doc, name, kind)) !== canonical(value)) differ.push(name)
        }
        const sv = [...Y.decodeStateVector(Y.encodeStateVector(doc)).entries()].sort((a, b) => a[0] - b[0])
        vector = canonical(sv) === canonical(expect.stateVector) ? 'equal' : 'differs'
        pending = doc.store.pendingStructs !== null || doc.store.pendingDs !== null ? 'yes' : 'no'
        if (differ.length > 0 || vector !== 'equal' || pending !== 'no') result = 'differs'
    } catch {
        result = 'refused'
    }
    const roots = Object.keys(expect.roots).length
    process.stdout.write(
        `js-check engine=${engine} fixture=${fixture} result=${result} roots=${roots} differ=${differ.join('|') || '-'} state_vector=${vector} pending=${pending}\n`
    )
}
