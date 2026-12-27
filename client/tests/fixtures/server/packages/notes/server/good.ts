// Each call form of spec sections 6.3, 6.4, 6.6 and 6.10, and each context type. tsc must find no error here.
import { and, eq, gt, gte, inList, isNull, lt, lte, ne, not, or } from '@ferrobase/client/filter'
import {
    type AfterCreateContext,
    type AfterDeleteContext,
    type AfterUpdateContext,
    type AuditDecl,
    type AuditPage,
    type AuditQuery,
    type AuditRow,
    type BatchOperation,
    type BeforeCommitContext,
    type BeforeCreateContext,
    type BeforeDeleteContext,
    type BeforeUpdateContext,
    type Change,
    type ConvertWarning,
    type DataStep,
    type Db,
    type FerrobaseError,
    type Fragment,
    type GuardCreateContext,
    type GuardDeleteContext,
    type GuardUpdateContext,
    type HookAuthority,
    type JobContext,
    type New,
    type OrderBy,
    type QueryPlanRow,
    type Read,
    type ReadDb,
    type Rec,
    type RegistryFunction,
    type SqlValue,
    type Tx,
    type User,
    type UserDb,
    type UserReadDb,
    type Where,
    authorize,
    build,
    can,
    channels,
    convert,
    cron,
    db,
    hooks,
    jobs,
    kv,
    type ListenerContext,
    type ListenerResult,
    type NextFrame,
    type DeleteAnswer,
    type OffboardContext,
    type MailAddress,
    type MailErrorCode,
    type MailLimits,
    type MailSent,
    auth,
    listeners,
    log,
    mail,
    registries,
    routes,
    rpc,
    newId,
    type PushSent,
    push,
    reject,
} from 'ferrobase:server'
import type { RpcMap } from '@ferrobase/client/rpc'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']
const author = fields['notes/authors']

// The build identity: the commit of the app and the version of a package of the build.
const appCommit: string | null = build.app.commit
const notesVersion: string | undefined = build.packages['notes']?.version
log.info('notes.build', 'the build', { appCommit, notesVersion })

// The records of each address.
const stored: Rec<'notes/notes'> = {
    id: 'n1',
    _version: 1,
    title: 'Milk',
    private: false,
    state: 'draft',
    count: 0,
    due: null,
    owner: 'u1',
    author: null,
    meta: null,
}
const draft: New<'notes/notes'> = { title: 'Milk', private: false, owner: 'u1' }
// `role` is a private field of `users` (1c): `Rec<'users'>` has it as optional, and this record has it, so it is a `User`.
// `deleted` has no field rule (1c, section 6a), so `Rec<'users'>` has it as required. The demo marker `demo_package` is
// private, as `role`: optional, and null when the user is no demo user.
const person = { id: 'u1', _version: 1, name: 'Ann', role: 'member', deleted: false, demo_package: null } satisfies Rec<'users'>
const order: OrderBy<'notes/notes'> = [{ field: 'title', direction: 'asc' }, { field: 'id', direction: 'desc', nulls: 'last' }]
const values: SqlValue[] = [null, true, 1, 'a', ['a', 'b'], { a: 1 }]

