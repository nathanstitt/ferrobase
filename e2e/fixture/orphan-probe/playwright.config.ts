import { join } from 'node:path'
import { defineFerrobaseConfig } from '@ferrobase/playwright'
import { example } from '../example'

// The inner run of orphans.spec.ts: one worker whose one test kills the worker with SIGKILL. The run inherits
// FERROBASE_PREBUILT from the worker of the outer run, so it builds nothing. Under the stock run (e2e/stock) it also
// inherits FERROBASE_E2E_STOCK_TSCONFIG, whose `paths` give the probe the stock `@playwright/test` of the inner runner.
const dir = process.env.FERROBASE_ORPHAN_DIR
if (dir === undefined || dir === '') throw new Error('FERROBASE_ORPHAN_DIR is not set: orphans.spec.ts runs this config')
const tsconfig = process.env.FERROBASE_E2E_STOCK_TSCONFIG

export default defineFerrobaseConfig({
    ...(tsconfig === undefined ? {} : { tsconfig }),
    testDir: '.',
    outputDir: join(dir, 'results'),
    workers: 1,
    reporter: 'line',
    use: { ferrobase: example },
})
