import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { expect, test, type Page } from '@playwright/test'
import { type DevServer, nextApplied, nextLoad, nextReadyFrame, startDev, watchDevEvents } from './dev-server'

// `ferrobase dev` (docs/specs/2026-12-07-build-5d-web-dev-design.md, section 18, browser tests; the numbers are those
// of the spec). Fast Refresh is on (Task 30): a JavaScript change that a boundary takes is a hot update, a route or
// config change reloads the page, and a CSS change swaps the stylesheet with no reload. Task 31 adds the stage 2 tests. Each wait is made before the file changes: a page event (`ferrobase:dev`, `load`), a
// line of the server, or an element that the change makes. One server serves the file on `base + 10`; test 7 has its
// own on `base + 11`. The tests share the server and run one after the other (one worker): each test changes files
// that no later test reads in their first form, or puts them back.

const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

/** A syntax error in `app/Counter.tsx`: a `(` that does not close, on line 5. The parser finds the error at the next
 * token, on line 6 (`return`). */
const BROKEN_LINE = '    const [count, setCount] = useState(0'

let server: DevServer

test.beforeAll(async () => {
    server = await startDev(base + 10, [])
})

test.afterAll(async () => {
    await server?.stop()
})

/** The console errors and the page errors of `page`, from now on. */
function collectErrors(page: Page): string[] {
    const errors: string[] = []
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`)
    })
    page.on('pageerror', (error) => errors.push(error.message))
    return errors
}

/** Opens `path` of `dev` in `page`, with the dev events watched, and waits for the `ready` frame of the dev socket: the
 * server then knows the page, and a change after it reaches the page. */
async function open(page: Page, dev: DevServer, path: string) {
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
    expect(errors).toEqual([])
})

test('6 a syntax error shows the overlay and the fix removes it', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('count')).toHaveText('count:0')
    const good = readFileSync(join(server.app, 'app/Counter.tsx'), 'utf8')
    edit(server, 'app/Counter.tsx', (text) => text.replace('    const [count, setCount] = useState(0)', BROKEN_LINE))
    // The overlay's host has no box of its own (its content is fixed, in a shadow root): it is attached, not visible.
    const overlay = page.locator('#ferrobase-dev-overlay[data-kind="build"]')
    await overlay.waitFor({ state: 'attached' })
    await expect(overlay).toContainText('app/Counter.tsx:6')
    await expect(overlay.locator('[data-line="5"]')).toContainText(BROKEN_LINE.trim())
    await stay(page)
    // Stage 2 (Task 30): the fix is a hot update, not a reload.
    const applied = nextApplied(page)
    writeFileSync(join(server.app, 'app/Counter.tsx'), good)
    expect((await applied).result).toBe('refresh')
    expect(await stayed(page)).toBe(1)
    await expect(page.getByTestId('count')).toHaveText('count:0')
    await expect(page.locator('#ferrobase-dev-overlay')).toHaveCount(0)
    expect(errors).toEqual([])
})

test('7 a start with a broken file shows only the overlay', async ({ page }) => {
    const broken = await startDev(base + 11, [], (app) => {
        const counter = join(app, 'app/Counter.tsx')
        writeFileSync(counter, readFileSync(counter, 'utf8').replace('    const [count, setCount] = useState(0)', BROKEN_LINE))
    })
    try {
        const errors = collectErrors(page)
        await open(page, broken, '/')
        const overlay = page.locator('#ferrobase-dev-overlay[data-kind="build"]')
        await overlay.waitFor({ state: 'attached' })
        await expect(overlay).toContainText('app/Counter.tsx')
        await expect(page.getByTestId('title')).toHaveCount(0)
        const loaded = nextLoad(page)
        edit(broken, 'app/Counter.tsx', (text) => text.replace(BROKEN_LINE, '    const [count, setCount] = useState(0)'))
        await loaded
        await expect(page.getByTestId('count')).toHaveText('count:0')
        await expect(page.locator('#ferrobase-dev-overlay')).toHaveCount(0)
        expect(errors).toEqual([])
    } finally {
        await broken.stop()
    }
})

test('8 a new route file', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    // Two writes, each waited for: the new route is one batch and one reload, and the page's new dev socket must be
    // ready before a click opens a route (its lazy request names the page's client). The link is a hot update of the
    // home page (stage 2, Task 30).
    const routes = Promise.all([nextLoad(page), nextReadyFrame(page)])
    writeFileSync(join(server.app, 'app/extra.tsx'), 'export default function Extra() {\n    return <p data-testid="extra">EXTRA_PAGE</p>\n}\n')
    await routes
    const linked = nextApplied(page)
    edit(server, 'app/index.tsx', (text) => text.replace('<Link href="/about">About</Link>', '<Link href="/about">About</Link>\n            <Link href="/extra">Extra</Link>'))
    expect((await linked).result).toBe('refresh')
    const link = page.getByRole('link', { name: 'Extra' })
    await link.waitFor()
    await link.click()
    await expect(page.getByTestId('extra')).toHaveText('EXTRA_PAGE')
    expect(errors).toEqual([])
})

test('9 a module that only an unopened route imports', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    await stay(page)
    // The page holds no module of the route (lazy routes): the build sends it nothing (`none`), and the route's first
    // compile gives the new text. Spec 18 test 9: no reload (the plan's "stage 1 reloads" does not hold: spec 10 gives
    // `none` to a page that holds no changed module).
    const built = server.nextEvent('built')
    edit(server, 'lib/only-about.ts', (text) => text.replace('ABOUT_ONE', 'ABOUT_TWO'))
    const event = await built
    expect(event.changed).toEqual(['lib/only-about.ts'])
    expect(event.action).toBe('none')
    await page.getByRole('link', { name: 'About' }).click()
    await expect(page.getByTestId('about')).toHaveText('ABOUT_TWO')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('11 a change of server.ts', async ({ page }) => {
    const errors = collectErrors(page)
    await open(page, server, '/notes')
    await expect(page.getByTestId('notes-ready')).toHaveText('ready')
    await stay(page)
    const restarted = server.nextEvent('backend')
    edit(server, 'packages/notes/server.ts', (text) => text.replace('return { ...row, title }', "return { ...row, title: 'NEW:' + title }"))
    expect((await restarted).state).toBe('restarted')
    const title = `dev-11-${Date.now()}`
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

test('a hot update after a lazy compile and a full reload renders', async ({ page }) => {
    // The blocker of Task 30: the first lazy compile moves the code that the entry and the routes share (React DOM) into
    // a plain chunk, which a later load runs before the entry. The refresh script runs before every chunk (spec 22), so
    // React DOM finds the refresh runtime in its hook, and a hot update renders after the reload too.
    const errors = collectErrors(page)
    await open(page, server, '/')
    await expect(page.getByTestId('title')).toBeVisible()
    const ready = nextReadyFrame(page)
    await page.reload()
    await ready
    await countToThree(page)
    await stay(page)
    const applied = nextApplied(page)
    edit(server, 'app/Counter.tsx', (text) => text.replace('                inc\n', '                inc!\n'))
    expect((await applied).result).toBe('refresh')
    await expect(page.getByTestId('inc')).toHaveText('inc!')
    await expect(page.getByTestId('count')).toHaveText('count:3')
    expect(await stayed(page)).toBe(1)
    expect(errors).toEqual([])
})

test('14 two tabs get the same message', async ({ context }) => {
    const first = await context.newPage()
    const second = await context.newPage()
    const firstErrors = collectErrors(first)
    const secondErrors = collectErrors(second)
    await open(first, server, '/')
    await open(second, server, '/')
    await expect(first.getByTestId('label')).toHaveText('LABEL_ONE')
    await expect(second.getByTestId('label')).toHaveText('LABEL_ONE')
    // Stage 2 (Task 30): each tab applies the same hot update.
    const updates = [nextApplied(first), nextApplied(second)]
    edit(server, 'lib/label.ts', (text) => text.replace('LABEL_ONE', 'LABEL_TWO'))
    const results = await Promise.all(updates)
    expect(results.map((each) => each.result)).toEqual(['refresh', 'refresh'])
    await expect(first.getByTestId('label')).toHaveText('LABEL_TWO')
    await expect(second.getByTestId('label')).toHaveText('LABEL_TWO')
    expect([...firstErrors, ...secondErrors]).toEqual([])
})
