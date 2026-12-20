// The channels of the channel tests (`crates/ferrobase/tests/channels.rs`). `__test` is the object of the test build of
// the engine: `wait(name)` holds a call until the test opens the gate `name`. This file is built, not type-checked: the
// fixture has no `package.json`.
import { channels } from 'ferrobase:server'

declare const __test: {
    wait(name: string): Promise<void>
}

// Each signed-in user subscribes; no client publishes.
channels.define('notes.news', { subscribe: 'signedIn' })

// A function rule: only the user whose id is the key.
channels.define('notes.mine', { subscribe: ({ user, key }) => key === user.id })

// A function rule that writes with the `db` of its user (after the gate of the key, when the key starts with `gate-`),
// then lets the user pass: a user who may not write is refused.
channels.define('notes.writes', {
    subscribe: async ({ key, db }) => {
        if (key !== null && key.startsWith('gate-')) {
            await __test.wait(key)
        }
        await db.create('notes/notes', { title: key ?? 'no key' })
        return true
    },
})

// A function rule that waits at the gate of its key, tries a write, ignores a refusal of it, and lets the user pass: a
// user whom the recheck of the write found gone must still be refused.
channels.define('notes.swallow', {
    subscribe: async ({ key, db }) => {
        await __test.wait(key ?? 'no key')
        try {
            await db.create('notes/notes', { title: key ?? 'no key' })
        } catch {
            // The refusal is ignored on purpose.
        }
        return true
    },
})

// A channel that the swap of a test takes away.
channels.define('notes.old', { subscribe: 'signedIn' })

// A channel whose `publish` rule the swap of a test takes away.
channels.define('notes.open', { subscribe: 'signedIn', publish: 'signedIn' })
