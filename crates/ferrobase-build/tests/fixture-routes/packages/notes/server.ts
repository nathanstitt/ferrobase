import type schema from './schema'
import { defineHooks } from 'ferrobase:server'

// Server code: its marker must be in no file of the web build.
const SECRET = 'MARKER_SERVER_ONLY'

export default defineHooks<typeof schema>({
    notes: {
        beforeCreate(row) {
            return row.title === SECRET ? { ...row, title: 'hidden' } : row
        },
    },
})
