// Protocol 7 on the client (4c plan, Task 9): the `hello` carries the schema version, the web build and the platform,
// and a close 4005 (`generation_changed`) stops the connection with the state `stale` and calls `onStale`. A fake
// socket, fake timers and fake globals: the test fires each event itself.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect } from '../src/index.ts'
import { PROTOCOL_VERSION } from '../src/protocol.ts'
import { type FakeSocket, fakeSockets, fakeToken, READY_AUTH, READY_TIME, readyFor, tagOf } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SCHEMA = 's'.repeat(32)
const INFLIGHT_KEY = 'ferrobase:inflight-writes'
const RELOADED_KEY = 'ferrobase:reloaded-for'

/** A `sessionStorage` that keeps its items in a map. */
function memoryStorage() {
    const items = new Map<string, string>()
    return {
        items,
        getItem: (key: string) => items.get(key) ?? null,
        setItem: (key: string, value: string) => {
            items.set(key, value)
        },
        removeItem: (key: string) => {
            items.delete(key)
        },
    }
}

/** A `document` that has the meta tag of the build (or none when `content` is null). */
function documentWith(content: string | null) {
    return {
        querySelector: (selector: string) =>
            selector === 'meta[name="ferrobase-build"]' && content !== null ? { getAttribute: (name: string) => (name === 'content' ? content : null) } : null,
    }
}

const insertOps = [{ op: 'insert' as const, collection: 'notes/notes', row: { id: testId('n1') } }]

interface StoredEntry {
    url: string
    tag: string
    writes: { key: string; ops: unknown; sentUnder: number }[]
}

/** The kept writes of the storage, one entry for each user and server, in the order of the tags. */
function storedEntries(storage: ReturnType<typeof memoryStorage>): StoredEntry[] {
    const entries = [JSON.parse(storage.items.get(INFLIGHT_KEY) ?? '[]') as StoredEntry | StoredEntry[]].flat()
    return entries.sort((a, b) => `${a.tag} ${a.url}`.localeCompare(`${b.tag} ${b.url}`))
}

/** The keys of the kept writes of `user`. */
function storedKeys(storage: ReturnType<typeof memoryStorage>, user = 'alice'): string[] {
    return storedEntries(storage).flatMap((entry) => (entry.tag === tagOf(user) ? entry.writes.map((write) => write.key) : []))
}

