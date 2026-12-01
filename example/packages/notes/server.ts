import { defineHooks } from 'ferrobase:server'

export default defineHooks({
    notes: {
        beforeCreate(row) {
            // The schema's type check refuses a note with no title before this hook runs;
            // the narrowing is defence only.
            const title = (typeof row.title === 'string' ? row.title : '').trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
