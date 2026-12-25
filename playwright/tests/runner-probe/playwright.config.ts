import { join } from 'node:path'
import { defineFerrobaseConfig } from '../../src/index.ts'

// The inner run of the second test of orphans.test.ts: two workers, each with its worker server, one more server of
// `servers.start()` and a browser page, held until the test sends SIGINT to the runner. With no FERROBASE_PREBUILT, the
// global setup of the package builds the app into a temporary directory, which the teardown must remove.
const dir = process.env.FERROBASE_ORPHAN_DIR
if (dir === undefined || dir === '') throw new Error('FERROBASE_ORPHAN_DIR is not set: orphans.test.ts runs this config')
const repo = join(import.meta.dirname, '..', '..', '..')

export default defineFerrobaseConfig({
    testDir: '.',
    outputDir: join(dir, 'results'),
    workers: 2,
    fullyParallel: true,
    // The tests wait for the SIGINT of the runner: no time bound of Playwright ends them first.
    timeout: 0,
    reporter: 'line',
    use: { ferrobase: { app: join(repo, 'example'), binary: process.env.FERROBASE_BIN ?? join(repo, 'target/release/ferrobase') } },
})
