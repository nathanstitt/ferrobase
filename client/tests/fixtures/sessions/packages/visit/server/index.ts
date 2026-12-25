// The routes of tests/auth-package-session.test.ts. Each route answers the value as JSON; a throw is not caught, so the
// route answers its code.
import { codes, routes } from 'ferrobase:server'

// An email-proof code for the email of the body, mailed by the server: the answer is its id.
routes.post(
    '/issue',
    async (request) => {
        const { email } = await request.json()
        const mail = { subject: 'Your code', text: 'Code: {code}' }
        return Response.json(await codes.issue({ purpose: 'signin', subject: email, ttl: 600_000, digits: 8, proof: 'email', mail }))
    },
    { public: true }
)

// A redeem of the code, the user of the email (made when there is none), then a session of the user.
routes.post(
    '/start',
    async (request, ctx) => {
        const { id, code, email } = await request.json()
        await codes.redeem({ id, code, purpose: 'signin' })
        const { user } = await ctx.auth.users.ensure({ email, role: 'guest' })
        return Response.json(await ctx.auth.sessions.start(user.id, { reason: 'sign in by mail' }))
    },
    { public: true }
)

// A session of the demo user of the body, with no proof.
routes.post(
    '/demo',
    async (request, ctx) => {
        const { user } = await request.json()
        return Response.json(await ctx.auth.sessions.start(user, { reason: 'demo visit', demo: true }))
    },
    { public: true }
)
