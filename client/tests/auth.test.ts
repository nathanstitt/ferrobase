// `@ferrobase/client/auth` against the real server (plan Task 16): sign-in, the state and its listeners, the bearer of
// `auth.fetch`, sign-out and its hooks for the offline queue (ruling R-d), and the token source of `connect`. The server
// is `ferrobase-test` (tests/auth-server.ts), whose clock a test moves. Each wait is on an event.

import { readdirSync, readFileSync } from 'node:fs'
import { join, relative } from 'node:path'
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { type SecureStorageOptions, secureStorage } from '../src/auth/native.ts'
import { keyOrdered, keysOf, localStorageOf, memoryStorage as memoryTokenStorage, sha256Hex, type TokenStorage } from '../src/auth/storage.ts'
import { type Connection, connect, FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'
import { FakeSocket, fakeSockets } from './fake-socket.ts'
import { untilEvent } from './helpers.ts'

// A fake `react-native-keychain`: one item for each service, and a list of the calls. The real module needs the native
// side of an app.
const keychain = vi.hoisted(() => ({
    items: new Map<string, string>(),
    calls: [] as [string, string][],
    refuseNextSet: false,
    // A read never settles.
    hangGet: false,
    // The platform of the fake native module. On iOS, react-native-keychain 11.0.0 names `getSecurityLevel` in its
    // TurboModule spec and the generated spec registers it, but its iOS module lacks the method: the call ends the app
    // (an unrecognized selector, G46). The fake throws in its place, and `levelCalls` counts the call.
    platform: 'ios' as 'ios' | 'android',
    // The answer of `getSecurityLevel` on Android: the best level of the device.
    level: 'SECURE_HARDWARE' as string | null,
    // The options of each `setGenericPassword` but the service.
    options: [] as { accessible?: string; securityLevel?: string }[],
    // The next calls of `getSecurityLevel` that reject, and the count of its calls.
    levelFailures: 0,
    levelCalls: 0,
}))

vi.mock('react-native-keychain', () => ({
    ACCESSIBLE: { AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY: 'AccessibleAfterFirstUnlockThisDeviceOnly' },
    SECURITY_LEVEL: { ANY: 'ANY', SECURE_SOFTWARE: 'SECURE_SOFTWARE', SECURE_HARDWARE: 'SECURE_HARDWARE' },
    async getSecurityLevel() {
        keychain.levelCalls += 1
        if (keychain.platform === 'ios') {
            throw new Error('unrecognized selector sent to instance: getSecurityLevel:resolve:reject:')
        }
        if (keychain.levelFailures > 0) {
            keychain.levelFailures -= 1
            throw new Error('E_LEVEL')
        }
        return keychain.level
    },
    async getGenericPassword(options?: { service?: string }) {
        const service = options?.service ?? ''
        keychain.calls.push(['get', service])
        if (keychain.hangGet) await new Promise<never>(() => undefined)
        const password = keychain.items.get(service)
        // Android decrypts after it finds the item: a delete or a write that lands in that time fails the read (G141).
        await new Promise((resolve) => setImmediate(resolve))
        if (keychain.items.get(service) !== password) {
            throw new Error('Empty key extracted!')
        }
        return password === undefined ? false : { username: service, password, service, storage: 'fake' }
    },
    async setGenericPassword(username: string, password: string, options?: { service?: string; accessible?: string; securityLevel?: string }) {
        const service = options?.service ?? ''
        keychain.calls.push(['set', service])
        keychain.options.push({ accessible: options?.accessible, securityLevel: options?.securityLevel })
        if (keychain.refuseNextSet) {
            keychain.refuseNextSet = false
            return false
        }
        keychain.items.set(service, password)
        return { service, storage: 'fake', username }
    },
    async resetGenericPassword(options?: { service?: string }) {
        const service = options?.service ?? ''
        keychain.calls.push(['reset', service])
        return keychain.items.delete(service)
    },
}))

let server: AuthServer
let alice: string
let bob: string
const connections: Connection[] = []

beforeAll(async () => {
    server = await startAuthServer()
    alice = await server.createUser('alice')
    bob = await server.createUser('bob', 'admin')
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

/** Resolves when the connection has had a `ready`: at once, or at its next `ready`. */
function untilReady(connection: Connection): Promise<void> {
    return untilEvent((listener) => connection.onReady?.(listener) ?? (() => {}), () => connection.status() === 'open')
}

function untilState(auth: Auth, state: Auth['state']): Promise<void> {
    return untilEvent((listener) => auth.subscribe(listener), () => auth.state === state)
}

describe('sign-in and the state', () => {
    it('signIn sets signedIn, the user, the session and lastUserId', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        const answer = await auth.signIn('alice@example.test', PASSWORD)
        expect('session' in answer).toBe(true)
        expect(auth.state).toBe('signedIn')
        expect(auth.user?.id).toBe(alice)
        expect(auth.user?.email).toBe('alice@example.test')
        expect(auth.session?.kind).toBe('user')
        expect(auth.lastUserId).toBe(alice)
    })

    it('a wrong password throws invalid_credentials and keeps signedOut', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await auth.start()
        expect(auth.state).toBe('signedOut')
        const refused = await auth.signIn('alice@example.test', 'not the password at all').catch((error: unknown) => error)
        expect(refused).toBeInstanceOf(FerrobaseError)
        expect((refused as FerrobaseError).code).toBe('invalid_credentials')
        expect(auth.state).toBe('signedOut')
        expect(auth.user).toBeNull()
        // Positive control: the right password signs in.
        await auth.signIn('alice@example.test', PASSWORD)
        expect(auth.state).toBe('signedIn')
    })

    it('subscribe fires one time for each change', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        let calls = 0
        const stop = auth.subscribe(() => {
            calls += 1
        })
        await auth.start()
        expect([auth.state, calls]).toEqual(['signedOut', 1])
        await auth.signIn('alice@example.test', PASSWORD)
        expect([auth.state, calls]).toEqual(['signedIn', 2])
        stop()
        await auth.signOut()
        expect([auth.state, calls]).toEqual(['signedOut', 2])
    })
})

