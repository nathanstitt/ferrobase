// The contract of a `QueueStorage` (sync 2c spec, section 8; plan Task 7). Each case runs against each adapter: the memory
// storage (queue-memory.test.ts), the SQL adapter and the IndexedDB adapter. This module imports nothing from vitest or
// npm: the browser bundle of the storage tests reads it with no `node_modules`. A wait is on an event of the store (a
// promise of a method, a listener call); a wait that does not end fails at the time-out of the runner.

import { MAX_REFUSED, type NewEntry, type QueueStorage, type QueueStore, type RefusedWrite, type StoredEntry } from '../src/queue-storage.ts'

export interface ContractTools {
    /** A storage over the same data at each call (the same memory object, the same directory, the same origin). */
    storage(): QueueStorage
    /** A server text that no other case of the run uses. */
    server(): string
}

export interface ContractCase {
    name: string
    run(tools: ContractTools): Promise<void>
}

export function check(condition: boolean, message: string): asserts condition {
    if (!condition) throw new Error(message)
}

/** Compares by JSON text. */
export function same(actual: unknown, expected: unknown, message: string): void {
    const [a, e] = [JSON.stringify(actual), JSON.stringify(expected)]
    if (a !== e) throw new Error(`${message}: got ${a}, expected ${e}`)
}

const ALICE = 'alice'
const BOB = 'bob'

function entry(key: string, extra: Partial<NewEntry> = {}): NewEntry {
    return {
        key,
        ops: `[{"op":"insert","collection":"notes/notes","row":{"id":"${key}"}}]`,
        mutations: `[{"collection":"notes/notes","type":"insert","key":"${key}","modified":{},"original":{},"changes":{}}]`,
        createdAt: 1_000,
        sentUnder: null,
        bytes: 64,
        ...extra,
    }
}

function refusal(key: string, refusedAt: number): RefusedWrite {
    return { key, ops: [{ op: 'delete', collection: 'notes/notes', id: key }], code: 'not_found', message: 'no such row', createdAt: 1_000, refusedAt }
}

const keysOf = (entries: readonly StoredEntry[]) => entries.map((each) => each.key)
const ownersOf = (entries: readonly StoredEntry[]) => entries.map((each) => each.owner)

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

/** Resolves with the next `onAdopted` call of `store`. */
function nextAdopted(store: QueueStore): Promise<StoredEntry[]> {
    return new Promise((resolve) => {
        const stop = store.onAdopted((entries) => {
            stop()
            resolve(entries)
        })
    })
}

/** A running `clearOlder`: its promise, whether it settled, and the calls of its `adopted` callback. */
function clearOlder(store: QueueStore, n: number) {
    const calls: StoredEntry[][] = []
    const waiting: { index: number; resolve: (entries: StoredEntry[]) => void }[] = []
    const call = track(
        store.clearOlder(n, (entries) => {
            calls.push(entries)
            for (const each of [...waiting]) {
                const got = calls[each.index]
                if (got !== undefined) {
                    waiting.splice(waiting.indexOf(each), 1)
                    each.resolve(got)
                }
            }
        })
    )
    return {
        ...call,
        calls,
        /** Resolves with the `index`-th call of `adopted` (0 is the first). */
        adopted(index = 0): Promise<StoredEntry[]> {
            const got = calls[index]
            if (got !== undefined) return Promise.resolve(got)
            return new Promise((resolve) => waiting.push({ index, resolve }))
        },
    }
}

/** The call rejects with the error of a closed store. */
async function rejectsClosed(call: () => Promise<unknown>, message: string): Promise<void> {
    const outcome = await call().then(
        () => 'resolved',
        (error: unknown) => (error instanceof Error ? error.message : 'not an Error')
    )
    same(outcome, 'the queue store is closed', message)
}

async function rejects(call: () => Promise<unknown>, message: string): Promise<void> {
    const outcome = await call().then(
        () => 'resolved',
        (error: unknown) => (error instanceof Error ? 'error' : 'not an Error')
    )
    same(outcome, 'error', message)
}

