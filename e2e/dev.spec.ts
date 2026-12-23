import { randomUUID } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping'
import { expect, test, type Page } from '@playwright/test'
import { type DevServer, giveToken, nextApplied, nextLoad, nextReadyFrame, startDev, watchDevEvents } from './dev-server'

// `ferrobase dev` (docs/specs/2026-12-07-build-5d-web-dev-design.md, section 18, browser tests; the numbers are those
// of the spec). Fast Refresh is on: a JavaScript change that a boundary takes is a hot update, a route or config change
// reloads the page, and a CSS change swaps the stylesheet with no reload. Each test of a hot update puts
// `window.__stay = 1` first and asserts it at the end, so a reload cannot pass as a refresh. Each wait is made before
// the file changes: a page event (`ferrobase:dev`, `load`), a line of the server, or an element that the change makes.
// One server serves the file on `base + 10`; test 7 has its own on `base + 11`, test 15 its own with
// `--no-fast-refresh` on `base + 12`. The tests share the server and run one after the other (one worker): a test
// writes the whole text of a shared file (each write with a new token, so it is always a change), or puts a file back.

const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

/** A syntax error in `app/Counter.tsx`: a `(` that does not close, on line 5. The parser finds the error at the next
 * token, on line 6 (`return`). */
const GOOD_LINE = '    const [count, setCount] = useState(0)'
const BROKEN_LINE = '    const [count, setCount] = useState(0'

let server: DevServer

test.beforeAll(async () => {
    server = await startDev('fixture-dev', base + 10, [])
})

test.afterAll(async () => {
    await server?.stop()
})

/** The servers that a test starts for itself. A hook stops them: a `finally` of a test does not run when the test
 * times out. */
const ownServers: DevServer[] = []

test.afterEach(async () => {
    for (const own of ownServers.splice(0)) await own.stop()
})

async function startOwn(port: number, flags: string[], change?: (app: string) => void): Promise<DevServer> {
    const own = await startDev('fixture-dev', port, flags, change)
    ownServers.push(own)
    return own
}

/** The console errors and the page errors of `page`, from now on, except those that hold `caused` (an error that the
 * test makes on purpose). */
function collectErrors(page: Page, caused?: string): string[] {
    const errors: string[] = []
    const push = (text: string) => {
        if (caused === undefined || !text.includes(caused)) errors.push(text)
    }
    page.on('console', (message) => {
        if (message.type() === 'error') push(`${message.text()} (${message.location().url})`)
    })
    page.on('pageerror', (error) => push(error.message))
    return errors
}

/** Opens `path` of `dev` in `page`, with the dev events watched, and waits for the `ready` frame of the dev socket: the
 * server then knows the page, and a change after it reaches the page. The page gets alice's access token first. */
async function open(page: Page, dev: DevServer, path: string) {
    await giveToken(page, dev)
    await watchDevEvents(page)
    const ready = nextReadyFrame(page)
    await page.goto(`${dev.url}${path}`)
    await ready
}

/** Puts `window.__stay = 1`: a reload loses it. */
async function stay(page: Page) {
    await page.evaluate(() => {
        ;(window as unknown as { __stay: number }).__stay = 1
    })
}

async function stayed(page: Page): Promise<unknown> {
    return page.evaluate(() => (window as unknown as { __stay?: number }).__stay)
}

/** Clicks the counter to 3. */
async function countToThree(page: Page) {
    const inc = page.getByTestId('inc')
    for (let n = 1; n <= 3; n++) {
        await inc.click()
        await expect(page.getByTestId('count')).toHaveText(`count:${n}`)
    }
}

function edit(dev: DevServer, file: string, change: (text: string) => string) {
    const path = join(dev.app, file)
    const text = readFileSync(path, 'utf8')
    const changed = change(text)
    if (changed === text) throw new Error(`the change of ${file} changed nothing`)
    writeFileSync(path, changed)
}

/** A token that no earlier write of this run used. */
function token(): string {
    return randomUUID().slice(0, 8)
}

type CounterForm = {
    /** The text of the `inc` button. */
    text?: string
    /** The class of the wrapper `div`. */
    wrapperClass?: string
    /** A second `useState`: React mounts the component again. */
    secondState?: boolean
    /** A button `boom` whose click throws `E2E_THROW`. */
    thrower?: boolean
}

