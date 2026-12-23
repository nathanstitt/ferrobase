import { defineFerrobaseConfig } from '@ferrobase/playwright'
import { example } from './fixture/example'

// The specs of `@ferrobase/playwright` (fixture/): one test server for each worker, from one web build that the global
// setup of the package makes (or FERROBASE_PREBUILT). Two workers, fully parallel. The projects `reset-file` and
// `reset-never` have one worker each, so that their two files run in order on one server.
export default defineFerrobaseConfig({
    testDir: 'fixture',
    workers: 2,
    fullyParallel: true,
    reporter: [['line'], ['junit', { outputFile: '.results/results-fixture.xml' }]],
    use: { ferrobase: example, trace: 'retain-on-failure' },
    projects: [
        { name: 'reset-test', testIgnore: ['reset-file/**', 'reset-never/**'] },
        { name: 'reset-file', testDir: 'fixture/reset-file', workers: 1, use: { ferrobase: { ...example, reset: 'file' } } },
        { name: 'reset-never', testDir: 'fixture/reset-never', workers: 1, use: { ferrobase: { ...example, reset: 'never' } } },
    ],
})
