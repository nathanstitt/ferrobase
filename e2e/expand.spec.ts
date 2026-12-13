import { type Browser, expect, type Page, test, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { signIn, type UserName } from './sign-in'
import { testId } from './test-id'

// Related rows in the browser (docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md, sections 8 to 12).
// The notes list reads through `notesCollection.fetchRelations('author')`, with a `left` join on the authors collection.
// The `sub` of the list has `expand: ["author"]`: its answers carry the author rows as a prefetch (`expanded`). The
// client files the `author` value of each note that it holds into one key set of `notes/authors`, and keeps those rows
// live through one key subscription (a `sub` with `keys`, changed by `keys` frames). The join's loads go to the same key
// subscription. Each wait is on a state of a page or on a frame, never on a time. The names hold a token of the run, so
// rows that other specs (or an earlier run on the same database) left do not matter.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const direct = `http://127.0.0.1:${port}`

interface Frame {
    t: string
    id?: string
    sub?: string
    collection?: string
    where?: unknown
    keys?: { field: string; values: string[] }
    expand?: string[]
    since?: number
    seq?: number
    n?: number
    code?: string
    event?: string
    add?: string[]
    remove?: string[]
    resumed?: boolean
    rows?: { id: string; name?: string }[]
    deletes?: string[]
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

const proxies: Proxy[] = []
const contexts = contextList()

// The pages close before the proxies: a proxy that closes first makes each page behind it connect again to a closed port.
test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    for (const proxy of proxies.splice(0)) await proxy.close()
})

/** Opens a page of `user` at `base` in its own context, and records its errors and the frames of each of its WebSockets. */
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
    return { page, user, errors, sockets }
}

/** Opens a page of `user` through a new proxy that the test can cut. */
async function openThroughProxy(browser: Browser, user: UserName): Promise<{ page: Opened; proxy: Proxy }> {
    const proxy = await startProxy(port)
    proxies.push(proxy)
    return { page: await open(browser, `http://127.0.0.1:${proxy.port}`, user), proxy }
}

const runToken = () => `${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`
const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })
const authorOf = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-author-"]')
const signButton = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-toggle-sign-"]')

/** Waits until the server answered every write that the page sent, on every socket. */
async function writesAnswered(page: Opened): Promise<void> {
    const count = (direction: 'sent' | 'received', type: string) => page.sockets.flatMap((socket) => socket[direction]).filter((frame) => frame.t === type).length
    await expect.poll(() => count('sent', 'write') === count('received', 'writeResult')).toBe(true)
}

/** Types the user's name ("Your name") and saves it. */
async function typeName(page: Opened, name: string): Promise<void> {
    await page.page.getByTestId('author-name').fill(name)
    await page.page.getByTestId('author-save').click()
}

/** Saves the user's name, and waits until the server answered the write. */
async function saveName(page: Opened, name: string): Promise<void> {
    await typeName(page, name)
    await writesAnswered(page)
}

/** Adds a public note, and waits until it shows. */
async function typeNote(page: Opened, title: string): Promise<void> {
    await page.page.getByTestId('note-title-input').fill(title)
    await page.page.getByTestId('note-add').click()
    await expect(rowWithTitle(page.page, title)).toBeVisible()
}

/** Adds a public note, and waits until the server answered the write. */
async function add(page: Opened, title: string): Promise<void> {
    await typeNote(page, title)
    await writesAnswered(page)
}

/** Signs or unsigns a note of the page's user (`label` is the text of the button now), and waits for the server's answer. */
async function toggleSign(page: Opened, title: string, label: 'Sign' | 'Unsign'): Promise<void> {
    await expect(signButton(page.page, title)).toHaveText(label)
    await signButton(page.page, title).click()
    await writesAnswered(page)
}

async function remove(page: Opened, title: string): Promise<void> {
    await rowWithTitle(page.page, title).locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(page.page, title)).toHaveCount(0)
    await writesAnswered(page)
}

const subs = (socket: Socket) => socket.sent.filter((frame) => frame.t === 'sub')

/**
 * The `sub` frames of the socket that the server took: a `sub` that it refused with `rate_limited` goes out again with
 * a new id, so only the subs whose answer is not that error count.
 */
