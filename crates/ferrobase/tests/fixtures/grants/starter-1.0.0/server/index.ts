// The route of the tests of the end of package sessions: a demo start of the user `user`. It answers the session, or
// the code of the throw.
import { routes } from 'ferrobase:server'

routes.post('/start', async (request, ctx) => {
    const { user } = await request.json()
    try {
        return Response.json(await ctx.auth.sessions.start(user, { reason: 'the end test', demo: true }))
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message })
    }
}, { public: true })
