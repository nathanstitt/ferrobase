// The types of a seed (plan 4d): `packages/<p>/seed.ts` default-exports a function of the `SeedContext`.
// The imports of `ferrobase:server` are types only. The one import at run time is `./seed-clock.js`, a pure module with no
// import of its own, so a seed bundle, a browser and a Node test can all load this module.
import type { db, files, log } from 'ferrobase:server'
import type { DaySpec, SeedInterval } from './seed-clock.js'

export { at, dayAt } from './seed-clock.js'
export type { DaySpec, SeedAnchor, SeedDayOfMonth, SeedInterval } from './seed-clock.js'

/** The fields of `ctx.users.create` that each user has. */
export interface SeedUserFields {
    /** The email address, 1 to 320 bytes. */
    email: string
    /** The role of the user, 1 to 64 bytes. */
    role: string
    /** The display name. */
    name?: string
    /** The user name. */
    username?: string
    /** True for a superuser. */
    superuser?: boolean
    /** The id of the user. Without it the id comes from the email address, so it is the same at each run. */
    id?: string
}

/**
 * The fields of `ctx.users.create`. Another field is refused with `invalid_request`.
 *
 * `demo: true` makes a demo user of the seed's own package: the user gets the demo marker `users.demo_package`, so the
 * route of the package can start a session of the user with no proof. A demo user cannot be a superuser, a manager or a
 * user of `auth.firstRole` (`invalid_target`). A demo user may have no password: such a user signs in only through the
 * route of the package.
 */
export type SeedUserInput =
    | (SeedUserFields & {
          /** The password, 1 to 1024 bytes. It is never logged. */
          password: string
          /** True for a demo user of the seed's package. */
          demo?: boolean
      })
    | (SeedUserFields & {
          /** The password, 1 to 1024 bytes; a demo user may have none. It is never logged. */
          password?: string
          /** True for a demo user of the seed's package. */
          demo: true
      })

/** A user, as `ctx.users` gives it. It has no password. */
export interface SeedUserRecord {
    id: string
    email: string
    name: string
    username: string | null
    role: string
    superuser: boolean
}

/**
 * The seed clock of a run (`ctx.clock`). It is frozen, and it is the same for each package of the run: it does not change
 * when `Date` moves. It fits `SeedAnchor`, so `at(interval, ctx.clock)` of this module gives the same value as
 * `ctx.clock.at(interval)`.
 */
export interface SeedClock {
    /** The anchor day, `YYYY-MM-DD`: the UTC day of the seed clock (`seed.clock`). For `seed.clock = fixed` it is `2026-01-01`. */
    readonly day: string
    /** Midnight of the anchor day is UTC midnight minus this number of minutes (`seed.utcOffsetMinutes`, -840 to 840). */
    readonly utcOffsetMinutes: number
    /**
     * The moment (ms since the epoch, a whole minute) that `interval` gives from midnight of the anchor day, such as
     * `-1d`, `+10m` or `+1d10m`. `day` (`YYYY-MM-DD`) replaces the anchor day; the offset stays. For example, 10:00 on
     * the first day of last month is `ctx.clock.at('+10h', ctx.clock.dayAt({ months: -1, day: 1 }))`. A bad interval or
     * day throws `invalid_seed_date`.
     */
    at(interval: SeedInterval, day?: string): number
    /** The day (`YYYY-MM-DD`) that `spec` gives from the anchor day. A bad spec throws `invalid_seed_date`. */
    dayAt(spec: DaySpec): string
}

/**
 * What a seed gets. A seed gives the same rows at each run, so it has no network, no timer, no mail and no push:
 * `fetch`, `setTimeout`, `setInterval`, `mail.send` and `push.send` throw `unavailable_here`.
 */
export interface SeedContext {
    /** The name of the environment (ruling 13), such as `test` or `demo`. */
    env: string
    /** The seed clock of the run: dates relative to the anchor day. */
    clock: SeedClock
    /** A stable id for `key` in this package and environment (ruling 31). A key that is empty, over 200 bytes or has a control character throws `seed_id_key`. */
    id(key: string): string
    /**
     * The reentrant write (ruling 26), in one transaction with full authority (hooks and validation apply). `row.id` is
     * required (use `ctx.id(key)` or `ctx.newId()`); a row with no text id rejects with `invalid_row`.
     * - A row that does not exist is created.
     * - A row that this package and environment seeded is updated with each field that `row` gives. A field that `row` does
     *   not give keeps its value, and `null` clears it.
     * - Any other row (a user made it, or another package or environment seeded it) rejects with `seed_row_not_seeded`,
     *   and nothing of the put is kept.
     * - A put of the values that the row already has changes nothing (no new version, no change for a client); only its run
     *   is marked.
     *
     * Puts run one at a time: `await` each put. A `Promise.all` of puts rejects all but one of them with `unavailable_here`.
     *
     * A write through `ctx.db` is not recorded: it is not reentrant, and a later run does not delete its row.
     */
    put(collection: string, row: { id: string } & Record<string, unknown>): Promise<void>
    /** The database of the package, with full authority. */
    db: typeof db
    /** The files service of the package. */
    files: typeof files
    /** The log of the package. */
    log: typeof log
    /** The accounts of the app. Only a seed has them. */
    users: {
        /** Creates the account, or sets it back, and marks it as owned by this package and environment. */
        create(user: SeedUserInput): Promise<SeedUserRecord>
        /** The account with this email address, or `null`. */
        get(email: string): Promise<SeedUserRecord | null>
        /** A page of users in id order (ruling 36); `seeded: false` gives the accounts that no seed owns. `limit` is 1 to 1000 and is 1000 by default. */
        list(options?: { seeded?: boolean; after?: string; limit?: number }): Promise<(SeedUserRecord & { seeded: boolean })[]>
        /** Deletes an account (ruling 36); refused for one that another package or environment seeded. It gives `false` when there is no such account. */
        delete(email: string): Promise<boolean>
    }
    /** The files in `packages/<p>/seed-assets/`. Only a seed has them. */
    assets: {
        /** The bytes of the file at `path`; it rejects with `not_found` when there is none. */
        read(path: string): Promise<ArrayBuffer>
    }
    /** A new ULID from the seed stream of this package and environment: the same at each run. */
    newId(): string
}

/** The function of a seed. Its throw ends the seed. */
export type Seed = (ctx: SeedContext) => Promise<void>

/** Gives the types of a seed and returns it: the default export of `seed.ts`. */
export function defineSeed(seed: Seed): Seed {
    return seed
}
