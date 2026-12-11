// `ferrobaseSearch` against the real server (1d spec section 16, "Client"), on the example's `notes`, whose titles have a
// search index. A second connection makes the changes; each test waits on the collection's changes, never on a time.

import { createCollection } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Proxy, startProxy } from '../../e2e/proxy.ts'
import { type Connection, connect, ferrobaseSearch, type Row } from '../src/index.ts'
import { connectAs, note, testId, untilChanged } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

type Frame = Record<string, unknown>

describe('ferrobaseSearch on the real server', () => {
    let server: TestServer
    let proxy: Proxy
    const connections: Connection[] = []
    let frames: Frame[] = []

    beforeEach(async () => {
        frames = []
        server = await startServer()
        proxy = await startProxy(Number(new URL(server.url).port))
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await proxy.close()
        await server.stop()
    })

    /** Called, and removed, at the next close of a socket of any connection. */
    const socketCloses: (() => void)[] = []

    /** A socket factory that records each frame that the client sends in `frames`, and calls `socketCloses` at a close. */
    function recording(url: string): WebSocket {
        const socket = new WebSocket(url)
        socket.addEventListener('close', () => {
            for (const resolve of socketCloses.splice(0)) {
                resolve()
            }
        })
        const send = socket.send.bind(socket)
        socket.send = (data) => {
            if (typeof data === 'string') {
                frames.push(JSON.parse(data) as Frame)
            }
            send(data)
        }
        return socket
    }

    // A connection of the user named `name`; with `throughProxy`, through the proxy that a test can cut.
    function open(name: string, throughProxy = false): Connection {
        const url = throughProxy ? `ws://127.0.0.1:${proxy.port}/ws` : server.wsUrl
        const connection = connectAs(server, testId(name), { url, webSocketFactory: recording })
        connections.push(connection)
        return connection
    }

    function search(connection: Connection, text: string, snippets?: readonly { field: 'title'; tokens: number }[]) {
        const options = { connection, package: 'notes', collection: schema.notes, text }
        return createCollection(ferrobaseSearch(snippets === undefined ? options : { ...options, snippets }))
    }

    const titles = (rows: readonly { title: string }[]) => rows.map((row) => row.title).sort()

    async function write(connection: Connection, rows: Row[]) {
        await connection.write(rows.map((row) => ({ op: 'insert' as const, collection: 'notes/notes', row })))
    }

    it('a_search_collection_shows_the_hits', async () => {
        await write(open('bob'), [note('n1', 'bob', { title: 'the quick fox' }), note('n2', 'bob', { title: 'a slow dog' })])
        const hits = search(open('alice'), 'fox')
        await hits.preload()
        expect(titles(hits.toArray)).toEqual(['the quick fox'])
    })

    it('a_row_enters_and_leaves_when_another_connection_edits_its_title', async () => {
        const bob = open('bob')
        await write(bob, [note('n1', 'bob', { title: 'a slow dog' })])
        const hits = search(open('alice'), 'fox')
        await hits.preload()
        expect(hits.size).toBe(0)
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { title: 'a quick fox' } }])
        await untilChanged([hits], () => hits.has(testId('n1')))
        expect(titles(hits.toArray)).toEqual(['a quick fox'])
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { title: 'a slow dog' } }])
        await untilChanged([hits], () => hits.size === 0)
    })

    it('utils_search_shows_no_empty_state_between_two_texts', async () => {
        await write(open('bob'), [note('n1', 'bob', { title: 'fox and dog' }), note('n2', 'bob', { title: 'only fox' }), note('n3', 'bob', { title: 'only dog' })])
        const hits = search(open('alice'), 'fox')
        await hits.preload()
        expect(titles(hits.toArray)).toEqual(['fox and dog', 'only fox'])
        const states: string[][] = []
        const watch = hits.subscribeChanges(() => states.push(titles(hits.toArray)))
        await hits.utils.search('dog')
        watch.unsubscribe()
        expect(titles(hits.toArray)).toEqual(['fox and dog', 'only dog'])
        expect(states).toEqual([['fox and dog', 'only dog']])
    })

    it('a_reconnect_keeps_the_rows_and_then_equals_a_new_snapshot', async () => {
        const bob = open('bob')
        await write(bob, [note('n1', 'bob', { title: 'first fox' })])
        const alice = open('alice', true)
        const hits = search(alice, 'fox')
        await hits.preload()
        const states: string[][] = []
        const watch = hits.subscribeChanges(() => states.push(titles(hits.toArray)))
        const closed = new Promise<void>((resolve) => socketCloses.push(resolve))
        proxy.hold()
        proxy.cut()
        await closed
        await write(bob, [note('n2', 'bob', { title: 'second fox' })])
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { title: 'first dog' } }])
        // While the socket is down, the rows stay.
        expect(titles(hits.toArray)).toEqual(['first fox'])
        proxy.release()
        await untilChanged([hits], () => titles(hits.toArray).join() === 'second fox')
        watch.unsubscribe()
        expect(states.every((state) => state.length > 0)).toBe(true)
        // A new search gives the same rows.
        const fresh = search(open('alice'), 'fox')
        await fresh.preload()
        expect(titles(fresh.toArray)).toEqual(titles(hits.toArray))
    })

    it('a_snippet_is_a_list_of_parts', async () => {
        await write(open('bob'), [note('n1', 'bob', { title: 'the quick brown fox jumps' })])
        const hits = search(open('alice'), 'fox', [{ field: 'title', tokens: 8 }])
        await hits.preload()
        const parts = hits.get(testId('n1'))?._snippets?.title
        expect(parts).toEqual(['the quick brown ', 'fox', ' jumps'])
    })

    it('a_text_with_no_term_sends_no_sub', async () => {
        const hits = search(open('alice'), '-fox')
        await hits.preload()
        expect(hits.status).toBe('ready')
        expect(hits.size).toBe(0)
        expect(frames.filter((frame) => frame.t === 'sub')).toEqual([])
    })

    it('a_private_note_of_another_user_with_the_word_is_not_in_the_collection', async () => {
        await write(open('bob'), [note('n1', 'bob', { title: 'a secret fox', private: true }), note('n2', 'bob', { title: 'a public fox' })])
        const hits = search(open('alice'), 'fox')
        await hits.preload()
        expect(titles(hits.toArray)).toEqual(['a public fox'])
        // Bob sees both.
        const own = search(open('bob'), 'fox')
        await own.preload()
        expect(titles(own.toArray)).toEqual(['a public fox', 'a secret fox'])
    })
})
