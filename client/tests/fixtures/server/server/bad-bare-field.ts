// A field reference alone is not a filter.
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: note.private }) // error here
}
