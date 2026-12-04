import { type Browser, expect, type Page, test, type WebSocket } from '@playwright/test'
import { type Proxy, startProxy } from './proxy'
import { testId } from './test-id'

// Expand in the browser (docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md, section 9). The notes list reads
// through `notesCollection.fetchRelations('author')`: the server sends the author row of each note with the notes and
// keeps it live, and the page's `left` join on the authors collection reads it from the store. Carol's page goes through
// a proxy that the test cuts. Each wait is on a state of a page or on a frame, never on a time. The names hold a token
// of the run, so rows that other specs (or an earlier run on the same database) left do not matter.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const direct = `http://127.0.0.1:${port}`

interface Frame {
    t: string
    id?: string
    sub?: string
    collection?: string
    where?: unknown
    expand?: string[]
    since?: number
    ok?: boolean
    expanded?: { path: string; collection: string; rows: { id: string; name?: string }[] }[]
}

interface Socket {
    socket: WebSocket
    sent: Frame[]
    received: Frame[]
    closed: Promise<unknown>
}

interface Opened {
    page: Page
    user: string
    errors: string[]
    sockets: Socket[]
}

let proxy: Proxy | undefined
const opened: Opened[] = []

test.afterEach(async () => {
    await proxy?.close()
    proxy = undefined
    for (const { page } of opened.splice(0)) await page.context().close()
})

/** Opens a page of `user` at `base` in its own context, and records its errors and the frames of each of its WebSockets. */
async function open(browser: Browser, base: string, user: string): Promise<Opened> {
    const page = await (await browser.newContext()).newPage()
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
    await page.goto(`${base}/?user=${user}`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    const result = { page, user, errors, sockets }
    opened.push(result)
    return result
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })
const authorOf = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-author-"]')
const signButton = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-toggle-sign-"]')

/** Waits until the server answered every write that the page sent, on every socket. */
async function writesAnswered(page: Opened): Promise<void> {
    const count = (direction: 'sent' | 'received', type: string) => page.sockets.flatMap((socket) => socket[direction]).filter((frame) => frame.t === type).length
    await expect.poll(() => count('sent', 'write') === count('received', 'writeResult')).toBe(true)
}

/** Saves the user's name ("Your name"), and waits until the server answered the write. */
async function saveName(page: Opened, name: string): Promise<void> {
    await page.page.getByTestId('author-name').fill(name)
    await page.page.getByTestId('author-save').click()
    await writesAnswered(page)
}

/** Adds a public note, and waits until the server answered the write. */
async function add(page: Opened, title: string): Promise<void> {
    await page.page.getByTestId('note-title-input').fill(title)
    await page.page.getByTestId('note-add').click()
    await expect(rowWithTitle(page.page, title)).toBeVisible()
    await writesAnswered(page)
}

async function remove(page: Opened, title: string): Promise<void> {
    await rowWithTitle(page.page, title).locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(page.page, title)).toHaveCount(0)
    await writesAnswered(page)
}

const subs = (socket: Socket) => socket.sent.filter((frame) => frame.t === 'sub')

/** The `sub` frames of the notes list: the subscriptions of `notes/notes` with `expand`. */
const listSubs = (socket: Socket) => subs(socket).filter((frame) => frame.collection === 'notes/notes' && frame.expand !== undefined)

/**
 * The `sub` frames of the authors collection that the page of the user named `user` did NOT send for its own author row
 * (`id` equal to the user id, `testId(user)`, the "Your name" field's query). A join on authors that the expansion did
 * not cover would send one of these.
 */
function joinSubsOfAuthors(socket: Socket, user: string): Frame[] {
    const own = JSON.stringify({ id: { _eq: testId(user) } })
    return subs(socket).filter((frame) => frame.collection === 'notes/authors' && JSON.stringify(frame.where) !== own)
}

