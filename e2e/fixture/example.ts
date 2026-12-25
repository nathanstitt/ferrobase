import { join } from 'node:path'
import type { FerrobaseOptions } from '@ferrobase/playwright'

const repo = join(import.meta.dirname, '..', '..')

// The options of the fixture specs (playwright.fixture.config.ts): the example app with its seed (Ann, Bob and Carl; three
// notes in the environment `test`, thirteen in `dev`), the release binary, the invite link on the origin of each server,
// and the role `admin` as a manager role, so that an admin invites.
export const example: FerrobaseOptions = {
    app: join(repo, 'example'),
    binary: process.env.FERROBASE_BIN ?? join(repo, 'target/release/ferrobase'),
    settings: { 'auth.urls.invite': '{origin}/invite#token={token}', 'auth.managerRoles': 'admin' },
}

/** The seeded user of the notes of the example. */
export const ann = 'ann@example.test'
/** A second seeded user. */
export const bob = 'bob@example.test'
