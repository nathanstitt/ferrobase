// The server code of the tests of the user of an `after` hook of `users`: each hook keeps what it saw in KV, and a
// public route reads it, so that a test needs no access to the output of the server.
import { hooks, kv, routes } from 'ferrobase:server'

for (const op of ['create', 'update', 'delete'] as const) {
    hooks.after('users', op, async ({ record, user, authority, origin, seq }) => {
        const id = record?.id ?? null
        await kv.set(`seen:${seq}:${id}`, { op, record: id, user, authority, origin })
    })
}

routes.get('/seen', async () => Response.json((await kv.list({ prefix: 'seen:' })).map((row) => row.value)), { public: true })
