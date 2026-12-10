// The shape of the collections of the proofs of Task 15 (`authority_property.rs`, `server_sql.rs`,
// `server_filters.rs`). The tests make their own compiled schema for each case, with other rules; the fields are the
// same, so the server code and its generated types fit each case.
import { and, bool, collection, defineSchema, eq, int, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: {
            title: text(),
            n: int(),
            done: bool(),
            owner: relation('users', { onDelete: 'setNull' }),
            secret: text(),
            note: text(),
        },
        rules: {
            read: () => and(),
            create: (item) => eq(item.owner, user.id),
            update: (item) => eq(item.owner, user.id),
            delete: (item) => eq(item.owner, user.id),
        },
    }),
    members: collection({
        fields: {
            user: text({ required: true }),
            item: text({ required: true }),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
