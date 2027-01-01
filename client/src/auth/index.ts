// `@ferrobase/client/auth` (1c spec section 25): the state of the user's session, its refresh, the token source of a
// connection, and one helper for each route of `/api/auth` (MFA, OTP, API tokens and `admin` from plan Task 29). No UI.
//
// Where the tokens go (1c spec section 7.2): the server decides by the request. A browser sends `Origin`, so the refresh
// token is in the HttpOnly cookie and the answer has none; a native app or a script gets `refreshToken` in the body and
// keeps it in `storage`. The access token is in memory only. This module sends the stored refresh token when it has one,
// else the cookie, so the same code serves both.

import type { Connection } from '../connection.ts'
import { forgetInflightWritesTagged } from '../generation.ts'
import { deleteQueuesOf } from '../idb-queue.ts'
import { FerrobaseError } from '../protocol.ts'
import { type AccountHelpers, accountHelpers } from './account.ts'
import { type AdminHelpers, adminHelpers, deleteResultOf } from './admin.ts'
import {
    type AuthConfig,
    callRoute,
    type DeleteOptions,
    type DeleteResult,
    errorCodeOf,
    type EventPage,
    isSessionAnswer,
    sessionAnswerProblem,
    type InviteView,
    type PendingAnswer,
    type Proof,
    type ReauthProof,
    type RouteRequest,
    type SessionAnswer,
    type SessionRow,
    type SessionView,
    type SetupArgs,
    type SignedIn,
    type UserView,
} from './http.ts'
import { impersonation } from './impersonate.ts'
import { setAuthLink, type TokenReason } from './link.ts'
import { type MfaHelpers, mfaHelpers } from './mfa.ts'
import { type ProviderHelpers, providerHelpers } from './provider.ts'
import { type PushHelpers, pushHelpers } from './push.ts'
import { onPageBack } from '../page-events.ts'
import { cookieLock, onWeb, shared, underRefreshLock } from './refresh.ts'
import { type AuthState, createAuthStore } from './state.ts'
import { deletedTagsKeyOf, inKeyOrder, type KeyOrder, keyOrdered, keysOf, localStorageOf, memoryStorage, signedOutKeyOf, STORAGE_TIMEOUT_MS, type TokenStorage } from './storage.ts'
import { clockOffsetOf, sessionOfToken } from './token-claims.ts'

export type {
    AdminUserPage,
    AdminUserRow,
    ApiTokenRow,
    AuthConfig,
    AuthEventName,
    CreatedApiToken,
    DeleteOptions,
    DeleteResult,
    EventFilter,
    EventPage,
    EventRow,
    IdentityView,
    InviteArgs,
    Invited,
    InviteView,
    IssuedInvite,
    IssuedReset,
    MfaConfirmed,
    MfaEnrolment,
    OrgSettings,
    OtpIssued,
    PendingAnswer,
    Proof,
    ProviderArgs,
    ProviderForce,
    ProviderRow,
    ReauthProof,
    Scope,
    SecondFactor,
    SendMail,
    SessionAnswer,
    SessionKind,
    SessionRow,
    SessionView,
    SetupArgs,
    SignedIn,
    UserView,
} from './http.ts'
export { tokenFromLocation } from './account.ts'
export type { AdminHelpers } from './admin.ts'
export { isSeatRefused, SEAT_CODES } from './admin.ts'
export type { MfaHelpers } from './mfa.ts'
export type { NewPushDevice, PushDevice, PushHelpers } from './push.ts'
export type { FinishProviderOptions, ProviderHelpers, ProviderPurpose, StartProviderOptions } from './provider.ts'
export type { TokenReason } from './link.ts'
export { REFRESH_LOCK, SIGN_IN_STEAL_MS, YIELD_CHANNEL } from './refresh.ts'
export type { AuthState } from './state.ts'
export { localStorageOf, memoryStorage } from './storage.ts'
export type { TokenStorage } from './storage.ts'

/** `auth.accessToken()` gives a token that is valid for at least this many ms more (1c spec section 25). */
export const ACCESS_TOKEN_MARGIN_MS = 60_000

/**
 * What the server did at a sign-out. `serverEnded` is false when the server did not end the session (no network, a
 * request past `requestTimeoutMs`, or an error answer, in `error`): on web the refresh cookie can then stay live on the
 * server until a later sign-out succeeds or the session ends.
 */
export type ServerSignOut = { serverEnded: true; error: null } | { serverEnded: false; error: FerrobaseError }

/**
 * What the local stores did at a sign-out (review of Task 18): the refresh token removed from `storage`, and
 * `lastUserId` and the "signed out" mark written to `plainStorage`. `stored` is false when a step failed (`error` names
 * the first failure). `markInMemoryOnly` is true when the mark could not be written: this process does not sign in
 * again by itself, but a new process can, with a refresh token or a cookie that is still live.
 */
export interface LocalSignOut {
    stored: boolean
    error: FerrobaseError | null
    markInMemoryOnly: boolean
}

/**
 * The result of `signOut()` and `signOutAll()`, which resolve when the local sign-out is done: they never wait for the
 * network (review of Task 17) or for a store (review of Task 18). The state is `signedOut` then. `server` resolves when
 * the server answered (or the request failed); `storage` resolves when the stores are written (or a write failed).
 * Neither rejects.
 *
 * A sign-out does one refresh before its request, to see whose the cookie is. `server.error.code` is `user_changed`
 * when it is of another user (another tab signed in): nothing was sent. This browser then has no credential of the
 * session of the user who signs out; the server ends that session at its idle end. One exception: a `signOutAll()` with
 * a live access token of that user sends R5 with it and no cookie, and is a normal sign-out everywhere.
 */
export interface SignOutResult {
    server: Promise<ServerSignOut>
    storage: Promise<LocalSignOut>
}

/** The default of `requestTimeoutMs`. */
export const REQUEST_TIMEOUT_MS = 30_000

/**
 * The longest wait for the answer of R3. The rule of the server's `auth.refreshGraceSeconds`: grace ≥ 2 × this + 10 s
 * (60 ≥ 60).
 */
export const REFRESH_TIMEOUT_MS = 25_000

/** The waits after failed refresh cycles; the last one is for each later failure. */
const REFRESH_BACKOFF_MS = [5_000, 15_000, 45_000, 60_000] as const

/** The shortest time from the end of a failed refresh cycle to a cycle that `renewNow` starts. */
export const RENEW_NOW_GAP_MS = 5_000

export { STORAGE_TIMEOUT_MS } from './storage.ts'

/** The longest delay of a timer. */
const MAX_TIMER_MS = 2 ** 31 - 1

/**
 * `store` as the auth module uses it: the calls of one key run in order, and each has a time limit. `readsUnsaved` is for
 * the key store only (see {@link timedStorage}).
 */
function orderedStorage(store: TokenStorage, timeoutMs: number, readsUnsaved = false): TokenStorage {
    const order = inKeyOrder(timeoutMs)
    return keyOrdered(timedStorage(store, timeoutMs, order, readsUnsaved), order)
}

/**
 * `store` with a time limit on each operation: an operation that does not settle in `timeoutMs` fails with `storage`.
 * A late failure of the operation is then dropped (it is no unhandled rejection).
 *
 * A write can land after a later write of the same key was asked for: after its time limit, or after a sign-out or a
 * sign-in wrote the key again (review of Task 20, item 2). Then the value of the latest write is written again, so a
 * late refresh token never stays after the removal of a sign-out. That write runs in `order`, as each other call of the
 * key.
 *
 * With `readsUnsaved`, while the store does not have the value of the latest write (the write runs or failed, or an
 * older one landed after it), `get` gives that value and not the old one of the store: the server permits one second use
 * of a refresh token, and then ends the session (G153). The key leaves this memory when the store has the value. Not for
 * the plain store: the tabs share `localStorage`, and a value of this memory would hide a newer one of another tab.
 */