const takenSubs = (socket: Socket) =>
    subs(socket).filter((sub) => {
        const answer = answerOf(socket, sub)
        return answer === undefined || answer.t !== 'error' || answer.code !== 'rate_limited'
    })

/** The `sub` frames of the notes list that the server took: the subscriptions of `notes/notes` with `expand`. */
const listSubs = (socket: Socket) => takenSubs(socket).filter((frame) => frame.collection === 'notes/notes' && frame.expand !== undefined)

/** The key subscriptions of `notes/authors` that the server took: its `sub` frames with `keys`. */
const authorKeySubs = (socket: Socket) => takenSubs(socket).filter((frame) => frame.collection === 'notes/authors' && frame.keys !== undefined)

/**
 * The `sub` frames with `where` of the authors collection that the page of `user` did NOT send for its own author row
 * (`id` equal to the user id, the "Your name" field's query). A join on authors that no key set served would send one.
 */
function whereSubsOfAuthors(socket: Socket, user: string): Frame[] {
    const own = JSON.stringify({ id: { _eq: testId(user) } })
    return subs(socket).filter((frame) => frame.collection === 'notes/authors' && frame.keys === undefined && JSON.stringify(frame.where) !== own)
}

/** The answer (`snapshot`, `delta` or `error`) of a `sub`, on its socket; undefined while it has none. */
const answerOf = (socket: Socket, sub: Frame) => socket.received.find((frame) => ['snapshot', 'delta', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === sub.id)

/** Every `sub` of the socket has its answer, and the notes list and a key subscription of the authors are among them. */
function allAnswered(socket: Socket | undefined): boolean {
    if (socket === undefined) return false
    return listSubs(socket).length > 0 && authorKeySubs(socket).length > 0 && subs(socket).every((sub) => answerOf(socket, sub) !== undefined)
}

/** The `keys` frames of the socket whose `add` (or `remove`) holds `value`. */
const keysWith = (socket: Socket, kind: 'add' | 'remove', value: string) => socket.sent.filter((frame) => frame.t === 'keys' && (frame[kind] ?? []).includes(value))

/** The answer (`keyed` or `error`) of a `keys` frame, on its socket; undefined while it has none. */
const keyedOf = (socket: Socket, keys: Frame) => socket.received.find((frame) => ['keyed', 'error'].includes(frame.t) && (frame.sub ?? frame.id) === keys.sub && frame.n === keys.n)

test('related rows show with the list and stay live: a new note, a rename by another user, a link change, a delete of the related row', async ({ browser }) => {
    const token = runToken()
    const [aliceName, bobName, robertName, bobbyName] = ['Alice', 'Bob', 'Robert', 'Bobby'].map((name) => `${name} ${token}`)
    const [mine, his, hisToo] = ['one', 'two', 'three'].map((name) => `Expand ${name} ${token}`)

    const carol = await open(browser, direct, 'carol')
    const alice = await open(browser, direct, 'alice')

    // Alice's own note shows her name, on her page and on Carol's.
    await saveName(alice, aliceName)
    await add(alice, mine)
    await expect(authorOf(alice.page, mine)).toHaveText(`by ${aliceName}`)
    await expect(authorOf(carol.page, mine)).toHaveText(`by ${aliceName}`)

    // A page that loads now shows the name with its first answer. Its socket log: one `sub` of the list with `expand`,
    // whose snapshot holds the author rows; then one key subscription of the authors with the values that the notes
    // point to and `since` = the snapshot's `seq` (the values are prefetched), whose answer is a delta from that number:
    // a row that it holds is newer than the prefetch, never the same. The join sends no subscription of its own.
    const bob = await open(browser, direct, 'bob')
    await expect(authorOf(bob.page, mine)).toHaveText(`by ${aliceName}`)
    await expect.poll(() => allAnswered(bob.sockets[0])).toBe(true)
    const bobs = bob.sockets[0]
    if (!bobs) throw new Error('no socket of bob')
    expect(listSubs(bobs).map((frame) => frame.expand)).toEqual([['author']])
    const [list] = listSubs(bobs)
    const snapshot = list ? answerOf(bobs, list) : undefined
    expect(snapshot?.t).toBe('snapshot')
    expect(snapshot?.expanded?.map((node) => [node.path, node.collection])).toEqual([['author', 'notes/authors']])
    expect(snapshot?.expanded?.[0]?.rows.find((row) => row.id === testId('alice'))?.name).toBe(aliceName)
    expect(authorKeySubs(bobs)).toHaveLength(1)
    const [keySub] = authorKeySubs(bobs)
    expect(keySub?.keys?.field).toBe('id')
    expect(keySub?.keys?.values).toContain(testId('alice'))
    expect(keySub?.since).toBe(snapshot?.seq)
    expect(keySub?.expand).toBeUndefined()
    const keyAnswer = keySub ? answerOf(bobs, keySub) : undefined
    expect(keyAnswer).toMatchObject({ t: 'delta', since: snapshot?.seq })
    const prefetched = new Map((snapshot?.expanded?.[0]?.rows ?? []).map((row) => [row.id, JSON.stringify(row)]))
    for (const row of keyAnswer?.rows ?? []) expect(prefetched.get(row.id), `the delta row ${row.id}`).not.toBe(JSON.stringify(row))
    expect(whereSubsOfAuthors(bobs, 'bob')).toEqual([])

    // Notes of a second user show that user's name on every page.
    await saveName(bob, bobName)
    await add(bob, his)
    await add(bob, hisToo)
    for (const page of [alice, bob, carol]) {
        for (const title of [his, hisToo]) await expect(authorOf(page.page, title)).toHaveText(`by ${bobName}`)
    }

    // A rename by Bob (an update of a related row) changes every note of that author, on every page, with no reload.
    await saveName(bob, robertName)
    for (const page of [alice, bob, carol]) {
        for (const title of [his, hisToo]) await expect(authorOf(page.page, title)).toHaveText(`by ${robertName}`)
        await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)
    }

    // A link change: the note loses its author, then gets it again.
    await toggleSign(alice, mine, 'Unsign')
    for (const page of [alice, bob, carol]) await expect(authorOf(page.page, mine)).toHaveCount(0)
    await toggleSign(alice, mine, 'Sign')
    for (const page of [alice, bob, carol]) await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)

    // The name leaves when the author row is deleted. Bob deletes his author row; in the same commit the server sets
    // `author` to null on every note that pointed to it. Bob's value is still in the set of Carol's key subscription at
    // that commit, so the key subscription itself gets the live delete of the author row; then no note needs the value,
    // and Carol's page removes it from its key set.
    const carols = carol.sockets[0]
    if (!carols) throw new Error('no socket of carol')
    await bob.page.getByTestId('author-delete').click()
    await writesAnswered(bob)
    for (const page of [alice, bob, carol]) {
        for (const title of [his, hisToo]) await expect(authorOf(page.page, title)).toHaveCount(0)
        await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)
    }
    const authorKeySubIds = new Set(authorKeySubs(carols).map((sub) => sub.id))
    const deleted = () => carols.received.some((frame) => frame.t === 'change' && frame.event === 'delete' && frame.id === testId('bob') && authorKeySubIds.has(frame.sub))
    await expect.poll(deleted).toBe(true)
    await expect.poll(() => keysWith(carols, 'remove', testId('bob')).length).toBeGreaterThan(0)

    // Bob makes his author row again (the same id) and signs one note: the name shows again on every page. Carol's page
    // adds his value to its key set again, and the server answers that `keys` frame.
    const addsBefore = keysWith(carols, 'add', testId('bob')).length
    await saveName(bob, bobbyName)
    await toggleSign(bob, his, 'Sign')
    for (const page of [alice, bob, carol]) {
        await expect(authorOf(page.page, his)).toHaveText(`by ${bobbyName}`)
        await expect(authorOf(page.page, hisToo)).toHaveCount(0)
    }
    await expect.poll(() => keysWith(carols, 'add', testId('bob')).length).toBeGreaterThan(addsBefore)
    const readd = keysWith(carols, 'add', testId('bob')).at(-1)
    await expect.poll(() => (readd ? keyedOf(carols, readd)?.t : undefined)).toBe('keyed')
    expect(whereSubsOfAuthors(carols, 'carol')).toEqual([])

    // Clean up the notes that the test made.
    await remove(alice, mine)
    for (const title of [his, hisToo]) await remove(bob, title)
    for (const page of [alice, bob, carol]) expect(page.errors).toEqual([])
})

