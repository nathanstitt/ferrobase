import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import {
    cpSync,
    existsSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    readlinkSync,
    rmSync,
    statSync,
    writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative } from 'node:path'
import { afterEach, beforeEach, describe, test } from 'node:test'
import { fileURLToPath } from 'node:url'

import { checkGenerated, newModule, parseArgs, regenerate } from './new-module.mjs'

const NATIVE = dirname(dirname(fileURLToPath(import.meta.url)))
const REPO = dirname(NATIVE)

let root
let repo
let native
let runs

// A fake repository: native/ as a package with no module (the real package.json, and nitro.json with no autolinking
// entry), the templates, and the client and e2e-native directories that the generator writes to.
function makeRepo() {
    root = mkdtempSync(join(tmpdir(), 'new-module-test-'))
    assert.equal(statSync(root).mode & 0o777, 0o700)
    repo = join(root, 'repo')
    native = join(repo, 'native')
    write(join(native, 'package.json'), readFileSync(join(NATIVE, 'package.json'), 'utf8'))
    const nitro = JSON.parse(readFileSync(join(NATIVE, 'nitro.json'), 'utf8'))
    write(join(native, 'nitro.json'), `${JSON.stringify({ ...nitro, autolinking: {} }, null, 4)}\n`)
    write(
        join(native, 'src', 'index.ts'),
        '// The typed getters of the hybrid objects. Each module adds its getter here (scripts/new-module.mjs).\nexport {}\n'
    )
    cpSync(join(REPO, 'tools', 'native-module-templates'), join(repo, 'tools', 'native-module-templates'), {
        recursive: true,
    })
    write(join(repo, 'client', 'package.json'), `${JSON.stringify({ name: '@ferrobase/client', exports: { '.': './src/index.ts' } }, null, 4)}\n`)
    write(join(repo, 'client', 'src', 'index.ts'), 'export {}\n')
    write(
        join(repo, 'client', 'tsconfig.json'),
        '{\n    "compilerOptions": { "strict": true },\n    // A comment [with brackets].\n    "exclude": ["tests/fixtures/server", "src/updates.native.ts"]\n}\n'
    )
    write(join(repo, 'e2e-native', 'fixture', 'app', 'index.tsx'), 'export default function Home() {}\n')
    write(join(repo, 'e2e-native', 'maestro', 'open.yaml'), 'appId: x\n')
}

function write(path, text) {
    mkdirSync(dirname(path), { recursive: true, mode: 0o700 })
    writeFileSync(path, text, { mode: 0o600 })
}

// Each file below dir, as a map from its path (relative to dir) to the sha256 of its bytes.
function snapshot(dir) {
    const files = new Map()
    const walk = (current) => {
        for (const entry of readdirSync(current, { withFileTypes: true })) {
            const path = join(current, entry.name)
            if (entry.isDirectory()) {
                walk(path)
            } else {
                files.set(relative(dir, path), createHash('sha256').update(readFileSync(path)).digest('hex'))
            }
        }
    }
    walk(dir)
    return files
}

function changes(before, after) {
    const added = [...after.keys()].filter((path) => !before.has(path)).sort()
    const changed = [...after.keys()].filter((path) => before.has(path) && before.get(path) !== after.get(path)).sort()
    const removed = [...before.keys()].filter((path) => !after.has(path)).sort()
    return { added, changed, removed }
}

// A fake nitrogen: for each spec in the stage it writes one C++ header, and it writes .gitattributes. It records the
// stage that it saw.
function fakeNitrogen({ stageDir, outDir }) {
    const specs = readdirSync(join(stageDir, 'src', 'specs')).filter((name) => name.endsWith('.nitro.ts'))
    runs.push({
        stageDir,
        specs: specs.sort(),
        config: JSON.parse(readFileSync(join(stageDir, 'nitro.json'), 'utf8')),
        modules: readlinkSync(join(stageDir, 'node_modules')),
    })
    for (const spec of specs) {
        const name = spec.replace(/\.nitro\.ts$/, '')
        write(join(outDir, 'shared', 'c++', `Hybrid${name}Spec.hpp`), readFileSync(join(stageDir, 'src', 'specs', spec)))
    }
    write(join(outDir, '.gitattributes'), '** linguist-generated=true\n')
}

const passing = () => []

function generate(name, options = {}) {
    return newModule({ name, repoDir: repo, check: passing, runNitrogen: fakeNitrogen, ...options })
}

beforeEach(() => {
    makeRepo()
    runs = []
})

