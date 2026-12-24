// `maxBytes` cannot be given with `expand` (at run time a `TypeError`).
import { db } from 'ferrobase:server'

export async function badMaxBytes(): Promise<void> {
    await db.find('notes/notes', { maxBytes: 1_000_000, expand: ['author'] }) // error here
}
