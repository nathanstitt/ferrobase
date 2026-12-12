// The provider helpers of `@ferrobase/client/auth` (plan Task 35; 1c spec sections 20 and 25), against
// `ferrobase-test serve --test-provider` (tests/auth-server.ts). The app's `open` gets the URL of R35; the test is the
// browser: it follows each redirect with `fetch` and a cookie jar of its own (R35, the test provider, R36) to the
// return URL, which `finishProvider` reads. The test provider signs in the subject of the `login_hint` that the test
// adds to its URL. Each wait is on an event.

import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { type Auth, createAuth, type IdentityView } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'

// The native module needs React Native: only `systemBrowser` of `native.ts` is under test here.
vi.mock('react-native-keychain', () => ({
    ACCESSIBLE: {},
    SECURITY_LEVEL: {},
    getGenericPassword: async () => false,
    getSecurityLevel: async () => null,
    resetGenericPassword: async () => true,
    setGenericPassword: async () => false,
}))

const PROVIDER = 'idp'
const WEB_RETURN = 'http://localhost/oauth#code={token}'
const NATIVE_RETURN = 'com.example.app:/oauth#code={token}'

let server: AuthServer

beforeAll(async () => {
    server = await startAuthServer({
        testProvider: true,
        set: [`auth.urls.oauthReturn=${WEB_RETURN}`, `auth.urls.oauthReturnNative=${NATIVE_RETURN}`, 'auth.urls.invite=http://localhost/invite#token={token}'],
    })
    await server.oidcProvider(PROVIDER)
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    vi.unstubAllGlobals()
})

/** A new auth object of the test server, with its own stores. */
function newAuth(fetcher?: typeof fetch): Auth {
    return createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), ...(fetcher === undefined ? {} : { fetch: fetcher }) })
}

/** A new user named `name`, signed in with the password on a new auth object. */
async function signedIn(name: string): Promise<{ auth: Auth; id: string }> {
    const id = await server.createUser(name)
    const auth = newAuth()
    await auth.signIn(`${name}@example.test`, PASSWORD)
    return { auth, id }
}

/** The code of the FerrobaseError that `work` rejects with. */
async function codeOf(work: Promise<unknown>): Promise<string> {
    try {
        await work
    } catch (error) {
        if (error instanceof FerrobaseError) return error.code
        throw error
    }
    throw new Error('the call did not fail')
}

/** A URL of the public URL (`http://localhost`) on the test server's real address. */
function onServer(url: string): string {
    const parsed = new URL(url)
    return `${server.url}${parsed.pathname}${parsed.search}`
}

/** The `Location` of a redirect; a test failure for any other answer. */
function locationOf(response: Response, step: string): string {
    const location = response.headers.get('location')
    if (response.status !== 302 || location === null) throw new Error(`${step} answered ${response.status}, not a redirect`)
    return location
}

/**
 * The browser of a test, from the URL of R35 to the return URL: R35 (its cookie goes into the jar), the test provider
 * (where `subject` signs in), and R36 with the cookie. With `providerError`, the provider's redirect carries
 * `error=access_denied` in place of its code.
 */
async function follow(go: string, subject: string, options: { providerError?: boolean } = {}): Promise<string> {
    const atGo = await fetch(onServer(go), { redirect: 'manual' })
    const jar = atGo.headers.getSetCookie().map((line) => line.split(';')[0] ?? '')
    const toProvider = new URL(locationOf(atGo, 'R35'))
    toProvider.searchParams.set('login_hint', subject)
    const back = new URL(locationOf(await fetch(toProvider, { redirect: 'manual' }), 'the provider'))
    if (options.providerError === true) {
        back.searchParams.delete('code')
        back.searchParams.set('error', 'access_denied')
    }
    const atCallback = await fetch(onServer(back.href), { redirect: 'manual', headers: { cookie: jar.join('; ') } })
    return locationOf(atCallback, 'R36')
}

/** `startProvider` with an `open` that keeps the URL it gets; the URL. */
async function started(auth: Auth, purpose: 'sign_in' | 'link' | 'invite' | 'reauth', options: { inviteToken?: string; native?: boolean } = {}): Promise<string> {
    const opened: string[] = []
    await auth.startProvider(PROVIDER, purpose, { ...options, open: (url) => void opened.push(url) })
    expect(opened).toHaveLength(1)
    const [url] = opened
    if (url === undefined) throw new Error('open got no URL')
    return url
}

/** A whole flow of `purpose` on `auth`, where `subject` signs in at the provider; the answer of `finishProvider`. */
async function flow(auth: Auth, purpose: 'sign_in' | 'link' | 'invite' | 'reauth', subject: string, options: { inviteToken?: string; name?: string } = {}) {
    const go = await started(auth, purpose, options.inviteToken === undefined ? {} : { inviteToken: options.inviteToken })
    return auth.finishProvider(await follow(go, subject), options.name === undefined ? {} : { name: options.name })
}

/** The identity of an answer of `finishProvider` for `link`. */
function identityOf(answer: unknown): IdentityView {
    if (typeof answer !== 'object' || answer === null || !('id' in answer) || !('provider' in answer)) {
        throw new Error(`not an identity: ${JSON.stringify(answer)}`)
    }
    return answer as IdentityView
}

