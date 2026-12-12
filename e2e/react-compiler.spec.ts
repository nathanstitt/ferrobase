import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { testHome } from './test-home'

// React Compiler in the production web build (docs/plans/2026-12-06-build-react-compiler.md, D14): the lab page
// app/memo.tsx of crates/ferrobase-build/tests/fixture-react-compiler. Each child counts one commit for each render
// of itself. A step: 3 ticks, a report, 1 tick, a report.
//
// | Parent                                                | First report           | Second report          |
// | compiled by React Compiler                            | fixed=1 changing=4     | fixed=1 changing=5     |
// | not compiled ("use no memo", a broken rule, key off)  | fixed=4 changing=4     | fixed=6 changing=6     |
//
// The compiled parent keeps the element of `Fixed`, so React does not render it again. changing=5 (not 6) shows
// that the render for the first report did not render `Changing` again; changing=4 shows that a changed prop still
// renders. The spec starts two servers of its own (the fixture as it is, and the fixture with the key
// `ferrobase.reactCompiler` false); the last test uses the example app of start-server.sh.

const root = join(import.meta.dirname, '..')
const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const fixture = join(root, 'crates/ferrobase-build/tests/fixture-react-compiler')

type Server = { server: ChildProcess; work: string }

/** `ferrobase serve` (the release binary) on a copy of the fixture at `port`, after `edit` changed the copy. */
async function start(port: number, edit: (app: string) => void): Promise<Server> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-react-compiler-'))
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true })
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
    edit(app)
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const args = ['serve', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`]
    const server = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { ...testHome(), PATH: emptyPath },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    // The log goes to the error message if the server stops before it listens.
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    // The server prints one JSON line when it listens.
    await new Promise<void>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve()
        })
    })
    return { server, work }
}

async function stop({ server, work }: Server) {
    if (server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
}

const servers: Server[] = []

test.beforeAll(async () => {
    test.setTimeout(300_000)
    servers.push(await start(base + 7, () => {}))
    servers.push(
        await start(base + 8, (app) =>
            writeFileSync(
                join(app, 'package.json'),
                '{"name": "fixture-react-compiler", "private": true, "version": "0.0.0", "type": "module", "ferrobase": {"reactCompiler": false}}\n',
            ),
        ),
    )
})

test.afterAll(async () => {
    for (const server of servers) await stop(server)
})

/** The lab step for one parent: 3 ticks, a report, 1 tick, a report. Gives the two result lines. */
async function lab(page: Page, who: string): Promise<[string, string]> {
    const tick = page.getByTestId(`${who}-tick`)
    const result = page.getByTestId(`${who}-result`)
    for (let n = 1; n <= 3; n++) {
        await tick.click()
        await expect(tick).toHaveText(`${who} tick ${n}`)
    }
    await page.getByTestId(`${who}-report`).click()
    await expect(result).toHaveText(new RegExp(`^${who} fixed=\\d+ changing=\\d+$`))
    const first = await result.innerText()
    await tick.click()
    await expect(tick).toHaveText(`${who} tick 4`)
    await page.getByTestId(`${who}-report`).click()
    await expect(result).not.toHaveText(first)
    return [first, await result.innerText()]
}

const errorsOf = (page: Page) => {
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(String(error)))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    return errors
}

test('a compiled parent does not render a child with equal props again', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=1 changing=4', 'compiled fixed=1 changing=5'])
    expect(errors).toEqual([])
})

test('a parent with "use no memo" renders as plain React does', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'opted-out')).toEqual(['opted-out fixed=4 changing=4', 'opted-out fixed=6 changing=6'])
    expect(errors).toEqual([])
})

test('a parent that breaks a rule of React is not compiled and works as written', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 7}/memo`)
    expect(await lab(page, 'violator')).toEqual(['violator fixed=4 changing=4', 'violator fixed=6 changing=6'])
    expect(errors).toEqual([])
})

test('with the key off, the compiled parent renders as plain React does', async ({ page }) => {
    const errors = errorsOf(page)
    await page.goto(`http://127.0.0.1:${base + 8}/memo`)
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=4 changing=4', 'compiled fixed=6 changing=6'])
    expect(errors).toEqual([])
})

test('the example app of the other suites is built with the compiler on', async ({ page }) => {
    const errors = errorsOf(page)
    // baseURL is the server of start-server.sh: the build that every other spec of this directory uses.
    await page.goto('/memo')
    expect(await lab(page, 'compiled')).toEqual(['compiled fixed=1 changing=4', 'compiled fixed=1 changing=5'])
    expect(errors).toEqual([])
})
