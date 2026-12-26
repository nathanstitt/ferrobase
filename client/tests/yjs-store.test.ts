// The local Yjs store, offline creation and recoverable work (plan 2d-3 Task 19; 2d spec section 13). The connections
// have a queue (memory, or SQL on Node's SQLite) on fake sockets; the test plays the server. No test sleeps: a wait is
// on a frame or on a change of a doc, and `recoverable()` runs after each write of the store that came before it.

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createElement, type ReactElement } from 'react'
import { renderToString } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as Y from 'yjs'
import type { Connection, FerrobaseError, WriteOp } from '../src/index.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { QueueStorage } from '../src/queue-storage.ts'
import { createFerrobaseContext, FerrobaseProvider } from '../src/react.ts'
import { type OpSqliteOpen, sqliteQueue, sqlQueue } from '../src/sqlite-queue.ts'
import type { SqlDatabase } from '../src/sql-storage.ts'
import { openDocument, SAVE_MS, UPDATE_BATCH_MS } from '../src/yjs/index.ts'
import { followDocument, type YjsDocumentState, useYjsDocument } from '../src/yjs/react.ts'
import { decodeFrame, encodeError, encodeFrame, encodeStateReply, type Frame, type FrameKind, Kind } from '../src/yjs/wire.ts'
import type { FakeSocket } from './fake-socket.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'
import { closeConnections, isWrite, online, opened } from './queue-kit.ts'
import { STORE_CONTRACT, textOf } from './yjs-store-contract.ts'

// A pass-through, so that a test can read how much each merge of the client takes.
vi.mock('yjs', async (importOriginal) => {
    const actual = await importOriginal<typeof Y>()
    return { ...actual, mergeUpdates: vi.fn(actual.mergeUpdates) }
})

const DOC = '01J00000000000000000000D01'
const DOC2 = '01J00000000000000000000D02'
const ROW = '01J00000000000000000000R01'
const insert: WriteOp[] = [{ op: 'insert', collection: 'notes/docs', row: { id: ROW, body: DOC } }]

const directories: string[] = []

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
    for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

function sqlStorage(): QueueStorage {
    const directory = mkdtempSync(join(tmpdir(), 'ferrobase-yjs-'))
    directories.push(directory)
    return sqlQueue(nodeSqliteDriver(directory))
}

const STORAGES: [string, () => QueueStorage][] = [
    ['memory', memoryQueue],
    ['SQL', sqlStorage],
]

let servers = 0

describe.each(STORAGES)('the Yjs store contract, %s', (_name, make) => {
    beforeEach(() => {
        vi.useRealTimers()
    })

    for (const contractCase of STORE_CONTRACT) {
        it(contractCase.name, async () => {
            const storage = make()
            await contractCase.run({ storage: () => storage, server: () => `https://yjs-${++servers}.test` })
        })
    }
})

function makeDoc(clientID: number, content = ''): Y.Doc {
    const doc = new Y.Doc()
    doc.clientID = clientID
    if (content !== '') doc.getText('t').insert(0, content)
    return doc
}

const text = (doc: Y.Doc) => doc.getText('t').toString()
const type = (doc: Y.Doc, content: string) => doc.getText('t').insert(doc.getText('t').length, content)

/** Resolves when the text of `doc` is `wanted`, at the update that makes it so. */
function untilText(doc: Y.Doc, wanted: string): Promise<void> {
    if (text(doc) === wanted) return Promise.resolve()
    return new Promise((resolve) => {
        const check = () => {
            if (text(doc) !== wanted) return
            doc.off('update', check)
            resolve()
        }
        doc.on('update', check)
    })
}

const framesOf = (socket: FakeSocket, kind: FrameKind): Frame[] =>
    socket.sentBinary.flatMap((bytes) => {
        const frame = decodeFrame(bytes)
        return frame !== null && frame.kind === kind ? [frame] : []
    })

/** The `count`-th frame of `kind` of the socket, when the client sends it. */
async function sent(socket: FakeSocket, kind: FrameKind, count = 1): Promise<Frame> {
    let seen = 0
    const match = (bytes: Uint8Array) => decodeFrame(bytes)?.kind === kind
    let from = 0
    for (;;) {
        const bytes = await socket.sentBinaryFrame(match, from)
        seen += 1
        if (seen === count) return decodeFrame(bytes) as Frame
        from = socket.sentBinary.findIndex((each, index) => index >= from && match(each)) + 1
    }
}

