// The facts about TanStack DB 1.0.0-rc.1.6 that `ferrobaseSearch` of part 1d depends on (spec
// docs/specs/2026-12-07-data-core-1d-fts-design.md, section 4.2, fact N4): a collection carries typed `utils` from its
// options, and its sync replaces all its rows in one transaction when the search text changes.
//
// The tests assert what the installed release candidate does, so that a later release candidate shows each change.

import { createCollection } from '@tanstack/db'
import { describe, expect, expectTypeOf, it } from 'vitest'

interface Hit {
    id: string
    title: string
}

/** The rows of the model server. */
const TABLE: Hit[] = [
    { id: 'r1', title: 'red fox' },
    { id: 'r2', title: 'red hen' },
    { id: 'r3', title: 'blue fox' },
    { id: 'r4', title: 'blue hen' },
    { id: 'r5', title: 'green owl' },
]

/** The model server's answer: the rows whose title holds the text as a word. */
function answer(text: string): Hit[] {
    return TABLE.filter((row) => row.title.split(' ').includes(text))
}

interface SearchUtils {
    search: (text: string) => Promise<void>
}

/** One change that a `subscribeChanges` listener got, and the size of the collection in the listener. */
interface Seen {
    changes: { type: string; key: string }[]
    size: number
}

/**
 * A search collection over the model server. `utils.search(text)` asks the server, and the test answers each request
 * with `respond()`, in the order it chooses. An answer for a text that is not the last text asked is dropped; the
 * answer for the last text replaces the rows (a `delete` for each held key, an `insert` for each new row, in one
 * transaction) and resolves every promise of `search` that waits.
 */
function searchCollection(id: string) {
    interface Run {
        begin: () => void
        write: (message: { type: 'insert'; value: Hit } | { type: 'delete'; key: string }) => void
        commit: () => unknown
        held: Set<string>
        wanted: string | undefined
        waiting: (() => void)[]
    }
    const requests: { text: string; run: Run }[] = []
    let current: Run | undefined
    let syncRuns = 0
    let cleanups = 0
    const respond = (index: number) => {
        const request = requests[index]
        if (request === undefined) {
            throw new Error(`no request ${index}`)
        }
        const { text, run } = request
        if (run !== current || text !== run.wanted) {
            return
        }
        const rows = answer(text)
        run.begin()
        for (const key of run.held) {
            run.write({ type: 'delete', key })
        }
        for (const value of rows) {
            run.write({ type: 'insert', value })
        }
        run.commit()
        run.held = new Set(rows.map((row) => row.id))
        for (const resolve of run.waiting.splice(0)) {
            resolve()
        }
    }
    const utils: SearchUtils = {
        search: (text) =>
            new Promise<void>((resolve, reject) => {
                if (current === undefined) {
                    reject(new Error('no sync runs'))
                    return
                }
                current.wanted = text
                current.waiting.push(resolve)
                requests.push({ text, run: current })
            }),
    }
    const collection = createCollection<Hit, string, SearchUtils>({
        id,
        getKey: (row) => row.id,
        sync: {
            sync: ({ begin, write, commit, markReady }) => {
                syncRuns += 1
                const run: Run = { begin, write, commit, held: new Set(), wanted: undefined, waiting: [] }
                current = run
                begin()
                commit()
                markReady()
                return () => {
                    cleanups += 1
                    if (current === run) {
                        current = undefined
                    }
                }
            },
        },
        utils,
    })
    /** Records each batch that a new `subscribeChanges` listener gets, with the rows of the start when `initial`. */
    const listen = (initial: boolean) => {
        const seen: Seen[] = []
        const subscription = collection.subscribeChanges(
            (changes) => {
                seen.push({ changes: changes.map((change) => ({ type: change.type, key: String(change.key) })), size: collection.size })
            },
            { includeInitialState: initial }
        )
        return { seen, subscription }
    }
    const counts = () => ({ syncRuns, cleanups })
    return { collection, utils, respond, listen, counts }
}

