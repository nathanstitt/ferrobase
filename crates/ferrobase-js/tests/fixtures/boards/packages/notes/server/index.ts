// The server code of the boards fixture (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.3): the eight cases
// of the survey. `crates/ferrobase/tests/boards.rs` has one test for each, and counts the registrations of each
// collection: a hook added or removed here changes that count.
import { and, eq, ne } from '@ferrobase/client/filter'
import { hooks, jobs, reject } from 'ferrobase:server'
import type { ReadDb } from 'ferrobase:server'
import { fields } from './ferrobase-fields'

const member = fields['notes/members']
const line = fields['notes/lines']

// Case 1: a card gets a secret of its own; a secret that the client sent is replaced.
hooks.before('notes/cards', 'create', ({ record }) => {
    record.secret = crypto.randomUUID()
})

// Case 5: the number of a card is the next number of its project. The writes of one database are serial, so two
// cards never read the same number.
hooks.before('notes/cards', 'create', async ({ record, db }) => {
    const project = await db.get('notes/projects', record.project)
    if (project === null) throw reject('no_project', 'The project of the card does not exist', { field: 'project' })
    record.number = project.next_card_number
    await db.update('notes/projects', project.id, { next_card_number: project.next_card_number + 1 })
})

// Case 8: a job for each new card. The enqueue is part of the write: a later hook that rejects the card (an empty
// title, below) leaves no job.
hooks.before('notes/cards', 'create', async ({ record }) => {
    await jobs.enqueue('card-notice', { card: record.id })
})

jobs.define<{ card: string }>('card-notice', async ({ payload, db }) => {
    await db.create('notes/notices', { card: payload.card })
})

/** The slug of a title: its words in lower case, joined by `-`. */
function slugOf(title: string): string {
    return title
        .toLowerCase()
        .split(/[^a-z0-9]+/)
        .filter((word) => word.length > 0)
        .join('-')
}

// Case 2: the slug follows the title, at the create and at each update. A title with no text is rejected.
hooks.before('notes/cards', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A card needs a title', { field: 'title' })
    record.slug = slugOf(record.title)
})

hooks.before('notes/cards', 'update', ({ record }) => {
    record.slug = slugOf(record.title)
})

/** Rejects the change when `owner` is the last owner of its project. */
async function keepAnOwner(owner: { id: string; project: string; role: string }, db: ReadDb): Promise<void> {
    if (owner.role !== 'owner') return
    const others = await db.find('notes/members', {
        where: and(eq(member.project, owner.project), eq(member.role, 'owner'), ne(member.id, owner.id)),
        limit: 1,
    })
    if (others.length === 0) throw reject('last_owner', 'A project needs one owner', { field: 'role' })
}

// Case 3: the last owner of a project cannot leave it, and cannot stop being an owner.
hooks.before('notes/members', 'delete', async ({ record, db }) => {
    await keepAnOwner(record, db)
})

hooks.before('notes/members', 'update', async ({ record, old, db }) => {
    if (record.role !== 'owner') await keepAnOwner(old, db)
})

// Case 4: a folder cannot move under itself or under one of its own descendants. The recursive CTE walks up from the
// new parent; the ids are bound values of the template.
hooks.before('notes/folders', 'update', async ({ record, old, db }) => {
    if (record.parent === null || record.parent === undefined || record.parent === old.parent) return
    const found = await db.sql<{ hit: number }>`
        WITH RECURSIVE up(id, parent) AS (
            SELECT id, parent FROM notes_folders WHERE id = ${record.parent}
            UNION ALL
            SELECT f.id, f.parent FROM notes_folders AS f JOIN up ON f.id = up.parent
        )
        SELECT 1 AS hit FROM up WHERE id = ${record.id} LIMIT 1`
    if (found.length > 0) throw reject('folder_cycle', 'A folder cannot move into its own subfolder', { field: 'parent' })
})

// Case 6: a posted entry stays.
hooks.before('notes/entries', 'delete', ({ record }) => {
    if (record.posted) throw reject('entry_posted', 'A posted entry cannot be deleted')
})

// Case 7: the total of each entry whose lines changed is the sum of its lines, in the same commit.
hooks.beforeCommit('notes/lines', async ({ changes, db }) => {
    const entries = new Set<string>()
    for (const change of changes) {
        if (change.record) entries.add(change.record.entry)
        if (change.old) entries.add(change.old.entry)
    }
    for (const id of entries) {
        // The entry can be gone in this transaction: its delete deletes its lines.
        if ((await db.get('notes/entries', id)) === null) continue
        const lines = await db.find('notes/lines', { where: eq(line.entry, id) })
        const total = lines.reduce((sum, each) => sum + each.amount, 0)
        await db.update('notes/entries', id, { total })
    }
})
