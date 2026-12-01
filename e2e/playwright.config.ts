import { defineConfig } from '@playwright/test'

// `start-server.sh` reads the same variable.
const port = process.env.FERROBASE_E2E_PORT ?? '4200'

// One worker: the tests share one server and one database. Each test uses its own note titles.
export default defineConfig({
    testDir: '.',
    workers: 1,
    fullyParallel: false,
    reporter: 'line',
    use: { baseURL: `http://127.0.0.1:${port}`, trace: 'retain-on-failure' },
    webServer: {
        command: './start-server.sh',
        url: `http://127.0.0.1:${port}`,
        reuseExistingServer: false,
        // The server builds the web app on each start.
        timeout: 300_000,
    },
})
