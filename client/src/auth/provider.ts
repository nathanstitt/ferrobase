// The helpers of provider sign-in (1c spec sections 12.6, 20 and 25; plan Task 35). `startProvider` makes the client's
// PKCE pair, keeps the verifier, calls R34 and opens the answer's URL (R35) in the browser; the provider's redirect
// goes to the server (R36), which redirects to the app's return URL with `#code=` or `#error=`. `finishProvider` reads
// that fragment and calls R37 with the verifier. The verifier never leaves the app: a code that another app or page
// gets is of no use without it (spec 20.4).

import { FerrobaseError } from '../protocol.ts'
import type { AccountContext } from './account.ts'
import type { IdentityView, Proof, RouteRequest, SignedIn } from './http.ts'
import { sha256Hex } from './storage.ts'

/** What a provider flow is for (R34). */
export type ProviderPurpose = 'sign_in' | 'link' | 'invite' | 'reauth'

/** The options of `startProvider`. */
export interface StartProviderOptions {
    /** The invite token, for the purpose `invite` only. */
    inviteToken?: string
    /**
     * Opens the URL of R35 in the browser. Left out: `location.assign` on web. A native app gives `systemBrowser(Linking)`
     * of `@ferrobase/client/auth/native` (the system browser; RFC 8252 refuses a web view).
     */
    open?: (url: string) => void | Promise<void>
    /**
     * True for a native app: R36 returns to `auth.urls.oauthReturnNative` (a URL of the app's scheme). Left out: true in
     * React Native (`navigator.product`), else false.
     */
    native?: boolean
}

/** The options of `finishProvider`. */
export interface FinishProviderOptions {
    /** The shown name of an invited user (the purpose `invite`). */
    name?: string
    /** For `reauth` of a user with TOTP: a TOTP code (R37, as R8). */
    totp?: string
    /** For `reauth` of a user with TOTP: a recovery code in place of `totp`. */
    recoveryCode?: string
}

/** The helpers of the auth object for plan Task 35. */
export interface ProviderHelpers {
    /**
     * R34, and the URL of R35 opened through `open`. The PKCE verifier of the flow stays in this app: in
     * `sessionStorage` on web (the page of the return URL is a new page), else in the memory of this auth object. A new
     * start replaces the verifier of an earlier one. `link` needs a fresh proof (else `reauth_required`; see `reauth`);
     * `link` and `reauth` need a signed-in user.
     */
    startProvider(provider: string, purpose: ProviderPurpose, options?: StartProviderOptions): Promise<void>
    /**
     * R37 with the code of the return URL `url` (its fragment `#code=`) and the kept verifier, which is then gone.
     * `sign_in` and `invite`: the session (the state is then `signedIn`) or a pending step, as `signIn`. `link`: the
     * new identity. `reauth`: the new proof. A fragment `#error=<code>` throws that code; with no kept verifier (another
     * app, another tab, or a used one) it throws `invalid_token`.
     */
    finishProvider(url: string, options?: FinishProviderOptions): Promise<SignedIn | IdentityView | Proof>
    /** R38: removes one of the user's identities, with a fresh proof (else `reauth_required`). */
    unlinkIdentity(id: string): Promise<void>
}

/** What the auth object gives to the helpers of this module. */
export interface ProviderContext extends AccountContext {
    /** The server's URL, which names the key of the verifier in `sessionStorage`. */
    base: string
}

/** The flow that a start left for its finish. */
interface KeptFlow {
    verifier: string
    purpose: ProviderPurpose
}

const PURPOSES: readonly ProviderPurpose[] = ['sign_in', 'link', 'invite', 'reauth']

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

