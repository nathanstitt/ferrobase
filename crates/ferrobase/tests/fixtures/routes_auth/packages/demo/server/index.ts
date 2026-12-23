// The routes of the tests of the caller of a route (`tests/routes_auth.rs`). Each route is one case of the caller.
import { authorize, can, pages, routes } from 'ferrobase:server'

// The frame policy of a page (`tests/routes_auth.rs`, plan G11): each form page may be framed by any origin.
pages.frameAncestors('/p/forms/:token', () => 'any')

// A frame function that writes one note for each run, so a test can see whether it ran (ruling C1).
pages.frameAncestors('/p/counted/:token', async (_input, ctx) => {
    await ctx.admin.db.create('demo/notes', { title: 'framed' })
    return 'any'
})

// The caller, as the route sees it.
routes.get('/me', async (_request, ctx) => Response.json({ id: ctx.user.id, role: ctx.user.role }))

// A public route: no caller is needed, and a bearer is still checked.
routes.get('/pub', async (_request, ctx) => Response.json({ user: ctx.user ?? null }), { public: true })

// The audit log through `ctx.auth.events`, for the caller (`tests/auth_events_call.rs`): the page, or the code and the
// message of the throw. The query `user` and `since` go to the filter as they are.
routes.get('/events', async (request, ctx) => {
    const query = new URL(request.url).searchParams
    const filter: Record<string, string | number> = { limit: 100 }
    const user = query.get('user')
    if (user !== null) filter.user = user
    const since = query.get('since')
    if (since !== null) filter.since = Number(since)
    try {
        return Response.json(await ctx.auth.events(filter))
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message })
    }
})

// The rows that the rules of `proved` and `kinds` show to the caller, through `ctx.db` and through `ctx.admin.db`.
routes.get('/seen', async (_request, ctx) =>
    Response.json({
        proved: (await ctx.db.find('demo/proved', {})).length,
        provedAdmin: (await ctx.admin.db.find('demo/proved', {})).length,
        kinds: (await ctx.db.find('demo/kinds', {})).length,
    })
)

// The client address of the request, as the server gives it, and whether the route can change it.
routes.get(
    '/client',
    async (_request, ctx) => Response.json({ client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client) }),
    { public: true }
)

routes.get('/url', async (request) => Response.json({ url: request.url }))

routes.get('/headers', async (request) => {
    const seen: string[] = []
    for (const [name] of request.headers) seen.push(name)
    return Response.json(seen)
})

// A `GET` that writes through `ctx.db`: a token with only `read` must not write through it.
routes.get('/write-get', async (_request, ctx) => {
    await ctx.db.create('demo/notes', { title: 'by get' })
    return Response.json({ done: true })
})

routes.post('/write-post', async (_request, ctx) => {
    await ctx.db.create('demo/notes', { title: 'by post' })
    return Response.json({ done: true })
})

// A `POST` that only reads: its answer carries data, so a token with no `read` scope must not get it.
routes.post('/titles-post', async (_request, ctx) => Response.json((await ctx.db.find('demo/notes', {})).map((n) => n.title)))

// A write of `ctx.admin.db`, in the call of the caller.
routes.post('/write-admin', async (_request, ctx) => {
    await ctx.admin.db.create('demo/notes', { title: 'by admin' })
    return Response.json({ done: true })
})

// A write in a transaction of `ctx.db`: its commit carries the mark of an impersonation caller.
routes.post('/write-tx', async (_request, ctx) => {
    await ctx.db.transaction(async (tx) => {
        await tx.create('demo/notes', { title: 'by tx' })
    })
    return Response.json({ done: true })
})

// `can` and `authorize` of the caller, and the rows that `ctx.db` shows to the same caller: the three agree.
routes.get('/can', async (_request, ctx) => {
    const [kind] = await ctx.admin.db.find('demo/kinds', {})
    const [proved] = await ctx.admin.db.find('demo/proved', {})
    let authorized = true
    try {
        await authorize(ctx.user, 'read', 'demo/kinds', kind)
    } catch (error) {
        authorized = false
    }
    return Response.json({
        can: await can(ctx.user, 'read', 'demo/kinds', kind),
        authorized,
        db: (await ctx.db.find('demo/kinds', {})).length,
        canProved: await can(ctx.user, 'read', 'demo/proved', proved),
        dbProved: (await ctx.db.find('demo/proved', {})).length,
    })
})

const bytesOf = (text: string): Uint8Array => new TextEncoder().encode(text)

// A call that is open while the test changes the caller: it answers `ready`, waits for the first chunk of its body, and
// then does one write (`?to=notes` or `?to=admins`, through `ctx.db`), or begins a transaction (`?to=begin`). The second
// chunk of the answer says what happened.
routes.post(
    '/gated',
    async (request, ctx) => {
        const to = new URL(request.url).searchParams.get('to')
        const reader = request.body!.getReader()
        let step = 0
        const stream = new ReadableStream({
            async pull(controller) {
                if (step === 0) {
                    controller.enqueue(bytesOf('ready'))
                } else if (step === 1) {
                    try {
                        if (to === 'begin') {
                            await reader.read()
                            await ctx.db.transaction(async () => {})
                        } else {
                            await reader.read()
                            await ctx.db.create(`demo/${to}`, { title: 'late' })
                        }
                        controller.enqueue(bytesOf('wrote'))
                    } catch (error) {
                        controller.enqueue(bytesOf(`refused:${(error as { code?: string }).code}`))
                    }
                } else {
                    controller.close()
                }
                step += 1
            },
        })
        return new Response(stream)
    },
    { stream: true }
)
