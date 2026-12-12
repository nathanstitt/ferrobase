// A test tool in front of the real server (2b spec section 21, lesson 13): every frame of the server waits in the
// gate until the test releases it, so that each order of frames is a deterministic test. The close of a socket waits
// in the same queue, behind the frames of that socket; the socket's `error` event reaches the client with its close. The frames of the client go to the server at once; the gate
// records them (`sent`). It works through `connect({ webSocketFactory })`; it uses no timer.

import { TestCloseEvent } from './fake-socket.ts'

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
    /**
     * The client's `write` frames, and every frame that the client sends after one on the same socket, wait in the
     * gate (as on a slow uplink: the order of the socket stays) until `flushUplink`. See `flushUplink`.
     */
    holdWrites?: boolean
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
    // The highest commit number in a frame of the server through this gate (a guard of `inject`).
    private highestSeq = 0
    /** The frames that the client sent, in order, with the index of their socket. */
    readonly sent: HeldFrame[] = []
    /** The frames of `sent` and of `delivered` in one list, in the order in which they went. */
    readonly log: { direction: 'sent' | 'delivered'; held: HeldFrame }[] = []
    private readonly queue: { held: HeldFrame; socket: GatedSocket; close?: TestCloseEvent }[] = []
    private readonly sockets: GatedSocket[] = []
    private readonly waiters: Waiter[] = []
    // The waits of `nextSent`: each runs after every frame that the client sends.
    private readonly sentWaiters: Waiter[] = []
    // The waits of `drain`: the id of the barrier `sub`, its socket, and the wait.
    private readonly drains = new Map<string, { socket: GatedSocket; resolve: (answered: boolean) => void }>()
    private drainCount = 0
    // Waits that run at the next frame that the client sends, the next frame that comes, and the next close.
    private changeWaiters: (() => void)[] = []
    private readonly options: FrameGateOptions

    constructor(options: FrameGateOptions = {}) {
        this.options = options
    }

    /** The `webSocketFactory` for `connect`. */
    factory = (url: string): WebSocket => {
        const socket = new GatedSocket(url, this, this.sockets.length)
        this.sockets.push(socket)
        this.changed()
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
    next(match: FrameMatch = () => true, signal?: AbortSignal): Promise<HeldFrame> {
        return this.wait(() => this.queue.find((entry) => match(entry.held.frame, entry.held.socket))?.held, signal)
    }

    /**
     * Resolves with the first frame that the client sent from index `from` of `sent` on (also one that went already)
     * for which `match` is true. It waits for the frame, never for a time.
     */
    nextSent(match: FrameMatch, from = 0): Promise<HeldFrame> {
        const check = () => this.sent.slice(from).find((held) => match(held.frame, held.socket))
        const found = check()
        if (found) {
            return Promise.resolve(found)
        }
        return new Promise((resolve) => {
            this.sentWaiters.push({ check, resolve })
        })
    }

    /**
     * Resolves when the server has handled every frame that the client sent on its current socket so far: the gate
     * sends a barrier `sub` (of `collection` with `where`, a filter that matches no row) on that socket, out of the
     * client's sight, and waits for its answer. The server handles the frames of a connection in order, so the answer
     * comes after the answers of every earlier frame, and nothing that the client sent waits in the server. The answer
     * and the barrier's `unsub` never reach the client or the logs. Frames that wait in the gate (`holdWrites`) are not
     * sent yet: `flushUplink` sends them. Resolves with false, at once, when the socket is
     * dropped or closed by the server (no connection holds anything), or when the server closes it during the wait.
     * Before the client's first socket it waits for that socket: a connection whose token source gives a promise opens
     * its first socket only when the token came (1c spec section 25).
     */
    async drain(collection: string, where: unknown): Promise<boolean> {
        while (this.sockets.length === 0) {
            await new Promise<void>((resolve) => this.changeWaiters.push(resolve))
        }
        const socket = this.sockets.at(-1)
        if (socket === undefined) {
            return false
        }
        // The barrier goes after the client's `hello`: the client sends it when the socket opens.
        while (!socket.dropped && !socket.serverClosed && !this.sent.some((held) => held.socket === socket.index && held.frame.t === 'hello')) {
            await new Promise<void>((resolve) => this.changeWaiters.push(resolve))
        }
        if (socket.dropped || socket.serverClosed) {
            return false
        }
        this.drainCount += 1
        const id = `gate-drain-${this.drainCount}`
        const answered = new Promise<boolean>((resolve) => this.drains.set(id, { socket, resolve }))
        socket.sendRaw(JSON.stringify({ t: 'sub', id, collection, where }))
        const done = await answered
        if (done) {
            socket.sendRaw(JSON.stringify({ t: 'unsub', id }))
        }
        return done
    }

    /** The frames of the client that wait in the gate (`holdWrites`). */
    uplinkCount(): number {
        return this.sockets.at(-1)?.uplink.length ?? 0
    }

    /**
     * Sends the frames of the client that wait (`holdWrites`) on the current socket, in order, at most `inFlight` writes
     * at a time (a second write only when it comes right after the first): after the frames up to that many writes, it waits until the server's `writeResult` of each came to the
     * gate and, for a write that the server committed after this socket's `ready`, the `commit` of that commit. So the
     * frames that the server sends do not depend on its timing. On this server (crates/ferrobase-sync/src/server.rs)
     * the connection task runs a write and sends its `writeResult` before it takes the commit from the hub, and it sends
     * a commit's `change` frames and its `commit` frame in one batch. So a `writeResult` always comes before the frames of
     * its own commit, and the gate never changes that. With two writes in flight the second `writeResult` comes before
     * or after the first commit's frames (see `beforeEarlierCommit`). Resolves with the largest number of writes that were in flight. On a
     * socket that closes, the frames that wait are lost, as on a network that fails.
     */
    async flushUplink(inFlight = 1): Promise<number> {
        const socket = this.sockets.at(-1)
        let most = 0
        if (socket === undefined) {
            return most
        }
        while (socket.uplink.length > 0 && this.alive(socket)) {
            const writes: Record<string, unknown>[] = []
            while (socket.uplink.length > 0 && writes.length < inFlight) {
                // A second write goes only right after the first: a frame between them would reach the server before
                // or after the first commit, as the server's timing decides.
                if (writes.length > 0 && parse(socket.uplink[0] as string).t !== 'write') {
                    break
                }
                const text = socket.uplink.shift() as string
                socket.sendRaw(text)
                const frame = parse(text)
                if (frame.t === 'write') {
                    writes.push(frame)
                }
            }
            most = Math.max(most, writes.length)
            for (const frame of writes) {
                await this.answered(socket, frame.id)
            }
            for (let index = 1; index < writes.length; index += 1) {
                this.beforeEarlierCommit(socket, writes[index - 1]?.id, writes[index]?.id)
            }
        }
        if (!this.alive(socket)) {
            socket.uplink.length = 0
        }
        return most
    }

    // With two writes in flight, the server sends the second `writeResult` before or after the frames of the first
    // write's commit, as the second write reaches its loop before or after it takes that commit from the hub: both
    // orders are the server's. So that the order does not depend on that timing, the gate puts the second `writeResult`
    // before the first commit's frames (`change` and `commit` with that `seq`), when only those frames lie between.
    private beforeEarlierCommit(socket: GatedSocket, firstId: unknown, secondId: unknown) {
        const mine = (entry: { socket: GatedSocket }) => entry.socket === socket
        const first = this.queue.find((entry) => mine(entry) && entry.held.frame.t === 'writeResult' && entry.held.frame.id === firstId)
        const at = this.queue.findIndex((entry) => mine(entry) && entry.held.frame.t === 'writeResult' && entry.held.frame.id === secondId)
        const seq = first?.held.frame.seq
        if (first === undefined || at < 0 || typeof seq !== 'number') {
            return
        }
        const ofCommit = (entry: { held: HeldFrame; socket: GatedSocket }) => mine(entry) && (entry.held.frame.t === 'change' || entry.held.frame.t === 'commit') && entry.held.frame.seq === seq
        const start = this.queue.findIndex(ofCommit)
        if (start < 0 || start > at || !this.queue.slice(start, at).every((entry) => ofCommit(entry) || !mine(entry))) {
            return
        }
        const [entry] = this.queue.splice(at, 1)
        if (entry) {
            this.queue.splice(start, 0, entry)
        }
    }

    // Waits until the `writeResult` of the write `id` came on `socket` and, when the server committed it after the
    // socket's `ready`, the `commit` of that commit (or the socket closed).
    private async answered(socket: GatedSocket, id: unknown) {
        const arrived = () => [...this.delivered, ...this.held()].filter((held) => held.socket === socket.index)
        const resultOf = () => arrived().find((held) => held.frame.t === 'writeResult' && held.frame.id === id)
        await this.until(() => resultOf() !== undefined || !this.alive(socket))
        const result = resultOf()
        const readySeq = Math.max(0, ...arrived().filter((held) => held.frame.t === 'ready').map((held) => Number(held.frame.seq)))
        if (result === undefined || typeof result.frame.seq !== 'number' || result.frame.seq <= readySeq) {
            return
        }
        const seq = result.frame.seq
        await this.until(() => arrived().some((held) => held.frame.t === 'commit' && Number(held.frame.seq) >= seq) || !this.alive(socket))
    }

    /** Called by a socket for each frame that the client sends: true when it waits in the gate (`holdWrites`). */
    holdsUplink(socket: GatedSocket, data: unknown): boolean {
        if (this.options.holdWrites !== true || typeof data !== 'string') {
            return false
        }
        if (socket.uplink.length > 0 || parse(data).t === 'write') {
            socket.uplink.push(data)
            return true
        }
        return false
    }

    private alive(socket: GatedSocket): boolean {
        return !socket.dropped && !socket.serverClosed
    }

    // Waits until `check` is true; it runs again at each frame that the client sends, each frame that comes, and each
    // close.
    private async until(check: () => boolean): Promise<void> {
        while (!check()) {
            await new Promise<void>((resolve) => this.changeWaiters.push(resolve))
        }
    }

    /**
     * Resolves with the first held frame of the current socket for which `match` is true, or with null when that socket
     * is dropped or closed by the server first (also at once).
     */
    async nextOnSocket(match: FrameMatch): Promise<HeldFrame | null> {
        const socket = this.sockets.at(-1)
        if (socket === undefined) {
            return null
        }
        const lost = new AbortController()
        // The wait for the close ends at the next change after the frame came.
        const closed = (async () => {
            while (!lost.signal.aborted && !socket.dropped && !socket.serverClosed) {
                await new Promise<void>((resolve) => this.changeWaiters.push(resolve))
            }
            return null
        })()
        const found = await Promise.race([this.next((frame, index) => index === socket.index && match(frame, index), lost.signal), closed])
        lost.abort()
        return found
    }

    /** Resolves with the last held frame when at least `count` frames wait. */
    heldAtLeast(count: number): Promise<HeldFrame> {
        return this.wait(() => (this.queue.length >= count ? this.queue.at(-1)?.held : undefined))
    }

    // A wait that `signal` ends is taken off the list (its promise then never settles): a wait that lost a race
    // must not stay registered.
    private wait(check: () => HeldFrame | undefined, signal?: AbortSignal): Promise<HeldFrame> {
        const found = check()
        if (found) {
            return Promise.resolve(found)
        }
        return new Promise((resolve) => {
            const waiter = { check, resolve }
            this.waiters.push(waiter)
            signal?.addEventListener('abort', () => {
                const index = this.waiters.indexOf(waiter)
                if (index >= 0) {
                    this.waiters.splice(index, 1)
                }
            })
        })
    }

    /** The number of waits on held frames that are registered now (a test of the tests). */
    waiting(): number {
        return this.waiters.length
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
        socket.uplink.length = 0
        this.changed()
        const held: HeldFrame = { socket: socket.index, frame: { t: 'close', code: 1006, reason: '' } }
        this.give(held)
        socket.dispatchCloseToClient(new TestCloseEvent({ code: 1006 }))
        socket.close()
    }

    /** Called by a socket for each frame that the client sends. */
    record(socket: GatedSocket, data: unknown): void {
        if (typeof data === 'string') {
            const held: HeldFrame = { socket: socket.index, frame: parse(data) }
            this.sent.push(held)
            this.log.push({ direction: 'sent', held })
            for (const waiter of [...this.sentWaiters]) {
                const found = waiter.check()
                if (found) {
                    this.sentWaiters.splice(this.sentWaiters.indexOf(waiter), 1)
                    waiter.resolve(found)
                }
            }
            this.changed()
        }
    }

    /**
     * Gives the client of the current socket a frame that the server never sent (for example the answer of a write that
     * waits on the uplink, which the server never got). It goes as a frame of the server does: at once through `pass`
     * when no frame of that socket waits, else behind the frames that wait. Fails with no open socket. It refuses a
     * `writeResult` that the server could not send: one for an id that is not the first write that waits on the uplink
     * (the server answers in order, and it never got that write), or one with a `seq` above every number that the server
     * gave through this gate (a commit that it never made).
     */
    inject(frame: Record<string, unknown>): void {
        const socket = this.sockets.at(-1)
        if (socket === undefined || socket.dropped || socket.serverClosed) {
            throw new Error('the gate has no open socket to give a frame to')
        }
        if (frame.t === 'writeResult') {
            const first = socket.uplink.map(parse).find((each) => each.t === 'write')
            if (first === undefined || first.id !== frame.id) {
                throw new Error(`inject: ${String(frame.id)} is not the first write that waits on the uplink`)
            }
            if (typeof frame.seq === 'number' && frame.seq > this.highestSeq) {
                throw new Error(`inject: the server never committed seq ${frame.seq} (its highest is ${this.highestSeq})`)
            }
        }
        const held: HeldFrame = { socket: socket.index, frame }
        if (!this.waits(socket) && this.options.pass?.(held.frame, held.socket)) {
            this.deliver(socket, held)
            return
        }
        this.hold({ held, socket })
    }

    /** Called by a socket for each frame of the server. */
    arrive(socket: GatedSocket, data: unknown): void {
        const frame = parse(data)
        if (typeof frame.seq === 'number') {
            this.highestSeq = Math.max(this.highestSeq, frame.seq)
        }
        // The answer of a barrier of `drain`: a snapshot (`sub`) or an error (`id`).
        const drainId = frame.t === 'error' ? frame.id : frame.sub
        const drain = typeof drainId === 'string' ? this.drains.get(drainId) : undefined
        if (drain !== undefined && typeof drainId === 'string') {
            this.drains.delete(drainId)
            drain.resolve(true)
            return
        }
        if (socket.dropped) {
            return
        }
        const held: HeldFrame = { socket: socket.index, frame }
        if (!this.waits(socket) && this.options.pass?.(held.frame, held.socket)) {
            this.deliver(socket, held)
            return
        }
        this.hold({ held, socket })
    }

    /** Called by a socket for its close: it waits in the queue as a frame, behind the frames of its socket. */
    arriveClose(socket: GatedSocket, event: TestCloseEvent): void {
        // One close for each socket: a failed connect gives an error and, on some Node versions, a close after it.
        if (socket.serverClosed) {
            return
        }
        socket.serverClosed = true
        for (const [id, drain] of [...this.drains]) {
            if (drain.socket === socket) {
                this.drains.delete(id)
                drain.resolve(false)
            }
        }
        this.changed()
        if (socket.dropped) {
            return
        }
        const held: HeldFrame = { socket: socket.index, frame: { t: 'close', code: event.code, reason: event.reason } }
        // A close waits as a frame does: it goes at once only through `pass`, when no frame of its socket waits.
        if (!this.waits(socket) && this.options.pass?.(held.frame, held.socket) === true) {
            this.deliver(socket, held, event)
            return
        }
        this.hold({ held, socket, close: event })
    }

    /**
     * Called by a socket for its `error` event. The client gets it just before the close of the socket, when the gate
     * gives that close: so the client learns of a broken socket only through the gate. A socket that never opened gets
     * no close after its error on Node 22: the error stands for the close (code 1006).
     */
    arriveError(socket: GatedSocket, event: Event): void {
        socket.errorEvent = event
        if (!socket.opened) {
            this.arriveClose(socket, new TestCloseEvent({ code: 1006 }))
        }
    }

    // Runs the waits of `drain` for a sent frame or a close.
    private changed() {
        const waiting = this.changeWaiters
        this.changeWaiters = []
        for (const resolve of waiting) {
            resolve()
        }
    }

    private waits(socket: GatedSocket): boolean {
        return this.queue.some((entry) => entry.socket === socket)
    }

    private hold(entry: { held: HeldFrame; socket: GatedSocket; close?: TestCloseEvent }) {
        this.queue.push(entry)
        this.changed()
        for (const waiter of [...this.waiters]) {
            const found = waiter.check()
            if (found) {
                this.waiters.splice(this.waiters.indexOf(waiter), 1)
                waiter.resolve(found)
            }
        }
    }

    private deliver(socket: GatedSocket, held: HeldFrame, close?: TestCloseEvent) {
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
    // The real socket closed (the server or the network): its close came to the gate.
    serverClosed = false
    // The real socket opened.
    opened = false
    // The `error` event of the real socket: the client gets it with the close.
    errorEvent: Event | null = null
    // The frames of the client that wait in the gate (`holdWrites`), in order.
    readonly uplink: string[] = []
    private readonly gate: FrameGate
    // The client's listeners of the events that the gate holds.
    private readonly clientListeners: { type: 'message' | 'close' | 'error'; listener: Listener; once: boolean }[] = []

    constructor(url: string, gate: FrameGate, index: number) {
        super(url)
        this.gate = gate
        this.index = index
        super.addEventListener('message', (event) => this.gate.arrive(this, event.data))
        super.addEventListener('close', (event) => this.gate.arriveClose(this, TestCloseEvent.from(event)))
        super.addEventListener('open', () => {
            this.opened = true
        })
        super.addEventListener('error', (event) => this.gate.arriveError(this, event))
    }

    override addEventListener(type: string, listener: Listener | null, options?: boolean | AddEventListenerOptions): void {
        if (!listener) {
            return
        }
        if (type === 'message' || type === 'close' || type === 'error') {
            this.clientListeners.push({ type, listener, once: typeof options === 'object' && options.once === true })
            return
        }
        super.addEventListener(type, listener, options)
    }

    override send(data: Parameters<WebSocket['send']>[0]): void {
        this.gate.record(this, data)
        if (!this.gate.holdsUplink(this, data)) {
            super.send(data)
        }
    }

    /** Sends a frame of the gate itself: the gate does not record it in `sent`. */
    sendRaw(text: string): void {
        super.send(text)
    }

    /** Gives one text frame to the client's `message` listeners. */
    dispatchToClient(text: string): void {
        this.dispatchToListeners('message', new MessageEvent('message', { data: text }))
    }

    /** Gives the close of the socket to the client's `close` listeners. */
    dispatchCloseToClient(event: TestCloseEvent): void {
        this.closedForClient = true
        if (this.errorEvent !== null) {
            this.dispatchToListeners('error', new Event('error'))
        }
        this.dispatchToListeners('close', new TestCloseEvent(event))
    }

    private dispatchToListeners(type: 'message' | 'close' | 'error', event: Event) {
        for (const entry of this.clientListeners.filter((candidate) => candidate.type === type)) {
            if (entry.once) {
                this.clientListeners.splice(this.clientListeners.indexOf(entry), 1)
            }
            callListener(entry.listener, event)
        }
    }
}
