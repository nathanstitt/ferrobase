// `ferrobaseSearch` on a fake socket (1d spec sections 8, 10.3 and 11): the `sub` that it sends, the rows that it shows,
// `utils.search` and `utils.ignored`, the checks before a frame, and the errors. Each wait is on a frame, a row, a status
// or a promise; the fake clock only lets the connection's own timers run.

import { readFileSync } from 'node:fs'
import { createCollection, MissingDeleteHandlerError, MissingInsertHandlerError, MissingUpdateHandlerError } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, FerrobaseError, type FerrobaseSearchOptions, ferrobaseSearch, hasTerm, RECONNECT_DELAYS_MS } from '../src/index.ts'
import type { Row } from '../src/protocol.ts'
import { bool, collection, defineSchema, eq, json, text } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const app = defineSchema({
    notes: collection({
        fields: { title: text({ required: true }), body: text(), archived: bool({ required: true }), data: json() },
        search: { fields: ['title', 'body'] },
    }),
})

interface FixtureRow {
    text: string
    hasTerm?: boolean
}

/** A row without the virtual properties (`$key`, `$origin`, ...) that TanStack DB adds to each row that it gives out. */
function plain(row: object | undefined): object | undefined {
    return row === undefined ? undefined : Object.fromEntries(Object.entries(row).filter(([name]) => !name.startsWith('$')))
}

function hit(name: string, title = 'the fox', extra: Partial<Row> = {}): Row {
    return { id: testId(name), title, body: null, archived: false, data: null, _version: 1, ...extra }
}

type Frame = Record<string, unknown>

/** Options of a search of `app.notes` with snippets of either field. */
type Options = Partial<FerrobaseSearchOptions<typeof app.notes, 'title' | 'body'>>

describe('has_term', () => {
    it('has_term_agrees_with_the_fixture', () => {
        const fixture = JSON.parse(readFileSync(new URL('../../crates/ferrobase-data/tests/fixtures/search-texts.json', import.meta.url), 'utf8')) as FixtureRow[]
        const rows = fixture.filter((row) => row.hasTerm !== undefined)
        expect(rows.length).toBeGreaterThan(10)
        for (const row of rows) {
            expect(hasTerm(row.text), JSON.stringify(row.text)).toBe(row.hasTerm)
        }
        // An emoji is a term (spec 8.2: a token of `words` and `english`).
        expect(hasTerm('🦊')).toBe(true)
        expect(hasTerm('-🦊')).toBe(false)
    })
})

