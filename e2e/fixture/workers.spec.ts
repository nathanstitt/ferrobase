import { testId } from '../test-id'
import { ann } from './example'
import { expect, test } from './fixture'

// Two workers run the tests of this file at the same time (`fullyParallel`, 2 workers), each on the server of its own
// worker. Both tests write a note with the same id: on one shared database the second write would be refused as a
// duplicate, and each test reads back its own title.
for (const name of ['one', 'two']) {
    test(`test ${name} writes the note of the fixed id on the server of its own worker`, async ({ server, baseURL }, testInfo) => {
        expect(baseURL).toBe(server.url)
        const owner = (await server.signInAs(ann)).id
        const title = `Worker ${testInfo.parallelIndex} test ${name}`
        await server.records.create('notes/notes', { id: testId('worker-note'), title, private: false, owner })
        expect(await server.records.get('notes/notes', testId('worker-note'))).toMatchObject({ title })
    })
}
