// The routes of the tests of the email-proof code (`tests/package_sessions.rs`). Each route answers 200 with the value,
// or with the code and the message of the throw.
// `__test` is the object of the test build of the engine; the server code of a release build has no such global.
// This file is built, not type-checked: the fixture has no `package.json`.
import { codes, routes, rpc } from 'ferrobase:server'

declare const __test: {
    proof(): Promise<{ package: string; email: string } | null>
}

async function answer(run: () => Promise<unknown>): Promise<Response> {
    try {
        return Response.json({ ok: await run() })
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message })
    }
}

// The body is the options of `codes.issue`, as they are.
routes.post('/issue', async (request) => {
    const options = await request.json()
    return answer(() => codes.issue(options))
}, { public: true })

// A redeem, then the proof of this call.
routes.post('/redeem', async (request) => {
    const { id, code } = await request.json()
    return answer(async () => {
        const subject = await codes.redeem({ id, code, purpose: 'signin' })
        return { subject, proof: await __test.proof() }
    })
}, { public: true })

// The proof of a call that redeems nothing.
routes.get('/proof', async () => answer(() => __test.proof()), { public: true })

// A redeem, then `ctx.auth.users.ensure` of `email` in the same call.
routes.post('/ensure-after-redeem', async (request, ctx) => {
    const { id, code, email } = await request.json()
    return answer(async () => {
        await codes.redeem({ id, code, purpose: 'signin' })
        return await ctx.auth.users.ensure({ email, role: 'guest' })
    })
}, { public: true })

// A redeem, then `ctx.auth.users.ensure` inside a transaction of `ctx.admin.db`.
routes.post('/ensure-in-transaction', async (request, ctx) => {
    const { id, code, email } = await request.json()
    return answer(async () => {
        await codes.redeem({ id, code, purpose: 'signin' })
        return await ctx.admin.db.transaction(async () => ctx.auth.users.ensure({ email, role: 'guest' }))
    })
}, { public: true })

// A redeem, then `ctx.auth.sessions.start` of `user` two times in the same call: the first answer and the code of the
// second.
routes.post('/start-twice', async (request, ctx) => {
    const { id, code, user } = await request.json()
    return answer(async () => {
        await codes.redeem({ id, code, purpose: 'signin' })
        const first = await ctx.auth.sessions.start(user, { reason: 'first' })
        try {
            await ctx.auth.sessions.start(user, { reason: 'second' })
            return { first, second: 'started' }
        } catch (error) {
            return { first, second: (error as { code?: string }).code }
        }
    })
}, { public: true })

// A redeem, a start of a user that does not exist (refused, so no row), then a start of `user` in the same call: the
// code of the first and the answer of the second.
routes.post('/start-retry', async (request, ctx) => {
    const { id, code, user } = await request.json()
    return answer(async () => {
        await codes.redeem({ id, code, purpose: 'signin' })
        let first = 'started'
        try {
            await ctx.auth.sessions.start('no-such-user', { reason: 'first' })
        } catch (error) {
            first = (error as { code?: string }).code ?? 'no code'
        }
        return { first, second: await ctx.auth.sessions.start(user, { reason: 'second' }) }
    })
}, { public: true })

// A redeem, then `ctx.auth.sessions.start` inside a transaction of `ctx.admin.db`.
routes.post('/start-in-transaction', async (request, ctx) => {
    const { id, code, user } = await request.json()
    return answer(async () => {
        await codes.redeem({ id, code, purpose: 'signin' })
        return await ctx.admin.db.transaction(async () => ctx.auth.sessions.start(user, { reason: 'r' }))
    })
}, { public: true })