/** The lines of `app/Counter.tsx` in `form`. Line 5 is always `GOOD_LINE` (test 6 breaks it). With no `secondState`,
 * the hooks are those of the fixture, so a write keeps the state of the counter. */
function counterLines({ text = 'inc', wrapperClass, secondState = false, thrower = false }: CounterForm): string[] {
    const wrapper = wrapperClass === undefined ? '<div data-testid="counter">' : `<div data-testid="counter" className="${wrapperClass}">`
    const lines = [
        "import { useState } from 'react'",
        "import { label } from '../lib/label'",
        '',
        'export function Counter() {',
        GOOD_LINE,
        ...(secondState ? ['    const [other] = useState(0)'] : []),
        '    return (',
        `        ${wrapper}`,
        '            <button type="button" data-testid="inc" onClick={() => setCount(count + 1)}>',
        `                ${text}`,
        '            </button>',
        `            <span data-testid="count">{\`count:\${count}\`}</span>`,
        '            <span data-testid="label">{label()}</span>',
        ...(secondState ? ['            <span data-testid="other">{other}</span>'] : []),
        ...(thrower
            ? [
                  '            <button type="button" data-testid="boom" onClick={() => {',
                  "                throw new Error('E2E_THROW')",
                  '            }}>',
                  '                boom',
                  '            </button>',
              ]
            : []),
        '        </div>',
        '    )',
        '}',
    ]
    return lines
}

/** Writes the whole `app/Counter.tsx` of `dev` in `form`, with the `inc` text `inc <a new token>` unless `form` names
 * one. Returns the lines that it wrote. */
function writeCounter(dev: DevServer, form: CounterForm = {}): string[] {
    const lines = counterLines({ text: `inc ${token()}`, ...form })
    writeFileSync(join(dev.app, 'app/Counter.tsx'), `${lines.join('\n')}\n`)
    return lines
}

test('1 a changed component keeps its state', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    await stay(page)
    const applied = nextApplied(page)
    const text = `inc ${token()}`
    writeCounter(server, { text })
    const event = await applied
    expect(event.result).toBe('refresh')
    expect(event.build).toBeGreaterThan(1)
    await expect(page.getByTestId('inc')).toHaveText(text)
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('2 a second useState mounts the component again with no reload', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    await stay(page)
    const mounted = nextApplied(page)
    writeCounter(server, { secondState: true })
    expect((await mounted).result).toBe('refresh')
    await expect(page.getByTestId('other')).toHaveText('0')
    await expect(page.getByTestId('count')).toHaveText('count:0')
    // The hooks of the fixture again, so that the later tests keep their counter.
    const back = nextApplied(page)
    writeCounter(server)
    expect((await back).result).toBe('refresh')
    await expect(page.getByTestId('other')).toHaveCount(0)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('3 a changed helper module', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    await stay(page)
    const applied = nextApplied(page)
    const label = `LABEL_${token()}`
    writeFileSync(join(server.app, 'lib/label.ts'), `export const label = () => '${label}'\n`)
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('label')).toHaveText(label)
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

// Spec 11, the table: a file that exports a component and another value is no boundary, so the files that import it
// run again. A route that exports only a component takes the update (rule 4); when the walk reaches the entry with no
// boundary, the page reloads.
test('4 a file with a component and a constant runs again through the route that imports it', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/mixed-page')
    await expect(page.getByTestId('mixed')).toHaveText(/^MIXED LIMIT_\w+$/)
    await stay(page)
    const applied = nextApplied(page)
    const limit = `LIMIT_${token()}`
    edit(server, 'lib/Mixed.tsx', (text) => text.replace(/LIMIT_\w+/, limit))
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('mixed')).toHaveText(`MIXED ${limit}`)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('4 a route with a component and a constant reloads', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/mixed-route')
    await expect(page.getByTestId('mixed-route')).toHaveText(/^ROUTE_\w+$/)
    const loaded = nextLoad(page)
    const applied = server.nextEvent('applied')
    const limit = `ROUTE_${token()}`
    edit(server, 'app/mixed-route.tsx', (text) => text.replace(/ROUTE_(?!LIMIT)\w+/, limit))
    expect((await applied).result).toBe('reload')
    await loaded
    await expect(page.getByTestId('mixed-route')).toHaveText(limit)
    expect(errors).toEqual([])
})

test('4 a change of the root layout reloads', async ({ page }) => {
    // One calls the root layout as a function and keeps its first module, so no hot update can reach it (spec 11, the
    // table): the dev build gives it no dev footer, it is no boundary, and the walk reaches the entry.
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    const loaded = nextLoad(page)
    const applied = server.nextEvent('applied')
    const mark = `LAYOUT_${token()}`
    const layout = [
        "import { Slot } from 'one'",
        "import './global.css'",
        '',
        'export default function Layout() {',
        `    return <div data-testid="layout" data-mark="${mark}"><Slot /></div>`,
        '}',
        '',
    ]
    writeFileSync(join(server.app, 'app/_layout.tsx'), layout.join('\n'))
    expect((await applied).result).toBe('reload')
    await loaded
    await expect(page.getByTestId('layout')).toHaveAttribute('data-mark', mark)
    await expect(page.getByTestId('title')).toBeVisible()
    expect(errors).toEqual([])
})

test('5 a css change keeps the state of the page', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    const title = page.getByTestId('title')
    await expect(title).toHaveCSS('color', 'rgb(255, 0, 0)')
    await stay(page)
    const applied = nextApplied(page)
    edit(server, 'app/global.css', (text) => text.replace('rgb(255, 0, 0)', 'rgb(0, 0, 255)'))
    expect((await applied).result).toBe('css')
    expect(await title.evaluate((element) => getComputedStyle(element).color)).toBe('rgb(0, 0, 255)')
    expect(await stayed(page)).toBe(1)
    await expect(page.getByTestId('count')).toHaveText('count:3')
    // Back to red, for the later tests.
    const back = nextApplied(page)
    edit(server, 'app/global.css', (text) => text.replace('rgb(0, 0, 255)', 'rgb(255, 0, 0)'))
    expect((await back).result).toBe('css')
    expect(errors).toEqual([])
})

