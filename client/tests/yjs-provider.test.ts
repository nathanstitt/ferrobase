// The Yjs provider on a fake socket (plan 2d-3 Task 18; 2d spec sections 12.3 to 12.6, 13.2 and 21). The test plays the
// server with a second `Y.Doc` and fake timers: each frame, each close and each wait is made by the test, so no test
// sleeps. Each document has a fixed client id.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { Awareness, applyAwarenessUpdate, encodeAwarenessUpdate } from 'y-protocols/awareness'
import * as Y from 'yjs'
import { connect, type Connection, type FerrobaseError, RATE_RETRY_MS, RECONNECT_DELAYS_MS } from '../src/index.ts'
import { MAX_INBOUND_BYTES, MAX_STATE_BYTES } from '../src/yjs/chunks.ts'
import { AWARENESS_MS, openDocument, type OpenOptions, UPDATE_BATCH_MS, type YjsProvider } from '../src/yjs/index.ts'
import {
    decodeChunk,
    decodeChunkAck,
    decodeFrame,
    encodeAck,
    encodeChunk,
    encodeChunkAck,
    encodeError,
    encodeFrame,
    encodeStateReply,
    type Frame,
    type FrameKind,
    Kind,
} from '../src/yjs/wire.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready, READY_USER } from './fake-socket.ts'

// A pass-through, so that a test can read how much each merge of the client takes.
vi.mock('yjs', async (importOriginal) => {
    const actual = await importOriginal<typeof Y>()
    return { ...actual, mergeUpdates: vi.fn(actual.mergeUpdates) }
})

const DOC = '01J00000000000000000000D01'
const SERVER_ID = 50

/** A small transfer: chunks of 64 bytes, a window of 2. */
const SMALL = { ...LIMITS, maxUpdateBytes: 64, chunkBytes: 64, chunkWindow: 2, maxTransferBytes: 100 }

function makeDoc(clientID: number, content = ''): Y.Doc {
    const doc = new Y.Doc()
    doc.clientID = clientID
    if (content !== '') doc.getText('t').insert(0, content)
    return doc
}

const text = (doc: Y.Doc) => doc.getText('t').toString()

const frames = (socket: FakeSocket): Frame[] =>
    socket.sentBinary.map((bytes) => {
        const frame = decodeFrame(bytes)
        if (frame === null) throw new Error('the client sent bytes that are not a frame')
        return frame
    })

const ofKind = (socket: FakeSocket, kind: FrameKind) => frames(socket).filter((frame) => frame.kind === kind)

const kinds = (socket: FakeSocket) => frames(socket).map((frame) => frame.kind)

function last(socket: FakeSocket, kind: FrameKind): Frame {
    const found = ofKind(socket, kind).at(-1)
    expect(found, `a frame of the kind ${kind}`).toBeDefined()
    return found as Frame
}

function serve(socket: FakeSocket, kind: FrameKind, seq: number, payload: Uint8Array): void {
    socket.receiveBinary(encodeFrame({ kind, documentId: DOC, seq: BigInt(seq), payload }))
}

/** The `state_reply` of `server` to the last `state_request` of the socket. */
function replyPayload(socket: FakeSocket, server: Y.Doc, readOnly = false): Uint8Array {
    const request = last(socket, Kind.stateRequest)
    return encodeStateReply({
        readOnly,
        stateVector: Y.encodeStateVector(server),
        diff: Y.encodeStateAsUpdate(server, request.payload),
    })
}

function reply(socket: FakeSocket, server: Y.Doc, readOnly = false, seq = 1): void {
    serve(socket, Kind.stateReply, seq, replyPayload(socket, server, readOnly))
}

/** The frame of a role change (ruling 47): the flag, the state vector and an empty diff. */
function roleReply(socket: FakeSocket, server: Y.Doc, readOnly: boolean): void {
    const payload = encodeStateReply({ readOnly, stateVector: Y.encodeStateVector(server), diff: new Uint8Array([0, 0]) })
    serve(socket, Kind.stateReply, 2, payload)
}

function ack(socket: FakeSocket, update: Frame): void {
    serve(socket, Kind.ack, Number(update.seq), encodeAck(9n))
}

function fail(socket: FakeSocket, seq: number, code: string): void {
    serve(socket, Kind.error, seq, encodeError(code, `the server says ${code}`))
}

function closed(socket: FakeSocket, code: string): void {
    serve(socket, Kind.close, 0, encodeError(code, `closed for ${code}`))
}

/** Sends `payload` as the chunks of a frame of the kind `inner`, `size` bytes each. */
function serveChunks(socket: FakeSocket, inner: FrameKind, seq: number, payload: Uint8Array, size = 64): number {
    const count = Math.ceil(payload.length / size)
    for (let index = 0; index < count; index += 1) {
        const header = { inner, transfer: 7, index, count, totalBytes: payload.length }
        serve(socket, Kind.chunk, seq, encodeChunk(header, payload.subarray(index * size, (index + 1) * size)))
    }
    return count
}

