// A test tool in front of the real server (2b spec section 21, lesson 13): every frame of the server waits in the
// gate until the test releases it, so that each order of frames is a deterministic test. The close of a socket waits
// in the same queue, behind the frames of that socket. The frames of the client go to the server at once; the gate
// records them (`sent`). It works through `connect({ webSocketFactory })`; it uses no timer.

type Listener = EventListenerOrEventListenerObject

/**
 * A server frame as the gate holds it: the index of its socket (0 for the first socket of the gate) and the frame.
 * The close of a socket is held as the frame `{ t: 'close', code, reason }` (the server sends no frame of that type).
 */
export interface HeldFrame {
    socket: number
    frame: Record<string, unknown>
}

/** What the gate does with frames as they come. */
export interface FrameGateOptions {
    /**
     * Frames for which this is true go to the client at once when no earlier frame of the same socket waits (for
     * example `pong`). Else they wait as every other frame does, so that the order of a socket never changes.
     */
    pass?: FrameMatch
}

// A test that waits: `check` runs after each held frame, and its result (when not undefined) resolves the wait.
interface Waiter {
    check: () => HeldFrame | undefined
    resolve: (frame: HeldFrame) => void
}

/** A test of a held frame: the frame, and the index of its socket. */
export type FrameMatch = (frame: Record<string, unknown>, socket: number) => boolean

function callListener(listener: Listener, event: Event) {
    if (typeof listener === 'function') {
        listener(event)
    } else {
        listener.handleEvent(event)
    }
}

function parse(data: unknown): Record<string, unknown> {
    if (typeof data !== 'string') {
        throw new Error('the frame gate takes text frames only')
    }
    const parsed: unknown = JSON.parse(data)
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        throw new Error(`the server sent a frame that is not a JSON object: ${data.slice(0, 200)}`)
    }
    return parsed as Record<string, unknown>
}

/**
 * Holds every server frame until the test releases it. Use `factory` as the `webSocketFactory` of `connect`.
 * `transform` changes a frame as it is released (for example it strips `expanded`); a result of null drops it.
 */
export class FrameGate {
    /**
     * Changes each frame as it is released; null drops the frame, and a list gives the client each frame of the list in
     * order (a frame that the server never sent, for example a replay of an older frame). Applied to the frame as it is
     * at the release. A close is not given to it.
     */
    transform: ((frame: Record<string, unknown>, socket: number) => Record<string, unknown> | Record<string, unknown>[] | null) | null = null
    /** The frames that reached the client, in order, after `transform`. */
    readonly delivered: HeldFrame[] = []
    /** The frames that the client sent, in order, with the index of their socket. */
    readonly sent: HeldFrame[] = []
    /** The frames of `sent` and of `delivered` in one list, in the order in which they went. */
    readonly log: { direction: 'sent' | 'delivered'; held: HeldFrame }[] = []
    private readonly queue: { held: HeldFrame; socket: GatedSocket; close?: CloseEvent }[] = []
    private readonly sockets: GatedSocket[] = []
    private readonly waiters: Waiter[] = []
    private readonly options: FrameGateOptions

    constructor(options: FrameGateOptions = {}) {
        this.options = options
    }

    /** The `webSocketFactory` for `connect`. */
    factory = (url: string): WebSocket => {
        const socket = new GatedSocket(url, this, this.sockets.length)
        this.sockets.push(socket)
        return socket
    }

    /** The frames that wait, in order of arrival. */
    held(): HeldFrame[] {
        return this.queue.map((entry) => entry.held)
    }

    /** Releases the first `count` frames that wait, in order. Fails when fewer wait. */
    release(count: number): HeldFrame[] {
        if (count > this.queue.length) {
            throw new Error(`the gate holds ${this.queue.length} frames, not ${count}`)
        }
        return Array.from({ length: count }, () => this.releaseNext())
    }

    /** Releases the first frame that waits. Fails when none waits. */
    releaseNext(): HeldFrame {
        const entry = this.queue.shift()
        if (entry === undefined) {
            throw new Error('the gate holds no frame')
        }
        this.deliver(entry.socket, entry.held, entry.close)
        return entry.held
    }

    /** Releases the frames in order up to and including the first one for which `match` is true. Fails when none matches. */
    releaseUntil(match: FrameMatch): HeldFrame[] {
        const index = this.queue.findIndex((entry) => match(entry.held.frame, entry.held.socket))
        if (index < 0) {
            throw new Error('no held frame matches')
        }
        return this.release(index + 1)
    }

    /** Releases every frame that waits. */
    releaseAll(): HeldFrame[] {
        return this.release(this.queue.length)
    }

    /**
     * Resolves with the first held frame (also one that waits already) for which `match` is true. It waits for the
     * frame to come, never for a time.
     */
    next(match: FrameMatch = () => true): Promise<HeldFrame> {
        return this.wait(() => this.queue.find((entry) => match(entry.held.frame, entry.held.socket))?.held)
    }

    /** Resolves with the last held frame when at least `count` frames wait. */
    heldAtLeast(count: number): Promise<HeldFrame> {
        return this.wait(() => (this.queue.length >= count ? this.queue.at(-1)?.held : undefined))
    }

    private wait(check: () => HeldFrame | undefined): Promise<HeldFrame> {
        const found = check()
        if (found) {
            return Promise.resolve(found)
        }
        return new Promise((resolve) => {
            this.waiters.push({ check, resolve })
        })
    }