describe('auth.fetch', () => {
    it('adds the bearer, and tries one time more after token_expired', async () => {
        const recorded = recordingFetch()
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: recorded.fetch })
        await auth.signIn('alice@example.test', PASSWORD)
        const first = await auth.fetch('/api/auth/me')
        expect(first.status).toBe(200)
        expect(((await first.json()) as { user: { id: string } }).user.id).toBe(alice)
        // The access token lives 10 minutes on the server's clock.
        await server.advanceClock(11 * 60 * 1000)
        const before = recorded.requests.length
        const second = await auth.fetch('/api/auth/me')
        expect(second.status).toBe(200)
        expect(recorded.requests.slice(before).map((request) => `${request.method} ${request.path} ${request.status}`)).toEqual([
            'GET /api/auth/me 401',
            'POST /api/auth/refresh 200',
            'GET /api/auth/me 200',
        ])
    })
})

describe('sign-out', () => {
    it('a failed R4 still signs out locally, and the result says that the server did not end the session', async () => {
        const failing = (async (input: string | URL | Request, init?: RequestInit) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
            if (url.endsWith('/api/auth/sign-out')) throw new TypeError('network down')
            return fetch(input, init)
        }) as typeof fetch
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: failing })
        await auth.signIn('alice@example.test', PASSWORD)
        const result = await auth.signOut().catch((error: unknown) => ({ thrown: error }))
        expect('server' in result ? await result.server : result).toEqual({ serverEnded: false, error: expect.any(FerrobaseError) })
        expect(auth.state).toBe('signedOut')
        expect(auth.lastUserId).toBeNull()
        // Positive control: an R4 that answers ends the session on the server.
        const other = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await other.signIn('alice@example.test', PASSWORD)
        expect(await (await other.signOut()).server).toEqual({ serverEnded: true, error: null })
    })

    it('calls each onSignOut listener before the tokens go, and clears lastUserId', async () => {
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: server.url, storage, plainStorage })
        await auth.signIn('alice@example.test', PASSWORD)
        expect(storage.values.size).toBe(1)
        // The user id only: the tag of the user is not stored at a sign-in.
        expect(plainStorage.values.size).toBe(1)
        const seen: string[] = []
        auth.onSignOut(async () => {
            seen.push(`first ${auth.state} ${storage.values.size} ${(await auth.accessToken()) === null ? 'none' : 'token'}`)
        })
        auth.onSignOut(() => {
            seen.push(`second ${auth.state} ${storage.values.size}`)
        })
        const result = await auth.signOut()
        // The stored token is still there when the listeners run; the state is `signingOut`, which gives no token
        // (review of Task 17).
        expect(seen).toEqual(['first signingOut 1 none', 'second signingOut 1'])
        expect(auth.state).toBe('signedOut')
        expect(auth.user).toBeNull()
        expect(auth.lastUserId).toBeNull()
        // The stores are written after the local sign-out (review of Task 18).
        expect((await result.storage).stored).toBe(true)
        expect(storage.values.size).toBe(0)
        // The plain store holds only the local sign-out mark (review of Task 16), no user id.
        expect([...plainStorage.values.keys()].map((key) => key.split('.').slice(0, 2).join('.'))).toEqual(['ferrobase.signedOut'])
    })

    it('a new createAuth on the same plainStorage reads lastUserId before start() answers', async () => {
        const plainStorage = memoryStorage()
        const first = createAuth({ url: server.url, storage: memoryStorage(), plainStorage })
        await first.signIn('alice@example.test', PASSWORD)
        const recorded = recordingFetch()
        const release = recorded.hold('/api/auth/refresh')
        const second = createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: recorded.fetch })
        let answered = false
        const starting = second.start().then(() => {
            answered = true
        })
        await untilEvent((listener) => second.subscribe(listener), () => second.lastUserId !== null)
        expect([second.lastUserId, answered, second.state]).toEqual([alice, false, 'unknown'])
        release()
        await starting
        // This storage holds no refresh token: the cold start ends signed out, and the queue's user stays.
        expect([second.state, second.lastUserId]).toEqual(['signedOut', alice])
    })
})

