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

// The client address of the call (`ctx.client`, which the server computed), and whether it is frozen.
rpc.define('notes.client', async (_args: unknown, ctx) => ({ client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client) }), {
    scope: 'read',
})

// A function that only reads, open to a token with the `read` scope.
rpc.define('notes.list', async (args: unknown, ctx) => (await ctx.db.find('notes/notes', {})).length, { scope: 'read' })

// A function that returns the titles of the rows: its answer carries data, so a token with no `read` scope cannot call it.
rpc.define('notes.titles', async (args: unknown, ctx) => (await ctx.db.find('notes/notes', {})).map((row) => row.title), {
    scope: 'read',
})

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

// Waits at the gate, then writes and ignores a refusal of the write: a caller that is gone at the gate gets no row, and
// the function answers with a value all the same.
rpc.define('notes.swallow', async (args: { gate: string; title: string }, ctx) => {
    await __test.wait(args.gate)
    try {
        await ctx.db.create('notes/notes', { title: args.title })
    } catch {
        // The refusal is ignored on purpose.
    }
    return 'swallowed'
})

// Throws an error with the code `session_ended` itself, with no recheck that failed: the caller is still there. The error
// has the name of an error of the runtime, so its code reaches the answer.
rpc.define('notes.throwEnded', async () => {
    const error = new Error('a function can throw this code') as Error & { code: string }
    error.name = 'FerrobaseError'
    error.code = 'session_ended'
    throw error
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