/** The answer (`snapshot`, `delta` or `error`) of a `sub`, on its socket; undefined while it has none. */
const answerOf = (socket: Socket, sub: Frame) => socket.received.find((frame) => ['snapshot', 'delta', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === sub.id)

/** Every `sub` of the socket has its answer, and the notes list is one of them. */
const allAnswered = (socket: Socket | undefined) => socket !== undefined && listSubs(socket).length > 0 && subs(socket).every((sub) => answerOf(socket, sub) !== undefined)

test('each note shows its author\'s name, which follows a new note, a rename, a link change and a reconnect, through one sub with expand', async ({ browser }) => {
    const token = `${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`
    const [aliceName, bobName, robertName, bobbyName] = ['Alice', 'Bob', 'Robert', 'Bobby'].map((name) => `${name} ${token}`)
    const [mine, his, hisToo, hisLater] = ['one', 'two', 'three', 'four'].map((name) => `Expand ${name} ${token}`)

    // Carol only reads, through the proxy: her frames show what a reader's page asks of the server. (A page that itself
    // writes a note that points to an author row which no note of its list holds yet loads that row through its own
    // subscription: the expansion follows the server's rows, not the optimistic ones. See the README, "Related rows".)
    proxy = await startProxy(port)
    const carol = await open(browser, `http://127.0.0.1:${proxy.port}`, 'carol')
    await carol.page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
    const alice = await open(browser, direct, 'alice')

    // Alice's own note shows her name, on her page and on Carol's.
    await saveName(alice, aliceName)
    await add(alice, mine)
    await expect(authorOf(alice.page, mine)).toHaveText(`by ${aliceName}`)
    await expect(authorOf(carol.page, mine)).toHaveText(`by ${aliceName}`)

    // A page that loads now shows the name with its first answer: the list's snapshot holds the author rows.
    const bob = await open(browser, direct, 'bob')
    await expect(authorOf(bob.page, mine)).toHaveText(`by ${aliceName}`)
    const bobsList = bob.sockets[0] ? listSubs(bob.sockets[0])[0] : undefined
    const bobsSnapshot = bob.sockets[0]?.received.find((frame) => frame.t === 'snapshot' && frame.sub === bobsList?.id)
    expect(bobsSnapshot?.expanded?.map((node) => [node.path, node.collection])).toEqual([['author', 'notes/authors']])
    expect(bobsSnapshot?.expanded?.[0]?.rows.find((row) => row.id === testId('alice'))?.name).toBe(aliceName)

    // Notes of a second user show that user's name on Alice's page.
    await saveName(bob, bobName)
    await add(bob, his)
    await add(bob, hisToo)
    for (const page of [alice, bob, carol]) {
        for (const title of [his, hisToo]) await expect(authorOf(page.page, title)).toHaveText(`by ${bobName}`)
    }

    // A rename (a write to the author row) changes every note of that author, on every page, with no reload.
    await saveName(bob, robertName)
    for (const page of [alice, bob, carol]) {
        for (const title of [his, hisToo]) await expect(authorOf(page.page, title)).toHaveText(`by ${robertName}`)
        await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)
    }

    // A link change: the note loses its author, then gets it again.
    await expect(signButton(alice.page, mine)).toHaveText('Unsign')
    await signButton(alice.page, mine).click()
    await writesAnswered(alice)
    for (const page of [alice, bob, carol]) await expect(authorOf(page.page, mine)).toHaveCount(0)
    await expect(signButton(alice.page, mine)).toHaveText('Sign')
    await signButton(alice.page, mine).click()
    await writesAnswered(alice)
    for (const page of [alice, bob, carol]) await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)

    // Carol's page: one subscription with `expand` for the list, and no subscription of the authors for the join.
    const first = carol.sockets[0]
    if (!first) throw new Error('no first socket')
    await expect.poll(() => allAnswered(first)).toBe(true)
    expect(listSubs(first).map((frame) => frame.expand)).toEqual([['author']])
    expect(joinSubsOfAuthors(first, 'carol')).toEqual([])

    // A real cut. While Carol is away Bob renames himself and adds a note.
    proxy.hold()
    proxy.cut()
    await first.closed
    await saveName(bob, bobbyName)
    await add(bob, hisLater)
    proxy.release()

    for (const title of [his, hisToo, hisLater]) await expect(authorOf(carol.page, title)).toHaveText(`by ${bobbyName}`)
    await expect(authorOf(carol.page, mine)).toHaveText(`by ${aliceName}`)
    await expect.poll(() => carol.sockets.slice(1).some((socket) => allAnswered(socket))).toBe(true)
    const second = carol.sockets.slice(1).find((socket) => allAnswered(socket))
    if (!second) throw new Error('no answered second socket')
    // The list's subscription went out again with `expand` and no number, and got a snapshot with the related rows.
    expect(listSubs(second)).toHaveLength(1)
    const [list] = listSubs(second)
    expect(list?.since).toBeUndefined()
    const answer = list ? answerOf(second, list) : undefined
    expect(answer?.t).toBe('snapshot')
    expect(answer?.expanded?.[0]?.rows.find((row) => row.id === testId('bob'))?.name).toBe(bobbyName)
    expect(joinSubsOfAuthors(second, 'carol')).toEqual([])
    expect(await carol.page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)

    // Clean up the notes that the test made.
    await remove(alice, mine)
    for (const title of [his, hisToo, hisLater]) await remove(bob, title)
    for (const page of [alice, bob, carol]) expect(page.errors).toEqual([])
})