describe('the token source of connect', () => {
    it('connect({ auth }) gives connection.user and connection.auth', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await auth.signIn('bob@example.test', PASSWORD)
        const connection = connect({ url: server.wsUrl, auth })
        connections.push(connection)
        await untilReady(connection)
        expect(connection.user).toEqual({ id: bob, role: 'admin' })
        expect(connection.auth).toEqual({ kind: 'user', mfa: false, scopes: null, package: null, reason: null })
    })

    it('a TokenSource function works for a script', async () => {
        const reasons: string[] = []
        const token = await server.tokenFor(alice)
        const connection = connect({
            url: server.wsUrl,
            auth: async (reason) => {
                reasons.push(reason)
                return token
            },
        })
        connections.push(connection)
        await untilReady(connection)
        expect(connection.user).toEqual({ id: alice, role: 'member' })
        expect(reasons).toEqual(['connect'])
    })

    it('a token that the source gives at once opens the socket at once: a function, or an Auth with a live token', async () => {
        const made: FakeSocket[] = []
        const factory = () => {
            const socket = new FakeSocket()
            made.push(socket)
            return socket as unknown as WebSocket
        }
        const script = connect({ url: 'wss://fake.test/ws', auth: () => 'a-token', webSocketFactory: factory })
        connections.push(script)
        expect(made).toHaveLength(1)
        made[0]?.fireOpen()
        expect(made[0]?.frames()[0]).toEqual({ t: 'hello', protocol: 9, token: 'a-token', schemaVersion: null, build: null, platform: null })
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await auth.signIn('alice@example.test', PASSWORD)
        const signedIn = connect({ url: 'wss://fake.test/ws', auth, webSocketFactory: factory })
        connections.push(signedIn)
        expect(made).toHaveLength(2)
    })

    it('the state goes to signedIn after a start with a stored refresh token', async () => {
        const storage = memoryStorage()
        const first = createAuth({ url: server.url, storage, plainStorage: memoryStorage() })
        await first.signIn('alice@example.test', PASSWORD)
        const second = createAuth({ url: server.url, storage, plainStorage: memoryStorage() })
        const started = second.start()
        await untilState(second, 'signedIn')
        await started
        expect(second.user?.id).toBe(alice)
    })
})

