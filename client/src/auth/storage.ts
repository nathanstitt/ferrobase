// Where the auth module keeps what must live between starts (1c spec section 25): the refresh token of a native app or
// a script in `storage` (a store for secrets: the OS key store on native), and the id of the last signed-in user in
// `plainStorage` (not a secret). On web the refresh token is in the HttpOnly cookie, so `storage` holds nothing.

/**
 * A key-value store of text. `set(key, null)` removes the key.
 *
 * The client runs the calls of one key in order ({@link keyOrdered}), so a store does not have to (G141: a delete that
 * ran during a read of the Android key store made the read fail).
 */
export interface TokenStorage {
    get(key: string): Promise<string | null>
    set(key: string, value: string | null): Promise<void>
}

/** The default of `storageTimeoutMs`. */
export const STORAGE_TIMEOUT_MS = 10_000

/** Runs `call` after the earlier calls of `key`. */
export type KeyOrder = <T>(key: string, call: () => Promise<T>) => Promise<T>

/**
 * A new {@link KeyOrder}: the calls of one key run one at a time, in the order in which they were asked for.
 *
 * A call that did not end `timeoutMs` after its start is passed by: the next call of its key starts. No call fails
 * only because it waited: behind `n` calls that hang, it starts after at most `n` times `timeoutMs`.
 *
 * The queue of a key has no length limit: each entry is a call of the app that runs, and each hung call is passed by.
 */
export function inKeyOrder(timeoutMs = STORAGE_TIMEOUT_MS): KeyOrder {
    // The calls that wait, of each key that has a call that runs.
    const waiting = new Map<string, (() => void)[]>()
    const next = (key: string) => {
        const start = waiting.get(key)?.shift()
        if (start === undefined) waiting.delete(key)
        else start()
    }
    // Starts `call` at once, and gives the turn to the next call of `key` when it ends or is passed by.
    const run = <T>(key: string, call: () => Promise<T>): Promise<T> => {
        const result = new Promise<T>((resolve) => resolve(call()))
        let passed = false
        const pass = () => {
            if (passed) return
            passed = true
            clearTimeout(timer)
            next(key)
        }
        const timer = setTimeout(pass, timeoutMs)
        // A failure is the caller's (`result`); the next call of the key runs after it too.
        result.then(pass, pass)
        return result
    }
    return <T>(key: string, call: () => Promise<T>): Promise<T> => {
        const queue = waiting.get(key)
        // A call of an idle key starts at once: a removal of a token does not wait for a later turn.
        if (queue === undefined) {
            waiting.set(key, [])
            return run(key, call)
        }
        return new Promise<T>((resolve, reject) => {
            queue.push(() => {
                run(key, call).then(resolve, reject)
            })
        })
    }
}

/** `store` with the calls of one key in `order`. */
export function keyOrdered(store: TokenStorage, order: KeyOrder = inKeyOrder()): TokenStorage {
    return {
        get: (key) => order(key, () => store.get(key)),
        set: (key, value) => order(key, () => store.set(key, value)),
    }
}

/** A {@link TokenStorage} in memory: nothing lives past the process. The default `storage`. */
export function memoryStorage(): TokenStorage {
    const values = new Map<string, string>()
    return {
        get: async (key) => values.get(key) ?? null,
        async set(key, value) {
            if (value === null) values.delete(key)
            else values.set(key, value)
        },
    }
}

/** The `localStorage` of a browser as a {@link TokenStorage}, or null where there is none. Never for a secret. */
export function localStorageOf(): TokenStorage | null {
    const local = (globalThis as { localStorage?: Storage }).localStorage
    if (local === undefined) return null
    return {
        get: async (key) => local.getItem(key),
        async set(key, value) {
            if (value === null) local.removeItem(key)
            else local.setItem(key, value)
        },
    }
}

// The round constants of SHA-256 (FIPS 180-4, section 4.2.2).
const K = Uint32Array.from([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
])

