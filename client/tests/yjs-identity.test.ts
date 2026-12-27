// The local Yjs state of a connection with no queue when its user changes (plan 2d-3 Task 19b; 1c spec section 25): an
// impersonation keeps the connection, and the new user gets nothing of the documents of the user before. A real `Auth`
// with a fake `fetch`, on fake sockets. Each wait is on an event.
import { afterEach, describe, expect, it } from 'vitest'
import * as Y from 'yjs'
import { createAuth } from '../src/auth/index.ts'
import { memoryStorage } from '../src/auth/storage.ts'
import { type Connection, connect } from '../src/connection.ts'
import { openDocument } from '../src/yjs/index.ts'
import { decodeFrame, encodeError, encodeFrame, encodeStateReply, type Frame, type FrameKind, Kind } from '../src/yjs/wire.ts'
import { FakeSocket, ready } from './fake-socket.ts'

const URL = 'https://srv.test'
const DOC = '01J00000000000000000000D01'
const DOC2 = '01J00000000000000000000D02'

/** A session answer of the server for `user`, with a token whose payload names the user and the session. */
function session(user: string) {
    const part = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url')
    return {
        accessToken: `${part({ alg: 'EdDSA' })}.${part({ sub: user, sid: `s${user}` })}.c2ln`,
        expiresAt: Date.now() + 3_600_000,
        refreshToken: `fb_rt_s${user}`,
        user: { id: user, name: user, email: `${user}@example.test`, username: null, role: 'member', superuser: false, emailVerified: false },
        session: { id: `s${user}`, kind: 'user', mfa: false, provedAt: 0 },
    }
}

const connections: Connection[] = []
afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

/** A connection with no queue of user A, who can impersonate B. */
async function connected() {
    const made: FakeSocket[] = []
    let arrived: () => void = () => {}
    const answers: Record<string, unknown> = { '/api/auth/sign-in': session('A'), '/api/auth/impersonate': session('B') }
    const fetcher = (async (input: string | URL | Request) => {
        const path = new globalThis.URL(input instanceof Request ? input.url : input).pathname
        return new Response(JSON.stringify(answers[path] ?? {}), { headers: { 'content-type': 'application/json' } })
    }) as typeof fetch
    const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fetcher })
    await auth.signIn('a', 'pw')
    const connection = connect({
        url: 'wss://srv.test/ws',
        auth,
        random: () => 0,
        webSocketFactory: () => {
            const socket = new FakeSocket()
            made.push(socket)
            arrived()
            return socket as unknown as WebSocket
        },
        onProtocolError: () => {},
    })
    connections.push(connection)
    const socketAt = async (index: number): Promise<FakeSocket> => {
        while (made.length <= index) await new Promise<void>((resolve) => (arrived = resolve))
        return made[index] as FakeSocket
    }
    /** The socket number `index`, open and with the `ready` of `user`. */
    const online = async (index: number, user: string): Promise<FakeSocket> => {
        const socket = await socketAt(index)
        socket.fireOpen()
        await socket.sentFrame((frame) => frame.t === 'hello')
        socket.receive({ ...ready(), user: { id: user, role: 'member' } })
        return socket
    }
    return { auth, connection, online, socketAt }
}

/** User A opens and edits a document before the first `ready`: the connection is offline. */
async function offlineEdit() {
    const scene = await connected()
    await scene.socketAt(0)
    const doc = new Y.Doc()
    const provider = openDocument(scene.connection, DOC, doc)
    const closed: string[] = []
    provider.on('closed', (error) => closed.push(error.code))
    doc.getText('t').insert(0, 'offline of A')
    return { ...scene, provider, closed }
}

function serve(socket: FakeSocket, kind: FrameKind, seq: number, payload: Uint8Array, documentId = DOC): void {
    socket.receiveBinary(encodeFrame({ kind, documentId, seq: BigInt(seq), payload }))
}

const sent = async (socket: FakeSocket, kind: FrameKind, from = 0): Promise<Frame> =>
    decodeFrame(await socket.sentBinaryFrame((bytes) => decodeFrame(bytes)?.kind === kind, from)) as Frame