function serve(socket: FakeSocket, kind: FrameKind, seq: number, payload: Uint8Array, documentId = DOC): void {
    socket.receiveBinary(encodeFrame({ kind, documentId, seq: BigInt(seq), payload }))
}

/** The `state_reply` of `server` to the last `state_request` of the socket. */
function reply(socket: FakeSocket, server: Y.Doc): void {
    const request = framesOf(socket, Kind.stateRequest).at(-1) as Frame
    const payload = encodeStateReply({ readOnly: false, stateVector: Y.encodeStateVector(server), diff: Y.encodeStateAsUpdate(server, request.payload) })
    serve(socket, Kind.stateReply, 1, payload)
}

function closed(socket: FakeSocket, code: string, documentId = DOC): void {
    serve(socket, Kind.close, 0, encodeError(code, `closed for ${code}`), documentId)
}

function writeApplied(socket: FakeSocket, frame: Record<string, unknown>): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
}

const listed = async (connection: Connection) => (await connection.yjs.recoverable()).map((each) => [each.id, each.kind, textOf(each.state)])

function closesOf(provider: ReturnType<typeof openDocument>): string[] {
    const codes: string[] = []
    provider.on('closed', (error: FerrobaseError) => codes.push(error.code))
    return codes
}

describe.each(STORAGES)('the Yjs provider with a %s queue', (_name, make) => {
    it('CS1 a_document_loads_offline', async () => {
        const storage = make()
        const server = makeDoc(100, 'hello')
        const first = opened(storage)
        const socket = online(first.sockets[0])
        const doc = makeDoc(1)
        openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        reply(socket, server)
        socket.fireClose()
        type(doc, ' offline')
        first.connection.close()

        const second = opened(storage)
        const again = makeDoc(2)
        const provider = openDocument(second.connection, DOC, again)
        await untilText(again, 'hello offline')
        const next = online(second.sockets[0])
        await sent(next, Kind.stateRequest)
        reply(next, server)
        Y.applyUpdate(server, (await sent(next, Kind.update)).payload)
        expect([text(server), provider.pending]).toEqual(['hello offline', 1])
    })

    it('CS2 sign_out_deletes_the_documents', async () => {
        const storage = make()
        const first = opened(storage)
        const socket = online(first.sockets[0])
        const doc = makeDoc(1)
        openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100))
        type(doc, 'mine')
        const gone = makeDoc(3)
        openDocument(first.connection, DOC2, gone)
        await sent(socket, Kind.stateRequest, 2)
        type(gone, 'lost')
        closed(socket, 'unknown_document', DOC2)
        // The store holds something that the sign-out can delete.
        expect(await listed(first.connection)).toEqual([[DOC2, 'gone', 'lost']])
        await vi.advanceTimersByTimeAsync(1000)
        // A change with no save yet: the sign-out must not leave it either.
        type(doc, ' too')
        await first.connection.signOut()

        const second = opened(storage)
        const again = makeDoc(2)
        openDocument(second.connection, DOC, again)
        const next = online(second.sockets[0])
        await sent(next, Kind.stateRequest)
        expect([text(again), await listed(second.connection)]).toEqual(['', []])
    })

    it('CS3 a_gone_document_is_recoverable', async () => {
        const storage = make()
        const first = opened(storage)
        const socket = online(first.sockets[0])
        const doc = makeDoc(1)
        const provider = openDocument(first.connection, DOC, doc)
        const closes = closesOf(provider)
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100, 'base'))
        type(doc, ' work')
        closed(socket, 'unknown_document')
        expect([provider.status, closes]).toEqual(['closed', ['unknown_document']])
        expect(await listed(first.connection)).toEqual([[DOC, 'gone', 'base work']])
        first.connection.close()

        // After a restart the entry is there, and an open shows it; the server still has no such document.
        const second = opened(storage)
        expect(await listed(second.connection)).toEqual([[DOC, 'gone', 'base work']])
        const again = makeDoc(2)
        openDocument(second.connection, DOC, again)
        const next = online(second.sockets[0])
        await sent(next, Kind.stateRequest)
        expect(text(again)).toBe('base work')
        closed(next, 'unknown_document')
        expect(await listed(second.connection)).toEqual([[DOC, 'gone', 'base work']])
        await second.connection.yjs.discard(DOC)
        expect(await listed(second.connection)).toEqual([])
    })

    it('CS3b other_closes_and_an_empty_document_leave_no_recoverable_entry', async () => {
        const first = opened(make())
        const socket = online(first.sockets[0])
        openDocument(first.connection, DOC, makeDoc(1))
        await sent(socket, Kind.stateRequest)
        closed(socket, 'unknown_document')
        expect(await listed(first.connection)).toEqual([])
        const doc = makeDoc(2)
        openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest, 2)
        reply(socket, makeDoc(100, 'base'))
        closed(socket, 'not_allowed')
        expect(await listed(first.connection)).toEqual([])
    })

    it('CS4 offline_creation_waits_for_the_insert', async () => {
        const first = opened(make())
        const socket = online(first.sockets[0])
        const written = first.connection.write(insert)
        written.catch(() => {})
        const doc = makeDoc(1)
        const provider = openDocument(first.connection, DOC, doc)
        const closes = closesOf(provider)
        await sent(socket, Kind.stateRequest)
        type(doc, 'new')
        const write = await socket.sentFrame(isWrite)
        closed(socket, 'unknown_document')
        // Longer than each retry wait of these refusals would be at first; shorter than the keepalive of the socket.
        await vi.advanceTimersByTimeAsync(10_000)
        expect([provider.status, closes, framesOf(socket, Kind.stateRequest).length]).toEqual(['loading', [], 1])
        expect(await listed(first.connection)).toEqual([])

        writeApplied(socket, write)
        await sent(socket, Kind.stateRequest, 2)
        const server = makeDoc(100)
        reply(socket, server)
        Y.applyUpdate(server, (await sent(socket, Kind.update)).payload)
        expect([text(server), provider.status]).toEqual(['new', 'synced'])
    })

    it('CS4b an_insert_that_waits_over_a_restart_is_waited_for', async () => {
        const storage = make()
        const first = opened(storage)
        const stored = first.link.write(insert)
        await stored.stored
        const doc = makeDoc(1)
        openDocument(first.connection, DOC, doc)
        type(doc, 'draft')
        first.connection.close()

        const second = opened(storage)
        const again = makeDoc(2)
        const provider = openDocument(second.connection, DOC, again)
        await untilText(again, 'draft')
        const socket = online(second.sockets[0])
        await sent(socket, Kind.stateRequest)
        const write = await socket.sentFrame(isWrite)
        closed(socket, 'unknown_document')
        expect(provider.status).toBe('loading')
        writeApplied(socket, write)
        await sent(socket, Kind.stateRequest, 2)
        const server = makeDoc(100)
        reply(socket, server)
        Y.applyUpdate(server, (await sent(socket, Kind.update)).payload)
        expect(text(server)).toBe('draft')
    })

    it('CS4c an_answer_of_the_insert_before_the_refusal_asks_again', async () => {
        const first = opened(make())
        const socket = online(first.sockets[0])
        first.connection.write(insert).catch(() => {})
        const doc = makeDoc(1)
        const provider = openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        type(doc, 'new')
        writeApplied(socket, await socket.sentFrame(isWrite))
        closed(socket, 'unknown_document')
        await sent(socket, Kind.stateRequest, 2)
        // Unknown after its insert was applied: the content is kept.
        closed(socket, 'unknown_document')
        expect(provider.status).toBe('closed')
        expect(await listed(first.connection)).toEqual([[DOC, 'gone', 'new']])
    })

    it('CS4d a_failed_store_of_the_insert_asks_again_at_once', async () => {
        const first = opened(make())
        const socket = online(first.sockets[0])
        openDocument(first.connection, DOC, makeDoc(1))
        await sent(socket, Kind.stateRequest)
        first.faults.held.add('add')
        first.faults.failing.add('add')
        first.connection.write(insert).catch(() => {})
        closed(socket, 'unknown_document')
        await first.faults.untilHeld('add')
        first.faults.release()
        // No other frame of the server comes before this.
        await sent(socket, Kind.stateRequest, 2)
    })

    it('CS6 a_refused_document_stays_refused_after_a_restart', async () => {
        const storage = make()
        const first = opened(storage)
        const socket = online(first.sockets[0])
        const doc = makeDoc(1)
        openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100))
        type(doc, 'bad')
        await vi.advanceTimersByTimeAsync(UPDATE_BATCH_MS)
        const update = await sent(socket, Kind.update)
        serve(socket, Kind.error, Number(update.seq), encodeError('invalid_update', 'refused'))
        // No save of a later edit: the refusal alone writes the mark.
        expect(await listed(first.connection)).toEqual([[DOC, 'refused', 'bad']])
        first.connection.close()

        const second = opened(storage)
        const next = online(second.sockets[0])
        const again = makeDoc(2)
        const provider = openDocument(second.connection, DOC, again)
        await untilText(again, 'bad')
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        expect([provider.status, next.sentBinary.length]).toEqual(['refused', 0])
        type(again, ' more')
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        expect(await listed(second.connection)).toEqual([[DOC, 'refused', 'bad more']])
        provider.close()
    })

    /** A connection of `storage` with a refused document open: the entry holds `bad`. */
    async function refused(storage: QueueStorage) {
        const tab = opened(storage)
        const socket = online(tab.sockets[0])
        const doc = makeDoc(1)
        const provider = openDocument(tab.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100))
        type(doc, 'bad')
        await vi.advanceTimersByTimeAsync(UPDATE_BATCH_MS)
        const update = await sent(socket, Kind.update)
        serve(socket, Kind.error, Number(update.seq), encodeError('invalid_update', 'refused'))
        expect(await listed(tab.connection)).toEqual([[DOC, 'refused', 'bad']])
        return { ...tab, socket, doc, provider }
    }

    it('CS7 a_discard_while_the_entry_loads_is_not_undone', async () => {
        const storage = make()
        const first = await refused(storage)
        first.connection.close()

        const second = opened(storage)
        const next = online(second.sockets[0])
        const doc = makeDoc(3)
        const racing = openDocument(second.connection, DOC, doc)
        await second.connection.yjs.discard(DOC)
        await sent(next, Kind.stateRequest)
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        expect([racing.status, text(doc), await listed(second.connection)]).toEqual(['loading', '', []])
        racing.close()
        // The doc holds no refused state, so it opens again.
        expect(openDocument(second.connection, DOC, doc).status).not.toBe('refused')
    })

    it('CS8 a_discard_in_another_tab_is_not_undone', async () => {
        const storage = make()
        const first = await refused(storage)
        const second = opened(storage)
        await second.connection.yjs.discard(DOC)
        type(first.doc, ' more')
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        expect([await listed(first.connection), await listed(second.connection)]).toEqual([[], []])
        first.provider.close()
        expect(() => openDocument(first.connection, DOC, first.doc)).toThrow(expect.objectContaining({ code: 'refused_state' }))
    })

    it('CS9 a_live_entry_of_another_tab_after_its_discard_stays_live', async () => {
        const storage = make()
        const first = await refused(storage)
        const second = opened(storage)
        await second.connection.yjs.discard(DOC)
        const doc = makeDoc(3)
        const live = openDocument(second.connection, DOC, doc)
        type(doc, 'good')
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        live.close()
        type(first.doc, ' more')
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        expect([await listed(first.connection), await listed(second.connection)]).toEqual([[], []])
        const again = makeDoc(4)
        const reopened = openDocument(second.connection, DOC, again)
        await untilText(again, 'good')
        expect(reopened.status).not.toBe('refused')
    })

    it('CS5 long_offline_typing_stays_bounded', async () => {
        const first = opened(make())
        const socket = online(first.sockets[0])
        const doc = makeDoc(1)
        const provider = openDocument(first.connection, DOC, doc)
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100))
        socket.fireClose()
        vi.mocked(Y.mergeUpdates).mockClear()
        for (let batch = 0; batch < 200; batch += 1) {
            type(doc, 'a')
            await vi.advanceTimersByTimeAsync(UPDATE_BATCH_MS)
        }
        await vi.advanceTimersByTimeAsync(SAVE_MS)
        await first.connection.yjs.recoverable()
        const inputs = vi.mocked(Y.mergeUpdates).mock.calls.map(([updates]) => updates.length)
        expect(provider.pending).toBe(200)
        // One entry for what was merged before, and the batches since the save before.
        expect(Math.max(...inputs)).toBeLessThanOrEqual(10)
        expect(inputs.reduce((sum, each) => sum + each, 0)).toBeLessThan(1000)
    })
})

