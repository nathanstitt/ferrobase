// `record` on a batch or a delete: they give no record.
import { db } from 'ferrobase:server'

export async function run(id: string): Promise<void> {
    await db.batch([{ delete: 'notes/notes', id }], { record: false }) // error here
    await db.delete('notes/notes', id, { record: false }) // error here
}