function ids(rows: Hit[]): string[] {
    return rows.map((row) => row.id).sort()
}

describe('fact N4: a collection with utils whose sync replaces its rows', () => {
    it('the_options_can_carry_utils_with_their_type', async () => {
        const { collection, utils, respond } = searchCollection('n4-utils')
        expectTypeOf(collection.utils.search).toEqualTypeOf<(text: string) => Promise<void>>()
        // The collection keeps the object of the options.
        expect(collection.utils).toBe(utils)
        await collection.preload()
        const done = collection.utils.search('fox')
        respond(0)
        await done
        expect(ids(collection.toArray)).toEqual(['r1', 'r3'])
    })

    it('a_sync_can_replace_all_rows_in_one_transaction_after_ready', async () => {
        const { collection, utils, respond, listen } = searchCollection('n4-replace')
        await collection.preload()
        expect(collection.isReady()).toBe(true)
        const first = utils.search('red')
        respond(0)
        await first
        expect(ids(collection.toArray)).toEqual(['r1', 'r2'])
        const full = listen(true)
        // `red` holds r1 and r2; `fox` holds r1 and r3: r1 is deleted and inserted again with the same value in the
        // transaction.
        const second = utils.search('fox')
        respond(1)
        await second
        full.subscription.unsubscribe()
        expect(ids(collection.toArray)).toEqual(['r1', 'r3'])
        // One batch for the replacement, with the size after it, never 0; r1, with an equal value, is not in it.
        expect(full.seen).toEqual([
            {
                changes: [
                    { type: 'insert', key: 'r1' },
                    { type: 'insert', key: 'r2' },
                ],
                size: 2,
            },
            {
                changes: [
                    { type: 'delete', key: 'r2' },
                    { type: 'insert', key: 'r3' },
                ],
                size: 2,
            },
        ])
    })

    it('utils_can_reach_the_running_sync', async () => {
        const { collection, utils, respond, listen } = searchCollection('n4-latest')
        await collection.preload()
        const { seen, subscription } = listen(true)
        const first = utils.search('green').then(() => ids(collection.toArray))
        const second = utils.search('hen')
        // The server answers the first text first: the adapter drops it, as it is no longer the text asked.
        respond(0)
        expect(collection.size).toBe(0)
        respond(1)
        // The first promise resolves with the rows of the second text.
        expect(await first).toEqual(['r2', 'r4'])
        await second
        subscription.unsubscribe()
        expect(ids(collection.toArray)).toEqual(['r2', 'r4'])
        const keys = seen.flatMap((batch) => batch.changes.map((change) => change.key))
        expect(keys).not.toContain('r5')
        // The initial state of an empty collection is one empty batch; then one batch for the second text only.
        expect(seen).toEqual([
            { changes: [], size: 0 },
            {
                changes: [
                    { type: 'insert', key: 'r2' },
                    { type: 'insert', key: 'r4' },
                ],
                size: 2,
            },
        ])
    })

    it('cleanup_and_preload_start_the_sync_again', async () => {
        const { collection, utils, respond, counts } = searchCollection('n4-restart')
        await collection.preload()
        const first = utils.search('owl')
        respond(0)
        await first
        expect(ids(collection.toArray)).toEqual(['r5'])
        await collection.cleanup()
        expect(counts()).toEqual({ syncRuns: 1, cleanups: 1 })
        expect(collection.status).toBe('cleaned-up')
        expect(collection.size).toBe(0)
        // With no running sync the adapter refuses.
        await expect(utils.search('owl')).rejects.toThrow('no sync runs')
        await collection.preload()
        expect(counts()).toEqual({ syncRuns: 2, cleanups: 1 })
        const again = utils.search('blue')
        // The rejected request made no entry: the new request is index 1.
        respond(1)
        await again
        expect(ids(collection.toArray)).toEqual(['r3', 'r4'])
    })
})
