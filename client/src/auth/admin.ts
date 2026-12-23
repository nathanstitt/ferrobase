// The helpers `auth.admin.*` of the admin routes (1c spec section 12.7; plan Task 29). Each calls its route with the
// bearer of the session, and gives the route's answer or throws a FerrobaseError with the route's code (`forbidden` for
// a caller who is not a manager or, where the route says so, not a superuser).

import { FerrobaseError } from '../protocol.ts'
import type {
    AdminUserPage,
    DeleteOptions,
    DeleteResult,
    EventFilter,
    EventPage,
    InviteArgs,
    Invited,
    IssuedInvite,
    IssuedReset,
    OrgSettings,
    ProviderArgs,
    ProviderForce,
    ProviderRow,
    RouteRequest,
    SendMail,
    UserView,
} from './http.ts'

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

/** The field `name` of `body`, which must be an object. */
function fieldOf(body: unknown, name: string): Record<string, unknown> {
    const field = isObject(body) ? body[name] : undefined
    if (!isObject(field)) throw malformed(name)
    return field
}

function isCounts(value: unknown): value is Record<string, number> {
    return isObject(value) && Object.values(value).every((count) => typeof count === 'number')
}

/** The answer of R44 or R57, checked. */
export function deleteResultOf(body: unknown): DeleteResult {
    if (!isObject(body) || !isCounts(body.reassigned) || !isObject(body.packages) || typeof body.dryRun !== 'boolean') {
        throw malformed('delete result')
    }
    const packages = body.packages
    if (!Object.values(packages).every(isCounts)) throw malformed('delete result')
    return { reassigned: body.reassigned, packages: packages as Record<string, Record<string, number>>, dryRun: body.dryRun }
}

/**
 * The codes of the seat rule of the app (`hooks.beforeSeat`; README "Auth", "The seat rule"). A write that gives a user a
 * seat (an invite, a create, an enable, a role change, a superuser grant) runs the rule first:
 * - `seat_refused` (402): the rule refused the seat. The message is the app's message; show it to the user.
 * - `seat_check_failed` (503): the rule could not be checked (a throw, a timeout, the memory limit, no free runtime).
 *   The write is refused. A later try can pass.
 * In both cases nothing is written.
 */
export const SEAT_CODES: ReadonlySet<string> = new Set(['seat_refused', 'seat_check_failed'])

/**
 * True when `error` is a FerrobaseError with the code `seat_refused`: the app's seat rule refused the seat. It narrows
 * only to that code, so a FerrobaseError keeps its type when the answer is false.
 */
export function isSeatRefused(error: unknown): error is FerrobaseError & { readonly code: 'seat_refused' } {
    return error instanceof FerrobaseError && error.code === 'seat_refused'
}

/** The admin helpers. */
export interface AdminHelpers {
    /** R39: a page of the users, in id order. The deleted users are left out; with `deleted: true` a superuser gets
     * only them. */
    users(page?: { after?: string; limit?: number; deleted?: boolean }): Promise<AdminUserPage>
    /** R40: a new user with an invite. The app's seat rule can refuse it: `seat_refused` (402, with the app's message)
     * or `seat_check_failed` (503) (see `SEAT_CODES`). */
    invite(args: InviteArgs): Promise<Invited>
    /** R41: a new invite token of an invited user; the older one ends. */
    inviteAgain(id: string, options?: SendMail): Promise<IssuedInvite>
    /** R42: the invite token of a user ends; the user row stays. */
    revokeInvite(id: string): Promise<void>
    /** R43: a change of a user. `superuser` needs a superuser and a fresh proof. An enable, a role change or a superuser
     * grant runs the app's seat rule: `seat_refused` (402, with the app's message) or `seat_check_failed` (503) (see
     * `SEAT_CODES`). `{ demoPackage }` alone sets the demo marker of the user to a package name, or clears it with `null`
     * (a superuser and a fresh proof; `invalid_target` for a superuser, a manager or a user of the first role). A role change
     * or a superuser grant of a user with the marker to one of those is `demo_user_role` (409). */
    update(
        id: string,
        patch:
            | { name?: string; role?: string; disabled?: boolean; superuser?: boolean; demoPackage?: never }
            | { demoPackage: string | null; name?: never; role?: never; disabled?: never; superuser?: never },
    ): Promise<UserView>
    /** R44: deletes a user, with a fresh proof. `transferTo` (a user id) gets the rows that the packages declare;
     * with none, the rows stay. */
    remove(id: string, options?: DeleteOptions & { transferTo?: string }): Promise<DeleteResult>
    /** R45: a password reset token of a user, with a fresh proof. */
    passwordResetLink(id: string, options?: SendMail): Promise<IssuedReset>
    /** R46: the MFA reset of a user, with a fresh proof; each session of the user ends. */
    resetMfa(id: string): Promise<void>
    /** R47: each session of a user ends. */
    signOut(id: string): Promise<void>
    /**
     * R48: a page of the events of the auth event log, newest first. A superuser reads each event; a manager reads the
     * manager view: the events about the own user and about the users below the own role that are not superusers, of the kinds
     * that a manager may read. Each other caller gets `forbidden`.
     */
    events(filter?: EventFilter): Promise<EventPage>
    /** R49: the org settings (a superuser only). */
    settings(): Promise<OrgSettings>
    /** R50: a change of the org settings, with a fresh proof (a superuser only). */
    updateSettings(patch: Partial<OrgSettings>): Promise<OrgSettings>
    /** R51: the provider rows, with no secret (a superuser only). */
    providers(): Promise<ProviderRow[]>
    /** R52: sets a provider row, with a fresh proof (a superuser only). `force` lets a disable, a new issuer, a new
     * kind, or a new client id of Microsoft or Apple end the only sign-in method of a user. */
    setProvider(id: string, args: ProviderArgs, options?: ProviderForce): Promise<ProviderRow>
    /** R53: removes a provider row and its links, with a fresh proof (a superuser only). `force` lets it end the only
     * sign-in method of a user. */
    removeProvider(id: string, options?: ProviderForce): Promise<void>
}

