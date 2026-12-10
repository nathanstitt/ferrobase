import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'

// Fact U1 of part 5d (docs/specs/2026-12-07-build-5d-web-dev-design.md, section 22): a hot update in a browser keeps
// the state of a component, with One 2.24, React 19.3.0 and react-refresh 0.14.2. The scratch server of the spikes
// serves the dev build of e2e/fixture-dev and sends each patch of the engine to the page.

declare global {
    interface Window {
        __stay?: number
    }
}

const root = join(import.meta.dirname, '../..')
const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const fixture = join(root, 'e2e/fixture-dev')

type Server = { server: ChildProcess; work: string; app: string; url: string }

/** The scratch server (the release example `dev_spike`) on a copy of the fixture at `port`. */
async function start(port: number): Promise<Server> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-dev-spike-'))
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true })
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
    const server = spawn(join(root, 'target/release/examples/dev_spike'), ['--app', app, '--port', String(port)], {
        env: { HOME: process.env.HOME, PATH: process.env.PATH },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    // The log goes to the error message if the server stops before it is ready.
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    // The server prints one JSON line when it is ready.
    const url = await new Promise<string>((resolve, reject) => {
        server.once('error', reject)
        server.once('exit', (code) => reject(new Error(`dev_spike exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve(JSON.parse(line).url)
        })
    })
    return { server, work, app, url }
}

async function stop({ server, work }: Server) {
    if (server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
}

test('u1 a changed component keeps its state', async ({ page }) => {
    test.setTimeout(300_000)
    const server = await start(base + 9)
    try {
        await page.goto(server.url)
        const count = page.getByTestId('count')
        await expect(count).toHaveText('count:0')
        for (let i = 0; i < 3; i++) await page.getByTestId('inc').click()
        await expect(count).toHaveText('count:3')
        await page.evaluate(() => {
            window.__stay = 1
        })
        // The wait is made before the file changes.
        const applied = page.evaluate(
            () =>
                new Promise((resolve) =>
                    window.addEventListener('ferrobase:dev', (event) => resolve((event as CustomEvent).detail), { once: true }),
                ),
        )
        const counter = join(server.app, 'app/Counter.tsx')
        writeFileSync(counter, readFileSync(counter, 'utf8').replace('count:', 'clicks:'))
        expect(await applied).toEqual({ build: 2, result: 'refresh' })
        await expect(count).toHaveText('clicks:3')
        expect(await page.evaluate(() => window.__stay)).toBe(1)
    } finally {
        await stop(server)
    }
})
