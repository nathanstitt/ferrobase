// The server code of the seed run tests: a note gets its stamp from `Date.now()`, and its `after` hook enqueues the job that
// writes a log row with a file. The route gives the titles as the caller reads them.
import { files, hooks, jobs, newId, routes } from 'ferrobase:server'

hooks.before('demo/notes', 'create', ({ record }) => {
    record.stamp = Date.now()
})

hooks.after('demo/notes', 'create', async ({ record }) => {
    await jobs.enqueue('log', { title: record.title })
})

jobs.define<{ title: string }>('log', async ({ payload, db }) => {
    const stored = await files.put(new TextEncoder().encode(payload.title), { name: 'title.txt', type: 'text/plain' })
    await db.create('demo/logs', {
        id: newId(),
        text: 'log:' + payload.title + ':' + Math.random().toFixed(6),
        file: stored.id,
    })
})

routes.get('/titles', async (_request, ctx) => {
    const notes = await ctx.db.find('demo/notes', { orderBy: [{ field: 'id', direction: 'asc', nulls: 'last' }] })
    return Response.json(notes.map((note) => note.title))
})
