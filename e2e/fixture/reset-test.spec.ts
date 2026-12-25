import { testId } from '../test-id'
import { ann } from './example'
import { expect, marks, test } from './fixture'

// The reset `test` (the default): the server is put back at its seed before each test. The two tests run in order on one
// worker (the mode `default` of this group; the config is `fullyParallel`), so the second test has the server of the
// first one: the same URL, and not the note that the first one wrote.
test.describe.configure({ mode: 'default' })

test('the first test writes a note', async ({ server }) => {
    const owner = (await server.signInAs(ann)).id
    await server.records.create('notes/notes', { id: testId('reset-test'), title: 'Left by the first test', private: false, owner })
    marks.set('reset-test', server.url)
})

test('the next test of the worker has the same server, reset to its seed', async ({ server }) => {
    expect(marks.get('reset-test')).toBe(server.url)
    expect(await server.records.get('notes/notes', testId('reset-test'))).toBeNull()
    // The seed is back: its user signs in.
    expect((await server.signInAs(ann)).id).toMatch(/^[0-9A-Z]{26}$/)
})
