import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
    chmodSync,
    mkdirSync,
    mkdtempSync,
    readFileSync,
    realpathSync,
    rmSync,
    statSync,
    symlinkSync,
    writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterEach, beforeEach, describe, test } from 'node:test'
import { fileURLToPath } from 'node:url'

import { checkNitro } from './check-nitro.mjs'

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'check-nitro.mjs')
const V = '0.37.1'
const PEERS = '(react-native@0.88.0(@babel/core@7.29.21)(react@19.3.0))(react@19.3.0)'

let root

function write(path, text) {
    mkdirSync(dirname(path), { recursive: true, mode: 0o700 })
    writeFileSync(path, text, { mode: 0o600 })
}

function writeJson(path, value) {
    write(path, `${JSON.stringify(value, null, 4)}\n`)
}

function lockText({ nitrogen = V, modules = V } = {}) {
    return [
        "lockfileVersion: '9.0'",
        '',
        'importers:',
        '',
        '  .:',
        '    devDependencies:',
        '      nitrogen:',
        `        specifier: ${nitrogen}`,
        `        version: ${nitrogen}${PEERS}`,
        '      react-native-nitro-modules:',
        `        specifier: ${modules}`,
        `        version: ${modules}${PEERS}`,
        '',
        'packages:',
        '',
        `  nitrogen@${nitrogen}:`,
        '    resolution: {integrity: sha512-a}',
        '',
        `  react-native-nitro-modules@${modules}:`,
        '    resolution: {integrity: sha512-b}',
        '',
        'snapshots:',
        '',
        `  nitrogen@${nitrogen}${PEERS}:`,
        '    dependencies:',
        `      react-native-nitro-modules: ${modules}${PEERS}`,
        '',
        `  react-native-nitro-modules@${modules}${PEERS}: {}`,
        '',
    ].join('\n')
}

function nitroPackage(dir, version = V) {
    writeJson(join(dir, 'package.json'), { name: 'react-native-nitro-modules', version })
}

// A tree with one native package and one hoisted app, all at the same Nitro version.
function makeTree() {
    // native/ is in a repository directory that is no ancestor of the app.
    const native = join(root, 'repo', 'native')
    const app = join(root, 'app')
    writeJson(join(native, 'package.json'), {
        name: '@ferrobase/native',
        peerDependencies: { 'react-native': '0.88.0', 'react-native-nitro-modules': V },
    })
    writeJson(join(native, 'codegen', 'package.json'), {
        devDependencies: { nitrogen: V, 'react-native-nitro-modules': V },
    })
    write(join(native, 'codegen', 'pnpm-lock.yaml'), lockText())
    // The installed codegen copy is allowed: it is a sibling of src/, never an ancestor of a bundled file.
    nitroPackage(join(native, 'codegen', 'node_modules', 'react-native-nitro-modules'))
    writeJson(join(app, 'package.json'), { name: 'app', dependencies: { one: '2.24.0' } })
    writeJson(join(app, 'node_modules', 'one', 'package.json'), {
        name: 'one',
        version: '2.24.0',
        dependencies: { 'react-native-nitro-modules': V },
    })
    nitroPackage(join(app, 'node_modules', 'react-native-nitro-modules'))
    return { native, app }
}

function problems(tree) {
    return checkNitro({ nativeDir: tree.native, appDir: tree.app })
}

function assertNames(list, ...parts) {
    const text = list.join('\n')
    for (const part of parts) {
        assert.ok(text.includes(part), `expected "${part}" in:\n${text}`)
    }
}

function setJson(path, change) {
    const value = JSON.parse(readFileSync(path, 'utf8'))
    change(value)
    writeJson(path, value)
}

beforeEach(() => {
    // The real path: the check names a copy that it finds through a link by the real path of the link target.
    root = realpathSync(mkdtempSync(join(tmpdir(), 'check-nitro-')))
    chmodSync(root, 0o700)
    assert.equal(statSync(root).mode & 0o777, 0o700)
})

afterEach(() => {
    rmSync(root, { recursive: true, force: true })
})

