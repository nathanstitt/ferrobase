// A package named `core`: a collection with a relation to itself and a rule that reads the built-in `users`.
import { and, collection, defineSchema, eq, exists, ferrobaseTables, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    things: collection({
        fields: {
            name: text({ required: true }),
            parent: relation('things', { onDelete: 'setNull' }),
        },
        rules: {
            read: () => exists(ferrobaseTables.users, (u) => eq(u.id, user.id)),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
