import { execFileSync } from 'node:child_process'
import { cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { nodeVersionProblem } from './node-version.ts'

const repo = resolve(import.meta.dirname, '../..')
const example = join(repo, 'example')
const binary = join(repo, 'target/release/ferrobase')
// The server of the auth tests (tests/auth-server.ts): the binary with the test clock (plan Task 16).
const testBinary = join(repo, 'target/release/ferrobase-test')
const LEFT_OUT = new Set(['node_modules', 'dist'])

// The tests serve a copy of the working tree's example app, made once for the run, so that a build
// never writes into example/. Its dependencies are linked, not copied. The copy is removed at the end.
//
// The copy gets four more packages, so that the example stays small: `kinds`
// (tests/fixtures/kinds/schema.ts), with a field of every type, `expand` (tests/fixtures/expand/schema.ts),
// with links for the expand tests, `rules` (tests/fixtures/rules/schema.ts), with each rule form, and `keyprop`
// (tests/fixtures/keyprop/schema.ts), with links and a read rule for the property test of key subscriptions. Their
// migrations are generated here by the binary, as an app developer would make them.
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
    // The ruling after Task 20: no server and no CLI of a test uses the real home. Each test file runs in a process
    // that inherits this environment, and each server and CLI that it starts inherits it from there. In /tmp: a short
    // path, so that the control socket of a long data path fits below it.
    const home = mkdtempSync('/tmp/fbhome')
    mkdirSync(join(home, 'run'), { mode: 0o700 })
    process.env.HOME = home
    process.env.XDG_RUNTIME_DIR = join(home, 'run')
    const copyRoot = mkdtempSync(join(tmpdir(), 'ferrobase-example-'))
    const app = join(copyRoot, 'example')
    cpSync(example, app, { recursive: true, filter: (source) => !LEFT_OUT.has(relative(example, source)) })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    for (const name of ['kinds', 'rules', 'expand', 'keyprop']) {
        const target = join(app, 'packages', name)
        mkdirSync(target)
        cpSync(join(import.meta.dirname, 'fixtures', name, 'schema.ts'), join(target, 'schema.ts'))
        execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', name, '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    }
    process.env.FERROBASE_TEST_APP = app
    return () => {
        rmSync(copyRoot, { recursive: true, force: true })
        rmSync(home, { recursive: true, force: true })
    }
}
