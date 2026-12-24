// The schema of the tests of the email-proof code (`tests/package_sessions.rs`): one open collection.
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
