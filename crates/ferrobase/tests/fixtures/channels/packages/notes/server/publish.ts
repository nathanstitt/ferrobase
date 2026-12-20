// The server publishes of the channel tests (`crates/ferrobase/tests/channels.rs`): a public route and functions that call
// `channels.publish`. Each answers `{ ok: true }`, or `{ ok: false, code }` with the code of the refusal.
import { channels, routes, rpc } from 'ferrobase:server'

declare const __test: {
    wait(name: string): Promise<void>
}

async function publish(channel: string, data: unknown): Promise<{ ok: boolean; code?: string }> {
    try {
        await channels.publish(channel, data)
        return { ok: true }
    } catch (error) {
        return { ok: false, code: (error as { code?: string }).code ?? String(error) }
    }
}

routes.post(
    '/publish',
    async (request) => {
        const body = (await request.json()) as { channel: string; data: unknown }
        return Response.json(await publish(body.channel, body.data))
    },
    { public: true }
)

rpc.define('notes.publish', async (args: { channel: string; data: unknown }) => publish(args.channel, args.data))

// Writes a row, then publishes: the subscriber gets the change of the row before the message.
rpc.define('notes.addThenPublish', async (args: { channel: string; title: string }, ctx) => {
    const row = await ctx.db.create('notes/notes', { title: args.title })
    return publish(args.channel, { id: row.id })
})

// Holds a place of the route class until the test opens the gate.
rpc.define('notes.hold', async (args: { gate: string }) => {
    await __test.wait(args.gate)
    return 'held'
})
