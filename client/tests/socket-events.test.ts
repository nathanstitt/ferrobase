import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, FerrobaseError, ferrobaseCollection, MAX_WRITE_WAIT_MS, type ServerErrorCode } from '../src/index.ts'
import { fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { note, testId, waitFor } from './helpers.ts'

// The hello of a script in Node: no define, no meta tag, no page.
const GENERATION_NULL = { t: 'hello', protocol: 9, schemaVersion: null, build: null, platform: null }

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

    // The first back-off is 250 ms ±20 %, so 300 ms always passes it; a long wait after it shows that
    // no second attempt was scheduled.
    const FIRST_BACKOFF_MS = 300
    const LONG_WAIT_MS = 10_000

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        return { connection, sockets: fakes.sockets }
    }

    it('an error frame with the id of a pending write rejects that write', async () => {
        const { connection, sockets } = openFake()
        const socket = sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        const result = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const sent = socket.frames().find((frame) => frame.t === 'write')
        socket.receive({ t: 'error', code: 'invalid_message', message: 'bad write', id: sent?.id })
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_message' && error.message === 'bad write'
        )
    })

    it('an error before open, with no close, keeps a queued write for the reconnect (offline after the wait limit) and schedules one reconnect', async () => {
        vi.useFakeTimers()
        const { connection, sockets } = openFake()
        const result = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const rejection = expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
        first(sockets).fireError()
        expect(connection.status()).toBe('closed')
        expect(first(sockets).closeCalls).toBe(1)
        expect(sockets).toHaveLength(1)
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        expect(sockets).toHaveLength(2)
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
        vi.advanceTimersByTime(MAX_WRITE_WAIT_MS)
        await rejection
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
        fresh.receive(ready())
        expect(connection.status()).toBe('open')
        old.fireClose()
        expect(connection.status()).toBe('open')
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
        expect(fresh.closeCalls).toBe(0)
    })

    it('a token that the server refuses two times in sequence stops the connection: no reconnect, one report, every pending call rejected', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: unknown[] = []
        const reasons: string[] = []
        const connection = connect({
            url: 'ws://fake/ws',
            auth: (reason) => {
                reasons.push(reason)
                return 'not a token'
            },
            webSocketFactory: fakes.factory,
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const { sockets } = fakes
        const subscriptionErrors: unknown[] = []
        connection.subscribe('notes/notes', { where: null }, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
            onError: (error) => subscriptionErrors.push(error),
        })
        const isSignedOut = (error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out'
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'mallory') }])
        const rejection = expect(pending).rejects.toSatisfy(isSignedOut)
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        socket.fireClose(4002)
        // The first refusal asks the source again, at once, and is no error for the app.
        expect(reports).toEqual([])
        const second = sockets[1]
        if (!second) throw new Error('no second socket')
        second.fireOpen()
        second.receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        second.fireClose(4002)
        await rejection
        expect(reasons).toEqual(['connect', 'refused'])
        expect(connection.status()).toBe('closed')
        expect(reports).toHaveLength(1)
        expect(reports[0]).toSatisfy(isSignedOut)
        expect(subscriptionErrors).toHaveLength(1)
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(2)
        expect(reports).toHaveLength(1)
        await expect(connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'mallory') }])).rejects.toSatisfy(isSignedOut)
        expect(sockets).toHaveLength(2)
    })

    it('a refused token after a reconnect resolves a write that the server committed, and rejects a write that was never sent', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: unknown[] = []
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        const { sockets } = fakes
        const old = first(sockets)
        old.fireOpen()
        old.receive(ready())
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
        const unsentRejection = expect(unsent).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out')
        fresh.receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        fresh.fireClose(4002)
        const third = sockets[2]
        if (!third) throw new Error('no third socket')
        third.fireOpen()
        third.receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        third.fireClose(4002)
        await expect(committed).resolves.toBeUndefined()
        await unsentRejection
        expect(reports).toHaveLength(1)
    })

    it('hello carries protocol 9 and no resume on the first socket, and the session of the last ready after a reconnect', () => {
        vi.useFakeTimers()
        const { sockets } = openFake()
        const old = first(sockets)
        old.fireOpen()
        expect(old.frames()[0]).toEqual({ ...GENERATION_NULL, token: fakeToken('alice') })
        old.receive(ready(0, 'f'.repeat(32)))
        old.fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const second = sockets[1]
        if (!second) throw new Error('no second socket')
        second.fireOpen()
        expect(second.frames()[0]).toEqual({ ...GENERATION_NULL, token: fakeToken('alice'), resume: 'f'.repeat(32) })
        // The next ready brings a new session (another role, say): the third hello sends that one.
        second.receive(ready(0, 'e'.repeat(32)))
        second.fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const third = sockets[2]
        if (!third) throw new Error('no third socket')
        third.fireOpen()
        expect(third.frames()[0]).toEqual({ ...GENERATION_NULL, token: fakeToken('alice'), resume: 'e'.repeat(32) })
    })

    it('a connection that never got a ready sends no resume', () => {
        vi.useFakeTimers()
        const { sockets } = openFake()
        first(sockets).fireOpen()
        first(sockets).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const second = sockets[1]
        if (!second) throw new Error('no second socket')
        second.fireOpen()
        expect(second.frames()[0]).toEqual({ ...GENERATION_NULL, token: fakeToken('alice') })
    })

    it('an unsupported_protocol error closes the connection for good: no reconnect, one report, every pending call rejected', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: unknown[] = []
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const { sockets } = fakes
        const subscriptionErrors: unknown[] = []
        connection.subscribe('notes/notes', { where: null }, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
            onError: (error) => subscriptionErrors.push(error),
        })
        const isUnsupported = (error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_protocol'
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const rejection = expect(pending).rejects.toSatisfy(isUnsupported)
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive({
            t: 'error',
            code: 'unsupported_protocol',
            message: 'this server speaks protocol 4 to 4; the client sent protocol 5',
            supported: { min: 4, max: 4 },
        })
        await rejection
        expect(connection.status()).toBe('closed')
        expect(reports).toHaveLength(1)
        expect(reports[0]).toSatisfy(isUnsupported)
        expect(subscriptionErrors).toHaveLength(1)
        expect(subscriptionErrors[0]).toSatisfy(isUnsupported)
        expect(socket.closeCalls).toBe(1)
        // The server's close frame (4001) comes after the error: it starts no second attempt.
        socket.fireClose()
        vi.advanceTimersByTime(LONG_WAIT_MS)
        expect(sockets).toHaveLength(1)
        expect(reports).toHaveLength(1)
        await expect(connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'alice') }])).rejects.toSatisfy(isUnsupported)
        expect(sockets).toHaveLength(1)
    })

    it('an unsupported_protocol error rejects a write that was sent and not answered with unknown_outcome', async () => {
        vi.useFakeTimers()
        const { connection, sockets } = openFake()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive(ready())
        const sent = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const rejection = expect(sent).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_outcome')
        socket.receive({ t: 'error', code: 'unsupported_protocol', message: 'no', supported: { min: 2, max: 2 } })
        await rejection
    })

    function openFakeReporting() {
        const fakes = fakeSockets()
        const reports: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        return { connection, sockets: fakes.sockets, reports }
    }

    it('an error frame that ends an established subscription calls its onError and onProtocolError, each once', () => {
        const { connection, sockets, reports } = openFakeReporting()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive(ready())
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
            onError: (error) => errors.push(error),
        })
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        socket.receive({ t: 'snapshot', sub: sub?.id, rows: [], seq: 0 })
        expect(reports).toHaveLength(0)

        socket.receive({ t: 'error', code: 'too_many_rows', message: 'the result has more than 10000 rows', id: sub?.id })
        expect(errors.map((error) => error.code)).toEqual(['too_many_rows'])
        expect(reports.map((error) => error.code)).toEqual(['too_many_rows'])
        expect(reports[0]).toBe(errors[0])
    })

    it('an error at the sub after a reconnect ends an established subscription: onError and onProtocolError, each once', async () => {
        vi.useFakeTimers()
        const { connection, sockets, reports } = openFakeReporting()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive(ready())
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
            onError: (error) => errors.push(error),
        })
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        socket.receive({ t: 'snapshot', sub: sub?.id, rows: [], seq: 0 })
        socket.fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const fresh = sockets[1]
        if (!fresh) throw new Error('no second socket')
        fresh.fireOpen()
        fresh.receive(ready())
        const again = fresh.frames().find((frame) => frame.t === 'sub')
        fresh.receive({ t: 'error', code: 'too_many_subscriptions', message: 'a connection holds at most 100 subscriptions', id: again?.id })
        expect(errors.map((error) => error.code)).toEqual(['too_many_subscriptions'])
        expect(reports.map((error) => error.code)).toEqual(['too_many_subscriptions'])
    })

    it('a refusal of a first sub calls its onError only: the load rejects, nothing is reported', () => {
        const { connection, sockets, reports } = openFakeReporting()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive(ready())
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/nothing', { where: null }, {
            onSnapshot: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
            onError: (error) => errors.push(error),
        })
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        socket.receive({ t: 'error', code: 'unknown_collection', message: 'unknown collection', id: sub?.id })
        expect(errors.map((error) => error.code)).toEqual(['unknown_collection'])
        expect(reports).toHaveLength(0)
    })

    async function establishedNotes() {
        const { connection, sockets, reports } = openFakeReporting()
        const socket = first(sockets)
        socket.fireOpen()
        socket.receive(ready())
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const view = createLiveQueryCollection((q) => q.from({ note: notes }))
        const loading = view.preload()
        await waitFor(() => socket.frames().some((frame) => frame.t === 'sub'), 'the sub frame')
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        const rows = [{ ...note('n1', 'alice'), _version: 1 }, { ...note('n2', 'bob'), _version: 1 }]
        socket.receive({ t: 'snapshot', sub: sub?.id, rows, seq: 0 })
        await loading
        expect(view.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
        return { sockets, socket, sub, notes, view, reports }
    }

    // TanStack DB 1.0: after the first ready, a sync problem is in `health` (a `failureReason`), not in
    // `status`, which stays `ready` (types.ts, `CollectionStatus` and `HealthNode`).
    it('a too_many_rows error for a live subscription shows in the health of the collection and its live query, and keeps its rows', async () => {
        const { socket, sub, notes, view, reports } = await establishedNotes()
        const code: ServerErrorCode = 'too_many_rows'
        socket.receive({ t: 'error', code, message: 'the result has more than 10000 rows; a filter must narrow it', id: sub?.id })
        await waitFor(() => notes.health.failureReason !== null, 'the collection to show the failure')
        const cause = notes.health.failureReason?.cause
        expect(cause instanceof FerrobaseError && cause.code === 'too_many_rows').toBe(true)
        expect(notes.status).toBe('ready')
        await expect(notes.preload()).resolves.toBeUndefined()
        expect(view.health.hasErrors).toBe(true)
        expect(view.health.sources.map((source) => source.failureReason?.cause)).toEqual([cause])
        // Not an empty list: the rows that the client had stay, labelled by the failure.
        expect(notes.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
        expect(view.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
        expect(reports.map((error) => error.code)).toEqual(['too_many_rows'])
        // A late frame of the ended subscription changes nothing.
        socket.receive({ t: 'change', sub: sub?.id, seq: 1, event: 'insert', row: { ...note('n3', 'alice'), _version: 1 } })
        socket.receive({ t: 'commit', seq: 1 })
        expect(notes.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
        // When the live query ends, its rows go and the failure leaves the collection's health.
        await view.cleanup()
        await waitFor(() => notes.health.failureReason === null, 'the collection to recover')
        expect(notes.health.hasErrors).toBe(false)
        expect(notes.toArray).toHaveLength(0)
    })

    it('a too_many_subscriptions error at the resumed sub after a reconnect shows in the health of the collection, and the status stays ready', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const { sockets, socket, notes, reports } = await establishedNotes()
        socket.fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const fresh = sockets[1]
        if (!fresh) throw new Error('no second socket')
        fresh.fireOpen()
        fresh.receive(ready(0, 'a'.repeat(32), true))
        const again = fresh.frames().find((frame) => frame.t === 'sub')
        // The resumed sub carries the number of its last snapshot.
        expect(again).toMatchObject({ since: 0 })
        fresh.receive({ t: 'error', code: 'too_many_subscriptions', message: 'a connection holds at most 100 subscriptions', id: again?.id })
        // The health changes in a microtask after the frame.
        await Promise.resolve()
        expect(notes.status).toBe('ready')
        const cause = notes.health.failureReason?.cause
        expect(cause instanceof FerrobaseError && cause.code === 'too_many_subscriptions').toBe(true)
        expect(notes.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
        expect(reports.map((error) => error.code)).toEqual(['too_many_subscriptions'])
    })
})
