// The types of the auth event log (spec 23): the event names, a row, a page and the filters of R11, R48 and
// `ctx.auth.events`.
// This module has no imports: the declarations of server code (src/server.d.ts) read it through the package export
// `@ferrobase/client/auth/events`, and an app's compiler options apply to each source that it pulls in.

/**
 * The name of an event of the auth event log (spec 23, and the app passwords of the DAV package). It is the list
 * `EVENTS` of `crates/ferrobase-auth/src/events.rs`; a Rust test compares the two sets.
 */
export type AuthEventName =
    | 'sign_in'
    | 'sign_in.failed'
    | 'sign_in.failed_suppressed'
    | 'sign_out'
    | 'sign_out.all'
    | 'session.reuse'
    | 'session.reissue'
    | 'session.late_refresh'
    | 'session.expired'
    | 'password.changed'
    | 'password.reset'
    | 'password.reset_link'
    | 'password.set'
    | 'email.change_requested'
    | 'email.changed'
    | 'email.verified'
    | 'mfa.enabled'
    | 'mfa.disabled'
    | 'mfa.reset'
    | 'mfa.recovery_used'
    | 'mfa.recovery_regenerated'
    | 'mfa.required_changed'
    | 'invite.created'
    | 'invite.revoked'
    | 'invite.accepted'
    | 'user.role_changed'
    | 'user.disabled'
    | 'user.enabled'
    | 'user.superuser_changed'
    | 'user.deleted'
    | 'user.renamed'
    | 'api_token.created'
    | 'api_token.revoked'
    | 'app_password.created'
    | 'app_password.revoked'
    | 'basic_signin'
    | 'identity.linked'
    | 'identity.unlinked'
    | 'provider.changed'
    | 'provider.removed'
    | 'impersonation.start'
    | 'impersonation.stop'
    | 'key.rotated'
    | 'key.master_rotated'
    | 'secrets.reset'
    | 'secret.set'
    | 'secret.removed'
    | 'setup.completed'
    | 'setup.locked'
    | 'token.cli'
    | 'mail.failed'
    | 'mail.dropped'
    | 'operator.grant.created'
    | 'operator.grant.used'
    | 'operator.grant.revoked'
    | 'operator.settings.set'
    | 'operator.settings.removed'
    | 'operator.settings.api_token_step_up'
    | 'operator.secrets.set'
    | 'operator.secrets.removed'
    | 'operator.mfa.set'
    | 'operator.packages.auto_upgrade'
    | 'session.package_start'
    | 'user.created'
    | 'user.demo_set'
    | 'user.demo_cleared'

/**
 * One event of R11 and R48. In the manager view of R48, `detail` has only the keys that a manager may read, and `ip`,
 * `userAgent`, `session` and `apiToken` are blank when another user did the act or when it was an impersonation.
 */
export interface EventRow {
    id: number
    /** The time of the event, in milliseconds since the Unix epoch. */
    at: number
    event: AuthEventName
    /** The user that the event is about. */
    user: string | null
    actor: string | null
    session: string | null
    apiToken: string | null
    ip: string
    userAgent: string
    detail: unknown
}

/** A page of R11 and R48: `next` is the `before` of the next page, null at the end. */
export interface EventPage {
    events: EventRow[]
    next: number | null
}

/**
 * The filters of R48 and of `ctx.auth.events`. `since` and `until` are times in milliseconds, each a whole number from 1
 * on; `since` must be less than `until`. A bad value is `invalid_request`.
 */
export interface EventFilter {
    /** Only the events about this user. A user outside the reader's view gives an empty page. */
    user?: string
    event?: AuthEventName
    /** Only the events at this time or later. */
    since?: number
    /** Only the events before this time. */
    until?: number
    /** Only the events with an id below this one: the `next` of the page before. */
    before?: number
    /** The size of the page. */
    limit?: number
}
