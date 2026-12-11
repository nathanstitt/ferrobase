// Test seam for `connect({ webSocketFactory })`: a socket that can lose chosen server frames and
// can be held offline, so that the order of messages around a close is exact and not a matter of timing.

type Listener = EventListenerOrEventListenerObject

function callListener(listener: Listener, event: Event) {
    if (typeof listener === 'function') {
        listener(event)
    } else {
        listener.handleEvent(event)
    }
}

export class Gate {
    /** The frame types (`t`) that the client never sees. */
    dropped = new Set<string>()
    /** While true, new sockets go to a port where nothing listens, so the client cannot reconnect. */
    offline = false
    current: WebSocket | null = null
    /** The frame types that reached the client, in order. */
    delivered: string[] = []
    /** The frames that reached the client, in order, parsed. */
    frames: Record<string, unknown>[] = []
    /** The frame types that came and were dropped (`dropped`), in order. */
    droppedTypes: string[] = []
    // The waits of `untilDelivered`: each runs after every frame that reached the client or was dropped.
    private waiters: (() => void)[] = []

    factory = (url: string): WebSocket => {
        const socket = this.offline ? new WebSocket('ws://127.0.0.1:1/ws') : new GatedSocket(url, this)
        this.current = socket
        return socket
    }

    /**
     * Resolves when `check` is true: at once, or after the client handled (or the gate dropped) a frame after which it
     * is true. It waits on
     * the frames and not on a time; the test timeout of vitest is its only limit.
     */
    untilDelivered(check: () => boolean): Promise<void> {
        if (check()) {
            return Promise.resolve()
        }
        return new Promise((resolve) => {
            const waiter = () => {
                if (check()) {
                    this.waiters = this.waiters.filter((other) => other !== waiter)
                    resolve()
                }
            }
            this.waiters.push(waiter)
        })
    }

    /** Records a frame that reached the client, after the client handled it, and runs the waits. */
    handled(type: string, data: unknown) {
        this.delivered.push(type)
        this.frames.push(typeof data === 'string' ? (JSON.parse(data) as Record<string, unknown>) : {})
        this.wake()
    }

    /** Records a frame that came and was dropped, and runs the waits: a test can wait until the answer that it drops came. */
    droppedFrame(type: string) {
        this.droppedTypes.push(type)
        this.wake()
    }

    private wake() {
        for (const waiter of [...this.waiters]) {
            waiter()
        }
    }

    /** Resolves the type of a frame; the client reads only valid JSON objects. */
    frameType(data: unknown): string {
        if (typeof data !== 'string') {
            return ''
        }
        const parsed: unknown = JSON.parse(data)
        return typeof parsed === 'object' && parsed !== null && 't' in parsed && typeof parsed.t === 'string' ? parsed.t : ''
    }
}

class GatedSocket extends WebSocket {
    private readonly gate: Gate

    constructor(url: string, gate: Gate) {
        super(url)
        this.gate = gate
    }

    override addEventListener(type: string, listener: Listener | null, options?: boolean | AddEventListenerOptions): void {
        if (!listener) {
            return
        }
        if (type !== 'message') {
            super.addEventListener(type, listener, options)
            return
        }
        super.addEventListener(
            'message',
            (event) => {
                const data = event instanceof MessageEvent ? event.data : undefined
                const frame = this.gate.frameType(data)
                if (this.gate.dropped.has(frame)) {
                    this.gate.droppedFrame(frame)
                    return
                }
                callListener(listener, event)
                this.gate.handled(frame, data)
            },
            options
        )
    }
}
