// Change signals (protocol 9): the server says that a commit changed a watched collection, with no row data.
// `connection.watch()` starts a watch; this module keeps the state of each one across sockets, as `channel.ts` does for
// channels. A reconnect replays no signal: at each `ready` the connection sends a new `watch`, with a new id, and the first
// `watching` of that socket reports every accepted name as changed.

import type { FerrobaseError, RefusedWatch } from './protocol.ts'

/** What a watch calls. No handler runs after the result of `watch()` was called. A handler that throws is reported as `handler_failed`. */
export interface WatchHandlers {
    /**
     * Names of the watch with a commit in the last window of the server. It also gets every accepted name one time after a
     * reconnect, and at the first answer of a watch that was made while the socket was down or that the message rate
     * refused: a commit in such a gap gives no signal.
     */
    onChange(collections: string[]): void
    /** Names that the server does not watch (`not_allowed`, `unknown_collection`), at the first `watching` of each socket. */
    onRefused?(refused: RefusedWatch[]): void
    /**
     * The server refused the whole watch (`too_many_subscriptions`, `insufficient_scope`, `invalid_message`), or the
     * connection ended (`closed`, or the error that stopped it). It runs once, and the watch ends.
     */
    onError?(error: FerrobaseError): void
}

/** What the watches need of their connection. */
export interface WatchPort {
    /** A socket is open and its `ready` came. */
    ready(): boolean
    /** A new wire id with the prefix. */
    newId(prefix: string): string
    /** Puts a frame in the paced send queue; `prepare` gives its text when it goes out, or null to drop it. */
    sendPaced(prepare: () => string | null): void
    /** Sends a frame at once (a frame that takes no token of the rate). */
    sendNow(text: string): void
    /** Runs a handler of the app by the rules of the connection (never inside a call of the app; a throw is reported). */
    callHandler(run: () => void): void
    /** Runs `then` after the wait of a `rate_limited` refusal, unless the socket closes first. */
    afterRateRetry(then: () => void): void
}

/** The prefix of the wire ids of watches. */
export const WATCH_ID_PREFIX = 'v'

interface LiveWatch {
    readonly collections: readonly string[]
    readonly handlers: WatchHandlers
    // The id of the current `watch` on the wire; null when none is sent on this socket.
    wireId: string | null
    // The `watch` of `wireId` went out (it can need an `unwatch`).
    sent: boolean
    // The `watching` of `wireId` came.
    answered: boolean
    // Time passed with no watch on the server (no socket, or a refusal for rate): the next `watching` reports every accepted name.
    missed: boolean
    // 'open', 'ended' (the server or the connection ended it), or 'closed' (the app ended it: no handler runs after that).
    state: 'open' | 'ended' | 'closed'
}

/** The watches of one connection. */
export interface Watches {
    /** Starts a watch; the result ends it. */
    open(collections: readonly string[], handlers: WatchHandlers): () => void
    /** A watch of a connection that is closed for good: `onError` gets `failure` after the call returns. */
    failed(handlers: WatchHandlers, failure: FerrobaseError, later: (run: () => void) => void): () => void
    /** A socket got its `ready`: each open watch sends its `watch` again. */
    socketReady(): void
    /** The socket closed: each watch waits for the next `ready`. */
    socketClosed(): void
    /** The connection ended: each watch ends with `error`. */
    endAll(error: FerrobaseError): void
    watching(id: string, refused: RefusedWatch[]): void
    changed(id: string, collections: string[]): void
    /** An `error` frame with an id: true when it is of a watch (also of one that ended). */
    error(id: string, error: FerrobaseError): boolean
}

