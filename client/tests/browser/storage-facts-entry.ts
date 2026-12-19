// The functions that the storage facts tests (e2e/storage/facts.spec.ts, locks.spec.ts) call in a page. e2e/storage/serve.ts bundles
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

// The Web Locks and BroadcastChannel facts (e2e/storage/locks.spec.ts).

/** A random id of this document. A page that shows the same id after `goBack()` is the same document. */
const thisDocument = crypto.randomUUID()

/**
 * The `persisted` value of each `pageshow` event of this document, in order. Each event is also a console message
 * `pageshow <persisted> <document id>`, on which a test waits: a page that the back/forward cache restores has no
 * `load` event.
 */
const pageShows: boolean[] = []
addEventListener('pageshow', (event) => {
    pageShows.push(event.persisted)
    console.debug(`pageshow ${event.persisted} ${thisDocument}`)
})

/** The names of the locks whose callback runs in this document (the page's own view, not the browser's). */
const holding = new Set<string>()

function holdIn(name: string, mode: LockMode): Promise<'held'> {
    return new Promise<'held'>((resolve, reject) => {
        navigator.locks
            .request(name, { mode }, () => {
                holding.add(name)
                resolve('held')
                // The callback never ends: the page keeps the lock for its whole life.
                return new Promise<never>(() => undefined)
            })
            .catch(reject)
    })
}

/** Takes the exclusive lock `name` and keeps it for the life of the page. Resolves when the lock is granted. */
export function hold(name: string): Promise<'held'> {
    return holdIn(name, 'exclusive')
}

/** Takes the shared lock `name` and keeps it for the life of the page. Resolves when the lock is granted. */
export function holdShared(name: string): Promise<'held'> {
    return holdIn(name, 'shared')
}

/** Asks for the exclusive lock `name` with `ifAvailable`; true when it was granted (it is released at once). */
export function tryLock(name: string): Promise<boolean> {
    return navigator.locks.request(name, { ifAvailable: true }, (lock) => lock !== null)
}

/** A queued request for the exclusive lock `name`. Resolves when it is granted, and releases the lock. */
export function waitLock(name: string): Promise<'granted'> {
    return navigator.locks.request(name, () => 'granted' as const)
}

/** The names of the held locks of the origin, from `navigator.locks.query()`, sorted. */
export async function heldLocks(): Promise<string[]> {
    const snapshot = await navigator.locks.query()
    return (snapshot.held ?? []).flatMap((lock) => (lock.name === undefined ? [] : [lock.name])).sort()
}

/** The names of the locks whose callback runs in this document, sorted (the page's own view). */
export function heldHere(): string[] {
    return [...holding].sort()
}

/**
 * What a page knows after a navigation back: its document id, the `persisted` value of each `pageshow` event, and, in
 * Chromium, the reasons why the back/forward cache did not restore the page (null where the browser has no such API).
 */
export function documentState(): { id: string; pageShows: boolean[]; notRestoredReasons: string | null } {
    const [navigation] = performance.getEntriesByType('navigation')
    const reasons = navigation !== undefined && 'notRestoredReasons' in navigation ? navigation.notRestoredReasons : null
    return {
        id: thisDocument,
        pageShows: [...pageShows],
        notRestoredReasons: reasons === null || reasons === undefined ? null : JSON.stringify(reasons),
    }
}

const ballasts: Uint8Array[] = []

/** Keeps `bytes` of written memory for the life of the page: a mark that makes the page's process the largest. */
export function ballast(bytes: number): void {
    ballasts.push(new Uint8Array(bytes).fill(1))
}

/** `document.visibilityState` of the page. */
export function visibility(): DocumentVisibilityState {
    return document.visibilityState
}

interface Listener {
    channel: BroadcastChannel
    messages: string[]
    waiters: { count: number; resolve: (messages: string[]) => void }[]
    /** The pages whose hello this page received. */
    peers: Set<string>
    peerWaiters: { count: number; resolve: () => void }[]
}

const listeners = new Map<string, Listener>()

// The start of a hello of the handshake (`ready`). A hello is not a message of the test: `heard` does not count it.
const HELLO = '\u0000hello:'

/**
 * Opens the `BroadcastChannel` `channel` in this page and keeps each text message that it receives.
 *
 * A new channel object is not at once known to the other pages: WebKit sends its registration to the network process
 * with no answer, on the connection of this page, so a message that another page posts at the same time can reach the
 * network process first and is lost to this page (seen once in CI). A post of a page goes after its own registration on
 * its own connection. So the channel posts a hello when it opens, and posts its hello again the first time it hears the
 * hello of another page: for each two pages, the hello of the one that registered later reaches the other one, and the
 * answer reaches the first one. `ready` waits for that, with no timer.
 */
