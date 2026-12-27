// A socket object with only what `connect` uses, for `connect({ webSocketFactory })`. The test
// fires each event itself, so the order of `open`, `error`, `close` and frames is exact.

import { PROTOCOL_VERSION } from '../src/protocol.ts'

type Listener = (event: Event) => void

/**
 * The close event that the tests give the client: an `Event` with what the client reads of a close (`code`, `reason`,
 * `wasClean`). Not the global `CloseEvent`: Node 22 has none (it came in Node 23).
 */
export class TestCloseEvent extends Event {
    readonly code: number
    readonly reason: string
    readonly wasClean: boolean

    constructor(init: { code: number; reason?: string; wasClean?: boolean }) {
        super('close')
        this.code = init.code
        this.reason = init.reason ?? ''
        this.wasClean = init.wasClean ?? false
    }

    /** The close fields of a close event of a real socket (its `code`, `reason`, `wasClean`). */
    static from(event: Event): TestCloseEvent {
        const fields = event as Event & { code?: unknown; reason?: unknown; wasClean?: unknown }
        return new TestCloseEvent({
            code: typeof fields.code === 'number' ? fields.code : 1006,
            reason: typeof fields.reason === 'string' ? fields.reason : '',
            wasClean: fields.wasClean === true,
        })
    }
}

export class FakeSocket {
    readonly OPEN = 1
    readyState = 0
    readonly sent: string[] = []
    /** The time (`Date.now()`, which fake timers control) of each frame of `sent`. */
    readonly sentAt: number[] = []
    closeCalls = 0
    binaryType = 'blob'
    /** The binary frames the client sent, in order; `sent` holds the text frames only. */
    readonly sentBinary: Uint8Array[] = []
    private readonly binaryWaiters = new Set<{ from: number; match: (bytes: Uint8Array) => boolean; resolve: (bytes: Uint8Array) => void }>()
    private readonly listeners = new Map<string, Listener[]>()
    private readonly sendWaiters = new Set<{ from: number; match: (frame: Record<string, unknown>) => boolean; resolve: (frame: Record<string, unknown>) => void }>()

    addEventListener(type: string, listener: Listener): void {
        this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener])
    }

    send(data: string | Uint8Array): void {
        if (typeof data !== 'string') {
            this.sentBinary.push(data.slice())
            for (const waiter of [...this.binaryWaiters]) {
                if (this.sentBinary.length - 1 >= waiter.from && waiter.match(data)) {
                    this.binaryWaiters.delete(waiter)
                    waiter.resolve(data.slice())
                }
            }
            return
        }
        this.sent.push(data)
        this.sentAt.push(Date.now())
        const frame = JSON.parse(data) as Record<string, unknown>
        for (const waiter of [...this.sendWaiters]) {
            if (this.sent.length - 1 >= waiter.from && waiter.match(frame)) {
                this.sendWaiters.delete(waiter)
                waiter.resolve(frame)
            }
        }
    }

    /**
     * The first frame at index `from` of `sent` or later for which `match` is true: at once when the client sent it
     * already, else when the client sends it. It waits on the event of the send, with no timer.
     */
    sentFrame(match: (frame: Record<string, unknown>) => boolean, from = 0): Promise<Record<string, unknown>> {
        const found = this.sent
            .slice(from)
            .map((text) => JSON.parse(text) as Record<string, unknown>)
            .find(match)
        if (found !== undefined) {
            return Promise.resolve(found)
        }
        return new Promise((resolve) => {
            this.sendWaiters.add({ from, match, resolve })
        })
    }

    /** `sentFrame` for the binary frames: the first at index `from` of `sentBinary` or later for which `match` is true. */
    sentBinaryFrame(match: (bytes: Uint8Array) => boolean, from = 0): Promise<Uint8Array> {
        const found = this.sentBinary.slice(from).find(match)
        if (found !== undefined) {
            return Promise.resolve(found)
        }
        return new Promise((resolve) => {
            this.binaryWaiters.add({ from, match, resolve })
        })
    }

    close(): void {
        this.closeCalls += 1
    }

    /** The parsed frames the client sent, in order. */
    frames(): { t: string; id?: string }[] {
        return this.sent.map((text) => JSON.parse(text) as { t: string; id?: string })
    }

    fireOpen(): void {
        this.readyState = this.OPEN
        this.emit('open', new Event('open'))
    }

    fireError(): void {
        this.emit('error', new Event('error'))
    }

    /** The close event of the socket, with the close code that the server sent (1006 when there was none). */
    fireClose(code = 1006): void {
        this.readyState = 3
        this.emit('close', new TestCloseEvent({ code }))
    }

    receive(message: object): void {
        this.emit('message', new MessageEvent('message', { data: JSON.stringify(message) }))
    }

    /** A binary frame of the server, as a socket with `binaryType = 'arraybuffer'` gives it. */
    receiveBinary(bytes: Uint8Array): void {
        const data = new Uint8Array(bytes).buffer
        this.emit('message', new MessageEvent('message', { data }))
    }

    private emit(type: string, event: Event): void {
        for (const listener of this.listeners.get(type) ?? []) {
            listener(event)
        }
    }
}

