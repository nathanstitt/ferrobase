// The functions that the storage facts tests (e2e/storage/facts.spec.ts) call in a page. e2e/storage/serve.ts bundles
// this file with esbuild as the global `ferrobaseTest`; a test calls `page.evaluate(() => ferrobaseTest.<name>(...))`.
// Each function returns JSON. A page opens each database one time and keeps the connection until the page closes, as
// the queue does: two pages of one origin then hold two connections of one database at the same time.

const MIB = 1_048_576

const connections = new Map<string, Promise<IDBDatabase>>()

function open(db: string): Promise<IDBDatabase> {
    const known = connections.get(db)
    if (known !== undefined) return known
    const opened = new Promise<IDBDatabase>((resolve, reject) => {
        const request = indexedDB.open(db, 1)
        request.onupgradeneeded = () => {
            request.result.createObjectStore('entries', { keyPath: 'n', autoIncrement: true })
        }
        request.onsuccess = () => resolve(request.result)
        request.onerror = () => reject(request.error)
        request.onblocked = () => reject(new Error(`the open of ${db} is blocked`))
    })
    connections.set(db, opened)
    return opened
}

/** Runs `body` in one transaction of the store `entries`, with strict durability, and resolves when it completes. */
async function inTransaction<T>(
    db: string,
    mode: IDBTransactionMode,
    body: (store: IDBObjectStore, transaction: IDBTransaction) => () => T
): Promise<T> {
    const database = await open(db)
    return new Promise<T>((resolve, reject) => {
        const transaction = database.transaction('entries', mode, { durability: 'strict' })
        const result = body(transaction.objectStore('entries'), transaction)
        transaction.oncomplete = () => resolve(result())
        transaction.onabort = () => reject(transaction.error ?? new Error('the transaction aborted with no error'))
    })
}

/** Adds one record in a transaction with strict durability; resolves with its key when the transaction completes. */
export function addTo(db: string): Promise<number> {
    return inTransaction(db, 'readwrite', (store) => {
        const request = store.add({ at: 'record' })
        return () => Number(request.result)
    })
}

/** Removes the record with the key `n`. */
export function removeFrom(db: string, n: number): Promise<void> {
    return inTransaction(db, 'readwrite', (store) => {
        store.delete(n)
        return () => undefined
    })
}

/** The keys of all records, in key order. */
export function keys(db: string): Promise<number[]> {
    return inTransaction(db, 'readonly', (store) => {
        const request = store.getAllKeys()
        return () => request.result.map((key) => Number(key))
    })
}

/**
 * The value that a write transaction opened with `durability: 'strict'` reports in `IDBTransaction.durability`, or
 * null where the browser has no such attribute.
 */
export function durabilityOf(db: string): Promise<string | null> {
    return inTransaction(db, 'readwrite', (_store, transaction) => {
        const durability = 'durability' in transaction ? String(transaction.durability) : null
        return () => durability
    })
}

/** The names of the databases of the origin. */
export async function databases(): Promise<string[]> {
    const list = await indexedDB.databases()
    return list.flatMap((info) => (info.name === undefined ? [] : [info.name]))
}

function randomMib(): Uint8Array {
    const bytes = new Uint8Array(MIB)
    // getRandomValues fills at most 65 536 bytes in one call. Random bytes, so that a browser cannot compress them.
    for (let offset = 0; offset < MIB; offset += 65_536) crypto.getRandomValues(bytes.subarray(offset, offset + 65_536))
    return bytes
}

/**
 * Adds records of 1 MiB, each in its own transaction, until `bytes` are added. A failed transaction resolves with the
 * name of the transaction's error.
 */
export async function fill(db: string, bytes: number): Promise<'done' | { name: string }> {
    const database = await open(db)
    for (let added = 0; added < bytes; added += MIB) {
        const failure = await new Promise<{ name: string } | null>((resolve) => {
            const transaction = database.transaction('entries', 'readwrite', { durability: 'strict' })
            transaction.objectStore('entries').add({ at: 'fill', bytes: randomMib() })
            transaction.oncomplete = () => resolve(null)
            transaction.onabort = () => resolve({ name: transaction.error?.name ?? 'no error' })
        })
        if (failure !== null) return failure
    }
    return 'done'
}

/** The page's secure context, Web Locks, and the persistence of its storage (null where `navigator.storage` is missing). */
export async function context(): Promise<{ secure: boolean; locks: boolean; persisted: boolean | null }> {
    const persisted = 'storage' in navigator ? await navigator.storage.persisted() : null
    return { secure: isSecureContext, locks: 'locks' in navigator, persisted }
}
