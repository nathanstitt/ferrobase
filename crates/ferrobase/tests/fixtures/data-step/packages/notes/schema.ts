// The schema of the data step tests: a note with a title and a slug that the data step of the second migration fills.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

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
            slug: text(),
        },
        rules: open,
    }),
})
