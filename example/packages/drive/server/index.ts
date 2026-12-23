import { files, hooks, jobs, registries, reject, routes, rpc, type Tx } from 'ferrobase:server'
import { and, eq, gt } from '@ferrobase/client/filter'
// A pure module of the required peer `notes`, from the `exports` of its `package.json` (spec 14.4).
import { normalizeEmoji } from '@ferrobase-example/notes/lib/emoji/normalize'
import { fields } from './ferrobase-fields'

const item = fields['drive/items']

// The entry of the DAV package: it serves the rows of `drive/items` as WebDAV folders and files, at `/dav/files/...`
// and at the alias `/drive` (DAV spec sections 9.4 and 22).
registries.provide('dav.files', {
    name: 'drive',
    aliases: ['/drive'],
    items: {
        collection: 'drive/items',
        parent: 'parent',
        name: 'name',
        folder: 'is_folder',
        file: 'file',
        owner: 'owner',
        members: { collection: 'drive/shares', item: 'item', user: 'user' },
        deletedAt: 'trashed_at',
        modified: 'updated',
    },
})

// The mark of a row that a write puts in `parent`: the `trashed_at` of the parent, or null. A row that is created in, or
// moved into, a folder in the trash goes to the trash with it (plan dav-2, ruling 13: no row below a soft-deleted folder
// stays visible).
// The staging mark of a DAV COPY (below) is not a trash mark: a row that a user puts into a staged folder gets no mark.
// So the roll back of a COPY that does not end keeps the row and its folder (a row that lost the mark stays).
async function markOfParent(db: Tx, parent: string | null | undefined): Promise<number | null> {
    if (parent == null) return null
    const folder = await db.get('drive/items', parent)
    const mark = folder?.trashed_at ?? null
    return mark === DAV_STAGING_MARK ? null : mark
}

// The time of the last write of a row (the `getlastmodified` of DAV), and the mark of a trashed parent.
hooks.before('drive/items', 'create', async ({ record, db }) => {
    record.updated = Date.now()
    if (record.trashed_at == null) record.trashed_at = await markOfParent(db, record.parent)
})

hooks.before('drive/items', 'update', async ({ record, old, db }) => {
    record.updated = Date.now()
    const moved = record.parent !== old.parent
    const restored = old.trashed_at != null && record.trashed_at == null
    // A row that moves into a trashed folder, or that is restored on its own while its folder is in the trash, keeps the
    // folder's mark: it stays hidden until the folder comes back.
    if ((moved || restored) && record.trashed_at == null) record.trashed_at = await markOfParent(db, record.parent)
})

// The `trashed_at` of a row of a DAV COPY that is not done: 1 ms after the epoch (DAV spec 13.2, plan dav-2 Task 9 fix
// round 1). Such a row is not in the trash: the Trash list does not show it, and a user cannot clear the mark (a restore
// in the middle of the COPY would show a part of the copy). The DAV package clears it as the copying user (a session of
// the kind `server`) when the COPY is done; a folder whose staging mark goes starts no `drive-mark` job (see the
// `beforeCommit` hook below).
const DAV_STAGING_MARK = 1

// Only the DAV package (a session of the kind `server`) sets the staging mark: a row that a user gives the mark stays
// hidden for good, because no user can clear it.
const refuseStagingMark = () => reject('dav_staging_mark', 'This value of trashed_at is kept for a DAV copy', { field: 'trashed_at' })

hooks.guard('drive/items', 'create', ({ user, values }) => {
    if (values.trashed_at === DAV_STAGING_MARK && user.session.kind !== 'server') throw refuseStagingMark()
})

hooks.guard('drive/items', 'update', ({ user, values, old }) => {
    if (user.session.kind === 'server' || values.trashed_at === undefined) return
    const staged = old?.trashed_at === DAV_STAGING_MARK
    if (!staged && values.trashed_at === DAV_STAGING_MARK) throw refuseStagingMark()
    if (staged && values.trashed_at !== DAV_STAGING_MARK) throw reject('dav_copy_in_progress', 'This folder is still being copied', { field: 'trashed_at' })
})

// The rows that one run of `drive-mark` reads (and so at most writes). Each run is one transaction of the job, and its
// writes run the hooks of the collection; on a debug build a mark costs about 0.16 ms for each row (plan dav-2, Task 5
// report), so a run of 100 rows stays far below the limits of a hook and of a transaction.
const PAGE = 100

