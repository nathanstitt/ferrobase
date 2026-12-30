// The refresh token and a key store that fails or hangs (G153). A read gives the last value that was asked for until
// the store has it: the server permits one second use of a refresh token and then ends the session. A refused sign-in
// leaves no token of the user before. The auth's reads are seen in the bodies that it sends. Each wait is on an event;
// the fake timers pass only the `storageTimeoutMs` of a hung write.

import { afterEach, describe, expect, it, vi } from 'vitest'
import { createAuth } from '../src/auth/index.ts'
import { keysOf, type TokenStorage } from '../src/auth/storage.ts'
import { FerrobaseError } from '../src/protocol.ts'
import { memoryStorage } from './auth-server.ts'

const URL = 'https://srv.test'
const KEY = keysOf(URL).refresh
const TIMEOUT = 1_000

/** A store whose `set` of the refresh key fails or hangs on the test's word. */
function switchStore() {
    const values = new Map<string, string>()
    const apply = (key: string, value: string | null) => {
        if (value === null) values.delete(key)
        else values.set(key, value)
    }
    let mode: (value: string | null) => 'ok' | 'fail' | 'hang' = () => 'ok'
    const held: (() => void)[] = []
    const hung: (() => void)[] = []
    const applied: (() => void)[] = []
    const storage: TokenStorage = {
        get: async (key) => values.get(key) ?? null,
        set(key, value) {
            const now = key === KEY ? mode(value) : 'ok'
            if (now === 'fail') return Promise.reject(new FerrobaseError('storage', 'store fault'))
            if (now === 'ok') {
                apply(key, value)
                for (const resolve of applied.splice(0)) resolve()
                return Promise.resolve()
            }
            return new Promise<void>((resolve) => {
                held.push(() => {
                    apply(key, value)
                    resolve()
                })
                for (const waiter of hung.splice(0)) waiter()
            })
        },
    }
    return {
        storage,
        values,
        setMode(next: typeof mode) {
            mode = next
        },
        /** Resolves when a write hangs. */
        untilHung: () => new Promise<void>((resolve) => (held.length > 0 ? resolve() : hung.push(resolve))),
        /** Lets the hung writes land. */
        release() {
            for (const land of held.splice(0)) land()
        },
        /** Resolves at the next write that lands at once. */
        untilApplied: () => new Promise<void>((resolve) => applied.push(resolve)),
    }
}

/** A session answer whose access token is at its end, so that the next `accessToken()` makes a refresh. */
function answer(user: string, refreshToken: string) {
    return {
        accessToken: 'a.b.c',
        expiresAt: Date.now() + 1_000,
        refreshToken,
        user: { id: user, name: user, email: `${user}@example.test`, username: null, role: 'member', superuser: false, emailVerified: false },
        session: { id: `s-${user}`, kind: 'user', mfa: false, provedAt: 0, package: null, reason: null },
    }
}

/** An auth over `store` whose server signs in `name` and rotates the token at each refresh. */
function setup(store: ReturnType<typeof switchStore>, plainStorage: TokenStorage = memoryStorage()) {
    /** The body of each refresh: the token that the auth read. */
    const sent: unknown[] = []
    let rotations = 0
    const fetcher = (async (input: string | globalThis.URL | Request, init?: RequestInit) => {
        const path = String(input)
        const body = init?.body === undefined ? {} : (JSON.parse(String(init.body)) as { name?: string })
        if (path.endsWith('/sign-in')) return new Response(JSON.stringify(answer(body.name ?? '', `fb_rt_${body.name}`)))
        if (path.endsWith('/refresh')) {
            sent.push(body)
            rotations += 1
            return new Response(JSON.stringify(answer('A', `fb_rt_A${rotations}`)))
        }
        return new Response('{}')
    }) as typeof fetch
    const auth = createAuth({ url: URL, storage: store.storage, plainStorage, fetch: fetcher, storageTimeoutMs: TIMEOUT })
    return { auth, sent }
}

afterEach(() => {
    vi.useRealTimers()
})

