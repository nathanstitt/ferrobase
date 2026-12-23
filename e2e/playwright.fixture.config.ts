import { defineFerrobaseConfig } from '@ferrobase/playwright'
import { example } from './fixture/example'
import { PROBE_OUTPUT } from './fixture/trace-check/probe-output'

// The specs of `@ferrobase/playwright` (fixture/): one test server for each worker, from one web build that the global
// setup of the package makes (or FERROBASE_PREBUILT). Two workers, fully parallel. The projects `reset-file` and
// `reset-never` have one worker each, so that their two files run in order on one server. `trace-check` reads the trace
// that `trace-probe`, its dependency, records of a failing spec: the trace holds no control token.
export default defineFerrobaseConfig({
    testDir: 'fixture',
    workers: 2,
    fullyParallel: true,
    reporter: [['line'], ['junit', { outputFile: '.results/results-fixture.xml' }]],
    use: { ferrobase: example, trace: 'retain-on-failure' },
    projects: [
        // `orphan-probe/` is the inner run of orphans.spec.ts only.
        { name: 'reset-test', testIgnore: ['reset-file/**', 'reset-never/**', 'trace-probe/**', 'trace-check/**', 'orphan-probe/**'] },
        { name: 'trace-probe', testDir: 'fixture/trace-probe', outputDir: PROBE_OUTPUT, use: { ferrobase: example, trace: 'on' } },
        { name: 'trace-check', testDir: 'fixture/trace-check', dependencies: ['trace-probe'] },
        { name: 'reset-file', testDir: 'fixture/reset-file', workers: 1, use: { ferrobase: { ...example, reset: 'file' } } },
        { name: 'reset-never', testDir: 'fixture/reset-never', workers: 1, use: { ferrobase: { ...example, reset: 'never' } } },
    ],
})
