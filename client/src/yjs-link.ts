// What `connect` and `@ferrobase/client/yjs` need of each other. The root of the package imports no `yjs` (plan 2d-3,
// ruling 21): the subpath installs the Yjs documents here, and `connection.yjs` gives them. This module imports no `yjs`.

import type { FerrobaseError, ReadyUser, WireLimits } from './protocol.ts'
import type { DocumentTable } from './queue-storage.ts'

/** What the Yjs documents use of their connection. */
export interface YjsPort {
    /** The limits and the user of the `ready` of the current socket, or null with no ready socket. */
    ready(): { limits: WireLimits; user: ReadyUser } | null
    /**
     * The user of the last `ready`, also while the socket is closed; null before the first one, and from a change of the
     * user until the next `ready`.
     */
    user(): string | null
    /** Why the connection stopped for good, or null. */
    failure(): FerrobaseError | null
    /** Sends a binary frame on the ready socket; does nothing with none. */
    send(frame: Uint8Array<ArrayBuffer>): void
    now(): number
    report(error: FerrobaseError): void
    /** The documents of the offline queue's store; null for a connection with no queue. */
    documents(): DocumentTable | null
    /**
     * For offline creation: resolves when the queue has loaded and no write that inserts a row with the value
     * `documentId` waits for its answer. Null when that holds already.
     */
    pendingInsert(documentId: string): Promise<void> | null
}

/** What the connection tells the Yjs documents. */
export interface YjsSink {
    /** The `ready` of a new socket came. */
    ready(): void
    /** A binary frame came. */
    frame(bytes: Uint8Array): void
    socketClosed(): void
    /** The connection goes on with another user (an impersonation started or ended). */
    userChanged(): void
    /** The connection stopped for good. */
    stopped(error: FerrobaseError): void
}

export interface YjsFeature {
    sink: YjsSink
    /** The members of `connection.yjs`. */
    api: object
}

let install: ((port: YjsPort) => YjsFeature) | null = null

/** Called by `@ferrobase/client/yjs` when it is imported. */
export function installYjs(feature: (port: YjsPort) => YjsFeature): void {
    install = feature
}

/** The Yjs side of one connection: it is made at the first use of `connection.yjs`. */
export function createYjsSlot(port: YjsPort): { api(): object; sink(): YjsSink | null } {
    let feature: YjsFeature | null = null
    return {
        api() {
            feature ??= install?.(port) ?? null
            return feature?.api ?? {}
        },
        sink: () => feature?.sink ?? null,
    }
}
