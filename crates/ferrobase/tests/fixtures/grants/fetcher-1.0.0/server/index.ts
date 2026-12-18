import { routes } from 'ferrobase:server'

routes.get('/sql', async (request, ctx) => {
    try {
        const rows = await ctx.admin.db.sql`SELECT 1 AS n`
        return Response.json({ n: rows[0].n })
    } catch (error) {
        return Response.json({ code: error.code })
    }
}, { public: true })

routes.get('/fetch', async (request) => {
    const port = new URL(request.url).searchParams.get('port')
    try {
        const answer = await fetch(`http://127.0.0.1:${port}/hello`)
        return Response.json({ status: answer.status })
    } catch (error) {
        return Response.json({ code: error.cause ? error.cause.code : error.code })
    }
}, { public: true })