/** `bytes` as base64url with no padding (RFC 7636, appendix A). */
function base64Url(bytes: Uint8Array): string {
    let text = ''
    for (const byte of bytes) text += String.fromCharCode(byte)
    return btoa(text).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

/**
 * A PKCE pair (RFC 7636, S256): a verifier of 32 random bytes (43 characters) and its challenge. The SHA-256 is in plain
 * code, because React Native has no SubtleCrypto.
 */
function pkcePair(): { verifier: string; challenge: string } {
    const random = new Uint8Array(32)
    crypto.getRandomValues(random)
    const verifier = base64Url(random)
    const hex = sha256Hex(verifier)
    const digest = new Uint8Array(32)
    for (let i = 0; i < 32; i += 1) digest[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16)
    return { verifier, challenge: base64Url(digest) }
}

/** The `sessionStorage` of a browser, or null where there is none (Node, React Native). */
function sessionStorageOf(): Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null {
    return (globalThis as { sessionStorage?: Storage }).sessionStorage ?? null
}

/** True in React Native, whose `navigator.product` is `ReactNative`. */
function isReactNative(): boolean {
    return (globalThis as { navigator?: { product?: string } }).navigator?.product === 'ReactNative'
}

/** The opener of a browser page: `location.assign`, or null where there is no `location`. */
function locationOpener(): ((url: string) => void) | null {
    const location = (globalThis as { location?: { assign?: (url: string) => void } }).location
    const assign = location?.assign
    return location === undefined || typeof assign !== 'function' ? null : (url) => assign.call(location, url)
}

/** The pairs of the fragment of `url` (after `#`). */
function fragmentOf(url: string): URLSearchParams {
    const at = url.indexOf('#')
    return new URLSearchParams(at < 0 ? '' : url.slice(at + 1))
}

/** The helpers over `context`. */
export function providerHelpers(context: ProviderContext): ProviderHelpers {
    const { route, authed } = context
    const key = `ferrobase.oauth.${sha256Hex(context.base).slice(0, 16)}`
    // The flow of this auth object where there is no `sessionStorage`.
    let inMemory: KeptFlow | null = null

    function keep(flow: KeptFlow): void {
        const session = sessionStorageOf()
        if (session === null) {
            inMemory = flow
            return
        }
        session.setItem(key, JSON.stringify(flow))
    }

    // The kept flow, which is gone after this call: a verifier ends one flow.
    function take(): KeptFlow | null {
        const session = sessionStorageOf()
        if (session === null) {
            const flow = inMemory
            inMemory = null
            return flow
        }
        const text = session.getItem(key)
        session.removeItem(key)
        if (text === null) return null
        try {
            const flow: unknown = JSON.parse(text)
            if (isObject(flow) && typeof flow.verifier === 'string' && PURPOSES.includes(flow.purpose as ProviderPurpose)) {
                return { verifier: flow.verifier, purpose: flow.purpose as ProviderPurpose }
            }
        } catch {
            // Text that this module did not write: no flow.
        }
        return null
    }

    // The answer of R37 as the purpose gives it.
    async function outcome(purpose: ProviderPurpose, answer: unknown, began: number): Promise<SignedIn | IdentityView | Proof> {
        switch (purpose) {
            case 'link': {
                if (!isObject(answer) || !isObject(answer.identity) || typeof answer.identity.id !== 'string') throw malformed('identity')
                return answer.identity as unknown as IdentityView
            }
            case 'reauth': {
                if (!isObject(answer) || typeof answer.provedAt !== 'number' || typeof answer.validUntil !== 'number') throw malformed('proof')
                return { provedAt: answer.provedAt, validUntil: answer.validUntil }
            }
            case 'sign_in':
            case 'invite':
                return context.signedInWith(answer, began)
        }
    }

    return {
        async startProvider(provider, purpose, options = {}) {
            const open = options.open ?? locationOpener()
            if (open === null) {
                throw new FerrobaseError(
                    'invalid_request',
                    'startProvider needs the open option where there is no location: on React Native give systemBrowser(Linking) of @ferrobase/client/auth/native'
                )
            }
            const { verifier, challenge } = pkcePair()
            const body = {
                provider,
                purpose,
                clientChallenge: challenge,
                native: options.native ?? isReactNative(),
                ...(options.inviteToken === undefined ? {} : { inviteToken: options.inviteToken }),
            }
            const request: RouteRequest = { method: 'POST', path: '/oauth/start', body }
            const answer = purpose === 'link' || purpose === 'reauth' ? await authed(request) : await route(request)
            if (!isObject(answer) || typeof answer.url !== 'string') throw malformed('URL of the flow')
            // Before the browser leaves the page: the return page reads it.
            keep({ verifier, purpose })
            await open(answer.url)
        },
        async finishProvider(url, options = {}) {
            const fragment = fragmentOf(url)
            const error = fragment.get('error')
            const code = fragment.get('code')
            // The flow ended on the server, or this URL is no return of it: the verifier goes either way.
            const flow = take()
            if (error !== null) {
                // A code of spec 11.3; any other text of a URL that anyone can make is `invalid_token`.
                const known = /^[a-z_]{1,64}$/.test(error) ? error : 'invalid_token'
                throw new FerrobaseError(known, `The provider flow ended with ${known}`)
            }
            if (code === null || code === '') throw new FerrobaseError('invalid_token', 'The return URL has no code')
            if (flow === null) throw new FerrobaseError('invalid_token', 'This app started no provider flow, or the flow was finished')
            const body = {
                code,
                clientVerifier: flow.verifier,
                ...(options.name === undefined ? {} : { name: options.name }),
                ...(options.totp === undefined ? {} : { totp: options.totp }),
                ...(options.recoveryCode === undefined ? {} : { recoveryCode: options.recoveryCode }),
            }
            const request: RouteRequest = { method: 'POST', path: '/oauth/exchange', body }
            const began = context.generation()
            const answer = flow.purpose === 'link' || flow.purpose === 'reauth' ? await authed(request) : await route(request)
            return outcome(flow.purpose, answer, began)
        },
        async unlinkIdentity(id) {
            await authed({ method: 'DELETE', path: `/identities/${encodeURIComponent(id)}` })
        },
    }
}
