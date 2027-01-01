import { execFileSync } from 'node:child_process'
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { nodeVersionProblem } from './node-version.ts'

const repo = resolve(import.meta.dirname, '../..')
const example = join(repo, 'example')
// `CARGO_TARGET_DIR` moves the build directory off the worktree.
const targetDir = process.env.CARGO_TARGET_DIR ?? join(repo, 'target')
const binary = join(targetDir, 'release/ferrobase')
// The server of the auth tests (tests/auth-server.ts): the binary with the test clock (plan Task 16).
const testBinary = join(targetDir, 'release/ferrobase-test')
// vite.config.ts is for One's own tools; Ferrobase never reads it, and each build of an app that has it gives the
// warning `vite_config_ignored`. Each server that a test starts builds the copy, so with the file in the copy the log
// gets one such warning for each server start.
// The example's own seeds (of `notes`, `drive`, `calendar` and `contacts`) are left out too: with one, each test server would make
// or restore a seed snapshot, and the copy would have the seeded users, notes and items, which the client suites do not expect.
/**
 * The limit of the check load of the server code in the build of the test setup (`--runtime-load-limit-ms`): one minute,
 * a test value. The production default (5 s) does not change.
 */
const BUILD_LOAD_LIMIT_MS = 60_000
const LEFT_OUT = new Set([
    'node_modules',
    'dist',
    'vite.config.ts',
    'packages/notes/seed.ts',
    'packages/drive/seed.ts',
    'packages/calendar/seed.ts',
    'packages/contacts/seed.ts',
])

/** The copy of the example app and its built web app, below a directory of its own that `remove` removes. */
export interface ExampleCopy {
    app: string
    web: string
    remove: () => void
}

// The tests serve a copy of the working tree's example app, made once for the run, so that a build
// never writes into example/. Its dependencies are linked, not copied. The copy is removed at the end.
export default function setup(): () => void {
    const problem = nodeVersionProblem(process.versions.node)
    if (problem !== null) throw new Error(problem)
    for (const required of [binary, testBinary]) {
        if (!existsSync(required)) {
            throw new Error(
                `${required} is missing: run cargo build --release -p ferrobase && cargo build --release -p ferrobase --features test-support --bin ferrobase-test`
            )
        }
    }
    // The ruling after Task 20 of 1c: no server and no CLI of a test uses the real home. Each test file runs in a process
    // that inherits this environment, and each server and CLI that it starts inherits it from there. In /tmp: a short
    // path, so that the control socket of a long data path fits below it.
    const home = mkdtempSync('/tmp/fbhome')
    mkdirSync(join(home, 'run'), { mode: 0o700 })
    process.env.HOME = home
    process.env.XDG_RUNTIME_DIR = join(home, 'run')
    const copy = makeCopy(binary, tmpdir())
    process.env.FERROBASE_TEST_APP = copy.app
    process.env.FERROBASE_TEST_WEB = copy.web
    return () => {
        copy.remove()
        rmSync(home, { recursive: true, force: true })
    }
}

// The copy, below a new directory in `root`, made with the binary `ferrobase`.
//
// The copy gets five more packages, so that the example stays small: `kinds`
// (tests/fixtures/kinds/schema.ts), with a field of every type, `expand` (tests/fixtures/expand/schema.ts),
// with links for the expand tests, `rules` (tests/fixtures/rules/schema.ts), with each rule form, `keyprop`
// (tests/fixtures/keyprop/schema.ts), with links and a read rule for the property test of key subscriptions, and
// `drain` (tests/fixtures/drain/schema.ts), with a relation that the server drains at a delete. Their
// migrations are generated here by the binary, as an app developer would make them.
export function makeCopy(ferrobase: string, root: string): ExampleCopy {
    const copyRoot = mkdtempSync(join(root, 'ferrobase-example-'))
    const remove = () => rmSync(copyRoot, { recursive: true, force: true })
    try {
        return fill(ferrobase, copyRoot, remove)
    } catch (error) {
        // A failed setup returns no teardown: the copy goes here.
        remove()
        throw error
    }
}

function fill(ferrobase: string, copyRoot: string, remove: () => void): ExampleCopy {
    const app = join(copyRoot, 'example')
    cpSync(example, app, { recursive: true, filter: (source) => !LEFT_OUT.has(relative(example, source)) })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    for (const name of ['kinds', 'rules', 'expand', 'keyprop', 'drain']) {
        const target = join(app, 'packages', name)
        mkdirSync(target)
        cpSync(join(import.meta.dirname, 'fixtures', name, 'schema.ts'), join(target, 'schema.ts'))
        // A package is a directory with a manifest (no import, so the copy needs nothing of node_modules for it).
        writeFileSync(
            join(target, 'manifest.ts'),
            `export default { name: '${name}', version: '1.0.0', description: 'Test package ${name}', peerVersions: { ferrobase: '*' } }\n`
        )
        execFileSync(ferrobase, ['migrate', 'generate', '--app', app, '--package', name, '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    }
    // The function of the call tests: `notes.add` in `server/rpc.ts` of the notes package, which its server code imports.
    // (`ferrobase types` below writes the stub `ferrobase-rpc.ts` for it.)
    const notesServer = join(app, 'packages/notes/server')
    cpSync(join(import.meta.dirname, 'fixtures/rpc/rpc.ts'), join(notesServer, 'rpc.ts'))
    appendFileSync(join(notesServer, 'index.ts'), "\nimport './rpc'\n")
    // The channel of the channel tests: `notes.feed` in `server/channels.ts` of the notes package.
    cpSync(join(import.meta.dirname, 'fixtures/channels/channels.ts'), join(notesServer, 'channels.ts'))
    appendFileSync(join(notesServer, 'index.ts'), "\nimport './channels'\n")
    // The new packages change the generated types that the example's server code imports: `build` writes nothing in
    // the app and refuses a stale `server/ferrobase-fields.ts`, so the copy gets them first, as an app developer would.
    execFileSync(ferrobase, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    // The web app is built once for the run: each test server serves this directory (`serve --prebuilt`) and builds
    // only its schemas and server code at a start.
    const web = join(copyRoot, 'web')
    // The check load of the server code gets the test limit (`BUILD_LOAD_LIMIT_MS`), not the 5 s default: on a machine
    // that other builds load, the load can take longer, and the result of a test must not depend on that.
    execFileSync(ferrobase, ['build', '--app', app, '--out', web, '--runtime-load-limit-ms', String(BUILD_LOAD_LIMIT_MS)], {
        stdio: ['ignore', 'ignore', 'inherit'],
    })
    return { app, web, remove }
}