describe('the keys of the stores', () => {
    it('are named by 16 hex characters of the SHA-256 of the URL, with no SubtleCrypto (React Native has none)', () => {
        // FIPS 180-2, appendix B.1 and B.2.
        expect(sha256Hex('abc')).toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad')
        expect(sha256Hex('abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq')).toBe('248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1')
        expect(keysOf('https://app.example.com')).toEqual({
            user: `ferrobase.user.${sha256Hex('https://app.example.com').slice(0, 16)}`,
            refresh: `ferrobase.refresh.${sha256Hex('https://app.example.com').slice(0, 16)}`,
        })
    })
})

/** `inner` as a slow store: a read ends when `hold` resolves, and fails when its value changed in that time. */
function heldReads(inner: TokenStorage) {
    const control = { hold: Promise.resolve() }
    const storage: TokenStorage = {
        async get(key) {
            const before = await inner.get(key)
            await control.hold
            if ((await inner.get(key)) !== before) throw new Error('Empty key extracted!')
            return before
        },
        set: (key, value) => inner.set(key, value),
    }
    return { control, storage }
}

describe('the contract of each token storage in the client: the calls of one key run in order (G141)', () => {
    const local = new Map<string, string>()
    const adapters: [string, () => TokenStorage][] = [
        ['memoryStorage', memoryTokenStorage],
        [
            'localStorageOf',
            () => {
                vi.stubGlobal('localStorage', {
                    getItem: (key: string) => local.get(key) ?? null,
                    setItem: (key: string, value: string) => local.set(key, value),
                    removeItem: (key: string) => local.delete(key),
                })
                const storage = localStorageOf()
                if (storage === null) throw new Error('no localStorage')
                return storage
            },
        ],
        [
            'secureStorage on iOS',
            () => {
                keychain.platform = 'ios'
                return secureStorage({ platform: 'ios' })
            },
        ],
        [
            'secureStorage on Android',
            () => {
                keychain.platform = 'android'
                keychain.level = 'SECURE_HARDWARE'
                return secureStorage({ platform: 'android' })
            },
        ],
    ]

    afterEach(() => {
        vi.unstubAllGlobals()
    })

    for (const [name, make] of adapters) {
        it(`${name}: a get that started before a set or a delete gives the old value and does not throw, also when the get is slow`, async () => {
            const slow = heldReads(make())
            const storage = keyOrdered(slow.storage)
            const key = `ferrobase.refresh.${name}`
            for (const next of ['new', null]) {
                await storage.set(key, 'old')
                let release = () => {}
                slow.control.hold = new Promise<void>((resolve) => {
                    release = resolve
                })
                const read = storage.get(key)
                const write = storage.set(key, next)
                const readAfter = storage.get(key)
                // A write that does not wait for the read lands now.
                await new Promise<void>((resolve) => setImmediate(resolve))
                release()
                await expect(read).resolves.toBe('old')
                await write
                await expect(readAfter).resolves.toBe(next)
            }
        })
    }

    for (const [name, make] of adapters) {
        it(`${name} through createAuth: a sign-out sends the stored token, then the key is empty`, async () => {
            const slow = heldReads(make())
            const url = `https://contract.example.test/${encodeURIComponent(name)}`
            await slow.storage.set(keysOf(url).refresh, 'fb_rt_kept')
            const bodies: unknown[] = []
            const fetcher = (async (_input: string | URL | Request, init?: RequestInit) => {
                bodies.push(JSON.parse(String(init?.body)))
                return new Response('{}')
            }) as typeof fetch
            const auth = createAuth({ url, storage: slow.storage, plainStorage: memoryTokenStorage(), fetch: fetcher })
            let release = () => {}
            slow.control.hold = new Promise<void>((resolve) => {
                release = resolve
            })
            const result = await auth.signOut()
            // A delete that does not wait for the read lands now.
            await new Promise<void>((resolve) => setImmediate(resolve))
            release()
            expect(await result.server).toEqual({ serverEnded: true, error: null })
            expect(bodies).toEqual([{ refreshToken: 'fb_rt_kept' }])
            expect((await result.storage).stored).toBe(true)
            await expect(slow.storage.get(keysOf(url).refresh)).resolves.toBeNull()
        })
    }

    it('a failed call does not stop the next call of its key', async () => {
        keychain.platform = 'ios'
        keychain.refuseNextSet = true
        const storage = keyOrdered(secureStorage({ platform: 'ios' }))
        const refused = storage.set('ferrobase.refresh.f', 'token')
        const next = storage.set('ferrobase.refresh.f', 'token 2')
        await expect(refused).rejects.toThrow(FerrobaseError)
        await next
        await expect(storage.get('ferrobase.refresh.f')).resolves.toBe('token 2')
    })
})

