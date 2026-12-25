import { expect, type Page, test, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { signIn } from './sign-in'

// Fact G of the sync 2a spec (docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md, section 16):
// a TCP proxy in the harness cuts a page's WebSocket and lets it reconnect, and Playwright's
// `page.on('websocket')` shows the close and the frames of the new socket.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

interface Frame {
    t: string
    id?: string
    sub?: string
    since?: number
    expand?: string[]
    keys?: { field: string; values: string[] }
}

/** Each frame of a socket, in order, as the page sent (`out`) or received (`in`) it. */
function recordFrames(socket: WebSocket): { out: Frame[]; in: Frame[] } {
    const frames = { out: [] as Frame[], in: [] as Frame[] }
    socket.on('framesent', ({ payload }) => frames.out.push(JSON.parse(String(payload)) as Frame))
    socket.on('framereceived', ({ payload }) => frames.in.push(JSON.parse(String(payload)) as Frame))
    return frames
}

/** The `sub` frames that the page sent on a socket, and the answers (`snapshot` or `delta`) by sub id. */
function subsOf(frames: { out: Frame[]; in: Frame[] }) {
    const sent = frames.out.filter((frame) => frame.t === 'sub')
    const answers = frames.in.filter((frame) => frame.t === 'snapshot' || frame.t === 'delta')
    const answered = sent.length > 0 && sent.every((sub) => answers.some((answer) => answer.sub === sub.id))
    return { sent, answers, answered }
}

/** Each sent `sub` id is answered exactly once, and every answer is for a sent id. */
function expectEachAnsweredOnce(frames: { out: Frame[]; in: Frame[] }) {
    const { sent, answers } = subsOf(frames)
    expect(answers.map((answer) => answer.sub).sort()).toEqual(sent.map((sub) => sub.id).sort())
}

// The titles of the "First five" list and of the full list of the page.
const firstFive = (page: Page) => page.locator('[data-testid^="first-five-row-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))
const allTitles = (page: Page) => page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

/**
 * The page is done loading: the full list has loaded (`notes-count`), the count has its server answer
 * (`public-count`), the user's author row has loaded (the "Your name" field, `author-name`), and the "First five"
 * window shows the first five titles of the full list (by bytes). Each of these needs the answer of its query, so
 * after it the page sends no `sub` of its first load.
 */
async function doneLoading(page: Page): Promise<boolean> {
    const loaded = ['notes-count', 'public-count', 'author-name'].map((testId) => page.getByTestId(testId).isVisible())
    if (!(await Promise.all(loaded)).every(Boolean)) return false
    const expected = (await allTitles(page)).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b))).slice(0, 5)
    return JSON.stringify(await firstFive(page)) === JSON.stringify(expected)
}

let proxy: Proxy | undefined
const contexts = contextList()

// The contexts that a test made itself close here, before the proxy; the `page` fixture's context closes after the hook.
test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
})

test('a cut of the proxy closes the page\'s WebSocket, and after the release a new socket syncs again', async ({ page }) => {
    proxy = await startProxy(port)
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    const sockets: { socket: WebSocket; frames: { out: Frame[]; in: Frame[] }; closed: Promise<unknown> }[] = []
    page.on('websocket', (socket) => {
        // The last socket can still be open when the test ends. Then the wait ends with an error ("Test ended"), which
        // no test reads: with no catch, that error fails a test that passed.
        const closed = socket.waitForEvent('close', { timeout: 0 }).catch(() => undefined)
        sockets.push({ socket, frames: recordFrames(socket), closed })
    })

    await signIn(page, 'alice', `http://127.0.0.1:${proxy.port}`)
    // What the fact is, whatever the data: once the page is done loading, every `sub` that it sent on the first
    // socket has exactly one answer. It is a snapshot, except for a key subscription whose values a prefetch brought
    // (a `sub` with `keys` and `since`, spec 2b revised section 11.4): its answer is a delta.
    await expect.poll(async () => (await doneLoading(page)) && sockets[0] !== undefined && subsOf(sockets[0].frames).answered).toBe(true)
    const first = sockets[0]
    if (!first) throw new Error('no first socket')
    expect(new URL(first.socket.url()).port).toBe(String(proxy.port))
    expectEachAnsweredOnce(first.frames)
    for (const sub of subsOf(first.frames).sent) {
        const answered = subsOf(first.frames).answers.filter((answer) => answer.sub === sub.id).map((answer) => answer.t)
        if (sub.since === undefined) {
            expect(answered, `the sub ${sub.id}`).toEqual(['snapshot'])
        } else {
            expect(sub.keys, `the sub ${sub.id} with since`).toBeDefined()
            expect(answered, `the sub ${sub.id} with since`).toEqual(['delta'])
        }
    }
    // The live subscriptions: a `sub` that the page ended itself (`unsub`) does not go out again.
    const ended = new Set(first.frames.out.filter((frame) => frame.t === 'unsub').map((frame) => frame.id))
    const subscriptions = subsOf(first.frames).sent.filter((sub) => !ended.has(sub.id)).length

    proxy.hold()
    const second = page.waitForEvent('websocket')
    proxy.cut()
    await first.closed
    expect(first.socket.isClosed()).toBe(true)

    proxy.release()
    await second
    // The new socket sends a `sub` again for each live subscription of the page: the wait is for as many answered
    // subscriptions as the page holds (the rows stay on the page, so its markers do not tell this socket's state).
    const answeredAgain = () => {
        const frames = sockets[1]?.frames
        if (!frames) return 0
        const { sent, answers } = subsOf(frames)
        return sent.filter((sub) => answers.some((answer) => answer.sub === sub.id)).length
    }
    await expect.poll(answeredAgain).toBe(subscriptions)
    expect(sockets).toHaveLength(2)
    const again = sockets[1]
    if (!again) throw new Error('no second socket')
    // The new socket says hello, gets ready, and each `sub` has exactly one answer. As the session resumes (2a spec
    // section 8), every `sub` carries `since` and its answer is a delta: also the `sub` with `expand` (the notes list
    // reads its authors through one) and the key subscription of the authors (spec 2b revised, section 12).
    expect(again.frames.out[0]?.t).toBe('hello')
    expect(again.frames.in[0]?.t).toBe('ready')
    expectEachAnsweredOnce(again.frames)
    const { sent, answers } = subsOf(again.frames)
    expect(sent.filter((sub) => sub.expand !== undefined)).toHaveLength(1)
    for (const sub of sent) {
        expect(sub.since, `the sub ${sub.id} resumes`).toBeDefined()
        expect(answers.filter((answer) => answer.sub === sub.id).map((answer) => answer.t)).toEqual(['delta'])
    }
    await expect(page.getByTestId('notes-count')).toBeVisible()
    expect(errors).toEqual([])
})

