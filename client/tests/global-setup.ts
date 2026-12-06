import { execFileSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'

const repo = resolve(import.meta.dirname, '../..')
const example = join(repo, 'example')
const binary = join(repo, 'target/release/ferrobase')
// vite.config.ts is for One's own tools; Ferrobase never reads it, and each build of an app that has it gives the
// warning `vite_config_ignored`. Each server that a test starts builds the copy, so with the file in the copy the log
// gets one such warning for each server start.
const LEFT_OUT = new Set(['node_modules', 'dist', 'vite.config.ts'])

// The tests serve a copy of the working tree's example app, made once for the run, so that a build
// never writes into example/. Its dependencies are linked, not copied. The copy is removed at the end.
//
// The copy gets four more packages, so that the example stays small: `kinds`
// (tests/fixtures/kinds/schema.ts), with a field of every type, `expand` (tests/fixtures/expand/schema.ts),
// with links for the expand tests, `rules` (tests/fixtures/rules/schema.ts), with each rule form, and `keyprop`
// (tests/fixtures/keyprop/schema.ts), with links and a read rule for the property test of key subscriptions. Their
// migrations are generated here by the binary, as an app developer would make them.
export default function setup(): () => void {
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
    return () => rmSync(copyRoot, { recursive: true, force: true })
}