describe('a key store call that never settles (G141)', () => {
    afterEach(() => {
        vi.useRealTimers()
        keychain.hangGet = false
    })

    it('a later sign-in of the same key works after storageTimeoutMs', async () => {
        keychain.items.clear()
        keychain.platform = 'ios'
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        let sessions = 0
        const fetcher = (async (input: string | URL | Request) => {
            if (!String(input).endsWith('/api/auth/sign-in')) return new Response('{}')
            sessions += 1
            return new Response(
                JSON.stringify({
                    accessToken: 'a.b.c',
                    expiresAt: Date.now() + 3_600_000,
                    refreshToken: `fb_rt_${sessions}`,
                    user: { id: 'A', name: 'A', email: 'a@example.test', username: null, role: 'member', superuser: false, emailVerified: false },
                    session: { id: `s${sessions}`, kind: 'user', mfa: false, provedAt: 0, package: null, reason: null },
                })
            )
        }) as typeof fetch
        const url = 'https://hung.example.test'
        const auth = createAuth({ url, storage: secureStorage({ platform: 'ios' }), plainStorage: memoryStorage(), fetch: fetcher, storageTimeoutMs: 1_000 })
        await auth.signIn('a', 'pw')
        keychain.hangGet = true
        await auth.signOut()
        // The product's timeout of the hung read.
        await vi.advanceTimersByTimeAsync(1_000)
        keychain.hangGet = false
        let outcome = 'pending'
        void auth.signIn('a', 'pw').then(
            () => {
                outcome = 'signed in'
            },
            (error: unknown) => {
                outcome = error instanceof FerrobaseError ? `rejected ${error.code}` : `rejected ${String(error)}`
            }
        )
        await vi.advanceTimersByTimeAsync(1_000)
        expect(outcome).toBe('signed in')
        expect(keychain.items.get(keysOf(url).refresh)).toBe('fb_rt_2')
    })
})

