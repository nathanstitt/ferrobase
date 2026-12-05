// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the example as
// `packages/keyprop`), for the property test of key subscriptions (tests/keys-property.test.ts) and the relation tests
// (tests/relations.test.ts). Boards have a lead (a person) and cards; a card has a board and an assignee (a person).
// A user reads a row that is not private, and every row that the user owns; only the owner writes a row. Every row has
// the `run` of the test that made it, so that a test reads only its own rows.
import { bool, collection, defineSchema, eq, or, relation, text, user } from '@ferrobase/client/schema'

const fields = {
    run: text({ required: true }),
    private: bool({ required: true }),
    owner: relation('users', { required: true, onDelete: 'cascade' }),
}

export default defineSchema({
    people: collection({
        fields: { ...fields, name: text({ required: true }) },
        indexes: [{ fields: ['run'] }],
        rules: {
            read: (row) => or(eq(row.private, false), eq(row.owner, user.id)),
            create: (row) => eq(row.owner, user.id),
            update: (row) => eq(row.owner, user.id),
            delete: (row) => eq(row.owner, user.id),
        },
    }),
    boards: collection({
        fields: { ...fields, title: text({ required: true }), lead: relation('people', { onDelete: 'setNull' }) },
        indexes: [{ fields: ['run'] }],
        rules: {
            read: (row) => or(eq(row.private, false), eq(row.owner, user.id)),
            create: (row) => eq(row.owner, user.id),
            update: (row) => eq(row.owner, user.id),
            delete: (row) => eq(row.owner, user.id),
        },
    }),
    cards: collection({
        fields: {
            ...fields,
            title: text({ required: true }),
            // A card goes with its board.
            board: relation('boards', { onDelete: 'cascade' }),
            assignee: relation('people', { onDelete: 'setNull' }),
        },
        indexes: [{ fields: ['run'] }, { fields: ['board'] }],
        rules: {
            read: (row) => or(eq(row.private, false), eq(row.owner, user.id)),
            create: (row) => eq(row.owner, user.id),
            update: (row) => eq(row.owner, user.id),
            delete: (row) => eq(row.owner, user.id),
        },
    }),
})
