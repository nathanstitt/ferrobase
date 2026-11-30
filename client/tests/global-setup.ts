import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'

const example = resolve(import.meta.dirname, '../../example')
const LEFT_OUT = new Set(['node_modules', 'dist'])

// The tests serve a copy of the working tree's example app, made once for the run, so that a build
// never writes into example/. Its dependencies are linked, not copied. The copy is removed at the end.
export default function setup(): () => void {
    const copyRoot = mkdtempSync(join(tmpdir(), 'ferrobase-example-'))
    const app = join(copyRoot, 'example')
    cpSync(example, app, { recursive: true, filter: (source) => !LEFT_OUT.has(relative(example, source)) })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    process.env.FERROBASE_TEST_APP = app
    return () => rmSync(copyRoot, { recursive: true, force: true })
}
