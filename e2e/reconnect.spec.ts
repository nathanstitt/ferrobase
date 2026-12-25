import { spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { type Browser, expect, type Page, test, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { createUsers, signIn, tokenFor, type UserName } from './sign-in'
import { testHome } from './test-home'
import { testId } from './test-id'

// Reconnect in the browser (design 2a, section 15, "Browser"). Alice's page loads through a TCP proxy
// (e2e/proxy.ts) that a test cuts; Bob's page and a fresh page of Alice connect to the server directly.
// The tests read the page's WebSocket frames: after a reconnect, every resumed subscription gets a `delta`
// and no `snapshot`. This holds also for the notes list, a `sub` with `expand`, and for the key subscription of the
// authors that keeps its related rows live (spec 2b revised, section 12). No test reloads Alice's page: a value on
// `window` that the test sets before the cut is still there after the reconnect. Each wait is on an event (a frame, a row), never on a time.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

interface Frame {
    t: string
    id?: string
    sub?: string
    key?: string
    collection?: string
    where?: unknown
    limit?: number
    since?: number
    expand?: string[]
    until?: unknown
    ok?: boolean
    event?: string
    row?: { title?: string }
    rows?: { title?: string }[]
    ops?: { row?: { title?: string } }[]
}

interface Socket {
    socket: WebSocket
    sent: Frame[]
    received: Frame[]
    closed: Promise<unknown>
}

interface Opened {
    page: Page
    errors: string[]
    sockets: Socket[]
}

let proxy: Proxy | undefined
const contexts = contextList()

// The pages close before the proxy: a proxy that closes first makes each page behind it connect again to a closed port.
test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
})

/** Opens a page of the user named `user` at `base` in its own context (the page signs in), and records its errors and its WebSocket frames. */
async function open(browser: Browser, base: string, user: UserName): Promise<Opened> {
    const page = await (await contexts.newContext(browser)).newPage()
    const errors: string[] = []
    const sockets: Socket[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
        // Any message of TanStack DB is a finding: the adapter must give core no reason for one.
        else if (message.text().includes('[TanStack DB]')) errors.push(message.text())
    })
    page.on('websocket', (socket) => {
        // A page that closes first ends the wait with an error, which no test reads.
        const closed = socket.waitForEvent('close', { timeout: 0 }).catch(() => undefined)
        const entry: Socket = { socket, sent: [], received: [], closed }
        socket.on('framesent', ({ payload }) => entry.sent.push(JSON.parse(String(payload)) as Frame))
        socket.on('framereceived', ({ payload }) => entry.received.push(JSON.parse(String(payload)) as Frame))
        sockets.push(entry)
    })
    await signIn(page, user, base)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return { page, errors, sockets }
}

const direct = `http://127.0.0.1:${port}`

