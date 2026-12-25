// The build of one app is never served for another app: with FERROBASE_PREBUILT_APP set (by the global setup or by
// `ferrobase test e2e`), a server of an app with another realpath is refused. A FERROBASE_PREBUILT set by hand, with no
// FERROBASE_PREBUILT_APP, is used as it is.
// Run: `node --test tests/prebuilt.test.ts` in playwright/.
import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import type { FullConfig } from '@playwright/test'
import globalSetup from '../src/global-setup.ts'
import { prebuiltFor } from '../src/prebuilt.ts'

/** Two app directories and a link to the first, in a new directory of this test (mkdtemp: mode 0700). */
function apps(): { one: string; other: string; link: string; remove(): void } {
    const dir = mkdtempSync(join(tmpdir(), 'ferrobase-prebuilt-test-'))
    const one = join(dir, 'one')
    const other = join(dir, 'other')
    mkdirSync(one)
    mkdirSync(other)
    const link = join(dir, 'link')
    symlinkSync(one, link)
    return { one, other, link, remove: () => rmSync(dir, { recursive: true, force: true }) }
}

test('no FERROBASE_PREBUILT: no build', () => {
    assert.equal(prebuiltFor('/any', {}), undefined)
    assert.equal(prebuiltFor('/any', { FERROBASE_PREBUILT: '' }), undefined)
})

test('a FERROBASE_PREBUILT set by hand, with no FERROBASE_PREBUILT_APP, is used for any app', () => {
    assert.equal(prebuiltFor('/any', { FERROBASE_PREBUILT: '/build/web' }), '/build/web')
})

test('the build of one app is refused for another app', (t) => {
    const dirs = apps()
    t.after(dirs.remove)
    const env = { FERROBASE_PREBUILT: '/build/web', FERROBASE_PREBUILT_APP: realpathSync(dirs.one) }
    assert.throws(() => prebuiltFor(dirs.other, env), /FERROBASE_PREBUILT is a build of the app .*one.*, not of .*other/)
})

test('the build of the app is used for the same app, also by another path to it', (t) => {
    const dirs = apps()
    t.after(dirs.remove)
    const env = { FERROBASE_PREBUILT: '/build/web', FERROBASE_PREBUILT_APP: realpathSync(dirs.one) }
    assert.equal(prebuiltFor(dirs.one, env), '/build/web')
    assert.equal(prebuiltFor(dirs.link, env), '/build/web')
})

test('the global setup names the realpath of the app of its build, and its teardown removes both values', async (t) => {
    const dirs = apps()
    t.after(dirs.remove)
    const saved = { prebuilt: process.env.FERROBASE_PREBUILT, app: process.env.FERROBASE_PREBUILT_APP }
    t.after(() => {
        for (const [name, value] of [['FERROBASE_PREBUILT', saved.prebuilt], ['FERROBASE_PREBUILT_APP', saved.app]] as const) {
            if (value === undefined) Reflect.deleteProperty(process.env, name)
            else process.env[name] = value
        }
    })
    Reflect.deleteProperty(process.env, 'FERROBASE_PREBUILT')
    Reflect.deleteProperty(process.env, 'FERROBASE_PREBUILT_APP')
    // `true` stands in for `ferrobase build`: the check is of the env values, not of the build.
    const config = { projects: [{ use: { ferrobase: { app: dirs.link, binary: 'true' } } }] }
    const teardown = await globalSetup(config as unknown as FullConfig)
    assert.ok(teardown !== undefined)
    assert.equal(process.env.FERROBASE_PREBUILT_APP, realpathSync(dirs.one))
    assert.throws(() => prebuiltFor(dirs.other), /is a build of the app/)
    assert.equal(prebuiltFor(dirs.one), process.env.FERROBASE_PREBUILT)
    await teardown()
    assert.equal(process.env.FERROBASE_PREBUILT, undefined)
    assert.equal(process.env.FERROBASE_PREBUILT_APP, undefined)
})

test('an app that is not there is refused when the build names its app', () => {
    const env = { FERROBASE_PREBUILT: '/build/web', FERROBASE_PREBUILT_APP: '/build/app' }
    assert.throws(() => prebuiltFor('/no/such/app', env), /cannot read the app directory \/no\/such\/app/)
})