function timedStorage(store: TokenStorage, timeoutMs: number, order: KeyOrder, readsUnsaved: boolean): TokenStorage {
    // Each key whose latest value the store may not have. `latest` is a new object for each call of `set`, so that two
    // writes of one value are not the same; `running` counts the writes that did not settle, each of which can still
    // change the store.
    interface Unsaved {
        latest: { value: string | null }
        running: number
        stored: boolean
    }
    const unsaved = new Map<string, Unsaved>()
    const limited = <T>(work: Promise<T>, what: string): Promise<T> => {
        let timer: ReturnType<typeof setTimeout> | undefined
        const late = new Promise<never>((_resolve, reject) => {
            timer = setTimeout(() => reject(new FerrobaseError('storage', `The store did not ${what} within ${timeoutMs} ms`)), timeoutMs)
        })
        work.catch(() => undefined)
        return Promise.race([work, late]).finally(() => clearTimeout(timer))
    }
    // Writes the latest value of `entry`. When it lands and the latest write of the key is another one, that value is
    // written again. So a repair that lands late is repaired too; each new repair needs a newer write.
    const put = (key: string, entry: Unsaved): Promise<void> => {
        const marker = entry.latest
        entry.running += 1
        const settled = () => {
            entry.running -= 1
            if (entry.stored && entry.running === 0) unsaved.delete(key)
        }
        let work: Promise<void>
        try {
            work = store.set(key, marker.value)
        } catch (error) {
            work = Promise.reject(error)
        }
        work.then(
            () => {
                entry.stored = entry.latest === marker
                if (!entry.stored) rewrite(key)
                settled()
            },
            () => settled()
        )
        return work
    }
    const write = (key: string, value: string | null): Promise<void> => {
        const latest = { value }
        const entry = unsaved.get(key) ?? { latest, running: 0, stored: false }
        entry.latest = latest
        entry.stored = false
        unsaved.set(key, entry)
        return put(key, entry)
    }
    // The value is read when the write starts: a write that was asked for before it is not undone. A key that is no
    // longer in `unsaved` has its latest value in the store.
    const rewrite = (key: string) => {
        order(key, async () => {
            const entry = unsaved.get(key)
            if (entry !== undefined) await limited(put(key, entry), 'answer a write')
        }).catch(() => undefined)
    }
    return {
        get: (key) => {
            const entry = readsUnsaved ? unsaved.get(key) : undefined
            return entry === undefined ? limited(store.get(key), 'answer a read') : Promise.resolve(entry.latest.value)
        },
        set: (key, value) => limited(write(key, value), 'answer a write'),
    }
}

export interface CreateAuthOptions {
    /** The server's URL: `https://app.example.com`. */
    url: string
    /**
     * The store of the refresh token of a native app or a script (the OS key store on native). On web the cookie holds
     * it, and this store stays empty. Left out: memory only, so a new process starts signed out.
     */
    storage?: TokenStorage
    /** The store of `lastUserId`, which is not a secret. Left out: `localStorage` where it exists, else memory. */
    plainStorage?: TokenStorage
    /** The `fetch` of each request. Left out: the global one. */
    fetch?: typeof fetch
    /**
     * The longest wait for the answer of a route, in ms; then the request is aborted and counts as a failure of the
     * network. Left out: {@link REQUEST_TIMEOUT_MS}.
     */
    requestTimeoutMs?: number
    /**
     * The longest wait for one read or write of `storage` or `plainStorage`, in ms; then the operation fails with
     * `storage`, and the next store operations run (review of Task 19). The calls of one key run in order; the time
     * starts when the call starts, not while it waits for the earlier ones. An integer from 1 to 2147483647, else
     * `createAuth` throws `TypeError`. Left out: {@link STORAGE_TIMEOUT_MS}.
     */
    storageTimeoutMs?: number
}

