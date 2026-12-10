import { expect, test } from '@playwright/test'
import type {} from '../../client/tests/browser/contract-entry'
import { type StoragePage, startStoragePage } from './serve'

// The contract of a QueueStorage (client/tests/queue-contract.ts) on the IndexedDB adapter (plan Task 9), in Chromium,
// Firefox and WebKit. Each case runs in a new page of a new context; the asserts are the suite's own, and the spec
// only reads the result of each case, so a case that did not run fails.

let server: StoragePage

test.beforeAll(async () => {
    server = await startStoragePage('client/tests/browser/contract-entry.ts')
})

test.afterAll(async () => {
    await server.close()
})

const CASES = 25

for (let index = 0; index < CASES; index += 1) {
    test(`contract case ${index + 1}`, async ({ page }) => {
        await page.goto(`${server.url}/`)
        const result = await page.evaluate((each) => ferrobaseQueue.runContract(each), index)
        expect(result, result.message).toMatchObject({ ok: true })
    })
}

test('the page has the 25 cases of the contract, with the names of the suite', async ({ page }) => {
    await page.goto(`${server.url}/`)
    const names = await page.evaluate(() => ferrobaseQueue.contractNames)
    expect(names).toHaveLength(CASES)
    expect(names[0]).toBe('add gives numbers that grow, and load gives the entries in that order')
    expect(names[CASES - 1]).toBe(
        'destroy by one store closes every other open store of the scope: its calls and its waiting clearOlder reject with the closed error'
    )
})
