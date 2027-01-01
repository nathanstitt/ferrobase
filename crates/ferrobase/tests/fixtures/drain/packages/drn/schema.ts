// The collections of the drain test: folders, links that lose their folder in chunks (`drain`), and the marks that the
// `beforeCommit` hook of the links writes. Each signed-in user reads and writes each row.
import { and, collection, defineSchema, int, relation, text } from '@ferrobase/client/schema'

const open = { read: () => and(), create: () => and(), update: () => and(), delete: () => and() }

export default defineSchema({
    folders: collection({
        fields: { name: text() },
        rules: open,
    }),
    links: collection({
        fields: {
            folder: relation('folders', { onDelete: 'setNull', drain: true }),
            label: text(),
        },
        indexes: [{ fields: ['folder'] }],
        rules: open,
    }),
    // One row for each commit that updated links: `count` is the number of link changes of the commit.
    marks: collection({
        fields: { count: int({ required: true }) },
        rules: open,
    }),
})
