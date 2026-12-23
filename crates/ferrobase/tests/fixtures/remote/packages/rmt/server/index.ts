// The server code of the remote tests: a guard, a `before` hook and a `beforeCommit` hook of the items, the job that a
// hook enqueues, and two functions. This file is built, not type-checked: the fixture has no `package.json`.
import { hooks, jobs, log, newId, reject, rpc } from 'ferrobase:server'

// The guard refuses a create with the title `guard-no`. A guard reads as the user and cannot write, so it keeps no count:
// a test counts its log line `rmt_items_guard_ran` on the stderr of the server in place of a count.
hooks.guard('rmt/items', 'create', ({ values }) => {
    log.info('rmt.guard', 'rmt_items_guard_ran')
    if (values.title === 'guard-no') throw reject('guard_no', 'The guard refuses this title', { field: 'title' })
})

// The hook writes the two fields that a test reads back: `stamp`, which the owner reads, and `secret`, which no user reads.
hooks.before('rmt/items', 'create', ({ record }) => {
    record.stamp = 'before'
    record.secret = `hidden-${record.title}`
})

// The hook refuses a created item with the title `commit-no`, and enqueues the job for a created item with the title
// `with-job` (the job exists only when the write commits). The job waits one day, so its row of `_jobs` stays while a
// test counts the rows.
hooks.beforeCommit('rmt/items', async ({ changes }) => {
    for (const change of changes) {
        if (change.operation !== 'create' || change.record === null) continue
        if (change.record.title === 'commit-no') throw reject('commit_no', 'The commit hook refuses this title', { field: 'title' })
        if (change.record.title === 'with-job') await jobs.enqueue('rmt.noop', { item: change.id }, { delay: 86_400_000 })
    }
})

jobs.define('rmt.noop', async () => {})

// A read function: its value is its arguments.
rpc.define('rmt.echo', async (args: unknown) => args, { scope: 'read' })

// A write function: it makes an item of the caller and returns its id.
rpc.define('rmt.touch', async (args: unknown, ctx) => {
    const item = await ctx.db.create('rmt/items', { id: newId(), title: 'touched', owner: ctx.user.id })
    return { id: item.id }
})
