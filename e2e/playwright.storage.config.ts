import { defineConfig, devices } from '@playwright/test'

// The storage tests (storage/): IndexedDB in the three engines. They need no Ferrobase server: storage/serve.ts serves
// a bundle of the client's storage code on its own port.
export default defineConfig({
    testDir: './storage',
    reporter: [['line'], ['junit', { outputFile: '.results/results-storage.xml' }]],
    projects: [
        { name: 'chromium', use: devices['Desktop Chrome'], grepInvert: /@own-renderer/ },
        // The tests whose subject needs a renderer process for each page (a page that crashes, and one that lives on).
        // Flashwright's default isolation 'recycled' starts Chromium with --renderer-process-limit=1, which puts all
        // pages in one process; 'strict' does not. Flashwright allows `isolation` only for a whole file or project.
        { name: 'chromium-own-renderer', use: { ...devices['Desktop Chrome'], isolation: 'strict' }, grep: /@own-renderer/ },
        { name: 'firefox', use: devices['Desktop Firefox'] },
        { name: 'webkit', use: devices['Desktop Safari'] },
    ],
})
