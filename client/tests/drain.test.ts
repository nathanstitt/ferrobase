// A delete that the server drains (`drain: true` on a `setNull` relation, README "A delete that nulls very many
// rows"): the server accepts the delete, answers with success, and deletes the row in a later commit. The test runs
// against the real server through the frame gate, so that each state of the client is between two known frames.

import { createLiveQueryCollection } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { type Connection, createFerrobaseCollection, type FerrobaseError } from '../src/index.ts'
import schema from './fixtures/drain/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { connectAs, mounted, testId, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const FOLDERS = 'drain/folders'
const LINKS = 'drain/links'

// The rows of one step. The folder has 5 links: two steps that null 2 links, and the last step with 1.
const CHUNK = 2
const LINK_NAMES = ['l1', 'l2', 'l3', 'l4', 'l5']

describe('a delete that the server drains', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeEach(async () => {
        server = await startServer({ drainChunkRows: CHUNK })
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('a delete that drains shows the row until its delete event', async () => {
        const writer = connectAs(server, testId('bob'))
        connections.push(writer)
        const folder = testId('inbox')
        await writer.write([
            { op: 'insert', collection: FOLDERS, row: { id: folder, name: 'inbox' } },
            ...LINK_NAMES.map((name) => ({ op: 'insert' as const, collection: LINKS, row: { id: testId(name), folder } })),
        ])

        const errors: FerrobaseError[] = []
        const gate = new FrameGate({ pass: (frame) => frame.t === 'pong' })
        const connection = connectAs(server, testId('alice'), { webSocketFactory: gate.factory, onProtocolError: (error) => errors.push(error) })
        connections.push(connection)
        const folders = createFerrobaseCollection({ connection, package: 'drain', collection: schema.folders })
        const links = createFerrobaseCollection({ connection, package: 'drain', collection: schema.links })
        const failures: unknown[] = []
        const shownFolders = mounted(createLiveQueryCollection((q) => q.from({ folder: folders })))
        const shownLinks = mounted(createLiveQueryCollection((q) => q.from({ link: links })))
        // Every frame goes through until the folder and its links are there.
        while (!(shownFolders.has(folder) && shownLinks.size === LINK_NAMES.length)) {
            await gate.next()
            gate.releaseAll()
            await new Promise((resolve) => setImmediate(resolve))
        }

        const deleted = folders.delete(folder)
        deleted.when('settled').catch((error: unknown) => failures.push(error))
        expect(shownFolders.has(folder)).toBe(false)

        // The server accepts the delete: the answer is success, and the commit of the answer has no delete of the folder.
        // The answer always comes before the frames of its commit (tests/frame-gate.ts, `flushUplink`).
        const answer = await gate.next((frame) => frame.t === 'writeResult')
        expect(answer.frame).toMatchObject({ ok: true })
        const accepted = (frame: Record<string, unknown>) => frame.t === 'commit' && frame.seq === answer.frame.seq
        await gate.next(accepted)
        const before = gate.releaseUntil(accepted)
        expect(before.filter((held) => held.frame.t === 'change' && held.frame.event === 'delete')).toEqual([])
        await deleted.when('settled')

        // The delete call is done and the folder is there again: the server has it until the last step.
        expect(shownFolders.has(folder)).toBe(true)
        expect(failures).toEqual([])

        // The steps: the links lose their folder, then the folder goes.
        const gone = (frame: Record<string, unknown>) => frame.t === 'change' && frame.event === 'delete' && frame.id === folder
        await gate.next(gone)
        const steps = gate.releaseUntil(gone)
        await waitFor(() => !shownFolders.has(folder), 'the folder to go with its delete event')
        expect(steps.filter((held) => held.frame.t === 'commit').length).toBeGreaterThanOrEqual(2)
        while (!shownLinks.toArray.every((link) => link.folder === null)) {
            await gate.next()
            gate.releaseAll()
            await new Promise((resolve) => setImmediate(resolve))
        }
        expect(shownLinks.size).toBe(LINK_NAMES.length)
        expect(errors).toEqual([])
        expect(failures).toEqual([])
        await shownFolders.cleanup()
        await shownLinks.cleanup()
    })
})
