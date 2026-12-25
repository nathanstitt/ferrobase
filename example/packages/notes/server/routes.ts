// The routes of the example (below `/api/notes`), the schedule of the digest, and the counter of shares.
import { cron, kv, reject, routes, tokens } from 'ferrobase:server'
import { eq } from '@ferrobase/client/filter'
import { fields } from './ferrobase-fields'

const note = fields['notes/notes']

const DAY_MS = 24 * 60 * 60 * 1000

// A private route: the count of the notes of the caller. `ctx.db` has the rules of the caller, and a note is the caller's
// when its owner is the caller.
routes.get('/notes/count', async (_request, ctx) => {
    const [mine] = await ctx.db.aggregate('notes/notes', {
        where: eq(note.owner, ctx.user.id),
        measures: [{ fn: 'count', as: 'notes' }],
    })
    return Response.json({ notes: mine?.values.notes ?? 0 })
})

// A public route, so that the example runs before the private routes have callers: it makes a link token for a note. A
// public route cannot tell who asks, so it shares a note that is not private only; an app that shares a private note
// makes this a private route and checks `ctx.user` against the owner.
routes.post(
    '/share',
    async (request, ctx) => {
        const body: unknown = await request.json().catch(() => null)
        const id = typeof body === 'object' && body !== null && 'note' in body ? body.note : null
        if (typeof id !== 'string') throw reject('note_required', 'Send {"note": "<id>"}')
        const shared = await ctx.admin.db.get('notes/notes', id)
        if (shared === null || shared.private) return Response.json({ error: { code: 'not_found', message: 'no such note' } }, { status: 404 })
        // A token is not revoked before its end, so the life of a share is one day.
        const token = await tokens.sign({ purpose: 'share', subject: shared.id, ttl: DAY_MS })
        // The count and its read are one transaction, so that two shares at once count two.
        const shares = await ctx.admin.db.transaction(async () => {
            const count = (await kv.get<number>('shares')) ?? 0
            await kv.set('shares', count + 1)
            return count + 1
        })
        return Response.json({ token, shares })
    },
    { public: true }
)

// A public route: the title of the note that a token names. A token that is not of this server, not for `share`, or past
// its end is a 401 (`invalid_token`, `token_expired`): the route does not catch it.
routes.get(
    '/shared/:token',
    async (_request, ctx) => {
        const { subject } = await tokens.verify(ctx.params.token ?? '', { purpose: 'share' })
        const shared = await ctx.admin.db.get('notes/notes', subject)
        // The token says that the note was shared, not that it still may be: a note that became private is not served.
        if (shared === null || shared.private) return Response.json({ error: { code: 'not_found', message: 'no such note' } }, { status: 404 })
        return Response.json({ title: shared.title })
    },
    { public: true }
)

// A private route: the list of origins that may frame the form page `/p/forms/<token>` (`'any'`, or a list of origins).
// The frame function of `index.ts` reads it. The server checks each origin of the list when it makes the header: one
// origin that is not valid gives `'none'`. The first caller to set a token owns it; another user is refused (403).
// In a real app the owner is a row of the form table and the server issues the token: the client never picks it.
routes.post('/embeds', async (request, ctx) => {
    const body: unknown = await request.json().catch(() => null)
    const token = typeof body === 'object' && body !== null && 'token' in body ? body.token : null
    const origins = typeof body === 'object' && body !== null && 'origins' in body ? body.origins : null
    const listed = Array.isArray(origins) && origins.every((origin) => typeof origin === 'string')
    if (typeof token !== 'string' || token === '' || (origins !== 'any' && !listed)) {
        throw reject('invalid_embed', 'Send {"token": "<text>", "origins": "any" | ["<origin>", …]}')
    }
    // `ifAbsent` claims the token in one write, so two first callers at once cannot both own it. The owner row never
    // changes after the claim, so the read after a failed claim is not a race.
    const claimed = await kv.set(`embed-owner:${token}`, ctx.user.id, { ifAbsent: true })
    if (!claimed && (await kv.get<string>(`embed-owner:${token}`)) !== ctx.user.id) {
        return Response.json({ error: { code: 'not_owner', message: 'another user owns this token' } }, { status: 403 })
    }
    await kv.set(`embed:${token}`, origins)
    return Response.json({ token })
})

// The time of the last digest run, in milliseconds, or null before the first run.
routes.get('/digest/last', async () => Response.json({ at: await kv.get<number>('digest:last') }), { public: true })

// 06:00 UTC each day. The job `note-digest` is in `index.ts`; its payload has no author for a run of the schedule.
cron.schedule('digest', '0 6 * * *', 'note-digest', { payload: { author: null } })
