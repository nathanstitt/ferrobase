import { spawn, type ChildProcess } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, type Page, test, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { createUsers, signIn, tokenFor } from './sign-in'
import { testHome } from './test-home'
import { testId } from './test-id'

// An infinite list past 1,000 rows in the browser (lane g194): the route `/notes/long` of the example. A server window
// holds at most 1000 rows, so the client serves the list from a chain of windows. The spec has its own server on its own
// data directory, so that its 1,200 notes do not reach the lists of the other specs. Bob writes from a WebSocket of
// Node; each wait is on the page's rows, never on a time.

const root = join(import.meta.dirname, '..')
const binary = process.env.FERROBASE_E2E_BIN ?? join(root, 'target/release/ferrobase')
// The rows of the seed, and the rows that the page shows after its "Load more" clicks (11 pages of 100).
const SEEDED = 1200
const SHOWN = 1100

let server: ChildProcess
let work: string
let data: string
// The server binds port 0, and its ready line gives the address: no port of this spec can clash with another.
let base = ''
const contexts = contextList()

interface Note {
    id: string
    title: string
}

interface Frame {
    t: string
    id?: string
    ok?: boolean
    collection?: string
    orderBy?: unknown[]
    limit?: number
}

// A title that sorts as its number: the digits have the same length, and the client sorts text by code point.
const titleOf = (index: number) => `Long ${String(10000 + index)}`
const noteId = (index: number) => testId(`long${String(index).padStart(4, '0')}`)

/** The titles of `notes` in the order of the list: by title (code point), then by id. */
function sortedTitles(notes: Iterable<Note>): string[] {
    return [...notes]
        .sort((a, b) => (a.title !== b.title ? (a.title < b.title ? -1 : 1) : a.id < b.id ? -1 : 1))
        .map((note) => note.title)
}

/** Bob's socket from Node: each write waits for its answer, which must be ok. */
async function openWriter() {
    const socket = new globalThis.WebSocket(`${base.replace(/^http/, 'ws')}/ws`)
    const frames: Frame[] = []
    const next = (wanted: (frame: Frame) => boolean) =>
        new Promise<Frame>((resolve) => {
            const look = () => {
                const found = frames.find(wanted)
                if (found !== undefined) resolve(found)
                else socket.addEventListener('message', look, { once: true })
            }
            look()
        })
    socket.addEventListener('message', (event) => frames.push(JSON.parse(String(event.data)) as Frame))
    await new Promise((resolve) => socket.addEventListener('open', resolve, { once: true }))
    socket.send(JSON.stringify({ t: 'hello', protocol: 9, token: tokenFor(binary, data, 'bob') }))
    await next((frame) => frame.t === 'ready')
    let written = 0
    return {
        async write(ops: unknown[]): Promise<void> {
            const id = `w${written}`
            // A write key has 16 to 64 characters.
            socket.send(JSON.stringify({ t: 'write', id, key: `long-write-key-${String(written).padStart(4, '0')}`, ops }))
            written += 1
            expect(await next((frame) => frame.t === 'writeResult' && frame.id === id)).toMatchObject({ ok: true })
        },
        close: () => socket.close(),
    }
}

/** The titles that the page shows, in the order of the list. */
const shownTitles = (page: Page) => page.locator('[data-testid^="long-row-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-long-list-'))
    // Below `work`, so that the removal of `work` removes them too.
    const emptyPath = mkdtempSync(join(work, 'path-'))
    data = join(work, 'data')
    mkdirSync(data, { mode: 0o700 })
    // The public URL has no port: a local origin, which the server lets in (as in e2e/contacts.spec.ts).
    const publicUrl = 'http://localhost'
    const env = { ...testHome(), PATH: emptyPath }
    createUsers(binary, data, env, ['alice', 'bob'])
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

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