    /**
     * Closes the current socket as a lost network does: the frames of that socket that wait are lost, the client gets
     * the close (code 1006) at once, in this call, and the connection reconnects. The real socket closes after; the gate
     * gives nothing more of it to the client. A socket that is closed already is not dropped again.
     */
    drop(): void {
        const socket = this.sockets.at(-1)
        if (socket === undefined || socket.dropped || socket.closedForClient) {
            return
        }
        for (let index = this.queue.length - 1; index >= 0; index -= 1) {
            if (this.queue[index]?.socket === socket) {
                this.queue.splice(index, 1)
            }
        }
        socket.dropped = true
        const held: HeldFrame = { socket: socket.index, frame: { t: 'close', code: 1006, reason: '' } }
        this.give(held)
        socket.dispatchCloseToClient(new CloseEvent('close', { code: 1006, reason: '', wasClean: false }))
        socket.close()
    }

    /** Called by a socket for each frame that the client sends. */
    record(socket: GatedSocket, data: unknown): void {
        if (typeof data === 'string') {
            const held: HeldFrame = { socket: socket.index, frame: parse(data) }
            this.sent.push(held)
            this.log.push({ direction: 'sent', held })
        }
    }

    /** Called by a socket for each frame of the server. */
    arrive(socket: GatedSocket, data: unknown): void {
        if (socket.dropped) {
            return
        }
        const held: HeldFrame = { socket: socket.index, frame: parse(data) }
        if (!this.waits(socket) && this.options.pass?.(held.frame, held.socket)) {
            this.deliver(socket, held)
            return
        }
        this.hold({ held, socket })
    }

    /** Called by a socket for its close: it reaches the client after the frames of the socket that wait. */
    arriveClose(socket: GatedSocket, event: CloseEvent): void {
        if (socket.dropped) {
            return
        }
        const held: HeldFrame = { socket: socket.index, frame: { t: 'close', code: event.code, reason: event.reason } }
        if (!this.waits(socket)) {
            this.deliver(socket, held, event)
            return
        }
        this.hold({ held, socket, close: event })
    }

    private waits(socket: GatedSocket): boolean {
        return this.queue.some((entry) => entry.socket === socket)
    }

    private hold(entry: { held: HeldFrame; socket: GatedSocket; close?: CloseEvent }) {
        this.queue.push(entry)
        for (const waiter of [...this.waiters]) {
            const found = waiter.check()
            if (found) {
                this.waiters.splice(this.waiters.indexOf(waiter), 1)
                waiter.resolve(found)
            }
        }
    }

    private deliver(socket: GatedSocket, held: HeldFrame, close?: CloseEvent) {
        if (close !== undefined) {
            this.give(held)
            socket.dispatchCloseToClient(close)
            return
        }
        // A JSON copy: a frame is JSON, and React Native has no `structuredClone` (tests/react-native-globals.ts).
        const result = this.transform ? this.transform(JSON.parse(JSON.stringify(held.frame)), held.socket) : held.frame
        const frames = result === null ? [] : Array.isArray(result) ? result : [result]
        for (const frame of frames) {
            this.give({ socket: held.socket, frame })
            socket.dispatchToClient(JSON.stringify(frame))
        }
    }

    // Records a frame that goes to the client.
    private give(held: HeldFrame) {
        this.delivered.push(held)
        this.log.push({ direction: 'delivered', held })
    }
}

class GatedSocket extends WebSocket {
    readonly index: number
    // `drop()` closed it for the client: the gate ignores its later events.
    dropped = false
    // The client got its close.
    closedForClient = false
    private readonly gate: FrameGate
    // The client's listeners of the events that the gate holds.
    private readonly clientListeners: { type: 'message' | 'close'; listener: Listener; once: boolean }[] = []

    constructor(url: string, gate: FrameGate, index: number) {
        super(url)
        this.gate = gate
        this.index = index
        super.addEventListener('message', (event) => this.gate.arrive(this, event.data))
        super.addEventListener('close', (event) => this.gate.arriveClose(this, event))
    }

    override addEventListener(type: string, listener: Listener | null, options?: boolean | AddEventListenerOptions): void {
        if (!listener) {
            return
        }
        if (type === 'message' || type === 'close') {
            this.clientListeners.push({ type, listener, once: typeof options === 'object' && options.once === true })
            return
        }
        super.addEventListener(type, listener, options)
    }

    override send(data: Parameters<WebSocket['send']>[0]): void {
        this.gate.record(this, data)
        super.send(data)
    }

    /** Gives one text frame to the client's `message` listeners. */
    dispatchToClient(text: string): void {
        this.dispatchToListeners('message', new MessageEvent('message', { data: text }))
    }

    /** Gives the close of the socket to the client's `close` listeners. */
    dispatchCloseToClient(event: CloseEvent): void {
        this.closedForClient = true
        this.dispatchToListeners('close', new CloseEvent('close', { code: event.code, reason: event.reason, wasClean: event.wasClean }))
    }

    private dispatchToListeners(type: 'message' | 'close', event: Event) {
        for (const entry of this.clientListeners.filter((candidate) => candidate.type === type)) {
            if (entry.once) {
                this.clientListeners.splice(this.clientListeners.indexOf(entry), 1)
            }
            callListener(entry.listener, event)
        }
    }
}