afterEach(() => {
    rmSync(root, { recursive: true, force: true })
})

describe('new-module', () => {
    test('writes the files of a new module and runs nitrogen on a staged copy', () => {
        const before = snapshot(repo)
        generate('Probe')
        const { added, changed, removed } = changes(before, snapshot(repo))
        assert.deepEqual(added, [
            'client/src/probe.native.ts',
            'client/src/probe.ts',
            'e2e-native/fixture/app/probe.tsx',
            'e2e-native/maestro/probe.yaml',
            'native/android/src/main/java/com/margelo/nitro/ferrobase/Probe/HybridProbe.kt',
            'native/ios/Probe/HybridProbe.swift',
            'native/nitrogen/generated/.gitattributes',
            'native/nitrogen/generated/shared/c++/HybridProbeSpec.hpp',
            'native/src/specs/Probe.nitro.ts',
        ])
        assert.deepEqual(changed, ['client/package.json', 'client/tsconfig.json', 'native/nitro.json', 'native/src/index.ts'])
        // The client has no @ferrobase/native dependency, so its tsc leaves the native file out (as updates.native.ts).
        assert.equal(
            readFileSync(join(repo, 'client', 'tsconfig.json'), 'utf8'),
            '{\n    "compilerOptions": { "strict": true },\n    // A comment [with brackets].\n    "exclude": ["tests/fixtures/server", "src/updates.native.ts", "src/probe.native.ts"]\n}\n'
        )
        assert.deepEqual(removed, [])

        assert.equal(runs.length, 1)
        assert.deepEqual(runs[0].specs, ['Probe.nitro.ts'])
        assert.equal(runs[0].modules, join(native, 'codegen', 'node_modules'))
        assert.equal(existsSync(runs[0].stageDir), false, 'the stage is removed')
        const entry = {
            ios: { language: 'swift', implementationClassName: 'HybridProbe' },
            android: { language: 'kotlin', implementationClassName: 'HybridProbe' },
        }
        assert.deepEqual(runs[0].config.autolinking, { Probe: entry })
        assert.deepEqual(JSON.parse(readFileSync(join(native, 'nitro.json'), 'utf8')).autolinking, { Probe: entry })

        const spec = readFileSync(join(native, 'src', 'specs', 'Probe.nitro.ts'), 'utf8')
        assert.match(spec, /export interface Probe extends HybridObject<\{ ios: 'swift'; android: 'kotlin' \}>/)
        assert.match(spec, /readonly apiVersion: number/)
        assert.equal(readFileSync(join(native, 'nitrogen', 'generated', 'shared', 'c++', 'HybridProbeSpec.hpp'), 'utf8'), spec)

        const kotlin = readFileSync(join(native, 'android/src/main/java/com/margelo/nitro/ferrobase/Probe/HybridProbe.kt'), 'utf8')
        assert.match(kotlin, /^package com\.margelo\.nitro\.ferrobase\n/)
        // R8 can remove a class that only JNI finds by its name.
        assert.match(kotlin, /^import androidx\.annotation\.Keep$/m)
        assert.match(kotlin, /^import com\.facebook\.proguard\.annotations\.DoNotStrip$/m)
        assert.match(kotlin, /^@Keep\n@DoNotStrip\nclass HybridProbe : HybridProbeSpec\(\) \{/m)
        assert.match(kotlin, /"Unsupported: Probe\.example is not implemented"/)
        const swift = readFileSync(join(native, 'ios', 'Probe', 'HybridProbe.swift'), 'utf8')
        assert.match(swift, /class HybridProbe: HybridProbeSpec \{/)
        assert.match(swift, /"Unsupported: Probe\.example is not implemented"/)

        const index = readFileSync(join(native, 'src', 'index.ts'), 'utf8')
        assert.match(index, /^import \{ NitroModules \} from 'react-native-nitro-modules'$/m)
        assert.match(index, /^import type \{ Probe \} from '\.\/specs\/Probe\.nitro\.ts'$/m)
        assert.match(index, /^export type \{ Probe \}$/m)
        assert.match(index, /^export function getProbe\(\): Probe \{$/m)
        assert.doesNotMatch(index, /^export \{\}$/m)

        const client = JSON.parse(readFileSync(join(repo, 'client', 'package.json'), 'utf8'))
        assert.deepEqual(client.exports['./probe'], {
            'react-native': './src/probe.native.ts',
            default: './src/probe.ts',
        })
        assert.match(readFileSync(join(repo, 'client', 'src', 'probe.native.ts'), 'utf8'), /from '@ferrobase\/native'/)
        for (const path of added.filter((p) => !p.startsWith('native/nitrogen/'))) {
            assert.doesNotMatch(readFileSync(join(repo, path), 'utf8'), /\{\{\w+\}\}/, `${path} has no placeholder left`)
        }
    })

    test('the cache variable of a getter is not a JS reserved word', () => {
        generate('Delete')
        const index = readFileSync(join(native, 'src', 'index.ts'), 'utf8')
        assert.match(index, /^let cachedDelete: Delete \| undefined$/m)
        assert.match(index, /^ {4}cachedDelete \?\?= NitroModules\.createHybridObject<Delete>\('Delete'\)$/m)
        assert.match(index, /^ {4}return cachedDelete$/m)
        assert.doesNotMatch(index, /\bdelete\b/)
    })

    test('a second module keeps the first and gets its own getter', () => {
        generate('Probe')
        generate('FerrobaseDownload')
        assert.deepEqual(runs[1].specs, ['FerrobaseDownload.nitro.ts', 'Probe.nitro.ts'])
        assert.deepEqual(Object.keys(JSON.parse(readFileSync(join(native, 'nitro.json'), 'utf8')).autolinking), [
            'Probe',
            'FerrobaseDownload',
        ])
        const index = readFileSync(join(native, 'src', 'index.ts'), 'utf8')
        assert.equal(index.match(/from 'react-native-nitro-modules'/g).length, 1)
        assert.match(index, /export function getProbe\(\)/)
        assert.match(index, /export function getFerrobaseDownload\(\)/)
        assert.ok(existsSync(join(repo, 'client', 'src', 'ferrobase-download.native.ts')))
        assert.deepEqual(readdirSync(join(native, 'nitrogen', 'generated', 'shared', 'c++')).sort(), [
            'HybridFerrobaseDownloadSpec.hpp',
            'HybridProbeSpec.hpp',
        ])
    })

    for (const name of ['probe', 'P', 'Pro-be', 'Pröbe', '1Probe', `P${'a'.repeat(40)}`, '']) {
        test(`refuses the name ${JSON.stringify(name)} and writes nothing`, () => {
            const before = snapshot(repo)
            assert.throws(() => generate(name), /PascalCase ASCII, 2-40 characters/)
            assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
            assert.equal(runs.length, 0)
        })
    }

    for (const name of ['Promise', 'HybridThing', 'NitroModules']) {
        test(`refuses the reserved name ${name}`, () => {
            assert.throws(() => generate(name), new RegExp(`${name} is a reserved name`))
            assert.equal(runs.length, 0)
        })
    }

    test('refuses a module that exists and writes nothing', () => {
        generate('Probe')
        const before = snapshot(repo)
        assert.throws(() => generate('Probe'), /Probe exists: .*Probe\.nitro\.ts/)
        assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
        assert.equal(runs.length, 1)
    })

    test('refuses a name whose client file exists', () => {
        assert.throws(() => generate('Index'), /Index exists: .*client\/src\/index\.ts/)
    })

    test('refuses when the Nitro version rule fails, before nitrogen and with no write', () => {
        const before = snapshot(repo)
        const seen = []
        const check = (args) => {
            seen.push(args)
            return ['native/package.json: peerDependencies react-native-nitro-modules 0.36.0']
        }
        assert.throws(() => generate('Probe', { check }), /the Nitro version rule fails[\s\S]*0\.36\.0/)
        assert.deepEqual(seen, [{ nativeDir: native, appDir: join(repo, 'e2e-native', 'fixture') }])
        assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
        assert.equal(runs.length, 0)
    })

    test('the default check asks for an install when the app has no node_modules', () => {
        const app = join(root, 'app')
        mkdirSync(app)
        assert.throws(
            () => generate('Probe', { check: undefined, appDir: app }),
            new RegExp(`${app}/node_modules does not exist.*pnpm install --frozen-lockfile`)
        )
        assert.equal(runs.length, 0)
    })

    test('writes nothing when nitrogen fails', () => {
        const before = snapshot(repo)
        const failing = () => {
            throw new Error('nitrogen exit 1')
        }
        assert.throws(() => generate('Probe', { runNitrogen: failing }), /nitrogen exit 1/)
        assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
    })
})

describe('new-module --check', () => {
    test('passes when the committed output is the same as a fresh run', () => {
        generate('Probe')
        assert.deepEqual(checkGenerated({ repoDir: repo, runNitrogen: fakeNitrogen }), [])
    })

    test('passes with no module and no generated directory', () => {
        assert.deepEqual(checkGenerated({ repoDir: repo, runNitrogen: fakeNitrogen }), [])
    })

    test('names each changed, missing and extra file', () => {
        generate('Probe')
        const generated = join(native, 'nitrogen', 'generated')
        write(join(generated, 'shared', 'c++', 'HybridProbeSpec.hpp'), 'edited by hand\n')
        rmSync(join(generated, '.gitattributes'))
        write(join(generated, 'ios', 'Old.swift'), 'old\n')
        assert.deepEqual(checkGenerated({ repoDir: repo, runNitrogen: fakeNitrogen }), [
            `${generated}/.gitattributes: missing (nitrogen writes it)`,
            `${generated}/ios/Old.swift: extra (nitrogen does not write it)`,
            `${generated}/shared/c++/HybridProbeSpec.hpp: differs from the nitrogen output`,
        ])
    })
})

describe('new-module --regenerate', () => {
    test('writes nitrogen/generated again from the edited specs, and changes no other file', () => {
        generate('Probe')
        const spec = join(native, 'src', 'specs', 'Probe.nitro.ts')
        write(spec, `${readFileSync(spec, 'utf8')}// edited\n`)
        write(join(native, 'nitrogen', 'generated', 'ios', 'Old.swift'), 'old\n')
        const before = snapshot(repo)
        regenerate({ repoDir: repo, check: passing, runNitrogen: fakeNitrogen })
        assert.deepEqual(changes(before, snapshot(repo)), {
            added: [],
            changed: ['native/nitrogen/generated/shared/c++/HybridProbeSpec.hpp'],
            removed: ['native/nitrogen/generated/ios/Old.swift'],
        })
        assert.equal(readFileSync(join(native, 'nitrogen', 'generated', 'shared', 'c++', 'HybridProbeSpec.hpp'), 'utf8'), readFileSync(spec, 'utf8'))
        assert.deepEqual(checkGenerated({ repoDir: repo, runNitrogen: fakeNitrogen }), [])
    })

    test('refuses when the Nitro version rule fails, with no write', () => {
        generate('Probe')
        const before = snapshot(repo)
        const check = () => ['native/package.json: peerDependencies react-native-nitro-modules 0.36.0']
        assert.throws(() => regenerate({ repoDir: repo, check, runNitrogen: fakeNitrogen }), /the Nitro version rule fails/)
        assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
        assert.equal(runs.length, 1)
    })

    test('writes nothing when nitrogen fails', () => {
        generate('Probe')
        const before = snapshot(repo)
        const failing = () => {
            throw new Error('nitrogen exit 1')
        }
        assert.throws(() => regenerate({ repoDir: repo, check: passing, runNitrogen: failing }), /nitrogen exit 1/)
        assert.deepEqual(changes(before, snapshot(repo)), { added: [], changed: [], removed: [] })
    })
})

describe('pnpm run in native/', () => {
    test('does not install the peers first', () => {
        const config = readFileSync(join(NATIVE, 'pnpm-workspace.yaml'), 'utf8')
        assert.match(config, /^verifyDepsBeforeRun: false$/m)
    })
})

describe('parseArgs', () => {
    test('reads a name, --package, --app and --check', () => {
        assert.deepEqual(parseArgs(['Probe']), { name: 'Probe' })
        assert.deepEqual(parseArgs(['Probe', '--package', 'native-x', '--app', 'app']), {
            name: 'Probe',
            package: 'native-x',
            app: 'app',
        })
        assert.deepEqual(parseArgs(['--check']), { check: true })
        assert.deepEqual(parseArgs(['--check', '--package', 'native-x']), { check: true, package: 'native-x' })
        assert.deepEqual(parseArgs(['--regenerate']), { regenerate: true })
        assert.deepEqual(parseArgs(['--regenerate', '--package', 'native-x', '--app', 'app']), {
            regenerate: true,
            package: 'native-x',
            app: 'app',
        })
    })

    test('refuses bad usage', () => {
        for (const argv of [
            [],
            ['Probe', 'Other'],
            ['--check', 'Probe'],
            ['Probe', '--package'],
            ['Probe', '--x', 'y'],
            ['--regenerate', 'Probe'],
            ['--regenerate', '--check'],
        ]) {
            assert.equal(parseArgs(argv), undefined, JSON.stringify(argv))
        }
    })
})
