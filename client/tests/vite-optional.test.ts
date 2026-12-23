// The vite plugin of `@ferrobase/client/vite` (spec 14.4.6, ruling 15 of plan package-imports): a unit test that runs
// through vite gets the value of a `?optional` import that the build gives, from the installed set that
// `ferrobase types` writes. Presence comes only from that file: a package in node_modules is not installed.

import { cpSync, mkdirSync, mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServer } from 'vite'
import { afterEach, describe, expect, it } from 'vitest'
import { ferrobaseOptional, INSTALLED_FILE } from '../src/vite.ts'

const FIXTURE = resolve(import.meta.dirname, 'fixtures/vite-optional')

let work: string | undefined

afterEach(() => {
    if (work !== undefined) rmSync(work, { recursive: true, force: true })
    work = undefined
})

// A private copy of the fixture app, with `@t/cal` in its node_modules (a dev dependency, or the link of an installed
// package), and the installed set `installed` (none for `undefined`).
function app(installed: object | undefined): string {
    work = mkdtempSync(join(tmpdir(), 'ferrobase-vite-optional-'))
    expect(statSync(work).mode & 0o777).toBe(0o700)
    cpSync(join(FIXTURE, 'app'), work, { recursive: true })
    mkdirSync(join(work, 'node_modules/@t'), { recursive: true })
    cpSync(join(FIXTURE, 'cal'), join(work, 'node_modules/@t/cal'), { recursive: true })
    if (installed !== undefined) writeFileSync(join(work, INSTALLED_FILE), JSON.stringify(installed))
    return work
}

// The default export of the fixture's entry, loaded through vite with the plugin.
async function load(root: string): Promise<unknown> {
    const server = await createServer({
        root,
        configFile: false,
        logLevel: 'silent',
        appType: 'custom',
        server: { middlewareMode: true, hmr: false, ws: false },
        plugins: [ferrobaseOptional()],
    })
    try {
        const module = await server.ssrLoadModule('/entry.ts')
        return module.default
    } finally {
        await server.close()
    }
}

const CAL = { package: 'cal', dir: 'node_modules/@t/cal' }

describe('ferrobaseOptional', () => {
    it('gives the namespace of the entry of an installed package', async () => {
        const value = await load(app({ formatVersion: 1, installed: { '@t/cal': CAL }, optional: { cal: '@t/cal' } }))
        expect(value).toBeTypeOf('object')
        expect((value as { used: () => string }).used()).toBe('MARKER_USED')
    })

    it('gives undefined for a declared package that is not installed, also when node_modules has it', async () => {
        const value = await load(app({ formatVersion: 1, installed: {}, optional: { cal: '@t/cal' } }))
        expect(value).toBeUndefined()
    })

    it('refuses an undeclared package, also when it is installed', async () => {
        const root = app({ formatVersion: 1, installed: { '@t/cal': CAL }, optional: {} })
        await expect(load(root)).rejects.toThrow(/package_import_unknown/)
    })

    it('asks for ferrobase types when the installed set is not there', async () => {
        await expect(load(app(undefined))).rejects.toThrow(/run ferrobase types/)
    })
})
