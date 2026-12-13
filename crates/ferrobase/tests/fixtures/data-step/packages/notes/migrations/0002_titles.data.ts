import type { DataStep } from 'ferrobase:server'

/** The slug of a title: lower case words joined by `-`. */
function slugOf(title: string): string {
    return title
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-|-$/g, '')
}

export default {
    async up({ sql, log }) {
        const rows = await sql<{ id: string; title: string }>`SELECT id, title FROM notes_notes WHERE slug IS NULL`
        for (const row of rows) await sql`UPDATE notes_notes SET slug = ${slugOf(row.title)} WHERE id = ${row.id}`
        log.info('migrate.titles', 'slugs filled', { count: rows.length })
    },
    async down({ sql }) {
        await sql`UPDATE notes_notes SET title = title || ' (down)'`
    },
} satisfies DataStep