describe('secureStorage (native)', () => {
    it('keeps each value in the key store under its own service, and a false answer of getGenericPassword is null', async () => {
        keychain.items.clear()
        keychain.calls.length = 0
        keychain.platform = 'ios'
        const storage = secureStorage({ platform: 'ios' })
        const [one, two] = [keysOf('https://one.example.com').refresh, keysOf('https://two.example.com').refresh]
        expect(await storage.get(one)).toBeNull()
        await storage.set(one, 'token one')
        await storage.set(two, 'token two')
        expect(await storage.get(one)).toBe('token one')
        expect(await storage.get(two)).toBe('token two')
        await storage.set(one, null)
        expect(await storage.get(one)).toBeNull()
        expect(await storage.get(two)).toBe('token two')
        expect(keychain.calls).toEqual([
            ['get', one],
            ['set', one],
            ['set', two],
            ['get', one],
            ['get', two],
            ['reset', one],
            ['get', one],
            ['get', two],
        ])
    })

    it('an item is readable only on this device after the first unlock (iOS), in the secure hardware where the device has it (Android), else with one warning (review of Task 18)', async () => {
        keychain.items.clear()
        keychain.options.length = 0
        const warnings: string[] = []
        const onWarning = (message: string) => warnings.push(message)
        // iOS: no security level.
        keychain.platform = 'ios'
        await secureStorage({ platform: 'ios', onWarning }).set('ferrobase.refresh.a', 'token')
        // Android with secure hardware.
        keychain.platform = 'android'
        keychain.level = 'SECURE_HARDWARE'
        await secureStorage({ platform: 'android', onWarning }).set('ferrobase.refresh.b', 'token')
        expect(warnings).toEqual([])
        // Android with no secure hardware: the best level, and one warning for two writes.
        keychain.level = 'SECURE_SOFTWARE'
        const software = secureStorage({ platform: 'android', onWarning })
        await software.set('ferrobase.refresh.c', 'token')
        await software.set('ferrobase.refresh.c', 'token 2')
        const accessible = 'AccessibleAfterFirstUnlockThisDeviceOnly'
        expect(keychain.options).toEqual([
            { accessible, securityLevel: undefined },
            { accessible, securityLevel: 'SECURE_HARDWARE' },
            { accessible, securityLevel: 'SECURE_SOFTWARE' },
            { accessible, securityLevel: 'SECURE_SOFTWARE' },
        ])
        expect(warnings).toHaveLength(1)
        expect(warnings[0]).toContain('SECURE_HARDWARE')
    })

    it('on iOS a write never calls getSecurityLevel, which the iOS module of react-native-keychain lacks (G46)', async () => {
        keychain.items.clear()
        keychain.options.length = 0
        keychain.levelCalls = 0
        keychain.platform = 'ios'
        const storage = secureStorage({ platform: 'ios' })
        await storage.set('ferrobase.refresh.ios', 'token')
        await storage.set('ferrobase.refresh.ios', 'token 2')
        expect(keychain.levelCalls).toBe(0)
        expect(keychain.items.get('ferrobase.refresh.ios')).toBe('token 2')
        const accessible = 'AccessibleAfterFirstUnlockThisDeviceOnly'
        expect(keychain.options).toEqual([
            { accessible, securityLevel: undefined },
            { accessible, securityLevel: undefined },
        ])
    })

    it('a failed read of the security level is not kept: the next write reads it again (review of Task 19)', async () => {
        keychain.items.clear()
        keychain.platform = 'android'
        keychain.level = 'SECURE_HARDWARE'
        keychain.levelCalls = 0
        keychain.levelFailures = 1
        const storage = secureStorage({ platform: 'android', onWarning: () => undefined })
        await expect(storage.set('ferrobase.refresh.l', 'token')).rejects.toThrow('E_LEVEL')
        await storage.set('ferrobase.refresh.l', 'token')
        expect(keychain.items.get('ferrobase.refresh.l')).toBe('token')
        // A level that was read is kept: a third write reads nothing.
        await storage.set('ferrobase.refresh.l', 'token 2')
        expect(keychain.levelCalls).toBe(2)
    })

    it('a platform that is not ios or android throws at once: no write can call the wrong native method', () => {
        const unknownPlatform = (platform: unknown) => secureStorage({ platform } as unknown as SecureStorageOptions)
        for (const platform of [undefined, 'web', 'macos', 'IOS']) {
            expect(() => unknownPlatform(platform)).toThrow(FerrobaseError)
        }
        expect(() => secureStorage(undefined as unknown as SecureStorageOptions)).toThrow(FerrobaseError)
    })

    it('a refused write of the key store throws: the token is not silently lost', async () => {
        keychain.items.clear()
        keychain.platform = 'ios'
        keychain.refuseNextSet = true
        await expect(secureStorage({ platform: 'ios' }).set('ferrobase.refresh.x', 'token')).rejects.toThrow(FerrobaseError)
    })

    it('a native sign-in keeps the refresh token in the key store, under the key of the server URL', async () => {
        keychain.items.clear()
        keychain.platform = 'ios'
        const auth = createAuth({ url: server.url, storage: secureStorage({ platform: 'ios' }), plainStorage: memoryStorage() })
        await auth.signIn('alice@example.test', PASSWORD)
        expect(keychain.items.get(keysOf(server.url).refresh)).toMatch(/^fb_rt_/)
        // A new process with the same key store starts signed in.
        const again = createAuth({ url: server.url, storage: secureStorage({ platform: 'ios' }), plainStorage: memoryStorage() })
        await again.start()
        expect(again.state).toBe('signedIn')
        expect(again.user?.id).toBe(alice)
    })
})

