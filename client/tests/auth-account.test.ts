// The helpers of `@ferrobase/client/auth` for invites, setup, passwords and email (plan Task 23; 1c spec section 25),
// against `ferrobase-test` (tests/auth-server.ts). A token comes from a captured mail (`lastMail`, which waits for the
// write of the mail), from the CLI, or from the setup line of the server's stderr. Each helper has a happy path and one
// refusal with its code. Each wait is on an event.

import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth, tokenFromLocation } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'
import { testId } from './helpers.ts'

const NEW_PASSWORD = 'a new long password of this user'
// The text before the setup token on the server's stderr (crates/ferrobase-auth/src/setup.rs).
const SETUP_LINE = 'setup: no superuser exists; make the first one with R21 (POST /api/auth/setup) and this token: '

let server: AuthServer

beforeAll(async () => {
    server = await startAuthServer({
        set: [
            'auth.urls.reset=http://localhost/reset#token={token}',
            'auth.urls.verify=http://localhost/verify#token={token}',
            'auth.urls.emailChange=http://localhost/email#token={token}',
            'auth.urls.invite=http://localhost/invite#token={token}',
        ],
    })
})

afterAll(async () => {
    await server?.stop()
})

/** A new auth object of the test server, with its own stores. */
function newAuth(): Auth {
    return createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
}

