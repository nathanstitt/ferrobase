// The types of a seed (plan 4d): `packages/<p>/seed.ts` default-exports a function of the `SeedContext`.
// The imports of `ferrobase:server` are types only, so this module has no import at run time.
import type { db, files, log } from 'ferrobase:server'

export interface SeedUserInput {
    email: string
    role: string
    password: string
    name?: string
    username?: string
    superuser?: boolean
    id?: string
}

export interface SeedUserRecord {
    id: string
    email: string
    name: string
    username: string | null
    role: string
    superuser: boolean
}

export interface SeedContext {
    /** The name of the environment (ruling 13), such as `test` or `demo`. */
    env: string
    /** A stable id for `key` in this package and environment (ruling 31). */
    id(key: string): string
    /** The reentrant write (ruling 26): creates the row, or updates a row that this seed owns. */
    put(collection: string, row: { id: string } & Record<string, unknown>): Promise<void>
    db: typeof db
    files: typeof files
    log: typeof log
    users: {
        create(user: SeedUserInput): Promise<SeedUserRecord>
        get(email: string): Promise<SeedUserRecord | null>
        /** A page of users in id order (ruling 36); `seeded: false` gives the accounts that no seed owns. */
        list(options?: { seeded?: boolean; after?: string; limit?: number }): Promise<(SeedUserRecord & { seeded: boolean })[]>
        /** Deletes an account (ruling 36); refused for one that another package or environment seeded. */
        delete(email: string): Promise<boolean>
    }
    assets: { read(path: string): Promise<ArrayBuffer> }
    newId(): string
}

export type Seed = (ctx: SeedContext) => Promise<void>

/** Gives the types of a seed and returns it: the default export of `seed.ts`. */
export function defineSeed(seed: Seed): Seed {
    return seed
}
