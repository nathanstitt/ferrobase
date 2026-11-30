import { defineHooks } from 'ferrobase:server'
import { clean } from './clean'

export default defineHooks({
    notes: {
        beforeCreate(row) {
            const title = clean(row.title)
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
