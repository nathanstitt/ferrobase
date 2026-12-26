// The documents of a scope in IndexedDB: the object store `yjs` of the queue's database (2d spec section 13.1). This
// module imports nothing from npm: the queue storage of a browser imports it.

import type { DocumentTable, StoredDocument } from '../queue-storage.ts'

/** The object store of the documents, from version 2 of the queue's database. */
export const DOCUMENT_STORE = 'yjs'

/** Runs `body` on the object store in one transaction, and resolves after the commit. */
export type DocumentTransaction = <T>(mode: IDBTransactionMode, body: (store: IDBObjectStore) => Promise<T>) => Promise<T>

function request<T>(req: IDBRequest<T>): Promise<T> {
    return new Promise((resolve, reject) => {
        req.onsuccess = () => resolve(req.result)
        req.onerror = () => reject(req.error ?? new Error('an IndexedDB request failed with no error'))
    })
}

function toDocument(value: unknown): StoredDocument {
    if (typeof value === 'object' && value !== null && 'id' in value && 'state' in value && 'unacked' in value && 'recoverable' in value && 'refused' in value) {
        const { id, state, unacked, recoverable, refused } = value
        const flags = typeof recoverable === 'boolean' && typeof refused === 'boolean'
        if (typeof id === 'string' && state instanceof Uint8Array && unacked instanceof Uint8Array && flags) {
            return { id, state, unacked, recoverable, refused }
        }
    }
    throw new Error('the queue store holds a document of another form')
}

export function idbDocuments(transaction: DocumentTransaction): DocumentTable {
    const read = async (store: IDBObjectStore, id: string) => {
        const found: unknown = await request(store.get(id))
        return found === undefined ? null : toDocument(found)
    }
    return {
        get: (id) => transaction('readonly', (store) => read(store, id)),
        change: (id, next) =>
            transaction('readwrite', async (store) => {
                const changed = next(await read(store, id))
                if (changed === null) store.delete(id)
                else store.put(changed)
            }),
        // The ids are the key path, so `getAll` gives them in order.
        recoverable: () => transaction('readonly', async (store) => (await request(store.getAll())).map(toDocument).filter((each) => each.recoverable)),
    }
}