describe('protocol 7: generation', () => {
    const connections: Connection[] = []

    beforeEach(() => {
        vi.useFakeTimers()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
        vi.unstubAllGlobals()
    })

    interface OpenOptions {
        onStale?: () => void
        onProtocolError?: (error: { code: string }) => void
        user?: string
        url?: string
        token?: () => string
    }

    function open(options: OpenOptions = {}) {
        const fakes = fakeSockets()
        const connection = connect({
            url: options.url ?? 'ws://fake/ws',
            auth: options.token ?? (() => fakeToken(options.user ?? 'alice')),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            onProtocolError: options.onProtocolError ?? (() => {}),
            ...(options.onStale === undefined ? {} : { onStale: options.onStale }),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        // The token source answers in a microtask: the socket exists after it.
        return { connection, socket, count: () => fakes.sockets.length, fakes }
    }

    async function openedSocket(options: OpenOptions = {}) {
        const made = open(options)
        await vi.advanceTimersByTimeAsync(0)
        made.socket(0).fireOpen()
        return made
    }

    it('G1c the_hello_carries_the_generation', async () => {
        vi.stubGlobal('__FERROBASE_SCHEMA_VERSION__', SCHEMA)
        vi.stubGlobal('document', documentWith('build-1'))
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toEqual({
            t: 'hello',
            protocol: 9,
            token: fakeToken('alice'),
            schemaVersion: SCHEMA,
            build: 'build-1',
            platform: 'web',
        })
        expect(PROTOCOL_VERSION).toBe(9)
    })

    it('G3c no_define_sends_null', async () => {
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toMatchObject({ t: 'hello', schemaVersion: null, build: null })
    })

    it('G4 the_meta_tag_is_read', async () => {
        vi.stubGlobal('document', documentWith('from-the-tag'))
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toMatchObject({ build: 'from-the-tag' })
    })

    it('G2c 4005_stops_and_calls_on_stale', async () => {
        const stale = vi.fn()
        const { connection, socket, count } = await openedSocket({ onStale: stale })
        socket(0).fireClose(4005)
        await vi.advanceTimersByTimeAsync(3_600_000)
        expect(connection.status()).toBe('stale')
        expect(stale).toHaveBeenCalledTimes(1)
        expect(count()).toBe(1)
    })

    it('G2c twin: a close 1012 opens a new socket', async () => {
        const stale = vi.fn()
        const { connection, socket, count } = await openedSocket({ onStale: stale })
        socket(0).fireClose(1012)
        await vi.advanceTimersByTimeAsync(3_600_000)
        expect(count()).toBe(2)
        expect(stale).not.toHaveBeenCalled()
        expect(connection.status()).not.toBe('stale')
    })

    it('G5c one_reload_for_each_build', async () => {
        const reload = vi.fn()
        const storage = memoryStorage()
        vi.stubGlobal('location', { reload })
        vi.stubGlobal('sessionStorage', storage)

        vi.stubGlobal('document', documentWith('b1'))
        const first = await openedSocket()
        first.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(1)
        expect(storage.items.get(RELOADED_KEY)).toBe('b1')

        // A cached page: the same build again. No second reload, and the state is `stale`.
        const second = await openedSocket()
        second.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(1)
        expect(second.connection.status()).toBe('stale')

        vi.stubGlobal('document', documentWith('b2'))
        const third = await openedSocket()
        third.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(2)
        expect(storage.items.get(RELOADED_KEY)).toBe('b2')
    })

    it('I1 a ready that proves the page current clears the marker, so each later change reloads again', async () => {
        const reload = vi.fn()
        const storage = memoryStorage()
        vi.stubGlobal('location', { reload })
        vi.stubGlobal('sessionStorage', storage)
        vi.stubGlobal('__FERROBASE_SCHEMA_VERSION__', SCHEMA)
        vi.stubGlobal('document', documentWith('b1'))

        // Two changes of the server in one tab session; the page that the reload loads has the same build each time.
        for (const expected of [1, 2]) {
            const page = await openedSocket()
            page.socket(0).receive({ ...readyFor(page.socket(0)), schemaVersion: SCHEMA })
            expect(storage.items.has(RELOADED_KEY)).toBe(false)
            page.socket(0).fireClose(4005)
            expect(reload).toHaveBeenCalledTimes(expected)
            expect(storage.items.get(RELOADED_KEY)).toBe('b1')
        }

        // The loop guard: a page from a cache, which the server refuses before `ready`, does not reload again.
        const cached = await openedSocket()
        cached.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(2)
        expect(cached.connection.status()).toBe('stale')
    })

    it('I1 twin: a ready of another schema version, or of a page that sent no field, keeps the marker', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('location', { reload: vi.fn() })
        vi.stubGlobal('sessionStorage', storage)
        storage.setItem(RELOADED_KEY, 'b1')
        const noFields = await openedSocket()
        noFields.socket(0).receive(readyFor(noFields.socket(0)))
        expect(storage.items.get(RELOADED_KEY)).toBe('b1')

        vi.stubGlobal('__FERROBASE_SCHEMA_VERSION__', SCHEMA)
        const other = await openedSocket()
        other.socket(0).receive({ ...readyFor(other.socket(0)), schemaVersion: 'o'.repeat(32) })
        expect(storage.items.get(RELOADED_KEY)).toBe('b1')
    })

    it('G6c a write with no queue that 4005 cut keeps its key across the reload', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).then(
            () => 'resolved',
            (error: { code: string }) => error.code
        )
        const sent = await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        expect(await result).toBe('unknown_outcome')
        expect(storedKeys(storage)).toEqual([sent.key])

        // The reloaded page: a new connection of the same user sends the write again, with the same key.
        const second = await openedSocket({ onStale: () => {} })
        second.socket(0).receive(readyFor(second.socket(0)))
        const again = await second.socket(0).sentFrame((frame) => frame.t === 'write')
        expect(again.key).toBe(sent.key)
        expect(again.ops).toEqual(sent.ops)

        // The answer ends the entry: the storage forgets it.
        second.socket(0).receive({ t: 'writeResult', id: again.id, ok: true, seq: 1 })
        second.socket(0).receive({ t: 'commit', seq: 1 })
        await vi.advanceTimersByTimeAsync(0)
        expect(storedKeys(storage)).toEqual([])
    })

    it('G6c twin: the write of another user is not sent again', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).catch(() => {})
        await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result

        const fakes = fakeSockets()
        const other = connect({ url: 'ws://fake/ws', auth: () => fakeToken('bob'), webSocketFactory: fakes.factory, onProtocolError: () => {}, onStale: () => {} })
        connections.push(other)
        await vi.advanceTimersByTimeAsync(0)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(readyFor(socket))
        expect(socket.frames().filter((frame) => frame.t === 'write')).toEqual([])
    })

    /** A page that sent one write with no queue and was cut by 4005: its storage entry. */
    async function cutWrite(storage: ReturnType<typeof memoryStorage>, options: OpenOptions = {}) {
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {}, ...options })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).catch(() => {})
        const sent = await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result
        return sent
    }

    /** A new page: the `write` frames that it sends after its `ready`. */
    async function reloadedPage(options: OpenOptions = {}, time = READY_TIME) {
        const page = await openedSocket({ onStale: () => {}, ...options })
        page.socket(0).receive(readyFor(page.socket(0), 0, 'a'.repeat(32), false, undefined, time))
        await vi.advanceTimersByTimeAsync(0)
        const writes = page.socket(0).frames().filter((frame) => frame.t === 'write') as { t: string; id: string; key: string; ops: unknown }[]
        return { socket: page.socket(0), writes }
    }

    it('a 4005 of another user with no write keeps the kept write of the user before', async () => {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        const bob = await reloadedPage({ user: 'bob' })
        expect(bob.writes).toEqual([])
        bob.socket.fireClose(4005)
        expect(storedEntries(storage)).toEqual([{ url: 'ws://fake/ws', tag: tagOf('alice'), writes: [{ key: sent.key, ops: sent.ops, sentUnder: READY_TIME }] }])

        const again = await reloadedPage()
        expect(again.writes.map(({ key, ops }) => ({ key, ops }))).toEqual([{ key: sent.key, ops: sent.ops }])
    })

    it('a 4005 of another user keeps the writes of both, and each user ends only its own', async () => {
        const storage = memoryStorage()
        const alice = await cutWrite(storage)
        const bob = await cutWrite(storage, { user: 'bob' })
        expect(storedKeys(storage, 'alice')).toEqual([alice.key])
        expect(storedKeys(storage, 'bob')).toEqual([bob.key])

        const again = await reloadedPage()
        const [write, ...rest] = again.writes
        expect([write?.key, rest]).toEqual([alice.key, []])
        again.socket.receive({ t: 'writeResult', id: write?.id, ok: true, seq: 1 })
        again.socket.receive({ t: 'commit', seq: 1 })
        await vi.advanceTimersByTimeAsync(0)
        expect(storedEntries(storage).map((entry) => entry.tag)).toEqual([tagOf('bob')])
        expect((await reloadedPage({ user: 'bob' })).writes.map((frame) => frame.key)).toEqual([bob.key])
    })

    it('a 4005 of the same user at another server keeps the kept write of the first server', async () => {
        const storage = memoryStorage()
        const first = await cutWrite(storage)
        const other = await cutWrite(storage, { url: 'ws://other/ws' })
        expect(storedEntries(storage).map((entry) => [entry.url, entry.writes.map((write) => write.key)])).toEqual([
            ['ws://fake/ws', [first.key]],
            ['ws://other/ws', [other.key]],
        ])
    })

    /** A connection whose token function names another user from its second socket on. */
    async function switchingPage() {
        let user = 'alice'
        const made = await openedSocket({ onStale: () => {}, token: () => fakeToken(user) })
        made.socket(0).receive(readyFor(made.socket(0)))
        /** The socket drops, and the next one gets a `ready` of `next`. */
        const reconnectAs = async (next: string) => {
            user = next
            made.socket(0).fireClose(1012)
            await vi.advanceTimersByTimeAsync(30_000)
            made.socket(1).fireOpen()
            made.socket(1).receive(readyFor(made.socket(1)))
            await vi.advanceTimersByTimeAsync(0)
        }
        const write = () =>
            made.connection.write(insertOps).then(
                () => 'resolved',
                (error: { code: string }) => error.code
            )
        return { ...made, reconnectAs, write }
    }

    it('a write made while the socket is down does not go out under another user, and it ends with other_user', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        let user = 'alice'
        const page = await openedSocket({ onStale: () => {}, token: () => fakeToken(user), onProtocolError: () => {} })
        page.socket(0).receive(readyFor(page.socket(0)))
        page.socket(0).fireClose(1012)
        const result = page.connection.write(insertOps).then(
            () => 'resolved',
            (error: { code: string }) => error.code
        )
        user = 'bob'
        await vi.advanceTimersByTimeAsync(30_000)
        page.socket(1).fireOpen()
        page.socket(1).receive(readyFor(page.socket(1)))
        await vi.advanceTimersByTimeAsync(0)
        expect(page.socket(1).frames().map((frame) => frame.t)).toEqual(['hello'])
        expect(await result).toBe('other_user')
        expect(page.connection.status()).toBe('closed')
    })

    it('a write of an impersonation session is not kept, and it ends with unknown_outcome', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const page = await openedSocket({ onStale: () => {} })
        page.socket(0).receive({ ...readyFor(page.socket(0)), auth: { ...READY_AUTH, kind: 'impersonation' } })
        const result = page.connection.write(insertOps).then(
            () => 'resolved',
            (error: { code: string }) => error.code
        )
        await page.socket(0).sentFrame((frame) => frame.t === 'write')
        page.socket(0).fireClose(4005)
        expect(await result).toBe('unknown_outcome')
        expect(storedEntries(storage)).toEqual([])
    })

    it('a sent write is not sent again under another user, and it ends with unknown_outcome', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const page = await switchingPage()
        const result = page.write()
        await page.socket(0).sentFrame((frame) => frame.t === 'write')
        await page.reconnectAs('bob')
        expect(page.socket(1).frames().filter((frame) => frame.t === 'write')).toEqual([])
        expect(await result).toBe('unknown_outcome')
    })

    it('a session of an impersonation sends no kept write of its user', async () => {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        const page = await openedSocket({ onStale: () => {} })
        page.socket(0).receive({ ...readyFor(page.socket(0)), auth: { ...READY_AUTH, kind: 'impersonation' } })
        await vi.advanceTimersByTimeAsync(0)
        expect(page.socket(0).frames().filter((frame) => frame.t === 'write')).toEqual([])
        expect(storedKeys(storage)).toEqual([sent.key])
    })

    it('an adopted write that 4005 cuts again keeps the time of its first send', async () => {
        const storage = memoryStorage()
        await cutWrite(storage)
        const again = await reloadedPage({}, READY_TIME + 3_600_000)
        expect(again.writes).toHaveLength(1)
        again.socket.fireClose(4005)
        expect(storedEntries(storage)[0]?.writes.map((write) => write.sentUnder)).toEqual([READY_TIME])
    })

    // A stop of the connection by the client is no answer of the server: the kept write stays for the next page.
    /** A reloaded page of alice whose adopted write is on the wire, with no answer. */
    async function adoptingPage(token?: () => string) {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        const page = await openedSocket({ onStale: () => {}, ...(token === undefined ? {} : { token }) })
        page.socket(0).receive(readyFor(page.socket(0)))
        expect((await page.socket(0).sentFrame((frame) => frame.t === 'write')).key).toBe(sent.key)
        return { ...page, storage, key: sent.key }
    }

    it('a close() keeps the adopted write of its user', async () => {
        const page = await adoptingPage()
        page.connection.close()
        page.socket(0).fireClose(1000)
        await vi.advanceTimersByTimeAsync(0)
        expect(storedKeys(page.storage)).toEqual([page.key])
    })

    it('a refusal of the connection keeps the adopted write of its user', async () => {
        const page = await adoptingPage()
        page.socket(0).fireClose(4003)
        await vi.advanceTimersByTimeAsync(0)
        expect(storedKeys(page.storage)).toEqual([page.key])
    })

    it('another user for the token keeps the adopted write of the user before, and does not send it', async () => {
        let user = 'alice'
        const page = await adoptingPage(() => fakeToken(user))
        user = 'bob'
        page.socket(0).fireClose(1012)
        await vi.advanceTimersByTimeAsync(30_000)
        page.socket(1).fireOpen()
        page.socket(1).receive(readyFor(page.socket(1)))
        await vi.advanceTimersByTimeAsync(0)
        expect(page.socket(1).frames().filter((frame) => frame.t === 'write')).toEqual([])
        expect(storedKeys(page.storage)).toEqual([page.key])
    })

    it('a refusal of the server ends the kept write', async () => {
        const storage = memoryStorage()
        await cutWrite(storage)
        const page = await reloadedPage()
        page.socket.receive({ t: 'writeResult', id: page.writes[0]?.id, ok: false, error: { code: 'forbidden', message: 'no' } })
        await vi.advanceTimersByTimeAsync(0)
        expect(storedKeys(storage)).toEqual([])
    })

    it('an error frame for the write ends the kept write', async () => {
        const storage = memoryStorage()
        await cutWrite(storage)
        const page = await reloadedPage()
        page.socket.receive({ t: 'error', id: page.writes[0]?.id, code: 'invalid_message', message: 'no' })
        await vi.advanceTimersByTimeAsync(0)
        expect(storedKeys(storage)).toEqual([])
    })

    it('a connection that goes stale keeps the entry of another connection of its user', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const second = await cutWrite(storage)
        const result = first.connection.write(insertOps).catch(() => {})
        const sent = await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result
        expect(storedKeys(storage)).toEqual([second.key, sent.key])
    })

    // A restored tab can hold the entry of a deleted account, and no `ready` gives its tag again: the key retention ends it.
    it('the first ready removes each entry of the server whose writes are all past the key retention, and no newer one', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const now = READY_TIME + 8 * 86_400_000
        const write = (key: string, sentUnder: number) => ({ key, ops: insertOps, sentUnder })
        const entry = (user: string, writes: ReturnType<typeof write>[], url = 'ws://fake/ws') => ({ url, tag: tagOf(user), writes })
        const newer = entry('newer', [write('n', now - 3_600_000)])
        const mixed = entry('mixed', [write('m1', READY_TIME), write('m2', now - 3_600_000)])
        const elsewhere = entry('gone', [write('e', READY_TIME)], 'ws://other/ws')
        storage.setItem(INFLIGHT_KEY, JSON.stringify([entry('gone', [write('g', READY_TIME)]), newer, mixed, elsewhere]))

        const errors: string[] = []
        const page = await reloadedPage({ onProtocolError: (error) => errors.push(error.code) }, now)

        expect(page.writes).toEqual([])
        expect(JSON.parse(storage.items.get(INFLIGHT_KEY) ?? '[]')).toEqual([newer, mixed, elsewhere])
        // The writes of another tag are of another user: the page reports nothing for them.
        expect(errors).toEqual([])
    })

    it('the drop of an expired entry of its own user is reported', async () => {
        const storage = memoryStorage()
        await cutWrite(storage, { user: 'bob' })
        const errors: string[] = []
        const late = await reloadedPage({ user: 'bob', onProtocolError: (error) => errors.push(error.code) }, READY_TIME + 8 * 86_400_000)
        expect(late.writes).toEqual([])
        expect(errors).toEqual(['unknown_outcome'])
        expect(storedEntries(storage)).toEqual([])
    })

    it('I1 an entry past the write-key retention is dropped and reported, a fresh one is sent again', async () => {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        expect(storedEntries(storage)[0]?.writes[0]?.sentUnder).toBe(READY_TIME)

        // Fresh: sent again with the same key.
        const fresh = await openedSocket({ onStale: () => {} })
        fresh.socket(0).receive(readyFor(fresh.socket(0), 0, 'a'.repeat(32), false, undefined, READY_TIME + 3_600_000))
        expect((await fresh.socket(0).sentFrame((frame) => frame.t === 'write')).key).toBe(sent.key)

        // Expired: 8 days later the server no longer knows the key.
        const errors: string[] = []
        const old = await openedSocket({ onStale: () => {}, onProtocolError: (error) => errors.push(error.code) })
        old.socket(0).receive(readyFor(old.socket(0), 0, 'a'.repeat(32), false, undefined, READY_TIME + 8 * 86_400_000))
        await vi.advanceTimersByTimeAsync(0)
        expect(old.socket(0).frames().filter((frame) => frame.t === 'write')).toEqual([])
        expect(errors).toEqual(['unknown_outcome'])
        expect(storedKeys(storage)).toEqual([])
    })

    it('an impersonation ready keeps the expired write of the user, and the next ready of the user reports it', async () => {
        const storage = memoryStorage()
        await cutWrite(storage)
        const late = READY_TIME + 8 * 86_400_000
        const errors: string[] = []
        const page = await openedSocket({ onStale: () => {}, onProtocolError: (error) => errors.push(error.code) })
        const impersonation = readyFor(page.socket(0), 0, 'a'.repeat(32), false, undefined, late)
        page.socket(0).receive({ ...impersonation, userTag: null, auth: { ...READY_AUTH, kind: 'impersonation' } })
        page.socket(0).fireClose(1012)
        await vi.advanceTimersByTimeAsync(30_000)
        page.socket(1).fireOpen()
        page.socket(1).receive(readyFor(page.socket(1), 0, 'a'.repeat(32), false, undefined, late))
        await vi.advanceTimersByTimeAsync(0)
        expect(errors).toEqual(['unknown_outcome'])
        expect(storedEntries(storage)).toEqual([])
    })

    it('M1 an adopted write goes out before a write of the new page that was made before ready', async () => {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        const second = await openedSocket({ onStale: () => {} })
        void second.connection.write([{ op: 'insert' as const, collection: 'notes/notes', row: { id: testId('n2') } }]).catch(() => {})
        second.socket(0).receive(readyFor(second.socket(0)))
        await vi.advanceTimersByTimeAsync(0)
        const keys = second.socket(0).frames().filter((frame) => frame.t === 'write').map((frame) => (frame as { key?: string }).key)
        expect(keys).toHaveLength(2)
        expect(keys[0]).toBe(sent.key)
    })

    it('M2 a storage that throws goes to onProtocolError', async () => {
        const storage = memoryStorage()
        storage.setItem = () => {
            throw new Error('quota')
        }
        vi.stubGlobal('sessionStorage', storage)
        const errors: string[] = []
        const first = await openedSocket({ onStale: () => {}, onProtocolError: (error) => errors.push(error.code) })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).catch(() => {})
        await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result
        await vi.advanceTimersByTimeAsync(0)
        expect(errors).toContain('session_storage')
    })

    it('M3 a build value that is not 128 printable ASCII characters is sent as null', async () => {
        for (const content of ['x'.repeat(129), 'café', 'a\nb']) {
            vi.stubGlobal('document', documentWith(content))
            const { socket } = await openedSocket()
            expect(socket(0).frames()[0]).toMatchObject({ t: 'hello', build: null })
        }
    })

    it('M4 the generation_changed error frame stops the connection as stale, once', async () => {
        const stale = vi.fn()
        const { connection, socket, count } = await openedSocket({ onStale: stale })
        socket(0).receive({ t: 'error', code: 'generation_changed', message: 'stale' })
        expect(connection.status()).toBe('stale')
        socket(0).fireClose(4005)
        await vi.advanceTimersByTimeAsync(3_600_000)
        expect(stale).toHaveBeenCalledTimes(1)
        expect(count()).toBe(1)
    })

    it('M5 with no meta tag the reload marker is the build of the server, so a later build reloads again', async () => {
        const reload = vi.fn()
        vi.stubGlobal('location', { reload })
        vi.stubGlobal('sessionStorage', memoryStorage())
        const staleUnder = async (schema: string) => {
            const made = await openedSocket()
            made.socket(0).receive({ ...readyFor(made.socket(0)), schemaVersion: schema })
            made.socket(0).fireClose(4005)
        }
        await staleUnder('b'.repeat(32))
        expect(reload).toHaveBeenCalledTimes(1)
        await staleUnder('b'.repeat(32))
        expect(reload).toHaveBeenCalledTimes(1)
        await staleUnder('c'.repeat(32))
        expect(reload).toHaveBeenCalledTimes(2)
    })
})
