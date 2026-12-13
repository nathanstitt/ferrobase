// The routes of the tests of the keys of tokens and codes (`tests/route_keys.rs`). Each route is public: no caller is needed.
import { codes, routes, tokens } from 'ferrobase:server'

routes.post('/sign', async () => Response.json({ token: await tokens.sign({ purpose: 'keys', subject: 'who', ttl: 60_000 }) }), {
    public: true,
})

// A token that does not verify is a 401 (`invalid_token`): the route does not catch it.
routes.get(
    '/verify/:token',
    async (_request, ctx) => Response.json({ subject: (await tokens.verify(ctx.params.token ?? '', { purpose: 'keys' })).subject }),
    { public: true }
)

routes.post('/issue', async () => Response.json(await codes.issue({ purpose: 'keys', subject: 'who', ttl: 60_000 })), { public: true })

// A code that does not redeem is an error answer (`invalid_code`).
routes.get(
    '/redeem/:id/:code',
    async (_request, ctx) => Response.json({ subject: await codes.redeem({ id: ctx.params.id ?? '', code: ctx.params.code ?? '', purpose: 'keys' }) }),
    { public: true }
)