/** A factory that makes a new FakeSocket on each call and keeps them all, in order. */
export function fakeSockets(): { sockets: FakeSocket[]; factory: (url: string) => WebSocket } {
    const sockets: FakeSocket[] = []
    return {
        sockets,
        factory: () => {
            const socket = new FakeSocket()
            sockets.push(socket)
            // The connection uses only the members that FakeSocket has.
            return socket as unknown as WebSocket
        },
    }
}

/** The limits that a test server tells in `ready` (the defaults of the spec). */
export const LIMITS = {
    maxFrameBytes: 1_048_576,
    maxLimit: 1000,
    maxSnapshotRows: 10_000,
    maxSubscriptions: 100,
    writeKeyRetentionSeconds: 604_800,
    ratePerSecond: 50,
    rateBurst: 200,
    callLimitMs: 10_000,
    maxCallsInFlight: 16,
    maxChannels: 64,
    maxChannelBytes: 16_384,
    maxDocuments: 32,
    maxUpdateBytes: 262_144,
    chunkBytes: 262_144,
    chunkWindow: 8,
    maxTransferBytes: 67_108_864,
    yjsRatePerSecond: 100,
    yjsRateBurst: 400,
}

/** The server's clock in the `ready` of `ready()` (ms since the Unix epoch). */
export const READY_TIME = 1_800_000_000_000

/** The `user` and the `auth` of the `ready` of `ready()` (1c spec section 9.2). */
export const READY_USER = { id: '01JEXAMPLE0000000000000001', role: 'member' }
export const READY_AUTH = { kind: 'user', mfa: false, scopes: null, package: null, reason: null }

/** The token of a `hello` to a fake socket: `test:<user>` (the form of the Rust tests' authenticator). */
export function fakeToken(user: string): string {
    return `test:${user}`
}

/** The user that the token of the first `hello` on `socket` names ({@link fakeToken}). */
export function helloUser(socket: FakeSocket): string {
    const hello = socket.frames().find((frame) => frame.t === 'hello') as { token?: unknown } | undefined
    if (typeof hello?.token !== 'string' || !hello.token.startsWith('test:')) throw new Error('no hello with a fake token on this socket')
    return hello.token.slice('test:'.length)
}

/** A `ready` frame for the user of the `hello` on `socket` (the other arguments as {@link ready}). */
export function readyFor(socket: FakeSocket, seq = 0, session = 'a'.repeat(32), resumed = false, limits: object = LIMITS, time = READY_TIME): object {
    const user = helloUser(socket)
    return { ...ready(seq, session, resumed, limits, time), user: { id: user, role: 'member' }, userTag: tagOf(user) }
}

/** The tag of `user` in the frames and answers of the tests. It does not hold the id as text, as a server tag does not. */
export function tagOf(user: string): string {
    return `t${Buffer.from(user).toString('hex')}`
}

/** A `ready` frame of the client's protocol, with the fields that the client reads. */
export function ready(seq = 0, session = 'a'.repeat(32), resumed = false, limits: object = LIMITS, time = READY_TIME): object {
    return { t: 'ready', protocol: PROTOCOL_VERSION, seq, schemaVersion: 'b'.repeat(32), session, resumed, time, user: READY_USER, userTag: tagOf(READY_USER.id), auth: READY_AUTH, limits }
}