describe('a Yjs document on a fake socket', () => {
    const connections: Connection[] = []
    const awarenesses: Awareness[] = []
    let reports: FerrobaseError[] = []

    beforeEach(() => {
        vi.useFakeTimers()
        reports = []
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        for (const awareness of awarenesses.splice(0)) {
            awareness.destroy()
        }
        vi.useRealTimers()
    })

    function awarenessOf(doc: Y.Doc): Awareness {
        const awareness = new Awareness(doc)
        awarenesses.push(awareness)
        return awareness
    }

    function connectFake(limits: object = LIMITS) {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, 'a'.repeat(32), false, limits))
        /** The socket closes and the next one gets its `ready`. */
        const reconnect = (index: number, user: object = READY_USER) => {
            socket(index - 1).fireClose()
            vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
            socket(index).fireOpen()
            socket(index).receive({ ...ready(0, 'a'.repeat(32), false, limits), user })
        }
        return { connection, socket, reconnect }
    }

    function open(doc: Y.Doc, options?: OpenOptions, limits: object = LIMITS) {
        const fake = connectFake(limits)
        const provider = openDocument(fake.connection, DOC, doc, options)
        const statuses: string[] = []
        const closes: string[] = []
        provider.on('status', (status, reason) => statuses.push(reason === null ? status : `${status} ${reason}`))
        provider.on('closed', (error) => closes.push(error.code))
        return { ...fake, provider, statuses, closes }
    }

    /** `provider.synced` resolved or rejected, after the pending microtasks. */
    async function settled(provider: YjsProvider): Promise<string> {
        let outcome = 'waiting'
        provider.synced.then(
            () => {
                outcome = 'resolved'
            },
            (error: FerrobaseError) => {
                outcome = error.code
            }
        )
        await vi.advanceTimersByTimeAsync(0)
        return outcome
    }

    const type = (doc: Y.Doc, content: string) => doc.getText('t').insert(doc.getText('t').length, content)
    const batch = () => vi.advanceTimersByTime(UPDATE_BATCH_MS)

    it('CP1 open_sync_and_status', async () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID, 'hello')
        const { socket, provider, statuses } = open(doc)
        expect(provider.status).toBe('loading')
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
        expect(last(socket(0), Kind.stateRequest).documentId).toBe(DOC)
        expect(last(socket(0), Kind.stateRequest).seq).toBe(0n)
        expect(await settled(provider)).toBe('waiting')

        reply(socket(0), server, false, 4)
        expect(text(doc)).toBe('hello')
        expect(statuses).toEqual(['synced'])
        expect(await settled(provider)).toBe('resolved')
        // Nothing of its own: no update goes out.
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])

        // An update of another client applies, and is not sent back.
        const before = Y.encodeStateVector(server)
        type(server, ' world')
        serve(socket(0), Kind.update, 5, Y.encodeStateAsUpdate(server, before))
        batch()
        expect(text(doc)).toBe('hello world')
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
    })

    it('CP1b close_leaves_the_room_and_the_id_is_free_again', () => {
        const doc = makeDoc(1)
        const { connection, socket, provider, statuses, closes } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        expect(() => openDocument(connection, DOC, makeDoc(2))).toThrow(expect.objectContaining({ code: 'id_in_use' }))
        expect(() => openDocument(connection, 'not-a-ulid', makeDoc(2))).toThrow(expect.objectContaining({ code: 'invalid_id' }))
        type(doc, 'x')
        provider.close()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update, Kind.close])
        expect([statuses.at(-1), closes]).toEqual(['closed', []])
        type(doc, 'y')
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update, Kind.close])
        openDocument(connection, DOC, makeDoc(2))
        expect(kinds(socket(0)).at(-1)).toBe(Kind.stateRequest)
    })

    it('CP2 local_updates_batch_for_30_ms', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc)
        reply(socket(0), server)
        type(doc, 'a')
        vi.advanceTimersByTime(UPDATE_BATCH_MS - 1)
        type(doc, 'b')
        expect(ofKind(socket(0), Kind.update)).toEqual([])
        vi.advanceTimersByTime(1)
        expect(ofKind(socket(0), Kind.update).map((frame) => frame.seq)).toEqual([1n])
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe('ab')
        expect(provider.pending).toBe(1)
        ack(socket(0), last(socket(0), Kind.update))
        expect(provider.pending).toBe(0)
        type(doc, 'c')
        batch()
        expect(last(socket(0), Kind.update).seq).toBe(2n)
    })

    it('CP2b a_batch_over_the_update_size_is_split_by_transaction', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket } = open(doc, undefined, SMALL)
        reply(socket(0), server)
        type(doc, 'a'.repeat(30))
        type(doc, 'b'.repeat(30))
        type(doc, 'c'.repeat(30))
        batch()
        const updates = ofKind(socket(0), Kind.update)
        expect(updates.length).toBeGreaterThan(1)
        for (const update of updates) {
            expect(update.payload.length).toBeLessThanOrEqual(64)
            Y.applyUpdate(server, update.payload)
        }
        expect(text(server)).toBe(text(doc))
    })

    it('CP2c one_change_over_the_update_size_goes_as_the_first_diff_of_a_new_state_request', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket } = open(doc, undefined, { ...SMALL, maxTransferBytes: 1000 })
        reply(socket(0), server)
        type(doc, 'x'.repeat(100))
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
        reply(socket(0), server)
        expect(kinds(socket(0)).slice(2)).toEqual([Kind.chunk, Kind.chunk])
    })

    it('CP3 an_update_stays_until_its_ack', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID, 'keep')
        const { socket, provider, statuses, reconnect } = open(doc)
        reply(socket(0), server)
        type(doc, '!')
        batch()
        expect(provider.pending).toBe(1)

        reconnect(1)
        expect(statuses).toEqual(['synced', 'offline'])
        expect(kinds(socket(1))).toEqual([Kind.stateRequest])
        expect(last(socket(1), Kind.stateRequest).seq).toBe(1n)
        // The server did not get the update: the diff holds it.
        reply(socket(1), server)
        Y.applyUpdate(server, last(socket(1), Kind.update).payload)
        expect(text(server)).toBe('keep!')
        expect(provider.pending).toBe(1)

        // A delete shows in no state vector: the diff holds it too.
        ack(socket(1), last(socket(1), Kind.update))
        doc.getText('t').delete(0, 4)
        batch()
        reconnect(2)
        reply(socket(2), server)
        Y.applyUpdate(server, last(socket(2), Kind.update).payload)
        expect(text(server)).toBe('!')

        // All of it is on the server: no update goes out.
        ack(socket(2), last(socket(2), Kind.update))
        reconnect(3)
        reply(socket(3), server)
        expect(kinds(socket(3))).toEqual([Kind.stateRequest])
        expect(provider.pending).toBe(0)
    })

    it('CP3b edits_offline_go_out_after_the_reconnect', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc)
        reply(socket(0), server)
        socket(0).fireClose()
        type(doc, 'away')
        batch()
        expect(provider.pending).toBe(1)
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready())
        reply(socket(1), server)
        Y.applyUpdate(server, last(socket(1), Kind.update).payload)
        expect([text(server), provider.pending]).toEqual(['away', 1])
    })

    it('CP4 read_only_keeps_updates_and_sends_them_later', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID, 'ro')
        const { socket, provider, statuses } = open(doc)
        reply(socket(0), server, true)
        expect([provider.status, provider.reason]).toEqual(['readOnly', null])
        type(doc, '+')
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
        expect(provider.pending).toBe(1)

        roleReply(socket(0), server, false)
        expect(provider.status).toBe('synced')
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe('ro+')
        ack(socket(0), last(socket(0), Kind.update))

        // The first drop of an update after the role changed.
        type(doc, '?')
        batch()
        fail(socket(0), Number(last(socket(0), Kind.update).seq), 'read_only')
        expect([provider.status, provider.pending]).toEqual(['readOnly', 1])
        const sent = socket(0).sentBinary.length
        vi.advanceTimersByTime(10_000)
        expect(socket(0).sentBinary.length).toBe(sent)
        roleReply(socket(0), server, false)
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe('ro+?')
        expect(statuses).toEqual(['readOnly', 'synced', 'readOnly', 'synced'])
    })

    it('CP4b refused_read_only_asks_the_app_to_reopen', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider, statuses } = open(doc)
        reply(socket(0), server)
        type(doc, 'x')
        batch()
        fail(socket(0), Number(last(socket(0), Kind.update).seq), 'not_allowed')
        roleReply(socket(0), server, true)
        fail(socket(0), 0, 'refused_read_only')
        expect([provider.status, provider.reason]).toEqual(['readOnly', 'reopen'])
        expect(statuses).toEqual(['synced', 'readOnly', 'readOnly reopen'])
    })

    it('CP5 a_large_first_diff_is_chunked_with_the_window', () => {
        const doc = makeDoc(1, 'z'.repeat(400))
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc, undefined, { ...SMALL, maxTransferBytes: 1000 })
        reply(socket(0), server)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.chunk, Kind.chunk])
        // A change during the transfer waits until the last chunk went out: it depends on the diff.
        type(doc, 'late')
        batch()
        expect(ofKind(socket(0), Kind.update)).toEqual([])

        const parts: Uint8Array[] = []
        for (let index = 0; index < ofKind(socket(0), Kind.chunk).length; index += 1) {
            const chunk = ofKind(socket(0), Kind.chunk)[index] as Frame
            const decoded = decodeChunk(chunk.payload)
            if (decoded === null) throw new Error('not a chunk')
            const { header, data } = decoded
            expect([header.inner, header.index, chunk.seq]).toEqual([Kind.update, index, 1n])
            expect(data.length).toBeLessThanOrEqual(64)
            parts.push(data)
            expect(ofKind(socket(0), Kind.chunk).length).toBeLessThanOrEqual(index + 2)
            serve(socket(0), Kind.chunkAck, 0, encodeChunkAck(header.transfer, index))
        }
        expect(parts.length).toBeGreaterThan(2)
        const whole = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0))
        parts.reduce((offset, part) => {
            whole.set(part, offset)
            return offset + part.length
        }, 0)
        Y.applyUpdate(server, whole)
        expect(text(server)).toBe('z'.repeat(400))
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe(`${'z'.repeat(400)}late`)
        expect(provider.pending).toBe(2)
    })

    it('CP5b chunks_of_the_server_are_acked_and_give_the_frame', async () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID, 's'.repeat(300))
        const { socket, provider } = open(doc, undefined, SMALL)
        // More bytes than `maxTransferBytes` (100), which limits the transfers of a client only.
        const count = serveChunks(socket(0), Kind.stateReply, 3, replyPayload(socket(0), server))
        expect(count).toBeGreaterThan(2)
        expect(ofKind(socket(0), Kind.chunkAck).map((frame) => decodeChunkAck(frame.payload))).toEqual(
            Array.from({ length: count }, (_, index) => ({ transfer: 7, index }))
        )
        expect(text(doc)).toBe('s'.repeat(300))
        expect(await settled(provider)).toBe('resolved')

        const before = Y.encodeStateVector(server)
        type(server, 'u'.repeat(200))
        serveChunks(socket(0), Kind.update, 4, Y.encodeStateAsUpdate(server, before))
        expect(text(doc)).toBe(text(server))
    })

    it('CP5c a_transfer_of_the_server_is_at_most_the_state_limit', () => {
        const { socket } = open(makeDoc(1), undefined, SMALL)
        expect(MAX_INBOUND_BYTES).toBeGreaterThan(MAX_STATE_BYTES)
        const chunk = (totalBytes: number) =>
            serve(socket(0), Kind.chunk, 1, encodeChunk({ inner: Kind.stateReply, transfer: 1, index: 0, count: 4096, totalBytes }, new Uint8Array(64)))
        chunk(MAX_STATE_BYTES)
        expect(ofKind(socket(0), Kind.chunkAck).length).toBe(1)
        chunk(MAX_INBOUND_BYTES + 1)
        expect(ofKind(socket(0), Kind.chunkAck).length).toBe(1)
        expect(reports.map((report) => report.code)).toEqual(['transfer_too_large'])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(2)
    })

    it('CP5d a_chunk_ack_over_the_rate_goes_again', () => {
        const { socket } = open(makeDoc(1), undefined, SMALL)
        const server = makeDoc(SERVER_ID, 's'.repeat(300))
        const header = { inner: Kind.stateReply, transfer: 7, index: 0, count: 8, totalBytes: 500 }
        serve(socket(0), Kind.chunk, 1, encodeChunk(header, replyPayload(socket(0), server).subarray(0, 64)))
        fail(socket(0), 0, 'rate_limited')
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(ofKind(socket(0), Kind.chunkAck).map((frame) => decodeChunkAck(frame.payload)?.index)).toEqual([0, 0])
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(1)
    })

    it('CP6 awareness_is_paced', () => {
        const doc = makeDoc(1)
        const awareness = awarenessOf(doc)
        const { socket } = open(doc, { awareness })
        /** What another client sees of this one after the awareness frames of the socket. */
        const seen = (index: number) => {
            const peer = awarenessOf(makeDoc(2))
            for (const frame of ofKind(socket(index), Kind.awareness)) {
                expect(frame.seq).toBe(0n)
                applyAwarenessUpdate(peer, frame.payload, 'test')
            }
            return peer.getStates().get(1)
        }
        reply(socket(0), makeDoc(SERVER_ID))
        expect(ofKind(socket(0), Kind.awareness).length).toBe(1)
        vi.advanceTimersByTime(AWARENESS_MS)
        awareness.setLocalState({ at: 1 })
        expect(ofKind(socket(0), Kind.awareness).length).toBe(2)
        awareness.setLocalState({ at: 2 })
        awareness.setLocalState({ at: 3 })
        vi.advanceTimersByTime(AWARENESS_MS - 1)
        expect(ofKind(socket(0), Kind.awareness).length).toBe(2)
        vi.advanceTimersByTime(1)
        expect(ofKind(socket(0), Kind.awareness).length).toBe(3)
        expect(seen(0)).toEqual({ at: 3 })
    })

    it('CP6b remote_states_end_with_the_room_and_a_rejoin_passes_the_synthetic_leave', () => {
        const doc = makeDoc(1)
        const awareness = awarenessOf(doc)
        awareness.setLocalState({ name: 'me' })
        const { socket } = open(doc, { awareness })
        reply(socket(0), makeDoc(SERVER_ID))
        const other = awarenessOf(makeDoc(2))
        other.setLocalState({ name: 'you' })
        const theirs = encodeAwarenessUpdate(other, [2])
        serve(socket(0), Kind.awareness, 0, theirs)
        expect(awareness.getStates().get(2)).toEqual({ name: 'you' })
        const peerClock = awareness.meta.get(1)?.clock ?? 0

        closed(socket(0), 'storage')
        expect([...awareness.getStates().keys()]).toEqual([1])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        reply(socket(0), makeDoc(SERVER_ID))
        // The snapshot of the room holds the same clock as before.
        serve(socket(0), Kind.awareness, 0, theirs)
        expect(awareness.getStates().get(2)).toEqual({ name: 'you' })
        // The room sent a leave with the clock plus one: the state goes again with a later clock.
        vi.advanceTimersByTime(AWARENESS_MS)
        expect(awareness.meta.get(1)?.clock).toBeGreaterThan(peerClock + 1)
        expect(ofKind(socket(0), Kind.awareness).length).toBe(2)

        socket(0).fireClose()
        expect([...awareness.getStates().keys()]).toEqual([1])
    })

    it('CP6c an_invalid_awareness_frame_is_not_a_failed_update', () => {
        const doc = makeDoc(1)
        const { socket, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'x')
        batch()
        fail(socket(0), 0, 'invalid_message')
        expect([provider.status, provider.pending]).toEqual(['synced', 1])
        vi.advanceTimersByTime(10_000)
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(1)
    })

    it('CP18 an_error_of_another_update_does_not_stop_a_chunked_transfer', () => {
        const doc = makeDoc(1)
        const { socket } = open(doc, undefined, { ...SMALL, maxUpdateBytes: 1000, maxTransferBytes: 2000 })
        reply(socket(0), makeDoc(SERVER_ID))
        // One batch: a small update (1), then one over the chunk size, which goes as chunks (2).
        type(doc, 'a')
        type(doc, 'b'.repeat(980))
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update, Kind.chunk, Kind.chunk])
        fail(socket(0), 1, 'message_too_large')
        const first = decodeChunk((ofKind(socket(0), Kind.chunk)[0] as Frame).payload)
        serve(socket(0), Kind.chunkAck, 0, encodeChunkAck(first?.header.transfer ?? 0, 0))
        expect(ofKind(socket(0), Kind.chunk).length).toBe(3)
    })

    it('CP19 the_batch_that_waited_for_a_refused_transfer_goes_out', () => {
        const doc = makeDoc(1, 'z'.repeat(400))
        const { socket, provider } = open(doc, undefined, { ...SMALL, maxTransferBytes: 1000 })
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'late')
        batch()
        expect(ofKind(socket(0), Kind.update)).toEqual([])
        fail(socket(0), 1, 'message_too_large')
        expect(ofKind(socket(0), Kind.update).map((frame) => frame.seq)).toEqual([2n])
        expect(provider.pending).toBe(2)
    })

    it('CP20 a_diff_over_the_transfer_limit_is_reported_and_the_status_is_not_synced', () => {
        const doc = makeDoc(1, 'z'.repeat(400))
        const { socket, provider } = open(doc, undefined, SMALL)
        reply(socket(0), makeDoc(SERVER_ID))
        expect(reports.map((report) => report.code)).toEqual(['transfer_too_large'])
        expect([provider.status, provider.reason, provider.pending]).toEqual(['readOnly', 'too_large', 1])
        // A later update depends on the refused content: it stays here.
        type(doc, 'more')
        batch()
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
        expect(provider.pending).toBe(2)
    })

    it('CP21 the_updates_that_never_went_out_stay_bounded_with_no_store', () => {
        const doc = makeDoc(1)
        const { socket, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        socket(0).fireClose()
        vi.mocked(Y.mergeUpdates).mockClear()
        for (let turn = 0; turn < 200; turn += 1) {
            type(doc, 'a')
            batch()
        }
        const inputs = vi.mocked(Y.mergeUpdates).mock.calls.map(([updates]) => updates.length)
        expect(provider.pending).toBe(200)
        expect(Math.max(...inputs)).toBeGreaterThan(1)
        expect(Math.max(...inputs)).toBeLessThanOrEqual(65)
    })

    it('CP7 a_client_id_in_the_server_range_is_refused', () => {
        const { connection, socket } = connectFake()
        expect(() => openDocument(connection, DOC, makeDoc(2 ** 32))).toThrow(expect.objectContaining({ code: 'invalid_client_id' }))
        expect(socket(0).sentBinary).toEqual([])
        openDocument(connection, DOC, makeDoc(2 ** 32 - 1))
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
    })

    const DOC2 = '01J00000000000000000000D02'
    const sentOf = (socket: FakeSocket) => frames(socket).map((frame) => [frame.documentId, frame.kind])
    const recovered = async (connection: Connection) =>
        (await connection.yjs.recoverable()).map((each) => {
            const whole = new Y.Doc()
            Y.applyUpdate(whole, each.state)
            return [each.id, each.kind, text(whole)]
        })

    /** A document with one update that the server refused for good. */
    function refusedDocument(limits: object = LIMITS) {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const fake = open(doc, undefined, limits)
        reply(fake.socket(0), server)
        type(doc, 'a')
        batch()
        fail(fake.socket(0), 1, 'invalid_update')
        return { ...fake, doc, server }
    }

    it('CP8 an_invalid_update_is_refused_for_good', async () => {
        const { connection, socket, reconnect, provider, statuses, doc, server } = refusedDocument()
        openDocument(connection, DOC2, makeDoc(2))
        expect([provider.status, statuses.at(-1)]).toEqual(['refused', 'refused'])
        const before = [
            [DOC, Kind.stateRequest],
            [DOC, Kind.update],
            [DOC, Kind.close],
            [DOC2, Kind.stateRequest],
        ]
        expect(sentOf(socket(0))).toEqual(before)
        // The mark is written at the refusal, with no later edit.
        expect(await recovered(connection)).toEqual([[DOC, 'refused', 'a']])
        type(doc, 'b')
        batch()
        vi.advanceTimersByTime(10_000)
        expect(sentOf(socket(0))).toEqual(before)
        reconnect(1)
        expect(sentOf(socket(1))).toEqual([[DOC2, Kind.stateRequest]])
        expect(provider.status).toBe('refused')
        expect(await recovered(connection)).toEqual([[DOC, 'refused', 'ab']])

        provider.close()
        const local = makeDoc(3)
        const again = openDocument(connection, DOC, local)
        await vi.advanceTimersByTimeAsync(0)
        expect([again.status, text(local)]).toEqual(['refused', 'ab'])
        expect(sentOf(socket(1))).toEqual([[DOC2, Kind.stateRequest]])

        again.close()
        await connection.yjs.discard(DOC)
        expect(await recovered(connection)).toEqual([])
        openDocument(connection, DOC, makeDoc(4))
        const request = last(socket(1), Kind.stateRequest)
        expect([request.documentId, request.payload]).toEqual([DOC, Y.encodeStateVector(new Y.Doc())])
        expect(text(server)).toBe('')
    })

    it('CP8t a_rate_limited_update_does_not_mark_the_document', async () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { connection, socket, provider } = open(doc)
        reply(socket(0), server)
        type(doc, 'a')
        batch()
        fail(socket(0), 1, 'rate_limited')
        vi.advanceTimersByTime(RATE_RETRY_MS)
        reply(socket(0), server)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update, Kind.stateRequest, Kind.update])
        expect([provider.status, await recovered(connection)]).toEqual(['synced', []])
    })

    it.each(['protected_key', 'document_too_large'])('CP8f a_%s_refusal_is_for_good', async (code) => {
        const doc = makeDoc(1)
        const { connection, socket, reconnect, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'a')
        batch()
        fail(socket(0), 1, code)
        expect(provider.status).toBe('refused')
        reconnect(1)
        expect([kinds(socket(1)), provider.status]).toEqual([[], 'refused'])
        expect(await recovered(connection)).toEqual([[DOC, 'refused', 'a']])
    })

    it.each(['read_only', 'not_allowed'])('CP8m an_invalid_update_after_a_%s_refusal_does_not_mark', async (code) => {
        const doc = makeDoc(1)
        const { connection, socket, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'a')
        batch()
        type(doc, 'b')
        batch()
        fail(socket(0), 1, code)
        // The second update lacks the content of the first one: its refusal says nothing about the document.
        fail(socket(0), 2, 'invalid_update')
        expect([provider.status === 'refused', await recovered(connection)]).toEqual([false, []])
    })

    it('CP9r an_open_with_a_doc_that_holds_refused_state_is_refused_after_discard', async () => {
        const { connection, socket, provider, doc } = refusedDocument()
        provider.close()
        const count = () => socket(0).sentBinary.length
        const sent = count()
        const before = openDocument(connection, DOC, doc)
        await vi.advanceTimersByTimeAsync(0)
        expect([before.status, count()]).toEqual(['refused', sent])
        before.close()

        await connection.yjs.discard(DOC)
        expect(() => openDocument(connection, DOC, doc)).toThrow(expect.objectContaining({ code: 'refused_state' }))
        expect(count()).toBe(sent)

        openDocument(connection, DOC, makeDoc(5)).close()
        const request = ofKind(socket(0), Kind.stateRequest).at(-1) as Frame
        expect(request.payload).toEqual(Y.encodeStateVector(new Y.Doc()))

        // As after a reload of the page: the set of the docs is empty.
        const reloaded = connectFake()
        openDocument(reloaded.connection, DOC, doc)
        expect(kinds(reloaded.socket(0))).toEqual([Kind.stateRequest])
    })

    it('CP23 a_ready_of_another_user_drops_the_local_documents', async () => {
        const { connection, socket, reconnect } = refusedDocument()
        reconnect(1, { id: 'bob', role: 'member' })
        expect(await recovered(connection)).toEqual([])
        // One connection has one user: it stopped with `other_user`, so no document of either user opens on it, and no
        // frame goes on the socket of the new user.
        const local = makeDoc(6)
        expect(() => openDocument(connection, DOC, local)).toThrow(expect.objectContaining({ code: 'other_user' }))
        await vi.advanceTimersByTimeAsync(0)
        expect([sentOf(socket(1)), text(local)]).toEqual([[], ''])
    })

    it('CP23t a_ready_of_the_same_user_keeps_the_local_documents', async () => {
        const { connection, socket, reconnect, provider } = refusedDocument()
        reconnect(1)
        provider.close()
        expect(await recovered(connection)).toEqual([[DOC, 'refused', 'a']])
        const again = openDocument(connection, DOC, makeDoc(6))
        await vi.advanceTimersByTimeAsync(0)
        expect([again.status, sentOf(socket(1))]).toEqual(['refused', []])
    })

    it('CP24 a_doc_of_an_earlier_refusal_is_refused_after_a_later_one', async () => {
        const { connection, socket, provider, doc } = refusedDocument()
        provider.close()
        await connection.yjs.discard(DOC)
        const second = makeDoc(8)
        const next = openDocument(connection, DOC, second)
        reply(socket(0), makeDoc(SERVER_ID))
        type(second, 'c')
        batch()
        fail(socket(0), 1, 'invalid_update')
        next.close()
        expect(() => openDocument(connection, DOC, doc)).toThrow(expect.objectContaining({ code: 'refused_state' }))
        const again = openDocument(connection, DOC, second)
        await vi.advanceTimersByTimeAsync(0)
        expect([again.status, await recovered(connection)]).toEqual(['refused', [[DOC, 'refused', 'c']]])
    })

    it('CP25 synced_of_a_refused_document_rejects_with_refused', async () => {
        const { connection, provider } = refusedDocument()
        // It resolved at the first reply, before the refusal.
        expect(await settled(provider)).toBe('resolved')
        provider.close()
        expect(await settled(openDocument(connection, DOC, makeDoc(6)))).toBe('refused')
    })

    it('CP26 a_discard_before_the_refusal_does_not_drop_the_refused_edits', async () => {
        const doc = makeDoc(1)
        const { connection, socket } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        await connection.yjs.discard(DOC)
        type(doc, 'a')
        batch()
        fail(socket(0), 1, 'invalid_update')
        expect(await recovered(connection)).toEqual([[DOC, 'refused', 'a']])
    })

    it('CP27 a_first_open_after_the_socket_closed_does_not_join_as_another_user', async () => {
        const { connection, socket, reconnect } = connectFake()
        socket(0).fireClose()
        const provider = openDocument(connection, DOC, makeDoc(1))
        const closes: string[] = []
        provider.on('closed', (error) => closes.push(error.code))
        reconnect(1, { id: 'bob', role: 'member' })
        expect([closes, sentOf(socket(1))]).toEqual([['other_user'], []])
    })

    it('CP9d a_discard_of_an_open_refused_document_is_not_undone_by_a_later_save', async () => {
        const { connection, provider, doc } = refusedDocument()
        await connection.yjs.discard(DOC)
        type(doc, 'b')
        batch()
        vi.advanceTimersByTime(10_000)
        provider.close()
        expect(await recovered(connection)).toEqual([])
    })

    it('CP22 the_batch_is_pending_and_folds_while_a_chunked_transfer_goes_out', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        // The first update is over the chunk size; the merged later ones are not.
        const { socket, provider } = open(doc, undefined, { ...LIMITS, chunkBytes: 8000, chunkWindow: 1, maxTransferBytes: 100_000 })
        reply(socket(0), server)
        type(doc, 'z'.repeat(20_000))
        batch()
        expect([ofKind(socket(0), Kind.chunk).length, provider.pending]).toEqual([1, 1])
        type(doc, 'a')
        expect(provider.pending).toBe(2)
        batch()
        vi.mocked(Y.mergeUpdates).mockClear()
        for (let turn = 0; turn < 200; turn += 1) {
            type(doc, 'a')
            batch()
        }
        expect(provider.pending).toBe(2)
        const parts: Uint8Array[] = []
        for (let index = 0; ; index += 1) {
            const chunk = decodeChunk((ofKind(socket(0), Kind.chunk)[index] as Frame).payload)
            if (chunk === null) throw new Error('a chunk that does not decode')
            parts.push(chunk.data)
            serve(socket(0), Kind.chunkAck, 0, encodeChunkAck(chunk.header.transfer, chunk.header.index))
            if (index === chunk.header.count - 1) break
        }
        const inputs = vi.mocked(Y.mergeUpdates).mock.calls.map(([updates]) => updates.length)
        expect(Math.max(...inputs)).toBeLessThanOrEqual(2)
        Y.applyUpdate(server, new Uint8Array(parts.flatMap((part) => [...part])))
        expect(ofKind(socket(0), Kind.update).length).toBe(1)
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe(text(doc))
    })

    it.each(['rate_limited', 'server_busy', 'transfer_order', 'storage'])('CP8 a_refusal_with_%s_sends_the_diff_again_later', (code) => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc)
        reply(socket(0), server)
        type(doc, 'a')
        batch()
        fail(socket(0), 1, code)
        // Nothing goes out before the diff, and the later refusals of the frames on the way are nothing.
        type(doc, 'b')
        batch()
        fail(socket(0), 1, 'invalid_update')
        vi.advanceTimersByTime(RATE_RETRY_MS - UPDATE_BATCH_MS - 1)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update])
        vi.advanceTimersByTime(1)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update, Kind.stateRequest])
        reply(socket(0), server)
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect([text(server), provider.pending]).toEqual(['ab', 1])
        expect(reports).toEqual([])
    })

    it('CP8b a_state_request_over_the_rate_goes_again', () => {
        const { socket } = open(makeDoc(1))
        fail(socket(0), 0, 'rate_limited')
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
    })

    it('CP8c a_refused_update_is_kept_and_not_sent_again', () => {
        const doc = makeDoc(1)
        const { socket, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'a')
        batch()
        fail(socket(0), 1, 'not_allowed')
        vi.advanceTimersByTime(10_000)
        expect([kinds(socket(0)), provider.pending]).toEqual([[Kind.stateRequest, Kind.update], 1])
        expect(reports.map((report) => report.code)).toEqual(['not_allowed'])
    })

    it.each([
        ['bad state vector', new Uint8Array([0xff]), new Uint8Array([0, 0])],
        ['diff of 0 bytes', new Uint8Array([0]), new Uint8Array([])],
    ])('CP11 a_reply_with_a_%s_is_asked_again_and_keeps_the_updates', (_what, stateVector, diff) => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc)
        type(doc, 'a')
        batch()
        expect(provider.pending).toBe(1)
        serve(socket(0), Kind.stateReply, 1, encodeStateReply({ readOnly: false, stateVector, diff }))
        expect([provider.status, provider.pending]).toEqual(['loading', 1])
        expect(reports.map((report) => report.code)).toEqual(['invalid_update'])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(2)
        reply(socket(0), server)
        Y.applyUpdate(server, last(socket(0), Kind.update).payload)
        expect(text(server)).toBe('a')
    })

    it('CP12 the_chunks_of_a_dropped_transfer_are_nothing', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket } = open(doc, undefined, { ...SMALL, maxTransferBytes: 1000 })
        reply(socket(0), server)
        const header = { inner: Kind.update, transfer: 7, index: 0, count: 3, totalBytes: 150 }
        serve(socket(0), Kind.chunk, 2, encodeChunk(header, new Uint8Array(64)))
        // A change over `maxUpdateBytes` asks for the state again while the transfer is on the way.
        type(doc, 'z'.repeat(100))
        batch()
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(2)
        serve(socket(0), Kind.chunk, 2, encodeChunk({ ...header, index: 1 }, new Uint8Array(64)))
        // A new transfer is on the way: the old chunk is still nothing.
        serve(socket(0), Kind.chunk, 3, encodeChunk({ ...header, transfer: 8 }, new Uint8Array(64)))
        serve(socket(0), Kind.chunk, 2, encodeChunk({ ...header, index: 2 }, new Uint8Array(22)))
        serve(socket(0), Kind.chunk, 3, encodeChunk({ ...header, transfer: 8, index: 1 }, new Uint8Array(64)))
        vi.advanceTimersByTime(10_000)
        expect(ofKind(socket(0), Kind.stateRequest).length).toBe(2)
        expect(ofKind(socket(0), Kind.chunkAck).map((frame) => decodeChunkAck(frame.payload))).toEqual([
            { transfer: 7, index: 0 },
            { transfer: 8, index: 0 },
            { transfer: 8, index: 1 },
        ])
    })

    it('CP13 a_diff_over_the_transfer_limit_is_reported_and_not_sent', () => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID)
        const { socket, provider } = open(doc, undefined, SMALL)
        reply(socket(0), server)
        type(doc, 'z'.repeat(400))
        batch()
        reply(socket(0), server)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
        expect(reports.map((report) => report.code)).toEqual(['transfer_too_large'])
        expect(provider.pending).toBe(1)
        vi.advanceTimersByTime(10_000)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
    })

    it('CP13b a_refused_chunked_update_does_not_block_the_later_ones', () => {
        const doc = makeDoc(1)
        const { socket } = open(doc, undefined, { ...SMALL, maxTransferBytes: 1000, chunkWindow: 1 })
        type(doc, 'z'.repeat(400))
        batch()
        reply(socket(0), makeDoc(SERVER_ID))
        expect(ofKind(socket(0), Kind.chunk).length).toBe(1)
        fail(socket(0), Number(last(socket(0), Kind.chunk).seq), 'message_too_large')
        type(doc, 'x')
        batch()
        expect(ofKind(socket(0), Kind.update).length).toBe(1)
    })

    it('CP14 a_refused_read_only_ends_a_waiting_retry', () => {
        const doc = makeDoc(1)
        const { socket, provider } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'a')
        batch()
        fail(socket(0), 1, 'server_busy')
        fail(socket(0), 0, 'refused_read_only')
        vi.advanceTimersByTime(10_000)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.update])
        expect([provider.status, provider.reason]).toEqual(['readOnly', 'reopen'])
    })

    it('CP15 a_server_update_that_does_not_apply_asks_for_the_state_again', () => {
        const { socket } = open(makeDoc(1))
        reply(socket(0), makeDoc(SERVER_ID), false, 4)
        serve(socket(0), Kind.update, 5, new Uint8Array([0xff]))
        expect(reports.map((report) => report.code)).toEqual(['invalid_update'])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(ofKind(socket(0), Kind.stateRequest).map((frame) => frame.seq)).toEqual([0n, 4n])
    })

    it.each([
        [16_384, 8192, MAX_STATE_BYTES, 1],
        [16_384, 8193, MAX_STATE_BYTES, 0],
        [64, 2, 65, 1],
        [64, 64, 64, 0],
        [1, 65, 64, 0],
    ])('CP16 with_chunks_of_%s_bytes_%s_chunks_for_%s_bytes_take_%s_ack', (chunkBytes, count, totalBytes, acks) => {
        const { socket } = open(makeDoc(1), undefined, { ...SMALL, chunkBytes })
        serve(socket(0), Kind.chunk, 1, encodeChunk({ inner: Kind.stateReply, transfer: 1, index: 0, count, totalBytes }, new Uint8Array(1)))
        expect(ofKind(socket(0), Kind.chunkAck).length).toBe(acks)
        expect(reports.map((report) => report.code)).toEqual(acks === 0 ? ['transfer_too_large'] : [])
    })

    it('CP17 the_chunks_of_all_documents_keep_to_the_rate', () => {
        const limits = { ...SMALL, maxTransferBytes: 1000, chunkWindow: 80, yjsRateBurst: 4, yjsRatePerSecond: 10 }
        const doc = makeDoc(1)
        const { connection, socket } = open(doc, undefined, limits)
        // A second document takes a token of the one bucket of the connection.
        openDocument(connection, '01J00000000000000000000D02', makeDoc(2))
        type(doc, 'z'.repeat(400))
        batch()
        reply(socket(0), makeDoc(SERVER_ID))
        const chunks = () => ofKind(socket(0), Kind.chunk).length
        // 4 of the burst, less 2 `state_request`s, and 0.3 of the 30 ms of the batch: two chunks at once.
        expect(chunks()).toBe(2)
        vi.advanceTimersByTime(69)
        expect(chunks()).toBe(2)
        vi.advanceTimersByTime(1)
        expect(chunks()).toBe(3)
        vi.advanceTimersByTime(100)
        expect(chunks()).toBe(4)
        vi.advanceTimersByTime(2_000)
        const header = decodeChunk(last(socket(0), Kind.chunk).payload)?.header
        expect(chunks()).toBe(header?.count)
    })

    it.each(['storage', 'server_busy', 'hook_timeout', 'server_error', 'read_only'])('CP9 a_closed_%s_reopens_the_document', async (code) => {
        const doc = makeDoc(1)
        const server = makeDoc(SERVER_ID, 'v1')
        const { socket, provider, closes } = open(doc)
        reply(socket(0), server)
        closed(socket(0), code)
        expect([provider.status, closes]).toEqual(['loading', []])
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
        type(server, ' v2')
        reply(socket(0), server)
        expect([text(doc), provider.status]).toEqual(['v1 v2', 'synced'])
    })

    it('CP9b another_closed_code_ends_the_provider', async () => {
        const { connection, socket, provider, closes } = open(makeDoc(1))
        closed(socket(0), 'not_allowed')
        expect([provider.status, closes]).toEqual(['closed', ['not_allowed']])
        expect(await settled(provider)).toBe('not_allowed')
        vi.advanceTimersByTime(10_000)
        expect(kinds(socket(0))).toEqual([Kind.stateRequest])
        openDocument(connection, DOC, makeDoc(2))
        expect(kinds(socket(0))).toEqual([Kind.stateRequest, Kind.stateRequest])
    })

    it('CP10 the_end_of_the_connection_ends_the_provider', async () => {
        const { connection, provider, closes } = open(makeDoc(1))
        connection.close()
        expect([provider.status, closes]).toEqual(['closed', ['closed']])
        expect(await settled(provider)).toBe('closed')
        expect(() => openDocument(connection, DOC, makeDoc(2))).toThrow(expect.objectContaining({ code: 'offline' }))
    })

    it('CP10b a_ready_of_another_user_ends_the_provider', () => {
        const doc = makeDoc(1)
        const { socket, provider, closes, reconnect } = open(doc)
        reply(socket(0), makeDoc(SERVER_ID))
        type(doc, 'mine')
        reconnect(1, { id: '01JEXAMPLE0000000000000002', role: 'member' })
        expect([provider.status, closes]).toEqual(['closed', ['other_user']])
        expect(socket(1).sentBinary).toEqual([])
    })
})
