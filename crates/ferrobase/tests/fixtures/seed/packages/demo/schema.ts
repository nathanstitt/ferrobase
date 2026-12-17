// The schema of the seed run tests: notes that a seed writes, and the logs that a job writes for each note.
import { and, collection, defineSchema, file, int, relation, text } from '@ferrobase/client/schema'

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
