// The server code of the drain test: a `beforeCommit` hook of the links that writes one mark for each commit that
// updated links, so that the test sees that the hook ran for each step of a drain. This file is built, not
// type-checked: the fixture has no `package.json`.
import { hooks, newId } from 'ferrobase:server'

hooks.beforeCommit('drn/links', async ({ changes, db }) => {
    if (!changes.some((change) => change.operation === 'update')) return
    await db.create('drn/marks', { id: newId(), count: changes.length })
})
