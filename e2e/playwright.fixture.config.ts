import { join } from 'node:path'
import { defineFerrobaseConfig } from '@ferrobase/playwright'
import { example } from './fixture/example'
import { PROBE_OUTPUT } from './fixture/trace-check/probe-output'

// The test directories are absolute: e2e/stock/playwright.config.ts runs the same specs from another directory, and
// Playwright resolves a relative testDir from the directory of the config that it loads.
const fixture = join(import.meta.dirname, 'fixture')

// The specs of `@ferrobase/playwright` (fixture/): one test server for each worker, from one web build that the global
// setup of the package makes (or FERROBASE_PREBUILT). Two workers, fully parallel. The projects `reset-file` and
// `reset-never` have one worker each, so that their two files run in order on one server. `trace-check` reads the trace
// that `trace-probe`, its dependency, records of a failing spec: the trace holds no control token.
// Flashwright's default order `longest-first` starts the files that took longest in the previous run first, so the second
// file of `reset-file` or `reset-never` can run before the first one (seen: reset-file/2.spec.ts ran before 1.spec.ts, so
// its mark was not set). `file` is Playwright's order, which these projects need. Stock Playwright has no `testOrder` and
// ignores it; a spread, so that the types of stock Playwright (e2e/stock) accept the config.
const fileOrder = { testOrder: 'file' as const }

export default defineFerrobaseConfig({
    ...fileOrder,
    testDir: fixture,
    workers: 2,
    fullyParallel: true,
    reporter: [['line'], ['junit', { outputFile: '.results/results-fixture.xml' }]],
    use: { ferrobase: example, trace: 'retain-on-failure' },
    projects: [
        // `orphan-probe/` is the inner run of orphans.spec.ts only.
        { name: 'reset-test', testIgnore: ['reset-file/**', 'reset-never/**', 'trace-probe/**', 'trace-check/**', 'orphan-probe/**'] },
        { name: 'trace-probe', testDir: join(fixture, 'trace-probe'), outputDir: PROBE_OUTPUT, use: { ferrobase: example, trace: 'on' } },
        { name: 'trace-check', testDir: join(fixture, 'trace-check'), dependencies: ['trace-probe'] },
        { name: 'reset-file', testDir: join(fixture, 'reset-file'), workers: 1, use: { ferrobase: { ...example, reset: 'file' } } },
        { name: 'reset-never', testDir: join(fixture, 'reset-never'), workers: 1, use: { ferrobase: { ...example, reset: 'never' } } },
    ],
})
