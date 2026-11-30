import { defineHooks } from 'ferrobase:server'

export default defineHooks({
    notes: {
        beforeCreate(row) {
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
