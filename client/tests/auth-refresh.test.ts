// The refresh of `@ferrobase/client/auth` (plan Task 16, 1c spec section 25): one refresh at a time, the `token` frame
// while a socket is open, the body transport's storage of each rotated token, and `invalid_refresh` at the start. The
// server's access tokens live 60 s (the least), so each `accessToken()` must get a new one: 60 s is never 60 s more.

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { createAuth } from '../src/auth/index.ts'
import { type Connection, connect } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'
import { untilEvent } from './helpers.ts'

const REFRESH = '/api/auth/refresh'

let server: AuthServer
let alice: string
const connections: Connection[] = []

beforeAll(async () => {
    server = await startAuthServer({ set: ['auth.accessTokenSeconds=60'] })
    alice = await server.createUser('alice')
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

describe('refresh', () => {
    it('runs one refresh when 5 callers ask at once', async () => {
        const storage = memoryStorage()
        await createAuth({ url: server.url, storage, plainStorage: memoryStorage() }).signIn('alice@example.test', PASSWORD)
        const recorded = recordingFetch()
        const auth = createAuth({ url: server.url, storage, plainStorage: memoryStorage(), fetch: recorded.fetch })
        const tokens = await Promise.all(Array.from({ length: 5 }, () => auth.accessToken()))
        expect(recorded.count(REFRESH)).toBe(1)
        expect(new Set(tokens).size).toBe(1)
        expect(tokens[0]).toEqual(expect.any(String))
    })

    it('uses the token frame while a socket is open, and makes no refresh request', async () => {
        const recorded = recordingFetch()
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: recorded.fetch })
        await auth.signIn('alice@example.test', PASSWORD)
        const connection = connect({ url: server.wsUrl, auth })
        connections.push(connection)
        await untilEvent((listener) => connection.onReady?.(listener) ?? (() => {}), () => connection.status() === 'open')
        const before = recorded.count(REFRESH)
        const token = await auth.accessToken()
        expect(token).toEqual(expect.any(String))
        expect(recorded.count(REFRESH)).toBe(before)
        // The new token works: the server takes it as a bearer.
        const me = await fetch(`${server.url}/api/auth/me`, { headers: { authorization: `Bearer ${token}` } })
        expect(me.status).toBe(200)
        // Positive control: with no socket, the same call refreshes.
        connection.close()
        await auth.accessToken()
        expect(recorded.count(REFRESH)).toBe(before + 1)
    })

    it('the body transport stores the new refresh token at each rotation', async () => {
        const storage = memoryStorage()
        const auth = createAuth({ url: server.url, storage, plainStorage: memoryStorage() })
        await auth.signIn('alice@example.test', PASSWORD)
        await auth.accessToken()
        await auth.accessToken()
        const stored = storage.sets.filter((value): value is string => value !== null)
        expect(stored).toHaveLength(3)
        expect(new Set(stored).size).toBe(3)
        expect([...storage.values.values()]).toEqual([stored[2]])
    })

    it('invalid_refresh at start gives signedOut and keeps lastUserId', async () => {
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        await createAuth({ url: server.url, storage, plainStorage }).signIn('alice@example.test', PASSWORD)
        const [key] = [...storage.values.keys()]
        if (key === undefined) throw new Error('the sign-in stored no refresh token')
        await storage.set(key, 'fb_rt_01JEXAMPLE0000000000000001.0.not-a-secret')
        const auth = createAuth({ url: server.url, storage, plainStorage })
        await auth.start()
        expect([auth.state, auth.lastUserId]).toEqual(['signedOut', alice])
    })
})
