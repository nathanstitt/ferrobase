import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { contextList } from './contexts'
import { testHome } from './test-home'

// The screen of the example package `calendar` (plan dav-3, Task 2): the events of the user in 30 days, from the index
// columns. The spec has its own server on a data directory that `ferrobase seed --env test` made, as the spec of `drive`
// does. The seed dates are fixed, so the test gives the first day of the list (the query parameter `from`), not the clock.
// `FERROBASE_E2E_BIN` names another binary (a local run with no release build in this checkout); CI uses the release
// binary, as the other specs do.

const root = join(import.meta.dirname, '..')
// The server binds port 0, and its ready line gives the address: no port of this spec can clash with another.
let base = ''
const binary = process.env.FERROBASE_E2E_BIN ?? join(root, 'target/release/ferrobase')

let server: ChildProcess
let work: string
const contexts = contextList()

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-calendar-'))
    // Below `work`, so that the removal of `work` removes it too.
    const emptyPath = mkdtempSync(join(work, 'path-'))
    // The public URL has no port, as in the Rust tests: a local origin, which the server lets in.
    const publicUrl = 'http://localhost'
    const env = { ...testHome(), PATH: emptyPath, FERROBASE_HTTP_PUBLIC_URL: publicUrl }
    const data = join(work, 'data')
    execFileSync(binary, ['seed', '--data', data, '--app', join(root, 'example'), '--env', 'test', '--json'], { env, stdio: ['ignore', 'pipe', 'pipe'] })
    const args = ['serve', '--app', join(root, 'example'), '--data', data, '--port', '0', '--public-url', publicUrl]
    server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    base = await new Promise<string>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (!line.includes('"event":"ready"')) return
            const ready = JSON.parse(line) as { url?: string }
            if (ready.url === undefined) reject(new Error(`the ready line has no url: ${line}`))
            else resolve(ready.url)
        })
    })
})

test.afterAll(async () => {
    if (server && server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
})

test('the calendar screen lists the seeded series', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    await page.goto(`${base}/`)
    await page.getByTestId('sign-in-name').fill('ann@example.test')
    await page.getByTestId('sign-in-password').fill('seed-password')
    await page.getByTestId('sign-in-submit').click()
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    await expect(page.getByTestId('nav-calendar')).toHaveCount(1)

    // The 30 days from 2026-03-01 hold the Berlin series of `Work` (it runs all year), the New York series of `Home`
    // (2026-03-02 to 2026-03-23) and the event of Bob's calendar (2026-03-10), which Ann reads as a `writer`. The
    // all-day event (2026-05-01) and the task (2026-05-15) are after the range.
    await page.goto(`${base}/calendar?from=2026-03-01`)
    const event = (title: string) => page.getByTestId('calendar-event').filter({ hasText: title })
    await expect(event('Team meeting').getByTestId('calendar-event-calendar')).toHaveText('Work')
    await expect(event('Team meeting').getByTestId('calendar-event-start')).toHaveText('2026-01-06T08:00:00.000Z')
    await expect(event('Call with New York').getByTestId('calendar-event-calendar')).toHaveText('Home')
    await expect(event('Bike repair').getByTestId('calendar-event-calendar')).toHaveText('Bob')
    await expect(page.getByTestId('calendar-event')).toHaveCount(3)
    await expect(event('Labour Day')).toHaveCount(0)
})
