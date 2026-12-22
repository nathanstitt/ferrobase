// The start of a connection while a sign-in runs (the queue-read step of e2e-native, G39 device runs): `connect` asks
// for a token while the auth state is `unknown`, so the auth module starts a refresh; the sign-in can end before the
// refresh fails. No server: the fetch of the auth module and the socket are the test's own, so the order is exact.
import { describe, expect, it } from 'vitest'
import { type Auth, createAuth, memoryStorage } from '../src/auth/index.ts'
import { authLinkOf } from '../src/auth/link.ts'
import { connect } from '../src/index.ts'
import { FakeSocket } from './fake-socket.ts'

const SESSION = {
    accessToken: 'token-of-the-sign-in',
    expiresAt: Date.now() + 3_600_000,
    user: { id: 'U1' },
    session: { id: 'S1' },
}

function answer(status: number, body: unknown): Response {
    return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })
}

// A function, not one `Response`: the body of a `Response` can be read one time only.
const noRefreshToken = () => answer(401, { error: { code: 'invalid_refresh', message: 'no refresh token' } })

/** Runs the microtasks until `done` is true (at most 1000 turns). */
async function settle(done: () => boolean): Promise<void> {
    for (let turn = 0; turn < 1000 && !done(); turn += 1) {
        await null
    }
}

/** An auth module whose requests wait until the test answers them, by path. */
function heldAuth() {
    const held = new Map<string, (response: Response) => void>()
    const fetch = ((input: string) =>
        new Promise<Response>((resolve) => {
            held.set(new URL(input).pathname, resolve)
        })) as typeof globalThis.fetch
    const auth = createAuth({ url: 'http://auth.test', storage: memoryStorage(), plainStorage: memoryStorage(), fetch })
    const respond = (path: string, response: Response) => {
        const resolve = held.get(`/api/auth/${path}`)
        if (resolve === undefined) throw new Error(`no request of ${path}`)
        resolve(response)
    }
    return { auth, held, respond }
}

function socketFactory() {
    const sockets: FakeSocket[] = []
    const factory = () => {
        const socket = new FakeSocket()
        sockets.push(socket)
        return socket as unknown as WebSocket
    }
    return { sockets, factory }
}

describe('a connection that starts while a sign-in runs', () => {
    it('opens its socket when the sign-in ends before the start refresh fails', async () => {
        const { auth, held, respond } = heldAuth()
        const signedIn = auth.signIn('alice', 'password')
        const { sockets, factory } = socketFactory()
        const made = connect({ url: 'ws://auth.test/ws', auth, webSocketFactory: factory })
        await settle(() => held.has('/api/auth/refresh'))
        expect([...held.keys()].sort()).toEqual(['/api/auth/refresh', '/api/auth/sign-in'])
        respond('sign-in', answer(200, SESSION))
        await signedIn
        expect(auth.state).toBe('signedIn')
        respond('refresh', noRefreshToken())
        await settle(() => sockets.length > 0)
        expect(sockets.length).toBe(1)
        made.close()
    })

    it('opens its socket when the start refresh fails before the sign-in ends', async () => {
        const { auth, held, respond } = heldAuth()
        const signedIn = auth.signIn('alice', 'password')
        const { sockets, factory } = socketFactory()
        const made = connect({ url: 'ws://auth.test/ws', auth, webSocketFactory: factory })
        await settle(() => held.has('/api/auth/refresh'))
        respond('refresh', noRefreshToken())
        await settle(() => auth.state === 'signedOut')
        expect(sockets.length).toBe(0)
        respond('sign-in', answer(200, SESSION))
        await signedIn
        await settle(() => sockets.length > 0)
        expect(sockets.length).toBe(1)
        made.close()
    })
})

describe('the token of a hello', () => {
    it('is the token of the sign-in that ended while the refresh of the generation before ran', async () => {
        const { auth, held, respond } = heldAuth()
        const signedIn = auth.signIn('alice', 'password')
        const link = authLinkOf(auth)
        if (link === undefined) throw new Error('createAuth gave no link')
        const token = link.tokenFor('connect')
        await settle(() => held.has('/api/auth/refresh'))
        respond('sign-in', answer(200, SESSION))
        await signedIn
        respond('refresh', noRefreshToken())
        expect(await token).toBe(SESSION.accessToken)
    })
})

describe('the wait of a connection for a sign-in', () => {
    // A token source that gives no token for a request that began before the sign-in, as a source may (the token of a
    // request belongs to the session in which it began): the wait must see the sign-in that came before it began.
    it('opens again at once when the user signed in before the wait began', async () => {
        const listeners = new Set<() => void>()
        let state: Auth['state'] = 'unknown'
        // The answer of the first token request, which the test gives after the sign-in.
        const first: { answer: ((token: string | null) => void) | null } = { answer: null }
        const auth = {
            get state() {
                return state
            },
            get user() {
                return state === 'signedIn' ? { id: 'U1' } : null
            },
            lastUserId: null,
            attach() {},
            onSignOut: () => () => {},
            subscribe(listener: () => void) {
                listeners.add(listener)
                return () => listeners.delete(listener)
            },
            accessToken(): Promise<string | null> {
                if (first.answer === null) {
                    return new Promise((resolve) => {
                        first.answer = resolve
                    })
                }
                return Promise.resolve('token-of-the-sign-in')
            },
        } as unknown as Auth
        const { sockets, factory } = socketFactory()
        const made = connect({ url: 'ws://auth.test/ws', auth, webSocketFactory: factory })
        await settle(() => first.answer !== null)
        state = 'signedIn'
        for (const listener of listeners) listener()
        first.answer?.(null)
        await settle(() => sockets.length > 0)
        expect(sockets.length).toBe(1)
        made.close()
    })
})
