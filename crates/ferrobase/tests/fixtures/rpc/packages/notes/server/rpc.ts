// The functions of the call tests (`crates/ferrobase/tests/rpc.rs`). `__test` is the object of the test build of the
// engine: `wait(name)` holds a call until the test opens the gate `name`, and `mark(name)` tells the test that a call has
// reached a step. This file is built, not type-checked: the fixture has no `package.json`.
import { rpc } from 'ferrobase:server'

declare const __test: {
    wait(name: string): Promise<void>
    mark(name: string): void
}

// Writes one row and returns its id: the answer carries the commit sequence.
rpc.define('notes.add', async (args: { title: string }, ctx) => {
    const row = await ctx.db.create('notes/notes', { title: args.title })
    return { id: row.id }
})

// A function that only reads, open to a token with the `read` scope.
rpc.define('notes.list', async (args: unknown, ctx) => (await ctx.db.find('notes/notes', {})).length, { scope: 'read' })

// A `read` function that writes: the write is refused when the token has no `write` scope.
rpc.define('notes.tryWrite', async (args: unknown, ctx) => (await ctx.db.create('notes/notes', { title: 'try' })).id, {
    scope: 'read',
})

// Waits at the gate `args.gate`, then writes: a caller that is gone at the gate cannot write.
rpc.define('notes.slow', async (args: { gate: string; title: string }, ctx) => {
    await __test.wait(args.gate)
    const row = await ctx.db.create('notes/notes', { title: args.title })
    return { id: row.id }
})

// Waits at the gate, and has no write: it answers after the gate opens.
rpc.define('notes.hold', async (args: { gate: string }) => {
    await __test.wait(args.gate)
    return 'held'
})

// Writes, then runs for ever: the call limit ends it, and the write stays.
rpc.define('notes.loop', async (args: { title: string }, ctx) => {
    await ctx.db.create('notes/notes', { title: args.title })
    __test.mark('loop')
    for (;;) {
        // never ends
    }
})
