// The server code of the tests of the writes that end at a hook limit (`crates/ferrobase/tests/kept_timeouts.rs`).
// `__test` is the object of the test build of the engine; the server code of a release build has no such global.
// This file is built, not type-checked: the fixture has no `package.json`.
import { hooks } from 'ferrobase:server'

declare const __test: {
    wait(name: string): Promise<void>
}

// An audit log, as TinyCld's core writes one: it reads the user and writes one entry for each change, in the time of
// the commit limit of the collection.
hooks.beforeCommit('notes/notes', async ({ changes, user, db }) => {
    if (user === null) return
    await db.get('notes/notes', changes[0].id)
    await db.batch(
        changes.map((change) => ({
            create: 'notes/audit',
            record: { owner: user.id, resource: change.id, verb: change.old === null ? 'created' : 'updated' },
        }))
    )
})

// The hook of a batch: it copies each change, reads the store, and then waits at the gate that the title of the first
// record names. The test moves the clock of the limits past the commit limit while the hook waits.
hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    const copies = changes.map((change) => ({ ...change.record }))
    await db.get('notes/notes', changes[0].id)
    const title: string = copies[0]?.title ?? ''
    if (title.startsWith('gate:')) await __test.wait(title.slice('gate:'.length))
})

// The hook of a row with a large `json` field. A row whose tag names a gate reads the store and waits there; a row
// with no tag does nothing, so its write ends at the record limit only when the copy of the row into the hook uses it.
hooks.before('notes/prefs', 'create', async ({ record, db }) => {
    const tag: string | null = record.tag
    if (tag === null || !tag.startsWith('gate:')) return
    await db.get('notes/prefs', record.id)
    await __test.wait(tag.slice('gate:'.length))
})