test('related rows stay right through a reconnect and through time offline with writes of the page, from deltas', async ({ browser }) => {
    const token = runToken()
    const names = ['Alice', 'Alice away', 'Bob', 'Bob away', 'Bob away again'].map((name) => `${name} ${token}`)
    const [aliceName, aliceAway, bobName, bobAway, bobAwayAgain] = names
    const [mine, his, hisLater, mineOffline] = ['one', 'two', 'three', 'offline'].map((name) => `Expand reconnect ${name} ${token}`)

    const bob = await open(browser, direct, 'bob')
    const { page: alice, proxy } = await openThroughProxy(browser, 'alice')
    await saveName(alice, aliceName)
    await saveName(bob, bobName)
    await add(alice, mine)
    await add(bob, his)
    for (const page of [alice, bob]) {
        await expect(authorOf(page.page, mine)).toHaveText(`by ${aliceName}`)
        await expect(authorOf(page.page, his)).toHaveText(`by ${bobName}`)
    }
    const first = alice.sockets[0]
    if (!first) throw new Error('no first socket')
    await expect.poll(() => allAnswered(first)).toBe(true)
    // A value on `window` that a reload of the page would lose.
    await alice.page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))

    // A real cut. While Alice is away Bob renames himself and adds a note.
    proxy.hold()
    proxy.cut()
    await first.closed
    await saveName(bob, bobAway)
    await add(bob, hisLater)
    proxy.release()

    for (const title of [his, hisLater]) await expect(authorOf(alice.page, title)).toHaveText(`by ${bobAway}`)
    await expect(authorOf(alice.page, mine)).toHaveText(`by ${aliceName}`)
    await expect.poll(() => alice.sockets.slice(1).some((socket) => allAnswered(socket))).toBe(true)
    const second = alice.sockets.slice(1).find((socket) => allAnswered(socket))
    if (!second) throw new Error('no answered second socket')
    // The session resumed. The list's subscription went out again with `expand` and its number, and so did the key
    // subscription of the authors with its values: each got a delta, no snapshot.
    expect(second.received.find((frame) => frame.t === 'ready')?.resumed).toBe(true)
    expect(listSubs(second)).toHaveLength(1)
    for (const sub of [...listSubs(second), ...authorKeySubs(second)]) {
        expect(sub.since, `the sub ${sub.id} resumes`).toBeDefined()
        expect(answerOf(second, sub)?.t, `the answer of the sub ${sub.id}`).toBe('delta')
    }
    expect(authorKeySubs(second).flatMap((sub) => sub.keys?.values ?? [])).toContain(testId('bob'))
    expect(whereSubsOfAuthors(second, 'alice')).toEqual([])

    // Offline again. Alice renames herself and adds a signed note: both show at once, from her own store. Bob renames
    // himself again while she is away.
    const before = alice.sockets.length
    proxy.hold()
    proxy.cut()
    await second.closed
    await typeName(alice, aliceAway)
    await typeNote(alice, mineOffline)
    for (const title of [mine, mineOffline]) await expect(authorOf(alice.page, title)).toHaveText(`by ${aliceAway}`)
    await saveName(bob, bobAwayAgain)
    proxy.release()

    // Back: Alice's writes reach the server, Bob sees them, and Alice sees Bob's new name.
    await expect.poll(() => alice.sockets.slice(before).some((socket) => allAnswered(socket))).toBe(true)
    await writesAnswered(alice)
    for (const page of [alice, bob]) {
        for (const title of [mine, mineOffline]) await expect(authorOf(page.page, title)).toHaveText(`by ${aliceAway}`)
        for (const title of [his, hisLater]) await expect(authorOf(page.page, title)).toHaveText(`by ${bobAwayAgain}`)
    }
    await expect(rowWithTitle(bob.page, mineOffline)).toHaveCount(1)
    expect(await alice.page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)

    // Clean up the notes that the test made.
    for (const title of [mine, mineOffline]) await remove(alice, title)
    for (const title of [his, hisLater]) await remove(bob, title)
    for (const page of [alice, bob]) expect(page.errors).toEqual([])
})
