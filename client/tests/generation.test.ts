// Protocol 7 on the client (4c plan, Task 9): the `hello` carries the schema version, the web build and the platform,
// and a close 4005 (`generation_changed`) stops the connection with the state `stale` and calls `onStale`. A fake
// socket, fake timers and fake globals: the test fires each event itself.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect } from '../src/index.ts'
import { PROTOCOL_VERSION } from '../src/protocol.ts'
import { type FakeSocket, fakeSockets, fakeToken, READY_TIME, readyFor } from './fake-socket.ts'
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

    function open(options: { onStale?: () => void; onProtocolError?: (error: { code: string }) => void } = {}) {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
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

    async function openedSocket(options: { onStale?: () => void; onProtocolError?: (error: { code: string }) => void } = {}) {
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
            protocol: 7,
            token: fakeToken('alice'),
            schemaVersion: SCHEMA,
            build: 'build-1',
            platform: 'web',
        })
        expect(PROTOCOL_VERSION).toBe(7)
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
        const stored = JSON.parse(storage.items.get(INFLIGHT_KEY) ?? 'null') as { writes: { key: string; ops: unknown }[] } | null
        expect(stored?.writes.map((write) => write.key)).toEqual([sent.key])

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
        expect(JSON.parse(storage.items.get(INFLIGHT_KEY) ?? '{"writes":[]}').writes).toEqual([])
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
    async function cutWrite(storage: ReturnType<typeof memoryStorage>) {
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).catch(() => {})
        const sent = await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result
        return sent
    }

    it('I1 an entry past the write-key retention is dropped and reported, a fresh one is sent again', async () => {
        const storage = memoryStorage()
        const sent = await cutWrite(storage)
        const stored = JSON.parse(storage.items.get(INFLIGHT_KEY) ?? 'null') as { writes: { key: string; sentUnder: number }[] }
        expect(stored.writes[0]?.sentUnder).toBe(READY_TIME)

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
        expect(JSON.parse(storage.items.get(INFLIGHT_KEY) ?? '{"writes":[]}').writes).toEqual([])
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
