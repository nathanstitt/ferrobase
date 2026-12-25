import { testId } from '../../test-id'
import { expect, marks, test } from '../fixture'

// The second file of the project `reset-file` (see 1.spec.ts): the same server, reset at the start of this file.
test('the first test of the next file has the same server, reset to its seed', async ({ server }) => {
    expect(marks.get('reset-file')).toBe(server.url)
    expect(await server.records.get('notes/notes', testId('reset-file'))).toBeNull()
})
