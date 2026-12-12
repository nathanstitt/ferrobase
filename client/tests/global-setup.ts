import { execFileSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { nodeVersionProblem } from './node-version.ts'

const repo = resolve(import.meta.dirname, '../..')
const example = join(repo, 'example')
const binary = join(repo, 'target/release/ferrobase')
// vite.config.ts is for One's own tools; Ferrobase never reads it, and each build of an app that has it gives the
// warning `vite_config_ignored`. Each server that a test starts builds the copy, so with the file in the copy the log
// gets one such warning for each server start.
const LEFT_OUT = new Set(['node_modules', 'dist', 'vite.config.ts'])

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
    const copy = makeCopy(binary, tmpdir())
    process.env.FERROBASE_TEST_APP = copy.app
    process.env.FERROBASE_TEST_WEB = copy.web
    return copy.remove
}

// The copy, below a new directory in `root`, made with the binary `ferrobase`.
//
// The copy gets four more packages, so that the example stays small: `kinds`
// (tests/fixtures/kinds/schema.ts), with a field of every type, `expand` (tests/fixtures/expand/schema.ts),
// with links for the expand tests, `rules` (tests/fixtures/rules/schema.ts), with each rule form, and `keyprop`
// (tests/fixtures/keyprop/schema.ts), with links and a read rule for the property test of key subscriptions. Their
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
    for (const name of ['kinds', 'rules', 'expand', 'keyprop']) {
        const target = join(app, 'packages', name)
        mkdirSync(target)
        cpSync(join(import.meta.dirname, 'fixtures', name, 'schema.ts'), join(target, 'schema.ts'))
        execFileSync(ferrobase, ['migrate', 'generate', '--app', app, '--package', name, '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    }
    // The new packages change the generated types that the example's server code imports: `build` writes nothing in
    // the app and refuses a stale `server/ferrobase-fields.ts`, so the copy gets them first, as an app developer would.
    execFileSync(ferrobase, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    // The web app is built once for the run: each test server serves this directory (`serve --prebuilt`) and builds
    // only its schemas and server code at a start.
    const web = join(copyRoot, 'web')
    execFileSync(ferrobase, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
    return { app, web, remove }
}
