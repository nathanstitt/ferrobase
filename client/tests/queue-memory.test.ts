import { describe, expect, it } from 'vitest'
import { indexedDbQueue } from '../src/idb-queue.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { NewEntry } from '../src/queue-storage.ts'
import { faulty } from './faulty-storage.ts'
import { CONTRACT, type ContractTools } from './queue-contract.ts'

let servers = 0
function tools(): ContractTools {
    const storage = memoryQueue()
    return { storage: () => storage, server: () => `https://server-${++servers}.test` }
}

describe('the contract, memory', () => {
    it('the suite has 24 cases', () => {
        expect(CONTRACT).toHaveLength(24)
    })

    for (const contractCase of CONTRACT) {
        it(contractCase.name, () => contractCase.run(tools()))
    }
})

function entry(key: string): NewEntry {
    return { key, ops: '[]', mutations: '[]', createdAt: 1, sentUnder: null, bytes: 2 }
}

/** A promise and a flag that tells whether it has settled. */
function track<T>(promise: Promise<T>): { promise: Promise<T>; settled: () => boolean } {
    let settled = false
    promise.then(
        () => {
            settled = true
        },
        () => {
            settled = true
        }
    )
    return { promise, settled: () => settled }
}

const scope = { server: 'https://faulty.test', user: 'alice' }

describe('the IndexedDB adapter outside a browser', () => {
    it('the IndexedDB adapter loads with no browser global, and opens in memory mode with the notice queue_unavailable', async () => {
        expect(typeof globalThis.indexedDB).toBe('undefined')
        const store = await indexedDbQueue().open(scope, 'a')
        expect({ mode: store.mode, notices: store.notices }).toEqual({ mode: 'memory', notices: [{ code: 'queue_unavailable', entries: 0 }] })
        const n = await store.add(entry('k1'))
        expect((await store.load()).entries.map((each) => [each.n, each.key])).toEqual([[n, 'k1']])
    })
})

describe('the memory storage', () => {
    it('mode is memory, durable is null, and there is no notice', async () => {
        const store = await memoryQueue().open(scope, 'a')
        expect(store.mode).toBe('memory')
        expect(await store.durable()).toBeNull()
        expect(store.notices).toEqual([])
    })
})

describe('faulty', () => {
    it('failing rejects and does not change the store', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const store = await storage.open(scope, 'a')
        faults.failing.add('add')
        await expect(store.add(entry('k1'))).rejects.toThrow('storage fault')
        faults.failing.delete('add')
        const n = await store.add(entry('k2'))
        expect((await store.load()).entries.map((each) => [each.n, each.key])).toEqual([[n, 'k2']])
        expect(faults.log).toEqual(['open', 'add', 'add', 'load'])
    })

    it('held waits until release, in order', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const store = await storage.open(scope, 'a')
        faults.held.add('add')
        const first = track(store.add(entry('k1')))
        await faults.untilHeld('add')
        const second = track(store.add(entry('k2')))
        expect(faults.log).toEqual(['open', 'add', 'add'])
        // An operation that is not held completes; the held ones still wait.
        await store.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
        expect([first.settled(), second.settled()]).toEqual([false, false])
        faults.release(1)
        const n1 = await first.promise
        await store.setLimits({ maxFrameBytes: 2, writeKeyRetentionSeconds: 2 })
        expect(second.settled()).toBe(false)
        faults.release()
        const n2 = await second.promise
        expect(n1).toBeLessThan(n2)
        expect((await store.load()).entries.map((each) => each.key)).toEqual(['k1', 'k2'])
    })

    it('stopAt before: the operation does not change the store and never settles', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const store = await storage.open(scope, 'a')
        const n1 = await store.add(entry('k1'))
        faults.stopAt(1, 'before')
        const stopped = track(store.add(entry('k2')))
        const later = track(store.settle(n1, null))
        const other = await inner.open(scope, 'b')
        expect((await other.load()).entries.map((each) => each.key)).toEqual(['k1'])
        expect([stopped.settled(), later.settled()]).toEqual([false, false])
        expect(faults.log).toEqual(['open', 'add', 'add', 'settle'])
    })

    it('stopAt after: the operation changes the store and never settles', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const store = await storage.open(scope, 'a')
        faults.stopAt(2, 'after')
        await store.add(entry('k1'))
        const stopped = track(store.add(entry('k2')))
        await faults.untilDone('add', 2)
        const other = await inner.open(scope, 'b')
        expect((await other.load()).entries.map((each) => each.key)).toEqual(['k1', 'k2'])
        expect(stopped.settled()).toBe(false)
    })

    it('kill makes the owner dead: a new open gets its entries at load', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const store = await storage.open(scope, 'a')
        await store.add(entry('k1'))
        faults.kill()
        const after = track(store.add(entry('k2')))
        const other = await inner.open(scope, 'b')
        const { entries } = await other.load()
        expect(entries.map((each) => [each.key, each.owner])).toEqual([['k1', 'b']])
        expect(after.settled()).toBe(false)
    })

    it('untilDone resolves at the count', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const store = await storage.open(scope, 'a')
        await store.add(entry('k1'))
        await store.add(entry('k2'))
        await faults.untilDone('add', 2)
        const third = track(faults.untilDone('add', 3))
        await store.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
        expect(third.settled()).toBe(false)
        await store.add(entry('k3'))
        await third.promise
    })

    it("loseOwnership gives the entries to another open store, and the wrapper's store still takes an add", async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const mine = await storage.open(scope, 'a')
        const other = await inner.open(scope, 'b')
        await mine.add(entry('a1'))
        const adopted = new Promise<string[]>((resolve) => other.onAdopted((entries) => resolve(entries.map((each) => each.key))))
        await faults.loseOwnership()
        expect(await adopted).toEqual(['a1'])
        await mine.add(entry('a2'))
        expect((await mine.load()).entries.map((each) => [each.key, each.owner])).toEqual([['a2', 'a']])
        expect((await other.load()).entries.map((each) => [each.key, each.owner])).toEqual([['a1', 'b']])
    })
})
