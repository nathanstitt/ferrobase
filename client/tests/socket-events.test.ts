import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, FerrobaseError, ferrobaseCollection, type ServerErrorCode } from '../src/index.ts'
import { fakeSockets } from './fake-socket.ts'
import { note, waitFor } from './helpers.ts'

describe('connection events on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function first<T>(items: T[]): T {
        const item = items[0]
        if (item === undefined) throw new Error('no socket')
        return item
    }

    // The first back-off is 250 ms; a long wait after it shows that no second attempt was scheduled.
    const FIRST_BACKOFF_MS = 250
    const LONG_WAIT_MS = 10_000

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory })
        connections.push(connection)
        return { connection, sockets: fakes.sockets }
    }

    it('an error frame with the id of a pending write rejects that write', async () => {
        const { connection, sockets } = openFake()
        const socket = sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive({ t: 'ready', seq: 0 })
        const result = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const sent = socket.frames().find((frame) => frame.t === 'write')
        socket.receive({ t: 'error', code: 'invalid_message', message: 'bad write', id: sent?.id })
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_message' && error.message === 'bad write'
        )
    })

    it('an error before open, with no close, rejects a queued write with offline and schedules one reconnect', async () => {
        vi.useFakeTimers()
        const { connection, sockets } = openFake()
        const result = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const rejection = expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
        first(sockets).fireError()
        await rejection
        expect(connection.status()).toBe('closed')
        expect(first(sockets).closeCalls).toBe(1)
        expect(sockets).toHaveLength(1)
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        expect(sockets).toHaveLength(2)
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
    })

    it('an error and then a close before open schedule one reconnect only', () => {
        vi.useFakeTimers()
        const { sockets } = openFake()
        first(sockets).fireError()
        first(sockets).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        expect(sockets).toHaveLength(2)
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
    })

    it('a late close of the old socket does not end the new connection', () => {
        vi.useFakeTimers()
        const { connection, sockets } = openFake()
        const old = first(sockets)
        old.fireError()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const fresh = sockets[1]
        if (!fresh) throw new Error('no second socket')
        fresh.fireOpen()
        fresh.receive({ t: 'ready', seq: 0 })
        expect(connection.status()).toBe('open')
        old.fireClose()
        expect(connection.status()).toBe('open')
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
        expect(fresh.closeCalls).toBe(0)
    })

    it('an unknown_user error closes the connection for good: no reconnect, one report, every pending call rejected', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: unknown[] = []
        const connection = connect({
            url: 'ws://fake/ws',
            userId: 'mallory',
            webSocketFactory: fakes.factory,
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const { sockets } = fakes
        const subscriptionErrors: unknown[] = []
        connection.subscribe('notes/notes', null, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelete: () => {},
            onError: (error) => subscriptionErrors.push(error),
        })
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'mallory') }])
        const rejection = expect(pending).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_user')
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive({ t: 'error', code: 'unknown_user', message: 'unknown user "mallory"' })
        await rejection
        expect(connection.status()).toBe('closed')
        expect(reports).toHaveLength(1)
        expect(reports[0]).toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_user')
        expect(subscriptionErrors).toHaveLength(1)
        expect(socket.closeCalls).toBe(1)
        socket.fireClose()
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(1)
        expect(reports).toHaveLength(1)
        await expect(connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'mallory') }])).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_user'
        )
        expect(sockets).toHaveLength(1)
    })

    it('an unknown_user error after a reconnect resolves a write that the server committed, and rejects a write that was never sent', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: unknown[] = []
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        const { sockets } = fakes
        const old = first(sockets)
        old.fireOpen()
        old.receive({ t: 'ready', seq: 0 })
        const committed = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const sent = old.frames().find((frame) => frame.t === 'write')
        old.receive({ t: 'writeResult', id: sent?.id, ok: true, seq: 1 })
        // The commit frame is lost: the socket closes first.
        old.fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const fresh = sockets[1]
        if (!fresh) throw new Error('no second socket')
        fresh.fireOpen()
        const unsent = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'alice') }])
        const unsentRejection = expect(unsent).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_user')
        fresh.receive({ t: 'error', code: 'unknown_user', message: 'unknown user "alice"' })
        await expect(committed).resolves.toBeUndefined()
        await unsentRejection
        expect(reports).toHaveLength(1)
    })

    it('a too_many_rows error for a live subscription calls its onError once and releases its rows', async () => {
        const { connection, sockets } = openFake()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive({ t: 'ready', seq: 0 })
        const errors: FerrobaseError[] = []
        const counted: Connection = {
            ...connection,
            subscribe: (collection, where, handlers) =>
                connection.subscribe(collection, where, {
                    ...handlers,
                    onError: (error) => {
                        errors.push(error)
                        handlers.onError?.(error)
                    },
                }),
        }
        const notes = createCollection(ferrobaseCollection({ connection: counted, package: 'notes', collection: schema.notes }))
        const view = createLiveQueryCollection((q) => q.from({ note: notes }))
        const loading = view.preload()
        await waitFor(() => socket.frames().some((frame) => frame.t === 'sub'), 'the sub frame')
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        const rows = [{ ...note('n1', 'alice'), _version: 1 }, { ...note('n2', 'bob'), _version: 1 }]
        socket.receive({ t: 'snapshot', sub: sub?.id, rows, seq: 0 })
        await loading
        expect(view.toArray.map((row) => row.id).sort()).toEqual(['n1', 'n2'])

        const code: ServerErrorCode = 'too_many_rows'
        socket.receive({ t: 'error', code, message: 'the result has more than 10000 rows; a filter must narrow it', id: sub?.id })
        await waitFor(() => view.toArray.length === 0, 'the rows to be released')
        expect(errors).toHaveLength(1)
        expect(errors[0]).toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'too_many_rows')
        // A late frame of the ended subscription changes nothing.
        socket.receive({ t: 'change', sub: sub?.id, seq: 1, event: 'insert', row: { ...note('n3', 'alice'), _version: 1 } })
        socket.receive({ t: 'commit', seq: 1 })
        expect(view.toArray).toHaveLength(0)
        expect(errors).toHaveLength(1)
    })
})