export async function sectionSix(user: User, id: string, authorId: string, authorIds: string[], last: string, maybe: string | null): Promise<void> {
    // 6.3
    const one: Rec<'notes/notes'> | null = await db.get('notes/notes', id)
    const notes: Rec<'notes/notes'>[] = await db.find('notes/notes', {
        where: and(eq(note.owner, user.id), eq(note.private, false)),
        orderBy: [{ field: 'title', direction: 'asc' }],
        limit: 50,
    })
    const made: Rec<'notes/notes'> = await db.create('notes/notes', { title: 'Milk', private: false, owner: user.id })
    const next: Rec<'notes/notes'> = await db.update('notes/notes', id, { title: 'Bread' })
    // With `record: false` a create or an update reads and gives no record.
    const unread: void = await db.update('notes/notes', id, { title: 'Bread' }, { record: false })
    const unmade: void = await db.create('notes/notes', { title: 'Milk', private: false, owner: user.id }, { record: false })
    const kept: Rec<'notes/notes'> = await db.update('notes/notes', id, { title: 'Bread' }, { record: true })
    const either: Rec<'notes/notes'> | undefined = await db.create('notes/notes', { title: 'Milk', private: false, owner: user.id }, { record: next.private })
    // A committed write whose record does not fit throws `written_not_sent` with the seq of the commit.
    const notSent: number | undefined = await db.update('notes/notes', id, { title: 'Bread' }).then(
        () => undefined,
        (error: FerrobaseError) => (error.code === 'written_not_sent' ? error.seq : undefined)
    )
    await db.delete('notes/notes', id)
    await db.batch([
        { create: 'notes/notes', record: { title: 'A', private: false, owner: user.id } },
        { update: 'notes/notes', id, set: { private: true } },
        { delete: 'notes/authors', id: authorId },
    ])
    const page = await db.find('notes/notes', { where: gt(note.id, last), orderBy: [{ field: 'id', direction: 'asc' }], limit: 100 })
    // `fields`: the record has `id`, `_version` and the named fields only. `id` and `_version` can be named.
    const titles = await db.find('notes/notes', { fields: ['title'], where: eq(note.private, false), orderBy: [{ field: 'count', direction: 'desc' }] })
    const title: string = titles[0]!.title
    const version: number = titles[0]!._version
    const bare = await db.get('notes/notes', id, { fields: [] })
    const bareId: string | undefined = bare?.id
    const named = await db.get('notes/notes', id, { fields: ['id', '_version', 'count'] })
    const counted: number | undefined = named?.count
    const linked = await db.find('notes/notes', { fields: ['title'], expand: ['owner', { path: 'author', fields: ['name'] }] })
    const linkedExpand: Record<string, unknown> | undefined = linked[0]?.expand
    const small: Rec<'notes/notes'>[] = await db.find('notes/notes', { maxBytes: 1_000_000 })
    // `maxBytes` with `fields`: the bound counts only the selected columns. `maxBytes: undefined` with `expand` is allowed.
    const smallTitles = await db.find('notes/notes', { fields: ['title'], maxBytes: 4 << 20, limit: 100 })
    const smallTitle: string | undefined = smallTitles[0]?.title
    const unbounded = await db.find('notes/notes', { expand: ['author'], maxBytes: undefined })
    // A list typed as an array of names (not a tuple): each named field is optional, `id` and `_version` are not.
    const narrow: ('title' | 'count')[] = ['title']
    const loose = await db.find('notes/notes', { fields: narrow })
    const looseCount: number | undefined = loose[0]!.count
    const looseId: string = loose[0]!.id
    const looseVersion: number = loose[0]!._version

    // 6.4
    const number: number = await db.transaction(async (tx) => {
        const [row] = await tx.sql<{ next: number }>`
            UPDATE notes_notes SET count = count + 1 WHERE id = ${id} RETURNING count - 1 AS next`
        await tx.update('notes/notes', id, { count: row?.next ?? 0 })
        await tx.as(user).update('notes/notes', id, { title: 'Tea' })
        return row?.next ?? 0
    })

    // 6.5
    const totals = await db.sql<{ owner: string; total: number }>`
        SELECT owner, count(*) AS total FROM notes_notes WHERE id IN (SELECT value FROM json_each(${[id, last]})) GROUP BY owner`

    // 6.6
    const visible = await db.as(user).find('notes/notes', { where: eq(note.private, false) })
    await db.as(user).update('notes/notes', id, { title: 'Jam' })
    const expanded = await db.as(user).find('notes/notes', { expand: ['author', 'comments_via_note.author'], limit: 5 })
    const related: Record<string, unknown> | undefined = expanded[0]?.expand
    const groups = await db.as(user).aggregate('notes/notes', {
        where: eq(note.private, false),
        groupBy: ['owner'],
        measures: [{ fn: 'count', as: 'n' }, { fn: 'sum', field: 'count', as: 'total' }],
    })
    const everyone = await db.aggregate('notes/notes', { measures: [{ fn: 'max', field: 'due', as: 'last' }] })
    const firstValue: string | number | boolean | null = groups[0]?.values.n ?? null
    const firstGroup: readonly (string | number | boolean | null)[] = everyone[0]?.group ?? []
    const showDelete: boolean = await can(user, 'delete', 'notes/notes', stored)
    const showRead: boolean = await can(user, 'read', 'notes/notes', stored)
    const mayCreate: boolean = await can(user, 'create', 'notes/notes', draft)
    const mayUpdate: boolean = await can(user, 'update', 'notes/notes', stored, { title: 'Tea' })
    await authorize(user, 'update', 'notes/notes', stored)
    await authorize(user, 'update', 'notes/notes', stored, { private: true })
    await authorize(person, 'read', 'users', person)

    // 6.7, 6.8
    const fresh: string = newId()
    const jobId: string = await jobs.enqueue('send-notice', { noteId: id }, { delay: 60_000, key: `notice:${id}` })
    const seen: boolean = await kv.set(`seen:${id}`, { at: 1 }, { ttl: 60_000, ifAbsent: true })
    const count: { at: number } | null = await kv.get<{ at: number }>(`seen:${id}`)
    const gone: boolean = await kv.delete(`seen:${id}`)
    const listed: { key: string; value: number }[] = await kv.list<number>({ prefix: 'seen:', after: 'seen:a', limit: 10 })
    await kv.list()
    log.info('notes.kv', 'kv', { seen, gone, listed: listed.length, count: count !== null })
    log.warn('notes.notice', 'the note has no owner', { noteId: id })
    log.debug('notes.notice', 'a step')
    log.info('notes.notice', 'a step')
    log.error('notes.notice', 'a step', 1)

    // 6.10
    await db.find('notes/notes', { where: eq(note.owner, user.id) })
    await db.find('notes/notes', { where: and(eq(note.private, false), inList(note.author, authorIds)) })
    await db.find('notes/notes', { where: or(isNull(note.author), ne(note.author, authorId)) })
    await db.find('notes/notes', { where: { owner: { _eq: user.id } } })
    await db.find('notes/notes', { where: { _or: [{ author: { _is_null: true } }, { count: { _gt: 2 } }] } })
    await db.find('notes/notes', { where: not(isNull(note.author)) })
    await db.find('notes/notes', { where: and(lt(note.count, 5), lte(note.due, 10), gte(note.title, 'a'), eq(note.state, 'done')) })
    await db.find('notes/notes', { where: eq(note.title, note.title) })
    await db.find('notes/notes', { where: maybe === null ? isNull(note.author) : eq(note.author, maybe) })
    await db.find('notes/authors', { where: eq(author.user, user.id) })
    await db.find('users', { where: eq(fields.users.role, 'admin') })
    // An extra field of `users` from the app's `users.ts` (ruling 15 of plan app-user-fields).
    const someone: Rec<'users'> | null = await db.get('users', id)
    const nickname: string | null | undefined = someone?.nickname
    await db.find('users', { where: eq(fields.users.nickname, 'Ann') })

    const where: Where<'notes/notes'> = eq(note.owner, user.id)
    const operations: BatchOperation[] = [{ delete: 'notes/notes', id }]
    // 6.5a: a read with SQL as a user, in a job (the module's `db.as(user)`).
    const viewer: UserReadDb = db.as(user)
    const report = await viewer.read(
        async (read: Read) => {
            const n = read.alias('n')
            const title = read.field('notes/notes', 'title')
            const meta = read.field('notes/notes', 'meta')
            const idColumn = read.field('notes/notes', 'id')
            const q: Fragment = read.sql`
                SELECT ${n}.${idColumn} AS id, ${n}.${title} AS title, ${n}.${meta} AS meta FROM ${read.table('notes/notes')} AS ${n}
                WHERE ${n}.owner = ${user.id} AND ${n}.private = ${false} ORDER BY natural(${n}.${title})`
            const plan: QueryPlanRow[] = await read.explain(q)
            const rows: { title: string }[] = await read.all<{ title: string }>(q, { timeoutMs: 5000 })
            const plain: Record<string, unknown>[] = await read.all(read.sql`SELECT 1 AS one`, { signal: AbortSignal.timeout(1000) })
            let streamed = 0
            for await (const batch of read.stream<{ title: string }>(q, { batch: 500, timeoutMs: 30_000, signal: null })) {
                streamed += batch.length
            }
            for await (const batch of read.stream`SELECT ${n}.${read.field('users', 'name')} FROM ${read.table('users')} AS ${n}`) {
                streamed += batch.length
            }
            const list: Fragment = read.join([title, meta, read.sql`${n}.owner`], ', ')
            const either: Fragment = read.join([read.sql`1`, read.sql`2`], read.sql` OR `)
            const seen: string[] = read.collections()
            return { plan: plan.map((row) => `${row.id} ${row.parent} ${row.detail}`), rows, plain, streamed, list, either, seen }
        },
        { holdMs: 60_000 }
    )
    log.info('notes.counts', 'done', { related, firstValue, firstGroup, one, notes, made, next, page, number, totals, visible, showDelete, showRead, mayCreate, mayUpdate, fresh, jobId, where, operations, values, order, nickname, report })
}

