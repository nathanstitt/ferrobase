// The schema of the tests of the keys of tokens and codes (`tests/route_keys.rs`): the package `demo`, with one open table.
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