describe('checkNitro', () => {
    test('equal versions pass', () => {
        assert.deepEqual(problems(makeTree()), [])
    })

    test('a different peer of native/package.json fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.native, 'package.json')
        setJson(file, (p) => {
            p.peerDependencies['react-native-nitro-modules'] = '0.37.2'
        })
        assertNames(problems(tree), file, '0.37.2')
    })

    test('a range in place of an exact peer fails', () => {
        const tree = makeTree()
        const file = join(tree.native, 'package.json')
        setJson(file, (p) => {
            p.peerDependencies['react-native-nitro-modules'] = `^${V}`
        })
        assertNames(problems(tree), file, `^${V}`)
    })

    test('a different nitrogen of codegen/package.json fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.native, 'codegen', 'package.json')
        setJson(file, (p) => {
            p.devDependencies.nitrogen = '0.38.0'
        })
        assertNames(problems(tree), file, 'nitrogen', '0.38.0')
    })

    test('a different Nitro of codegen/package.json fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.native, 'codegen', 'package.json')
        setJson(file, (p) => {
            p.devDependencies['react-native-nitro-modules'] = '0.38.0'
        })
        assertNames(problems(tree), file, '0.38.0')
    })

    test('a different nitrogen of the lockfile fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.native, 'codegen', 'pnpm-lock.yaml')
        write(file, lockText({ nitrogen: '0.36.0' }))
        assertNames(problems(tree), file, 'nitrogen', '0.36.0')
    })

    test('a different Nitro of the lockfile fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.native, 'codegen', 'pnpm-lock.yaml')
        write(file, lockText({ modules: '0.36.0' }))
        assertNames(problems(tree), file, '0.36.0')
    })

    test("a different dependency of One's package.json fails and names the file", () => {
        const tree = makeTree()
        const file = join(tree.app, 'node_modules', 'one', 'package.json')
        setJson(file, (p) => {
            p.dependencies['react-native-nitro-modules'] = '0.38.1'
        })
        assertNames(problems(tree), file, '0.38.1')
    })

    test('a different installed copy fails and names the file', () => {
        const tree = makeTree()
        const file = join(tree.app, 'node_modules', 'react-native-nitro-modules', 'package.json')
        nitroPackage(dirname(file), '0.38.1')
        assertNames(problems(tree), file, '0.38.1')
    })

    test('an app without One fails', () => {
        const tree = makeTree()
        rmSync(join(tree.app, 'node_modules', 'one'), { recursive: true })
        assertNames(problems(tree), 'one')
    })

    test('an app without an installed Nitro fails', () => {
        const tree = makeTree()
        rmSync(join(tree.app, 'node_modules', 'react-native-nitro-modules'), { recursive: true })
        assert.notDeepEqual(problems(tree), [])
    })

    test('two installed copies fail and name both', () => {
        const tree = makeTree()
        const nested = join(tree.app, 'node_modules', 'some-lib', 'node_modules', 'react-native-nitro-modules')
        nitroPackage(nested)
        assertNames(problems(tree), nested, join(tree.app, 'node_modules', 'react-native-nitro-modules'))
    })

    test('a second copy under a scoped package fails', () => {
        const tree = makeTree()
        const nested = join(tree.app, 'node_modules', '@acme', 'lib', 'node_modules', 'react-native-nitro-modules')
        nitroPackage(nested)
        assertNames(problems(tree), nested)
    })

    test('a second copy in the pnpm store fails', () => {
        const tree = makeTree()
        const stored = join(
            tree.app,
            'node_modules',
            '.pnpm',
            'react-native-nitro-modules@0.38.1',
            'node_modules',
            'react-native-nitro-modules'
        )
        nitroPackage(stored, '0.38.1')
        assertNames(problems(tree), stored)
    })

    test('links in the pnpm store to the one copy pass', () => {
        const tree = makeTree()
        const modules = join(tree.app, 'node_modules')
        const real = join(modules, '.pnpm', `react-native-nitro-modules@${V}`, 'node_modules', 'react-native-nitro-modules')
        rmSync(join(modules, 'react-native-nitro-modules'), { recursive: true })
        nitroPackage(real)
        symlinkSync(real, join(modules, 'react-native-nitro-modules'))
        const oneLinks = join(modules, '.pnpm', 'one@2.24.0', 'node_modules')
        mkdirSync(oneLinks, { recursive: true, mode: 0o700 })
        symlinkSync(real, join(oneLinks, 'react-native-nitro-modules'))
        assert.deepEqual(problems(tree), [])
    })

    test('a copy in a node_modules of an ancestor of the app counts', () => {
        const tree = makeTree()
        const upper = join(root, 'node_modules', 'react-native-nitro-modules')
        nitroPackage(upper)
        assertNames(problems(tree), upper)
    })

    test('a link to a package outside the app with a nested copy fails and names the copy', () => {
        const tree = makeTree()
        const target = join(root, 'client')
        writeJson(join(target, 'package.json'), { name: '@ferrobase/client' })
        const nested = join(target, 'node_modules', 'react-native-nitro-modules')
        nitroPackage(nested)
        mkdirSync(join(tree.app, 'node_modules', '@ferrobase'), { mode: 0o700 })
        symlinkSync(target, join(tree.app, 'node_modules', '@ferrobase', 'client'))
        assertNames(problems(tree), nested)
    })

    test('a link to a workspace member counts a copy in the node_modules of an ancestor of the member', () => {
        const tree = makeTree()
        const member = join(root, 'ws', 'packages', 'lib')
        writeJson(join(member, 'package.json'), { name: 'lib' })
        const upper = join(root, 'ws', 'node_modules', 'react-native-nitro-modules')
        nitroPackage(upper)
        symlinkSync(member, join(tree.app, 'node_modules', 'lib'))
        assertNames(problems(tree), upper)
    })

    test('a copy in the node_modules of an ancestor of native/ counts', () => {
        const tree = makeTree()
        const upper = join(dirname(tree.native), 'node_modules', 'react-native-nitro-modules')
        nitroPackage(upper)
        assertNames(problems(tree), upper)
    })

    test('link cycles end', () => {
        const tree = makeTree()
        const a = join(root, 'cycle', 'a')
        writeJson(join(a, 'package.json'), { name: 'a' })
        mkdirSync(join(a, 'node_modules'), { mode: 0o700 })
        symlinkSync(a, join(a, 'node_modules', 'a'))
        symlinkSync(a, join(tree.app, 'node_modules', 'a'))
        symlinkSync(tree.app, join(tree.app, 'node_modules', 'app'))
        assert.deepEqual(problems(tree), [])
    })

    test('a copy under native/ outside codegen/ fails', () => {
        const tree = makeTree()
        const stray = join(tree.native, 'android', 'node_modules', 'react-native-nitro-modules')
        nitroPackage(stray)
        assertNames(problems(tree), stray)
    })

    test('native/node_modules fails', () => {
        const tree = makeTree()
        const modules = join(tree.native, 'node_modules')
        mkdirSync(modules, { mode: 0o700 })
        assertNames(problems(tree), modules)
    })
})

describe('check-nitro CLI', () => {
    function run(...args) {
        return spawnSync(process.execPath, [SCRIPT, ...args], { encoding: 'utf8' })
    }

    test('equal versions exit 0 and print nothing', () => {
        const tree = makeTree()
        const result = run('--app', tree.app, '--native', tree.native)
        assert.deepEqual([result.status, result.stdout, result.stderr], [0, '', ''])
    })

    test('a mismatch exits 1 and names the file and the version', () => {
        const tree = makeTree()
        const file = join(tree.app, 'node_modules', 'one', 'package.json')
        setJson(file, (p) => {
            p.dependencies['react-native-nitro-modules'] = '0.38.1'
        })
        const result = run('--app', tree.app, '--native', tree.native)
        assert.equal(result.status, 1)
        assertNames([result.stderr], file, '0.38.1')
    })

    test('no --app exits 2', () => {
        assert.equal(run().status, 2)
    })
})