// 6.1 and section 9: one context type for each kind and operation.
hooks.guard('notes/notes', 'create', ({ user, authority, values, db }: GuardCreateContext<'notes/notes'>) => {
    const read: ReadDb = db
    const ofUser: 'user' = authority
    if (values.owner !== user.id) {
        throw reject('forged_owner', 'The owner must be the sender', { field: 'owner' })
    }
    log.debug('notes.guard', 'checked', { read, ofUser })
})
hooks.guard('notes/notes', 'update', async ({ values, old, db }: GuardUpdateContext<'notes/notes'>) => {
    const title: string | undefined = values.title
    const before: Rec<'notes/notes'> | null = old
    await db.get('notes/notes', before?.id ?? '')
    log.debug('notes.guard', 'checked', { title })
})
hooks.guard('notes/notes', 'delete', ({ old }: GuardDeleteContext<'notes/notes'>) => {
    if (old === null) {
        throw reject('missing', 'The note does not exist')
    }
})
hooks.before('notes/notes', 'create', async ({ record, db }: BeforeCreateContext<'notes/notes'>) => {
    const [row] = await db.sql<{ n: number }>`SELECT count(*) AS n FROM notes_notes WHERE owner = ${record.owner}`
    record.count = row?.n ?? 0
})
hooks.before('notes/notes', 'update', ({ record, old, user, authority }: BeforeUpdateContext<'notes/notes'>) => {
    const how: HookAuthority = authority
    record.title = `${old.title} (${user?.id ?? 'server'}, ${how === 'full' ? 'full' : 'rules'})`
})
hooks.before('notes/authors', 'delete', async ({ record, db }: BeforeDeleteContext<'notes/authors'>) => {
    const notes = await db.find('notes/notes', { where: eq(note.author, record.id), limit: 2 })
    if (notes.length > 0) {
        throw reject('in_use', 'The author has notes')
    }
})
hooks.beforeCommit('notes/notes', async ({ changes, db }: BeforeCommitContext<'notes/notes'>) => {
    const each: Change<'notes/notes'>[] = changes
    for (const change of each) {
        const owner = (change.record ?? change.old)?.owner
        if (change.operation === 'delete' && owner !== undefined) {
            await db.update('notes/notes', change.id, { title: owner })
        }
    }
})
hooks.after('notes/notes', 'create', async ({ record, seq, run, db }: AfterCreateContext<'notes/notes'>) => {
    const full: Db = db
    await full.transaction(async (tx: Tx) => tx.get('notes/notes', record.id))
    const key: string = run.id
    const attempt: number = run.attempt
    const committedAt: number = run.committedAt
    log.info('notes.after', 'made', { seq, key, attempt, committedAt })
})
hooks.after('notes/notes', 'update', ({ record, old, origin, run }: AfterUpdateContext<'notes/notes'>) => {
    // A user delete reassigns rows: no message for each of them.
    if (origin === 'offboard') return
    log.info('notes.after', 'changed', { from: old.title, to: record.title, run: run.id })
})
// Only an `after` hook sees `offboard`, the commit of a user delete: a guard, a `before` and a `beforeCommit` hook never do.
export const afterOrigin: AfterCreateContext<'notes/notes'>['origin'] = 'offboard'
// @ts-expect-error a guard never sees `offboard`
export const guardOrigin: GuardCreateContext<'notes/notes'>['origin'] = 'offboard'
// @ts-expect-error a `before` hook never sees `offboard`
export const beforeOrigin: BeforeUpdateContext<'notes/notes'>['origin'] = 'offboard'
// @ts-expect-error a user delete runs no `beforeCommit` hook
export const commitOrigin: BeforeCommitContext<'notes/notes'>['origin'] = 'offboard'
hooks.after('notes/notes', 'delete', ({ record, user, authority, run }: AfterDeleteContext<'notes/notes'>) => {
    log.info('notes.after', 'attempt', { attempt: run.attempt })
    const caller: UserDb | null = user === null ? null : db.as(user)
    log.info('notes.after', 'deleted', { id: record.id, caller: caller !== null, full: authority === 'full' })
})
jobs.define('send-notice', async ({ payload, job, db }: JobContext<{ noteId: string }>) => {
    await db.get('notes/notes', payload.noteId)
    log.info('notes.job', 'ran', { attempt: job.attempt, name: job.name, id: job.id })
})
jobs.define<{ step: number }>('import-step', async ({ payload }) => {
    await jobs.enqueue('import-step', { step: payload.step + 1 })
}, { attempts: 3 })
cron.schedule('nightly-import', '0 3 * * *', 'import-step', { payload: { step: 1 } })
cron.schedule('weekday-notice', '*/15 9-17 * * mon-fri', 'send-notice')

