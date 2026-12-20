// Channels (protocol 8, sync 2d spec section 9): messages that the server does not store, between the subscribers of a
// channel and key. `connection.channel()` gives a handle; this module keeps the state of each handle across sockets.
//
// The server answers a `chsub` with `chready`, or with an `error` of its id. It sends no answer to a `chpub` that passes,
// so a publish resolves when its frame goes out (ruling AC of plan 2d-2): a later refusal of the server goes to
// `onPublishError`, as no frame ties it to one publish call. A reconnect replays nothing (spec 9.3): at each `ready` the
// connection sends a new `chsub`, with a new id, for each handle that is not closed.

import { FerrobaseError } from './protocol.ts'

/** The most bytes of JSON text of one message that any channel takes: a `define` can set `maxBytes` up to it. */
export const MAX_CHANNEL_MESSAGE_BYTES = 65_536

/**
 * The codes of an `error` with the id of a live channel subscription that refuse one publish and do not end the
 * subscription. Any other code ends it.
 */
export const PUBLISH_ERROR_CODES: ReadonlySet<string> = new Set(['rate_limited', 'message_too_large', 'not_allowed', 'insufficient_scope'])

/** A message of a channel. `from`: the user id of the sender, null for server code. `at`: the server's clock, in ms. */
export interface ChannelMessage {
    data: unknown
    from: string | null
    at: number
}

/**
 * What a channel handle calls. No handler runs after `close()` of the handle. A handler that throws is reported as
 * `handler_failed`, as a handler of a subscription is.
 */
export interface ChannelHandlers {
    /** A message of another subscription (a client never gets its own publish back). */
    onMessage(message: ChannelMessage): void
    /** The server dropped `dropped` messages of this subscription because its queue was full; it comes before the next message. */
    onGap?(dropped: number): void
    /**
     * The subscription is live on the current socket: `publish` can send now. It runs again after each reconnect, when the
     * server took the new `chsub`. Messages sent while the socket was down are lost.
     */
    onReady?(): void
    /**
     * The server refused one publish that went out (`rate_limited`, `message_too_large`, `not_allowed`,
     * `insufficient_scope`). The subscription stays live.
     */
    onPublishError?(error: FerrobaseError): void
    /**
     * The subscription ended: the server refused the `chsub` (such as `unknown_channel`, `not_allowed`, `too_many_channels`),
     * closed it (`chclosed`, such as `not_allowed`, `not_found`, `server_busy`), or the connection ended (`closed`, or the
     * error that stopped it). It runs once, and the handle is closed. To subscribe again, call `channel()` again.
     */
    onClose?(error: FerrobaseError): void
}

/** A live channel subscription of the app. */
export interface ChannelHandle {
    /**
     * Sends `data` (a JSON value) to the other subscribers of the channel and key. Resolves when the frame goes out. Rejects
     * at once with `not_subscribed` after the handle closed, with `offline` while the subscription is not live on a ready
     * socket (before `onReady`, or while the socket is down), with `message_too_large` when the JSON text of `data` has more
     * than {@link MAX_CHANNEL_MESSAGE_BYTES} bytes, with `frame_too_large` for a frame that the server does not take, and
     * with `invalid_message` for a value that is not JSON. A socket that closes before the frame goes out rejects it with
     * `offline`. A refusal of the server goes to `onPublishError`.
     */
    publish(data: unknown): Promise<void>
    /** Ends the subscription (`chunsub`). No handler runs after it. A second call does nothing. */
    close(): void
}

/** What the channels need of their connection. */
export interface ChannelPort {
    /** A socket is open and its `ready` came. */
    ready(): boolean
    /** A new wire id with the prefix. */
    newId(prefix: string): string
    /** Puts a frame in the paced send queue; `prepare` gives its text when it goes out, or null to drop it. */
    sendPaced(prepare: () => string | null): void
    /** Sends a frame at once (a frame that takes no token of the rate). */
    sendNow(text: string): void
    /** The frame is larger than the server takes. */
    tooLarge(text: string): boolean
    /** The error of a frame that is too large. */
    frameTooLarge(what: string): FerrobaseError
    /** Runs a handler of the app by the rules of the connection (never inside a call of the app; a throw is reported). */
    callHandler(run: () => void): void
    /** Runs `then` after the wait of a `rate_limited` refusal, unless the socket closes first. */
    afterRateRetry(then: () => void): void
}

/** The prefix of the wire ids of channel subscriptions (`s` is a subscription, `a` an aggregate, `c` a call). */
export const CHANNEL_ID_PREFIX = 'h'

