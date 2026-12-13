// A public route may have no user: `ctx.user.id` with no check is an error there.
import { routes } from 'ferrobase:server'

routes.get(
    '/ping',
    (_request, ctx) => new Response(ctx.user.id), // error here
    { public: true }
)
