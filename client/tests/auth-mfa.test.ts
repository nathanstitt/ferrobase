// The helpers of `@ferrobase/client/auth` for MFA, email OTP and API tokens, and the state `pending` (plan Task 29; 1c
// spec sections 12.3 to 12.5, 17, 19, 22 and 25), against `ferrobase-test` (tests/auth-server.ts). A TOTP code comes
// from `totpCode`, at the server's time; an OTP code from a captured mail. Each wait is on an event.

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { type Connection, connect } from '../src/connection.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'
import { untilEvent } from './helpers.ts'

/** One step of TOTP, in ms: a code is used one time, so each next code is of a later step. */
const STEP_MS = 30_000
/** More than the step-up time of 10 minutes. */
const PAST_STEP_UP_MS = 11 * 60_000

let server: AuthServer
const connections: Connection[] = []

beforeAll(async () => {
    server = await startAuthServer({ set: ['auth.otp.enabled=true'] })
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

/** A new auth object of `on`, with its own stores. */
function newAuth(on: AuthServer = server): Auth {
    return createAuth({ url: on.url, storage: memoryStorage(), plainStorage: memoryStorage() })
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

/** A TOTP code of a step after each code so far (a code works one time). */
async function nextCode(secret: string, on: AuthServer = server): Promise<string> {
    await on.advanceClock(STEP_MS)
    return on.totpCode(secret)
}

/** A code of 6 digits that is not `code`. */
function otherCode(code: string): string {
    return String((Number(code) + 1) % 1_000_000).padStart(6, '0')
}

/** A user named `name` with a TOTP enrolment (R25 and R26 with a bearer): its secret and recovery codes. */
async function enrolled(name: string): Promise<{ secret: string; recoveryCodes: string[] }> {
    await server.createUser(name)
    const auth = newAuth()
    await auth.signIn(`${name}@example.test`, PASSWORD)
    const { secret, otpauthUrl } = await auth.startMfaEnrol()
    expect(otpauthUrl.startsWith('otpauth://totp/')).toBe(true)
    const confirmed = await auth.confirmMfaEnrol(await server.totpCode(secret))
    expect(confirmed.recoveryCodes).toHaveLength(10)
    expect(confirmed.session).toBeUndefined()
    return { secret, recoveryCodes: confirmed.recoveryCodes }
}

describe('the pending step', () => {
    it('a sign-in of a TOTP user is pending; a wrong code keeps it; verifyMfa signs in', async () => {
        const { secret, recoveryCodes } = await enrolled('tina')
        const auth = newAuth()
        const signed = await auth.signIn('tina@example.test', PASSWORD)
        expect('pending' in signed).toBe(true)
        expect(auth.state).toBe('pending')
        expect(auth.pending?.purpose).toBe('mfa_verify')
        expect(await auth.accessToken()).toBeNull()

        const code = await nextCode(secret)
        expect(await codeOf(auth.verifyMfa({ code: otherCode(code) }))).toBe('invalid_code')
        expect(auth.state).toBe('pending')
        expect(auth.pending?.purpose).toBe('mfa_verify')

        const answer = await auth.verifyMfa({ code })
        expect(auth.state).toBe('signedIn')
        expect(auth.pending).toBeNull()
        expect(answer.session.mfa).toBe(true)
        expect(auth.user?.email).toBe('tina@example.test')

        const other = newAuth()
        await other.signIn('tina@example.test', PASSWORD)
        await other.verifyMfa({ recoveryCode: recoveryCodes[0] ?? '' })
        expect(other.state).toBe('signedIn')
    })

    it('verifyMfa with no pending step is refused', async () => {
        expect(await codeOf(newAuth().verifyMfa({ code: '123456' }))).toBe('pending_expired')
    })

    it('the forced enrolment: mfa_enrol, startMfaEnrol, confirmMfaEnrol give a session', async () => {
        const forced = await startAuthServer({ set: ['auth.otp.enabled=true'] })
        try {
            const set = await forced.cli(['settings', 'set', 'requireMfa', 'true'])
            expect(set.ok).toBe(true)
            await forced.createUser('fern')
            const auth = newAuth(forced)
            await auth.signIn('fern@example.test', PASSWORD)
            expect(auth.state).toBe('pending')
            expect(auth.pending?.purpose).toBe('mfa_enrol')
            const { secret } = await auth.startMfaEnrol()
            expect(await codeOf(auth.confirmMfaEnrol(otherCode(await forced.totpCode(secret))))).toBe('invalid_code')
            expect(auth.state).toBe('pending')
            const confirmed = await auth.confirmMfaEnrol(await forced.totpCode(secret))
            expect(confirmed.recoveryCodes).toHaveLength(10)
            expect(confirmed.session?.user.email).toBe('fern@example.test')
            expect(auth.state).toBe('signedIn')
            expect(auth.pending).toBeNull()
        } finally {
            await forced.stop()
        }
    })

    it('the forced enrolment gives the recovery codes also when the local store cannot keep the session', async () => {
        const forced = await startAuthServer({ set: ['auth.otp.enabled=true'] })
        try {
            expect((await forced.cli(['settings', 'set', 'requireMfa', 'true'])).ok).toBe(true)
            await forced.createUser('faye')
            // A key store that refuses each write: the server turns the second factor on, but this client cannot keep
            // the refresh token of the session.
            const refusing = {
                get: async () => null,
                set: async () => {
                    throw new Error('the key store is locked')
                },
            }
            const auth = createAuth({ url: forced.url, storage: refusing, plainStorage: memoryStorage() })
            await auth.signIn('faye@example.test', PASSWORD)
            expect(auth.pending?.purpose).toBe('mfa_enrol')
            const { secret } = await auth.startMfaEnrol()
            const confirmed = await auth.confirmMfaEnrol(await forced.totpCode(secret))
            expect(confirmed.recoveryCodes).toHaveLength(10)
            expect(confirmed.session).toBeUndefined()
            expect(confirmed.sessionError).toBeInstanceOf(FerrobaseError)
            expect(confirmed.sessionError?.code).toBe('storage')
            expect(confirmed.sessionError?.message).toContain('the key store is locked')
            // The pending step was used on the server: the state does not stay `pending`.
            expect(auth.state).toBe('signedOut')
            expect(auth.pending).toBeNull()
            // The codes that the call gave are the user's codes: one signs in.
            const again = newAuth(forced)
            await again.signIn('faye@example.test', PASSWORD)
            expect(again.pending?.purpose).toBe('mfa_verify')
            await again.verifyMfa({ recoveryCode: confirmed.recoveryCodes[0] ?? '' })
            expect(again.state).toBe('signedIn')
        } finally {
            await forced.stop()
        }
    })
})

describe('MFA of a signed-in user', () => {
    it('disableMfa and newRecoveryCodes need a fresh proof (reauth)', async () => {
        const { secret } = await enrolled('rhea')
        const auth = newAuth()
        await auth.signIn('rhea@example.test', PASSWORD)
        await auth.verifyMfa({ code: await nextCode(secret) })

        await server.advanceClock(PAST_STEP_UP_MS)
        expect(await codeOf(auth.newRecoveryCodes())).toBe('reauth_required')
        await auth.reauth({ password: PASSWORD, totp: await nextCode(secret) })
        expect(await auth.newRecoveryCodes()).toHaveLength(10)

        await server.advanceClock(PAST_STEP_UP_MS)
        expect(await codeOf(auth.disableMfa())).toBe('reauth_required')
        await auth.reauth({ password: PASSWORD, totp: await nextCode(secret) })
        await auth.disableMfa()

        const again = newAuth()
        const signed = await again.signIn('rhea@example.test', PASSWORD)
        expect('session' in signed).toBe(true)
        expect(again.state).toBe('signedIn')
    })
})

describe('the wait for a mail', () => {
    // The wait ends on an event of the server (each mail task ended), not on an event of the file system, which can be
    // lost: a mail that never comes is an error at once, which names the address.
    it('a mail that never comes rejects at once and names the address', async () => {
        await expect(server.lastMail('nobody@example.test', 'otp')).rejects.toThrow(/nobody@example\.test/)
    })
})

describe('email OTP', () => {
    it('requestOtp mails a code; verifyOtp signs in; a wrong code is invalid_code', async () => {
        await server.createUser('otto')
        const auth = newAuth()
        const issued = await auth.requestOtp('otto@example.test')
        expect(issued.otpId).toHaveLength(22)
        expect(typeof issued.expiresAt).toBe('number')
        const mail = await server.lastMail('otto@example.test', 'otp')
        const code = mail.text.match(/\b\d{6}\b/)?.[0]
        if (code === undefined) throw new Error(`no code in the mail: ${mail.text}`)
        expect(await codeOf(auth.verifyOtp(issued.otpId, otherCode(code)))).toBe('invalid_code')
        expect(auth.state).not.toBe('signedIn')
        const signed = await auth.verifyOtp(issued.otpId, code)
        expect('session' in signed).toBe(true)
        expect(auth.state).toBe('signedIn')
        expect(auth.user?.emailVerified).toBe(true)
    })
})

describe('API tokens', () => {
    it('create, list, revoke one and revoke all; a script connects with a token', async () => {
        const id = await server.createUser('sam')
        const auth = newAuth()
        await auth.signIn('sam@example.test', PASSWORD)
        const made = await auth.createApiToken({ name: 'a script', scopes: ['read'], expiresInDays: 30 })
        expect(made.token.startsWith('fb_pat_')).toBe(true)
        expect(made.scopes).toEqual(['read'])
        const listed = await auth.listApiTokens()
        expect(listed.map((row) => row.id)).toEqual([made.id])
        expect(JSON.stringify(listed)).not.toContain(made.token)

        // The revoke ends the session of the connection: it reports the code here, not with a stack to `reportError`.
        const reported: string[] = []
        const reports = new Set<() => void>()
        const onProtocolError = (error: FerrobaseError) => {
            reported.push(error.code)
            for (const listener of [...reports]) listener()
        }
        const connection = connect({ url: server.wsUrl, auth: async () => made.token, onProtocolError })
        connections.push(connection)
        await untilEvent(
            (listener) => connection.onReady?.(listener) ?? (() => {}),
            () => connection.user !== null && connection.user !== undefined
        )
        expect(connection.user?.id).toBe(id)
        expect(connection.auth?.kind).toBe('api_token')

        await auth.revokeApiToken(made.id)
        expect(await auth.listApiTokens()).toEqual([])
        expect(await codeOf(auth.revokeApiToken(made.id))).toBe('not_found')
        await untilEvent(
            (listener) => {
                reports.add(listener)
                return () => reports.delete(listener)
            },
            () => reported.length > 0
        )
        expect(new Set(reported)).toEqual(new Set(['session_ended']))

        const never = await auth.createApiToken({ name: 'never', scopes: ['read', 'write'], expiresInDays: null })
        expect(never.expiresAt).toBeNull()
        await auth.createApiToken({ name: 'another', scopes: ['write'], expiresInDays: 1 })
        expect(await auth.listApiTokens()).toHaveLength(2)
        await auth.revokeAllApiTokens()
        expect(await auth.listApiTokens()).toEqual([])
    })
})
