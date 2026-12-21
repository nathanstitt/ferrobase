// The server code of the tests of the log dispatch of each org (`tests/org_logs.rs`, plan 9-1, Task 4). The test copies
// the example and adds an import of this file to its `server/index.ts`. The routes are public, so that the test calls
// them with no token: the enqueue of a job that logs a `warn` line with a marker, and a route that logs one itself.
import { jobs, log, routes } from 'ferrobase:server'

type Marked = { marker: string }

// The job logs its marker at `warn` and does nothing else.
jobs.define<Marked>('org-logs-warn', async ({ payload }) => {
    log.warn('org-logs.job', payload.marker)
})

routes.post(
    '/org-logs/job',
    async (request) => {
        const body: Marked = await request.json()
        const job = await jobs.enqueue('org-logs-warn', { marker: body.marker })
        return Response.json({ ok: true, job })
    },
    { public: true }
)

// The route logs its marker at `warn` on the thread of server code that runs it.
routes.post(
    '/org-logs/warn',
    async (request) => {
        const body: Marked = await request.json()
        log.warn('org-logs.route', body.marker)
        return Response.json({ ok: true })
    },
    { public: true }
)
