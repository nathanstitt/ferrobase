import { expect, test } from '@playwright/test'
import type {} from '../../client/tests/browser/yjs-store-entry'
import { type StoragePage, startStoragePage } from './serve'

// The local Yjs store on IndexedDB (client/tests/yjs-store-contract.ts), and the upgrade of a queue database of
// version 1 to version 2.

let server: StoragePage

test.beforeAll(async () => {
    server = await startStoragePage('client/tests/browser/yjs-store-entry.ts')
})

test.afterAll(async () => {
    await server.close()
})

const CASES = 6

for (let index = 0; index < CASES; index += 1) {
    test(`store contract case ${index + 1}`, async ({ page }) => {
        await page.goto(`${server.url}/`)
        const result = await page.evaluate((each) => ferrobaseYjsStore.runCase(each), index)
        expect(result, result.message).toMatchObject({ ok: true })
    })
}

test('the page has the cases of the contract', async ({ page }) => {
    await page.goto(`${server.url}/`)
    expect(await page.evaluate(() => ferrobaseYjsStore.cases)).toBe(CASES)
})

test('a queue database of version 1 keeps its entries and gets the documents', async ({ page }) => {
    await page.goto(`${server.url}/`)
    expect(await page.evaluate(() => ferrobaseYjsStore.upgrade())).toEqual({ entries: ['kept'], text: 'new' })
})
