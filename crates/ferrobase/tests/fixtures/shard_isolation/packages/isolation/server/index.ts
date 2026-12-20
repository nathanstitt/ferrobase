// The server code of `tests/shard_isolation.rs` (plan 9-1, Task 10). The routes are public, so that the test calls them
// with no token: the write of an item, raw SQL that reads the items of its own org or that tries to reach a file of the
// host (`ATTACH`, `VACUUM INTO`, `readfile`, `load_extension`), and a `fetch` of a URL that the test gives. Each
// statement is a constant template: the path is a bound value. A failure is not thrown: the route answers with its code.
import { jobs, log, routes } from 'ferrobase:server'

type Item = { id: string; title: string }

routes.post(
    '/item',
    async (request, ctx) => {
        const body: Item = await request.json()
        await ctx.admin.db.create('isolation/items', { id: body.id, title: body.title })
        return Response.json({ ok: true })
    },
    { public: true }
)

// A `warn` line whose context is the marker of the test: Sentry gets the context of a line, not its message.
routes.post(
    '/warn',
    async (request) => {
        const body: { marker: string } = await request.json()
        log.warn(body.marker, 'a warn line of a test')
        return Response.json({ ok: true })
    },
    { public: true }
)

// The job logs its marker at `warn` in the span of its run (which names its pool), then writes the item `id`.
jobs.define<{ id: string; marker: string }>('isolation-mark', async ({ payload, db }) => {
    log.warn('isolation.job', payload.marker)
    await db.create('isolation/items', { id: payload.id, title: payload.marker })
})

routes.post(
    '/job',
    async (request) => {
        const body: { id: string; marker: string } = await request.json()
        const job = await jobs.enqueue('isolation-mark', { id: body.id, marker: body.marker })
        return Response.json({ ok: true, job })
    },
    { public: true }
)

// The raw statements: `own` reads the items of the org; each other one names the file `path`.
routes.post(
    '/sql',
    async (request, ctx) => {
        const body: { statement: string; path: string } = await request.json()
        const db = ctx.admin.db
        const path = body.path
        try {
            switch (body.statement) {
                case 'own':
                    return Response.json({ rows: await db.sql`SELECT id, title FROM isolation_items ORDER BY id` })
                case 'attach':
                    return Response.json({ rows: await db.sql`ATTACH DATABASE ${path} AS other` })
                case 'vacuum':
                    return Response.json({ rows: await db.sql`VACUUM INTO ${path}` })
                case 'readfile':
                    return Response.json({ rows: await db.sql`SELECT readfile(${path}) AS bytes` })
                case 'extension':
                    return Response.json({ rows: await db.sql`SELECT load_extension(${path}) AS loaded` })
                default:
                    return Response.json({ code: 'no_such_statement' })
            }
        } catch (error) {
            return Response.json({ code: error.code ?? error.name, message: String(error.message) })
        }
    },
    { public: true }
)

routes.post(
    '/fetch',
    async (request) => {
        const body: { url: string } = await request.json()
        try {
            const answer = await fetch(body.url)
            return Response.json({ status: answer.status, text: await answer.text() })
        } catch (error) {
            const code = error.cause?.code ?? error.code ?? error.name
            return Response.json({ code, message: String(error.message) })
        }
    },
    { public: true }
)
