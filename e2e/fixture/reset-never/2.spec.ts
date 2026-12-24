import { testId } from '../../test-id'
import { expect, marks, test } from '../fixture'

// The second file of the project `reset-never` (see 1.spec.ts): the same server, with the note of the first file.
test('a test of the next file has the same server and the note', async ({ server }) => {
    expect(marks.get('reset-never')).toBe(server.url)
    expect(await server.records.get('notes/notes', testId('reset-never'))).toMatchObject({ title: 'Kept for the worker' })
})
