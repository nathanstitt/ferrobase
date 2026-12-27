// The storage interface of the offline write queue (sync 2c spec, section 8). The adapters: memory-queue.ts (tests and a
// platform with no storage), sqlite-queue.ts (native), idb-queue.ts (web). This module imports nothing from npm: the
// browser bundle of the storage tests reads it with no `node_modules`.

import type { WriteOp } from './protocol.ts'

/** The version of the stored format. It is in the name of each store. */
export const QUEUE_FORMAT = 1

/** The store keeps at most this many refused writes; `settle` deletes the oldest above it. */
export const MAX_REFUSED = 100

export interface QueueScope {
    server: string
    user: string
}

/** One mutation of a TanStack DB transaction, as an entry keeps it to show the change again. */
export interface StoredMutation {
    /** The collection's address on the wire. */
    collection: string
    type: 'insert' | 'update' | 'delete'
    key: string
    modified: Record<string, unknown>
    original: Record<string, unknown>
    changes: Record<string, unknown>
}

export interface NewEntry {
    key: string
    /** The JSON text of the `ops` of the frame. */
    ops: string
    /** The JSON text of a `StoredMutation[]`. */
    mutations: string
    createdAt: number
    sentUnder: number | null
    bytes: number
}

export interface StoredEntry extends NewEntry {
    n: number
    owner: string
    /**
     * Null, or the code of a wait (`rate_limited` or a transient code) that the server gave this entry while a later
     * entry of the same owner was on the wire with no answer: the later one may be applied, so after a restart this
     * entry ends as overtaken with that code (spec section 7, the overtaken rule; `markHeld`). `add` stores null.
     */
    heldFor: string | null
}

export interface StoredLimits {
    maxFrameBytes: number
    writeKeyRetentionSeconds: number
}

/** A queued write that the server refused (`connection.queue.refused()`, `onRefused`). `createdAt` is the device's clock at the write, `refusedAt` at the refusal (ms). */
export interface RefusedWrite {
    /** The write key: the argument of `dismiss`. */
    key: string
    ops: WriteOp[]
    code: string
    message: string
    /** The field at fault, when the server named one (`invalid_row`, `rejected`, `conflict` of a unique index on one field): a form shows the error at that field. */
    field?: string
    /** The app's code of a `rejected` write (`reject(code, ...)` of server code). */
    reason?: string
    createdAt: number
    refusedAt: number
}

export interface QueueNotice {
    code: 'queue_unavailable' | 'queue_format' | 'queue_purged'
    entries: number
}

/**
 * Where the offline write queue keeps its entries (spec section 8). The package gives `indexedDbQueue()` (web),
 * `sqliteQueue(open)` from `@ferrobase/client/sqlite-queue` (native) and `memoryQueue()` (tests). An app can give its
 * own: an object with `open` is enough.
 */
export interface QueueStorage {
    /** Opens the store of one server and one user for `owner`. Deletes the stores of other users of that server that no open owner holds. */
    open(scope: QueueScope, owner: string): Promise<QueueStore>
    /**
     * Ends what the storage object keeps open while no store of it is open (the SQL adapter: its index connection;
     * memory and IndexedDB: nothing), after the operations that wait. It does not close an open store. A later `open`
     * opens it again. Optional: a storage that keeps nothing open has none. The connection calls it after `close()` and
     * `signOut()`.
     */
    close?(): Promise<void>
}

/** A local Yjs document as a store keeps it (2d spec section 13.1). */
export interface StoredDocument {
    /** The document id. */
    id: string
    /** The merged state: a Yjs update of version 1. */
    state: Uint8Array
    /** The local updates that the server has not acknowledged, merged; empty when there are none. */
    unacked: Uint8Array
    /** True when the entry is the only copy (spec section 13.4): the server holds no such document, or refused it. */
    recoverable: boolean
    /** True when the server refused an update of the document for good. */
    refused: boolean
}

/** The documents of one scope. `deleteDatabase`, the file delete of a sign-out and a change of user take them too. */
export interface DocumentTable {
    get(id: string): Promise<StoredDocument | null>
    /**
     * Reads the entry `id` and writes what `next` gives for it, in one transaction, so that no other writer comes
     * between. Null deletes the entry. `next` is synchronous and has no side effect.
     */
    change(id: string, next: (old: StoredDocument | null) => StoredDocument | null): Promise<void>
    /** The entries with `recoverable`, by id. */
    recoverable(): Promise<StoredDocument[]>
}

export interface QueueStore {
    readonly mode: 'persistent' | 'memory'
    /** The local Yjs documents of the scope. */
    readonly documents: DocumentTable
    /** What the open found: a store of another format or of another user that it deleted (only with entries), or no usable storage. */
    readonly notices: readonly QueueNotice[]
    /** False when the platform can delete the store under storage pressure; null when unknown. */
    durable(): Promise<boolean | null>
    /**
     * Every entry of this owner, and of each other owner that is not living (they become this owner's). An entry that
     * became this owner's while the load ran can come in the load and also through `onAdopted`: the caller takes each
     * `n` once (the queue core does).
     */
    load():Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }>
    add(entry: NewEntry): Promise<number>
    /**
     * Stores `sentUnder` of the entries `ns` where it is null (their frames leave now). Null clears it (their frames
     * did not leave: the socket closed during the step). A number that is gone is nothing.
     */
    markSent(ns: number[], sentUnder: number | null): Promise<void>
    /** Stores `heldFor` of the entry `n` (null clears it). A number that is gone is nothing. */
    markHeld(n: number, heldFor: string | null): Promise<void>
    /**
     * The order over owners (spec decision 33, corrections 21 to 23). Resolves when the scope holds no entry of a LIVING
     * other owner with a number below `n`. For each other owner of such entries that is not living (web: a NEW Web Lock
     * request for its lock is granted; memory and SQL: its store is not open, or it closes while this call waits), all
     * entries of that owner become this owner's AT ONCE: the ones below `n` go to `adopted` (in `n` order) at that moment,
     * before the call waits for any living owner; the ones at or above `n` go to the `onAdopted` listeners (in `n` order).
     * It also resolves when the older entries of a living owner leave the scope (their owner settled them). When this
     * store closes, a waiting call rejects with an `Error`.
     */
    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void): Promise<void>
    /** Resolves with the refused writes that it deleted above `MAX_REFUSED`, oldest first (empty when none). */
    settle(n: number, refused: RefusedWrite | null): Promise<RefusedWrite[]>
    dismiss(key: string): Promise<void>
    setLimits(limits: StoredLimits): Promise<void>
    onAdopted(listener: (entries: StoredEntry[]) => void): () => void
    /**
     * Marks the scope to be deleted at its next open. A sign-out marks it before `destroy`, so that a delete that fails
     * leaves no entry that a later open sends: the queue core reads `clearPending` after each open, and deletes the scope
     * before it loads an entry.
     */
    markClear(): Promise<void>
    /** True when `markClear` marked the scope and the scope was not deleted since. */
    clearPending(): Promise<boolean>
    destroy(): Promise<void>
    close(): void
}
