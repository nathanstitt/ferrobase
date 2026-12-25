// The helper of the push device routes `/api/push/devices` (1e-7 plan Task 12). The server never answers with a token.

import { FerrobaseError } from '../protocol.ts'
import type { RouteRequest } from './http.ts'

/** One push device of the signed-in user. */
export interface PushDevice {
    id: string
    platform: 'ios' | 'android'
    bundle: string
    environment: 'production' | 'sandbox'
    createdAt: number
    lastSeenAt: number
    disabledAt: number | null
    disabledReason: string | null
}

export interface NewPushDevice {
    platform: 'ios' | 'android'
    token: string
    bundle: string
    environment: 'production' | 'sandbox'
}

/**
 * The push helpers. A session of the kind `package` (a session that the route of a package started) gets `not_allowed` from
 * each of them: many visitors can share one demo user, so a device of one would get the pushes of the others.
 */
export interface PushHelpers {
    /** Registers the push token of this device for the signed-in user (a token of another user moves to this user). */
    registerDevice(device: NewPushDevice): Promise<PushDevice>
    /** The devices of the signed-in user. */
    devices(): Promise<PushDevice[]>
    /** Removes one device of the signed-in user. Call it before `signOut` on a shared device. */
    removeDevice(id: string): Promise<void>
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

function isNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value)
}

function isNullable(value: unknown, check: (v: unknown) => boolean): boolean {
    return value === null || check(value)
}

/** `value` as a device, or a throw. */
function deviceOf(value: unknown): PushDevice {
    if (
        !isObject(value) ||
        typeof value.id !== 'string' ||
        (value.platform !== 'ios' && value.platform !== 'android') ||
        typeof value.bundle !== 'string' ||
        (value.environment !== 'production' && value.environment !== 'sandbox') ||
        !isNumber(value.createdAt) ||
        !isNumber(value.lastSeenAt) ||
        !isNullable(value.disabledAt, isNumber) ||
        !isNullable(value.disabledReason, (v) => typeof v === 'string')
    ) {
        throw malformed('push device')
    }
    return {
        id: value.id,
        platform: value.platform,
        bundle: value.bundle,
        environment: value.environment,
        createdAt: value.createdAt as number,
        lastSeenAt: value.lastSeenAt as number,
        disabledAt: value.disabledAt as number | null,
        disabledReason: value.disabledReason as string | null,
    }
}

/** The helpers over the bearer call `authed`. */
export function pushHelpers(authed: (request: RouteRequest) => Promise<unknown>): PushHelpers {
    return {
        async registerDevice(device) {
            const answer = await authed({ api: 'push', method: 'POST', path: '/devices', body: device })
            if (!isObject(answer)) throw malformed('push device')
            return deviceOf(answer.device)
        },
        async devices() {
            const answer = await authed({ api: 'push', method: 'GET', path: '/devices' })
            if (!isObject(answer) || !Array.isArray(answer.devices)) throw malformed('list of push devices')
            return answer.devices.map(deviceOf)
        },
        async removeDevice(id) {
            await authed({ api: 'push', method: 'DELETE', path: `/devices/${encodeURIComponent(id)}` })
        },
    }
}
