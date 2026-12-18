// The schema of the call tests (`crates/ferrobase/tests/rpc.rs`): one open collection, so that a function and a
// subscription of any user see each row.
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
