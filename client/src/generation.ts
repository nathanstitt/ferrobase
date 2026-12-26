// What a client says of its own generation in `hello` (protocol 7), and what it does when the server closes it with 4005.

import type { ClientPlatform, WriteOp } from './protocol.ts'

/** The global that the build defines: the schema version of the server that the build was made for. A script has none. */
declare const __FERROBASE_SCHEMA_VERSION__: string | undefined

/** The `sessionStorage` key of the build that the page reloaded for. */
export const RELOADED_FOR_KEY = 'ferrobase:reloaded-for'

/** The `sessionStorage` key of the writes of a connection with no queue that a close 4005 cut. */
export const INFLIGHT_WRITES_KEY = 'ferrobase:inflight-writes'

type SessionStorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

/** The schema version that the build defines, or null. */
export function builtSchemaVersion(): string | null {
    return typeof __FERROBASE_SCHEMA_VERSION__ === 'string' ? __FERROBASE_SCHEMA_VERSION__ : null
}

/** True in React Native, whose `navigator.product` is `ReactNative`. */
function isReactNative(): boolean {
    return (globalThis as { navigator?: { product?: string } }).navigator?.product === 'ReactNative'
}

/**
 * `value` when the server accepts it in `hello` (1 to 128 printable ASCII characters), else null: a bad value must not
 * make a `hello` that the server refuses, and that the client could never recover from.
 */
export function sendableBuild(value: string | null | undefined): string | null {
    return typeof value === 'string' && /^[\x20-\x7e]{1,128}$/.test(value) ? value : null
}

/** The web build id: the content of the meta tag `ferrobase-build` that the server writes into each HTML answer, or null. */
export function pageBuild(): string | null {
    const page = (globalThis as { document?: { querySelector?: (selector: string) => { getAttribute(name: string): string | null } | null } }).document
    return sendableBuild(page?.querySelector?.('meta[name="ferrobase-build"]')?.getAttribute('content'))
}

/** `web` in a page, null in React Native (the app names its platform) and in a script (the server checks nothing). */
export function pagePlatform(): ClientPlatform | null {
    return isReactNative() || (globalThis as { document?: unknown }).document === undefined ? null : 'web'
}

/** The `sessionStorage` of a page, or null where there is none or the browser refuses it. */
function sessionStorageOf(): SessionStorageLike | null {
    try {
        return (globalThis as { sessionStorage?: SessionStorageLike }).sessionStorage ?? null
    } catch {
        return null
    }
}

/**
 * The default `onStale` of a page: reload it, but only one time for each build. The build that the page reloaded for
 * is in `sessionStorage`; a second close 4005 for the same build (an HTML answer from a cache) must not make a loop.
 * With no `location` or no `sessionStorage` (React Native, a script) it does nothing: the app passes its own `onStale`.
 */
export function reloadOncePerBuild(build: string | null, onError: (cause: unknown) => void): void {
    const location = (globalThis as { location?: { reload?: () => void } }).location
    const storage = sessionStorageOf()
    if (isReactNative() || typeof location?.reload !== 'function' || storage === null) {
        return
    }
    const marker = build ?? ''
    try {
        if (storage.getItem(RELOADED_FOR_KEY) === marker) {
            return
        }
        storage.setItem(RELOADED_FOR_KEY, marker)
    } catch (cause) {
        // No reload: without the marker the page could reload for ever.
        onError(cause)
        return
    }
    location.reload()
}

/**
 * After a `ready`: removes the reload marker when the `ready` proves the page current, so that a later change of the
 * server reloads the page again. The server checks the schema version and the build that `hello` sent, and refuses a
 * stale page before `ready`, so a page from a cache never comes here and the loop guard holds. A page that sent neither
 * field proves nothing, and a `ready` of another schema version than the one the page sent is no proof: the marker stays.
 */
export function clearReloadMarker(sentSchema: string | null, sentBuild: string | null, readySchema: string, onError: (cause: unknown) => void): void {
    if ((sentSchema === null && sentBuild === null) || (sentSchema !== null && sentSchema !== readySchema)) {
        return
    }
    const storage = sessionStorageOf()
    try {
        if (storage !== null && storage.getItem(RELOADED_FOR_KEY) !== null) {
            storage.removeItem(RELOADED_FOR_KEY)
        }
    } catch (cause) {
        onError(cause)
    }
}

/** A write of a connection with no queue that the server may have run: its key and its operations. */
export interface InflightWrite {
    key: string
    ops: WriteOp[]
    /** The `time` of the `ready` that the first send ran under: the age of the key is measured from it. */
    sentUnder: number
}

/** The in-flight writes that the page before the reload left, with the connection that left them. */
export interface InflightWrites {
    url: string
    user: string | null
    writes: InflightWrite[]
}

/** The stored in-flight writes of the server `url`, or null when there are none (or the text is not ours). */
export function loadInflightWrites(url: string): InflightWrites | null {
    const storage = sessionStorageOf()
    if (storage === null) {
        return null
    }
    let parsed: unknown
    try {
        const text = storage.getItem(INFLIGHT_WRITES_KEY)
        parsed = text === null ? null : JSON.parse(text)
    } catch {
        return null
    }
    if (typeof parsed !== 'object' || parsed === null) {
        return null
    }
    const found = parsed as { url?: unknown; user?: unknown; writes?: unknown }
    if (found.url !== url || (found.user !== null && typeof found.user !== 'string') || !Array.isArray(found.writes)) {
        return null
    }
    const writes: InflightWrite[] = []
    for (const entry of found.writes as unknown[]) {
        const item = entry as { key?: unknown; ops?: unknown; sentUnder?: unknown } | null
        if (typeof item?.key === 'string' && Array.isArray(item.ops) && typeof item.sentUnder === 'number') {
            writes.push({ key: item.key, ops: item.ops as WriteOp[], sentUnder: item.sentUnder })
        }
    }
    return { url, user: found.user, writes }
}

/**
 * Removes the kept writes of `user` (null: of any user, for a tab that knows none) from `sessionStorage`: after an
 * account delete no id of the user stays (G147).
 */
export function forgetInflightWritesOf(user: string | null, onError: (cause: unknown) => void): void {
    const storage = sessionStorageOf()
    try {
        const text = storage?.getItem(INFLIGHT_WRITES_KEY) ?? null
        if (text !== null && (user === null || (JSON.parse(text) as { user?: unknown } | null)?.user === user)) {
            storage?.removeItem(INFLIGHT_WRITES_KEY)
        }
    } catch (cause) {
        onError(cause)
    }
}

/** Keeps `stored` in `sessionStorage` (removes the item when it has no write). A full or refusing storage loses the entry (the write then has no second send): `onError` gets the cause. */
export function saveInflightWrites(stored: InflightWrites, onError: (cause: unknown) => void): void {
    const storage = sessionStorageOf()
    if (storage === null) {
        return
    }
    try {
        if (stored.writes.length === 0) {
            storage.removeItem(INFLIGHT_WRITES_KEY)
        } else {
            storage.setItem(INFLIGHT_WRITES_KEY, JSON.stringify(stored))
        }
    } catch (cause) {
        onError(cause)
    }
}
