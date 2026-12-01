// A type-only import: the server bundle leaves it out, so only the row types come from the schema.
import type schema from './schema'
import { defineHooks } from 'ferrobase:server'

export default defineHooks<typeof schema>({
    notes: {
        beforeCreate(row) {
            // The schema's type check refuses a note with no title before this hook runs.
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
