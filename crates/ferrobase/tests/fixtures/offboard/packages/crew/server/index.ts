// The server code of the user delete tests. The offboard hook refuses a guest as the new owner and logs each other
// delete. The routes delete users as the user of the call: `/remove` and `/leave` need a signed-in user; `/remove-open`
// is public, so its call has no user. `/task` makes a task with the full-authority `ctx.admin.db`.
import { auth, hooks, reject, routes } from 'ferrobase:server'

hooks.offboard(async (ctx) => {
    if (ctx.to?.role === 'guest') throw reject('guest_heir', 'a guest cannot take the tasks')
    await ctx.db.create('crew/log', { entry: `${ctx.user.id}>${ctx.to?.id ?? 'kept'}` })
    return { logged: 1 }
})

/** The answer of a delete, or the code and the reason of its error. */
async function answer(run: () => Promise<unknown>): Promise<Response> {
    try {
        return Response.json({ answer: await run() })
    } catch (error) {
        const failed = error as { code?: string; reason?: string }
        return Response.json({ code: failed.code ?? String(error), reason: failed.reason ?? null })
    }
}

async function remove(request: Request): Promise<Response> {
    const { id, transferTo } = (await request.json()) as { id: string; transferTo?: string }
    return answer(() => auth.admin.remove(id, transferTo === undefined ? {} : { transferTo }))
}

routes.post('/remove', remove)
routes.post('/remove-open', remove, { public: true })
routes.post('/leave', async () => answer(() => auth.removeSelf()))
routes.post(
    '/task',
    async (request, ctx) => {
        const { title, owner } = (await request.json()) as { title: string; owner: string }
        const made = await ctx.admin.db.create('crew/tasks', { title, owner })
        return Response.json({ id: made.id })
    },
    { public: true }
)