export function createWatches(port: WatchPort): Watches {
    const watches = new Set<LiveWatch>()
    const byWire = new Map<string, LiveWatch>()

    // Runs a handler of `entry` unless the app ended it before the handler's turn.
    function deliver(entry: LiveWatch, run: () => void) {
        port.callHandler(() => {
            if (entry.state !== 'closed') {
                run()
            }
        })
    }

    function forgetWire(entry: LiveWatch) {
        if (entry.wireId !== null) {
            byWire.delete(entry.wireId)
        }
        entry.wireId = null
        entry.sent = false
        entry.answered = false
    }

    function sendWatch(entry: LiveWatch) {
        const wireId = port.newId(WATCH_ID_PREFIX)
        forgetWire(entry)
        entry.wireId = wireId
        byWire.set(wireId, entry)
        port.sendPaced(() => {
            if (entry.wireId !== wireId || entry.state !== 'open') {
                return null
            }
            entry.sent = true
            return JSON.stringify({ t: 'watch', id: wireId, collections: entry.collections })
        })
    }

    function end(entry: LiveWatch, error: FerrobaseError) {
        if (entry.state !== 'open') {
            return
        }
        entry.state = 'ended'
        watches.delete(entry)
        forgetWire(entry)
        const onError = entry.handlers.onError
        if (onError !== undefined) {
            deliver(entry, () => onError(error))
        }
    }

    function close(entry: LiveWatch) {
        if (entry.state === 'closed') {
            return
        }
        const wasOpen = entry.state === 'open'
        entry.state = 'closed'
        watches.delete(entry)
        const { wireId, sent } = entry
        forgetWire(entry)
        // A `watch` that still waits in the send queue is never sent, and needs no `unwatch`.
        if (wasOpen && wireId !== null && sent && port.ready()) {
            port.sendNow(JSON.stringify({ t: 'unwatch', id: wireId }))
        }
    }

    function newWatch(collections: readonly string[], handlers: WatchHandlers, state: LiveWatch['state']): LiveWatch {
        // The server counts a name one time; the app's array can change after the call.
        return { collections: [...new Set(collections)], handlers, wireId: null, sent: false, answered: false, missed: false, state }
    }

    return {
        open(collections, handlers) {
            const entry = newWatch(collections, handlers, 'open')
            watches.add(entry)
            entry.missed = !port.ready()
            if (!entry.missed) {
                sendWatch(entry)
            }
            return () => close(entry)
        },

        failed(handlers, failure, later) {
            const entry = newWatch([], handlers, 'ended')
            const onError = handlers.onError
            if (onError !== undefined) {
                later(() => deliver(entry, () => onError(failure)))
            }
            return () => close(entry)
        },

        socketReady() {
            for (const entry of [...watches]) {
                sendWatch(entry)
            }
        },

        socketClosed() {
            for (const entry of watches) {
                entry.missed = true
                forgetWire(entry)
            }
        },

        endAll(error) {
            for (const entry of [...watches]) {
                end(entry, error)
            }
        },

        watching(id, refused) {
            const entry = byWire.get(id)
            if (entry === undefined || entry.answered) {
                return
            }
            entry.answered = true
            const onRefused = entry.handlers.onRefused
            if (refused.length > 0 && onRefused !== undefined) {
                deliver(entry, () => onRefused(refused))
            }
            if (!entry.missed) {
                return
            }
            entry.missed = false
            const names = new Set(refused.map((name) => name.collection))
            const accepted = entry.collections.filter((name) => !names.has(name))
            if (accepted.length > 0) {
                deliver(entry, () => entry.handlers.onChange(accepted))
            }
        },

        changed(id, collections) {
            const entry = byWire.get(id)
            if (entry !== undefined) {
                deliver(entry, () => entry.handlers.onChange(collections))
            }
        },

        error(id, error) {
            const entry = byWire.get(id)
            if (entry === undefined) {
                return id.startsWith(WATCH_ID_PREFIX)
            }
            // The message rate is not an end: the `watch` goes again, with a new id, after the wait of the rate.
            if (!entry.answered && error.code === 'rate_limited') {
                entry.missed = true
                forgetWire(entry)
                port.afterRateRetry(() => {
                    if (entry.state === 'open' && entry.wireId === null && port.ready()) {
                        sendWatch(entry)
                    }
                })
                return true
            }
            end(entry, error)
            return true
        },
    }
}
