// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the
// example as `packages/kinds`): one collection with a field of every type, and one with a field read rule.
import { and, bool, collection, date, defineSchema, enumOf, eq, int, json, real, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    things: collection({
        fields: {
            title: text({ required: true }),
            count: int({ default: 0 }),
            score: real(),
            done: bool({ default: false }),
            due: date(),
            state: enumOf(['draft', 'done'], { default: 'draft' }),
            data: json<{ tags: string[] } | number[]>(),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
        },
        rules: {
            read: (thing) => eq(thing.owner, user.id),
            create: (thing) => eq(thing.owner, user.id),
            update: (thing) => eq(thing.owner, user.id),
            delete: (thing) => eq(thing.owner, user.id),
        },
    }),
    // Every user reads and changes every card; only the card's owner reads its `note`.
    cards: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            note: text(),
        },
        fieldRules: { note: { read: (card) => eq(card.owner, user.id) } },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
