// The server code of the tests of the harness (`ferrobase test-server`, `@ferrobase/client/testing`): the tests copy it over
// `server/index.ts` of the example app copy. Each route is public, and each result is a KV row that a public route reads, so
// that a test needs no access to the output of the server.
import { hooks, jobs, kv, mail, push, routes } from 'ferrobase:server'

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

// A job that throws at its first attempt, so it waits for its retry.
jobs.define<{ name: string }>('flaky', async ({ payload, job }) => {
    if (job.attempt === 1) throw new Error('the first attempt fails')
    await kv.set(`mark:${payload.name}`, 'done')
})

routes.post(
    '/flaky/:name',
    async (_request, ctx) => {
        await jobs.enqueue('flaky', { name: ctx.params.name }, { key: `flaky:${ctx.params.name}` })
        return Response.json({ queued: true })
    },
    { public: true }
)

// A job that enqueues itself again for ever.
jobs.define('again', async () => {
    await jobs.enqueue('again', {}, { delay: 1000 })
})

routes.post(
    '/again',
    async () => {
        await jobs.enqueue('again', {})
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

// The gate of the hook below: the test opens it, so that the hook runs for as long as the test wants and no time is in
// the proof.
routes.post(
    '/open/:name',
    async (_request, ctx) => {
        await kv.set(`mark:gate-${ctx.params.name}`, 'open')
        return Response.json({ opened: true })
    },
    { public: true }
)

// A write whose `after` hook throws at each attempt: `/_test/settled` counts its failed attempts and, at its last
// attempt, its failed run.
routes.post(
    '/write-failing/:name',
    async (_request, ctx) => {
        await ctx.admin.db.create('kinds/words', { user: ctx.params.name, value: 'fail' })
        return Response.json({ written: true })
    },
    { public: true }
)

// The hook says that it runs (`mark:started-<name>`), waits at its gate, then sets its mark. Each read of the gate is a
// request to the server, so the wait is a loop of requests with no timer. A record of `/write-failing` throws.
hooks.after('kinds/words', 'create', async ({ record }) => {
    if (record.value === 'fail') throw new Error('the after hook of a failing write throws')
    await kv.set(`mark:started-${record.user}`, 'yes')
    while ((await kv.get(`mark:gate-${record.user}`)) === null) {
        // The gate is closed.
    }
    await kv.set(`mark:${record.user}`, 'done')
})

// A private route: the caller, as the server knows it.
routes.get('/whoami', async (_request, ctx) => Response.json({ id: ctx.user.id, role: ctx.user.role }))

routes.get('/ping', async () => Response.json({ pong: true }), { public: true })

// A mail of server code to `to`. The send writes the capture before it answers, so `/_test/mail` has the mail when the
// route has answered.
routes.post(
    '/mail/:to',
    async (_request, ctx) => Response.json(await mail.send({ to: ctx.params.to, subject: 'Hello', text: `Hello ${ctx.params.to}` })),
    { public: true }
)

// A push to each device of the caller.
routes.post('/push', async (_request, ctx) => Response.json(await push.send({ users: [ctx.user.id], title: 'Hi' })))

// A `before` hook: a write of `/_test/record` runs it, so the note of a new card says that it ran.
// A card with the title `clock:<ms>` gets the time that the hook reads in its note instead.
hooks.before('kinds/cards', 'create', ({ record }) => {
    record.note = record.title.startsWith('clock:') ? String(Date.now()) : `before:${record.title}`
})

// The time of a guard: it refuses a card `clock:<ms>` when the time that it reads is more than an hour from <ms>.
hooks.guard('kinds/cards', 'create', ({ values }) => {
    if (!values.title.startsWith('clock:')) return
    const skew = Math.abs(new Date().getTime() - Number(values.title.slice('clock:'.length)))
    if (skew > 3_600_000) throw new Error(`the guard reads a time ${skew} ms away`)
})

// The client address of the request, as the server computes it (`fetchFrom` of the harness sets it through the trusted
// loopback proxy).
routes.get('/client', async (_request, ctx) => Response.json(ctx.client), { public: true })

// A private route: the caller and its client address.
routes.get('/client-me', async (_request, ctx) => Response.json({ id: ctx.user.id, client: ctx.client }))

// A form post with a limit of 5 for each client network in a window of 60 s.
routes.post(
    '/submit',
    async (_request, ctx) => {
        const hit = await ctx.limit({ key: `forms:${ctx.client.network}`, max: 5, windowMs: 60_000 })
        if (!hit.allowed) return Response.json(hit, { status: 429 })
        return Response.json(hit)
    },
    { public: true }
)

// The time that server code reads: in `test-server` it is the clock that `clock.advance` moves.
routes.get('/now', async () => Response.json({ now: Date.now(), date: new Date().getTime(), text: Date().length > 0 }), { public: true })

// A mail to three recipients (to with a name, cc, bcc) with a sender name, one attachment, an `Auto-Submitted` value and
// one app header, which `/_test/mail` and `server.mail()` read back.
routes.post(
    '/mail',
    async () =>
        Response.json(
            await mail.send({
                to: { address: 'ann@example.test', name: 'Ann' },
                cc: 'cat@example.test',
                bcc: ['bob@example.test'],
                fromName: 'Harness',
                subject: 'Hello',
                text: 'Hi',
                attachments: [{ name: 'a.txt', type: 'text/plain', bytes: new TextEncoder().encode('hi') }],
                autoSubmitted: 'auto-replied',
                header: { name: 'X-Harness-Loop', value: 'h.example' },
            })
        ),
    { public: true }
)
