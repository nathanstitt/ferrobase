// The contract of the local Yjs store (2d spec sections 13.1 and 13.4) over a `QueueStorage`. It runs against the
// memory and SQL storages in yjs-store.test.ts, and against IndexedDB in three browsers (e2e/storage/yjs-store.spec.ts).
// This module imports nothing from vitest.

import * as Y from 'yjs'
import { createYjsStore, type YjsStore } from '../src/yjs/store.ts'
import { check, type ContractCase, same } from './queue-contract.ts'
import type { QueueScope, QueueStorage, QueueStore } from '../src/queue-storage.ts'

const ID = '01J00000000000000000000D01'
const OTHER = '01J00000000000000000000D02'
const NONE = new Uint8Array(0)

/** The update that inserts `content` at the end of the text `t` of a doc with the client id `client`, after `base`. */
export function stateOf(client: number, content: string, base?: Uint8Array): Uint8Array {
    const doc = new Y.Doc()
    doc.clientID = client
    if (base !== undefined) Y.applyUpdate(doc, base)
    const text = doc.getText('t')
    text.insert(text.length, content)
    return Y.encodeStateAsUpdate(doc)
}

export function textOf(state: Uint8Array): string {
    const doc = new Y.Doc()
    Y.applyUpdate(doc, state)
    return doc.getText('t').toString()
}

async function open(storage: QueueStorage, scope: QueueScope, owner = 'a'): Promise<{ queue: QueueStore; store: YjsStore }> {
    const queue = await storage.open(scope, owner)
    return { queue, store: createYjsStore(queue.documents) }
}

const listed = async (store: YjsStore) => (await store.recoverable()).map((each) => [each.id, each.kind, textOf(each.state)])

export const STORE_CONTRACT: ContractCase[] = [
    {
        name: 'save and load give the state and the unacknowledged updates; an unknown id gives null',
        async run(tools) {
            const { store } = await open(tools.storage(), { server: tools.server(), user: 'alice' })
            same(await store.load(ID), null, 'an unknown id')
            await store.save(ID, stateOf(1, 'one'), new Uint8Array([1, 2, 3]))
            const found = await store.load(ID)
            check(found !== null, 'the saved document is there')
            same([textOf(found.state), Array.from(found.unacked), found.kind], ['one', [1, 2, 3], 'live'], 'the entry')
        },
    },
    {
        name: 'a save merges the state with the stored one, so that a second writer drops nothing',
        async run(tools) {
            const { store } = await open(tools.storage(), { server: tools.server(), user: 'alice' })
            await store.save(ID, stateOf(1, 'one'), new Uint8Array([1]))
            await store.save(ID, stateOf(2, 'two'), NONE)
            const found = await store.load(ID)
            check(found !== null, 'the document is there')
            const text = textOf(found.state)
            check(text.includes('one') && text.includes('two'), `both writes: ${text}`)
            same(found.unacked.length, 0, 'the unacknowledged updates of the last save')
        },
    },
    {
        name: 'load compacts an entry: deleted content goes',
        async run(tools) {
            const { queue, store } = await open(tools.storage(), { server: tools.server(), user: 'alice' })
            const doc = new Y.Doc()
            doc.clientID = 1
            doc.getText('t').insert(0, 'x'.repeat(2000))
            await store.save(ID, Y.encodeStateAsUpdate(doc), NONE)
            doc.getText('t').delete(0, 2000)
            await store.save(ID, Y.encodeStateAsUpdate(doc), NONE)
            const before = (await queue.documents.get(ID))?.state.length ?? 0
            check(before > 2000, `a merge keeps the deleted content: ${before} bytes`)
            await store.load(ID)
            const after = (await queue.documents.get(ID))?.state.length ?? 0
            check(after > 0 && after < 100, `the stored entry is compacted: ${after} bytes`)
        },
    },
    {
        name: 'a gone document is listed until a discard; a save keeps the mark and a revive ends it',
        async run(tools) {
            const { store } = await open(tools.storage(), { server: tools.server(), user: 'alice' })
            await store.save(OTHER, stateOf(1, 'live'), NONE)
            await store.markGone(ID, stateOf(1, 'lost'), NONE)
            same(await listed(store), [[ID, 'gone', 'lost']], 'the list')
            await store.save(ID, stateOf(1, 'lost'), NONE)
            same((await store.load(ID))?.kind, 'gone', 'the kind after a save')
            await store.revive(ID)
            same([(await store.load(ID))?.kind, await listed(store)], ['live', []], 'after a revive')
            await store.markGone(ID, stateOf(1, 'lost'), NONE)
            await store.discard(ID)
            same([await store.load(ID), await listed(store)], [null, []], 'after a discard')
            check((await store.load(OTHER)) !== null, 'the discard keeps the other entry')
        },
    },
    {
        name: 'a_refused_entry_is_not_a_gone_entry',
        async run(tools) {
            const scope = { server: tools.server(), user: 'alice' }
            const first = await open(tools.storage(), scope)
            await first.store.markRefused(ID, stateOf(1, 'bad'), new Uint8Array([1]))
            await first.store.markGone(OTHER, stateOf(1, 'lost'), NONE)
            const both = [
                [ID, 'refused', 'bad'],
                [OTHER, 'gone', 'lost'],
            ]
            same([(await first.store.load(ID))?.kind, (await first.store.load(OTHER))?.kind], ['refused', 'gone'], 'the kinds')
            same(await listed(first.store), both, 'the list')
            // A save, a revive or a gone answer of another writer keeps the mark.
            await first.store.save(ID, stateOf(1, 'bad'), NONE)
            await first.store.revive(ID)
            await first.store.markGone(ID, stateOf(1, 'bad'), NONE)
            first.queue.close()
            const second = await open(tools.storage(), scope, 'b')
            same(await listed(second.store), both, 'the list of a later store')
            await second.store.discard(ID)
            same([await second.store.load(ID), await listed(second.store)], [null, [[OTHER, 'gone', 'lost']]], 'after a discard')
        },
    },
    {
        name: 'a later store of the scope has the entries; a destroy deletes them',
        async run(tools) {
            const scope = { server: tools.server(), user: 'alice' }
            const first = await open(tools.storage(), scope)
            await first.store.markGone(ID, stateOf(1, 'kept'), NONE)
            first.queue.close()
            const second = await open(tools.storage(), scope, 'b')
            same(await listed(second.store), [[ID, 'gone', 'kept']], 'the list of a later store')
            await second.queue.destroy()
            const third = await open(tools.storage(), scope, 'c')
            same(await third.store.load(ID), null, 'after a destroy')
        },
    },
    {
        name: 'the open of another user deletes the documents of the user before',
        async run(tools) {
            const server = tools.server()
            const first = await open(tools.storage(), { server, user: 'alice' })
            await first.store.save(ID, stateOf(1, 'mine'), NONE)
            first.queue.close()
            const other = await open(tools.storage(), { server, user: 'bob' }, 'b')
            same(await other.store.load(ID), null, 'bob has none')
            other.queue.close()
            const again = await open(tools.storage(), { server, user: 'alice' }, 'c')
            same(await again.store.load(ID), null, 'the documents of alice')
        },
    },
]
