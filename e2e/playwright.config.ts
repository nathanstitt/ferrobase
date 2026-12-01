import { defineConfig } from '@playwright/test'

// One worker: the tests share one server and one database. Each test uses its own note titles.
export default defineConfig({
    testDir: '.',
    workers: 1,
    fullyParallel: false,
    reporter: 'line',
    use: { baseURL: 'http://127.0.0.1:4200' },
    webServer: {
        command: './start-server.sh',
        url: 'http://127.0.0.1:4200',
        reuseExistingServer: false,
        // The server builds the web app on each start.
        timeout: 300_000,
    },
})
