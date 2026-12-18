import { and, collection, core, defineSchema, eq, exists, relation, text, user } from '@ferrobase/client/schema'

// The collections of the test package. A signed-in user reads `items`; no rule lets a client write either collection.
export default defineSchema({
    items: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
        },
    }),
    // A row of a group. Its read rule is the rule of a package that reads `group_members`: a member of the group reads it.
    shared: collection({
        fields: {
            group_id: relation('user_groups', { required: true, onDelete: 'cascade' }),
            title: text(),
        },
        rules: {
            read: (row) => exists(core.group_members, (m) => and(eq(m.group_id, row.group_id), eq(m.user, user.id))),
        },
    }),
})
