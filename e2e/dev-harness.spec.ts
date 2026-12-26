import { existsSync } from 'node:fs'
import { dirname } from 'node:path'
import { expect, test } from '@playwright/test'
import { startDev } from './dev-server'

// The harness of `e2e/dev.spec.ts` (review 26, item 6): `startDev` removes its temporary directory when it fails, so
// that a failed start leaves no copy of the fixture behind.

const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

test('a start whose edit throws removes its directory', async () => {
    let app = ''
    const started = startDev('fixture-dev', base + 12, [], (copy) => {
        app = copy
        throw new Error('the edit failed')
    })
    await expect(started).rejects.toThrow('the edit failed')
    expect(app).not.toBe('')
    expect(existsSync(dirname(app))).toBe(false)
})

test('a server that ends before its ready line removes its directory', async () => {
    let app = ''
    const started = startDev('fixture-dev', base + 12, ['--no-such-flag'], (copy) => {
        app = copy
    })
    await expect(started).rejects.toThrow('before its ready line')
    expect(app).not.toBe('')
    expect(existsSync(dirname(app))).toBe(false)
})
