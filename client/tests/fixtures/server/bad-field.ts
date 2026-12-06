// A field that the collection does not have.
import { eq } from '@ferrobase/client/filter'
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: eq(note.colour, 'red') }) // error here
}
