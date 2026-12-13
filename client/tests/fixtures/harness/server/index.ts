// The server code of the tests of the harness (`ferrobase test-server`, `@ferrobase/client/testing`): the tests copy it over
// `server/index.ts` of the example app copy. Each route is public, and each result is a KV row that a public route reads, so
// that a test needs no access to the output of the server.
import { hooks, jobs, kv, routes } from 'ferrobase:server'

jobs.define<{ name: string }>('mark', async ({ payload }) => {
    await kv.set(`mark:${payload.name}`, 'done')
})

// A job that runs after the clock moved by 60 s.
routes.post(
    '/later/:name',
    async (_request, ctx) => {
        await jobs.enqueue('mark', { name: ctx.params.name }, { delay: 60_000 })
        return Response.json({ queued: true })
    },
    { public: true }
)

// The mark of a job or a hook: `null` when it has not run.
routes.get('/mark/:name', async (_request, ctx) => Response.json({ value: await kv.get(`mark:${ctx.params.name}`) }), { public: true })

// A write whose `after` hook sets a mark of the same name.
routes.post(
    '/write/:name',
    async (_request, ctx) => {
        await ctx.admin.db.create('kinds/words', { user: ctx.params.name, value: 'x' })
        return Response.json({ written: true })
    },
    { public: true }
)

// The hook waits for a timer first: a test that reads the mark with no wait for the hook sees `null`.
hooks.after('kinds/words', 'create', async ({ record }) => {
    await new Promise((resolve) => setTimeout(resolve, 300))
    await kv.set(`mark:${record.user}`, 'done')
})

routes.get('/ping', async () => Response.json({ pong: true }), { public: true })