const emptyReply = () => encodeStateReply({ readOnly: false, stateVector: new Uint8Array([0]), diff: new Uint8Array([0, 0]) })

const listed = async (connection: Connection) => (await connection.yjs.recoverable()).map((each) => [each.id, each.kind])

/** User A with a refused document that is still open, and a gone one. */
async function workOfA() {
    const scene = await connected()
    const socket = await scene.online(0, 'A')
    const doc = new Y.Doc()
    const provider = openDocument(scene.connection, DOC, doc)
    await sent(socket, Kind.stateRequest)
    serve(socket, Kind.stateReply, 1, emptyReply())
    doc.getText('t').insert(0, 'secret of A')
    const update = await sent(socket, Kind.update)
    serve(socket, Kind.error, Number(update.seq), encodeError('invalid_update', 'refused'))
    const gone = new Y.Doc()
    const before = socket.sentBinary.length
    openDocument(scene.connection, DOC2, gone)
    await sent(socket, Kind.stateRequest, before)
    gone.getText('t').insert(0, 'lost by A')
    serve(socket, Kind.close, 0, encodeError('unknown_document', 'gone'), DOC2)
    expect(await listed(scene.connection)).toEqual([
        [DOC, 'refused'],
        [DOC2, 'gone'],
    ])
    // An edit with no save yet: the end of the provider must not keep it for the next user.
    doc.getText('t').insert(0, 'more ')
    return { ...scene, doc, provider }
}

describe('a change of the user of a connection with no queue', () => {
    it('the_new_user_gets_no_local_document_of_the_user_before', async () => {
        const { auth, connection, online, doc, provider } = await workOfA()
        const ended = new Promise<string>((resolve) => provider.on('closed', (error) => resolve(error.code)))
        await auth.impersonate('B')
        const socket = await online(1, 'B')
        expect(await ended).toBe('other_user')
        expect(await listed(connection)).toEqual([])
        const next = new Y.Doc()
        const opened = openDocument(connection, DOC, next)
        await sent(socket, Kind.stateRequest)
        expect([opened.status, next.getText('t').toString()]).toEqual(['loading', ''])
        expect(() => openDocument(connection, DOC2, doc)).toThrow(expect.objectContaining({ code: 'refused_state' }))
    })

    it('a_document_opened_offline_does_not_go_out_as_the_new_user', async () => {
        const { auth, online, closed } = await offlineEdit()
        await auth.impersonate('B')
        const socket = await online(1, 'B')
        expect([closed, socket.sentBinary]).toEqual([['other_user'], []])
    })

    it('a_document_opened_offline_goes_out_as_its_own_user', async () => {
        const { online, closed } = await offlineEdit()
        const socket = await online(0, 'A')
        await sent(socket, Kind.stateRequest)
        serve(socket, Kind.stateReply, 1, emptyReply())
        const update = await sent(socket, Kind.update)
        const server = new Y.Doc()
        Y.applyUpdate(server, update.payload)
        expect([closed, server.getText('t').toString()]).toEqual([[], 'offline of A'])
    })

    // The first open of the connection is between the switch and the `ready`: it must not take the user before.
    it('a_document_of_the_new_user_opened_before_its_ready_stays_open', async () => {
        const { auth, connection, online, socketAt } = await connected()
        await online(0, 'A')
        await auth.impersonate('B')
        await socketAt(1)
        expect([connection.user, connection.auth]).toEqual([null, null])
        const provider = openDocument(connection, DOC, new Y.Doc())
        const closed: string[] = []
        provider.on('closed', (error) => closed.push(error.code))
        const socket = await online(1, 'B')
        expect([closed, provider.status]).toEqual([[], 'loading'])
        await sent(socket, Kind.stateRequest)
    })

    it('the_new_user_sees_nothing_before_the_ready_of_its_socket', async () => {
        const { auth, connection } = await workOfA()
        await auth.impersonate('B')
        expect(await listed(connection)).toEqual([])
    })
})