/** The helpers over `authed`, the bearer call of the auth object. */
export function adminHelpers(authed: (request: RouteRequest) => Promise<unknown>): AdminHelpers {
    const user = (id: string) => `/admin/users/${encodeURIComponent(id)}`
    const provider = (id: string) => `/admin/providers/${encodeURIComponent(id)}`
    const withQuery = (path: string, query: Record<string, string | number | undefined>) => {
        const params = new URLSearchParams()
        for (const [name, value] of Object.entries(query)) {
            if (value !== undefined) params.set(name, String(value))
        }
        const text = params.toString()
        return text === '' ? path : `${path}?${text}`
    }
    const settingsOf = (body: unknown): OrgSettings => {
        if (!isObject(body) || typeof body.requireMfa !== 'boolean') throw malformed('settings')
        return { requireMfa: body.requireMfa }
    }
    return {
        async users(page = {}) {
            const query = { after: page.after, limit: page.limit, deleted: page.deleted?.toString() }
            const answer = await authed({ method: 'GET', path: withQuery('/admin/users', query) })
            if (!isObject(answer) || !Array.isArray(answer.users)) throw malformed('user list')
            return answer as unknown as AdminUserPage
        },
        async invite(args) {
            const answer = await authed({ method: 'POST', path: '/admin/users', body: args })
            fieldOf(answer, 'user')
            fieldOf(answer, 'invite')
            return answer as Invited
        },
        async inviteAgain(id, options = {}) {
            return fieldOf(await authed({ method: 'POST', path: `${user(id)}/invite`, body: options }), 'invite') as unknown as IssuedInvite
        },
        async revokeInvite(id) {
            await authed({ method: 'DELETE', path: `${user(id)}/invite` })
        },
        async update(id, patch) {
            return fieldOf(await authed({ method: 'PATCH', path: user(id), body: patch }), 'user') as unknown as UserView
        },
        async remove(id, options = {}) {
            const query = { transferTo: options.transferTo, dryRun: options.dryRun === undefined ? undefined : String(options.dryRun) }
            const body = options.options === undefined ? undefined : { options: options.options }
            return deleteResultOf(await authed({ method: 'DELETE', path: withQuery(user(id), query), body }))
        },
        async passwordResetLink(id, options = {}) {
            return fieldOf(await authed({ method: 'POST', path: `${user(id)}/password-reset`, body: options }), 'reset') as unknown as IssuedReset
        },
        async resetMfa(id) {
            await authed({ method: 'POST', path: `${user(id)}/mfa-reset` })
        },
        async signOut(id) {
            await authed({ method: 'POST', path: `${user(id)}/sign-out` })
        },
        async events(filter = {}) {
            const answer = await authed({ method: 'GET', path: withQuery('/admin/events', { ...filter }) })
            if (!isObject(answer) || !Array.isArray(answer.events)) throw malformed('event list')
            return answer as unknown as EventPage
        },
        async settings() {
            return settingsOf(await authed({ method: 'GET', path: '/admin/settings' }))
        },
        async updateSettings(patch) {
            return settingsOf(await authed({ method: 'PATCH', path: '/admin/settings', body: patch }))
        },
        async providers() {
            const answer = await authed({ method: 'GET', path: '/admin/providers' })
            if (!isObject(answer) || !Array.isArray(answer.providers)) throw malformed('provider list')
            return answer.providers as ProviderRow[]
        },
        async setProvider(id, args, options = {}) {
            const path = withQuery(provider(id), { force: options.force === true ? 'true' : undefined })
            const answer = await authed({ method: 'PUT', path, body: args })
            if (!isObject(answer) || typeof answer.id !== 'string') throw malformed('provider')
            return answer as unknown as ProviderRow
        },
        async removeProvider(id, options = {}) {
            await authed({ method: 'DELETE', path: withQuery(provider(id), { force: options.force === true ? 'true' : undefined }) })
        },
    }
}