/** The `open` of op-sqlite on Node's SQLite: it gives a BLOB as an `ArrayBuffer`. */
function fakeOpSqlite(): OpSqliteOpen {
    const directory = mkdtempSync(join(tmpdir(), 'ferrobase-op-'))
    directories.push(directory)
    const driver = nodeSqliteDriver(directory)
    type Result = Awaited<ReturnType<SqlDatabase['run']>>
    const asOp = ({ rows, insertId }: Result) => ({
        rows: rows.map((row) => Object.fromEntries(Object.entries(row).map(([name, value]) => [name, value instanceof Uint8Array ? new Uint8Array(value).buffer : value]))),
        insertId: insertId ?? undefined,
    })
    return ({ name }) => {
        const opened = driver.open(name)
        return {
            execute: async (sql, params = []) => asOp(await (await opened).run(sql, params)),
            transaction: async (work) =>
                (await opened).transaction((tx) => work({ execute: async (sql, params = []) => asOp(await tx.run(sql, params)) })),
            close: () => void opened.then((db) => db.close()),
            delete: () => void driver.delete(name),
        }
    }
}

describe('the Yjs store on op-sqlite', () => {
    it('takes_a_blob_as_an_array_buffer', async () => {
        vi.useRealTimers()
        const storage = sqliteQueue(fakeOpSqlite(), 'op-sqlite-test')
        await STORE_CONTRACT[0]?.run({ storage: () => storage, server: () => 'https://yjs-op.test' })
    })
})

