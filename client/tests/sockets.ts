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

    factory = (url: string): WebSocket => {
        const socket = this.offline ? new WebSocket('ws://127.0.0.1:1/ws') : new GatedSocket(url, this)
        this.current = socket
        return socket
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
                const frame = this.gate.frameType(event instanceof MessageEvent ? event.data : undefined)
                if (this.gate.dropped.has(frame)) {
                    return
                }
                this.gate.delivered.push(frame)
                callListener(listener, event)
            },
            options
        )
    }
}