export const CONTRACT: readonly ContractCase[] = [
    {
        name: 'add gives numbers that grow, and load gives the entries in that order',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const ns = [await store.add(entry('k1')), await store.add(entry('k2')), await store.add(entry('k3'))]
            check(ns[0] !== undefined && ns[1] !== undefined && ns[2] !== undefined, 'three numbers')
            check(ns[0] < ns[1] && ns[1] < ns[2], `numbers grow: ${ns}`)
            const { entries } = await store.load()
            same(entries.map((each) => each.n), ns, 'load gives the numbers in order')
            same(keysOf(entries), ['k1', 'k2', 'k3'], 'load gives the keys in order')
            same(ownersOf(entries), ['a', 'a', 'a'], 'the owner of each entry')
            store.close()
        },
    },
    {
        name: 'the numbers grow over two open stores of one scope and never repeat after a settle and a new open',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            const n1 = await a.add(entry('k1'))
            const n2 = await b.add(entry('k2'))
            const n3 = await a.add(entry('k3'))
            check(n1 < n2 && n2 < n3, `numbers grow over two stores: ${[n1, n2, n3]}`)
            for (const [store, n] of [[a, n1], [b, n2], [a, n3]] as const) same(await store.settle(n, null), [], 'settle')
            a.close()
            b.close()
            const c = await t.storage().open(scope, 'c')
            same((await c.load()).entries, [], 'every entry was settled')
            const n4 = await c.add(entry('k4'))
            check(n4 > n3, `a number after a settle and a new open is new: ${n4} after ${n3}`)
            c.close()
        },
    },
    {
        name: 'an entry survives a close and a new open with its key, its ops text, its mutations text, its createdAt and its sentUnder',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const written = entry('k1', { createdAt: 1_765_000_000_123, sentUnder: 1_765_000_000_456, bytes: 321, mutations: '[{"x":"é ✓"}]' })
            const n = await a.add(written)
            a.close()
            const b = await t.storage().open(scope, 'b')
            same((await b.load()).entries, [{ ...written, n, owner: 'b', heldFor: null }], 'the entry after a new open')
            b.close()
        },
    },
    {
        name: 'markSent sets sentUnder only where it is null and skips a number that is gone',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const n1 = await store.add(entry('k1'))
            const n2 = await store.add(entry('k2', { sentUnder: 3 }))
            const gone = await store.add(entry('k3'))
            await store.settle(gone, null)
            await store.markSent([n1, n2, gone], 5)
            const { entries } = await store.load()
            same(
                entries.map((each) => [each.key, each.sentUnder]),
                [
                    ['k1', 5],
                    ['k2', 3],
                ],
                'sentUnder after markSent'
            )
            store.close()
        },
    },
    {
        name: 'settle removes the entry, and settle of a number that is gone does nothing',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const n1 = await store.add(entry('k1'))
            await store.add(entry('k2'))
            same(await store.settle(n1, null), [], 'settle of an entry')
            same(await store.settle(n1, null), [], 'settle of a number that is gone')
            const { entries, refused } = await store.load()
            same(keysOf(entries), ['k2'], 'the entries after the settles')
            same(refused, [], 'no refused write')
            store.close()
        },
    },
    {
        name: 'settle with a refusal removes the entry and adds the refused write, and load gives it',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const n1 = await a.add(entry('k1'))
            await a.add(entry('k2'))
            same(await a.settle(n1, refusal('k1', 2_000)), [], 'settle with a refusal')
            // A number that is gone: only the refused write is added.
            same(await a.settle(n1, refusal('k9', 3_000)), [], 'settle of a gone number with a refusal')
            a.close()
            const b = await t.storage().open(scope, 'b')
            const { entries, refused } = await b.load()
            same(keysOf(entries), ['k2'], 'the entries')
            same(refused, [refusal('k1', 2_000), refusal('k9', 3_000)], 'the refused writes, oldest first')
            b.close()
        },
    },
    {
        name: 'the store keeps at most MAX_REFUSED refused writes and drops the oldest',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const total = MAX_REFUSED + 5
            const ns: number[] = []
            for (let i = 0; i < total; i++) ns.push(await store.add(entry(`k${i}`)))
            for (let i = 0; i < total; i++) {
                const dropped = await store.settle(ns[i] ?? -1, refusal(`k${i}`, 10_000 + i))
                same(dropped, i < MAX_REFUSED ? [] : [refusal(`k${i - MAX_REFUSED}`, 10_000 + i - MAX_REFUSED)], `the refused writes that settle ${i} deleted`)
            }
            const { refused } = await store.load()
            same(refused.length, MAX_REFUSED, 'the count of refused writes')
            same(refused[0]?.refusedAt, 10_005, 'the oldest kept refused write is the sixth')
            same(
                refused.map((each) => each.key),
                ns.slice(5).map((_, index) => `k${index + 5}`),
                'the kept refused writes in order'
            )
            store.close()
        },
    },
    {
        name: 'dismiss removes one refused write, and dismiss of an unknown key does nothing',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const n1 = await store.add(entry('k1'))
            const n2 = await store.add(entry('k2'))
            await store.settle(n1, refusal('k1', 2_000))
            await store.settle(n2, refusal('k2', 2_001))
            await store.dismiss('k1')
            await store.dismiss('unknown')
            same((await store.load()).refused, [refusal('k2', 2_001)], 'the refused writes after the dismiss')
            store.close()
        },
    },
    {
        name: 'load gives null limits before the first setLimits and the last limits after',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            same((await a.load()).limits, null, 'no limits before setLimits')
            await a.setLimits({ maxFrameBytes: 1_000, writeKeyRetentionSeconds: 60 })
            await a.setLimits({ maxFrameBytes: 2_000, writeKeyRetentionSeconds: 120 })
            a.close()
            const b = await t.storage().open(scope, 'b')
            same((await b.load()).limits, { maxFrameBytes: 2_000, writeKeyRetentionSeconds: 120 }, 'the last limits')
            b.close()
        },
    },
    {
        name: 'load takes the entries of an owner that closed and gives all entries in number order',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            await a.add(entry('a1'))
            a.close()
            const b = await t.storage().open(scope, 'b')
            await b.add(entry('b2'))
            const { entries } = await b.load()
            same(keysOf(entries), ['a1', 'b2'], 'the entries of the closed owner and the own entry, in order')
            same(ownersOf(entries), ['b', 'b'], 'every entry is the loading owner')
            b.close()
            const c = await t.storage().open(scope, 'c')
            const later = await c.load()
            same(keysOf(later.entries), ['a1', 'b2'], 'a later load gets them all')
            same(ownersOf(later.entries), ['c', 'c'], 'and they are its entries')
            c.close()
        },
    },
    {
        name: 'a second open store does not get the entries of an owner that is open',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            await a.add(entry('a1'))
            await b.add(entry('b2'))
            same(keysOf((await b.load()).entries), ['b2'], 'B loads only its own entry')
            same(keysOf((await a.load()).entries), ['a1'], 'A still has its entry')
            a.close()
            b.close()
        },
    },
    {
        name: 'when an owner closes, one other open store of the scope gets its entries through onAdopted, in number order',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            const c = await t.storage().open(scope, 'c')
            await a.add(entry('a1'))
            await a.add(entry('a2'))
            const calls: { store: string; entries: StoredEntry[] }[] = []
            b.onAdopted((entries) => calls.push({ store: 'b', entries }))
            c.onAdopted((entries) => calls.push({ store: 'c', entries }))
            const first = Promise.race([nextAdopted(b), nextAdopted(c)])
            a.close()
            const adopted = await first
            same(keysOf(adopted), ['a1', 'a2'], 'the adopted entries in order')
            // A later operation of each store completed: a second adoption would have come before it.
            await b.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
            await c.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
            same(calls.length, 1, 'one store adopts')
            const [call] = calls
            check(call !== undefined, 'one call')
            same(ownersOf(call.entries), [call.store, call.store], 'the entries are the adopting owner')
            const adopter = call.store === 'b' ? b : c
            same(keysOf((await adopter.load()).entries), ['a1', 'a2'], 'the adopter loads them')
            b.close()
            c.close()
        },
    },
    {
        name: 'two users of one server that are open at the same time do not see the entries of each other',
        async run(t) {
            const server = t.server()
            const alice = await t.storage().open({ server, user: ALICE }, 'a')
            await alice.add(entry('a1'))
            const bob = await t.storage().open({ server, user: BOB }, 'b')
            same(bob.notices, [], 'no purge while alice is open')
            await bob.add(entry('b1'))
            same(keysOf((await bob.load()).entries), ['b1'], 'bob sees only his entry')
            same(keysOf((await alice.load()).entries), ['a1'], 'alice sees only hers')
            alice.close()
            bob.close()
        },
    },
    {
        name: 'open for another user deletes the closed store of the first user and gives the notice queue_purged with the count of its entries',
        async run(t) {
            const server = t.server()
            const alice = await t.storage().open({ server, user: ALICE }, 'a')
            await alice.add(entry('a1'))
            await alice.add(entry('a2'))
            await alice.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
            alice.close()
            const bob = await t.storage().open({ server, user: BOB }, 'b')
            same(bob.notices, [{ code: 'queue_purged', entries: 2 }], 'the notice of the purge')
            const again = await t.storage().open({ server, user: ALICE }, 'a2')
            same(await again.load(), { entries: [], refused: [], limits: null }, 'the store of alice is gone')
            again.close()
            bob.close()
        },
    },
    {
        name: 'open for another user does not delete a store that an open owner holds, and gives no notice',
        async run(t) {
            const server = t.server()
            const alice = await t.storage().open({ server, user: ALICE }, 'a')
            await alice.add(entry('a1'))
            const bob = await t.storage().open({ server, user: BOB }, 'b')
            same(bob.notices, [], 'no notice')
            same(keysOf((await alice.load()).entries), ['a1'], 'the store of alice stays')
            alice.close()
            bob.close()
        },
    },
    {
        name: 'open for the same user on another server deletes nothing',
        async run(t) {
            const [one, two] = [t.server(), t.server()]
            const first = await t.storage().open({ server: one, user: ALICE }, 'a')
            await first.add(entry('a1'))
            first.close()
            const other = await t.storage().open({ server: two, user: ALICE }, 'b')
            same(other.notices, [], 'no notice')
            other.close()
            const back = await t.storage().open({ server: one, user: ALICE }, 'c')
            same(keysOf((await back.load()).entries), ['a1'], 'the store of the first server stays')
            back.close()
        },
    },
    {
        name: 'destroy deletes the entries, the refused writes and the limits, and a new open is empty',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const n1 = await a.add(entry('k1'))
            await a.add(entry('k2'))
            await a.settle(n1, refusal('k1', 2_000))
            await a.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
            await a.destroy()
            await rejects(() => a.add(entry('k3')), 'add after destroy')
            const b = await t.storage().open(scope, 'b')
            same(await b.load(), { entries: [], refused: [], limits: null }, 'a new open after destroy')
            b.close()
        },
    },
    {
        name: 'markClear is kept for each later open of the scope, and destroy takes it away',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            same(await a.clearPending(), false, 'no mark at first')
            await a.add(entry('k1'))
            await a.markClear()
            a.close()
            const b = await t.storage().open(scope, 'b')
            same(await b.clearPending(), true, 'the mark after a new open')
            await b.destroy()
            const c = await t.storage().open(scope, 'c')
            same(await c.clearPending(), false, 'no mark after destroy')
            same(keysOf((await c.load()).entries), [], 'no entry after destroy')
            c.close()
        },
    },
    {
        name: 'each method of a store rejects after close',
        async run(t) {
            const store = await t.storage().open({ server: t.server(), user: ALICE }, 'a')
            const n = await store.add(entry('k1'))
            store.close()
            await rejects(() => store.durable(), 'durable')
            await rejects(() => store.load(), 'load')
            await rejects(() => store.add(entry('k2')), 'add')
            await rejects(() => store.markSent([n], 1), 'markSent')
            await rejects(() => store.clearOlder(n, () => undefined), 'clearOlder')
            await rejects(() => store.settle(n, null), 'settle')
            await rejects(() => store.dismiss('k1'), 'dismiss')
            await rejects(() => store.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 }), 'setLimits')
            await rejects(() => store.markClear(), 'markClear')
            await rejects(() => store.clearPending(), 'clearPending')
            await rejects(() => store.destroy(), 'destroy')
        },
    },
    {
        name: 'a purge of a store with no entry gives no notice',
        async run(t) {
            const server = t.server()
            const alice = await t.storage().open({ server, user: ALICE }, 'a')
            await alice.setLimits({ maxFrameBytes: 1, writeKeyRetentionSeconds: 1 })
            alice.close()
            const bob = await t.storage().open({ server, user: BOB }, 'b')
            same(bob.notices, [], 'no notice')
            bob.close()
            // The purge ran: the limits of alice are gone.
            const again = await t.storage().open({ server, user: ALICE }, 'a2')
            same((await again.load()).limits, null, 'the store of alice was deleted')
            again.close()
        },
    },
    {
        name: 'clearOlder resolves at once with no older entry of another owner, and waits while an open owner holds one',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            const a1 = await a.add(entry('a1'))
            const b2 = await b.add(entry('b2'))
            const waiting = clearOlder(b, b2)
            const a3 = await a.add(entry('a3'))
            check(!waiting.settled(), 'clearOlder of B resolved while A holds an older entry')
            await a.settle(a1, null)
            await waiting.promise
            same(waiting.calls, [], 'clearOlder of B adopted nothing')
            // B sends and settles b2; then A has no older entry of another owner below a3.
            same(await b.settle(b2, null), [], 'B settles b2')
            const mine = clearOlder(a, a3)
            await mine.promise
            same(mine.calls, [], 'clearOlder of A: no older entry of another owner')
            same(keysOf((await a.load()).entries), ['a3'], 'A keeps its entry')
            a.close()
            b.close()
        },
    },
    {
        name: 'clearOlder adopts the older entries of an owner that closes, and gives them in number order',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            await a.add(entry('a1'))
            await a.add(entry('a2'))
            const b3 = await b.add(entry('b3'))
            const adoptions: StoredEntry[][] = []
            b.onAdopted((entries) => adoptions.push(entries))
            const waiting = clearOlder(b, b3)
            a.close()
            await waiting.promise
            same(waiting.calls.length, 1, 'one call of adopted')
            const adopted = waiting.calls[0] ?? []
            same(keysOf(adopted), ['a1', 'a2'], 'the adopted entries in order')
            same(ownersOf(adopted), ['b', 'b'], 'they are the entries of B')
            same(adoptions, [], 'the onAdopted listeners of B did not get them')
            same(keysOf((await b.load()).entries), ['a1', 'a2', 'b3'], 'B holds the three entries')
            const c = await t.storage().open(scope, 'c')
            same((await c.load()).entries, [], 'a third owner loads none of them')
            c.close()
            b.close()
        },
    },
    {
        name: 'clearOlder gives the entries of a dead owner at once, before it waits for a living owner, so that two living owners do not wait for each other',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            // A dies with a1 while no other store is open.
            const a = await t.storage().open(scope, 'a')
            await a.add(entry('a1'))
            a.close()
            const c = await t.storage().open(scope, 'c')
            const c2 = await c.add(entry('c2'))
            const b = await t.storage().open(scope, 'b')
            const b3 = await b.add(entry('b3'))
            const forB = clearOlder(b, b3)
            const adopted = await forB.adopted()
            same(keysOf(adopted), ['a1'], 'B got the entry of the dead owner')
            same(ownersOf(adopted), ['b'], 'it is the entry of B')
            const forC = clearOlder(c, c2)
            // A positive event of the same scope; then both calls still wait (B for c2, C for a1 of B).
            const a1 = adopted[0]?.n ?? -1
            await b.markSent([a1], 7)
            check(!forB.settled(), 'B resolved while c2 of living C is older than b3')
            check(!forC.settled(), 'C resolved while a1 of living B is older than c2')
            // B sends a1 at once (it does not wait for its own call): its settle lets C go on.
            await b.settle(a1, null)
            await forC.promise
            same(forC.calls, [], 'C adopted nothing')
            await c.settle(c2, null)
            await forB.promise
            same(forB.calls.length, 1, 'B got one call of adopted')
            same(keysOf((await b.load()).entries), ['b3'], 'B holds its own entry')
            b.close()
            c.close()
        },
    },
    {
        name: 'two living owners ask for the entries of one dead owner: one adopts them, one time, and the other waits until they are settled',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            await a.add(entry('a1'))
            await a.add(entry('a2'))
            a.close()
            const b = await t.storage().open(scope, 'b')
            const b3 = await b.add(entry('b3'))
            const c = await t.storage().open(scope, 'c')
            const c4 = await c.add(entry('c4'))
            const forB = clearOlder(b, b3)
            const forC = clearOlder(c, c4)
            const first = await Promise.race([forB.adopted().then((entries) => ({ by: b, entries })), forC.adopted().then((entries) => ({ by: c, entries }))])
            same(keysOf(first.entries), ['a1', 'a2'], 'the adopted entries in order')
            const [adopter, other] = first.by === b ? [forB, forC] : [forC, forB]
            same(ownersOf(first.entries), first.by === b ? ['b', 'b'] : ['c', 'c'], 'they are the entries of the adopter')
            // The adopter sends and settles them; then B settles b3: both calls end.
            for (const each of first.entries) await first.by.settle(each.n, null)
            await b.settle(b3, null)
            await Promise.all([forB.promise, forC.promise])
            same(adopter.calls.length, 1, 'the adopter got one call of adopted')
            same(other.calls, [], 'the other owner adopted nothing')
            b.close()
            c.close()
        },
    },
    {
        name: 'clearOlder gives only the adopted entries below its number; the others of that owner go to onAdopted',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            // Each store closes while no other store of the scope is open, so no store adopts at a close.
            const d = await t.storage().open(scope, 'd')
            await d.add(entry('d1'))
            d.close()
            const first = await t.storage().open(scope, 'b')
            const b2 = await first.add(entry('b2'))
            first.close()
            const dAgain = await t.storage().open(scope, 'd')
            await dAgain.add(entry('d3'))
            dAgain.close()
            // Owner b opens again: b2 is its own; d1 and d3 are of the dead owner d.
            const b = await t.storage().open(scope, 'b')
            const fromListener = new Promise<StoredEntry[]>((resolve) => {
                const stop = b.onAdopted((entries) => {
                    stop()
                    resolve(entries)
                })
            })
            const waiting = clearOlder(b, b2)
            await waiting.promise
            same(waiting.calls.map(keysOf), [['d1']], 'adopted gets only the entry below b2')
            const later = await fromListener
            same(keysOf(later), ['d3'], 'onAdopted gets the entry above b2')
            same(ownersOf(later), ['b'], 'it is the entry of B')
            same(keysOf((await b.load()).entries), ['d1', 'b2', 'd3'], 'B holds the three entries in number order')
            b.close()
        },
    },
    {
        name: 'destroy by one store closes every other open store of the scope: its calls and its waiting clearOlder reject with the closed error',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const other = { server: scope.server, user: BOB }
            const a = await t.storage().open(scope, 'a')
            const b = await t.storage().open(scope, 'b')
            const bob = await t.storage().open(other, 'c')
            await a.add(entry('a1'))
            const b2 = await b.add(entry('b2'))
            await bob.add(entry('c1'))
            const waiting = track(b.clearOlder(b2, () => undefined))
            await a.destroy()
            await rejectsClosed(() => waiting.promise, 'the waiting clearOlder of the other store')
            await rejectsClosed(() => b.add(entry('b3')), 'add of the other store')
            await rejectsClosed(() => b.load(), 'load of the other store')
            await rejectsClosed(() => b.settle(b2, null), 'settle of the other store')
            b.close()
            same(keysOf((await bob.load()).entries), ['c1'], 'a store of another scope stays open')
            const c = await t.storage().open(scope, 'd')
            same(await c.load(), { entries: [], refused: [], limits: null }, 'a new open after destroy')
            c.close()
            bob.close()
        },
    },
    {
        name: 'close of the storage ends nothing that a store uses, and an open after it works',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const storage = t.storage()
            const a = await storage.open(scope, 'a')
            await storage.close?.()
            await a.add(entry('a1'))
            a.close()
            await storage.close?.()
            const b = await storage.open(scope, 'b')
            same(keysOf((await b.load()).entries), ['a1'], 'a new open after the close loads the entry of A')
            b.close()
            await storage.close?.()
        },
    },
    {
        name: 'markHeld stores the code of a wait with the entry, a new open loads it, null clears it, and a number that is gone is nothing',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const a = await t.storage().open(scope, 'a')
            const n1 = await a.add(entry('k1'))
            const n2 = await a.add(entry('k2'))
            const gone = await a.add(entry('k3'))
            await a.settle(gone, null)
            same((await a.load()).entries.map((each) => each.heldFor), [null, null], 'heldFor after add')
            await a.markHeld(n1, 'storage')
            await a.markHeld(n2, 'rate_limited')
            await a.markHeld(gone, 'storage')
            await a.markHeld(n2, null)
            a.close()
            const b = await t.storage().open(scope, 'b')
            same(
                (await b.load()).entries.map((each) => [each.key, each.heldFor]),
                [
                    ['k1', 'storage'],
                    ['k2', null],
                ],
                'heldFor after a new open'
            )
            b.close()
        },
    },
    {
        name: 'markSent with null clears sentUnder (the frames did not leave), a new open loads it, and a number that is gone is nothing',
        async run(t) {
            const scope = { server: t.server(), user: ALICE }
            const storage = t.storage()
            const a = await storage.open(scope, 'a')
            const n1 = await a.add(entry('k1'))
            const n2 = await a.add(entry('k2'))
            const gone = await a.add(entry('k3'))
            await a.markSent([n1, n2], 5)
            await a.settle(gone, null)
            await a.markSent([n1, gone], null)
            a.close()
            const b = await storage.open(scope, 'b')
            same(
                (await b.load()).entries.map((each) => [each.key, each.sentUnder]),
                [
                    ['k1', null],
                    ['k2', 5],
                ],
                'sentUnder after markSent with null, after a new open'
            )
            b.close()
        },
    },
]
