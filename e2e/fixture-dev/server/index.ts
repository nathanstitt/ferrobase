import { hooks, reject } from 'ferrobase:server'

// The server code of the dev fixture (part 3a: one server directory). The `before` hook of a new note trims its title
// and refuses an empty one; test 11 of `e2e/dev.spec.ts` changes the line that sets the title.
hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
})
