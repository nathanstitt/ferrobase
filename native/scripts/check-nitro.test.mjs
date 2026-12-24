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
const NITRO = 'react-native-nitro-modules'
const V = '0.37.1'
const PEERS = '(react-native@0.88.0(@babel/core@7.29.21)(react@19.3.0))(react@19.3.0)'

let root
// Directories that a test made unreadable. afterEach gives them back their mode, so that rmSync can remove them.
let locked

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
        `      ${NITRO}:`,
        `        specifier: ${modules}`,
        `        version: ${modules}${PEERS}`,
        '',
        'packages:',
        '',
        `  nitrogen@${nitrogen}:`,
        '    resolution: {integrity: sha512-a}',
        '',
        `  ${NITRO}@${modules}:`,
        '    resolution: {integrity: sha512-b}',
        '',
        'snapshots:',
        '',
        `  nitrogen@${nitrogen}${PEERS}:`,
        '    dependencies:',
        `      ${NITRO}: ${modules}${PEERS}`,
        '',
        `  ${NITRO}@${modules}${PEERS}: {}`,
        '',
    ].join('\n')
}

function nitroPackage(dir, version = V) {
    writeJson(join(dir, 'package.json'), { name: NITRO, version })
}

function lock(dir) {
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    locked.push(dir)
    chmodSync(dir, 0o000)
}

// A tree with one native package and one hoisted app, all at the same Nitro version.
function makeTree() {
    // native/ is in a repository directory that is no ancestor of the app.
    const native = join(root, 'repo', 'native')
    const app = join(root, 'app')
    writeJson(join(native, 'package.json'), {
        name: '@ferrobase/native',
        peerDependencies: { 'react-native': '0.88.0', [NITRO]: V },
    })
    writeJson(join(native, 'codegen', 'package.json'), {
        devDependencies: { nitrogen: V, [NITRO]: V },
    })
    write(join(native, 'codegen', 'pnpm-lock.yaml'), lockText())
    // The installed codegen copy is allowed: it is a sibling of src/, never an ancestor of a bundled file.
    nitroPackage(join(native, 'codegen', 'node_modules', NITRO))
    writeJson(join(app, 'package.json'), { name: 'app', dependencies: { one: '2.24.0' } })
    writeJson(join(app, 'node_modules', 'one', 'package.json'), {
        name: 'one',
        version: '2.24.0',
        dependencies: { [NITRO]: V },
    })
    nitroPackage(join(app, 'node_modules', NITRO))
    return { native, app, appCopy: join(app, 'node_modules', NITRO) }
}

function problems(tree) {
    return checkNitro({ nativeDir: tree.native, appDir: tree.app })
}

// The exact lines of a version mismatch, in the order of the check. `changed` gives the versions that differ.
function versionLines(tree, changed) {
    const v = (key) => changed[key] ?? V
    const nativeManifest = join(tree.native, 'package.json')
    const codegen = join(tree.native, 'codegen', 'package.json')
    const lockfile = join(tree.native, 'codegen', 'pnpm-lock.yaml')
    const one = join(tree.app, 'node_modules', 'one', 'package.json')
    const installed = join(tree.appCopy, 'package.json')
    return [
        'The Nitro versions are not all the same:',
        `  ${nativeManifest}: peerDependencies ${NITRO} ${v('peer')}`,
        `  ${codegen}: devDependencies nitrogen ${v('codegenNitrogen')}`,
        `  ${codegen}: devDependencies ${NITRO} ${v('codegenNitro')}`,
        `  ${lockfile}: packages nitrogen ${v('lockNitrogen')}`,
        `  ${lockfile}: packages ${NITRO} ${v('lockNitro')}`,
        `  ${lockfile}: snapshots nitrogen ${v('lockNitrogen')}`,
        `  ${lockfile}: snapshots ${NITRO} ${v('lockNitro')}`,
        `  ${lockfile}: importer nitrogen ${v('lockNitrogen')}`,
        `  ${lockfile}: importer ${NITRO} ${v('lockNitro')}`,
        `  ${one}: dependencies ${NITRO} ${v('one')}`,
        `  ${installed}: ${NITRO} version ${v('installed')}`,
    ]
}

// The exact lines for the copies of the app tree: each copy once, sorted.
function copyLines(...copies) {
    return [
        `The app tree has ${copies.length} copies of ${NITRO}. It must have one:`,
        ...copies.sort().map((copy) => `  ${copy}`),
    ]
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
    locked = []
})

afterEach(() => {
    for (const dir of locked) {
        chmodSync(dir, 0o700)
    }
    rmSync(root, { recursive: true, force: true })
})