describe('followDocument', () => {
    function follow(connection: Connection, documentId: string, doc: Y.Doc) {
        const seen: [string, string | null][] = []
        const stop = followDocument(connection, documentId, doc, (state) => seen.push([state.status, state.error?.message ?? null]))
        return { seen, stop }
    }

    it('shows_each_status_and_closes_the_provider_at_the_end', async () => {
        const first = opened(memoryQueue())
        const socket = online(first.sockets[0])
        const { seen, stop } = follow(first.connection, DOC, makeDoc(1))
        await sent(socket, Kind.stateRequest)
        reply(socket, makeDoc(100, 'base'))
        expect(seen).toEqual([
            ['loading', null],
            ['synced', null],
        ])
        stop()
        expect(framesOf(socket, Kind.close)).toHaveLength(1)
        expect(seen).toHaveLength(2)
        // The id is free again.
        openDocument(first.connection, DOC, makeDoc(2))
    })

    it('gives_the_error_of_the_server_and_of_the_open', async () => {
        const first = opened(memoryQueue())
        const socket = online(first.sockets[0])
        const { seen } = follow(first.connection, DOC, makeDoc(1))
        await sent(socket, Kind.stateRequest)
        closed(socket, 'not_allowed')
        expect(seen.at(-1)).toEqual(['closed', 'closed for not_allowed'])
        const bad = follow(first.connection, 'bad', makeDoc(2))
        expect(bad.seen).toEqual([['closed', expect.stringContaining('bad')]])
        bad.stop()
    })
})

describe('useYjsDocument', () => {
    it('gives_a_loading_doc_on_the_first_render', () => {
        const { connection } = opened(memoryQueue())
        const value = createFerrobaseContext(connection, 'alice')
        let seen: YjsDocumentState | null = null
        function Screen(): ReactElement {
            seen = useYjsDocument(DOC)
            return createElement('span', null, seen.status)
        }
        const html = renderToString(createElement(FerrobaseProvider, { value }, createElement(Screen)))
        expect(html).toBe('<span>loading</span>')
        expect((seen as YjsDocumentState | null)?.doc).toBeInstanceOf(Y.Doc)
    })
})
