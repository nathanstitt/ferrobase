import { afterEach, describe, expect, it } from 'vitest'
import { memoryQueue } from '../src/memory-queue.ts'
import { FerrobaseError } from '../src/protocol.ts'
import {
    answerKind,
    createQueue,
    EXPIRY_MARGIN_MS,
    isExpired,
    MAX_QUEUE_BYTES,
    MAX_QUEUE_ENTRIES,
    MAX_REFUSED,
    QUEUE_FORMAT,
    type QueueCore,
    type QueueEntry,
    type QueueHooks,
    STALLED_AFTER,
    TRANSIENT_CODES,
    TRANSIENT_RETRY_DELAYS_MS,
    transientDelay,
} from '../src/queue.ts'
import type { NewEntry, QueueNotice, QueueStorage, QueueStore, StoredEntry, StoredMutation } from '../src/queue-storage.ts'
import { faulty } from './faulty-storage.ts'

const scope = { server: 'https://core.test', user: 'alice' }
const OPS = '[{"op":"insert","collection":"notes/notes","row":{"id":"x1"}}]'
const MUTATIONS: StoredMutation[] = [{ collection: 'notes/notes', type: 'insert', key: 'x1', modified: { id: 'x1' }, original: {}, changes: { id: 'x1' } }]

interface Harness {
    core: QueueCore
    reports: FerrobaseError[]
    dropped: { key: string; code: string }[]
    hooks: { onWire: boolean; settled: boolean }
    clock: { now: number }
}

/** A core of the owner `owner` on `storage`, bound to hooks that the test controls. */
function harness(storage: QueueStorage, owner = 'me'): Harness {
    const reports: FerrobaseError[] = []
    const dropped: { key: string; code: string }[] = []
    const state = { onWire: false, settled: true }
    const clock = { now: 5_000 }
    const core = createQueue({ storage, scope, owner, now: () => clock.now, report: (error) => reports.push(error) })
    const hooks: QueueHooks = {
        onWire: () => state.onWire,
        withhold: () => () => undefined,
        drop: (key, error) => dropped.push({ key, code: error.code }),
        settled: () => state.settled,
    }
    core.bind(hooks)
    return { core, reports, dropped, hooks: state, clock }
}

function newEntry(key: string, extra: Partial<NewEntry> = {}): NewEntry {
    return { key, ops: OPS, mutations: JSON.stringify(MUTATIONS), createdAt: 1, sentUnder: null, bytes: 10, ...extra }
}

