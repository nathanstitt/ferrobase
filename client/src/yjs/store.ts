// The local Yjs store (2d spec sections 13.1 and 13.4) on the documents of a queue store. A save merges the state with
// the stored one, so that a second writer of the document (another tab) drops nothing; a load compacts it.

import * as Y from 'yjs'
import type { DocumentTable } from '../queue-storage.ts'

/** A document of the local store. */
export interface LocalDocument {
    state: Uint8Array
    unacked: Uint8Array
    /** `gone`: the server holds no such document, and this is the only copy. */
    kind: 'live' | 'gone'
}

/** A document that the app can export, merge into another one, or discard. */
export interface RecoverableDocument {
    id: string
    state: Uint8Array
    kind: 'gone' | 'refused'
}

export interface YjsStore {
    load(id: string): Promise<LocalDocument | null>
    /** Keeps the state of the document; the mark of a gone document stays. */
    save(id: string, state: Uint8Array, unacked: Uint8Array): Promise<void>
    /** Keeps the state as recoverable work: the server holds no such document. */
    markGone(id: string, state: Uint8Array, unacked: Uint8Array): Promise<void>
    /** Ends the mark: the server holds the document again. */
    revive(id: string): Promise<void>
    recoverable(): Promise<RecoverableDocument[]>
    /** Deletes the recoverable entry `id`; a live entry stays. */
    discard(id: string): Promise<void>
}

function compact(state: Uint8Array): Uint8Array {
    const doc = new Y.Doc()
    Y.applyUpdate(doc, state)
    const whole = Y.encodeStateAsUpdate(doc)
    doc.destroy()
    return whole
}

export function createYjsStore(table: DocumentTable): YjsStore {
    const keep = (id: string, state: Uint8Array, unacked: Uint8Array, gone: boolean) =>
        table.change(id, (old) => ({
            id,
            state: old === null ? state : Y.mergeUpdates([old.state, state]),
            unacked,
            recoverable: gone || (old?.recoverable ?? false),
        }))
    return {
        async load(id) {
            let found: LocalDocument | null = null
            await table.change(id, (old) => {
                if (old === null) return null
                const next = { ...old, state: compact(old.state) }
                found = { state: next.state, unacked: next.unacked, kind: next.recoverable ? 'gone' : 'live' }
                return next
            })
            return found
        },
        save: (id, state, unacked) => keep(id, state, unacked, false),
        markGone: (id, state, unacked) => keep(id, state, unacked, true),
        revive: (id) => table.change(id, (old) => (old === null ? null : { ...old, recoverable: false })),
        async recoverable() {
            return (await table.recoverable()).map(({ id, state }) => ({ id, state, kind: 'gone' }))
        },
        discard: (id) => table.change(id, (old) => (old?.recoverable === false ? old : null)),
    }
}