test.afterAll(async () => {
    if (server && server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
})

test('an infinite list grows past 1,000 rows and stays right through live changes inside and before its window', async ({ browser }) => {
    test.setTimeout(300_000)
    const notes = new Map<string, Note>()
    for (let index = 0; index < SEEDED; index += 1) notes.set(noteId(index), { id: noteId(index), title: titleOf(index) })
    const bob = await openWriter()
    const all = [...notes.values()]
    for (let start = 0; start < all.length; start += 500) {
        const ops = all.slice(start, start + 500).map((note) => ({
            op: 'insert',
            collection: 'notes/notes',
            row: { ...note, private: false, owner: testId('bob') },
        }))
        await bob.write(ops)
    }
    const expected = () => sortedTitles(notes.values()).slice(0, SHOWN)

    const page = await (await contexts.newContext(browser)).newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    await signIn(page, 'alice', base)
    // Only the sockets of the list page: the socket of the sign-in page is open before this listener, so it is not recorded.
    const sent: Frame[] = []
    page.on('websocket', (socket: WebSocket) => {
        socket.on('framesent', ({ payload }) => sent.push(JSON.parse(String(payload)) as Frame))
    })
    await page.goto(`${base}/notes/long`)
    await expect(page.getByTestId('long-count')).toHaveText('100')
    for (let shown = 200; shown <= SHOWN; shown += 100) {
        await page.getByTestId('long-more').click()
        await expect(page.getByTestId('long-count')).toHaveText(String(shown))
    }
    await expect.poll(() => shownTitles(page)).toEqual(expected())

    const sorted = () => sortedTitles(notes.values())
    const idOfTitle = (title: string) => [...notes.values()].find((note) => note.title === title)!.id
    const change = async (what: string, op: Record<string, unknown>, apply: () => void) => {
        apply()
        await bob.write([{ collection: 'notes/notes', ...op }])
        await expect.poll(() => shownTitles(page), { message: what }).toEqual(expected())
    }

    // An insert before the window's end: between rows 500 and 501.
    const inserted = { id: testId('longnew'), title: `${titleOf(500)}5` }
    await change('an insert inside the window', { op: 'insert', row: { ...inserted, private: false, owner: testId('bob') } }, () => notes.set(inserted.id, inserted))
    // A row inside the window moves past its end: the first row after the window comes in.
    const movedOut = idOfTitle(sorted()[200]!)
    await change('an update that moves a row past the window', { op: 'update', id: movedOut, set: { title: `${titleOf(1150)}5` } }, () => notes.set(movedOut, { id: movedOut, title: `${titleOf(1150)}5` }))
    // A row after the window moves to its start.
    const movedIn = idOfTitle(sorted()[1180]!)
    await change('an update that moves a row to the start', { op: 'update', id: movedIn, set: { title: 'Long 09999' } }, () => notes.set(movedIn, { id: movedIn, title: 'Long 09999' }))
    // A delete inside the window, and a delete of the last row that the page shows.
    const deletedInside = idOfTitle(sorted()[500]!)
    await change('a delete inside the window', { op: 'delete', id: deletedInside }, () => notes.delete(deletedInside))
    const deletedLast = idOfTitle(sorted()[SHOWN - 1]!)
    await change('a delete of the last shown row', { op: 'delete', id: deletedLast }, () => notes.delete(deletedLast))
    await expect(page.getByTestId('long-count')).toHaveText(String(SHOWN))
    bob.close()

    const subs = sent.filter((frame) => frame.t === 'sub' && frame.collection === 'notes/notes')
    // The list's subs were recorded: the checks below are not on an empty list.
    expect(subs.length).toBeGreaterThan(0)
    // No sub reads the whole collection (a sub with no order), before or after the list loaded.
    expect(subs.filter((frame) => !frame.orderBy)).toEqual([])
    // No sub asks for more than the 1000 rows of one server window.
    expect(subs.filter((frame) => (frame.limit ?? 0) > 1000)).toEqual([])
    // The chain has few windows: each holds up to 1000 rows, so the list of 1,100 rows needs only a few live subs.
    const unsubbed = new Set(sent.filter((frame) => frame.t === 'unsub').map((frame) => frame.id))
    const live = new Set(subs.map((frame) => frame.id).filter((id) => !unsubbed.has(id)))
    expect(live.size).toBeLessThan(20)
    expect(errors).toEqual([])
})