test('5 a new tailwind class keeps the state of the page', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    const counter = page.getByTestId('counter')
    await stay(page)
    // One update with both parts: the shell loads the stylesheet first, so the class has its rule when it shows.
    const applied = nextApplied(page)
    writeCounter(server, { wrapperClass: 'mt-[13px]' })
    expect((await applied).result).toBe('refresh')
    expect(await counter.evaluate((element) => getComputedStyle(element).marginTop)).toBe('13px')
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('6 a syntax error and its fix keep the state', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await countToThree(page)
    await stay(page)
    const good = readFileSync(join(server.app, 'app/Counter.tsx'), 'utf8')
    edit(server, 'app/Counter.tsx', (text) => text.replace(GOOD_LINE, BROKEN_LINE))
    // The overlay's host has no box of its own (its content is fixed, in a shadow root): it is attached, not visible.
    const overlay = page.locator('#ferrobase-dev-overlay[data-kind="build"]')
    await overlay.waitFor({ state: 'attached' })
    await expect(overlay).toContainText('app/Counter.tsx:6')
    await expect(overlay.locator('[data-line="5"]')).toContainText(BROKEN_LINE.trim())
    // The fix is a hot update, not a reload.
    const applied = nextApplied(page)
    writeFileSync(join(server.app, 'app/Counter.tsx'), good)
    expect((await applied).result).toBe('refresh')
    await expect(page.locator('#ferrobase-dev-overlay')).toHaveCount(0)
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('7 a start with a broken file shows only the overlay', async ({ page }) => {
    const broken = await startOwn(base + 11, [], (app) => {
        const counter = join(app, 'app/Counter.tsx')
        writeFileSync(counter, readFileSync(counter, 'utf8').replace(GOOD_LINE, BROKEN_LINE))
    })
    const errors = collectErrors(page)
    await open(page, broken, '/')
    const overlay = page.locator('#ferrobase-dev-overlay[data-kind="build"]')
    await overlay.waitFor({ state: 'attached' })
    await expect(overlay).toContainText('app/Counter.tsx')
    await expect(page.getByTestId('title')).toHaveCount(0)
    const loaded = nextLoad(page)
    edit(broken, 'app/Counter.tsx', (text) => text.replace(BROKEN_LINE, GOOD_LINE))
    await loaded
    await expect(page.getByTestId('count')).toHaveText('count:0')
    await expect(page.locator('#ferrobase-dev-overlay')).toHaveCount(0)
    expect(errors).toEqual([])
})

test('8 a new route file', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    // Two writes, each waited for: the new route is one batch and one reload, and the page's new dev socket must be
    // ready before a click opens a route (its lazy request names the page's client). The link is a hot update of the
    // home page.
    const routes = Promise.all([nextLoad(page), nextReadyFrame(page)])
    writeFileSync(join(server.app, 'app/extra.tsx'), 'export default function Extra() {\n    return <p data-testid="extra">EXTRA_PAGE</p>\n}\n')
    await routes
    // The home route runs after the load (it is a lazy route): the update must find it run, else rule 3 skips it.
    await expect(page.getByTestId('title')).toBeVisible()
    const linked = nextApplied(page)
    edit(server, 'app/index.tsx', (text) => text.replace('<Link href="/about">About</Link>', '<Link href="/about">About</Link>\n            <Link href="/extra">Extra</Link>'))
    expect((await linked).result).toBe('refresh')
    const link = page.getByRole('link', { name: 'Extra' })
    await link.waitFor()
    await link.click()
    await expect(page.getByTestId('extra')).toHaveText('EXTRA_PAGE')
    expect(errors).toEqual([])
})

test('9 a module of an unopened route', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    await stay(page)
    // The page holds no module of the route (lazy routes): the build sends it nothing (`none`), and the route's first
    // compile gives the new text.
    const built = server.nextEvent('built')
    const about = `ABOUT_${token()}`
    writeFileSync(join(server.app, 'lib/only-about.ts'), `// Only \`app/about.tsx\` imports this module.\nexport const aboutText = () => '${about}'\n`)
    const event = await built
    expect(event.changed).toEqual(['lib/only-about.ts'])
    expect(event.action).toBe('none')
    await page.getByRole('link', { name: 'About' }).click()
    await expect(page.getByTestId('about')).toHaveText(about)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

/** The step of `e2e/react-compiler.spec.ts` for the compiled parent up to its first report: 3 ticks and a report. */
async function compiledReport(page: Page): Promise<string> {
    const result = page.getByTestId('compiled-result')
    await page.getByTestId('compiled-report').click()
    await expect(result).toHaveText(/^compiled fixed=\d+ changing=\d+$/)
    return result.innerText()
}

/** The two counts of a report line. */
function counts(line: string): { fixed: number; changing: number } {
    const match = /fixed=(\d+) changing=(\d+)$/.exec(line)
    if (!match) throw new Error(`no counts in ${line}`)
    return { fixed: Number(match[1]), changing: Number(match[2]) }
}

test('10 the lab page of React Compiler', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/memo')
    const tick = page.getByTestId('compiled-tick')
    for (let n = 1; n <= 3; n++) {
        await tick.click()
        await expect(tick).toHaveText(`compiled tick ${n}`)
    }
    expect(await compiledReport(page)).toBe('compiled fixed=1 changing=4')
    await stay(page)
    const applied = nextApplied(page)
    const text = `compiled report ${token()}`
    edit(server, 'app/memo.tsx', (source) => source.replace(/<Text>compiled report[^<]*<\/Text>/, `<Text>${text}</Text>`))
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('compiled-report')).toHaveText(text)
    // The state stays: the tick count did not go back to 0.
    await expect(tick).toHaveText('compiled tick 3')
    // The refresh renders each component of the module again, once (React clears the memo cache of a changed
    // component). After it the parent is compiled again: a tick renders `Changing` again (a changed prop) and not
    // `Fixed` (equal props).
    const after = counts(await compiledReport(page))
    expect(after).toEqual({ fixed: 2, changing: 5 })
    await tick.click()
    await expect(tick).toHaveText('compiled tick 4')
    await page.getByTestId('compiled-report').click()
    const result = page.getByTestId('compiled-result')
    await expect(result).toHaveText(`compiled fixed=${after.fixed} changing=${after.changing + 1}`)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('11 a change of the server code', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/notes')
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    await stay(page)
    const restarted = server.nextEvent('backend')
    edit(server, 'packages/notes/server/index.ts', (text) =>
        text.replace('record.title = record.title.trim()', "record.title = 'NEW:' + record.title.trim()"),
    )
    expect((await restarted).state).toBe('restarted')
    const title = `dev-11-${token()}`
    await page.getByTestId('note-title').fill(title)
    await page.getByTestId('note-add').click()
    await expect(page.getByTestId('note').filter({ hasText: `NEW:${title}` })).toHaveCount(1)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('12 a rule change in schema.ts', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/notes')
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    const loaded = nextLoad(page)
    edit(server, 'packages/notes/schema.ts', (text) => text.replace('read: () => and(),', 'read: (author) => or(eq(author.user, user.id), and()),'))
    await loaded
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    expect(errors).toEqual([])
})

test('13 one sync socket before and after a component change', async ({ page }) => {
    const errors = collectErrors(page)
    // The sync socket of the app is `/ws`; the dev socket (`/__ferrobase/dev/ws`) is not counted.
    let syncSockets = 0
    page.on('websocket', (socket) => {
        if (new URL(socket.url()).pathname === '/ws') syncSockets++
    })
    // The notes page is the page that opens the sync connection (`lib/db.ts`); its component is in `app/notes.tsx`.
    await open(page, server, '/notes')
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    expect(syncSockets).toBe(1)
    await stay(page)
    const applied = nextApplied(page)
    const add = `Add ${token()}`
    edit(server, 'app/notes.tsx', (text) => text.replace(/>\n {16}Add[^\n]*\n/, `>\n                ${add}\n`))
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('note-add')).toHaveText(add)
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    expect(syncSockets).toBe(1)
    expect(await stayed(page)).toBe(1)
    // A change of the module that opens the connection: its new run opens a second one, so the page loads again.
    const loaded = nextLoad(page)
    edit(server, 'lib/db.ts', (text) => `${text.replace(/\nexport const dbMark = .*\n/, '\n')}export const dbMark = '${token()}'\n`)
    await loaded
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    expect(errors).toEqual([])
})

// NB-3: a reloaded page imports its first route before its dev socket says `hello`. The test makes that order sure:
// the `hello` of the reloaded page goes to the server only after the page asked for a lazy chunk with its client id.
// The server holds the request until the `hello`, and the route opens with no error.
test('13 a route opens when the dev socket says hello after the lazy request', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/notes')
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    // The client ids of the lazy requests, and the `hello` that waits for one of them with the page frames after it (in
    // their order); the second event sends them. `sent` counts the `hello` frames that went through the route.
    const asked = new Set<string>()
    let kept: { client: string; frames: (string | Buffer)[]; send: (frame: string | Buffer) => void } | undefined
    let sent = 0
    const release = () => {
        if (kept !== undefined && asked.has(kept.client)) {
            const { frames, send } = kept
            kept = undefined
            sent += 1
            for (const frame of frames) send(frame)
        }
    }
    page.on('request', (request) => {
        const url = new URL(request.url())
        const client = url.searchParams.get('client')
        if (url.pathname === '/__ferrobase/dev/lazy' && client !== null) {
            asked.add(client)
            release()
        }
    })
    // Only the sockets made after this call are routed: those of the reloaded page.
    await page.routeWebSocket(/\/__ferrobase\/dev\/ws$/, (socket) => {
        const toServer = socket.connectToServer()
        let first = true
        let held: (string | Buffer)[] | undefined
        socket.onMessage((message) => {
            if (!first) {
                // A frame after a `hello` that waits goes after it.
                if (kept !== undefined && kept.frames === held) kept.frames.push(message)
                else toServer.send(message)
                return
            }
            first = false
            const hello = JSON.parse(String(message)) as { t: string; client: string }
            expect(hello.t).toBe('hello')
            held = [message]
            kept = { client: hello.client, frames: held, send: (frame) => toServer.send(frame) }
            release()
        })
    })
    const loaded = nextLoad(page)
    edit(server, 'lib/db.ts', (text) => `${text.replace(/\nexport const dbMark = .*\n/, '\n')}export const dbMark = '${token()}'\n`)
    await loaded
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    expect(kept).toBeUndefined()
    expect(sent).toBe(1)
    expect(errors).toEqual([])
})

