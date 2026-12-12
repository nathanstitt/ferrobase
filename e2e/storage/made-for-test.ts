import type { BrowserContext, BrowserType } from '@playwright/test'

/**
 * A context of the full Chromium with its back/forward cache on (no --disable-back-forward-cache), for `MadeForTest`.
 * Its close ends the browser with `kill()` after the context closes its pages (each releases its locks): a graceful
 * close of the full Chromium on macOS can take longer than the test (locks.spec.ts).
 */
export async function chromiumWithCache(chromium: BrowserType): Promise<{ value: BrowserContext; close: () => Promise<void> }> {
    const launched = await chromium.launchServer({ channel: 'chromium', ignoreDefaultArgs: ['--disable-back-forward-cache'] })
    try {
        const browser = await chromium.connect(launched.wsEndpoint())
        const context = await browser.newContext()
        return {
            value: context,
            close: async () => {
                await context.close()
                await launched.kill()
            },
        }
    } catch (error) {
        await launched.kill()
        throw error
    }
}

/**
 * What the `beforeEach` of one test made, and how to close it, for its `afterEach`. Each `make` forgets what the test
 * before made, so when a `beforeEach` fails (a launch that did not end in the test timeout), its `afterEach` closes
 * nothing: not the browser of the test before, which that test's `afterEach` closed already.
 */
export class MadeForTest<T> {
    private made: { value: T; close: () => Promise<void> } | null = null

    get value(): T {
        if (this.made === null) throw new Error('the beforeEach of this test made nothing')
        return this.made.value
    }

    async make(create: () => Promise<{ value: T; close: () => Promise<void> }>): Promise<void> {
        this.made = null
        this.made = await create()
    }

    async close(): Promise<void> {
        const made = this.made
        this.made = null
        await made?.close()
    }
}
