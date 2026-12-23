// The vite plugin of `@ferrobase/client/vite` (spec 14.4.6, ruling 15 of plan package-imports): a unit test that runs
// through vite gets the value of a `?optional` import that the build gives, from the installed set that
// `ferrobase types` writes. Presence comes only from that file: a package in node_modules is not installed. Each
// importer is judged by its own scope (its package directory, else the shell), as the build judges it.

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

interface AppOptions {
    // `@t/cal` in node_modules: a dev dependency, or the link of an installed package. Default: true.
    linked?: boolean
    // The `package.json` of the app.
    packageJson?: object
}

// A private copy of the fixture app with the installed set `installed` (none for `undefined`).
function app(installed: object | undefined, options: AppOptions = {}): string {
    if (work !== undefined) rmSync(work, { recursive: true, force: true })
    work = mkdtempSync(join(tmpdir(), 'ferrobase-vite-optional-'))
    expect(statSync(work).mode & 0o777).toBe(0o700)
    cpSync(join(FIXTURE, 'app'), work, { recursive: true })
    if (options.linked !== false) {
        mkdirSync(join(work, 'node_modules/@t'), { recursive: true })
        cpSync(join(FIXTURE, 'cal'), join(work, 'node_modules/@t/cal'), { recursive: true })
    }
    if (options.packageJson !== undefined) writeFileSync(join(work, 'package.json'), JSON.stringify(options.packageJson))
    if (installed !== undefined) writeFileSync(join(work, INSTALLED_FILE), JSON.stringify(installed))
    return work
}

// The installed set with the scopes `scopes` (`@t/cal` is installed as `cal`).
function set(scopes: Record<string, Record<string, boolean>>): object {
    return { formatVersion: 1, installed: { '@t/cal': { package: 'cal', dir: 'node_modules/@t/cal' } }, scopes }
}

// The default export of the module `entry` of the app, loaded through vite with the plugin.
async function load(root: string, entry = '/entry.ts'): Promise<unknown> {
    const server = await createServer({
        root,
        configFile: false,
        logLevel: 'silent',
        appType: 'custom',
        server: { middlewareMode: true, hmr: false, ws: false },
        plugins: [ferrobaseOptional()],
    })
    try {
        const module = await server.ssrLoadModule(entry)
        return module.default
    } finally {
        await server.close()
    }
}

function used(value: unknown): string {
    return (value as { used: () => string }).used()
}

describe('ferrobaseOptional', () => {
    it('gives the namespace of the entry of an installed package', async () => {
        const value = await load(app(set({ '.': { '@t/cal': true } })))
        expect(value).toBeTypeOf('object')
        expect(used(value)).toBe('MARKER_USED')
    })

    it('gives undefined for a declared package that is not installed, also when node_modules has it', async () => {
        const value = await load(app(set({ '.': { '@t/cal': false } })))
        expect(value).toBeUndefined()
    })

    it('refuses an undeclared package, also when it is installed', async () => {
        await expect(load(app(set({ '.': {} })))).rejects.toThrow(/package_import_unknown/)
    })

    it('judges a file of a package by the scope of that package, not by the shell', async () => {
        const scopes = { 'packages/extra': {}, '.': { '@t/cal': true } }
        await expect(load(app(set(scopes)), '/packages/extra/entry.ts')).rejects.toThrow(/package_import_unknown/)
        // The twin: the shell's own file in the same app gets the namespace.
        expect(used(await load(app(set(scopes))))).toBe('MARKER_USED')
        // The deepest scope wins: the package declares it, the shell does not.
        const value = await load(app(set({ 'packages/extra': { '@t/cal': true }, '.': {} })), '/packages/extra/entry.ts')
        expect(used(value)).toBe('MARKER_USED')
    })

    it('names the missing entry of an installed package that vite cannot resolve', async () => {
        const installed = set({ '.': { '@t/cal': true } })
        await expect(load(app(installed, { linked: false }))).rejects.toThrow(/package_export_missing/)
        // An optional peerDependency of the app that is missing: vite gives its stub id, not a failed resolve (only for an
        // importer below the root, so the file of `extra`).
        const packageJson = {
            name: 'fixture-app',
            peerDependencies: { '@t/cal': '*' },
            peerDependenciesMeta: { '@t/cal': { optional: true } },
        }
        const extra = set({ 'packages/extra': { '@t/cal': true }, '.': {} })
        const root = app(extra, { linked: false, packageJson })
        await expect(load(root, '/packages/extra/entry.ts')).rejects.toThrow(/package_export_missing/)
    })

    it('asks for ferrobase types when the installed set is not there', async () => {
        await expect(load(app(undefined))).rejects.toThrow(/run ferrobase types/)
    })

    it('asks for ferrobase types when the installed set has the old flat format', async () => {
        const old = { formatVersion: 1, installed: {}, optional: { cal: '@t/cal' } }
        await expect(load(app(old))).rejects.toThrow(/run ferrobase types/)
    })
})
