import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

// The one collection of the test package. A signed-in user reads it; no rule lets a client write it.
export default defineSchema({
    items: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
        },
    }),
})
