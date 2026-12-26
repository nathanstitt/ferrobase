// The schema of the tests of the `yjs` module of server code (`tests/yjs_api.rs`): each user reads each document but one
// of the owner `nobody`; only the owner of a row updates its document.
import { and, collection, defineSchema, eq, ne, text, user, yjs } from '@ferrobase/client/schema'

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
    docs: collection({
        fields: {
            body: yjs({ text: { field: 'excerpt', from: 'text:t' } }),
            excerpt: text({ derived: true }),
            owner: text(),
        },
        rules: {
            read: (doc) => ne(doc.owner, 'nobody'),
            create: () => and(),
            update: (doc) => eq(doc.owner, user.id),
            delete: () => and(),
        },
    }),
    shares: collection({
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
