// The schema of the seed run tests: notes that a seed writes, and the logs that a job writes for each note. `due`, `start` and
// `anchor` hold the dates that the seed gets from `ctx.clock` (plan seed dates, Task 4).
import { and, collection, date, defineSchema, file, int, relation, text } from '@ferrobase/client/schema'

const open = {
    read: () => and(),
    create: () => and(),
    update: () => and(),
    delete: () => and(),
}

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            stamp: int(),
            owner: relation('users', { onDelete: 'setNull' }),
            due: date(),
            start: text(),
            anchor: text(),
        },
        rules: open,
    }),
    logs: collection({
        fields: {
            text: text({ required: true }),
            file: file(),
        },
        rules: open,
    }),
})
