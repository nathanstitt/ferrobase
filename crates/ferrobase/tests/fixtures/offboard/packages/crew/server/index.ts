// The server code of the user delete tests. The offboard hook refuses a guest as the new owner and logs each other
// delete. The routes delete users as the user of the call: `/remove` and `/leave` need a signed-in user; `/remove-open`
// is public, so its call has no user. `/task` makes a task with the full-authority `ctx.admin.db`.
import { auth, hooks, reject, routes } from 'ferrobase:server'

hooks.offboard(async (ctx) => {
    if (ctx.to?.role === 'guest') throw reject('guest_heir', 'a guest cannot take the tasks')
    await ctx.db.create('crew/log', { entry: `${ctx.user.id}>${ctx.to?.id ?? 'kept'}` })
    // A dry-run test reads in the counts what the hook got: the dry-run flag and the number `echo` of the options.
    const counts: Record<string, number> = { logged: 1 }
    if (ctx.dryRun) counts.dryRun = 1
    if (typeof ctx.options.echo === 'number') counts.echo = ctx.options.echo
    return counts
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

type Body = { id?: string; transferTo?: string; dryRun?: boolean; options?: Record<string, unknown> }

/** The `dryRun` and `options` of the body, with only the keys that it has. */
function deleteOptions(body: Body): { dryRun?: boolean; options?: Record<string, unknown> } {
    const given: { dryRun?: boolean; options?: Record<string, unknown> } = {}
    if (body.dryRun !== undefined) given.dryRun = body.dryRun
    if (body.options !== undefined) given.options = body.options
    return given
}

async function remove(request: Request): Promise<Response> {
    const body = (await request.json()) as Body
    const given = body.transferTo === undefined ? deleteOptions(body) : { ...deleteOptions(body), transferTo: body.transferTo }
    return answer(() => auth.admin.remove(body.id ?? '', given))
}

routes.post('/remove', remove)
routes.post('/remove-open', remove, { public: true })
routes.post('/leave', async (request) => {
    const body = (await request.json()) as Body
    return answer(() => auth.removeSelf(deleteOptions(body)))
})
routes.post(
    '/task',
    async (request, ctx) => {
        const { title, owner } = (await request.json()) as { title: string; owner: string }
        const made = await ctx.admin.db.create('crew/tasks', { title, owner })
        return Response.json({ id: made.id })
    },
    { public: true }
)
