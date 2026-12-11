import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { type BrowserContext, expect, type Page, test } from '@playwright/test'
import { type StoragePage, startStoragePage } from './serve'

// Spike S2 of the sync 2c plan (docs/plans/2026-12-07-sync-2c-offline.md, Task 2): the facts of IndexedDB that the
// queue's web storage depends on, in Chromium, Firefox and WebKit. The answers are in
// docs/plans/2026-12-07-sync-2c-offline-facts.md.

type StorageFacts = typeof import('../../client/tests/browser/storage-facts-entry')

declare global {
    var ferrobaseTest: StorageFacts
}

const MIB = 1_048_576

let server: StoragePage

test.beforeAll(async () => {
    server = await startStoragePage('client/tests/browser/storage-facts-entry.ts')
})

test.afterAll(async () => {
    await server.close()
})

/** A database name of this test (and of its browser: the test id differs for each project). */
function database(suffix = ''): string {
    return `${test.info().testId}${suffix}`
}

async function openPage(context: BrowserContext, path: '/' | '/other'): Promise<Page> {
    const page = await context.newPage()
    await page.goto(`${server.url}${path}`)
    return page
}

const addTo = (page: Page, db: string) => page.evaluate((name) => ferrobaseTest.addTo(name), db)
const removeFrom = (page: Page, db: string, n: number) =>
    page.evaluate(([name, key]) => ferrobaseTest.removeFrom(name, key), [db, n] as const)
const keys = (page: Page, db: string) => page.evaluate((name) => ferrobaseTest.keys(name), db)

test('auto-increment keys grow over two pages of one origin', async ({ context }) => {
    const db = database()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    const added: number[] = []
    for (const page of [a, b, a, b, b, a]) added.push(await addTo(page, db))
    // Each key is above the key of the call before it, also when the call before it was on the other page.
    expect(added).toHaveLength(6)
    expect(added.slice(1).map((key, index) => key > (added[index] ?? Number.POSITIVE_INFINITY))).toEqual([true, true, true, true, true])
    expect(await keys(b, db)).toEqual(added)
})

test('a key is never given again after its record is removed and the database is opened again', async ({ context }) => {
    const db = database()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    expect([await addTo(a, db), await addTo(a, db), await addTo(a, db)]).toEqual([1, 2, 3])
    await removeFrom(a, db, 3)
    // Page B also holds a connection of the database, and sees the removal.
    expect(await keys(b, db)).toEqual([1, 2])
    await a.close()
    await b.close()
    const c = await openPage(context, '/')
    expect(await addTo(c, db)).toBe(4)
})

test('a key is never given again after its record is removed and the browser starts again', async ({ browserName, playwright }) => {
    // The same fact over a stop of the browser: a persistent profile on disk, closed and launched again.
    const db = database()
    const profile = mkdtempSync(join(tmpdir(), 'ferrobase-storage-'))
    try {
        const first = await playwright[browserName].launchPersistentContext(profile)
        const a = await openPage(first, '/')
        expect([await addTo(a, db), await addTo(a, db), await addTo(a, db)]).toEqual([1, 2, 3])
        await removeFrom(a, db, 3)
        await first.close()
        const second = await playwright[browserName].launchPersistentContext(profile)
        const b = await openPage(second, '/')
        expect(await keys(b, db)).toEqual([1, 2])
        expect(await addTo(b, db)).toBe(4)
        await second.close()
    } finally {
        rmSync(profile, { recursive: true, force: true })
    }
})

test('a strict transaction completes', async ({ context }) => {
    const db = database()
    const a = await openPage(context, '/')
    // addTo resolves at the `complete` event of a transaction opened with `durability: 'strict'`.
    const n = await addTo(a, db)
    const durability = await a.evaluate((name) => ferrobaseTest.durabilityOf(name), db)
    test.info().annotations.push({ type: 'durability', description: String(durability) })
    expect(durability).toBe('strict')
    await a.close()
    const b = await openPage(context, '/other')
    expect(await keys(b, db)).toEqual([n])
})

test('a full quota is an error event of the transaction, not a silent loss', async ({ browserName, context }) => {
    test.skip(browserName !== 'chromium', 'only Chromium can set a quota')
    const db = database()
    const page = await openPage(context, '/')
    const cdp = await context.newCDPSession(page)
    await cdp.send('Storage.overrideQuotaForOrigin', { origin: server.url, quotaSize: 5 * MIB })
    const before = await addTo(page, db)
    expect(await page.evaluate(([name, bytes]) => ferrobaseTest.fill(name, bytes), [db, 16 * MIB] as const)).toEqual({
        name: 'QuotaExceededError',
    })
    const after = await keys(page, db)
    test.info().annotations.push({ type: 'records before the quota error', description: String(after.length) })
    expect(after).toContain(before)
})

test('indexedDB.databases lists each database of the origin by name', async ({ context }) => {
    const first = database('-first')
    const second = database('-second')
    const page = await openPage(context, '/')
    await addTo(page, first)
    await addTo(page, second)
    // The context is new for each test: the origin has these two databases and no other.
    expect((await page.evaluate(() => ferrobaseTest.databases())).sort()).toEqual([first, second].sort())
})

test('a page of http://127.0.0.1 is a secure context with navigator.locks and navigator.storage.persisted', async ({ context }) => {
    const page = await openPage(context, '/')
    const facts = await page.evaluate(() => ferrobaseTest.context())
    test.info().annotations.push({ type: 'persisted', description: String(facts.persisted) })
    expect(facts).toEqual({ secure: true, locks: true, persisted: expect.any(Boolean) })
})
