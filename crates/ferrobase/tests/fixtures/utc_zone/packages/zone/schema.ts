// The schema of the tests of local time in server JS: one row holds the local-time values of the seed and of the
// `before` hook, as JSON text.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    dates: collection({
        fields: {
            seed: text(),
            hook: text(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
