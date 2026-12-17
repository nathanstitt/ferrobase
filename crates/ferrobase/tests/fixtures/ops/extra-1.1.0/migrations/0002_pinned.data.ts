import type { DataStep } from 'ferrobase:server'

// The data step of 0002: its down leaves a marker row, so a test sees that the stored down step ran.
export default {
    async up({ sql }) {
        await sql`UPDATE extra_items SET pinned = 0 WHERE pinned IS NULL`
    },
    async down({ sql }) {
        await sql`INSERT INTO extra_items (id, title) VALUES ('0000000000000000000000000D', 'downgraded')`
    },
} satisfies DataStep
