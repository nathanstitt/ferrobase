// The route of the test of a start in flight across a revoke: the call waits on a fetch that the test holds, then
// starts a demo session of the user `user`. It answers the session, or the code of the throw.
import { routes } from 'ferrobase:server'

routes.post('/start-held', async (request, ctx) => {
    const port = new URL(request.url).searchParams.get('port')
    const { user } = await request.json()
    await fetch(`http://127.0.0.1:${port}/hello`)
    try {
        return Response.json(await ctx.auth.sessions.start(user, { reason: 'the held start' }))
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message })
    }
}, { public: true })
