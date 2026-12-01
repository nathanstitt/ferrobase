// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the
// example as `packages/kinds`): one collection with a field of every type.
import { bool, collection, date, defineSchema, enumOf, eq, int, json, real, relation, text, user } from '@ferrobase/client/schema'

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
})
