import { join } from 'node:path'
import { test as base, expect } from '@playwright/test'
import { withFerrobase } from '../../src/index.ts'
import { writePids } from '../processes.ts'

const test = withFerrobase(base)

// Each test (one for each of the two workers) starts a second server and opens the app in a browser page, records the
// pids of its two servers in `FERROBASE_ORPHAN_DIR/pids-<worker>.json`, and then waits until the runner stops it.
for (const name of ['one', 'two']) {
    test(`a worker holds its servers until the runner stops (${name})`, async ({ server, servers, page }, testInfo) => {
        const dir = process.env.FERROBASE_ORPHAN_DIR
        if (dir === undefined) throw new Error('FERROBASE_ORPHAN_DIR is not set')
        const other = await servers.start()
        const opened = await page.goto('/')
        expect(opened?.ok()).toBe(true)
        writePids(join(dir, `pids-${testInfo.workerIndex}.json`), [server.pid, other.pid])
        await new Promise<never>(() => {})
    })
}
