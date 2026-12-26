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

/** An auth module whose requests wait until the test answers them, by path, the oldest of a path first. */
function heldAuth() {
    const held = new Map<string, ((response: Response) => void)[]>()
    const fetch = ((input: string) =>
        new Promise<Response>((resolve) => {
            const path = new URL(input).pathname
            held.set(path, [...(held.get(path) ?? []), resolve])
        })) as typeof globalThis.fetch
    const auth = createAuth({ url: 'http://auth.test', storage: memoryStorage(), plainStorage: memoryStorage(), fetch })
    const respond = (path: string, response: Response) => {
        const [resolve, ...rest] = held.get(`/api/auth/${path}`) ?? []
        if (resolve === undefined) throw new Error(`no request of ${path}`)
        if (rest.length === 0) held.delete(`/api/auth/${path}`)
        else held.set(`/api/auth/${path}`, rest)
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

    it('is none when the user signed out while the refresh ran', async () => {
        const { auth, held, respond } = heldAuth()
        const signedIn = auth.signIn('alice', 'password')
        respond('sign-in', answer(200, SESSION))
        await signedIn
        const link = authLinkOf(auth)
        if (link === undefined) throw new Error('createAuth gave no link')
        // After a refused `hello` the token in memory is no good: the source starts a refresh.
        const token = link.tokenFor('refused')
        await settle(() => held.has('/api/auth/refresh'))
        // The server call of the sign-out stays held while the refresh ends. It first asks whose the cookie is.
        const signedOut = auth.signOut()
        await settle(() => held.get('/api/auth/refresh')?.length === 2)
        respond('refresh', noRefreshToken())
        expect(await token).toBeNull()
        respond('refresh', answer(200, SESSION))
        await settle(() => held.has('/api/auth/sign-out'))
        respond('sign-out', answer(200, {}))
        expect((await (await signedOut).server).serverEnded).toBe(true)
    })
})

describe('a connection of one user while another user signs in', () => {
    const SESSION_OF_B = { ...SESSION, accessToken: 'token-of-b', user: { id: 'U2' }, session: { id: 'S2' } }

    it('opens no socket with the token of the other user', async () => {
        const { auth, held, respond } = heldAuth()
        const signedInA = auth.signIn('alice', 'password')
        respond('sign-in', answer(200, SESSION))
        await signedInA
        const { sockets, factory } = socketFactory()
        const reported: string[] = []
        const made = connect({
            url: 'ws://auth.test/ws',
            auth,
            webSocketFactory: factory,
            onProtocolError: (error) => reported.push(error.code),
        })
        await settle(() => sockets.length > 0)
        expect(sockets.length).toBe(1)
        const first = sockets[0]
        first?.fireOpen()
        // The server refuses the token of A (close 4002): the connection asks for a new one, and a refresh starts.
        first?.fireClose(4002)
        await settle(() => held.has('/api/auth/refresh'))
        const signedInB = auth.signIn('bob', 'password')
        await settle(() => held.has('/api/auth/sign-in'))
        respond('sign-in', answer(200, SESSION_OF_B))
        await signedInB
        respond('refresh', noRefreshToken())
        await settle(() => sockets.length > 1)
        expect(sockets.length).toBe(1)
        const hellos = sockets.flatMap((socket) => socket.sent.map((text) => JSON.parse(text) as { t: string; token?: string }))
        expect(hellos.filter((frame) => frame.t === 'hello').map((frame) => frame.token)).toEqual([SESSION.accessToken])
        // The connection of U1 stopped at the sign-in of U2.
        expect(reported).toEqual(['other_user'])
        made.close()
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

    // A source that gives no token while the state is `signedIn`, at each request: the connection tries again at once one
    // time only, then waits for the next change of the state.
    it('does not try again and again while the source gives no token in signedIn', async () => {
        const listeners = new Set<() => void>()
        const asked = { count: 0, token: null as string | null }
        const auth = {
            state: 'signedIn',
            user: { id: 'U1' },
            lastUserId: null,
            attach() {},
            onSignOut: () => () => {},
            subscribe(listener: () => void) {
                listeners.add(listener)
                return () => listeners.delete(listener)
            },
            accessToken(): Promise<string | null> {
                asked.count += 1
                // A connection that loops would keep the process busy for ever: from the 10th request on, no answer.
                if (asked.count >= 10) return new Promise(() => {})
                return Promise.resolve(asked.token)
            },
        } as unknown as Auth
        const { sockets, factory } = socketFactory()
        const made = connect({ url: 'ws://auth.test/ws', auth, webSocketFactory: factory })
        await settle(() => asked.count > 2)
        expect(asked.count).toBe(2)
        expect(sockets.length).toBe(0)
        // The next change of the state: the source has a token now.
        asked.token = 'token-of-the-sign-in'
        for (const listener of listeners) listener()
        await settle(() => sockets.length > 0)
        expect(asked.count).toBe(3)
        expect(sockets.length).toBe(1)
        made.close()
    })
})