/** A new user named `name`, signed in on a new auth object. */
async function signedIn(name: string): Promise<Auth> {
    await server.createUser(name)
    const auth = newAuth()
    await auth.signIn(`${name}@example.test`, PASSWORD)
    return auth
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

/** The token of the link of a captured mail, read from its fragment as an app's page reads it. */
async function mailedToken(to: string, kind: string): Promise<string> {
    const mail = await server.lastMail(to, kind)
    if (mail.link === null) throw new Error(`the ${kind} mail to ${to} has no link`)
    const token = tokenFromLocation(new URL(mail.link).hash)
    if (token === null) throw new Error(`the link of the ${kind} mail has no token`)
    return token
}

describe('tokenFromLocation', () => {
    it('reads the token of a fragment', () => {
        expect(tokenFromLocation('#token=fb_reset_abc')).toBe('fb_reset_abc')
        expect(tokenFromLocation('token=fb_reset_abc')).toBe('fb_reset_abc')
        expect(tokenFromLocation('#a=1&token=x%2By')).toBe('x+y')
        expect(tokenFromLocation('')).toBeNull()
        expect(tokenFromLocation('#')).toBeNull()
        expect(tokenFromLocation('#token=')).toBeNull()
        expect(tokenFromLocation('#other=1')).toBeNull()
    })

    it('is also a method of the auth object', () => {
        expect(newAuth().tokenFromLocation('#token=fb_verify_x')).toBe('fb_verify_x')
    })
})

describe('changePassword', () => {
    it('changes the password with a fresh proof; an old proof is reauth_required until reauth', async () => {
        const auth = await signedIn('pwchange')
        await auth.changePassword(NEW_PASSWORD)
        await server.advanceClock(11 * 60 * 1000)
        expect(await codeOf(auth.changePassword('a third long password of this user'))).toBe('reauth_required')
        await auth.reauth({ password: NEW_PASSWORD })
        await auth.changePassword('a third long password of this user')
        const again = newAuth()
        const answer = await again.signIn('pwchange@example.test', 'a third long password of this user')
        expect('session' in answer).toBe(true)
    })
})

describe('the password reset', () => {
    it('requests a reset, and the token of the mail sets a new password', async () => {
        await server.createUser('pwreset')
        const auth = newAuth()
        await auth.requestPasswordReset('pwreset@example.test')
        const token = await mailedToken('pwreset@example.test', 'reset')
        await auth.confirmPasswordReset(token, NEW_PASSWORD)
        expect(auth.state).not.toBe('signedIn')
        const answer = await newAuth().signIn('pwreset@example.test', NEW_PASSWORD)
        expect('session' in answer).toBe(true)
    })

    it('refuses a wrong token with invalid_token', async () => {
        expect(await codeOf(newAuth().confirmPasswordReset('fb_reset_wrong', NEW_PASSWORD))).toBe('invalid_token')
    })
})

describe('the email verification', () => {
    it('sends a token to the address, and its use verifies the address', async () => {
        const auth = await signedIn('verify')
        expect(auth.user?.emailVerified).toBe(false)
        await auth.requestEmailVerification()
        const token = await mailedToken('verify@example.test', 'verify')
        await auth.confirmEmailVerification(token)
        const again = newAuth()
        await again.signIn('verify@example.test', PASSWORD)
        expect(again.user?.emailVerified).toBe(true)
    })

    it('refuses a wrong token with invalid_token, and a request with no user with signed_out', async () => {
        expect(await codeOf(newAuth().confirmEmailVerification('fb_verify_wrong'))).toBe('invalid_token')
        expect(await codeOf(newAuth().requestEmailVerification())).toBe('signed_out')
    })
})

describe('the email change', () => {
    it('sends a token to the new address, and its use changes the address', async () => {
        const auth = await signedIn('moving')
        await auth.requestEmailChange('moved@example.test')
        const token = await mailedToken('moved@example.test', 'email_change')
        await auth.confirmEmailChange(token)
        const answer = await newAuth().signIn('moved@example.test', PASSWORD)
        expect('session' in answer).toBe(true)
    })

    it('refuses an address that breaks the rules with invalid_email', async () => {
        const auth = await signedIn('badmove')
        expect(await codeOf(auth.requestEmailChange('not an address'))).toBe('invalid_email')
        expect(await codeOf(auth.confirmEmailChange('fb_email_wrong'))).toBe('invalid_token')
    })
})

describe('invites', () => {
    it('inspects an invite, and accepts it: the state is signedIn', async () => {
        const invite = await server.invite('invitee')
        expect(invite.link).toBe(`http://localhost/invite#token=${invite.token}`)
        const auth = newAuth()
        const token = auth.tokenFromLocation(new URL(invite.link ?? '').hash)
        expect(token).toBe(invite.token)
        const view = await auth.inspectInvite(invite.token)
        expect(view.email).toBe('invitee@example.test')
        expect(view.signInWith).toBe('email')
        expect(view.providers).toEqual([])
        const answer = await auth.acceptInvite(invite.token, 'Invitee', NEW_PASSWORD)
        expect('session' in answer).toBe(true)
        expect(auth.state).toBe('signedIn')
        expect(auth.user?.id).toBe(invite.id)
        expect(auth.user?.name).toBe('Invitee')
        expect(auth.lastUserId).toBe(invite.id)
    })

    it('refuses a used or wrong token with invalid_token', async () => {
        const invite = await server.invite('usedinvite')
        await newAuth().acceptInvite(invite.token, 'Used', NEW_PASSWORD)
        const auth = newAuth()
        expect(await codeOf(auth.acceptInvite(invite.token, 'Again', NEW_PASSWORD))).toBe('invalid_token')
        expect(await codeOf(auth.inspectInvite('fb_invite_wrong'))).toBe('invalid_token')
        expect(auth.state).not.toBe('signedIn')
    })
})

describe('setup', () => {
    it('makes the first superuser with the token of the setup line: the state is signedIn; then not_found', async () => {
        await server.untilStderr(SETUP_LINE)
        const line = server
            .stderr()
            .split('\n')
            .find((text) => text.startsWith(SETUP_LINE))
        const token = line?.slice(SETUP_LINE.length).trim() ?? ''
        expect(token).toMatch(/^fb_setup_/)
        const args = { token, id: testId('firstroot'), email: 'firstroot@example.test', name: 'Root', password: NEW_PASSWORD }
        const refused = newAuth()
        expect(await codeOf(refused.setup({ ...args, token: 'fb_setup_wrong' }))).toBe('invalid_token')
        expect(refused.state).not.toBe('signedIn')
        const auth = newAuth()
        const answer = await auth.setup(args)
        if (!('session' in answer)) throw new Error(`a session with requireMfa off: ${JSON.stringify(answer)}`)
        expect(answer.session.user.id).toBe(testId('firstroot'))
        expect(answer.session.user.superuser).toBe(true)
        expect(auth.state).toBe('signedIn')
        expect(auth.user?.id).toBe(testId('firstroot'))
        expect(await codeOf(newAuth().setup({ ...args, id: testId('secondroot'), email: 'second@example.test' }))).toBe('not_found')
    })
})
