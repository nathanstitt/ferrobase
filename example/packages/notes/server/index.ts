import { hooks, jobs, kv, log, pages, reject, routes } from 'ferrobase:server'
import { and, eq } from '@ferrobase/client/filter'
// The package imports its own file by its own npm name, as `drive` imports it (spec 14.4.2).
import { normalizeEmoji } from '@ferrobase-example/notes/lib/emoji/normalize'
import { fields } from './ferrobase-fields'
import './routes'
import './hello-listener'

const author = fields['notes/authors']
const note = fields['notes/notes']

// A guard: a note's author must be the author row of the caller, when a note is created and when an update sets its
// author.
hooks.guard('notes/notes', 'create', async ({ user, values, db }) => {
    if (values.author == null) return
    const mine = await db.find('notes/authors', { where: and(eq(author.id, values.author), eq(author.user, user.id)) })
    if (mine.length === 0) throw reject('not_your_author', 'Choose your own author name', { field: 'author' })
})

hooks.guard('notes/notes', 'update', async ({ user, values, db }) => {
    if (values.author == null) return
    const mine = await db.find('notes/authors', { where: and(eq(author.id, values.author), eq(author.user, user.id)) })
    if (mine.length === 0) throw reject('not_your_author', 'Choose your own author name', { field: 'author' })
})

hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
})

// The count of an author's notes, kept in the same transaction as the notes. The find is bounded by the limit of one
// `db.find` (10,000 records): an author with more notes than that makes the write fail with `too_many_rows`.
hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    const authors = new Set<string>()
    for (const change of changes) {
        if (change.record?.author) authors.add(change.record.author)
        if (change.old?.author) authors.add(change.old.author)
    }
    for (const id of authors) {
        // The author row can be gone in this transaction: its delete sets the author of its notes to null.
        if ((await db.get('notes/authors', id)) === null) continue
        const notes = await db.find('notes/notes', { where: eq(note.author, id) })
        await db.update('notes/authors', id, { note_count: notes.length })
    }
})

hooks.after('notes/notes', 'create', ({ record, seq }) => {
    log.info('notes.created', 'a note was created', { id: record.id, seq })
})

// The digest of an author (enqueued when an author is made), and the daily run of the schedule in `routes.ts` (no author).
// Both set the time of the run; a route reads it (`GET /digest/last`).
jobs.define<{ author: string | null }>('note-digest', async ({ payload, db }) => {
    if (payload.author !== null) {
        const notes = await db.find('notes/notes', { where: eq(note.author, payload.author) })
        log.info('notes.digest', 'the digest of an author', { author: payload.author, notes: notes.length })
    }
    await kv.set('digest:last', Date.now())
})

// The origins that may frame the form page of a token: the list that `POST /embeds` (`routes.ts`) stored, else none.
pages.frameAncestors('/p/forms/:token', async ({ params }) => (await kv.get<'any' | string[]>(`embed:${params.token}`)) ?? 'none')

// A public route that reads no data: `{"value": "❤"}` gives `{"emoji": "❤️"}`, the canonical form, and text that is not
// an emoji of the table gives `{"emoji": null}`.
routes.post(
    '/emoji',
    async (request) => {
        const body: unknown = await request.json().catch(() => null)
        const value = typeof body === 'object' && body !== null && 'value' in body ? body.value : null
        return Response.json({ emoji: typeof value === 'string' ? normalizeEmoji(value) : null })
    },
    { public: true }
)

hooks.before('notes/authors', 'create', async ({ record }) => {
    await jobs.enqueue('note-digest', { author: record.id }, { key: `digest:${record.id}`, delay: 1000 })
})
