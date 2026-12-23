// The schema of the user delete tests (`crates/ferrobase/tests/offboard.rs`): a user delete with a transfer writes the new
// owner into `tasks.owner`, and the offboard hook writes one row of `log`.
import { and, collection, defineSchema, relation, text } from '@ferrobase/client/schema'

export default defineSchema({
    tasks: collection({
        fields: {
            title: text(),
            owner: relation('users', { onDelete: 'setNull', offboard: 'reassign' }),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
    log: collection({
        fields: {
            entry: text(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