// Routes: a route with no `public` option has a user; a public one may have none.
routes.get('/notes/:id', async (request, ctx) => {
    const note = await ctx.db.get('notes/notes', ctx.params.id ?? '')
    log.info('notes.route', 'read', { user: ctx.user.id, url: request.url, route: ctx.route })
    return Response.json(note)
})
routes.post(
    '/notes',
    async (request, { user, admin }) => {
        await admin.db.create('notes/notes', { title: user.id, ...((await request.json()) as { owner: string }) } as New<'notes/notes'>)
        return new Response(null, { status: 201 })
    },
    { stream: true }
)
// A read with SQL as the caller (`ctx.db.read`), and as another user with full authority's `as` (`ctx.admin.db.as(user).read`).
routes.get('/notes/report', async (_request, ctx) => {
    const mine = await ctx.db.read(async (read) => read.all<{ n: number }>(read.sql`SELECT count(*) AS n FROM ${read.table('notes/notes')}`))
    const theirs = await ctx.admin.db.as(ctx.user).read(async (read) => read.all(read.sql`SELECT ${read.field('users', 'name')} FROM ${read.table('users')}`))
    return Response.json({ mine: mine[0]?.n ?? 0, theirs: theirs.length })
})
routes.get('/ping', (_request, ctx) => new Response(ctx.user === null ? 'anonymous' : ctx.user.id), { public: true })
routes.delete('/notes/:id/old', () => new Response(null, { status: 204 }), { public: false })
routes.put('/files/*path', () => new Response('ok'))
routes.patch('/flag', (_request, ctx) => new Response(ctx.user?.id ?? ''), { public: Math.random() > 0.5 })
// The audit log of the caller's view, in a route and in a function of `rpc.define`.
routes.get('/events', async (_request, ctx) => {
    const page = await ctx.auth.events({ user: ctx.user.id, event: 'sign_in', since: 1, until: 2, before: 3, limit: 10 })
    const next: number | null = page.next
    return Response.json({ kinds: page.events.map((row) => row.event), next })
})
const lastEvent = rpc.define('notes.lastEvent', async (_args: null, ctx) => (await ctx.auth.events({ limit: 1 })).events[0]?.event ?? null)
// The record audit log: on the module's `db`, `db.as(user)`, `ctx.db` of a route and `ctx.admin.db`, page by page.
routes.get('/audit', async (_request, ctx) => {
    const query: AuditQuery = { actor: ctx.user.id, collections: ['notes/notes'], ops: ['create', 'event'], kinds: ['note.opened'], limit: 10 }
    const mine: AuditPage = await ctx.db.auditLog(query)
    const all = await ctx.admin.db.auditLog({ from: 1, to: 2, before: mine.next })
    const first: AuditRow | undefined = all.rows[0]
    const seq: number | undefined = first?._seq
    const collection: string | null | undefined = first?.collection
    return Response.json({ seq, collection, ops: (await db.as(ctx.user).auditLog()).rows.map((row) => row.op), none: await db.auditLog() })
})
export const lastEventName: 'notes.lastEvent' = lastEvent.name