interface LiveChannel {
    readonly channel: string
    readonly handlers: ChannelHandlers
    // The id of the current `chsub` on the wire; null when none is sent on this socket.
    wireId: string | null
    // The `chsub` of `wireId` went out (it can need a `chunsub`).
    sent: boolean
    // The `chready` of `wireId` came.
    live: boolean
    // 'open', 'ended' (the server or the connection ended it; `onClose` runs once), or 'closed' (the app closed it: no
    // handler runs after that).
    state: 'open' | 'ended' | 'closed'
    // The publishes that wait in the send queue: a close of the socket or of the handle rejects them.
    readonly waiting: Set<(error: FerrobaseError) => void>
}

/** The channels of one connection. */
export interface Channels {
    open(name: string, key: string | null, handlers: ChannelHandlers): ChannelHandle
    /** A handle for a connection that is closed for good: `onClose` gets `failure` after the call returns. */
    failed(handlers: ChannelHandlers, failure: FerrobaseError, later: (run: () => void) => void): ChannelHandle
    /** A socket got its `ready`: each open handle sends its `chsub` again. */
    socketReady(): void
    /** The socket closed: each handle waits for the next `ready`, and its waiting publishes reject with `offline`. */
    socketClosed(): void
    /** The connection ended: each handle ends with `error`. */
    endAll(error: FerrobaseError): void
    chready(id: string): void
    chmsg(id: string, message: ChannelMessage): void
    chgap(id: string, dropped: number): void
    chclosed(id: string, error: FerrobaseError): void
    /** An `error` frame with an id: true when it is of a channel subscription (also of one that ended). */
    error(id: string, error: FerrobaseError): boolean
}

let utf8: TextEncoder | undefined

function jsonBytes(text: string): number {
    if (text.length * 3 <= MAX_CHANNEL_MESSAGE_BYTES) {
        return text.length
    }
    utf8 ??= new TextEncoder()
    return utf8.encode(text).length
}

