// A socket object with only what `connect` uses, for `connect({ webSocketFactory })`. The test
// fires each event itself, so the order of `open`, `error`, `close` and frames is exact.

type Listener = (event: Event) => void

export class FakeSocket {
    readonly OPEN = 1
    readyState = 0
    readonly sent: string[] = []
    /** The time (`Date.now()`, which fake timers control) of each frame of `sent`. */
    readonly sentAt: number[] = []
    closeCalls = 0
    private readonly listeners = new Map<string, Listener[]>()

    addEventListener(type: string, listener: Listener): void {
        this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener])
    }

    send(data: string): void {
        this.sent.push(data)
        this.sentAt.push(Date.now())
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
        this.emit('close', Object.assign(new Event('close'), { code }))
    }

    receive(message: object): void {
        this.emit('message', new MessageEvent('message', { data: JSON.stringify(message) }))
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
}

/** A `ready` frame of protocol 2, with the fields that the client reads. */
export function ready(seq = 0, session = 'a'.repeat(32), resumed = false, limits: object = LIMITS): object {
    return { t: 'ready', protocol: 2, seq, schemaVersion: 'b'.repeat(32), session, resumed, limits }
}