/** Adds entries of the owner `owner` to the storage and closes that store (a dead owner). */
async function seed(storage: QueueStorage, owner: string, entries: NewEntry[]): Promise<number[]> {
    const store = await storage.open(scope, owner)
    const ns: number[] = []
    for (const each of entries) ns.push(await store.add(each))
    store.close()
    return ns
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

/**
 * True when `promise` has not settled after the microtasks that are queued now. (A race with a resolved marker cannot
 * tell: the marker wins also against a promise that settled already, because the `then` of that promise runs one
 * microtask later.)
 */
async function pending(promise: Promise<unknown>): Promise<boolean> {
    const watched = track(promise)
    for (let turn = 0; turn < 5; turn += 1) await Promise.resolve()
    return !watched.settled()
}

async function storedEntry(core: QueueCore, key: string): Promise<QueueEntry> {
    const entry = core.create(key, OPS, MUTATIONS)
    await core.store(entry, null)
    return entry
}

/** A storage whose stores have the given notices, mode and durable answer, over a memory storage. */
function stubStorage(notices: QueueNotice[], mode: 'persistent' | 'memory', durable: boolean | null): QueueStorage {
    const inner = memoryQueue()
    return {
        async open(s, owner) {
            const store = await inner.open(s, owner)
            const stub: QueueStore = {
                mode,
                notices,
                documents: store.documents,
                durable: async () => durable,
                load: () => store.load(),
                add: (entry) => store.add(entry),
                markSent: (ns, sentUnder) => store.markSent(ns, sentUnder),
                markHeld: (n, heldFor) => store.markHeld(n, heldFor),
                clearOlder: (n, adopted) => store.clearOlder(n, adopted),
                settle: (n, refused) => store.settle(n, refused),
                dismiss: (key) => store.dismiss(key),
                setLimits: (limits) => store.setLimits(limits),
                onAdopted: (listener) => store.onAdopted(listener),
                markClear: () => store.markClear(),
                clearPending: () => store.clearPending(),
                destroy: () => store.destroy(),
                close: () => store.close(),
            }
            return stub
        },
        close: async () => {
            await inner.close?.()
        },
    }
}

describe('the rules', () => {
    it('the constants have the values of the design', () => {
        expect({ MAX_QUEUE_ENTRIES, MAX_QUEUE_BYTES, MAX_REFUSED, EXPIRY_MARGIN_MS, STALLED_AFTER, QUEUE_FORMAT }).toEqual({
            MAX_QUEUE_ENTRIES: 10_000,
            MAX_QUEUE_BYTES: 67_108_864,
            MAX_REFUSED: 100,
            EXPIRY_MARGIN_MS: 3_600_000,
            STALLED_AFTER: 3,
            QUEUE_FORMAT: 1,
        })
        expect(TRANSIENT_RETRY_DELAYS_MS).toEqual([1000, 2000, 5000, 10_000, 30_000, 60_000])
        expect(Object.isFrozen(TRANSIENT_RETRY_DELAYS_MS)).toBe(true)
        expect([...TRANSIENT_CODES].sort()).toEqual(['server_busy', 'storage', 'write_conflict'])
    })

    it('rate_limited is rate; storage, server_busy and write_conflict are transient; every other code is a refusal (also server_error and hook_timeout)', () => {
        expect(answerKind('rate_limited')).toBe('rate')
        for (const code of ['storage', 'server_busy', 'write_conflict']) expect(answerKind(code), code).toBe('transient')
        for (const code of [
            'hook_timeout',
            'server_error',
            'rule_denied',
            'invalid_row',
            'hook_rejected',
            'rejected',
            'not_found',
            'conflict',
            'unknown_collection',
            'key_reused',
            'invalid_message',
            'write_too_large',
            'a_code_of_a_later_server',
        ]) {
            expect(answerKind(code), code).toBe('refusal')
        }
    })

    it('an entry is expired at the limit and not one millisecond before it', () => {
        expect(isExpired(1000, 82_800_999, 86_400)).toBe(false)
        expect(isExpired(1000, 82_801_000, 86_400)).toBe(true)
        expect(isExpired(7, 7 + 601_200_000 - 1, 604_800)).toBe(false)
        expect(isExpired(7, 7 + 601_200_000, 604_800)).toBe(true)
    })

    it('the transient delays are 1, 2, 5, 10, 30 and then 60 s', () => {
        expect([1, 2, 3, 4, 5, 6, 7, 8].map(transientDelay)).toEqual([1000, 2000, 5000, 10_000, 30_000, 60_000, 60_000, 60_000])
    })
})

describe('the core', () => {
    const listeners: ((reason: unknown) => void)[] = []
    afterEach(() => {
        for (const listener of listeners.splice(0)) process.off('unhandledRejection', listener)
    })

    it('start gives the stored entries in number order and the status counts them', async () => {
        const storage = memoryQueue()
        await seed(storage, 'old', [newEntry('k1', { bytes: 11 }), newEntry('k2', { bytes: 12 }), newEntry('k3', { bytes: 13 })])
        const { core } = harness(storage)
        const entries = await core.start()
        expect(entries?.map((each) => each.key)).toEqual(['k1', 'k2', 'k3'])
        expect(entries?.map((each) => each.mutations)).toEqual([MUTATIONS, MUTATIONS, MUTATIONS])
        expect(core.api.status()).toMatchObject({ entries: 3, bytes: 36 })
    })

    it('status gives the same object until something changes, and a new one after', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        const first = core.api.status()
        expect(core.api.status()).toBe(first)
        expect(first).toEqual({ mode: 'memory', entries: 0, bytes: 0, stalled: null, durable: null })
        core.create('k1', OPS, MUTATIONS)
        const second = core.api.status()
        expect(second).not.toBe(first)
        expect(second.entries).toBe(1)
        expect(second.bytes).toBe(OPS.length + JSON.stringify(MUTATIONS).length)
        expect(Object.isFrozen(first)).toBe(true)
    })

    it('a listener of subscribe runs for each change and not after its end function', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        let calls = 0
        const stop = core.api.subscribe(() => {
            calls += 1
        })
        core.create('k1', OPS, MUTATIONS)
        core.setStalled({ key: 'k1', code: 'storage', attempts: 3 })
        expect(calls).toBe(2)
        stop()
        core.create('k2', OPS, MUTATIONS)
        expect(calls).toBe(2)
        expect(core.api.status().entries).toBe(2)
    })

    it('the queue is full at 10 000 entries and at 64 MiB', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        expect(core.refusalOf(1)).toBeNull()
        for (let index = 0; index < MAX_QUEUE_ENTRIES; index++) core.create(`k${index}`, '[]', [])
        expect(core.refusalOf(1)?.code).toBe('queue_full')
        expect(core.refusalOf(1)?.message).toBe('The offline queue holds 10000 writes or 64 MiB; the write was not stored')
        const big = 'x'.repeat(33_554_432)
        const one = harness(memoryQueue()).core
        await one.start()
        one.create('b1', big, [])
        expect(one.refusalOf(1)).toBeNull()
        one.create('b2', big, [])
        expect(one.refusalOf(1)?.code).toBe('queue_full')
    })

    it('store resolves after the add of the storage and sets the number', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core } = harness(storage)
        await core.start()
        faults.held.add('add')
        const entry = core.create('k1', OPS, MUTATIONS)
        const stored = track(core.store(entry, null))
        await faults.untilHeld('add')
        expect(stored.settled()).toBe(false)
        expect(entry.n).toBeNull()
        faults.release()
        await stored.promise
        expect(typeof entry.n).toBe('number')
    })

    it('a failed add rejects with queue_storage, the entry leaves the status, and the entries before it stay in the store', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const { core } = harness(storage)
        await core.start()
        await storedEntry(core, 'k1')
        await storedEntry(core, 'k2')
        faults.failing.add('add')
        const third = core.create('k3', OPS, MUTATIONS)
        await expect(core.store(third, null)).rejects.toMatchObject({ code: 'queue_storage' })
        expect(core.api.status().entries).toBe(2)
        const other = await inner.open(scope, 'other')
        const adopted = new Promise<string[]>((resolve) => other.onAdopted((entries) => resolve(entries.map((each) => each.key))))
        core.close()
        expect(await adopted).toEqual(['k1', 'k2'])
    })

    it('the storage operations run in the order of the calls', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core } = harness(storage)
        await core.start()
        faults.held.add('add')
        const entry = core.create('k1', OPS, MUTATIONS)
        const stored = core.store(entry, null)
        const sent = core.markSent([entry], 5)
        const settled = core.settle(entry, null)
        await faults.untilHeld('add')
        faults.release()
        await Promise.all([stored, sent, settled])
        expect(faults.log.slice(-3)).toEqual(['add', 'markSent', 'settle'])
        expect(core.api.status().entries).toBe(0)
    })

    it('a refusal is in refused() and onRefused runs after the store has it', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core, clock } = harness(storage)
        await core.start()
        const entry = await storedEntry(core, 'k1')
        const seen: unknown[] = []
        core.api.onRefused((refused) => seen.push(refused))
        faults.held.add('settle')
        clock.now = 9_000
        const settling = core.settle(entry, { code: 'rule_denied', message: 'no' })
        await faults.untilHeld('settle')
        expect(seen).toEqual([])
        faults.release()
        await settling
        const expected = { key: 'k1', ops: JSON.parse(OPS), code: 'rule_denied', message: 'no', createdAt: entry.createdAt, refusedAt: 9_000 }
        expect(seen).toEqual([expected])
        expect(await core.api.refused()).toEqual([expected])
    })

    it('a failed settle is reported one time as queue_storage, does not reject, and takes the entry out of the status (the store keeps it)', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const { core, reports } = harness(storage)
        await core.start()
        const entry = await storedEntry(core, 'k1')
        faults.failing.add('settle')
        await core.settle(entry, null)
        expect(reports.map((each) => each.code)).toEqual(['queue_storage'])
        expect(core.api.status().entries).toBe(0)
        await core.api.whenIdle()
        faults.kill()
        const probe = await inner.open(scope, 'probe')
        expect((await probe.load()).entries.map((each) => each.key)).toEqual(['k1'])
        probe.close()
    })

    it('refused() called before the load ended gives the stored refused writes, not an empty list', async () => {
        const inner = memoryQueue()
        const first = harness(inner)
        await first.core.start()
        const entry = await storedEntry(first.core, 'k1')
        await first.core.settle(entry, { code: 'not_found', message: 'gone' })
        first.core.close()
        const { core } = harness(inner, 'second')
        const started = core.start()
        const early = core.api.refused()
        await started
        expect((await early).map((each) => each.key)).toEqual(['k1'])
    })

    it('dismiss removes the write from refused() and from the store', async () => {
        const inner = memoryQueue()
        const { core } = harness(inner)
        await core.start()
        const entry = await storedEntry(core, 'k1')
        await core.settle(entry, { code: 'not_found', message: 'gone' })
        expect((await core.api.refused()).map((each) => each.key)).toEqual(['k1'])
        await core.api.dismiss('k1')
        expect(await core.api.refused()).toEqual([])
        const other = await inner.open(scope, 'other')
        expect((await other.load()).refused).toEqual([])
    })

    it('a failed load: start gives null, one queue_storage report, every refusalOf is queue_storage, and the store is not written', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core, reports } = harness(storage)
        faults.failing.add('load')
        expect(await core.start()).toBeNull()
        expect(reports.map((each) => each.code)).toEqual(['queue_storage'])
        expect(core.refusalOf(1)?.code).toBe('queue_storage')
        const entry = core.create('k1', OPS, MUTATIONS)
        await expect(core.store(entry, null)).rejects.toMatchObject({ code: 'queue_storage' })
        expect(faults.log).toEqual(['open', 'load'])
        expect(reports).toHaveLength(1)
    })

    it('each notice of the store is reported one time with its count', async () => {
        const notices: QueueNotice[] = [
            { code: 'queue_format', entries: 3 },
            { code: 'queue_purged', entries: 2 },
            { code: 'queue_unavailable', entries: 0 },
        ]
        const { core, reports } = harness(stubStorage(notices, 'persistent', true))
        await core.start()
        expect(reports.map((each) => [each.code, each.message])).toEqual([
            ['queue_format', 'A stored queue of another format was deleted; 3 writes were lost'],
            ['queue_purged', 'The stored queue of another user was deleted; 2 writes were lost'],
            ['queue_unavailable', 'This platform has no usable storage; the offline queue is in memory and is lost at a reload'],
        ])
    })

    it('mode and durable come from the store', async () => {
        const { core } = harness(stubStorage([], 'memory', false))
        expect(core.api.status()).toMatchObject({ mode: 'persistent', durable: null })
        let calls = 0
        core.api.subscribe(() => {
            calls += 1
        })
        await core.start()
        expect(core.api.status()).toMatchObject({ mode: 'memory', durable: false })
        expect(calls).toBeGreaterThan(0)
    })

    it('mutations text that does not parse gives an entry with no mutation and one report', async () => {
        const storage = memoryQueue()
        await seed(storage, 'old', [newEntry('k1', { mutations: '{' }), newEntry('k2')])
        const { core, reports } = harness(storage)
        const entries = await core.start()
        expect(entries?.map((each) => [each.key, each.mutations])).toEqual([
            ['k1', []],
            ['k2', MUTATIONS],
        ])
        expect(reports.map((each) => [each.code, each.message])).toEqual([
            ['queue_storage', 'The stored mutations of 1 writes cannot be read; the writes are sent and not shown'],
        ])
    })

    it('maxFrameBytes is 1 048 576 before a ready, then the stored limit, and equal limits are not stored again', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const { core } = harness(storage)
        await core.start()
        expect(core.maxFrameBytes()).toBe(1_048_576)
        core.limitsFromReady({ maxFrameBytes: 4096, writeKeyRetentionSeconds: 60 })
        core.limitsFromReady({ maxFrameBytes: 4096, writeKeyRetentionSeconds: 60 })
        expect(core.maxFrameBytes()).toBe(4096)
        await storedEntry(core, 'k1')
        expect(faults.log.filter((each) => each === 'setLimits')).toHaveLength(1)
        const later = harness(inner, 'later').core
        await later.start()
        expect(later.maxFrameBytes()).toBe(4096)
    })

    it('whenIdle resolves at once with no entry', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        await core.api.whenIdle()
    })

    it('whenIdle called after the load of the store and before the core took its entries waits for them', async () => {
        const inner = memoryQueue()
        await seed(inner, 'dead', [newEntry('k1')])
        const { storage, faults } = faulty(inner)
        const { core } = harness(storage)
        const starting = core.start()
        // The storage step ended; the core takes the loaded entries some microtasks later.
        await faults.untilDone('load', 1)
        const idle = track(core.api.whenIdle())
        await starting
        expect(core.api.status().entries).toBe(1)
        expect(await pending(idle.promise)).toBe(true)
    })

    it("whenIdle waits for the last settle in the store and for the connection's writes", async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core, hooks } = harness(storage)
        await core.start()
        const entry = await storedEntry(core, 'k1')
        faults.held.add('settle')
        const idle = track(core.api.whenIdle())
        const settling = core.settle(entry, null)
        await faults.untilHeld('settle')
        expect(idle.settled()).toBe(false)
        hooks.settled = false
        faults.release()
        await settling
        expect(core.api.status().entries).toBe(0)
        expect(await pending(idle.promise)).toBe(true)
        hooks.settled = true
        core.poke()
        await idle.promise
    })

    it('whenIdle waits for each overlay that is shown', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        const endFirst = core.shown()
        const endSecond = core.shown()
        const idle = core.api.whenIdle()
        expect(await pending(idle)).toBe(true)
        endFirst()
        expect(await pending(idle)).toBe(true)
        endSecond()
        await idle
        endFirst()
        const endThird = core.shown()
        const again = core.api.whenIdle()
        expect(await pending(again)).toBe(true)
        endThird()
        await again
    })

    it('answered gives the promise of track for that transaction, and the same promise each time', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        let resolve = () => undefined as void
        const deferred = new Promise<void>((done) => {
            resolve = done
        })
        const transaction = {}
        core.track(transaction, deferred)
        expect(core.api.answered(transaction)).toBe(core.api.answered(transaction))
        expect(await pending(core.api.answered(transaction))).toBe(true)
        resolve()
        await core.api.answered(transaction)
        const other = {}
        core.track(other, Promise.reject(new FerrobaseError('rule_denied', 'no')))
        await expect(core.api.answered(other)).rejects.toMatchObject({ code: 'rule_denied' })
    })

    it('a refusal that no code reads is not an unhandled rejection', async () => {
        const unhandled: unknown[] = []
        const listener = (reason: unknown) => unhandled.push(reason)
        listeners.push(listener)
        process.on('unhandledRejection', listener)
        const { core } = harness(memoryQueue())
        await core.start()
        const transaction = {}
        core.track(transaction, Promise.reject(new FerrobaseError('rule_denied', 'no')))
        await core.api.whenIdle()
        // A macrotask: Node reports an unhandled rejection after the microtasks of the turn.
        await new Promise<void>((done) => setImmediate(done))
        expect(unhandled).toEqual([])
        await expect(core.api.answered(transaction)).rejects.toMatchObject({ code: 'rule_denied' })
    })

    it('answered of an object that the queue does not know rejects with not_queued', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        await expect(core.api.answered({})).rejects.toMatchObject({
            code: 'not_queued',
            message:
                'This queue has no write of this object: a transaction of another connection, one that is not committed, or one whose mutation function did not use the queue',
        })
        const transaction = {}
        core.track(transaction, Promise.resolve())
        await core.api.answered(transaction)
    })

    it('a refusal that pushes the list above MAX_REFUSED calls onRefusedDropped with the deleted write', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        const order: string[] = []
        const dropped: string[] = []
        core.api.onRefused((refused) => order.push(`refused ${refused.key}`))
        core.api.onRefusedDropped((each) => {
            order.push(`dropped ${each.key}`)
            dropped.push(each.key)
        })
        for (let index = 0; index <= MAX_REFUSED; index++) {
            const entry = await storedEntry(core, `k${index}`)
            await core.settle(entry, { code: 'not_found', message: 'gone' })
        }
        expect(dropped).toEqual(['k0'])
        expect(order.slice(-2)).toEqual([`refused k${MAX_REFUSED}`, 'dropped k0'])
        expect(await core.api.refused()).toHaveLength(MAX_REFUSED)
    })

    it('clearOlder gives the adopted entries and counts them in the status', async () => {
        const inner = memoryQueue()
        const { core } = harness(inner)
        await core.start()
        const other = await inner.open(scope, 'other')
        await other.add(newEntry('o1'))
        await other.add(newEntry('o2'))
        const entry = await storedEntry(core, 'k3')
        const adopted: QueueEntry[][] = []
        const call = track(core.clearOlder(entry, (entries) => adopted.push(entries)))
        await core.markSent([entry], 1)
        expect(call.settled()).toBe(false)
        other.close()
        await call.promise
        expect(adopted.map((each) => each.map((e) => e.key))).toEqual([['o1', 'o2']])
        expect(core.api.status().entries).toBe(3)
    })

    it('clearOlder gives the entries of a dead owner before it waits for a living one', async () => {
        // A dead owner's entry d1, then a living owner's entry l2, then this core's entry k3. The dead owner dies while
        // the core waits (in memory an owner is dead when its store closes).
        const inner = memoryQueue()
        const living = await inner.open(scope, 'living')
        const dying = await inner.open(scope, 'dying')
        await dying.add(newEntry('d1'))
        const n2 = await living.add(newEntry('l2'))
        const { core } = harness(inner)
        expect(await core.start()).toEqual([])
        const entry = await storedEntry(core, 'k3')
        const adopted: string[] = []
        const call = track(core.clearOlder(entry, (each) => adopted.push(...each.map((e) => e.key))))
        dying.close()
        await core.markSent([entry], 1)
        expect(adopted).toEqual(['d1'])
        expect(call.settled()).toBe(false)
        await living.settle(n2, null)
        await call.promise
        expect(core.api.status().entries).toBe(2)
    })

    it('discard of an entry on the wire rejects with discard_refused and changes nothing', async () => {
        const { core, hooks, dropped } = harness(memoryQueue())
        await core.start()
        await storedEntry(core, 'k1')
        hooks.onWire = true
        await expect(core.api.discard('k1')).rejects.toMatchObject({ code: 'discard_refused', message: 'The write is on the wire; wait for the answer of the server' })
        expect(dropped).toEqual([])
        expect(core.api.status().entries).toBe(1)
    })

    it('discard removes the entry and drops the write with discarded', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core, dropped } = harness(storage)
        await core.start()
        await storedEntry(core, 'k1')
        await core.api.discard('k1')
        expect(dropped).toEqual([{ key: 'k1', code: 'discarded' }])
        expect(core.api.status().entries).toBe(0)
        // The settle of the entry ran in the store, after its add.
        expect(faults.log.slice(-2)).toEqual(['add', 'settle'])
    })

    it('discard and dismiss of an unknown key resolve', async () => {
        const { core } = harness(memoryQueue())
        await core.start()
        await core.api.discard('nothing')
        await core.api.dismiss('nothing')
        expect(core.api.status().entries).toBe(0)
    })

    it('signOut destroys the store after the operations that wait', async () => {
        const { storage, faults } = faulty(memoryQueue())
        const { core } = harness(storage)
        await core.start()
        faults.held.add('add')
        const entry = core.create('k1', OPS, MUTATIONS)
        const stored = core.store(entry, null)
        const out = core.signOut()
        await faults.untilHeld('add')
        faults.release()
        await stored
        await out
        expect(faults.log.slice(-3)).toEqual(['add', 'markClear', 'destroy'])
    })

    it('a sign-out whose delete fails leaves a mark: the next open deletes the store before it loads an entry', async () => {
        // Final review of 1c, item 8.
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const first = harness(storage)
        await first.core.start()
        await first.core.store(first.core.create('k1', OPS, MUTATIONS), null)
        faults.failing.add('destroy')
        await expect(first.core.signOut()).rejects.toMatchObject({ code: 'queue_storage' })
        faults.failing.delete('destroy')
        // The process of the first core ends: its store of the scope closes, and its entry has no living owner.
        const ended = await inner.open(scope, 'me')
        ended.close()
        const next = harness(storage, 'next')
        const loaded = await next.core.start()
        expect(loaded?.map((entry) => entry.key)).toEqual([])
        expect(next.reports.map((error) => error.code)).toEqual([])
        const left = await inner.open(scope, 'probe')
        expect((await left.load()).entries).toEqual([])
        expect(await left.clearPending()).toBe(false)
        left.close()
    })

    it('close ends the owner after the operations that wait', async () => {
        const inner = memoryQueue()
        const { storage, faults } = faulty(inner)
        const { core } = harness(storage)
        await core.start()
        const other = await inner.open(scope, 'other')
        const adopted = new Promise<string[]>((resolve) => other.onAdopted((entries: StoredEntry[]) => resolve(entries.map((each) => each.key))))
        faults.held.add('add')
        const entry = core.create('k1', OPS, MUTATIONS)
        const stored = core.store(entry, null)
        core.close()
        await faults.untilHeld('add')
        faults.release()
        await stored
        expect(await adopted).toEqual(['k1'])
    })

    it('a listener that throws is reported as handler_failed and the next listener runs', async () => {
        const { core, reports } = harness(memoryQueue())
        await core.start()
        let second = 0
        core.api.subscribe(() => {
            throw new Error('boom')
        })
        core.api.subscribe(() => {
            second += 1
        })
        core.create('k1', OPS, MUTATIONS)
        expect(second).toBe(1)
        expect(reports.map((each) => each.code)).toEqual(['handler_failed'])
    })
})
