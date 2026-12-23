// An event filter of `ctx.auth.events` takes only a name of the audit log.
import { routes } from 'ferrobase:server'

routes.get('/events', async (_request, ctx) => Response.json(await ctx.auth.events({ event: 'note.opened' }))) // error here
