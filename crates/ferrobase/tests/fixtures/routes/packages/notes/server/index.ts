// The routes of the HTTP tests of routes (`tests/routes_http.rs`). Each route is one case of the HTTP layer; the tests
// name the path.
import { kv, routes } from 'ferrobase:server'

// The object of the test build of the engine: `wait(name)` holds a call until the test opens the gate `name`. This file
// is built, not type-checked: the fixture has no `package.json`.
declare const __test: {
    wait(name: string): Promise<void>
}

const bytesOf = (text: string): Uint8Array => new TextEncoder().encode(text)

// A private route: the caller and nothing else.
routes.get('/me', async (_request, ctx) => Response.json({ id: ctx.user.id }))

// Public routes: no caller is needed, and a bearer is still checked.
routes.get('/pub', async (_request, ctx) => Response.json({ user: ctx.user }), { public: true })

routes.get(
    '/headers',
    async (request) => {
        const seen: Record<string, string> = {}
        for (const [name, value] of request.headers) seen[name] = value
        return Response.json(seen)
    },
    { public: true }
)

// The value of the request header `x-test`, sent back in the answer header `x-echo`.
routes.get('/echo', async (request) => new Response('echo', { headers: { 'x-echo': request.headers.get('x-test') ?? '' } }), {
    public: true,
})

routes.get('/plain', async () => new Response('plain'), { public: true })

routes.get('/cached', async () => new Response('cached', { headers: { 'cache-control': 'max-age=60' } }), { public: true })

routes.get(
    '/cookies',
    async () => {
        const headers = new Headers()
        headers.append('set-cookie', '__Host-fb_refresh=evil; Path=/; Secure; HttpOnly')
        headers.append('set-cookie', '__Host-fb_refresh=; Path=/; Secure; HttpOnly; Max-Age=0')
        headers.append('set-cookie', '__HOST-FB_oauth=evil')
        headers.append('set-cookie', 'session=ok')
        return new Response('cookies', { headers })
    },
    { public: true }
)

// The rest of a path, as the route sees it.
routes.get('/files/*rest', async (_request, ctx) => Response.json({ rest: ctx.params.rest }), { public: true })

// A write at the start of the call: a request that the HTTP layer refuses must leave no row.
routes.post('/upload', async (request) => {
    await kv.set('started', 1)
    const body = await request.arrayBuffer()
    return Response.json({ bytes: body.byteLength })
})

// A route that fails after a commit, and one that fails before any write: only the first error body has the seq.
routes.post('/fails-after-write', async (_request, ctx) => {
    await ctx.admin.db.create('notes/notes', { title: 'stored' })
    throw new Error('x')
})
routes.post('/fails-early', async () => {
    throw new Error('x')
})

// A route that commits and answers with its own Response of the status in the path: the answer has `Ferrobase-Seq`.
// The route `/forged-seq` writes nothing and sets the header itself: the server drops it.
routes.post('/writes/:status', async (_request, ctx) => {
    await ctx.admin.db.create('notes/notes', { title: 'stored' })
    return new Response('done', { status: Number(ctx.params.status) })
})
routes.post('/forged-seq', async () => new Response('forged', { headers: { 'ferrobase-seq': '999' } }))
routes.get('/writes-get', async (_request, ctx) => {
    await ctx.admin.db.create('notes/notes', { title: 'stored' })
    return new Response('done')
})

// Public routes with no caller that write: their answers name no seq (owner ruling Q1).
routes.post(
    '/public-writes/:how',
    async (_request, ctx) => {
        await ctx.admin.db.create('notes/notes', { title: 'stored' })
        if (ctx.params.how === 'fails') throw new Error('x')
        return new Response('done')
    },
    { public: true }
)

// Cross-origin answers after a commit: the server exposes Ferrobase-Seq, and keeps the route's own expose list.
routes.post('/cors/:own', async (_request, ctx) => {
    await ctx.admin.db.create('notes/notes', { title: 'stored' })
    const headers: Record<string, string> = { 'access-control-allow-origin': 'https://app.example' }
    if (ctx.params.own === 'own') headers['access-control-expose-headers'] = 'X-Own'
    if (ctx.params.own === 'named') headers['access-control-expose-headers'] = 'X-Own, Ferrobase-Seq'
    return new Response('done', { headers })
})

// A running call that holds its place after it read its body (the timers of the tests are held).
routes.post('/park', async (request) => {
    await request.arrayBuffer()
    await kv.set('started', 1)
    await new Promise((resolve) => setTimeout(resolve, 3_600_000))
    return new Response('late')
})

// A stream route that answers at once and never reads its body.
routes.post('/ignore', async () => new Response('ignored'), { stream: true })

// A route that reads its body as a stream: its limit is the one of the stream routes.
routes.post(
    '/stream-upload',
    async (request) => {
        const reader = request.body!.getReader()
        let bytes = 0
        for (;;) {
            const { done, value } = await reader.read()
            if (done) break
            bytes += value.byteLength
        }
        return Response.json({ bytes })
    },
    { stream: true }
)

// A stream route that writes a row each time it has read 64 KiB more of its body, so that a test knows that the server
// has those bytes, and then answers with the count of all bytes.
routes.post(
    '/stream-tally',
    async (request) => {
        const reader = request.body!.getReader()
        let bytes = 0
        for (;;) {
            const { done, value } = await reader.read()
            if (done) break
            const before = Math.floor(bytes / 65536)
            bytes += value.byteLength
            const after = Math.floor(bytes / 65536)
            if (after > before) await kv.set(`tally-${after}`, bytes)
        }
        return Response.json({ bytes })
    },
    { stream: true }
)

// A download that writes one chunk, then waits for the client to send its body, then writes the second chunk: the
// client sends its body after it has read the first chunk, so the test needs no timer.
routes.post(
    '/gate',
    async (request) => {
        const reader = request.body!.getReader()
        let step = 0
        const stream = new ReadableStream({
            async pull(controller) {
                if (step === 0) {
                    controller.enqueue(bytesOf('one'))
                } else if (step === 1) {
                    await reader.read()
                    controller.enqueue(bytesOf('two'))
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

// A body that stops with an error after its first chunk: the client must see a cut, not a clean end.
routes.get(
    '/cut',
    async () => {
        let step = 0
        const stream = new ReadableStream({
            pull(controller) {
                if (step === 0) {
                    controller.enqueue(bytesOf('partial'))
                } else {
                    controller.error(new Error('the route failed'))
                }
                step += 1
            },
        })
        return new Response(stream)
    },
    { public: true }
)

// Routes that wait off the CPU at the gate `name` (as for the answer of a slow `fetch`), then answer 200
// (`tests/routes_under_load.rs`): the CPU limit does not count the wait, and the wall backstop ends it.
routes.get(
    '/slow/:name',
    async (_request, ctx) => {
        await __test.wait(ctx.params.name)
        return new Response('slow')
    },
    { public: true }
)
routes.get(
    '/slow-stream/:name',
    async (_request, ctx) => {
        await __test.wait(ctx.params.name)
        return new Response('slow-stream')
    },
    { public: true, stream: true }
)

// A route of another method on one path, for the 405 answer.
routes.post('/notes', async () => new Response('created', { status: 201 }))
routes.get('/notes', async () => new Response('list'))
