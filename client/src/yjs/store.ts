// The local Yjs store (2d spec sections 13.1 and 13.4) on the documents of a queue store. A save merges the state with
// the stored one, so that a second writer of the document (another tab) drops nothing; a load compacts it.

import * as Y from 'yjs'
import type { DocumentTable, StoredDocument } from '../queue-storage.ts'

/** A document of the local store. */
export interface LocalDocument {
    state: Uint8Array
    unacked: Uint8Array
    /** `gone`: the server holds no such document. `refused`: it refused an update for good. Each is the only copy. */
    kind: 'live' | 'gone' | 'refused'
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
    /** Keeps the state as recoverable work: the server refused an update of the document for good. */
    markRefused(id: string, state: Uint8Array, unacked: Uint8Array): Promise<void>
    /** Adds the state to the refused entry `id`. False, with no write, when there is none: the app discarded it. */
    updateRefused(id: string, state: Uint8Array, unacked: Uint8Array): Promise<boolean>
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
    // A mark stays until `revive` (gone only) or `discard`.
    const merged = (old: StoredDocument | null, id: string, state: Uint8Array, unacked: Uint8Array, mark: LocalDocument['kind']) => ({
        id,
        state: old === null ? state : Y.mergeUpdates([old.state, state]),
        unacked,
        recoverable: mark !== 'live' || (old?.recoverable ?? false),
        refused: mark === 'refused' || (old?.refused ?? false),
    })
    const keep = (id: string, state: Uint8Array, unacked: Uint8Array, mark: LocalDocument['kind']) =>
        table.change(id, (old) => merged(old, id, state, unacked, mark))
    return {
        async updateRefused(id, state, unacked) {
            let held = false
            // A live entry of another tab stays as it is.
            await table.change(id, (old) => {
                held = old?.refused ?? false
                return held ? merged(old, id, state, unacked, 'refused') : old
            })
            return held
        },
        async load(id) {
            let found: LocalDocument | null = null
            await table.change(id, (old) => {
                if (old === null) return null
                const next = { ...old, state: compact(old.state) }
                const kind = next.refused ? 'refused' : next.recoverable ? 'gone' : 'live'
                found = { state: next.state, unacked: next.unacked, kind }
                return next
            })
            return found
        },
        save: (id, state, unacked) => keep(id, state, unacked, 'live'),
        markGone: (id, state, unacked) => keep(id, state, unacked, 'gone'),
        markRefused: (id, state, unacked) => keep(id, state, unacked, 'refused'),
        revive: (id) => table.change(id, (old) => (old === null ? null : { ...old, recoverable: old.refused })),
        async recoverable() {
            return (await table.recoverable()).map(({ id, state, refused }) => ({ id, state, kind: refused ? 'refused' : 'gone' }))
        },
        discard: (id) => table.change(id, (old) => (old?.recoverable === false ? old : null)),
    }
}