/** The payload of `drive-mark`: the folder, the mark that its children had, and the last child id of the run before. */
type MarkJob = { folder: string; from: number | null; after: string | null }

// A soft delete hides the whole tree (plan dav-2, ruling 13). The rule language has no recursion, so a read rule cannot
// see that a folder above a row is in the trash: each row below the folder gets the mark too. The user's write marks
// the folder; a job then gives the folder's mark to its children, one page of children for each run. A child folder
// whose mark changes starts its own job through the `beforeCommit` hook below, so the marks go down the tree level by
// level, and a tree of any size goes to the trash and out of it.
// - The job changes only the children whose mark is `from` (the folder's mark before the change): a row that went to the
//   trash on its own, at another time, keeps its own mark.
// - The job reads the folder's mark again in each run. A trash and a restore before the job ends give two jobs; each one
//   copies the folder's mark of now, so the tree ends with the mark of the last write.
// - A run that starts again after a stop finds its rows done (their mark is no longer `from`) and changes nothing.
jobs.define<MarkJob>('drive-mark', async ({ payload, db }) => {
    await db.transaction(async (tx) => {
        const folder = await tx.get('drive/items', payload.folder)
        if (folder === null) return
        const mark = folder.trashed_at ?? null
        // The folder has its old mark again (a trash and a restore): its children need no change.
        if (mark === payload.from) return
        const where = payload.after === null ? eq(item.parent, payload.folder) : and(eq(item.parent, payload.folder), gt(item.id, payload.after))
        const page = await tx.find('drive/items', { where, orderBy: [{ field: 'id', direction: 'asc' }], limit: PAGE })
        const ids = page.filter((child) => (child.trashed_at ?? null) === payload.from).map((child) => child.id)
        if (ids.length > 0) await tx.batch(ids.map((id) => ({ update: 'drive/items' as const, id, set: { trashed_at: mark } })))
        if (page.length === PAGE) {
            await jobs.enqueue('drive-mark', { folder: payload.folder, from: payload.from, after: page[page.length - 1].id })
        }
    })
})

// A folder whose mark changes (a trash, a restore, or a job that gives it the mark of its parent) starts the job of its
// children. The job exists when the write commits.
hooks.beforeCommit('drive/items', async ({ changes }) => {
    for (const change of changes) {
        const record = change.record
        if (record === null || change.old === null || !record.is_folder) continue
        const from = change.old.trashed_at ?? null
        if (from === (record.trashed_at ?? null)) continue
        // The rows below a folder of a DAV COPY have the staging mark, and the last pass of the COPY clears it on each of
        // them with the version that it read. A job from the staging mark would do the same work beside that pass with
        // no version check: a hook that writes a row inside the job's batch would have its write undone by the next op of
        // the batch (plan dav-2, Task 10 fix round 2). A user cannot change a row with the staging mark (the guard above).
        if (from === DAV_STAGING_MARK) continue
        await jobs.enqueue('drive-mark', { folder: record.id, from, after: null })
    }
})

// A public route that reads no data: the canonical form of an emoji by the rules of `notes`, so that a reaction to a file
// and a reaction to a note have one form. `{"value": "❤"}` gives `{"emoji": "❤️"}`; text that is not an emoji of the
// table gives `{"emoji": null}`.
routes.post(
    '/emoji',
    async (request) => {
        const body: unknown = await request.json().catch(() => null)
        const value = typeof body === 'object' && body !== null && 'value' in body ? body.value : null
        return Response.json({ emoji: typeof value === 'string' ? normalizeEmoji(value) : null })
    },
    { public: true }
)

// The sizes of the files of the rows `ids` that the caller reads, for the web screen: a row holds only the id of its
// file. A row that the caller does not read, a folder and a row with no file are left out.
// Arguments that are not `{ ids: string[] }` with at most 200 ids are `invalid_ids`.
rpc.define('drive.sizes', async (args: unknown, ctx) => {
    const ids = typeof args === 'object' && args !== null ? (args as { ids?: unknown }).ids : undefined
    if (!Array.isArray(ids) || ids.length > 200 || !ids.every((id) => typeof id === 'string')) {
        throw reject('invalid_ids', 'Give a list of at most 200 row ids', { field: 'ids' })
    }
    const sizes: Record<string, number> = {}
    for (const id of ids as string[]) {
        const row = await ctx.db.get('drive/items', id)
        if (row === null || row.file == null) continue
        const stored = await files.get(row.file)
        await stored.body.cancel()
        sizes[id] = stored.file.size
    }
    return sizes
}, { scope: 'read' })
