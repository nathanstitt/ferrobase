import { files, hooks, registries, reject, rpc, type Tx } from 'ferrobase:server'
import { and, eq, gt } from '@ferrobase/client/filter'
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
async function markOfParent(db: Tx, parent: string | null | undefined): Promise<number | null> {
    if (parent == null) return null
    const folder = await db.get('drive/items', parent)
    return folder?.trashed_at ?? null
}

// The time of the last write of a row (the `getlastmodified` of DAV), and the mark of a trashed parent.
hooks.before('drive/items', 'create', async ({ record, db }) => {
    record.updated = Date.now()
    if (record.trashed_at == null) record.trashed_at = await markOfParent(db, record.parent)
})

hooks.before('drive/items', 'update', async ({ record, old, db }) => {
    record.updated = Date.now()
    if (record.parent !== old.parent && record.trashed_at == null) record.trashed_at = await markOfParent(db, record.parent)
})

// The most rows that one trash or one restore of a folder writes. The `beforeCommit` hooks of one collection have
// 100 ms (`--before-commit-limit-ms`). On a debug build a mark costs about 0.16 ms for each row, and 500 rows were at
// the limit; 100 rows take about 16 ms, a margin of 6 for a slower machine (plan dav-2, Task 5 report, fix round 1).
// A larger tree goes to the trash in parts: its subfolders first.
const MAX_TREE_ROWS = 100

// The rows of one `db.find`: a find takes a limit of 1 to 10,000, so the rows of a folder come in pages, in id order.
const PAGE = 1_000

// The ids of the rows below the folder `root` whose `trashed_at` is `from`, parents first. The walk goes down only
// through a folder whose `trashed_at` is `from`: below a folder with another mark each row has that mark too (this hook
// and the `before` hooks keep it so), and a trash or a restore does not change those rows. More than MAX_TREE_ROWS rows
// refuses the write with `drive_tree_too_large`, and nothing changes.
async function rowsToMark(db: Tx, root: string, from: number | null): Promise<string[]> {
    const ids: string[] = []
    const folders = [root]
    for (let folder = folders.shift(); folder !== undefined; folder = folders.shift()) {
        let after: string | null = null
        for (;;) {
            const where = after === null ? eq(item.parent, folder) : and(eq(item.parent, folder), gt(item.id, after))
            const page = await db.find('drive/items', { where, orderBy: [{ field: 'id', direction: 'asc' }], limit: PAGE })
            for (const child of page) {
                if ((child.trashed_at ?? null) !== from) continue
                ids.push(child.id)
                if (child.is_folder) folders.push(child.id)
            }
            if (ids.length > MAX_TREE_ROWS) {
                throw reject('drive_tree_too_large', `A trash or a restore can change at most ${MAX_TREE_ROWS} rows below a folder`)
            }
            if (page.length < PAGE) break
            after = page[page.length - 1].id
        }
    }
    return ids
}

// A soft delete hides the whole tree (plan dav-2, ruling 13). The rule language has no recursion, so a read rule cannot
// see that a folder above a row is in the trash: each row below the folder gets the mark too, in the same transaction.
// - A folder whose `trashed_at` goes from empty to set: each row below it with an empty `trashed_at` gets the folder's
//   time. A row that already has a mark (a DAV batch marked it, or it went to the trash before) is not written again.
// - A folder whose `trashed_at` is cleared: each row below it with the folder's old time is cleared. A row that went to
//   the trash on its own, at another time, stays in the trash.
// The marks of one folder are one `db.batch`: one write at depth 1, whatever the depth of the tree. A write of a hook
// runs the guards and the `before` hooks, not this hook again (README, "The four hook kinds").
hooks.beforeCommit('drive/items', async ({ changes, db }) => {
    for (const change of changes) {
        const record = change.record
        if (record === null || !record.is_folder) continue
        const before = change.old?.trashed_at ?? null
        const after = record.trashed_at ?? null
        if (before === after || (before !== null && after !== null)) continue
        const ids = await rowsToMark(db, record.id, before)
        if (ids.length === 0) continue
        await db.batch(ids.map((id) => ({ update: 'drive/items' as const, id, set: { trashed_at: after } })))
    }
})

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
