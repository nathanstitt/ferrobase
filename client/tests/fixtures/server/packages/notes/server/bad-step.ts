// A data step has `sql` only: the record API is not on its context.
import type { DataStep } from 'ferrobase:server'

export const step = {
    async up(ctx) {
        await ctx.db.get('notes/notes', 'x') // error here
    },
} satisfies DataStep
