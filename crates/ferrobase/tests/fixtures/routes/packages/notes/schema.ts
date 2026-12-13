// The schema of the HTTP tests of routes: one open collection.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
