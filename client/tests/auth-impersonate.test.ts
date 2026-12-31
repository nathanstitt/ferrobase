// Impersonation in `@ferrobase/client/auth` (plan Task 31; 1c spec sections 21 and 25), against `ferrobase-test`
// (tests/auth-server.ts): `impersonate(user)` puts the impersonation token in front of the superuser's own session, and
// a connection then uses it; `stopImpersonation()` calls R4 with it and goes back to the own session, with no new
// sign-in. Each wait is on an event.

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { authLinkOf } from '../src/auth/link.ts'
import { sessionOfToken } from '../src/auth/token-claims.ts'
import { type Connection, connect } from '../src/connection.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'
import { untilEvent } from './helpers.ts'

let server: AuthServer
let rootId: string
let targetId: string
const connections: Connection[] = []

beforeAll(async () => {
    server = await startAuthServer()
    rootId = await server.createUser('root')
    const set = await server.cli(['set-superuser', '--user', rootId, '--on'])
    if (!set.ok) throw new Error(`set-superuser: ${set.error.code}`)
    targetId = await server.createUser('tina')
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

/** The root, signed in just now (so R33 passes its step-up), with the requests it sends. */
async function root(): Promise<{ auth: Auth; recorded: ReturnType<typeof recordingFetch> }> {
    const recorded = recordingFetch()
    const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: recorded.fetch })
    await auth.signIn('root@example.test', PASSWORD)
    return { auth, recorded }
}

/** Resolves when `connection` holds a `ready` of the user `id`. */
function untilUser(connection: Connection, id: string): Promise<void> {
    return untilEvent(
        (listener) => {
            const listeners = connection.onReady?.(listener)
            return () => listeners?.()
        },
        () => connection.user?.id === id
    )
}

async function codeOf(work: Promise<unknown>): Promise<string> {
    try {
        await work
    } catch (error) {
        if (error instanceof FerrobaseError) return error.code
        throw error
    }
    throw new Error('the call did not fail')
}

describe('impersonation', () => {
    it('impersonate makes the connection use the new token: connection.user.id is the target', async () => {
        const { auth } = await root()
        const connection = connect({ url: server.wsUrl, auth })
        connections.push(connection)
        await untilUser(connection, rootId)
        expect(auth.impersonating).toBeNull()
        await auth.impersonate(targetId)
        expect(auth.impersonating?.id).toBe(targetId)
        expect(auth.user?.id).toBe(rootId)
        await untilUser(connection, targetId)
        expect(connection.auth?.kind).toBe('impersonation')
        expect(connection.auth?.mfa).toBe(false)
    })

    it('stopImpersonation goes back to the own session with no new sign-in', async () => {
        const { auth, recorded } = await root()
        const connection = connect({ url: server.wsUrl, auth })
        connections.push(connection)
        await auth.impersonate(targetId)
        await untilUser(connection, targetId)
        const signIns = recorded.count('/api/auth/sign-in')
        await auth.stopImpersonation()
        expect(auth.impersonating).toBeNull()
        expect(auth.state).toBe('signedIn')
        await untilUser(connection, rootId)
        expect(connection.auth?.kind).toBe('user')
        expect(recorded.count('/api/auth/sign-in')).toBe(signIns)
        expect(recorded.count('/api/auth/sign-out')).toBe(1)
        // Review 31, item 1: in a browser the stop must not send the superuser's refresh cookie.
        const stop = recorded.requests.find((request) => request.path === '/api/auth/sign-out')
        expect(stop?.credentials).toBe('omit')
        // The positive control: the other routes send it.
        expect(recorded.requests.find((request) => request.path === '/api/auth/sign-in')?.credentials).toBe('include')
        // The own session goes on: a route of the root still answers.
        expect((await auth.listSessions()).length).toBeGreaterThan(0)
    })

    // A connection with an offline queue reports a 4003 as the end of the session of its socket.
    it('the end of the session of the impersonation ends the impersonation only', async () => {
        const { auth } = await root()
        await auth.impersonate(targetId)
        const link = authLinkOf(auth)
        if (link === undefined) throw new Error('the auth object has no link')
        const token = await link.tokenFor('connect')
        await link.sessionEnded(sessionOfToken(token ?? ''))
        expect(auth.impersonating).toBeNull()
        expect(auth.state).toBe('signedIn')
        expect((await auth.listSessions()).length).toBeGreaterThan(0)
    })

    it('a member cannot impersonate', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await auth.signIn('tina@example.test', PASSWORD)
        expect(await codeOf(auth.impersonate(rootId))).toBe('forbidden')
        expect(auth.impersonating).toBeNull()
    })
})