describe('checkNitro', () => {
    test('equal versions pass', () => {
        assert.deepEqual(problems(makeTree()), [])
    })

    test('a different peer of native/package.json fails and names the file', () => {
        const tree = makeTree()
        setJson(join(tree.native, 'package.json'), (p) => {
            p.peerDependencies[NITRO] = '0.37.2'
        })
        assert.deepEqual(problems(tree), versionLines(tree, { peer: '0.37.2' }))
    })

    test('a range in place of an exact peer fails', () => {
        const tree = makeTree()
        setJson(join(tree.native, 'package.json'), (p) => {
            p.peerDependencies[NITRO] = `^${V}`
        })
        assert.deepEqual(problems(tree), versionLines(tree, { peer: `^${V}` }))
    })

    test('a different nitrogen of codegen/package.json fails and names the file', () => {
        const tree = makeTree()
        setJson(join(tree.native, 'codegen', 'package.json'), (p) => {
            p.devDependencies.nitrogen = '0.38.0'
        })
        assert.deepEqual(problems(tree), versionLines(tree, { codegenNitrogen: '0.38.0' }))
    })

    test('a different Nitro of codegen/package.json fails and names the file', () => {
        const tree = makeTree()
        setJson(join(tree.native, 'codegen', 'package.json'), (p) => {
            p.devDependencies[NITRO] = '0.38.0'
        })
        assert.deepEqual(problems(tree), versionLines(tree, { codegenNitro: '0.38.0' }))
    })

    test('a different nitrogen of the lockfile fails and names the file', () => {
        const tree = makeTree()
        write(join(tree.native, 'codegen', 'pnpm-lock.yaml'), lockText({ nitrogen: '0.36.0' }))
        assert.deepEqual(problems(tree), versionLines(tree, { lockNitrogen: '0.36.0' }))
    })

    test('a different Nitro of the lockfile fails and names the file', () => {
        const tree = makeTree()
        write(join(tree.native, 'codegen', 'pnpm-lock.yaml'), lockText({ modules: '0.36.0' }))
        assert.deepEqual(problems(tree), versionLines(tree, { lockNitro: '0.36.0' }))
    })

    test("a different dependency of One's package.json fails and names the file", () => {
        const tree = makeTree()
        setJson(join(tree.app, 'node_modules', 'one', 'package.json'), (p) => {
            p.dependencies[NITRO] = '0.38.1'
        })
        assert.deepEqual(problems(tree), versionLines(tree, { one: '0.38.1' }))
    })

    test('a different installed copy fails and names the file', () => {
        const tree = makeTree()
        nitroPackage(tree.appCopy, '0.38.1')
        assert.deepEqual(problems(tree), versionLines(tree, { installed: '0.38.1' }))
    })

    test('an app without One fails', () => {
        const tree = makeTree()
        rmSync(join(tree.app, 'node_modules', 'one'), { recursive: true })
        assert.deepEqual(problems(tree), [
            `${tree.app}: no installed package "one" (node_modules/one) in the app or above it`,
        ])
    })

    test('an app without an installed Nitro fails', () => {
        const tree = makeTree()
        rmSync(tree.appCopy, { recursive: true })
        assert.deepEqual(problems(tree), [
            `${join(tree.app, 'node_modules', 'one')}: no installed package "${NITRO}" from One upward`,
        ])
    })

    test('two installed copies fail and name both', () => {
        const tree = makeTree()
        const nested = join(tree.app, 'node_modules', 'some-lib', 'node_modules', NITRO)
        nitroPackage(nested)
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, nested))
    })

    test('a second copy under a scoped package fails', () => {
        const tree = makeTree()
        const nested = join(tree.app, 'node_modules', '@acme', 'lib', 'node_modules', NITRO)
        nitroPackage(nested)
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, nested))
    })

    test('a second copy in the pnpm store fails', () => {
        const tree = makeTree()
        const stored = join(tree.app, 'node_modules', '.pnpm', `${NITRO}@0.38.1`, 'node_modules', NITRO)
        nitroPackage(stored, '0.38.1')
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, stored))
    })

    test('links in the pnpm store to the one copy pass', () => {
        const tree = makeTree()
        const modules = join(tree.app, 'node_modules')
        const real = join(modules, '.pnpm', `${NITRO}@${V}`, 'node_modules', NITRO)
        rmSync(tree.appCopy, { recursive: true })
        nitroPackage(real)
        symlinkSync(real, tree.appCopy)
        const oneLinks = join(modules, '.pnpm', 'one@2.24.0', 'node_modules')
        mkdirSync(oneLinks, { recursive: true, mode: 0o700 })
        symlinkSync(real, join(oneLinks, NITRO))
        assert.deepEqual(problems(tree), [])
    })

    test('a copy in a node_modules of an ancestor of the app counts', () => {
        const tree = makeTree()
        const upper = join(root, 'node_modules', NITRO)
        nitroPackage(upper)
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, upper))
    })

    test('a link to a package outside the app with a nested copy fails and names the copy', () => {
        const tree = makeTree()
        const target = join(root, 'client')
        writeJson(join(target, 'package.json'), { name: '@ferrobase/client' })
        const nested = join(target, 'node_modules', NITRO)
        nitroPackage(nested)
        mkdirSync(join(tree.app, 'node_modules', '@ferrobase'), { mode: 0o700 })
        symlinkSync(target, join(tree.app, 'node_modules', '@ferrobase', 'client'))
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, nested))
    })

    test('a link to a workspace member counts a copy in the node_modules of an ancestor of the member', () => {
        const tree = makeTree()
        const member = join(root, 'ws', 'packages', 'lib')
        writeJson(join(member, 'package.json'), { name: 'lib' })
        const upper = join(root, 'ws', 'node_modules', NITRO)
        nitroPackage(upper)
        symlinkSync(member, join(tree.app, 'node_modules', 'lib'))
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, upper))
    })

    test('a copy in the node_modules of an ancestor of native/ counts', () => {
        const tree = makeTree()
        const upper = join(dirname(tree.native), 'node_modules', NITRO)
        nitroPackage(upper)
        assert.deepEqual(problems(tree), copyLines(tree.appCopy, upper))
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

    test('a package directory that cannot be read fails and names the path', () => {
        const tree = makeTree()
        const pkg = join(tree.app, 'node_modules', 'locked')
        lock(pkg)
        assert.deepEqual(problems(tree), [`${join(pkg, 'node_modules')}: cannot read (EACCES)`])
    })

    test('a link whose target is behind a directory that cannot be read fails and names the link', () => {
        const tree = makeTree()
        const hidden = join(root, 'hidden')
        writeJson(join(hidden, 'pkg', 'package.json'), { name: 'pkg' })
        const link = join(tree.app, 'node_modules', 'pkg')
        symlinkSync(join(hidden, 'pkg'), link)
        lock(hidden)
        assert.deepEqual(problems(tree), [`${link}: cannot read (EACCES)`])
    })

    test('a directory under native/ that cannot be read fails and names the path', () => {
        const tree = makeTree()
        const dir = join(tree.native, 'android', 'locked')
        lock(dir)
        assert.deepEqual(problems(tree), [`${dir}: cannot read (EACCES)`])
    })

    test('a copy under native/ outside codegen/ fails', () => {
        const tree = makeTree()
        const stray = join(tree.native, 'android', 'node_modules', NITRO)
        nitroPackage(stray)
        assert.deepEqual(problems(tree), [`${stray}: a copy of ${NITRO} under native/ outside codegen/`])
    })

    test('native/node_modules fails', () => {
        const tree = makeTree()
        const modules = join(tree.native, 'node_modules')
        mkdirSync(modules, { mode: 0o700 })
        assert.deepEqual(problems(tree), [`${modules}: remove it. The Nitro tools and types are in codegen/ only`])
    })
})