// Functions that a client calls by name: the arguments and the result are typed, and a map of the functions has them by name.
const addNote = rpc.define('notes.addNote', async (args: { title: string }, ctx) => {
    const made: Rec<'notes/notes'> = await ctx.db.create('notes/notes', { title: args.title, private: false, owner: ctx.user.id })
    const total: number = (await ctx.admin.db.find('notes/notes', {})).length
    return { id: made.id, total, call: ctx.call.id }
})
const countNotes = rpc.define('notes.countNotes', async (_args: null, ctx) => (await ctx.db.find('notes/notes', {})).length, { scope: 'read' })
const noResult = rpc.define('notes.noResult', () => undefined)
// A function and a function rule of a channel read with SQL as the caller.
rpc.define(
    'notes.titles',
    async (_args: null, ctx) => ctx.db.read(async (read) => read.all<{ title: string }>(read.sql`SELECT title FROM ${read.table('notes/notes')}`)),
    { scope: 'read' }
)
// The transaction of `ctx.db` acts for the caller: `tx` is a `UserDb`.
rpc.define('notes.rename', async (args: { id: string; title: string }, ctx) =>
    ctx.db.transaction(async (tx: UserDb) => {
        const renamed: Rec<'notes/notes'> = await tx.update('notes/notes', args.id, { title: args.title })
        return renamed.title
    })
)
channels.define('notes.board', {
    subscribe: async (ctx) => {
        const rows = await ctx.db.read(async (read) => read.all<{ n: number }>(read.sql`SELECT count(*) AS n FROM ${read.table('notes/notes')} WHERE id = ${ctx.key}`))
        return (rows[0]?.n ?? 0) > 0
    },
})
export type NoteRpc = RpcMap<{ addNote: typeof addNote; countNotes: typeof countNotes }>
export const rpcShape: NoteRpc = {
    'notes.addNote': { args: { title: 'a' }, result: { id: 'x', total: 1, call: 'c' } },
    'notes.countNotes': { args: null, result: 1 },
}
export const rpcName: 'notes.addNote' = addNote.name
export const noName: 'notes.noResult' = noResult.name