describe('ferrobaseSearch on a fake socket', () => {
    const connections: Connection[] = []

    beforeEach(() => {
        vi.useFakeTimers()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        return { connection, socket }
    }

    const flush = () => vi.advanceTimersByTimeAsync(0)
    const sent = (socket: FakeSocket) => socket.frames() as Frame[]
    const subs = (socket: FakeSocket) => sent(socket).filter((frame) => frame.t === 'sub')
    const unsubs = (socket: FakeSocket) => sent(socket).filter((frame) => frame.t === 'unsub')
    const shown = (rows: readonly object[]) => rows.map((row) => plain(row))

    /** A search collection for `text` on a ready socket; `preloaded` settles at the first ready. */
    async function searching(text: string, options: Options = {}) {
        const { connection, socket } = openFake()
        const collection = createCollection(ferrobaseSearch({ connection, package: 'demo', collection: app.notes, text, ...options }))
        const batches: { changes: { type: string; key: string }[]; size: number }[] = []
        collection.subscribeChanges((changes) => batches.push({ changes: changes.map((change) => ({ type: change.type, key: String(change.key) })), size: collection.size }))
        const preloaded = collection.preload()
        socket(0).fireOpen()
        socket(0).receive(ready(0))
        await flush()
        return { connection, socket, collection, batches, preloaded }
    }

    /** The snapshot of the `index`-th `sub` of socket 0. */
    function answer(socket: FakeSocket, index: number, rows: Row[], extra: Frame = {}) {
        socket.receive({ t: 'snapshot', sub: subs(socket)[index]?.id, rows, seq: 3, ...extra })
    }

    it('the_first_sub_carries_the_options_and_the_defaults', async () => {
        const { socket } = await searching('quick fo', {
            prefix: true,
            fields: ['title'],
            snippets: [{ field: 'body', tokens: 16 }],
            where: (n) => eq(n.archived, false),
        })
        expect(subs(socket(0))).toEqual([
            {
                t: 'sub',
                id: subs(socket(0))[0]?.id,
                collection: 'demo/notes',
                where: { archived: { _eq: false } },
                search: { text: 'quick fo', prefix: true, fields: ['title'], snippets: [{ field: 'body', tokens: 16 }] },
                orderBy: [{ field: 'id', direction: 'desc', nulls: 'last' }],
                limit: 50,
            },
        ])
        // With none of the options: no `where`, and `search` has the text only.
        const other = await searching('fox', { orderBy: [{ field: 'title', direction: 'asc' }], limit: 5 })
        expect(subs(other.socket(0))[0]).toMatchObject({ where: null, search: { text: 'fox' }, orderBy: [{ field: 'title', direction: 'asc', nulls: 'last' }], limit: 5 })
    })

    it('the_rows_of_the_snapshot_are_the_rows_and_changes_apply', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        expect(collection.status).toBe('loading')
        answer(socket(0), 0, [hit('n1'), hit('n2')])
        await preloaded
        expect(collection.status).toBe('ready')
        expect(shown(collection.toArray)).toEqual([hit('n1'), hit('n2')])
        const sub = subs(socket(0))[0]?.id
        socket(0).receive({ t: 'change', sub, seq: 4, event: 'insert', row: hit('n3') })
        socket(0).receive({ t: 'change', sub, seq: 4, event: 'update', row: hit('n1', 'a fox', { _version: 2 }) })
        socket(0).receive({ t: 'change', sub, seq: 4, event: 'delete', id: testId('n2') })
        socket(0).receive({ t: 'commit', seq: 4 })
        expect(plain(collection.get(testId('n1')))).toEqual(hit('n1', 'a fox', { _version: 2 }))
        expect(collection.has(testId('n2'))).toBe(false)
        expect(plain(collection.get(testId('n3')))).toEqual(hit('n3'))
    })

    it('utils_search_replaces_the_rows_in_one_transaction_and_then_unsubscribes_the_old_text', async () => {
        const { socket, collection, batches, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1'), hit('n2')])
        await preloaded
        const before = batches.length
        const done = collection.utils.search('dog')
        expect(subs(socket(0))).toHaveLength(2)
        expect(subs(socket(0))[1]).toMatchObject({ search: { text: 'dog' } })
        expect(unsubs(socket(0))).toEqual([])
        answer(socket(0), 1, [hit('n2'), hit('n3', 'a dog')])
        await done
        const between = batches.slice(before)
        expect(between).toEqual([
            {
                changes: [
                    { type: 'delete', key: testId('n1') },
                    { type: 'insert', key: testId('n3') },
                ],
                size: 2,
            },
        ])
        expect(batches.every((batch) => batch.size > 0)).toBe(true)
        // The new `sub` went out before the `unsub` of the old one.
        const log = sent(socket(0))
        const newSub = log.findIndex((frame) => frame.t === 'sub' && frame.id === subs(socket(0))[1]?.id)
        const oldUnsub = log.findIndex((frame) => frame.t === 'unsub' && frame.id === subs(socket(0))[0]?.id)
        expect(newSub).toBeGreaterThanOrEqual(0)
        expect(oldUnsub).toBeGreaterThan(newSub)
        expect(shown(collection.toArray)).toEqual([hit('n2'), hit('n3', 'a dog')])
    })

    it('a_second_call_before_the_first_answer_wins', async () => {
        const { socket, collection, batches, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const order: string[] = []
        const first = collection.utils.search('dog').then(() => order.push('first'))
        const second = collection.utils.search('cat').then(() => order.push('second'))
        const [, dogSub, catSub] = subs(socket(0))
        expect(dogSub).toMatchObject({ search: { text: 'dog' } })
        expect(catSub).toMatchObject({ search: { text: 'cat' } })
        // The subscription of the replaced text ends at once.
        expect(unsubs(socket(0)).map((frame) => frame.id)).toEqual([dogSub?.id])
        socket(0).receive({ t: 'snapshot', sub: dogSub?.id, rows: [hit('d1', 'dog')], seq: 3 })
        await flush()
        expect(order).toEqual([])
        socket(0).receive({ t: 'snapshot', sub: catSub?.id, rows: [hit('c1', 'cat')], seq: 3 })
        await Promise.all([first, second])
        expect(order.sort()).toEqual(['first', 'second'])
        expect(shown(collection.toArray)).toEqual([hit('c1', 'cat')])
        expect(batches.some((batch) => batch.changes.some((change) => change.key === testId('d1')))).toBe(false)
    })

    it('an_earlier_call_rejects_when_the_newest_text_is_refused', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const first = collection.utils.search('dog')
        const second = collection.utils.search('cat')
        socket(0).receive({ t: 'error', code: 'storage', message: 'the disk failed', id: subs(socket(0))[2]?.id })
        const isStorage = (error: unknown) => error instanceof FerrobaseError && error.code === 'storage'
        await expect(first).rejects.toSatisfy(isStorage)
        await expect(second).rejects.toSatisfy(isStorage)
        expect(shown(collection.toArray)).toEqual([hit('n1')])
    })

    it('utils_ignored_gives_the_ignored_terms_of_the_shown_rows', async () => {
        const { socket, collection, preloaded } = await searching('fox zz')
        expect(collection.utils.ignored()).toEqual([])
        answer(socket(0), 0, [hit('n1')], { ignored: ['zz'] })
        await preloaded
        expect(collection.utils.ignored()).toEqual(['zz'])
        const done = collection.utils.search('fox')
        // The rows of the old text are still shown: so are their ignored terms.
        expect(collection.utils.ignored()).toEqual(['zz'])
        answer(socket(0), 1, [hit('n1')])
        await done
        expect(collection.utils.ignored()).toEqual([])
    })

    it('a_text_with_no_term_sends_no_sub', async () => {
        const empty = await searching('-fox')
        await empty.preloaded
        expect(subs(empty.socket(0))).toEqual([])
        expect(empty.collection.status).toBe('ready')
        expect(empty.collection.size).toBe(0)
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        await collection.utils.search('  ')
        expect(subs(socket(0))).toHaveLength(1)
        expect(unsubs(socket(0)).map((frame) => frame.id)).toEqual([subs(socket(0))[0]?.id])
        expect(collection.size).toBe(0)
    })

    it('a_refused_new_text_rejects_and_keeps_the_rows', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const done = collection.utils.search('dog')
        socket(0).receive({ t: 'error', code: 'storage', message: 'the disk failed', id: subs(socket(0))[1]?.id })
        await expect(done).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'storage')
        expect(shown(collection.toArray)).toEqual([hit('n1')])
        expect(unsubs(socket(0))).toEqual([])
        // The old subscription is still live.
        socket(0).receive({ t: 'change', sub: subs(socket(0))[0]?.id, seq: 4, event: 'insert', row: hit('n2') })
        expect(collection.has(testId('n2'))).toBe(true)
    })

    it('a_refused_first_sub_is_the_status_error', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        socket(0).receive({ t: 'error', code: 'invalid_search', message: 'invalid search: the collection "demo/notes" has no search index', id: subs(socket(0))[0]?.id })
        await expect(preloaded).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_search')
        expect(collection.status).toBe('error')
    })

    it('a_close_while_the_first_text_waits_ends_the_load_with_no_rows_and_no_error', async () => {
        // 2c spec correction 32 (1d spec 21.3): `close()` ends a `sub` with no first answer with `closed`; the load ends
        // quietly, so that a mounted live query logs nothing.
        const { connection, collection, preloaded } = await searching('fox')
        connection.close()
        await preloaded
        expect({ status: collection.status, size: collection.size }).toEqual({ status: 'ready', size: 0 })
    })

    it('a_close_while_a_later_text_waits_rejects_its_call_with_closed_and_keeps_the_rows', async () => {
        const { connection, socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const done = collection.utils.search('dog')
        connection.close()
        await expect(done).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'closed')
        expect({ status: collection.status, rows: shown(collection.toArray) }).toEqual({ status: 'ready', rows: [hit('n1')] })
    })

    it('an_error_after_ready_goes_to_health_and_the_rows_stay', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'the search reads too many rows; narrow the search', id: subs(socket(0))[0]?.id, limit: 'search' })
        expect(collection.status).toBe('ready')
        expect(collection.health.failureReason).toMatchObject({ code: 'too_many_rows', message: 'the search reads too many rows; narrow the search' })
        // The cause is the server's error, with its limit.
        expect(collection.health.failureReason?.errors[0]?.cause).toMatchObject({ code: 'too_many_rows', limit: 'search' })
        expect(shown(collection.toArray)).toEqual([hit('n1')])
    })

    it('the_health_recovers_at_the_next_good_snapshot_and_a_second_refusal_does_not_stack', async () => {
        const overBudget = { t: 'error', code: 'too_many_rows', message: 'the search reads too many rows; narrow the search', limit: 'search' }
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        socket(0).receive({ ...overBudget, id: subs(socket(0))[0]?.id })
        expect(collection.health.failureReason).toMatchObject({ code: 'too_many_rows' })
        const done = collection.utils.search('fox quick')
        answer(socket(0), 1, [hit('n2', 'the quick fox')])
        await done
        expect(collection.health.failureReason).toBeNull()
        // Another error of the new text is the one failure; the old one does not come back.
        socket(0).receive({ t: 'error', code: 'storage', message: 'the disk failed', id: subs(socket(0))[1]?.id })
        expect(collection.health.failureReason?.errors.map((failure) => (failure.cause as FerrobaseError).code)).toEqual(['storage'])
        // A text with no term also ends the problem: no search runs.
        await collection.utils.search('')
        expect(collection.health.failureReason).toBeNull()
        expect(collection.status).toBe('ready')
    })

    it('a_search_over_the_budget_rejects_with_too_many_rows_and_is_not_sent_again', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const done = collection.utils.search('many')
        socket(0).receive({
            t: 'error',
            code: 'too_many_rows',
            message: 'the search reads too many rows; narrow the search',
            id: subs(socket(0))[1]?.id,
            limit: 'search',
        })
        await expect(done).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'too_many_rows' && error.message === 'the search reads too many rows; narrow the search'
        )
        expect(shown(collection.toArray)).toEqual([hit('n1')])
        await vi.advanceTimersByTimeAsync(60_000)
        expect(subs(socket(0)).filter((frame) => (frame.search as { text?: string } | undefined)?.text === 'many')).toHaveLength(1)
    })

    it('the_checks_throw_invalid_search_before_a_frame_is_sent', async () => {
        const secret = 'secretword'
        const { connection, socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const make = (options: Options) => () =>
            ferrobaseSearch({ connection, package: 'demo', collection: app.notes, text: secret, ...options })
        const cases: [string, () => unknown][] = [
            ['257 bytes', make({ text: `${secret}${'é'.repeat(124)}` })],
            ['a NUL', make({ text: `${secret}\u0000` })],
            ['fields: []', make({ fields: [] as unknown as ['title'] })],
            ['a field that is not in the index', make({ fields: ['archived' as 'title'] })],
            ['a field two times', make({ fields: ['title', 'title'] })],
            ['3 snippets', make({ snippets: [{ field: 'title', tokens: 4 }, { field: 'body', tokens: 4 }, { field: 'title', tokens: 4 }] })],
            ['a snippet of a field that is not in the index', make({ snippets: [{ field: 'archived' as 'title', tokens: 4 }] })],
            ['a snippet field two times', make({ snippets: [{ field: 'title', tokens: 4 }, { field: 'title', tokens: 8 }] })],
            ['tokens 0', make({ snippets: [{ field: 'title', tokens: 0 }] })],
            ['tokens 65', make({ snippets: [{ field: 'title', tokens: 65 }] })],
            ['tokens 1.5', make({ snippets: [{ field: 'title', tokens: 1.5 }] })],
            ['limit 0', make({ limit: 0 })],
            ['limit 1001', make({ limit: 1001 })],
            ['the text of utils.search', () => collection.utils.search(`${secret}\u0000`)],
            // The server reads the frame as UTF-8: a lone surrogate is not text, and it would answer `invalid_message`.
            ['a lone high surrogate', make({ text: `${secret}\ud83e` })],
            ['a lone low surrogate in utils.search', () => collection.utils.search(`${secret}\udc00`)],
        ]
        expect(new TextEncoder().encode(`${secret}${'é'.repeat(124)}`).length).toBe(258)
        for (const [name, call] of cases) {
            let thrown: unknown
            try {
                call()
            } catch (error) {
                thrown = error
            }
            expect(thrown, name).toBeInstanceOf(FerrobaseError)
            expect((thrown as FerrobaseError).code, name).toBe('invalid_search')
            expect((thrown as FerrobaseError).message, name).not.toContain(secret)
        }
        // A surrogate pair is one character: the text is valid.
        expect(make({ text: 'fox 🦊' })).not.toThrow()
        expect(subs(socket(0))).toHaveLength(1)
    })

    it('a_write_throws', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        expect(() => collection.insert(hit('n9') as never)).toThrow(MissingInsertHandlerError)
        expect(() => collection.update(testId('n1'), (draft) => Object.assign(draft, { title: 'x' }))).toThrow(MissingUpdateHandlerError)
        expect(() => collection.delete(testId('n1'))).toThrow(MissingDeleteHandlerError)
    })

    it('a_reconnect_snapshot_replaces_the_rows_by_a_diff', async () => {
        const { socket, collection, batches, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1'), hit('n2')])
        await preloaded
        const before = batches.length
        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync((RECONNECT_DELAYS_MS[0] ?? 0) * 2)
        socket(1).fireOpen()
        socket(1).receive(ready(5))
        await flush()
        const again = subs(socket(1))
        expect(again).toHaveLength(1)
        expect(again[0]).toMatchObject({ search: { text: 'fox' }, limit: 50 })
        expect(again[0]).not.toHaveProperty('since')
        socket(1).receive({ t: 'snapshot', sub: again[0]?.id, rows: [hit('n2'), hit('n3')], seq: 6 })
        expect(batches.slice(before)).toEqual([
            {
                changes: [
                    { type: 'delete', key: testId('n1') },
                    { type: 'insert', key: testId('n3') },
                ],
                size: 2,
            },
        ])
        expect(shown(collection.toArray)).toEqual([hit('n2'), hit('n3')])
    })

    /** The subscriptions that socket 0 holds on the server: each `sub` with no `unsub` after it. */
    function held(socket: FakeSocket): unknown[] {
        const ended = new Set(unsubs(socket).map((frame) => frame.id))
        return subs(socket)
            .map((frame) => frame.id)
            .filter((id) => !ended.has(id))
    }

    it('cleanup_ends_the_current_and_the_pending_subscription', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const waiting = collection.utils.search('dog')
        expect(held(socket(0))).toHaveLength(2)
        await collection.cleanup()
        await expect(waiting).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
        expect(unsubs(socket(0)).map((frame) => frame.id).sort()).toEqual(subs(socket(0)).map((frame) => frame.id).sort())
        expect(held(socket(0))).toEqual([])
    })

    it('a_sync_after_cleanup_starts_with_the_last_text_of_utils_search', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const done = collection.utils.search('dog')
        answer(socket(0), 1, [hit('d1', 'a dog')])
        await done
        await collection.cleanup()
        expect(held(socket(0))).toEqual([])
        const again = collection.preload()
        await flush()
        expect(subs(socket(0))).toHaveLength(3)
        expect(subs(socket(0))[2]).toMatchObject({ search: { text: 'dog' } })
        answer(socket(0), 2, [hit('d1', 'a dog')])
        await again
        expect(shown(collection.toArray)).toEqual([hit('d1', 'a dog')])
    })

    it('a_text_with_no_term_while_a_text_is_pending_ends_both_and_shows_no_row', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const order: string[] = []
        const dog = collection.utils.search('dog').then(() => order.push('dog'))
        const none = collection.utils.search('-dog').then(() => order.push('none'))
        await Promise.all([dog, none])
        expect(order).toEqual(['dog', 'none'])
        expect(subs(socket(0))).toHaveLength(2)
        expect(held(socket(0))).toEqual([])
        expect(collection.size).toBe(0)
        // A late snapshot of the ended text changes nothing.
        answer(socket(0), 1, [hit('d1', 'a dog')])
        await flush()
        expect(collection.size).toBe(0)
    })

    it('a_reconnect_after_utils_search_sends_only_the_current_text', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const done = collection.utils.search('dog')
        answer(socket(0), 1, [hit('d1', 'a dog')])
        await done
        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync((RECONNECT_DELAYS_MS[0] ?? 0) * 2)
        socket(1).fireOpen()
        socket(1).receive(ready(5))
        await flush()
        const again = subs(socket(1))
        expect(again).toHaveLength(1)
        expect(again[0]).toMatchObject({ search: { text: 'dog' } })
    })

    it('three_quick_calls_whose_answers_come_out_of_order_show_the_last_text', async () => {
        const { socket, collection, preloaded } = await searching('fox')
        answer(socket(0), 0, [hit('n1')])
        await preloaded
        const order: string[] = []
        const calls = ['ant', 'bee', 'cat'].map((text) => collection.utils.search(text).then(() => order.push(text)))
        const [, ant, bee, cat] = subs(socket(0))
        expect([ant, bee, cat].map((frame) => (frame?.search as { text?: string } | undefined)?.text)).toEqual(['ant', 'bee', 'cat'])
        // The replaced texts end at once; the shown text ends after the newest snapshot.
        expect(held(socket(0))).toEqual([subs(socket(0))[0]?.id, cat?.id])
        answer(socket(0), 2, [hit('b1', 'a bee')])
        await flush()
        expect(order).toEqual([])
        expect(shown(collection.toArray)).toEqual([hit('n1')])
        answer(socket(0), 3, [hit('c1', 'a cat')])
        await Promise.all(calls)
        expect(order).toEqual(['ant', 'bee', 'cat'])
        expect(shown(collection.toArray)).toEqual([hit('c1', 'a cat')])
        answer(socket(0), 1, [hit('a1', 'an ant')])
        await flush()
        expect(shown(collection.toArray)).toEqual([hit('c1', 'a cat')])
        expect(held(socket(0))).toEqual([cat?.id])
    })
})
