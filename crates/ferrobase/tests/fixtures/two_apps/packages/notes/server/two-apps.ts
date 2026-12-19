// The server code of the tests of two apps in one process (`tests/two_apps.rs`, plan 9-0, Task 4). The test copies the
// example and adds an import of this file to its `server/index.ts`. The routes are public, so that the test calls them
// with no token: a `kv` value that one route sets and another route reads, and the enqueue of a job that writes a row.
import { jobs, kv, routes } from 'ferrobase:server'

routes.post(
    '/two-apps/kv',
    async (request) => {
        const body: { value: string } = await request.json()
        await kv.set('two-apps:k', body.value)
        return Response.json({ ok: true })
    },
    { public: true }
)

routes.get('/two-apps/kv', async () => Response.json({ value: (await kv.get<string>('two-apps:k')) ?? null }), { public: true })

// The job writes the note `id` of `owner` with full authority.
jobs.define<{ id: string; owner: string }>('two-apps-row', async ({ payload, db }) => {
    await db.create('notes/notes', { id: payload.id, title: 'from a job', private: false, owner: payload.owner })
})

// Enqueues the job, and answers with the id of the job; with `delay`, the job waits that time in the job table of the app.
routes.post(
    '/two-apps/job',
    async (request) => {
        const body: { id: string; owner: string; delay?: number } = await request.json()
        const options = body.delay === undefined ? {} : { delay: body.delay, key: body.id }
        const job = await jobs.enqueue('two-apps-row', { id: body.id, owner: body.owner }, options)
        return Response.json({ ok: true, job })
    },
    { public: true }
)
