// A variable whose type has null as the value operand of a comparison: it needs a branch with isNull.
import { eq } from '@ferrobase/client/filter'
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']

export async function run(authorId: string | null): Promise<void> {
    await db.find('notes/notes', { where: eq(note.author, authorId) }) // error here
}
