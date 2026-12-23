import { testId } from '../../test-id'
import { ann } from '../example'
import { expect, marks, test } from '../fixture'

// The reset `never` (the project `reset-never` of playwright.fixture.config.ts: one worker, so 1.spec.ts and then
// 2.spec.ts run on the same server). No test resets the server: the next file still has the note.
test('a test writes a note', async ({ server }) => {
    const owner = (await server.signInAs(ann)).id
    await server.records.create('notes/notes', { id: testId('reset-never'), title: 'Kept for the worker', private: false, owner })
    marks.set('reset-never', server.url)
})