test('14 two tabs get the same update', async ({ context }) => {
    const first = await context.newPage()
    const second = await context.newPage()
    const firstErrors = collectErrors(first)
    const secondErrors = collectErrors(second)
    await open(first, server, '/')
    await open(second, server, '/')
    const before = /'(\w+)'/.exec(readFileSync(join(server.app, 'lib/label.ts'), 'utf8'))?.[1]
    await expect(first.getByTestId('label')).toHaveText(before!)
    await expect(second.getByTestId('label')).toHaveText(before!)
    const updates = [nextApplied(first), nextApplied(second)]
    const label = `LABEL_${token()}`
    writeFileSync(join(server.app, 'lib/label.ts'), `export const label = () => '${label}'\n`)
    const results = await Promise.all(updates)
    expect(results.map((each) => each.result)).toEqual(['refresh', 'refresh'])
    await expect(first.getByTestId('label')).toHaveText(label)
    await expect(second.getByTestId('label')).toHaveText(label)
    expect([...firstErrors, ...secondErrors]).toEqual([])
})

test('15 --no-fast-refresh', async ({ page }) => {
    const plain = await startOwn(base + 12, ['--no-fast-refresh'])
    const errors = collectErrors(page)
    await open(page, plain, '/')
    await countToThree(page)
    // A component change loads the page again.
    const loaded = Promise.all([nextLoad(page), nextReadyFrame(page)])
    const text = `inc ${token()}`
    writeCounter(plain, { text })
    await loaded
    await expect(page.getByTestId('inc')).toHaveText(text)
    await expect(page.getByTestId('count')).toHaveText('count:0')
    // A CSS change swaps the stylesheet with no reload.
    await stay(page)
    const applied = nextApplied(page)
    edit(plain, 'app/global.css', (source) => source.replace('rgb(255, 0, 0)', 'rgb(0, 0, 255)'))
    expect((await applied).result).toBe('css')
    await expect(page.getByTestId('title')).toHaveCSS('color', 'rgb(0, 0, 255)')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

/** The first frame of `stack` in a patch: its URL, line and column (1-based, as a stack gives them). */
function patchFrame(stack: string): { url: string; line: number; column: number } {
    const match = /(https?:\/\/[^\s()]+\/__ferrobase\/dev\/payload\/[^\s():]+):(\d+):(\d+)/.exec(stack)
    if (!match) throw new Error(`no frame of a patch in:\n${stack}`)
    return { url: match[1], line: Number(match[2]), column: Number(match[3]) }
}

test('16 a source map', async ({ page }) => {
    const errors = collectErrors(page, 'E2E_THROW')
    await open(page, server, '/')
    await expect(page.getByTestId('count')).toBeVisible()
    await stay(page)
    const applied = nextApplied(page)
    const lines = writeCounter(server, { thrower: true })
    const throwLine = lines.findIndex((line) => line.includes('E2E_THROW')) + 1
    expect((await applied).result).toBe('refresh')
    const thrown = page.waitForEvent('pageerror')
    await page.getByTestId('boom').click()
    const error = await thrown
    expect(error.message).toBe('E2E_THROW')
    const frame = patchFrame(error.stack ?? '')
    const response = await page.request.get(`${frame.url}.map`)
    expect(response.status()).toBe(200)
    const map = new TraceMap(await response.text())
    // A stack's column is 1-based; trace-mapping's is 0-based.
    const original = originalPositionFor(map, { line: frame.line, column: frame.column - 1 })
    expect(original.source).toMatch(/(^|\/)app\/Counter\.tsx$/)
    expect(original.line).toBe(throwLine)
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('a hot update after a lazy compile and a full reload renders', async ({ page }) => {
    // The blocker of Task 30: the first lazy compile moves the code that the entry and the routes share (React DOM) into
    // a plain chunk, which a later load runs before the entry. The refresh script runs before every chunk (spec 22), so
    // React DOM finds the refresh runtime in its hook, and a hot update renders after the reload too.
    // The test opens a lazy route itself (review 30), so it holds when it runs alone.
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    await page.getByRole('link', { name: 'About' }).click()
    await expect(page.getByTestId('about')).toBeVisible()
    await page.goBack()
    await expect(page.getByTestId('title')).toBeVisible()
    const scripts: string[] = []
    page.on('request', (request) => {
        if (request.resourceType() === 'script') scripts.push(new URL(request.url()).pathname)
    })
    const ready = nextReadyFrame(page)
    await page.reload()
    await ready
    // After the lazy compile the entry imports a plain shared chunk (React DOM), and it loads after the refresh script.
    const shared = scripts.findIndex((path) => /^\/assets\/chunk-/.test(path) && !path.includes('rolldown-runtime'))
    expect(shared, JSON.stringify(scripts)).toBeGreaterThan(-1)
    expect(scripts.indexOf('/__ferrobase/dev/refresh.js'), JSON.stringify(scripts)).toBeGreaterThan(-1)
    expect(scripts.indexOf('/__ferrobase/dev/refresh.js')).toBeLessThan(shared)
    await countToThree(page)
    await stay(page)
    const applied = nextApplied(page)
    const text = `inc ${token()}`
    writeCounter(server, { text })
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('inc')).toHaveText(text)
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})
