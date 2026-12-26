import { and, collection, defineSchema, eq, exists, ferrobaseTables, ne, relation, text, user, yjs } from '@ferrobase/client/schema'

// The collections of the test package. A signed-in user reads `items`. A user creates an item whose title is not `locked`:
// the function `fbtest.addNote` writes with the rules of its caller, and the title `locked` is the write that the rule
// refuses. A user changes an item to a title that is not `locked` (the audit log tests change the title through sync). No
// rule lets a client delete an item, or write `shared`.
export default defineSchema({
    items: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
            create: (item) => ne(item.title, 'locked'),
            update: (item) => ne(item.title, 'locked'),
        },
    }),
    // A document for the Yjs API of Rust packages. `mode` tells the after-append trigger what to do.
    docs: collection({
        fields: {
            body: yjs({ protectedKeys: [] }),
            mode: text(),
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
            read: (row) => exists(ferrobaseTables.group_members, (m) => and(eq(m.group_id, row.group_id), eq(m.user, user.id))),
        },
    }),
})
