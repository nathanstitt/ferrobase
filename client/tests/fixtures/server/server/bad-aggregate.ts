// A measure whose function is not one of count, sum, avg, min and max.
import { db } from 'ferrobase:server'

export async function run(): Promise<void> {
    await db.aggregate('notes/notes', { measures: [{ fn: 'median', field: 'count', as: 'm' }] }) // error here
}
