import { defineConfig } from '@playwright/test'
import base from './playwright.config'

// The browser tests of the spikes of part 5d (facts U1 and U2). Each test starts the scratch server of the spikes
// (`crates/ferrobase/examples/dev_spike.rs`) itself, so there is no `webServer`. Task 14 deletes the spikes.
export default defineConfig({
    testDir: './spike',
    workers: 1,
    fullyParallel: false,
    reporter: [['line'], ['junit', { outputFile: '.results/results-spike.xml' }]],
    use: base.use,
})
