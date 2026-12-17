// The schema of demo 1.0.1 (the files that a start test lays over demo 1.0.0): the notes, and tags.
import { and, collection, defineSchema, file, text } from '@ferrobase/client/schema'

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
            attachment: file(),
        },
        rules: open,
        search: { fields: ['title'] },
    }),
    tags: collection({
        fields: {
            name: text({ required: true }),
        },
        rules: open,
    }),
})
