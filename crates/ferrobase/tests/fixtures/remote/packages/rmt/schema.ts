// The collections of the remote tests: items of one owner with a hidden field, boards that each user lists with a
// field that only the owner reads, and drops that no user reads.
import { and, collection, defineSchema, eq, int, json, or, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            rank: int(),
            // The `before` hook of a create writes the next two.
            stamp: text(),
            secret: text(),
        },
        rules: {
            read: (item) => eq(item.owner, user.id),
            create: (item) => eq(item.owner, user.id),
            update: (item) => eq(item.owner, user.id),
            delete: (item) => eq(item.owner, user.id),
        },
        fieldRules: {
            // No user reads it: only the server sees the value that the hook writes.
            secret: { read: () => or() },
        },
    }),
    boards: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            rank: int(),
        },
        rules: {
            read: () => and(),
            create: (board) => eq(board.owner, user.id),
            update: (board) => eq(board.owner, user.id),
            delete: (board) => eq(board.owner, user.id),
        },
        fieldRules: {
            // Each user lists each board, and only the owner reads its rank: an order by rank must not show it.
            rank: { read: (board) => eq(board.owner, user.id) },
        },
    }),
    drops: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            note: text({ maxBytes: 10 }),
            data: json({ maxBytes: 16 }),
        },
        rules: {
            // A user creates a drop and never reads one.
            read: () => or(),
            create: (drop) => eq(drop.owner, user.id),
        },
    }),
})
