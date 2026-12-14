// The helper `auth.push` of `@ferrobase/client/auth` (plan Task 12 of 1e-7), against `ferrobase-test`
// (tests/auth-server.ts): two users on one server, each with an auth object.

import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'

let server: AuthServer

beforeAll(async () => {
    server = await startAuthServer()
})

afterAll(async () => {
    await server?.stop()
})

/** An auth object with the user `name` signed in. */
async function signedIn(name: string): Promise<Auth> {
    await server.createUser(name)
    const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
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

const TOKEN = 'ab'.repeat(32)

describe('auth.push', () => {
    it('registers a device, lists it, moves a token to the next user, and removes only own devices', async () => {
        const a = await signedIn('push-a')
        const b = await signedIn('push-b')

        // CP1
        const device = await a.push.registerDevice({ platform: 'ios', token: TOKEN, bundle: 'org.example.app', environment: 'sandbox' })
        expect('token' in device).toBe(false)
        expect(device.platform).toBe('ios')
        expect(device.bundle).toBe('org.example.app')
        expect(device.environment).toBe('sandbox')
        expect(device.disabledAt).toBeNull()
        expect((await a.push.devices()).map((row) => row.id)).toEqual([device.id])

        // CP2
        const moved = await b.push.registerDevice({ platform: 'ios', token: TOKEN, bundle: 'org.example.app', environment: 'sandbox' })
        expect(await a.push.devices()).toEqual([])
        expect((await b.push.devices()).map((row) => row.id)).toEqual([moved.id])

        // CP3
        await b.push.removeDevice(moved.id)
        expect(await b.push.devices()).toEqual([])
        expect(await codeOf(a.push.removeDevice(moved.id))).toBe('not_found')
    })

    it('refuses a platform that is not ios or android', async () => {
        const a = await signedIn('push-c')
        // CP4
        const bad = { platform: 'web', token: TOKEN, bundle: 'org.example.app', environment: 'sandbox' } as never
        expect(await codeOf(a.push.registerDevice(bad))).toBe('invalid_request')
    })
})
