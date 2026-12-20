// The server code of the tests of the read-only mode (`tests/read_only.rs`, plan 9-1, Task 2). The test copies the example
// and adds an import of this file to its `server/index.ts`. The routes are public, so that the test calls them with no
// token: a write of a note, the same write in a `db.transaction`, a read of a note, and the enqueue of a job that writes a
// note. A refusal of a write is not caught: the route answers with the code of the refusal.
import { jobs, routes } from 'ferrobase:server'

type NoteBody = { id: string; owner: string }

routes.post(
    '/ro/note',
    async (request, ctx) => {
        const body: NoteBody = await request.json()
        await ctx.admin.db.create('notes/notes', { id: body.id, title: 'from a route', private: false, owner: body.owner })
        return Response.json({ ok: true })
    },
    { public: true }
)

routes.post(
    '/ro/transaction',
    async (request, ctx) => {
        const body: NoteBody = await request.json()
        await ctx.admin.db.transaction(async (tx) => {
            await tx.create('notes/notes', { id: body.id, title: 'from a transaction', private: false, owner: body.owner })
        })
        return Response.json({ ok: true })
    },
    { public: true }
)

routes.get(
    '/ro/note/:id',
    async (_request, ctx) => Response.json({ note: await ctx.admin.db.get('notes/notes', ctx.params.id ?? '') }),
    { public: true }
)

// The job writes the note `id` of `owner` with full authority.
jobs.define<NoteBody>('read-only-row', async ({ payload, db }) => {
    await db.create('notes/notes', { id: payload.id, title: 'from a job', private: false, owner: payload.owner })
})

// The same job with one attempt: a run that counts and fails makes it `failed`, so it writes its note only when a run that
// met the read-only mode does not count.
jobs.define<NoteBody>(
    'read-only-once',
    async ({ payload, db }) => {
        await db.create('notes/notes', { id: payload.id, title: 'from a job', private: false, owner: payload.owner })
    },
    { attempts: 1 }
)

// A job with one attempt that throws an error with the code `read_only` itself while the mode is off: the code alone
// must not make the run uncounted, so the job fails at its one attempt.
jobs.define<NoteBody>(
    'read-only-forged',
    async () => {
        const error = new Error('a forged refusal')
        error.name = 'FerrobaseError'
        Object.assign(error, { code: 'read_only' })
        throw error
    },
    { attempts: 1 }
)

routes.post(
    '/ro/job',
    async (request) => {
        const body: NoteBody & { once?: boolean; forged?: boolean } = await request.json()
        const name = body.forged ? 'read-only-forged' : body.once ? 'read-only-once' : 'read-only-row'
        const job = await jobs.enqueue(name, { id: body.id, owner: body.owner })
        return Response.json({ ok: true, job })
    },
    { public: true }
)