// Channels with each rule kind: a row rule, a text rule and function rules, which read the user, the key and `ctx.db`.
channels.define('notes.cursors', {
    subscribe: { row: 'notes/notes', can: 'read' },
    publish: { row: 'notes/notes', can: 'update' },
    maxBytes: 2048,
    publishPerSecond: 20,
})
channels.define('notes.news', { subscribe: 'signedIn' })
channels.define('notes.room', {
    subscribe: async (ctx) => ctx.key !== null && (await ctx.db.get('notes/notes', ctx.key)) !== null,
    publish: (ctx) => ctx.user.role === 'admin',
})
export async function announce(): Promise<void> {
    await channels.publish('notes.news', { kind: 'reset' })
}

// File conversion: bytes in, bytes, a model or a text out, each with the warnings of the converter.
routes.post('/convert', async (request) => {
    const docx = new Uint8Array(await request.arrayBuffer())
    const pdf: Uint8Array = (await convert.file(docx, { from: 'docx', to: 'pdf' })).bytes
    const { model, warnings } = await convert.read(docx, { format: 'docx' })
    const kept: ConvertWarning[] = warnings
    const written: Uint8Array = (await convert.write(model, { format: 'docx', source: docx })).bytes
    const sheet = await convert.write({ sheets: [] }, { format: 'xlsx' })
    const text: string = (await convert.text(docx, { format: 'docx' })).text
    const notes = kept.map((warning) => `${warning.target}: ${warning.message}`)
    // With `store`, the answer is the stored file, not its bytes.
    const stored = await convert.file(docx, { from: 'docx', to: 'pdf', store: { name: 'out.pdf' } })
    const storedId: string = stored.file.id
    const unnamed: number = (await convert.file(docx, { from: 'docx', to: 'pdf', store: {} })).file.size
    return Response.json({ pdf: pdf.length, notes, written: written.length, sheet: sheet.bytes.length, text, storedId, unnamed })
})