export function createChannels(port: ChannelPort): Channels {
    const handles = new Set<LiveChannel>()
    const byWire = new Map<string, LiveChannel>()

    // Runs a handler of `entry` unless the app closed it before the handler's turn.
    function deliver(entry: LiveChannel, run: () => void) {
        port.callHandler(() => {
            if (entry.state !== 'closed') {
                run()
            }
        })
    }

    function rejectWaiting(entry: LiveChannel, error: FerrobaseError) {
        for (const reject of [...entry.waiting]) {
            reject(error)
        }
        entry.waiting.clear()
    }

    function forgetWire(entry: LiveChannel) {
        if (entry.wireId !== null) {
            byWire.delete(entry.wireId)
        }
        entry.wireId = null
        entry.sent = false
        entry.live = false
    }

    function sendChsub(entry: LiveChannel) {
        const wireId = port.newId(CHANNEL_ID_PREFIX)
        forgetWire(entry)
        entry.wireId = wireId
        byWire.set(wireId, entry)
        port.sendPaced(() => {
            if (entry.wireId !== wireId || entry.state !== 'open') {
                return null
            }
            entry.sent = true
            return JSON.stringify({ t: 'chsub', id: wireId, channel: entry.channel })
        })
    }

    function end(entry: LiveChannel, error: FerrobaseError) {
        if (entry.state !== 'open') {
            return
        }
        entry.state = 'ended'
        handles.delete(entry)
        forgetWire(entry)
        rejectWaiting(entry, new FerrobaseError('not_subscribed', 'The channel subscription ended before the publish went out'))
        const onClose = entry.handlers.onClose
        if (onClose !== undefined) {
            deliver(entry, () => onClose(error))
        }
    }

    function publish(entry: LiveChannel, data: unknown): Promise<void> {
        if (entry.state !== 'open') {
            return Promise.reject(new FerrobaseError('not_subscribed', 'The channel subscription is closed'))
        }
        const wireId = entry.wireId
        if (!port.ready() || wireId === null || !entry.live) {
            return Promise.reject(new FerrobaseError('offline', 'The channel subscription is not live on a ready socket; wait for onReady'))
        }
        let dataText: string | undefined
        try {
            dataText = JSON.stringify(data ?? null)
        } catch (cause) {
            return Promise.reject(new FerrobaseError('invalid_message', `The data of the publish is not JSON: ${cause instanceof Error ? cause.message : String(cause)}`))
        }
        if (dataText === undefined) {
            return Promise.reject(new FerrobaseError('invalid_message', 'The data of the publish is not JSON'))
        }
        if (jsonBytes(dataText) > MAX_CHANNEL_MESSAGE_BYTES) {
            return Promise.reject(new FerrobaseError('message_too_large', `The JSON text of a channel message has at most ${MAX_CHANNEL_MESSAGE_BYTES} bytes`))
        }
        const text = `{"t":"chpub","id":${JSON.stringify(wireId)},"data":${dataText}}`
        if (port.tooLarge(text)) {
            return Promise.reject(port.frameTooLarge('channel message'))
        }
        return new Promise<void>((resolve, reject) => {
            const waiter = (error: FerrobaseError) => reject(error)
            entry.waiting.add(waiter)
            port.sendPaced(() => {
                if (!entry.waiting.delete(waiter)) {
                    return null
                }
                if (entry.wireId !== wireId || entry.state !== 'open') {
                    reject(new FerrobaseError('offline', 'The socket closed before the publish went out'))
                    return null
                }
                resolve()
                return text
            })
        })
    }

    function close(entry: LiveChannel) {
        if (entry.state === 'closed') {
            return
        }
        const wasOpen = entry.state === 'open'
        entry.state = 'closed'
        handles.delete(entry)
        rejectWaiting(entry, new FerrobaseError('not_subscribed', 'The channel subscription was closed before the publish went out'))
        const { wireId, sent } = entry
        forgetWire(entry)
        // A `chsub` that still waits in the send queue is never sent, and needs no `chunsub`.
        if (wasOpen && wireId !== null && sent && port.ready()) {
            port.sendNow(JSON.stringify({ t: 'chunsub', id: wireId }))
        }
    }

    function handleOf(entry: LiveChannel): ChannelHandle {
        return { publish: (data) => publish(entry, data), close: () => close(entry) }
    }

    return {
        open(name, key, handlers) {
            const entry: LiveChannel = {
                channel: key === null ? name : `${name}:${key}`,
                handlers,
                wireId: null,
                sent: false,
                live: false,
                state: 'open',
                waiting: new Set(),
            }
            handles.add(entry)
            if (port.ready()) {
                sendChsub(entry)
            }
            return handleOf(entry)
        },

        failed(handlers, failure, later) {
            const entry: LiveChannel = { channel: '', handlers, wireId: null, sent: false, live: false, state: 'ended', waiting: new Set() }
            const onClose = handlers.onClose
            if (onClose !== undefined) {
                later(() => deliver(entry, () => onClose(failure)))
            }
            return handleOf(entry)
        },

        socketReady() {
            for (const entry of [...handles]) {
                sendChsub(entry)
            }
        },

        socketClosed() {
            for (const entry of handles) {
                forgetWire(entry)
                rejectWaiting(entry, new FerrobaseError('offline', 'The socket closed before the publish went out'))
            }
        },

        endAll(error) {
            for (const entry of [...handles]) {
                end(entry, error)
            }
        },

        chready(id) {
            const entry = byWire.get(id)
            if (entry === undefined || entry.live) {
                return
            }
            entry.live = true
            const onReady = entry.handlers.onReady
            if (onReady !== undefined) {
                deliver(entry, onReady)
            }
        },

        chmsg(id, message) {
            const entry = byWire.get(id)
            if (entry !== undefined && entry.live) {
                deliver(entry, () => entry.handlers.onMessage(message))
            }
        },

        chgap(id, dropped) {
            const entry = byWire.get(id)
            const onGap = entry?.handlers.onGap
            if (entry !== undefined && entry.live && onGap !== undefined) {
                deliver(entry, () => onGap(dropped))
            }
        },

        chclosed(id, error) {
            const entry = byWire.get(id)
            if (entry !== undefined) {
                end(entry, error)
            }
        },

        error(id, error) {
            const entry = byWire.get(id)
            if (entry === undefined) {
                // An error of a channel subscription that ended (a publish that was in flight at the close) is nothing.
                return id.startsWith(CHANNEL_ID_PREFIX)
            }
            if (entry.live) {
                if (PUBLISH_ERROR_CODES.has(error.code)) {
                    const onPublishError = entry.handlers.onPublishError
                    if (onPublishError !== undefined) {
                        deliver(entry, () => onPublishError(error))
                    }
                    return true
                }
                end(entry, error)
                return true
            }
            // No `chready` yet: the error refuses the `chsub`. The message rate is not an end: the `chsub` goes again, with a
            // new id, after the wait of the rate, as a `sub` does.
            if (error.code === 'rate_limited') {
                forgetWire(entry)
                port.afterRateRetry(() => {
                    if (entry.state === 'open' && entry.wireId === null && port.ready()) {
                        sendChsub(entry)
                    }
                })
                return true
            }
            end(entry, error)
            return true
        },
    }
}
