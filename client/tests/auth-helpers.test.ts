// Plan Task 36 `each helper of spec 25 exists`: each helper that the 1c spec (section 25) names is a function of the
// object of `createAuth(…)`, and `auth.admin` has one function for each route of section 12.7. The lists are constants
// of this test, so a helper that a later change drops fails here. No server: the auth object makes no request at start
// (no stored token and no `lastUserId`).

import { describe, expect, it } from 'vitest'
import { createAuth, memoryStorage, tokenFromLocation } from '../src/auth/index.ts'

/** The helpers of spec 25, in the order of its list. */
const HELPERS = [
    'signIn',
    'verifyMfa',
    'startMfaEnrol',
    'confirmMfaEnrol',
    'disableMfa',
    'newRecoveryCodes',
    'signOut',
    'signOutAll',
    'reauth',
    'changePassword',
    'requestPasswordReset',
    'confirmPasswordReset',
    'requestEmailVerification',
    'confirmEmailVerification',
    'requestEmailChange',
    'confirmEmailChange',
    'inspectInvite',
    'acceptInvite',
    'setup',
    'tokenFromLocation',
    'requestOtp',
    'verifyOtp',
    'startProvider',
    'finishProvider',
    'unlinkIdentity',
    'listSessions',
    'endSession',
    'listApiTokens',
    'createApiToken',
    'revokeApiToken',
    'revokeAllApiTokens',
    'impersonate',
    'stopImpersonation',
    'events',
    'config',
    'updateProfile',
    // The other parts of the auth object that spec 25 names.
    'accessToken',
    'fetch',
    'subscribe',
    'onSignOut',
] as const

/** The helper of `auth.admin` for each route of spec 12.7. */
const ADMIN: Record<string, string> = {
    R39: 'users',
    R40: 'invite',
    R41: 'inviteAgain',
    R42: 'revokeInvite',
    R43: 'update',
    R44: 'remove',
    R45: 'passwordResetLink',
    R46: 'resetMfa',
    R47: 'signOut',
    R48: 'events',
    R49: 'settings',
    R50: 'updateSettings',
    R51: 'providers',
    R52: 'setProvider',
    R53: 'removeProvider',
}

describe('auth helpers', () => {
    it('each helper of spec 25 exists', () => {
        const auth = createAuth({ url: 'http://127.0.0.1:9', storage: memoryStorage(), plainStorage: memoryStorage() })
        expect(HELPERS.length).toBeGreaterThan(30)
        const fields = auth as unknown as Record<string, unknown>
        const missing = HELPERS.filter((name) => typeof fields[name] !== 'function')
        expect(missing).toEqual([])
        expect(typeof tokenFromLocation).toBe('function')

        const routes = Object.keys(ADMIN)
        expect(routes).toEqual(Array.from({ length: 15 }, (_, n) => `R${n + 39}`))
        const admin = auth.admin as unknown as Record<string, unknown>
        const missingAdmin = routes.filter((route) => typeof admin[ADMIN[route] ?? ''] !== 'function').map((route) => `${route} ${ADMIN[route]}`)
        expect(missingAdmin).toEqual([])
    })
})
