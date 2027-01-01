// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the example as
// `packages/drain`): folders, and links that lose their folder in chunks (`drain`), for the test of a delete that the
// server drains (tests/drain.test.ts). Every user reads and changes every row.
import { and, collection, defineSchema, relation, text } from '@ferrobase/client/schema'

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
})
