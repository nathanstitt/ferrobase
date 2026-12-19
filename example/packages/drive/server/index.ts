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

// The time of the last write of a row (the `getlastmodified` of DAV).
hooks.before('drive/items', 'create', ({ record }) => {
    record.updated = Date.now()
})

hooks.before('drive/items', 'update', ({ record }) => {
    record.updated = Date.now()
})

// The most rows below one folder that a trash or a restore marks.
const MAX_TREE_ROWS = 10_000

type Row = { id: string; trashed_at?: number | null }

// The rows of one `db.find`: a find takes a limit of 1 to 10,000, so the rows of a folder come in pages, in id order.
const PAGE = 1_000

// The rows below the folder `root`, at all levels. More than MAX_TREE_ROWS rows refuses the write.
async function rowsBelow(db: Tx, root: string): Promise<Row[]> {
    const found: Row[] = []
    const folders = [root]
    for (let folder = folders.pop(); folder !== undefined; folder = folders.pop()) {
        let after: string | null = null
        for (;;) {
            const where = after === null ? eq(item.parent, folder) : and(eq(item.parent, folder), gt(item.id, after))
            const page = await db.find('drive/items', { where, orderBy: [{ field: 'id', direction: 'asc' }], limit: PAGE })
            for (const child of page) {
                found.push(child)
                if (child.is_folder) folders.push(child.id)
            }
            if (found.length > MAX_TREE_ROWS) {
                throw reject('drive_tree_too_large', `A folder with more than ${MAX_TREE_ROWS} rows below it cannot go to the trash or out of it`)
            }
            if (page.length < PAGE) break
            after = page[page.length - 1].id
        }
    }
    return found
}

// A soft delete hides the whole tree (plan dav-2, ruling 13). The rule language has no recursion, so a read rule cannot
// see that a folder above a row is in the trash: each row below the folder gets the mark too, in the same transaction.
// - A folder whose `trashed_at` goes from empty to set: each row below it with an empty `trashed_at` gets the folder's
//   time. A row that already has a mark (a DAV batch marked it, or it went to the trash before) is not written again.
// - A folder whose `trashed_at` is cleared: each row below it with the folder's old time is cleared. A row that went to
//   the trash on its own, at another time, stays in the trash.
hooks.beforeCommit('drive/items', async ({ changes, db }) => {
    for (const change of changes) {
        const record = change.record
        if (record === null || !record.is_folder) continue
        const before = change.old?.trashed_at ?? null
        const after = record.trashed_at ?? null
        if (before === null && after !== null) {
            for (const row of await rowsBelow(db, record.id)) {
                if (row.trashed_at == null) await db.update('drive/items', row.id, { trashed_at: after })
            }
        } else if (before !== null && after === null) {
            for (const row of await rowsBelow(db, record.id)) {
                if (row.trashed_at === before) await db.update('drive/items', row.id, { trashed_at: null })
            }
        }
    }
})

// The sizes of the files of the rows `ids` that the caller reads, for the web screen: a row holds only the id of its
// file. A row that the caller does not read, a folder and a row with no file are left out.
rpc.define('drive.sizes', async (args: { ids: string[] }, ctx) => {
    if (!Array.isArray(args.ids) || args.ids.length > 200) throw reject('invalid_ids', 'Give a list of at most 200 row ids', { field: 'ids' })
    const sizes: Record<string, number> = {}
    for (const id of args.ids) {
        if (typeof id !== 'string') continue
        const row = await ctx.db.get('drive/items', id)
        if (row === null || row.file == null) continue
        const stored = await files.get(row.file)
        await stored.body.cancel()
        sizes[id] = stored.file.size
    }
    return sizes
}, { scope: 'read' })
