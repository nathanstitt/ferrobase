// The server code of the tests of the user of an `after` hook of `users`: each hook keeps what it saw in KV, and a
// public route reads it, so that a test needs no access to the output of the server.
import { auth, hooks, kv, routes } from 'ferrobase:server'

for (const op of ['create', 'update', 'delete'] as const) {
    hooks.after('users', op, async ({ record, user, authority, origin, seq }) => {
        const id = record?.id ?? null
        // A random part, so that a second run for the same change adds a row and does not overwrite the first.
        await kv.set(`seen:${seq}:${id}:${Math.random()}`, { op, record: id, user, authority, origin })
    })
}

// Each row with its key: one key for each run of a hook, so a test sees a run that came twice.
// `auth.admin.remove` of server code, as the signed-in user of the call.
routes.post('/remove', async (request) => {
    const { id } = (await request.json()) as { id: string }
    return Response.json(await auth.admin.remove(id))
})

routes.get('/seen', async () => Response.json((await kv.list({ prefix: 'seen:' })).map((row) => ({ key: row.key, ...row.value }))), {
    public: true,
})