describe('check-nitro CLI', () => {
    function run(...args) {
        return spawnSync(process.execPath, [SCRIPT, ...args], { encoding: 'utf8' })
    }

    function failure(lines) {
        return `check-nitro: the Nitro version rule fails.\n${lines.join('\n')}\n`
    }

    test('equal versions exit 0 and print nothing', () => {
        const tree = makeTree()
        const result = run('--app', tree.app, '--native', tree.native)
        assert.deepEqual([result.status, result.stdout, result.stderr], [0, '', ''])
    })

    test('a mismatch exits 1 and names the file and the version', () => {
        const tree = makeTree()
        setJson(join(tree.app, 'node_modules', 'one', 'package.json'), (p) => {
            p.dependencies[NITRO] = '0.38.1'
        })
        const result = run('--app', tree.app, '--native', tree.native)
        assert.deepEqual(
            [result.status, result.stdout, result.stderr],
            [1, '', failure(versionLines(tree, { one: '0.38.1' }))]
        )
    })

    test('a directory that cannot be read exits 1 and names the path', () => {
        const tree = makeTree()
        const pkg = join(tree.app, 'node_modules', 'locked')
        lock(pkg)
        const result = run('--app', tree.app, '--native', tree.native)
        assert.deepEqual(
            [result.status, result.stdout, result.stderr],
            [1, '', failure([`${join(pkg, 'node_modules')}: cannot read (EACCES)`])]
        )
    })

    test('no --app exits 2', () => {
        assert.equal(run().status, 2)
    })
})