describe('a read after a write that the store does not have (G153)', () => {
    it('after a failed write gives the value asked for', async () => {
        const store = switchStore()
        const { auth, sent } = setup(store)
        await auth.signIn('A', 'pw')
        store.setMode(() => 'fail')
        await expect(auth.accessToken()).rejects.toMatchObject({ code: 'storage' })
        store.setMode(() => 'ok')
        await auth.accessToken()
        expect(sent).toEqual([{ refreshToken: 'fb_rt_A' }, { refreshToken: 'fb_rt_A1' }])
    })

    it('while the write still runs gives the value asked for', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const store = switchStore()
        const { auth, sent } = setup(store)
        await auth.signIn('A', 'pw')
        store.setMode(() => 'hang')
        const first = expect(auth.accessToken()).rejects.toMatchObject({ code: 'storage' })
        await store.untilHung()
        await vi.advanceTimersByTimeAsync(TIMEOUT)
        await first
        store.setMode(() => 'ok')
        await auth.accessToken()
        expect(sent).toEqual([{ refreshToken: 'fb_rt_A' }, { refreshToken: 'fb_rt_A1' }])
    })

    it('after a removal that failed gives null', async () => {
        const store = switchStore()
        const { auth, sent } = setup(store)
        await auth.signIn('A', 'pw')
        store.setMode(() => 'fail')
        const out = await auth.signOut()
        expect((await out.storage).stored).toBe(false)
        await out.server
        sent.length = 0
        // A second sign-out reads the token again for its server call.
        await (await auth.signOut()).server
        expect(sent).toEqual([{}])
    })

    it('comes from the store again once the store has the last value', async () => {
        const store = switchStore()
        const { auth, sent } = setup(store)
        await auth.signIn('A', 'pw')
        store.setMode(() => 'fail')
        await expect(auth.accessToken()).rejects.toMatchObject({ code: 'storage' })
        store.setMode(() => 'ok')
        // This refresh sends the value of the failed write, and its own write lands.
        await auth.accessToken()
        store.values.set(KEY, 'fb_rt_other_process')
        await auth.accessToken()
        expect(sent.slice(1)).toEqual([{ refreshToken: 'fb_rt_A1' }, { refreshToken: 'fb_rt_other_process' }])
    })
})

describe('a refused sign-in after the sign-in of another user (G153)', () => {
    async function refused(store: ReturnType<typeof switchStore>, mode: (value: string | null) => 'ok' | 'fail' | 'hang') {
        const made = setup(store)
        await made.auth.signIn('A', 'pw')
        store.setMode(mode)
        const refusal = expect(made.auth.signIn('B', 'pw')).rejects.toMatchObject({ code: 'storage' })
        return { ...made, refusal }
    }

    it('leaves no token in the store when the write of the new token fails', async () => {
        const store = switchStore()
        const { auth, sent, refusal } = await refused(store, (value) => (value === null ? 'ok' : 'fail'))
        await refusal
        expect(store.values.get(KEY)).toBeUndefined()
        store.setMode(() => 'ok')
        await auth.accessToken()
        expect(sent).toEqual([{}])
    })

    it('leaves no token when a write after the write of the new token fails', async () => {
        const store = switchStore()
        const plain = memoryStorage()
        let userWrites = 0
        const plainStorage: TokenStorage = {
            get: plain.get,
            set: (key, value) => {
                // A sign-in names its user before the token and after it: the second write of B fails.
                if (value === 'B' && ++userWrites === 2) return Promise.reject(new FerrobaseError('storage', 'store fault'))
                return plain.set(key, value)
            },
        }
        const { auth } = setup(store, plainStorage)
        await auth.signIn('A', 'pw')
        await expect(auth.signIn('B', 'pw')).rejects.toMatchObject({ code: 'storage' })
        expect(store.values.get(KEY)).toBeUndefined()
    })

    it('gives no token at a read when the removal fails too', async () => {
        const store = switchStore()
        const { auth, sent, refusal } = await refused(store, () => 'fail')
        await refusal
        // The store still has the token of A: only the read hides it.
        store.setMode(() => 'ok')
        await auth.accessToken()
        expect(sent).toEqual([{}])
    })

    it('leaves no token in the store when the hung write of the new token lands late', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const store = switchStore()
        const { refusal } = await refused(store, (value) => (value === null ? 'ok' : 'hang'))
        await store.untilHung()
        await vi.advanceTimersByTimeAsync(TIMEOUT)
        await refusal
        expect(store.values.get(KEY)).toBeUndefined()
        // The late write lands, and the removal is written again.
        const rewritten = store.untilApplied()
        store.release()
        await rewritten
        expect(store.values.get(KEY)).toBeUndefined()
    })
})
