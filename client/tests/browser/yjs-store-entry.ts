// The browser side of e2e/storage/yjs-store.spec.ts: the contract of the local Yjs store on IndexedDB, and the upgrade
// of a queue database of version 1.

import { indexedDbQueue } from '../../src/idb-queue.ts'
import { createYjsStore } from '../../src/yjs/store.ts'
import { STORE_CONTRACT, stateOf, textOf } from '../yjs-store-contract.ts'

let servers = 0

async function runCase(index: number): Promise<{ ok: boolean; message: string }> {
    const contractCase = STORE_CONTRACT[index]
    if (contractCase === undefined) return { ok: false, message: `no case ${index}` }
    try {
        await contractCase.run({ storage: indexedDbQueue, server: () => `https://yjs-${++servers}.test` })
        return { ok: true, message: contractCase.name }
    } catch (error) {
        return { ok: false, message: `${contractCase.name}: ${error instanceof Error ? error.message : String(error)}` }
    }
}

/** Makes a queue database of version 1 with one entry, then opens the storage on it. */
async function upgrade(): Promise<{ entries: string[]; text: string | null }> {
    const scope = { server: 'https://upgrade.test', user: 'alice' }
    await new Promise<void>((resolve, reject) => {
        const request = indexedDB.open(`ferrobase-queue-v1:${scope.server}:${scope.user}`, 1)
        request.onupgradeneeded = () => {
            const entries = request.result.createObjectStore('entries', { keyPath: 'n', autoIncrement: true })
            entries.createIndex('owner', 'owner')
            request.result.createObjectStore('refused', { keyPath: 'key' }).createIndex('refusedAt', 'refusedAt')
            request.result.createObjectStore('meta')
            entries.add({ owner: 'gone', key: 'kept', ops: '[]', mutations: '[]', createdAt: 1, sentUnder: null, bytes: 2, heldFor: null })
        }
        request.onsuccess = () => {
            request.result.close()
            resolve()
        }
        request.onerror = () => reject(request.error)
    })
    const queue = await indexedDbQueue().open(scope, 'a')
    const store = createYjsStore(queue.documents)
    await store.save('01J00000000000000000000D01', stateOf(1, 'new'), new Uint8Array(0))
    const found = await store.load('01J00000000000000000000D01')
    const { entries } = await queue.load()
    queue.close()
    return { entries: entries.map((each) => each.key), text: found === null ? null : textOf(found.state) }
}

declare global {
    var ferrobaseYjsStore: { runCase: typeof runCase; upgrade: typeof upgrade; cases: number }
}

globalThis.ferrobaseYjsStore = { runCase, upgrade, cases: STORE_CONTRACT.length }