// A data step of a migration: `sql` only, with the package and the migration.
export const step = {
    async up({ sql, log: stepLog, newId, package: name, migration }) {
        const rows = await sql<{ id: string }>`SELECT id FROM notes_notes WHERE title = ${name}`
        for (const row of rows) await sql`UPDATE notes_notes SET title = ${newId()} WHERE id = ${row.id}`
        stepLog.info('notes.step', 'ran', { migration, count: rows.length })
    },
    async down({ sql }) {
        await sql`DELETE FROM notes_notes`
    },
} satisfies DataStep

// A Rust package of the server declares its registries by interface merging; the app gives entries at load.
declare module 'ferrobase:server' {
    interface Registries {
        'demo.labels': readonly string[]
        'demo.greet': RegistryFunction<{ readonly name: string }, { readonly greeting: string }>
    }
}
registries.provide('demo.labels', ['a', 'b'])
// The core registry of the audit log: with no parent, and with a parent.
const audited: AuditDecl = { collection: 'notes', fields: ['title', 'state'] }
registries.provide('ferrobase.audit', audited)
registries.provide('ferrobase.audit', { collection: 'authors', fields: ['name'], parent: 'user' })
registries.provide('demo.greet', async (input, ctx) => {
    const others = ctx.as === null ? 0 : (await ctx.as.find('notes/notes')).length
    await ctx.as?.read(async (read) => read.explain(read.sql`SELECT id FROM ${read.table('notes/notes')}`))
    return { greeting: `hello ${input.name} from entry ${ctx.entry} of ${ctx.registry}, ${others} notes` }
})

// A listener (spec 7): the state has the type of `define`, each form of `next`, and a context of each member.
const frames: NextFrame[] = ['line', { bytes: 4 }, { until: '.' }]
listeners.define<{ greeted: boolean; count: number }>('notes.hello', {
    port: 7000,
    maxLine: 1024,
    maxFrame: 4096,
    idleMs: 60_000,
    closeReply: 'BYE\r\n',
    async onConnect(ctx) {
        await ctx.write('HELLO\r\n')
        return { state: { greeted: true, count: 0 } }
    },
    async onFrame(frame, ctx): Promise<ListenerResult<{ greeted: boolean; count: number }>> {
        const line = new TextDecoder().decode(frame)
        const count = (ctx.state?.count ?? 0) + frame.byteLength
        if (line.startsWith('AUTH ')) {
            const user = await ctx.authenticate(line.slice(5))
            await ctx.write(`OK ${user.id} ${ctx.listener} ${ctx.connection} ${ctx.peer.address} ${ctx.tls?.serverName ?? ''}\r\n`)
            const mine = ctx.user === null ? [] : await ctx.db.find('notes/notes')
            const all = await ctx.admin.db.find('notes/notes')
            // `ctx.db` of the call of the authenticate has no user yet: `read` works from the next call on.
            const ids = ctx.user === null ? [] : await ctx.db.read(async (read) => read.all(read.sql`SELECT id FROM ${read.table('notes/notes')}`), { holdMs: 1000 })
            log.debug('notes.listener', 'read', { ids: ids.length })
            return { state: { greeted: true, count: count + mine.length + all.length }, next: frames[count % 3] }
        }
        if (line === 'QUIT') {
            await ctx.write(new Uint8Array([66, 89, 69]))
            return { close: true }
        }
        return { next: { bytes: 8 } }
    },
})
listeners.define('notes.plain', { port: 7001, onFrame: (_frame: Uint8Array, _ctx: ListenerContext<unknown>) => undefined })