/** The console errors and page errors of `page`. */
function errorsOf(page: Page): string[] {
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    return errors
}

const addNote = async (page: Page, title: string) => {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
}

const noteRow = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

test('holdSockets holds a WebSocket and lets a page load', async ({ page }) => {
    proxy = await startProxy(port)
    const errors = errorsOf(page)
    proxy.holdSockets()
    const opened = page.waitForEvent('websocket')
    // The page loads, and its sign-in (HTTP) goes through the proxy: the document, its scripts and the session came
    // through, and the socket waits.
    await signIn(page, 'alice', `http://127.0.0.1:${proxy.port}`)
    const socket = await opened
    const received: string[] = []
    socket.on('framereceived', ({ payload }) => received.push(String(payload)))
    expect(received, 'a frame came while the socket was held').toEqual([])
    const first = socket.waitForEvent('framereceived')
    proxy.release()
    expect(JSON.parse(String((await first).payload))).toMatchObject({ t: 'ready' })
    await expect(page.getByTestId('notes-count')).toBeVisible()
    expect(errors).toEqual([])
})

test('holdUplink holds what the page sends and lets the server\'s frames through', async ({ browser }) => {
    proxy = await startProxy(port)
    const [fromBob, fromAlice, marker] = ['bob', 'alice', 'marker'].map((name) => `Uplink ${name} ${test.info().testId}`)
    const alice = await (await contexts.newContext(browser)).newPage()
    const aliceErrors = errorsOf(alice)
    const aliceSocket = alice.waitForEvent('websocket')
    await signIn(alice, 'alice', `http://127.0.0.1:${proxy.port}`)
    await expect(alice.getByTestId('notes-count')).toBeVisible()
    const socket = await aliceSocket
    const bob = await (await contexts.newContext(browser)).newPage()
    const bobErrors = errorsOf(bob)
    await signIn(bob, 'bob')
    await expect(bob.getByTestId('notes-count')).toBeVisible()

    proxy.holdUplink()
    // The server's frames still reach Alice: the change with Bob's note comes on her socket.
    const bobsChange = socket.waitForEvent('framereceived', { predicate: ({ payload }) => String(payload).includes(fromBob) })
    await addNote(bob, fromBob)
    await bobsChange
    await expect(noteRow(alice, fromBob)).toBeVisible()
    // Alice's write stays in the proxy: Bob sees a later note of his own, and Alice's is not there then.
    await addNote(alice, fromAlice)
    await expect(noteRow(alice, fromAlice)).toBeVisible()
    await addNote(bob, marker)
    await expect(noteRow(bob, marker)).toBeVisible()
    await expect(noteRow(bob, fromAlice)).toHaveCount(0)
    proxy.release()
    await expect(noteRow(bob, fromAlice)).toBeVisible()
    expect(aliceErrors).toEqual([])
    expect(bobErrors).toEqual([])
    await alice.context().close()
    await bob.context().close()
})