const rotr = (value: number, bits: number) => (value >>> bits) | (value << (32 - bits))

/**
 * The SHA-256 of the UTF-8 bytes of `text`, as 64 lowercase hex characters. In plain code, because React Native has
 * no SubtleCrypto; only for the names of keys, never for a secret.
 */
export function sha256Hex(text: string): string {
    const bytes = new TextEncoder().encode(text)
    // The message, the bit 1, zeros, and the length in bits as 64 bits: a whole number of 64-byte blocks.
    const length = Math.ceil((bytes.length + 9) / 64) * 64
    const padded = new Uint8Array(length)
    padded.set(bytes)
    padded[bytes.length] = 0x80
    const view = new DataView(padded.buffer)
    view.setUint32(length - 8, Math.floor(bytes.length / 0x20000000))
    view.setUint32(length - 4, (bytes.length * 8) >>> 0)
    const hash = Uint32Array.from([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19])
    const w = new Uint32Array(64)
    for (let block = 0; block < length; block += 64) {
        for (let i = 0; i < 16; i += 1) w[i] = view.getUint32(block + i * 4)
        for (let i = 16; i < 64; i += 1) {
            const a = w[i - 15] ?? 0
            const b = w[i - 2] ?? 0
            const s0 = rotr(a, 7) ^ rotr(a, 18) ^ (a >>> 3)
            const s1 = rotr(b, 17) ^ rotr(b, 19) ^ (b >>> 10)
            w[i] = ((w[i - 16] ?? 0) + s0 + (w[i - 7] ?? 0) + s1) >>> 0
        }
        let [a = 0, b = 0, c = 0, d = 0, e = 0, f = 0, g = 0, h = 0] = hash
        for (let i = 0; i < 64; i += 1) {
            const t1 = (h + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + (K[i] ?? 0) + (w[i] ?? 0)) >>> 0
            const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0
            h = g
            g = f
            f = e
            e = (d + t1) >>> 0
            d = c
            c = b
            b = a
            a = (t1 + t2) >>> 0
        }
        const next = [a, b, c, d, e, f, g, h]
        for (let i = 0; i < 8; i += 1) hash[i] = ((hash[i] ?? 0) + (next[i] ?? 0)) >>> 0
    }
    return Array.from(hash, (word) => word.toString(16).padStart(8, '0')).join('')
}

/**
 * The keys of one server in a shared store, named by 16 hex characters of the SHA-256 of its URL (1c spec section 25):
 * `ferrobase.user.<hash>` (the last user id) and `ferrobase.refresh.<hash>` (the refresh token of a native app).
 */
export function keysOf(url: string): { user: string; refresh: string } {
    const hash = sha256Hex(url).slice(0, 16)
    return { user: `ferrobase.user.${hash}`, refresh: `ferrobase.refresh.${hash}` }
}

/**
 * The keys of one server in the plain store for the kept writes of a connection with no queue (G147).
 * `ferrobase.tag.<hash>` holds the random tag of the user of `ferrobase.user.<hash>`; a kept write carries it.
 * `ferrobase.deleted.<hash>` holds the tags of the deleted accounts, as a JSON array. A tag is not made from a user id.
 */
export function keptWriteKeysOf(url: string): { tag: string; deleted: string } {
    const hash = sha256Hex(url).slice(0, 16)
    return { tag: `ferrobase.tag.${hash}`, deleted: `ferrobase.deleted.${hash}` }
}

/**
 * The key of the local sign-out mark of one server in the plain store: `ferrobase.signedOut.<hash>`. A sign-out sets it,
 * and a sign-in removes it; while it is there, the start makes no refresh (a cookie that R4 did not end stays unused).
 * Its value is the user's id (it then stops only that user), `1` (a sign-out that knew no user) or `:deleted` (an
 * account delete).
 */
export function signedOutKeyOf(url: string): string {
    return `ferrobase.signedOut.${sha256Hex(url).slice(0, 16)}`
}
