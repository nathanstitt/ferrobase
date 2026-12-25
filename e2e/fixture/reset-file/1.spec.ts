import { testId } from '../../test-id'
import { ann } from '../example'
import { expect, marks, test } from '../fixture'

// The reset `file` (the project `reset-file` of playwright.fixture.config.ts: one worker, so 1.spec.ts and then 2.spec.ts
// run on the same server). The tests of one file share the database; the first test of the next file gets a reset.
test.describe.configure({ mode: 'default' })

test('the first test of the file writes a note', async ({ server }) => {
    const owner = (await server.signInAs(ann)).id
    await server.records.create('notes/notes', { id: testId('reset-file'), title: 'Kept for the file', private: false, owner })
    marks.set('reset-file', server.url)
})

test('the next test of the same file still has the note', async ({ server }) => {
    expect(marks.get('reset-file')).toBe(server.url)
    expect(await server.records.get('notes/notes', testId('reset-file'))).toMatchObject({ title: 'Kept for the file' })
})