/** The ids of the user's identities, from R6. */
async function identities(auth: Auth): Promise<string[]> {
    const me = (await (await auth.fetch('/api/auth/me')).json()) as { identities: { id: string }[] }
    return me.identities.map((identity) => identity.id)
}

/** A user named `name` whose identity of the test provider is `subject`. */
async function linked(name: string, subject: string): Promise<string> {
    const { auth, id } = await signedIn(name)
    identityOf(await flow(auth, 'link', subject))
    return id
}

describe('startProvider and finishProvider', () => {
    it('opens the URL of R35 through open; with no sessionStorage the verifier is in memory; finishProvider reads #code and gives the session', async () => {
        const id = await linked('alice', 'alice-sub')
        // Node 26 has a `sessionStorage` of its own: a native app has none.
        vi.stubGlobal('sessionStorage', undefined)
        const auth = newAuth()
        const go = await started(auth, 'sign_in')
        expect(go.startsWith('http://localhost/api/auth/oauth/go?flow=')).toBe(true)
        const back = await follow(go, 'alice-sub')
        expect(back.startsWith('http://localhost/oauth#code=')).toBe(true)
        const answer = await auth.finishProvider(back)
        expect('session' in answer).toBe(true)
        expect(auth.state).toBe('signedIn')
        expect(auth.user?.id).toBe(id)
        // The connection's token source works with the new session.
        expect(typeof (await auth.accessToken())).toBe('string')
    })

    it('#error=provider_error throws that code', async () => {
        const auth = newAuth()
        const back = await follow(await started(auth, 'sign_in'), 'nobody-sub', { providerError: true })
        expect(back).toContain('#error=provider_error')
        expect(await codeOf(auth.finishProvider(back))).toBe('provider_error')
        expect(auth.state).not.toBe('signedIn')
    })

    it('a finishProvider in a new createAuth (no verifier) throws invalid_token', async () => {
        await linked('erin', 'erin-sub')
        vi.stubGlobal('sessionStorage', undefined)
        const back = await follow(await started(newAuth(), 'sign_in'), 'erin-sub')
        const other = newAuth()
        expect(await codeOf(other.finishProvider(back))).toBe('invalid_token')
        expect(other.state).not.toBe('signedIn')
    })

    it('the verifier is used one time: a second finishProvider of the same return URL throws invalid_token', async () => {
        await linked('frank', 'frank-sub')
        const auth = newAuth()
        const back = await follow(await started(auth, 'sign_in'), 'frank-sub')
        expect('session' in (await auth.finishProvider(back))).toBe(true)
        expect(await codeOf(auth.finishProvider(back))).toBe('invalid_token')
    })

    it('on web the verifier is in sessionStorage: the page of the return URL, a new createAuth, finishes the flow', async () => {
        const id = await linked('carol', 'carol-sub')
        const values = new Map<string, string>()
        vi.stubGlobal('sessionStorage', {
            getItem: (key: string) => values.get(key) ?? null,
            setItem: (key: string, value: string) => void values.set(key, value),
            removeItem: (key: string) => void values.delete(key),
        })
        const go = await started(newAuth(), 'sign_in')
        expect(values.size).toBe(1)
        const page = newAuth()
        const answer = await page.finishProvider(await follow(go, 'carol-sub'))
        expect('session' in answer).toBe(true)
        expect(page.user?.id).toBe(id)
        expect(values.size).toBe(0)
    })

    it('native: true returns to the native template, and the code ends the flow', async () => {
        const id = await linked('gina', 'gina-sub')
        const auth = newAuth()
        const back = await follow(await started(auth, 'sign_in', { native: true }), 'gina-sub')
        expect(back.startsWith('com.example.app:/oauth#code=')).toBe(true)
        expect('session' in (await auth.finishProvider(back))).toBe(true)
        expect(auth.user?.id).toBe(id)
    })

    it('an invite flow consumes the invite and signs the new user in with its name', async () => {
        const invited = await server.invite('dave')
        const auth = newAuth()
        const answer = await flow(auth, 'invite', 'dave-sub', { inviteToken: invited.token, name: 'Dave Provider' })
        expect('session' in answer).toBe(true)
        expect(auth.user?.id).toBe(invited.id)
        expect(auth.user?.name).toBe('Dave Provider')
    })

    it('with no open and no location, startProvider rejects before R34', async () => {
        const recorder = recordingFetch()
        const auth = newAuth(recorder.fetch)
        expect(await codeOf(auth.startProvider(PROVIDER, 'sign_in'))).toBe('invalid_request')
        expect(recorder.count('/api/auth/oauth/start')).toBe(0)
    })
})

/** A `sessionStorage` of a test, over `values`. */
function stubSessionStorage(values: Map<string, string>): void {
    vi.stubGlobal('sessionStorage', {
        getItem: (key: string) => values.get(key) ?? null,
        setItem: (key: string, value: string) => void values.set(key, value),
        removeItem: (key: string) => void values.delete(key),
    })
}

