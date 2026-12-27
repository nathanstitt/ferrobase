// The share rows of the package `other` (`tests/yjs_api.rs`): a share of a document of another package.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    grants: collection({
        fields: {
            doc: text(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