// A stream route that answers first and calls `ctx.auth.sessions.start` in the body: the body is `head:` and the code of
// the throw. The stream pulls its first chunk when it is made, so the start waits for the second pull: the client reads
// it after the head went out.
routes.post('/start-after-respond', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    let step = 0
    const stream = new ReadableStream({
        async pull(controller) {
            step += 1
            if (step === 1) {
                controller.enqueue(new TextEncoder().encode('head:'))
                return
            }
            if (step > 2) {
                controller.close()
                return
            }
            try {
                await ctx.auth.sessions.start(user, { reason: 'r' })
                controller.enqueue(new TextEncoder().encode('started'))
            } catch (error) {
                controller.enqueue(new TextEncoder().encode(`${(error as { code?: string }).code}`))
            }
        },
    })
    return new Response(stream)
}, { public: true, stream: true })

// A redeem, then a start of `user`: the answer of the start. A throw is not caught, so the route answers its code.
routes.post('/start', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    return Response.json(await ctx.auth.sessions.start(user, { reason: 'r' }))
}, { public: true })

// As `/start`, and the route sets a cookie with the name of the refresh cookie itself.
routes.post('/start-cookie', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    const started = await ctx.auth.sessions.start(user, { reason: 'r' })
    return Response.json(started, { headers: { 'set-cookie': '__Host-fb_refresh=x; Path=/; Secure' } })
}, { public: true })

// A redeem and a start, then a throw.
routes.post('/start-throw', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    await ctx.auth.sessions.start(user, { reason: 'r' })
    throw new Error('the route fails after the start')
}, { public: true })

// A redeem and a start, then an answer of 503.
routes.post('/start-503', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    await ctx.auth.sessions.start(user, { reason: 'r' })
    return new Response('', { status: 503 })
}, { public: true })

// A redeem, then a start that the route does not wait for: the route answers at once.
routes.post('/start-no-wait', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    ctx.auth.sessions.start(user, { reason: 'r' })
    return Response.json('answered')
}, { public: true })

// A start of the user of the query in a GET route (and in its HEAD): the answer, or the code and the message of the
// throw. The header `x-start` has the code too, for the HEAD, which has no body.
routes.get('/start-get', async (request, ctx) => {
    const user = new URL(request.url).searchParams.get('user') ?? ''
    try {
        return Response.json({ ok: await ctx.auth.sessions.start(user, { reason: 'r' }) }, { headers: { 'x-start': 'started' } })
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message }, { headers: { 'x-start': `${code}` } })
    }
}, { public: true })

// A redeem and a start, then a write of `ctx.admin.db`: a test holds that write and drops the request meanwhile.
routes.post('/start-then-write', async (request, ctx) => {
    const { id, code, user } = await request.json()
    await codes.redeem({ id, code, purpose: 'signin' })
    const started = await ctx.auth.sessions.start(user, { reason: 'r' })
    await ctx.admin.db.create('demo/notes', { title: 'after the start' })
    return Response.json(started)
}, { public: true })

// The session of the caller (`ctx.session`) and whether it is frozen; a call with no caller answers `null`.
routes.get('/session', async (_request, ctx) => Response.json({ session: ctx.session, frozen: Object.isFrozen(ctx.session) }), {
    public: true,
})

// The session of the caller of an rpc call.
rpc.define('demo.session', async (_args: unknown, ctx) => ({ session: ctx.session, frozen: Object.isFrozen(ctx.session) }))

// `ctx.auth.sessions.start` in an rpc call: the code of the throw, or the answer.
rpc.define('demo.start', async (args: { user: string }, ctx) => {
    try {
        return { ok: await ctx.auth.sessions.start(args.user, { reason: 'r' }) }
    } catch (error) {
        return { code: (error as { code?: string }).code }
    }
})

// `ctx.auth.users.ensure` in an rpc call: the code of the throw, or the answer.
rpc.define('demo.ensure', async (args: { email: string }, ctx) => {
    try {
        return { ok: await ctx.auth.users.ensure({ email: args.email, role: 'guest' }) }
    } catch (error) {
        return { code: (error as { code?: string }).code }
    }
})