describe('the return URL (review 36, items 1 to 4)', () => {
    it('a URL that is not of the return template is refused before the verifier is taken: the flow stays (Q1, Q2)', async () => {
        const id = await linked('quinn', 'quinn-sub')
        vi.stubGlobal('sessionStorage', undefined)
        const auth = newAuth()
        const back = await follow(await started(auth, 'sign_in', { native: true }), 'quinn-sub')
        const code = back.slice(back.indexOf('#'))
        expect(await codeOf(auth.finishProvider('evil.app://anything#error=access_denied'))).toBe('invalid_token')
        expect(await codeOf(auth.finishProvider(`https://evil.example/x${code}`))).toBe('invalid_token')
        expect(await codeOf(auth.finishProvider(`com.example.app:/other${code}`))).toBe('invalid_token')
        expect(auth.state).not.toBe('signedIn')
        // The positive control: the real return URL still ends the flow.
        expect('session' in (await auth.finishProvider(back))).toBe(true)
        expect(auth.user?.id).toBe(id)
    })

    it('an #error= value that is not a code of a provider flow is provider_error', async () => {
        vi.stubGlobal('sessionStorage', undefined)
        const auth = newAuth()
        await started(auth, 'sign_in')
        expect(await codeOf(auth.finishProvider('http://localhost/oauth#error=user_disabled'))).toBe('provider_error')
        await started(auth, 'sign_in')
        expect(await codeOf(auth.finishProvider('http://localhost/oauth#error=invalid_token'))).toBe('invalid_token')
    })

    it('when open throws, the kept verifier is removed (Q4)', async () => {
        const values = new Map<string, string>()
        stubSessionStorage(values)
        const auth = newAuth()
        const failed = auth.startProvider(PROVIDER, 'sign_in', {
            open: () => {
                throw new Error('no browser')
            },
        })
        await expect(failed).rejects.toThrow('no browser')
        expect(values.size).toBe(0)
    })

    it('on web, a finish removes the fragment of the page with history.replaceState', async () => {
        await linked('rosa', 'rosa-sub')
        const values = new Map<string, string>()
        stubSessionStorage(values)
        const back = await follow(await started(newAuth(), 'sign_in'), 'rosa-sub')
        const replaced: (string | URL | null | undefined)[] = []
        vi.stubGlobal('location', { href: back })
        vi.stubGlobal('history', { state: null, replaceState: (_data: unknown, _unused: string, url?: string | URL | null) => void replaced.push(url) })
        const page = newAuth()
        expect('session' in (await page.finishProvider(back))).toBe(true)
        expect(replaced).toEqual(['http://localhost/oauth'])
    })
})

describe('link, reauth and unlinkIdentity', () => {
    it('a reauth flow of a user with TOTP takes totp or recoveryCode (review 36, item 5)', async () => {
        const { auth } = await signedIn('tess')
        await auth.reauth({ password: PASSWORD })
        identityOf(await flow(auth, 'link', 'tess-sub'))
        const { secret } = await auth.startMfaEnrol()
        const { recoveryCodes } = await auth.confirmMfaEnrol(await server.totpCode(secret))
        await server.advanceClock(30_000)
        const totp = await server.totpCode(secret)
        const proof = await auth.finishProvider(await follow(await started(auth, 'reauth'), 'tess-sub'), { totp })
        expect(proof).toMatchObject({ provedAt: expect.any(Number), validUntil: expect.any(Number) })
        const recoveryCode = recoveryCodes[0] ?? ''
        const second = await auth.finishProvider(await follow(await started(auth, 'reauth'), 'tess-sub'), { recoveryCode })
        expect(second).toMatchObject({ provedAt: expect.any(Number), validUntil: expect.any(Number) })
        // A used recovery code is no proof.
        expect(await codeOf(auth.finishProvider(await follow(await started(auth, 'reauth'), 'tess-sub'), { recoveryCode }))).toBe('invalid_code')
    })

    it('a link flow after reauth gives the identity; a reauth flow gives a proof; unlinkIdentity removes the identity', async () => {
        const { auth } = await signedIn('bob')
        await auth.reauth({ password: PASSWORD })
        const identity = identityOf(await flow(auth, 'link', 'bob-sub'))
        expect(identity.provider).toBe(PROVIDER)
        expect(await identities(auth)).toEqual([identity.id])
        const proof = await flow(auth, 'reauth', 'bob-sub')
        expect(proof).toMatchObject({ provedAt: expect.any(Number), validUntil: expect.any(Number) })
        await auth.unlinkIdentity(identity.id)
        expect(await identities(auth)).toEqual([])
        expect(await codeOf(auth.unlinkIdentity(identity.id))).toBe('not_found')
    })
})

describe('systemBrowser (native)', () => {
    it('opens the URL with Linking.openURL', async () => {
        const { systemBrowser } = await import('../src/auth/native.ts')
        const opened: string[] = []
        await systemBrowser({ openURL: async (url) => opened.push(url) })('https://example.test/api/auth/oauth/go?flow=x')
        expect(opened).toEqual(['https://example.test/api/auth/oauth/go?flow=x'])
    })
})
