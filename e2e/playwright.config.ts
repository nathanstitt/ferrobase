import { defineConfig } from '@playwright/test'

// `start-server.sh` reads the same variable.
const port = process.env.FERROBASE_E2E_PORT ?? '4200'

// One worker: the tests share one server and one database. Each test uses its own note titles.
export default defineConfig({
    testDir: '.',
    // The storage tests need no Ferrobase server and run in three browsers: playwright.storage.config.ts.
    testIgnore: 'storage/**',
    workers: 1,
    fullyParallel: false,
    // The line reporter for the terminal, and every result with its full failure message in a file, so that a run whose
    // output was filtered or cut still keeps each message. Not under test-results/: Playwright empties that at each start.
    reporter: [['line'], ['junit', { outputFile: '.results/results.xml' }]],
    use: { baseURL: `http://127.0.0.1:${port}`, trace: 'retain-on-failure' },
    webServer: {
        command: './start-server.sh',
        url: `http://127.0.0.1:${port}`,
        reuseExistingServer: false,
        // SIGTERM, not the default SIGKILL: start-server.sh then removes its directories (review 21, item 3).
        gracefulShutdown: { signal: 'SIGTERM', timeout: 10_000 },
        // The server builds the web app on each start.
        timeout: 300_000,
    },
})
