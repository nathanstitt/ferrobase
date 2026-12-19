// The schema of the channel tests (`crates/ferrobase/tests/channels.rs`): one open collection, so that a function rule
// and a subscription of any user see each row.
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
