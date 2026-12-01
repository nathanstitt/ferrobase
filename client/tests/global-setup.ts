import { execFileSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'

const repo = resolve(import.meta.dirname, '../..')
const example = join(repo, 'example')
const binary = join(repo, 'target/release/ferrobase')
const LEFT_OUT = new Set(['node_modules', 'dist'])

// The tests serve a copy of the working tree's example app, made once for the run, so that a build
// never writes into example/. Its dependencies are linked, not copied. The copy is removed at the end.
//
// The copy gets one more package, `kinds` (tests/fixtures/kinds/schema.ts), with a field of every
// type, so that the example stays small. Its migration is generated here by the binary, as an app
// developer would make it.
export default function setup(): () => void {
    const copyRoot = mkdtempSync(join(tmpdir(), 'ferrobase-example-'))
    const app = join(copyRoot, 'example')
    cpSync(example, app, { recursive: true, filter: (source) => !LEFT_OUT.has(relative(example, source)) })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    const kinds = join(app, 'packages', 'kinds')
    mkdirSync(kinds)
    cpSync(join(import.meta.dirname, 'fixtures', 'kinds', 'schema.ts'), join(kinds, 'schema.ts'))
    execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', 'kinds', '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    process.env.FERROBASE_TEST_APP = app
    return () => rmSync(copyRoot, { recursive: true, force: true })
}