export interface Auth extends AccountHelpers, MfaHelpers, ProviderHelpers {
    /** The helpers of the admin routes (1c spec section 12.7). */
    readonly admin: AdminHelpers
    /** The helpers of the push device routes. `signOut` leaves the devices: call `push.removeDevice` before it. */
    readonly push: PushHelpers
    /** `unknown` until the first refresh answers, then `signedOut`, `pending` (a pending step) or `signedIn`. */
    readonly state: AuthState
    /** The user of the last session answer. */
    readonly user: UserView | null
    /** The session of the last session answer. */
    readonly session: SessionView | null
    /** The pending step of the last sign-in, while the state is `pending`. */
    readonly pending: PendingAnswer | null
    /**
     * The id of the last signed-in user, kept between starts in `plainStorage` (ruling R-d): an offline cold start opens
     * the queue of that user before the first refresh answers. A sign-out clears it; a close 4003 and `invalid_refresh`
     * keep it.
     */
    readonly lastUserId: string | null
    /**
     * True while a sign-in on web waits for the refresh lock (G175): the sign-in aborted the refresh or sign-out of each
     * tab, and waits until the lock is free, or until it takes the lock after {@link SIGN_IN_STEAL_MS}. It stays false
     * when the lock is free at the sign-in. Show it on the sign-in button. Always false in React Native and in Node.
     */
    readonly signInWaiting: boolean
    /** Calls `listener` one time for each change of the fields above. The result ends the listening. */
    subscribe(listener: () => void): () => void
    /**
     * Calls `listener` at `signOut()` and `signOutAll()`, before the tokens go (ruling R-d), in order, each after the last
     * one settled. A close 4003 calls none. A connection with a queue adds its `signOut()` here.
     */
    onSignOut(listener: () => void | Promise<void>): () => void
    /** The one refresh (R3) of the start: the stored token, or the cookie. `invalid_refresh` gives `signedOut`. */
    start(): Promise<void>
    /**
     * An access token that is valid for {@link ACCESS_TOKEN_MARGIN_MS} more, or null when no user is signed in. While a
     * socket of an attached connection is open it asks with the `token` frame, else with a refresh (R3).
     */
    accessToken(): Promise<string | null>
    /**
     * Ends the wait after failed refresh cycles and renews now: as `accessToken()`. Within {@link RENEW_NOW_GAP_MS} of
     * the last failed cycle it waits for the rest of that time first. The count of failed cycles stays. It also calls
     * `reconnectNow()` of the attached connection.
     */
    renewNow(): Promise<string | null>
    /**
     * `fetch` with the bearer of the session. A path that starts with `/` is on the server's URL. After `token_expired` it
     * gets a new token and tries one time more; when it gets none (the session ended, or a sign-out came), it rejects with
     * `signed_out`, not with the 401 answer. With no user signed in it rejects with `signed_out`. When a refresh while
     * it waits gives the session of another user (another tab signed in: the tabs share the refresh cookie), it rejects
     * with `user_changed`, the request is not sent with that user's token, and the state is `signedOut`. A sign-in of
     * another user with this object while it waits gives `other_user`. The bearer routes of this object do the same.
     */
    fetch(input: string, init?: RequestInit): Promise<Response>
    /** Lets `accessToken()` use the `token` frame of `connection`. `connect({ auth })` calls it. */
    attach(connection: Connection): void
    /** R1. */
    config(): Promise<AuthConfig>
    /** R2: a session (the state is then `signedIn`), or a pending step (`pending`). */
    signIn(name: string, password: string): Promise<SignedIn>
    /**
     * Takes the session answer of an app route that started a session (`ctx.auth.sessions.start`) and becomes signed in
     * with it, as a sign-in does. A browser answer has no `refreshToken`: the server set the refresh cookie already. A
     * native answer has one, and it goes in `storage`. An answer of another shape throws `TypeError`; a sign-out or a
     * sign-in that comes while it writes rejects with `signed_out`.
     */
    adoptSession(answer: SessionAnswer): Promise<void>
    /**
     * The state is `signingOut` at once; R4 starts in the background; the `onSignOut` listeners run, then the tokens and
     * `lastUserId` go, and the state is `signedOut`. It resolves then, with no wait for the network; `result.server`
     * tells whether R4 ended the session on the server.
     */
    signOut(): Promise<SignOutResult>
    /** As `signOut()`, with R5: each session of the user ends (with `apiTokens`, also each API token). */
    signOutAll(options?: { apiTokens?: boolean }): Promise<SignOutResult>
    /** R8: a new proof of the user (step-up). */
    reauth(proof: ReauthProof): Promise<Proof>
    /** R7: a new shown name. */
    updateProfile(patch: { name: string }): Promise<UserView>
    /** R57: deletes the user's own account, with a fresh proof. The rows stay; the packages run their offboard. After a
     * delete (not a dry run) the session is gone and the auth object is signed out. */
    deleteAccount(options?: DeleteOptions): Promise<DeleteResult>
    /** R9: the user's live sessions. */
    listSessions(): Promise<SessionRow[]>
    /** R10: ends one of the user's sessions. */
    endSession(id: string): Promise<void>
    /** R11: a page of the user's own events, newest first. */
    events(page?: { before?: number; limit?: number }): Promise<EventPage>
    /** The target of a live impersonation, or null (1c spec section 21). `user` stays the superuser. */
    readonly impersonating: UserView | null
    /**
     * R33 (a superuser, signed in or proved again in the last minutes): the impersonation token goes in memory in front
     * of the own session, and each connection of this auth object connects again as `user`. A connection with an
     * offline queue stops: its queue is of the superuser. The routes of this object keep the own session.
     */
    impersonate(user: string): Promise<void>
    /** R4 with the impersonation token; the connections go back to the own session, with no new sign-in. */
    stopImpersonation(): Promise<void>
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

/** The session answer in `body`, checked for the fields that this module reads. */
function sessionAnswerOf(body: unknown): SessionAnswer {
    if (!isSessionAnswer(body)) {
        throw malformed('session answer')
    }
    // The fields that this module does not read are passed on as the server gave them.
    return body
}

/** True for a host name of the local machine: plain `http:` is allowed only there (`auth.fetch`). */
function isLoopback(hostname: string): boolean {
    return hostname === 'localhost' || hostname === '[::1]' || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(hostname)
}

/** A failure of the network: `fetch` rejects with something that is not an answer of the server. */
function isNetworkFailure(error: unknown): boolean {
    return !(error instanceof FerrobaseError)
}

/**
 * The answers of R3 that end the local session: the server holds no live session for the token. `refresh_superseded`
 * is not one: the session lives, and only the token that was sent is behind a newer one.
 */
const ENDED_CODES: ReadonlySet<string> = new Set(['invalid_refresh', 'user_disabled', 'session_ended'])

const isSuperseded = (error: unknown) => error instanceof FerrobaseError && error.code === 'refresh_superseded'

// A `TypeError`, as `fetch` gives for the network: the callers keep the session and try again later.
const supersededFailure = () => new TypeError('The refresh token that was sent is behind a newer one: a later call sends the newer one')

/** The value of the sign-out mark after an account delete (G147). A user id has no `:`, so it is no user's. */
const DELETED_MARK = ':deleted'

/** True for a mark that stops each user: `1` (a sign-out that knew no user), or the mark of an account delete. */
const stopsEachUser = (mark: string) => mark === '1' || mark === DELETED_MARK

/** The Web Lock of the delete marks: two tabs change them one at a time, so none is lost. */
const DELETED_LOCK = 'ferrobase-deleted'

/** The stored tags of the deleted accounts. */
function tagsOf(text: string | null): string[] {
    try {
        const parsed: unknown = text === null ? [] : JSON.parse(text)
        return Array.isArray(parsed) ? parsed.filter((tag): tag is string => typeof tag === 'string') : []
    } catch {
        return []
    }
}

export function createAuth(options: CreateAuthOptions): Auth {
    const base = options.url.replace(/\/+$/, '')
    const fetcher = options.fetch ?? ((input, init) => globalThis.fetch(input, init))
    const storageTimeoutMs = options.storageTimeoutMs ?? STORAGE_TIMEOUT_MS
    // A timer runs a delay outside this range after 1 ms: each call would be passed by, and the calls would overlap.
    if (!Number.isInteger(storageTimeoutMs) || storageTimeoutMs < 1 || storageTimeoutMs > MAX_TIMER_MS) {
        throw new TypeError(`createAuth: storageTimeoutMs must be an integer from 1 to ${MAX_TIMER_MS}, not ${String(storageTimeoutMs)}`)
    }
    const storage = orderedStorage(options.storage ?? memoryStorage(), storageTimeoutMs, true)
    const plainStorage = orderedStorage(options.plainStorage ?? localStorageOf() ?? memoryStorage(), storageTimeoutMs)
    const store = createAuthStore()
    const keys = keysOf(base)
    const deletedKey = deletedTagsKeyOf(base)
    // The server's tag of the user of the last session answer: a delete of the account removes kept writes by it (G147).
    let named: { user: string; tag: string } | null = null
    // The user of a sign-in that has its answer and writes the stores: a delete of another account must not end it.
    let signingIn: { user: string } | null = null
    const signOutListeners = new Set<() => void | Promise<void>>()
    // The access token of the session, in memory only. `expiresAt` is on the server clock; `offset` is the server time
    // minus the local time when the token came (`clockOffsetOf`), so `liveToken` judges the end on the server clock.
    let access: { token: string; expiresAt: number; offset: number } | null = null
    // The session of the refresh token that the last write put in `storage`, so that the end of a session never removes
    // the token of another one. Null when this process wrote none.
    let storedSession: string | null = null
    // The refresh token that this process wrote last, in memory. A sign-out after `refresh_superseded` ends its own
    // session with it (R4): the store can hold the token of another process by then, also of another user. Null when this
    // process wrote none, or when its session ended here.
    let storedToken: string | null = null
    // The sessions that ended here: an answer of one that comes late (a refresh that the server answered before the end)
    // is dropped, so that it never signs that session in again.
    const endedSessions = new Set<string>()
    // The connection whose `token` frame `accessToken()` may use.
    let attached: Connection | null = null
    let starting: Promise<void> | null = null
    // The last `start()` failed because of the network: the next call of it is the app's "try again".
    let startFailed = false
    // A sign-in or a sign-out set `lastUserId` already: the read at the start must not write over it.
    let lastUserSet = false
    // Raised by each sign-in and sign-out: a refresh or a `token` frame answer that began before is dropped, so that it
    // never signs a user in again after a sign-out, or mixes two users (review of Task 16).
    let generation = 0
    // The generation that the last change of the user by a sign-in made (G45). A call that began before it ends with
    // `other_user`, so that it never sends its request with the token of the other user.
    let userChangedAt = 0
    // A refresh can give the session of another user, as a browser's tabs share the refresh cookie (G131): that token is
    // never used. `userLostAt` is the generation that this made, for the calls that waited. `userLost` stays until a
    // session is accepted: the cookie is of the other user, so a sign-out sends nothing and leaves the stores to them.
    let userLostAt = 0
    let userLost = false
    const userLostListeners = new Set<() => void>()
    const userChanged = () =>
        new FerrobaseError(
            'user_changed',
            "A refresh gave the session of another user: this browser has no credential of that user's session, which the server ends at its idle end. Nothing was sent"
        )
    const signedOutKey = signedOutKeyOf(base)
    const baseUrl = new URL(base)

    const requestTimeoutMs = options.requestTimeoutMs ?? REQUEST_TIMEOUT_MS
    const route = (request: RouteRequest, signal?: AbortSignal) => callRoute(fetcher, base, request, requestTimeoutMs, signal)
    // R3 has the shorter limit (see `REFRESH_TIMEOUT_MS`); a shorter limit of the app keeps the rule too.
    const refreshRoute = (token: string | null, signal: AbortSignal) =>
        callRoute(
            fetcher,
            base,
            { method: 'POST', path: '/refresh', body: token === null ? {} : { refreshToken: token } },
            Math.min(requestTimeoutMs, REFRESH_TIMEOUT_MS),
            signal
        )
    // The requests that change the cookie on web, and the sign-ins that take them over (G175).
    const cookie = cookieLock({ onWaiting: (waiting) => store.update({ signInWaiting: waiting }) })
    const refreshGaveWay = () => new TypeError('A sign-in in this browser came: the refresh gave way')
    const signOutGaveWay = () =>
        new FerrobaseError('aborted', 'A sign-in or a sign-out everywhere in this browser came before the server answered: the sign-out request was aborted')

    // The refresh cycles that failed in a row, and the time from the last one until which no R3 is sent: each lost
    // answer can use one reissue of the server, which permits few of them.
    let failedCycles = 0
    let backoff: { from: number; until: number } | null = null
    function cycleFailed(): void {
        const delay = REFRESH_BACKOFF_MS[Math.min(failedCycles, REFRESH_BACKOFF_MS.length - 1)] ?? 0
        failedCycles += 1
        const from = Date.now()
        backoff = { from, until: from + delay * (0.8 + 0.4 * Math.random()) }
    }
    function resetBackoff(): void {
        failedCycles = 0
        backoff = null
    }
    // A clock that went back ends the wait: else it would last as long as the step of the clock.
    const inBackoff = () => backoff !== null && Date.now() >= backoff.from && Date.now() < backoff.until
    // Ends the wait after a failed cycle, no sooner than RENEW_NOW_GAP_MS after that failure: so a loop of callers
    // sends cycles no faster than the first step of the back-off. `failedCycles` stays. The callers share one timer. The
    // time is read again after it: a timer can fire before the clock is there, and a later cycle can fail meanwhile.
    const endWait = shared(async () => {
        while (backoff !== null) {
            const gapEnd = backoff.from + RENEW_NOW_GAP_MS
            backoff.until = Math.min(backoff.until, gapEnd)
            const now = Date.now()
            // A clock that went back ends the wait, as in `inBackoff`.
            if (now < backoff.from || now >= gapEnd) return
            await new Promise((resolve) => setTimeout(resolve, gapEnd - now))
        }
    })

    // One refresh cycle: R3, and one time more when its answer is lost (the grace time of the server gives the same
    // pair). `began` is the generation of the caller: the failure of a session that is gone does not delay the next one.
    // A refresh that gave way to a sign-in (`signal`) sends no second request and starts no wait: the network is good.
    async function refreshCycle(token: string | null, began: number, signal: AbortSignal): Promise<unknown> {
        try {
            return await refreshRoute(token, signal)
        } catch (error) {
            if (!isNetworkFailure(error)) throw error
            if (signal.aborted) throw refreshGaveWay()
        }
        try {
            return await refreshRoute(token, signal)
        } catch (error) {
            if (!isNetworkFailure(error)) throw error
            if (signal.aborted) throw refreshGaveWay()
            if (began === generation) cycleFailed()
            throw error
        }
    }

    // The answer of R3 with the stored token (or the cookie). After `refresh_superseded` the store can hold the newer
    // token, which another process wrote: it is sent one time. With the cookie there is nothing to read; the next call
    // sends the cookie that the browser has then. The server answered, so this is no failed cycle.
    async function askRefresh(token: string | null, began: number, signal: AbortSignal): Promise<unknown> {
        try {
            return await refreshCycle(token, began, signal)
        } catch (error) {
            if (!isSuperseded(error)) throw error
        }
        const newer = token === null ? null : await storage.get(keys.refresh)
        if (newer === null || newer === token || began !== generation) throw supersededFailure()
        try {
            return await refreshRoute(newer, signal)
        } catch (error) {
            throw isSuperseded(error) ? supersededFailure() : error
        }
    }

    // The read of `lastUserId` has ended (also with a failure).
    let lastUserReadDone = false
    // The id of the last user, read at once: an offline cold start has it before the first refresh answers.
    const lastUserRead = (async () => {
        try {
            const id = await plainStorage.get(keys.user)
            if (!lastUserSet && id !== null) {
                store.update({ lastUserId: id })
            }
            return id
        } finally {
            lastUserReadDone = true
        }
    })()
    const queueUserNow = () => store.fields.user?.id ?? store.fields.lastUserId

    // The "signed out" mark in memory: set by each sign-out, also when the store cannot keep it (review of Task 18).
    let markedSignedOut = false

    // The writes of the stores run one at a time, in the order of the calls: a write of a sign-out that comes after a
    // write of a refresh lands after it, and a held write never lets a later one pass it (review of Task 18).
    let storeChain: Promise<unknown> = Promise.resolve()
    function inOrder<T>(write: () => Promise<T>): Promise<T> {
        const run = storeChain.then(write, write)
        storeChain = run.catch(() => undefined)
        return run
    }

    // Keeps a session answer of the generation `began`: the refresh token (when the body has one) in `storage` and the
    // user in `plainStorage`, then the access token in memory and the state. The generation is checked before the
    // writes, after each write, and before the state: a sign-out or a sign-in that came while the store wrote takes the
    // answer back (the refresh token is removed again), so that it never signs a user in after a sign-out (review of
    // Task 18). An end of the answer's own session takes it back in the same way. False when the answer was dropped.
    async function accept(answer: SessionAnswer, began: number, signIn = false): Promise<boolean> {
        const dropped = () => began !== generation || endedSessions.has(answer.session.id)
        const kept = await inOrder(async () => {
            if (dropped()) return false
            try {
                if (answer.refreshToken !== undefined) {
                    await storage.set(keys.refresh, answer.refreshToken)
                    if (dropped()) {
                        await storage.set(keys.refresh, null)
                        return false
                    }
                    storedSession = answer.session.id
                    storedToken = answer.refreshToken
                }
                lastUserSet = true
                await plainStorage.set(keys.user, answer.user.id)
                await dropDeletedWrites()
                return !dropped()
            } catch (error) {
                // A write failed. A refresh keeps its token: it is the only one of the session that the server still
                // takes.
                if (signIn) await refuseSignIn(answer.user.id, !dropped())
                throw error
            }
        })
        if (!kept || dropped()) return false
        userLost = false
        named = typeof answer.userTag === 'string' ? { user: answer.user.id, tag: answer.userTag } : null
        // At an offline cold start `lastUserId` is the user of the session.
        const before = store.fields.user?.id ?? store.fields.lastUserId
        if (before !== null && before !== answer.user.id) {
            generation += 1
            userChangedAt = generation
            // An impersonation is of the user before: its token must not go to a connection of the new user.
            acting.drop()
        }
        access = { token: answer.accessToken, expiresAt: answer.expiresAt, offset: clockOffsetOf(answer.accessToken, Date.now()) }
        store.update({ state: 'signedIn', user: answer.user, session: answer.session, pending: null, lastUserId: answer.user.id })
        return true
    }

    // A sign-in of `user` that a store write refused: no token stays, of the user before or of this one (G153). The
    // removal makes a read give null, and the store gets it now, or after the write that still runs. While the sign-in
    // is `current` (no later sign-in or sign-out, which keeps its own state), the session in memory goes too. It did not
    // end on the server, so it is not in `endedSessions`, and it stays live there until its idle end. The mark keeps a
    // new process from a refresh with a token that the store could not remove; it names `user`, as `lastUserId` in the
    // plain store does already.
    async function refuseSignIn(user: string, current: boolean): Promise<void> {
        storedSession = null
        storedToken = null
        if (current) {
            // A refresh or a `token` frame answer of the session before, asked for while the sign-in wrote, is dropped.
            generation += 1
            named = null
            access = null
            acting.drop()
            markedSignedOut = true
            store.update({ state: 'signedOut', user: null, session: null, pending: null })
        }
        await storage.set(keys.refresh, null).catch(reportKept)
        if (!current) return
        const mark = await plainStorage.get(signedOutKey).catch(() => null)
        if (mark === null || !stopsEachUser(mark)) await plainStorage.set(signedOutKey, user).catch(reportKept)
    }

    // The session is gone on the server: `signedOut`, with `lastUserId` kept and no listener (ruling R-d). The state
    // changes first; a store that cannot remove the token is reported.
    async function ended(): Promise<void> {
        named = null
        access = null
        acting.drop()
        const gone = store.fields.session?.id ?? null
        if (gone !== null) endedSessions.add(gone)
        storedToken = null
        store.update({ state: 'signedOut', user: null, session: null, pending: null })
        // A sign-in that writes now comes before this removal in the order of the writes: its token stays. An unknown
        // session (of either side) counts as the ended one.
        await inOrder(async () => {
            if (gone === null || storedSession === null || storedSession === gone) await storage.set(keys.refresh, null)
        }).catch((error: unknown) => globalThis.reportError?.(error))
        await dropDeletedWrites()
    }

    const reportKept = (cause: unknown) => globalThis.reportError?.(cause)

    const readDeletedTags = async () => tagsOf(await plainStorage.get(deletedKey))

    // After an account delete in any tab, the writes that this tab kept for that account go (G147). They are found by
    // tag: this tab may know no user, or another one.
    async function dropDeletedWrites(): Promise<void> {
        const tags = await readDeletedTags().catch((error: unknown) => {
            reportKept(error)
            return []
        })
        forgetInflightWritesTagged(tags, reportKept)
    }

    function addDeletedTag(tag: string): Promise<void> {
        return underRefreshLock(async () => {
            const others = (await readDeletedTags()).filter((other) => other !== tag)
            await plainStorage.set(deletedKey, JSON.stringify([...others, tag]))
        }, DELETED_LOCK)
    }

    // A tab that starts removes the writes of each mark, then the mark. The other open tabs saw the mark at its `storage`
    // event. A mark that another tab added meanwhile stays. When the removal fails, the marks stay for a later start.
    function takeDeletedMarks(): Promise<void> {
        return underRefreshLock(async () => {
            const tags = await readDeletedTags()
            if (tags.length === 0 || !forgetInflightWritesTagged(tags, reportKept)) return
            const added = (await readDeletedTags()).filter((tag) => !tags.includes(tag))
            await plainStorage.set(deletedKey, added.length === 0 ? null : JSON.stringify(added))
        }, DELETED_LOCK).catch(reportKept)
    }

    // An open tab drops the writes of a deleted account at once: another tab may start, and remove the mark, at any time.
    // `Auth` has no dispose, so the listener lives as long as the page, and so does what it holds of this `Auth`: a cost
    // for a page that makes more than one `Auth`.
    const listen = (globalThis as { addEventListener?: (type: 'storage', listener: (event: { key: string | null; newValue: string | null }) => void) => void })
        .addEventListener
    listen?.('storage', (event) => {
        if (event.key === deletedKey) forgetInflightWritesTagged(tagsOf(event.newValue), reportKept)
    })

    // The network or the page came back: the wait after failed cycles ends. These listeners live as long as the page, as
    // the one above. React Native has neither event, and the app calls `renewNow` there.
    const cameBack = () => {
        const state = store.fields.state
        if (backoff === null || (state !== 'unknown' && state !== 'signedIn')) return
        renewNow().catch((error: unknown) => {
            // The network is not back yet: a later event or call tries again.
            if (!isNetworkFailure(error)) reportKept(error)
        })
    }
    onPageBack(cameBack)

    // The user that a refresh which starts now is for, or null when none is known. At a cold start the id comes from the
    // read of `lastUserId`, taken before a sign-out can clear the store.
    async function refreshUser(): Promise<string | null> {
        const known = queueUserNow()
        if (known !== null || lastUserReadDone) return known
        // A sign-out that came while the read ran cleared the state: the stored id is still the user it was for.
        const stored = await lastUserRead.catch(() => null)
        return queueUserNow() ?? stored
    }

    const isAnotherUser = (session: SessionAnswer, user: string | null) => user !== null && session.user.id !== user

    // The client acts as signed out for its user. No store write of a sign-out (the mark, `lastUserId`): the stores are
    // shared with the tab of the other user. The connections stop first, so that their pending requests get the cause.
    async function loseUser(): Promise<void> {
        generation += 1
        userLostAt = generation
        userLost = true
        for (const listener of [...userLostListeners]) {
            try {
                listener()
            } catch (error) {
                globalThis.reportError?.(error)
            }
        }
        await ended()
    }

    // R3, one at a time (`askRefresh`, plan Correction 13). Null when the session is gone. In the wait after a failed
    // cycle it sends nothing and fails as the network does.
    // After a local sign-out no refresh runs until a new sign-in, also in a new process (review of Task 16): on web the
    // cookie may still be live when R4 failed.
    // On web a sign-in of any tab makes it give way (`cookie.yielding`): it rejects with a `TypeError`, as the network does.
    const refresh = shared(() =>
        onWeb() ? cookie.yielding('refresh', refreshRun, refreshGaveWay) : underRefreshLock(() => refreshRun(new AbortController().signal))
    )

    async function refreshRun(signal: AbortSignal): Promise<string | null> {
        const began = generation
        const user = await refreshUser()
        // The mark names the user who signed out: it does not stop the tab of another user.
        const mark = markedSignedOut ? null : await plainStorage.get(signedOutKey)
        if (markedSignedOut || (mark !== null && (stopsEachUser(mark) || user === null || mark === user))) {
            if (began === generation && store.fields.state !== 'signedOut') await ended()
            return null
        }
        if (inBackoff()) throw new TypeError('The last refresh failed: no request is sent yet')
        const token = await storage.get(keys.refresh)
        let answer: unknown
        try {
            answer = await askRefresh(token, began, signal)
        } catch (error) {
            if (error instanceof FerrobaseError && ENDED_CODES.has(error.code)) {
                if (began === generation) await ended()
                return null
            }
            throw error
        }
        const session = sessionAnswerOf(answer)
        resetBackoff()
        if (isAnotherUser(session, user)) {
            if (began === generation) await loseUser()
            return null
        }
        // A sign-in or a sign-out that came while the request ran, or while the store wrote, drops the answer: it is
        // of the session before it.
        return (await accept(session, began)) ? session.accessToken : null
    }

    // A new access token, never the one in memory: the `token` frame while a socket is open, else R3. One at a time. The
    // answer of the frame is taken only when its token is of the current session (review of Task 16).
    const renewShared = shared(async (): Promise<string | null> => {
        const connection = attached
        if (store.fields.state === 'signedIn' && connection !== null && connection.status() === 'open' && connection.requestToken !== undefined) {
            const began = generation
            try {
                const answer = await connection.requestToken()
                const session = store.fields.session
                if (began === generation && session !== null && sessionOfToken(answer.token) === session.id) {
                    access = { token: answer.token, expiresAt: answer.expiresAt, offset: clockOffsetOf(answer.token, Date.now()) }
                    return answer.token
                }
            } catch {
                // The socket closed, or the session cannot use the frame: a refresh decides.
            }
        }
        return refresh()
    })

    // A call gets a token of the session in which it began, or null: after a sign-in of another user or a sign-out while
    // it waited (also for a renewal that another call began), the token would be of another session (review of Task 17).
    // `began` is the generation at the start of the call: a retry after `token_expired` passes it, as the user can change
    // while the first request is on the network.
    async function renew(began = generation): Promise<string | null> {
        // The call waited through `loseUser`: no other refresh, whose cookie is of the other user.
        if (userLostAt > began) return null
        const token = await renewShared()
        return began === generation ? token : null
    }

    // The error of a call that began at the generation `began` and got no token: `user_changed` after a refresh that gave
    // another user, `other_user` after a sign-in of another user, else `signed_out`.
    function noToken(began: number): FerrobaseError {
        if (userLostAt > began) return userChanged()
        return userChangedAt > began
            ? new FerrobaseError('other_user', 'Another user signed in while the call waited: it was not sent with the token of that user')
            : new FerrobaseError('signed_out', 'No user is signed in')
    }

    // No token is given while no user is signed in, also from the first step of a sign-out (review of Task 17).
    const givesNoToken = (state: AuthState) => state === 'signedOut' || state === 'pending' || state === 'signingOut'

    // A failure of a renewal after a sign-out or a sign-in that came while it ran is of the session before: the caller
    // gets null, as for any call after a sign-out, and not the error of a store (review of Task 19).
    async function accessToken(): Promise<string | null> {
        if (givesNoToken(store.fields.state)) {
            return null
        }
        const began = generation
        try {
            return liveToken() ?? (await renew())
        } catch (error) {
            if (began !== generation) return null
            throw error
        }
    }

    // An async function, so that no error goes out of the call before the promise: the page listeners and the app get
    // each failure in their `catch`.
    async function renewNow(): Promise<string | null> {
        // A connection that waits to retry connects now; its token request waits for the same end. A throw of it (a
        // socket factory that fails, a wrapper of a connection with no such member) is reported, and the renewal goes
        // on: else the page listener could not tell it from a failure of the network, and would drop it.
        try {
            attached?.reconnectNow()
        } catch (error) {
            reportKept(error)
        }
        // With no user there is nothing to renew, and no wait to sit out.
        if (givesNoToken(store.fields.state)) return null
        return endWait().then(accessToken)
    }

    // The access token in memory while it is valid for ACCESS_TOKEN_MARGIN_MS more on the server clock, else null.
    function liveToken(): string | null {
        return access !== null && access.expiresAt - (Date.now() + access.offset) >= ACCESS_TOKEN_MARGIN_MS ? access.token : null
    }

    // A call of a bearer route; after `token_expired`, one more with a new token.
    // `sending` runs once the token is here, before the first request: the session then is the one of the call. A call
    // with `sending` is not sent when a sign-in or a sign-out came meanwhile: `sending` would read the later session.
    async function authed(request: RouteRequest, sending?: () => void): Promise<unknown> {
        const began = generation
        const token = await accessToken()
        if (token === null) {
            throw noToken(began)
        }
        if (sending !== undefined) {
            if (began !== generation) throw noToken(began)
            sending()
        }
        try {
            return await route({ ...request, bearer: token })
        } catch (error) {
            if (!(error instanceof FerrobaseError) || error.code !== 'token_expired') throw error
            const next = await renew(began)
            if (next === null) throw noToken(began)
            return route({ ...request, bearer: next })
        }
    }

    // The impersonation in front of the own session (1c spec section 25): its token is for the connections only.
    const acting = impersonation({ authed, route, generation: () => generation, store })

    // Each `onSignOut` listener, in order. A listener that is added while the others run runs too: every listener sees
    // the end (review of Task 17).
    async function runSignOutListeners(): Promise<void> {
        const failures: unknown[] = []
        const ran = new Set<() => void | Promise<void>>()
        for (;;) {
            const next = [...signOutListeners].find((listener) => !ran.has(listener))
            if (next === undefined) break
            ran.add(next)
            try {
                await next()
            } catch (error) {
                failures.push(error)
            }
        }
        if (failures.length > 0) {
            // The sign-out goes on: the tokens must go also when the queue could not delete its store.
            globalThis.reportError?.(failures[0])
        }
    }

    // The user of a sign-out, called before the sign-out changes the state or the stores. When none is known (a sign-out
    // after a sign-out), the mark of the earlier one names them.
    async function signOutUser(): Promise<string | null> {
        const mark = plainStorage.get(signedOutKey).catch(() => null)
        const known = await refreshUser()
        if (known !== null) return known
        const named = await mark
        return named !== null && stopsEachUser(named) ? null : named
    }

    // A sign-out (review of Task 17). The first step sets `signingOut`: from then no token is given and a new `connect`
    // is refused, and the raised generation drops each refresh and each `token` frame answer in flight. The server call
    // (it reads its tokens itself) runs in the background; the local part never waits for the network or for a store
    // (review of Task 18): the memory and the mark in memory first, then the listeners (the queue of the user goes,
    // ruling R-d), then `signedOut`. The stores are written after it, in order after each earlier write: the mark that
    // keeps the next start from a silent sign-in, the refresh token, and `lastUserId`. The result's `server` and
    // `storage` give the answers when they come.
    // `serverCall` gets the user of the sign-out, and tells `foundOther` when the cookie is of another user.
    async function signedOut(
        serverCall: (user: Promise<string | null>, foundOther: () => void) => Promise<unknown>,
        writeStores: (user: Promise<string | null>) => Promise<LocalSignOut> = (user) => inOrder(() => writeSignedOut(user))
    ): Promise<SignOutResult> {
        const user = signOutUser()
        let other = false
        generation += 1
        named = null
        access = null
        storedToken = null
        // The server ends the impersonation with the own session (R4, R5): here it ends at once.
        acting.drop()
        markedSignedOut = true
        lastUserSet = true
        store.update({ state: 'signingOut' })
        const answered = serverCall(user, () => {
            other = true
        }).then(
            (): ServerSignOut => ({ serverEnded: true, error: null }),
            (error: unknown): ServerSignOut => ({
                serverEnded: false,
                error:
                    error instanceof FerrobaseError
                        ? error
                        : new FerrobaseError('offline', `The server could not be asked to end the session: ${error instanceof Error ? error.message : String(error)}`),
            })
        )
        try {
            await runSignOutListeners()
        } finally {
            generation += 1
            store.update({ state: 'signedOut', user: null, session: null, pending: null, lastUserId: null })
        }
        const stored = writeStores(user)
        const server = answered.then(async (outcome) => {
            if (other) {
                await stored
                await inOrder(() => unmark(user)).catch((error: unknown) => globalThis.reportError?.(error))
            }
            return outcome
        })
        return { server, storage: stored }
    }

    // Takes back the mark of a sign-out that found the cookie of another user: the stores are shared with their tab. A
    // `1` goes too, which `markSignOut` kept: it would stop the next refresh of that user.
    async function unmark(user: Promise<string | null>): Promise<void> {
        const mark = await plainStorage.get(signedOutKey)
        if (mark !== null && (stopsEachUser(mark) || mark === (await user))) await plainStorage.set(signedOutKey, null)
    }

    // A sign-out after `loseUser`: the local part only. No request goes with the cookie of the other user, and the shared
    // stores stay as they are, so the mark is in memory only.
    function signedOutAlready(): Promise<SignOutResult> {
        return signedOut(
            () => Promise.reject(userChanged()),
            async () => ({ stored: true, error: null, markInMemoryOnly: true })
        )
    }

    // The mark of a sign-out names its user, so that it does not stop the tab of another user. A mark that stops each
    // user stays: after an account delete an id must not come back.
    async function markSignOut(user: Promise<string | null>): Promise<void> {
        const own = await user
        const mark = await plainStorage.get(signedOutKey).catch(() => null)
        if (mark !== null && stopsEachUser(mark)) return
        await plainStorage.set(signedOutKey, own ?? '1')
    }

    // The mark of an account delete carries no id (G147). When another user signed in since, the shared stores are theirs:
    // no mark of the delete, which would stop their refresh, and only a mark of the deleted user goes.
    async function markDelete(user: Promise<string | null>): Promise<void> {
        const own = await user
        const otherSignedIn = async () => {
            const kept = await plainStorage.get(keys.user).catch(() => null)
            return own !== null && kept !== null && kept !== own
        }
        if (await otherSignedIn()) {
            if ((await plainStorage.get(signedOutKey)) === own) await plainStorage.set(signedOutKey, null)
            return
        }
        await plainStorage.set(signedOutKey, DELETED_MARK)
        // A sign-in in another tab can land between the read and the mark. It names its user before it takes the mark
        // back (`signedInWith`), so a second read finds it. A mark that their sign-out wrote since stays.
        if ((await otherSignedIn()) && (await plainStorage.get(signedOutKey)) === DELETED_MARK) await plainStorage.set(signedOutKey, null)
    }

    // The writes of a sign-out to the stores. Each step runs also when one before it failed; the first failure is the
    // result's error. A mark that the store did not keep stays in memory only.
    async function writeSignedOut(user: Promise<string | null>, mark = markSignOut): Promise<LocalSignOut> {
        const failures: unknown[] = []
        const step = async (write: () => Promise<void>) => {
            try {
                await write()
                return true
            } catch (error) {
                failures.push(error)
                return false
            }
        }
        const marked = await step(() => mark(user))
        await step(() => storage.set(keys.refresh, null))
        // The id of another user is of their tab, which signed in since: it stays.
        await step(async () => {
            const own = await user
            const kept = own === null ? null : await plainStorage.get(keys.user)
            if (kept === null || kept === own) await plainStorage.set(keys.user, null)
        })
        const first = failures[0]
        if (first === undefined) return { stored: true, error: null, markInMemoryOnly: false }
        const message = `A store failed at the sign-out: ${first instanceof Error ? first.message : String(first)}`
        return { stored: false, error: first instanceof FerrobaseError ? first : new FerrobaseError('storage', message), markInMemoryOnly: !marked }
    }

    // The refresh token that this process wrote for the session that is signed in now, else null. Read at the call of a
    // sign-out, before it clears the state.
    const ownRefresh = (): string | null => {
        const session = store.fields.session?.id
        return session !== undefined && storedSession === session ? storedToken : null
    }

    // The stored refresh token, for the server call of a sign-out. A store that fails makes the call fail with `storage`,
    // which the result's `server` reports (review of Task 18).
    function readRefresh(): Promise<string | null> {
        const read = storage.get(keys.refresh).catch((error: unknown) => {
            throw new FerrobaseError('storage', `The refresh token cannot be read: ${error instanceof Error ? error.message : String(error)}`)
        })
        // The server call awaits it; until then a failure is not an unhandled rejection.
        read.catch(() => undefined)
        return read
    }

    // An access token for R4 or R5 of a sign-out, from R3 with `token` (or the cookie). Not kept: the sign-out drops the
    // session. After `refresh_superseded` with the cookie, R3 goes one time more, with the cookie that the browser has then.
    // A stored token is not read again: the store can have the token of a later sign-in by then.
    async function bearerForSignOut(token: string | null, user: string | null, foundOther: () => void, signal: AbortSignal): Promise<SessionAnswer> {
        let answer: unknown
        try {
            answer = await refreshRoute(token, signal)
        } catch (error) {
            if (!isSuperseded(error) || token !== null) throw error
            answer = await refreshRoute(null, signal)
        }
        const session = sessionAnswerOf(answer)
        if (isAnotherUser(session, user)) {
            userLost = true
            foundOther()
            throw userChanged()
        }
        return session
    }

    // R4 or R5 of a sign-out. A browser would send the cookie with it, which another tab may have changed: a refresh
    // tells whose it is first. A bearer of the own session goes with no cookie, as a tab can change the cookie also after
    // that refresh. So R4 ends nothing when the cookie is of another user, and R5, which reads only the bearer, goes with
    // a live one. The caller runs it under `cookie.yielding` or `cookie.signOutAll`: its requests read and clear the
    // cookie, so on web no R3 of another tab is in flight while they run. A sign-in aborts them (`signal`). A sign-out-all
    // also aborts a plain sign-out, which would end the session that R3 and R5 need. A sign-out aborts no other request.
    async function sendSignOut(
        request: { path: '/sign-out' | '/sign-out-all'; body: (refreshToken: string | null) => object },
        stored: Promise<string | null>,
        live: string | undefined,
        ownToken: string | null,
        user: Promise<string | null>,
        foundOther: () => void,
        signal: AbortSignal
    ): Promise<unknown> {
        const refreshToken = await stored
        const own = await user
        const everywhere = request.path === '/sign-out-all'
        const send = (token: string | null, bearer: string | undefined, credentials?: 'omit') =>
            route(
                {
                    method: 'POST',
                    path: request.path,
                    body: request.body(token),
                    ...(bearer === undefined ? {} : { bearer }),
                    ...(credentials === undefined ? {} : { credentials }),
                },
                signal
            )
        // The two paths treat the stored token differently. With no known user, the stored token is the only credential
        // of this client, and a sign-out ends its session (G141): with nothing sent, that session would stay live. With a
        // known user, the store can hold the token of another user (another process wrote it), and R4 ends the session of
        // each token that it gets: R4 then carries only `ownToken` or a token that a checked R3 gave, and a bearer ends
        // the own session.
        //
        // With no known user there is nothing to compare with. R4 ends the session of the cookie, the only one that this
        // browser has. R5 ends every session of its user, so it does not go on a cookie that may be of another tab's user.
        // R5 goes through the stored token.
        if (own === null) {
            if (live !== undefined) return send(refreshToken, live, 'omit')
            if (!everywhere) return send(refreshToken, live)
            if (refreshToken === null) throw new FerrobaseError('signed_out', 'No user is known: nothing was sent, and no session was ended')
        }
        let session: SessionAnswer
        try {
            session = await bearerForSignOut(refreshToken, own, foundOther, signal)
        } catch (error) {
            const changed = error instanceof FerrobaseError && error.code === 'user_changed'
            if (live !== undefined && (everywhere || !changed)) return send(ownToken, live, 'omit')
            // A superseded stored token and no live bearer: R4 ends a session with a refresh token of any generation of it.
            // It goes only with the token that this process wrote for the session of the sign-out: the stored token can
            // be of another process, also of another user, whose session R4 would end. With no such token, or with the
            // cookie (its user is not known), nothing is sent.
            if (!isSuperseded(error) || refreshToken === null || ownToken === null) throw error
            const ended = await route({ method: 'POST', path: '/sign-out', body: { refreshToken: ownToken }, credentials: 'omit' }, signal)
            if (everywhere) {
                throw new FerrobaseError(
                    'refresh_superseded',
                    'This session ended on the server; the other sessions of the user did not end, and no API token was revoked: R5 needs a live access token'
                )
            }
            return ended
        }
        // The R3 answer was checked to be of the own user (or no user is known): its token can go.
        return send(session.refreshToken ?? refreshToken, session.accessToken, 'omit')
    }

    // Keeps the answer of a route that signs a user in (R2, R20, R21; a request that began at the generation `began`):
    // a pending step, or a session. A sign-out (or another sign-in) that came while the request ran wins: the answer is
    // dropped (review of Task 18).
    async function signedInWith(answer: unknown, began: number): Promise<SignedIn> {
        const dropped = () => new FerrobaseError('signed_out', 'A sign-out or another sign-in came while the sign-in ran')
        if (began !== generation) throw dropped()
        // A sign-in: the failed cycles of the session before do not delay the refresh of this one.
        resetBackoff()
        if (isObject(answer) && isObject(answer.pending)) {
            const pending = answer.pending as unknown as PendingAnswer
            store.update({ state: 'pending', pending })
            return { pending }
        }
        const session = sessionAnswerOf(answer)
        // A refresh or a `token` frame answer of the session before this one is dropped.
        generation += 1
        const mine = generation
        const coming = { user: session.user.id }
        signingIn = coming
        try {
            await inOrder(async () => {
                if (mine !== generation) return
                // The user first, then the mark: a delete in another tab reads the user again after its `1` (`markDelete`).
                lastUserSet = true
                await plainStorage.set(keys.user, session.user.id)
                await plainStorage.set(signedOutKey, null)
            })
            if (mine !== generation) throw dropped()
            markedSignedOut = false
            if (!(await accept(session, mine, true))) throw dropped()
            return { session }
        } finally {
            if (signingIn === coming) signingIn = null
        }
    }

    const context = { route, authed, signedInWith, generation: () => generation, signInLock: cookie.signIn }
    const helpers = accountHelpers(context)
    const mfa = mfaHelpers({
        ...context,
        pending: () => (store.fields.state === 'pending' ? store.fields.pending : null),
        // The step ended on the server: the user starts again at the first factor (1c spec section 19.1). A newer
        // sign-in that came while the request ran keeps its own state.
        pendingEnded(step) {
            if (store.fields.pending === step) store.update({ state: 'signedOut', pending: null })
        },
    })

    const made: Auth = {
        get state() {
            return store.fields.state
        },
        get user() {
            return store.fields.user
        },
        get session() {
            return store.fields.session
        },
        get pending() {
            return store.fields.pending
        },
        get lastUserId() {
            return store.fields.lastUserId
        },
        get signInWaiting() {
            return store.fields.signInWaiting
        },
        get impersonating() {
            return store.fields.impersonating
        },
        impersonate: (user) => acting.impersonate(user),
        stopImpersonation: () => acting.stopImpersonation(),
        subscribe: (listener) => store.subscribe(listener),
        onSignOut(listener) {
            signOutListeners.add(listener)
            return () => {
                signOutListeners.delete(listener)
            }
        },
        start() {
            starting ??= (async () => {
                await lastUserRead
                await takeDeletedMarks()
                // Nothing to refresh with: no stored token (native, a script), and no user of an earlier session in this
                // store (web: no cookie of ours is likely). R3 would answer `invalid_refresh` (a 401, which a browser
                // reports as a console error), so the state is `signedOut` with no request.
                if (store.fields.lastUserId === null && (await storage.get(keys.refresh)) === null) {
                    if (store.fields.state === 'unknown') store.update({ state: 'signedOut' })
                    return
                }
                // A second `start()` after an offline one is the app's "try again": it does not sit out the wait.
                if (startFailed) await endWait()
                try {
                    await refresh()
                } catch (error) {
                    // Offline: the state stays `unknown`, and a later call tries again.
                    starting = null
                    if (!isNetworkFailure(error)) throw error
                    startFailed = true
                }
            })()
            return starting
        },
        accessToken,
        renewNow,
        async fetch(input, init) {
            const url = input.startsWith('/') ? `${base}${input}` : input
            // The bearer goes only to the server's own origin, and over plain http only to the local machine.
            let target: URL
            try {
                target = new URL(url)
            } catch {
                throw new FerrobaseError('invalid_request', 'auth.fetch needs a path or an absolute URL')
            }
            if (target.origin !== baseUrl.origin) {
                throw new FerrobaseError('not_allowed', `auth.fetch sends the bearer only to ${baseUrl.origin}`)
            }
            if (baseUrl.protocol !== 'https:' && !isLoopback(baseUrl.hostname)) {
                throw new FerrobaseError('not_allowed', 'auth.fetch sends the bearer over plain http only to the local machine')
            }
            const send = (token: string) => {
                const headers = new Headers(init?.headers)
                headers.set('authorization', `Bearer ${token}`)
                return fetcher(url, { ...init, headers })
            }
            const began = generation
            const token = await accessToken()
            if (token === null) {
                throw noToken(began)
            }
            const response = await send(token)
            if (response.status !== 401 || (await errorCodeOf(response)) !== 'token_expired') {
                return response
            }
            const next = await renew(began)
            // No new token: the session ended, a sign-out came, or another user signed in. The 401 answer is of a session
            // that is gone, so the call rejects with the cause.
            if (next === null) throw noToken(began)
            return send(next)
        },
        attach(connection) {
            attached = connection
            connection.onClose?.(() => {
                if (attached === connection) attached = null
            })
        },
        async config() {
            return (await route({ method: 'GET', path: '/config' })) as AuthConfig
        },
        async signIn(name, password) {
            const began = generation
            // As each request that sets the cookie: see `cookieLock`.
            return cookie.signIn(async () => signedInWith(await route({ method: 'POST', path: '/sign-in', body: { name, password } }), began))
        },
        async adoptSession(answer) {
            const problem = sessionAnswerProblem(answer)
            if (problem !== null) {
                throw new TypeError(`auth.adoptSession: not a session answer: ${problem} is missing or of the wrong type`)
            }
            const began = generation
            await cookie.signIn(() => signedInWith(answer, began))
        },
        ...helpers,
        ...mfa,
        ...providerHelpers({ ...context, base }),
        admin: adminHelpers(authed),
        push: pushHelpers(authed),
        async signOut() {
            if (userLost) return signedOutAlready()
            const bearer = access?.token
            // The stored token is read with the server call, in the background: the local sign-out waits for no store
            // (review of Task 18). The read starts now, before the sign-out's own writes.
            const token = readRefresh()
            const own = ownRefresh()
            const body = (refreshToken: string | null) => (refreshToken === null ? {} : { refreshToken })
            // The lock is asked for at once. A sign-in or a sign-out-all that comes after this call makes it give way.
            return signedOut((user, foundOther) =>
                cookie.yielding('signOut', (signal) => sendSignOut({ path: '/sign-out', body }, token, bearer, own, user, foundOther, signal), signOutGaveWay)
            )
        },
        async signOutAll(options = {}) {
            // The tokens come first, from memory and the store: the local sign-out waits for no request and no store.
            // With no live access token, the background call gets one with R3 before R5.
            if (userLost) return signedOutAlready()
            const live = liveToken() ?? undefined
            const token = readRefresh()
            const own = ownRefresh()
            const body = () => ({ apiTokens: options.apiTokens === true })
            return signedOut((user, foundOther) =>
                cookie.signOutAll((signal) => sendSignOut({ path: '/sign-out-all', body }, token, live, own, user, foundOther, signal), signOutGaveWay)
            )
        },
        async reauth(proof) {
            return (await authed({ method: 'POST', path: '/reauth', body: proof })) as Proof
        },
        async updateProfile(patch) {
            const answer = await authed({ method: 'PATCH', path: '/me', body: { name: patch.name } })
            if (!isObject(answer) || !isObject(answer.user)) throw malformed('user')
            const user = answer.user as unknown as UserView
            store.update({ user })
            return user
        },
        async deleteAccount(options = {}) {
            const path = options.dryRun === undefined ? '/me' : `/me?dryRun=${String(options.dryRun)}`
            const body = options.options === undefined ? undefined : { options: options.options }
            // The account that the request deletes. While it has no answer, the session can end, and another user can sign
            // in: nothing of the delete reads the session of that later time.
            const gone: { user: string | null; tag: string | null } = { user: null, tag: null }
            const answer = await authed({ method: 'DELETE', path, body }, () => {
                gone.user = queueUserNow()
                gone.tag = named !== null && named.user === gone.user ? named.tag : null
            })
            const result = deleteResultOf(answer)
            // The server ended each session of the user: the local session goes too, with no call to the server.
            if (!result.dryRun) {
                const { user: deleted, tag } = gone
                if (tag !== null) forgetInflightWritesTagged([tag], reportKept)
                // The tag goes to the set before the mark: a tab that the mark ends finds it there.
                const markTagged = async (user: Promise<string | null>) => {
                    try {
                        if (tag !== null) await addDeletedTag(tag)
                    } finally {
                        await markDelete(user)
                    }
                }
                if ((signingIn?.user ?? queueUserNow()) === deleted) {
                    await signedOut(
                        async () => null,
                        (user) => inOrder(() => writeSignedOut(user, markTagged))
                    )
                } else {
                    // A sign-out came, or another user signed in: the session and the stores are theirs. Only the marks
                    // of the deleted account change.
                    await inOrder(() => markTagged(Promise.resolve(deleted))).catch(reportKept)
                }
                // The sign-out listeners deleted the queues of the open connections; this takes the others. No wait: a
                // database that another tab holds must not hold the call.
                if (deleted !== null) void deleteQueuesOf(deleted, base).catch((error: unknown) => globalThis.reportError?.(error))
            }
            return result
        },
        async listSessions() {
            const answer = await authed({ method: 'GET', path: '/sessions' })
            if (!isObject(answer) || !Array.isArray(answer.sessions)) throw malformed('session list')
            return answer.sessions as SessionRow[]
        },
        async endSession(id) {
            await authed({ method: 'DELETE', path: `/sessions/${encodeURIComponent(id)}` })
        },
        async events(page = {}) {
            const query = new URLSearchParams()
            if (page.before !== undefined) query.set('before', String(page.before))
            if (page.limit !== undefined) query.set('limit', String(page.limit))
            const text = query.toString()
            return (await authed({ method: 'GET', path: text === '' ? '/events' : `/events?${text}` })) as EventPage
        },
    }

    setAuthLink(made, {
        tokenFor(reason: TokenReason) {
            if (givesNoToken(store.fields.state)) {
                return null
            }
            // A live impersonation goes in front of the own session. A refused impersonation token ends it here: the
            // own session takes the next `hello`.
            if (reason === 'refused') {
                acting.drop()
            } else {
                const impersonating = acting.token()
                if (impersonating !== null) return impersonating
            }
            // A live token in memory comes at once, so that the socket opens at once. After a refused `hello` the token
            // in memory is no good: a refresh makes a new one.
            const live = reason === 'refused' ? null : liveToken()
            if (live !== null) return live
            // A `hello` is of the session at the time it is sent, not of the one at the start of the request (as a call
            // is): when a sign-in ended while the refresh ran, the refresh gives null (it is of the session before), and
            // the token of the new session goes in its place.
            const began = generation
            // `now` is `reconnectNow`: the app wants no wait, also not the one after failed refresh cycles.
            const renewed = reason === 'refused' ? refresh() : reason === 'now' ? endWait().then(accessToken) : accessToken()
            return renewed.then((token) => {
                if (began === generation) return token
                return givesNoToken(store.fields.state) ? null : liveToken()
            })
        },
        isCurrent(sid) {
            const own = store.fields.session
            return sid === null || own === null || sid === own.id || sid === acting.session()
        },
        sessionEnded(sid) {
            // A connection with a queue reports the end of an impersonation session here: that ends the impersonation.
            if (sid !== null && sid === acting.session()) {
                acting.drop()
                return Promise.resolve()
            }
            return sid === null || sid === store.fields.session?.id ? ended() : Promise.resolve()
        },
        onUserChanged(listener) {
            userLostListeners.add(listener)
            return () => {
                userLostListeners.delete(listener)
            }
        },
        onIdentityChange: (listener) => acting.onIdentityChange(listener),
        impersonationEnded: (sid) => (sid === null || sid === acting.session()) && acting.drop(),
        queueUser() {
            if (lastUserReadDone) {
                return queueUserNow()
            }
            // A failed read leaves the user that a sign-in gave, if any; `start()` reports the failure.
            return lastUserRead.then(queueUserNow, queueUserNow)
        },
    })
    return made
}
