import { testId } from '../test-id'
import { ann } from './example'
import { expect, test } from './fixture'

// What this file proves: `baseURL` is the worker's `server.url`, and a test writes and reads on that server. Both tests
// write a note with the same fixed id. With two workers they run at the same time, each on the server of its own worker;
// with one worker the reset between them removes the first note. Either way each test reads back its own title. It does
// not prove that two servers are apart: Playwright may run both tests on one worker. servers.spec.ts proves that (two
// servers in one test, a note on one is not on the other).
for (const name of ['one', 'two']) {
    test(`test ${name} writes the note of the fixed id on the server of its own worker`, async ({ server, baseURL }, testInfo) => {
        expect(baseURL).toBe(server.url)
        const owner = (await server.signInAs(ann)).id
        const title = `Worker ${testInfo.parallelIndex} test ${name}`
        await server.records.create('notes/notes', { id: testId('worker-note'), title, private: false, owner })
        expect(await server.records.get('notes/notes', testId('worker-note'))).toMatchObject({ title })
    })
}