export function listen(channel: string): void {
    if (listeners.has(channel)) throw new Error(`the page listens on ${channel} already`)
    const self = crypto.randomUUID()
    const listener: Listener = { channel: new BroadcastChannel(channel), messages: [], waiters: [], peers: new Set(), peerWaiters: [] }
    listener.channel.onmessage = (event: MessageEvent<string>) => {
        if (event.data.startsWith(HELLO)) {
            const peer = event.data.slice(HELLO.length)
            if (listener.peers.has(peer)) return
            listener.peers.add(peer)
            listener.channel.postMessage(`${HELLO}${self}`)
            const done = listener.peerWaiters.filter((waiter) => listener.peers.size >= waiter.count)
            listener.peerWaiters = listener.peerWaiters.filter((waiter) => listener.peers.size < waiter.count)
            for (const waiter of done) waiter.resolve()
            return
        }
        listener.messages.push(event.data)
        const done = listener.waiters.filter((waiter) => listener.messages.length >= waiter.count)
        listener.waiters = listener.waiters.filter((waiter) => listener.messages.length < waiter.count)
        for (const waiter of done) waiter.resolve([...listener.messages])
    }
    listeners.set(channel, listener)
    listener.channel.postMessage(`${HELLO}${self}`)
}

/** Resolves when the page got the hello of `count` other pages on `channel`: each of them gets the later posts of this page. */
export function ready(channel: string, count: number): Promise<void> {
    const listener = listeners.get(channel)
    if (listener === undefined) return Promise.reject(new Error(`the page does not listen on ${channel}`))
    if (listener.peers.size >= count) return Promise.resolve()
    return new Promise((resolve) => listener.peerWaiters.push({ count, resolve }))
}

/** Resolves when the page received `count` messages on `channel` (at once for 0), with all the messages so far. */
export function heard(channel: string, count: number): Promise<string[]> {
    const listener = listeners.get(channel)
    if (listener === undefined) return Promise.reject(new Error(`the page does not listen on ${channel}`))
    if (listener.messages.length >= count) return Promise.resolve([...listener.messages])
    return new Promise((resolve) => listener.waiters.push({ count, resolve }))
}

/** Posts `text` on `channel` with the page's own channel object (the one that `listen` made). */
export function say(channel: string, text: string): void {
    const listener = listeners.get(channel)
    if (listener === undefined) throw new Error(`the page does not listen on ${channel}`)
    listener.channel.postMessage(text)
}

/** The resources that this page keeps open for its whole life (each can change the back/forward cache's decision). */
const kept: Array<WebSocket | IDBDatabase | BroadcastChannel> = []
/** The resources of `kept` that the browser closed (a `close` event of the WebSocket or of the IndexedDB connection). */
const closedByBrowser: string[] = []

/**
 * Opens one resource that the queue keeps while a page lives, and keeps it open: `websocket` (to `/ws` of the page's
 * server), `indexeddb` (a connection of the database `db`), `broadcastchannel` (a channel object with a listener).
 * Resolves when the resource is open.
 */
export async function keepOpen(resource: 'websocket' | 'indexeddb' | 'broadcastchannel', name: string): Promise<'open'> {
    if (resource === 'websocket') {
        const socket = new WebSocket(`ws://${location.host}/ws`)
        await new Promise<void>((resolve, reject) => {
            socket.onopen = () => resolve()
            socket.onerror = () => reject(new Error('the WebSocket did not open'))
        })
        socket.onclose = () => closedByBrowser.push('websocket')
        kept.push(socket)
    } else if (resource === 'indexeddb') {
        const database = await open(name)
        database.onclose = () => closedByBrowser.push('indexeddb')
        kept.push(database)
    } else {
        const channel = new BroadcastChannel(name)
        channel.onmessage = () => undefined
        kept.push(channel)
    }
    return 'open'
}

/** The resources of this page that the browser closed, and the `readyState` of each WebSocket that the page keeps. */
export function keptState(): { closed: string[]; websockets: number[] } {
    const websockets = kept.flatMap((each) => (each instanceof WebSocket ? [each.readyState] : []))
    return { closed: [...closedByBrowser], websockets }
}

/** The page's secure context, Web Locks, and the persistence of its storage (null where `navigator.storage` is missing). */
export async function context(): Promise<{ secure: boolean; locks: boolean; persisted: boolean | null }> {
    const persisted = 'storage' in navigator ? await navigator.storage.persisted() : null
    return { secure: isSecureContext, locks: 'locks' in navigator, persisted }
}
