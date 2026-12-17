import { routes } from 'ferrobase:server'

const run = async (ctx) => {
    try {
        const rows = await ctx.admin.db.sql`SELECT 1 AS n`
        return rows[0].n
    } catch (error) {
        return error.code
    }
}

// The call stays open while its fetch waits: a test revokes a grant meanwhile.
routes.get('/held', async (request, ctx) => {
    const port = new URL(request.url).searchParams.get('port')
    const first = await run(ctx)
    let status
    try {
        status = (await fetch(`http://127.0.0.1:${port}/hello`)).status
    } catch (error) {
        status = error.cause ? error.cause.code : error.code
    }
    const second = await run(ctx)
    return Response.json({ first, status, second })
}, { public: true })

routes.get('/sql', async (request, ctx) => Response.json({ n: await run(ctx) }), { public: true })