describe('the tests and the dev mode (plan Task 17)', () => {
    /** The argument text of each call of the function `connect` in `text`: from its open parenthesis to its close. */
    function connectCalls(text: string): string[] {
        const calls: string[] = []
        for (const match of text.matchAll(/(^|[^\w.$])connect\(/g)) {
            const open = (match.index ?? 0) + match[0].length - 1
            let depth = 0
            for (let index = open; index < text.length; index += 1) {
                const char = text[index]
                if (char === '(') depth += 1
                if (char === ')') depth -= 1
                if (depth === 0) {
                    calls.push(text.slice(open, index + 1))
                    break
                }
            }
        }
        return calls
    }

    function testFiles(dir: string): string[] {
        return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
            const path = join(dir, entry.name)
            if (entry.isDirectory()) return entry.name === 'node_modules' ? [] : testFiles(path)
            return /\.tsx?$/.test(entry.name) ? [path] : []
        })
    }

    it('no test connects with a user id', () => {
        const files = testFiles(import.meta.dirname)
        expect(files.length).toBeGreaterThan(20)
        const calls = files.flatMap((file) => connectCalls(readFileSync(file, 'utf8')).map((call) => ({ file, call })))
        expect(calls.length).toBeGreaterThan(20)
        // `userId: x`, or the short form `{ userId }` of a property.
        const withUserId = calls.filter(({ call }) => /\buserId\s*:|[{,]\s*userId\s*[,}]/.test(call)).map(({ file }) => relative(import.meta.dirname, file))
        expect([...new Set(withUserId)]).toEqual([])
        // Positive control: the check finds both forms in a call.
        // The name is put together, so that this file holds no such call itself.
        const name = 'connect'
        const sample = `${name}({ url, userId: 'a' }); ${name}({ url, userId }); re${name}({ userId: 'b' })`
        expect(connectCalls(sample).filter((call) => /\buserId\s*:|[{,]\s*userId\s*[,}]/.test(call))).toHaveLength(2)
    })

    it('connect has no userId option (plan Task 19): tsc refuses it, and a call with no auth throws', () => {
        // Another name for `connect`, so that the check above finds no call with `userId` in this file.
        const open = connect
        // @ts-expect-error `userId` (the removed dev mode) is not an option of `connect`, and `auth` is required.
        const call = () => open({ url: 'ws://127.0.0.1:1/ws', userId: 'a' })
        expect(call).toThrow(FerrobaseError)
        // The positive control: the same call with a token source opens a connection.
        const fake = fakeSockets()
        const made = open({ url: 'ws://127.0.0.1:1/ws', auth: () => 'token', webSocketFactory: fake.factory })
        expect(fake.sockets).toHaveLength(1)
        made.close()
    })
})

describe('the test binary', () => {
    it('warns at its start that it is a test binary', async () => {
        // An event wait: the line comes before the ready line, on the other pipe.
        await server.untilStderr('a test binary: never run in production')
        expect(server.stderr()).toContain('ferrobase-test')
    })
})

describe('the release binary', () => {
    it('has no test route', async () => {
        const release = await startAuthServer({ release: true })
        try {
            const answer = await fetch(`${release.url}/api/auth/_test/clock`, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ advanceMs: 1 }),
            })
            expect(answer.status).toBe(404)
            expect(((await answer.json()) as { error: { code: string } }).error.code).toBe('not_found')
            // The binary of the product has no warning of a test binary.
            expect(release.stderr()).not.toContain('never run in production')
            // Positive control: ferrobase-test has it.
            expect(typeof (await server.advanceClock(0))).toBe('number')
        } finally {
            await release.stop()
        }
    })
})