// The offboard hooks of a user delete: the context, `ctx.db` as a `Tx`, nothing or counts as the result.
hooks.offboard(async (ctx: OffboardContext) => {
    const heir: string | null = ctx.to === null ? null : ctx.to.id
    const actor: string | null = ctx.actor === null ? null : `${ctx.actor.id} ${ctx.actor.session.kind}`
    const email: string | null = ctx.user.email
    const tx: Tx = ctx.db
    await tx.create('notes/notes', { ...draft, title: `${ctx.user.name} ${heir} ${actor} ${email} ${ctx.dryRun} ${ctx.self}` })
    return { moved: Object.keys(ctx.options).length }
})
hooks.offboard.before(() => undefined)

// A user delete of server code, as the user of the route call.
routes.post('/leave', async () => {
    const left: DeleteAnswer = await auth.removeSelf({ options: { why: 'done' } })
    const removed = await auth.admin.remove('u2', { transferTo: 'u1', dryRun: true })
    return Response.json({ left: left.dryRun, moved: removed.reassigned['notes/notes.owner'] ?? 0, counts: removed.packages })
})

// A push with a tag: a later push with the same tag replaces the shown one.
routes.post('/ping', async () => {
    const sent: PushSent = await push.send({ users: ['u1'], title: 'New note', collapseKey: 'notes', tag: 'note-1' })
    return Response.json({ sent: sent.sent, failed: sent.failed, disabled: sent.disabled })
})

// `mail.send` with each address form, each `autoSubmitted` value, one app header and attachments of each bytes form;
// `mail.limits` and the codes of a refusal.
export async function mailForms(): Promise<void> {
    const limits: MailLimits = await mail.limits()
    const most: number = limits.maxRecipients + limits.maxAttachments + limits.maxAttachmentBytes + limits.maxMessageBytes + limits.sendsPerMinute
    const ann: MailAddress = { address: 'a@b.example', name: 'A' }
    const sent: MailSent = await mail.send({
        to: [ann, 'c@b.example'],
        cc: 'd@b.example',
        bcc: [{ address: 'e@b.example' }],
        replyTo: { address: 'support@b.example', name: 'Support' },
        fromName: 'Notes',
        subject: 'Hello',
        text: 'Plain text',
        html: '<p>Hello</p>',
        autoSubmitted: 'no',
        header: { name: 'X-Notes-Id', value: 'n1' },
        attachments: [
            { name: 'a.txt', type: 'text/plain', bytes: new Uint8Array([104, 105]) },
            { name: 'b.bin', type: 'application/octet-stream', bytes: new ArrayBuffer(4) },
            { name: 'c.bin', type: 'application/octet-stream', bytes: new DataView(new ArrayBuffer(8), 2, 4) },
        ],
    })
    const refused: readonly string[] = sent.refused
    const count: number = sent.recipients
    const transport: 'smtp' | 'capture' = sent.transport
    for (const autoSubmitted of ['auto-generated', 'auto-replied', 'auto-forwarded', 'no'] as const) {
        await mail.send({ to: 'a@b.example', template: 'welcome', data: { name: 'A' }, autoSubmitted })
    }
    const deferred: MailErrorCode = 'mail_deferred'
    log.info('notes.mail', 'sent', { most, refused: refused.length, count, transport, deferred })
}