const add = async (page: Page, title: string) => {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

/** The titles of the full list, in the order on the page. */
const titles = (page: Page) =>
    page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

/** The titles of the "First five" list, in the order on the page. */
const firstFive = (page: Page) => page.locator('[data-testid^="first-five-row-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

/** The answer (`delta`, `snapshot` or `error`) to each `sub` with `since` of a socket; undefined while it has none. */
function resumedAnswers(socket: Socket): (string | undefined)[] {
    return socket.sent
        .filter((frame) => frame.t === 'sub' && frame.since !== undefined)
        .map((sub) => socket.received.find((frame) => ['delta', 'snapshot', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === sub.id)?.t)
}

/** The answer (`snapshot`, `delta` or `error`) to each `sub` with `expand` of a socket; undefined while it has none. */
function expandAnswers(socket: Socket): (string | undefined)[] {
    return socket.sent
        .filter((frame) => frame.t === 'sub' && frame.expand !== undefined)
        .map((sub) => socket.received.find((frame) => ['delta', 'snapshot', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === sub.id)?.t)
}

/** The snapshots of a socket that answer a `sub` with `since`: none, when every resumed subscription takes a delta. */
function snapshotsOfResumed(socket: Socket): Frame[] {
    const resumed = new Set(socket.sent.filter((frame) => frame.t === 'sub' && frame.since !== undefined).map((frame) => frame.id))
    return socket.received.filter((frame) => frame.t === 'snapshot' && resumed.has(frame.sub))
}

/** True when every `sub` of the socket has its answer (a snapshot, a delta or an error), and there is one. */
function allAnswered(socket: Socket | undefined): boolean {
    const subs = socket?.sent.filter((frame) => frame.t === 'sub') ?? []
    const answered = (sub: Frame) => socket?.received.some((frame) => ['snapshot', 'delta', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === sub.id)
    return subs.length >= 3 && subs.every(answered)
}

/** The titles of the snapshot of the "First five" window (the notes `sub` with a limit) on a socket; undefined until it comes. */
function windowSnapshotTitles(socket: Socket | undefined): string[] | undefined {
    const window = socket?.sent.find((frame) => frame.t === 'sub' && frame.collection === 'notes/notes' && frame.limit !== undefined)
    const snapshot = socket?.received.find((frame) => frame.t === 'snapshot' && frame.sub === window?.id)
    return snapshot?.rows?.map((row) => row.title ?? '')
}

/**
 * True when the write of the note `title` is stored and the server's row reached every notes
 * subscription of the socket (the full list and the window: each `sub` with no `where`). Until then
 * the row on the page is only optimistic: it is not a row of a subscription.
 */
function writeReachedSubscriptions(socket: Socket | undefined, title: string): boolean {
    const write = socket?.sent.find((frame) => frame.t === 'write' && frame.ops?.[0]?.row?.title === title)
    const stored = socket?.received.some((frame) => frame.t === 'writeResult' && frame.id === write?.id && frame.ok === true) ?? false
    const subs = socket?.sent.filter((frame) => frame.t === 'sub' && frame.collection === 'notes/notes' && frame.where === null) ?? []
    const inserted = (sub: Frame) =>
        socket?.received.some((frame) => frame.t === 'change' && frame.sub === sub.id && frame.event === 'insert' && frame.row?.title === title)
    return stored && subs.length >= 2 && subs.every(inserted)
}

/** Alice through the proxy, with all three subscriptions answered, and a marker on `window` that a reload would lose. */
async function aliceThroughProxy(browser: Browser): Promise<Opened> {
    proxy = await startProxy(port)
    const alice = await open(browser, `http://127.0.0.1:${proxy.port}`, 'alice')
    await expect.poll(() => allAnswered(alice.sockets[0])).toBe(true)
    await alice.page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
    return alice
}

/** Cuts Alice's socket and keeps her away until `release`. */
async function cut(alice: Opened): Promise<void> {
    const first = alice.sockets.at(-1)
    if (!proxy || !first) throw new Error('no proxy or socket')
    proxy.hold()
    proxy.cut()
    await first.closed
}

/** Lets Alice in again and waits until every resumed subscription of the new socket has its answer. */
async function reconnect(alice: Opened, before: number): Promise<Socket> {
    proxy?.release()
    // The reconnected socket is a socket after the first `before` that sends the live subscriptions again with their
    // numbers: the "First five" window and the user's row (at least), and the full list with `expand`.
    const resumed = () =>
        alice.sockets
            .slice(before)
            .find(
                (socket) =>
                    resumedAnswers(socket).length >= 2 &&
                    expandAnswers(socket).length === 1 &&
                    resumedAnswers(socket).every((answer) => answer !== undefined)
            )
    await expect.poll(() => resumed() !== undefined).toBe(true)
    const socket = resumed()
    if (!socket) throw new Error('no resumed socket')
    return socket
}

/** The page was not loaded again: the marker that the test set before the cut is still there. */
async function notReloaded(alice: Opened): Promise<void> {
    expect(await alice.page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)
}

test('a cut while Bob adds, edits and deletes notes: after the reconnect Alice sees what a fresh page sees, from deltas and with no reload', async ({ browser }) => {
    const bob = await open(browser, direct, 'bob')
    for (const title of ['R1 kept', 'R1 private soon', 'R1 deleted soon']) {
        await add(bob.page, title)
        await expect(rowWithTitle(bob.page, title)).toBeVisible()
    }
    const alice = await aliceThroughProxy(browser)
    await expect(rowWithTitle(alice.page, 'R1 deleted soon')).toBeVisible()
    await expect(rowWithTitle(alice.page, 'R1 private soon')).toBeVisible()

    await cut(alice)
    // While Alice is away: a new note, an edit that hides a note from her, and a delete.
    await add(bob.page, 'R1 added while away')
    await expect(rowWithTitle(bob.page, 'R1 added while away')).toBeVisible()
    await rowWithTitle(bob.page, 'R1 private soon').locator('[data-testid^="note-toggle-private-"]').click()
    await expect(rowWithTitle(bob.page, 'R1 private soon').locator('[data-testid^="note-toggle-private-"]')).toHaveText('Make public')
    await rowWithTitle(bob.page, 'R1 deleted soon').locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(bob.page, 'R1 deleted soon')).toHaveCount(0)

    const second = await reconnect(alice, 1)
    await expect(rowWithTitle(alice.page, 'R1 added while away')).toBeVisible()
    await expect(rowWithTitle(alice.page, 'R1 deleted soon')).toHaveCount(0)
    await expect(rowWithTitle(alice.page, 'R1 private soon')).toHaveCount(0)
    const fresh = await open(browser, direct, 'alice')
    await expect.poll(() => titles(alice.page)).toEqual(await titles(fresh.page))
    // Every resumed subscription got a delta. A snapshot on the new socket answers only a new load (a
    // repair of the window after the delete, with no number), never a resumed subscription.
    expect(resumedAnswers(second).filter((answer) => answer !== 'delta')).toEqual([])
    expect(snapshotsOfResumed(second)).toEqual([])
    expect(expandAnswers(second)).toEqual(['delta'])
    await notReloaded(alice)
    for (const page of [alice, bob, fresh]) expect(page.errors).toEqual([])
})

test('a write whose answer the cut drops is sent again and applied once: one row, no error', async ({ browser }) => {
    const bob = await open(browser, direct, 'bob')
    const alice = await aliceThroughProxy(browser)
    // The server's answers to Alice stay in the proxy; her frames still reach the server.
    proxy?.freezeReplies()
    await add(alice.page, 'R2 written once')
    // The server committed it: Bob sees it. Alice got no answer, so her write still waits.
    await expect(rowWithTitle(bob.page, 'R2 written once')).toBeVisible()
    // Bob's page does not order the frame events of Alice's page: the test waits for the frame in the record.
    const first = alice.sockets[0]
    const written = () => first?.sent.find((frame) => frame.t === 'write' && frame.ops?.[0]?.row?.title === 'R2 written once')
    await expect.poll(() => written()?.key).toBeDefined()
    const sent = written()
    expect(first?.received.some((frame) => frame.t === 'writeResult' && frame.id === sent?.id)).toBe(false)

    await cut(alice)
    const second = await reconnect(alice, 1)
    // The write went out again with the same key, and got the stored answer.
    await expect.poll(() => second.received.some((frame) => frame.t === 'writeResult' && frame.ok === true)).toBe(true)
    expect(second.sent.filter((frame) => frame.t === 'write').map((frame) => frame.key)).toEqual([sent?.key])
    await expect(rowWithTitle(alice.page, 'R2 written once')).toHaveCount(1)
    await expect(rowWithTitle(bob.page, 'R2 written once')).toHaveCount(1)
    await expect(alice.page.getByTestId('note-error')).toHaveCount(0)
    expect(resumedAnswers(second).filter((answer) => answer !== 'delta')).toEqual([])
    expect(snapshotsOfResumed(second)).toEqual([])
    expect(expandAnswers(second)).toEqual(['delta'])
    await notReloaded(alice)
    for (const page of [alice, bob]) expect(page.errors).toEqual([])
})

test('a note that Alice adds while she is away is sent once after the reconnect, and Bob sees it once', async ({ browser }) => {
    const bob = await open(browser, direct, 'bob')
    const alice = await aliceThroughProxy(browser)
    await cut(alice)
    // Made while the socket is down: it shows at once (optimistic), and waits for the reconnect.
    await add(alice.page, 'R3 written while away')
    await expect(rowWithTitle(alice.page, 'R3 written while away')).toHaveCount(1)
    const second = await reconnect(alice, 1)
    await expect.poll(() => second.received.some((frame) => frame.t === 'writeResult' && frame.ok === true)).toBe(true)
    expect(second.sent.filter((frame) => frame.t === 'write')).toHaveLength(1)
    await expect(rowWithTitle(bob.page, 'R3 written while away')).toHaveCount(1)
    await expect(rowWithTitle(alice.page, 'R3 written while away')).toHaveCount(1)
    await expect(alice.page.getByTestId('note-error')).toHaveCount(0)
    await notReloaded(alice)
    for (const page of [alice, bob]) expect(page.errors).toEqual([])
})

// "! a" sorts before the titles of the other tests (by bytes: the space after "!" is below every letter); the
// expected window is computed from the window before the cut, so a note that sorts before it does not matter.
test('the First five list is right after a cut while Bob adds a note that sorts first', async ({ browser }) => {
    const bob = await open(browser, direct, 'bob')
    const alice = await aliceThroughProxy(browser)
    // The baseline is the window as the server gave it, and the page shows all of it before the cut: a
    // read of the page alone can come before the page renders the window's snapshot.
    // `aliceThroughProxy` waited for the answer of every `sub`, so the window's snapshot is there.
    const before = windowSnapshotTitles(alice.sockets[0]) ?? []
    await expect.poll(() => firstFive(alice.page)).toEqual(before)
    await cut(alice)
    await add(bob.page, '! a cut first')
    await expect(rowWithTitle(bob.page, '! a cut first')).toBeVisible()
    const second = await reconnect(alice, 1)
    // The window that the server must give now: the new note among the five before the cut, by bytes (notes that
    // other tests left can sort before it, so it need not be first).
    const expected = [...before, '! a cut first'].sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b))).slice(0, 5)
    await expect.poll(() => firstFive(alice.page)).toEqual(expected)
    const fresh = await open(browser, direct, 'alice')
    await expect.poll(() => firstFive(fresh.page)).toEqual(expected)
    await expect.poll(() => firstFive(alice.page)).toEqual(await firstFive(fresh.page))
    // The window was sent again with its end (or as an open window), never with its limit, and got a delta.
    const resumed = second.sent.filter((frame) => frame.t === 'sub' && frame.since !== undefined)
    expect(resumed.filter((frame) => 'limit' in frame)).toEqual([])
    expect(resumedAnswers(second).filter((answer) => answer !== 'delta')).toEqual([])
    expect(snapshotsOfResumed(second)).toEqual([])
    expect(expandAnswers(second)).toEqual(['delta'])
    await notReloaded(alice)
    for (const page of [alice, bob, fresh]) expect(page.errors).toEqual([])
})

test.describe('a sync problem after the first load', () => {
    // A server of its own, with a small row limit (the hidden test flag `--row-limit`: the most rows of a snapshot and the
    // most entries of a delta), so that one small write of Bob passes it. A write of more than 10 000 notes (the production
    // limit) made about 20 000 hook calls in batches of 1000, whose wall time passed the wall limit for hooks (5 s) on a
    // loaded host: the write failed with `hook_timeout` (Task 12 of plan test-e2e).
    const ownPort = port + 7
    const rowLimit = 10
    const binary = join(import.meta.dirname, '..', 'target/release/ferrobase')
    let server: ChildProcess
    let work: string

    test.beforeAll(async () => {
        test.setTimeout(300_000)
        work = mkdtempSync(join(tmpdir(), 'ferrobase-reconnect-'))
        const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
        const root = join(import.meta.dirname, '..')
        const env = { ...testHome(), PATH: emptyPath }
        createUsers(binary, join(work, 'data'), env, ['alice', 'bob'])
        // `serve` needs the dev flag until plan Task 19; the pages and Bob's socket sign in with tokens.
        const args = [
            'serve',
            '--app',
            join(root, 'example'),
            '--data',
            join(work, 'data'),
            '--port',
            String(ownPort),
            '--public-url',
            `http://localhost:${ownPort}`,
            '--row-limit',
            String(rowLimit),
        ]
        server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
        let log = ''
        server.stderr!.on('data', (chunk) => (log += chunk))
        await new Promise<void>((resolve, reject) => {
            server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
            createInterface({ input: server.stdout! }).on('line', (line) => {
                if (line.includes('"event":"ready"')) resolve()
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

    /** Writes `count` public notes of bob in one write over one WebSocket of Node, and waits for its answer. */
    async function bobWrites(count: number): Promise<void> {
        const socket = new globalThis.WebSocket(`ws://127.0.0.1:${ownPort}/ws`)
        const frames: { t: string; id?: string; ok?: boolean }[] = []
        const next = (wanted: (frame: { t: string; id?: string; ok?: boolean }) => boolean) =>
            new Promise<void>((resolve) => {
                const look = () => {
                    if (frames.some(wanted)) resolve()
                    else socket.addEventListener('message', look, { once: true })
                }
                look()
            })
        socket.addEventListener('message', (event) => frames.push(JSON.parse(String(event.data))))
        await new Promise((resolve) => socket.addEventListener('open', resolve, { once: true }))
        socket.send(JSON.stringify({ t: 'hello', protocol: 8, token: tokenFor(binary, join(work, 'data'), 'bob') }))
        await next((frame) => frame.t === 'ready')
        const ops = Array.from({ length: count }, (_, index) => ({
            op: 'insert',
            collection: 'notes/notes',
            row: { id: testId(`bulk-${index}`), title: `zz bulk ${index}`, private: false, owner: testId('bob') },
        }))
        socket.send(JSON.stringify({ t: 'write', id: 'w0', key: 'bulk-key-0000000000', ops }))
        await next((frame) => frame.t === 'writeResult' && frame.id === 'w0')
        expect(frames.find((frame) => frame.t === 'writeResult' && frame.id === 'w0')).toMatchObject({ ok: true })
        socket.close()
    }

    test('a resumed subscription that the server refuses shows in health.failureReason, and the rows stay', async ({ browser }) => {
        proxy = await startProxy(ownPort)
        const alice = await open(browser, `http://127.0.0.1:${proxy.port}`, 'alice')
        await expect.poll(() => allAnswered(alice.sockets[0])).toBe(true)
        await add(alice.page, 'R5 kept')
        await expect(rowWithTitle(alice.page, 'R5 kept')).toBeVisible()
        // The baseline is the rows that the subscriptions hold, so the cut comes only after the server's
        // row of the write reached each of them. The visible row alone is optimistic: when the cut came
        // first, the write was answered only after the reconnect, its optimistic row left (the resumed
        // subscriptions are refused, so the server's row never comes), and a new load of the "First five"
        // window put other rows in the store.
        await expect.poll(() => writeReachedSubscriptions(alice.sockets[0], 'R5 kept')).toBe(true)
        const count = await alice.page.getByTestId('notes-count').textContent()
        expect(count).toBe('1')
        await cut(alice)
        // More changed rows than the row limit: the delta of the full list falls back to a snapshot, which is above
        // the snapshot limit, so the server refuses its resumed sub with too_many_rows.
        await bobWrites(rowLimit + 1)
        proxy.release()
        // The reconnected socket is the one whose `sub` frames carry `since`.
        const resumedSocket = () => alice.sockets.find((socket) => socket.sent.some((frame) => frame.t === 'sub' && frame.since !== undefined))
        await expect.poll(() => resumedSocket() !== undefined).toBe(true)
        await expect(alice.page.getByTestId('sync-problem')).toContainText(`more than ${rowLimit} rows`)
        // The rows stay: the page still shows the notes it held.
        await expect(alice.page.getByTestId('notes-count')).toHaveText(count ?? '')
        await expect(rowWithTitle(alice.page, 'R5 kept')).toBeVisible()
        const second = resumedSocket()
        await expect.poll(() => allAnswered(second)).toBe(true)
        // The full list is refused (its `sub` with `expand` resumes, and its delta falls back to a snapshot above the
        // limit); so is a window that was open (it takes every later row).
        const refused = second ? resumedAnswers(second).filter((answer) => answer === 'error').length : 0
        expect(second ? expandAnswers(second) : []).toEqual(['error'])
        expect(refused).toBeGreaterThan(0)
        // The connection reports each error that ends rows that the app shows (the example has no handler
        // of its own, so it goes to `reportError`): those errors, and no other.
        await expect.poll(() => alice.errors.length).toBe(refused)
        for (const error of alice.errors) expect(error).toContain(`more than ${rowLimit} rows`)
    })
})
