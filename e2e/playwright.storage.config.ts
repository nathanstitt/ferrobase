import { defineConfig, devices } from '@playwright/test'

// The storage tests (storage/): IndexedDB in the three engines. They need no Ferrobase server: storage/serve.ts serves
// a bundle of the client's storage code on its own port.
export default defineConfig({
    testDir: './storage',
    reporter: [['line'], ['junit', { outputFile: '.results/results-storage.xml' }]],
    projects: [
        { name: 'chromium', use: devices['Desktop Chrome'] },
        { name: 'firefox', use: devices['Desktop Firefox'] },
        { name: 'webkit', use: devices['Desktop Safari'] },
    ],
})
