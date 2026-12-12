// The functions that e2e/storage/idb-contract.spec.ts and idb-tabs.spec.ts call in a page: the contract suite on the
// IndexedDB adapter, and helpers that keep one store of the page in a variable. e2e/storage/serve.ts bundles this file
// with esbuild; the functions are also on the global `ferrobaseQueue`. A test calls
// `page.evaluate(() => ferrobaseQueue.<name>(...))`; each function returns JSON.

import { indexedDbQueue, indexedDbQueueOfFormat } from '../../src/idb-queue.ts'
import type { QueueStore, StoredEntry } from '../../src/queue-storage.ts'
import { CONTRACT } from '../queue-contract.ts'
import { documentState, keepOpen, keptState } from './storage-facts-entry.ts'

export const contractNames: string[] = CONTRACT.map((each) => each.name)

/** Runs case `index` of the contract with `indexedDbQueue()` as the storage. */
export async function runContract(index: number): Promise<{ name: string; ok: boolean; message: string }> {
    const contractCase = CONTRACT[index]
    if (contractCase === undefined) return { name: '', ok: false, message: `the contract has no case ${index}` }
    try {
        await contractCase.run({ storage: () => indexedDbQueue(), server: () => `https://contract-${crypto.randomUUID()}.test` })
        return { name: contractCase.name, ok: true, message: '' }
    } catch (error) {
        // Firefox's and WebKit's `stack` holds no message (Chromium's does): the message goes first, then the stack.
        return { name: contractCase.name, ok: false, message: error instanceof Error ? `${error.message}\n${error.stack ?? ''}` : String(error) }
    }
}

let store: QueueStore | null = null
const numbers = new Map<string, number>()
const adoptedKeys: string[] = []
const adoptedWaiters: ((keys: string[]) => void)[] = []
let clearOlderKeys: string[] = []
const clearOlderWaiters: { count: number; resolve: (keys: string[]) => void }[] = []

function current(): QueueStore {
    if (store === null) throw new Error('the page has no open store')
    return store
}

function remember(entries: StoredEntry[]): string[] {
    for (const entry of entries) numbers.set(entry.key, entry.n)
    return entries.map((entry) => entry.key)
}

/** Opens the page's store. */
export async function openStore(
    server: string,
    user: string,
    owner: string,
    format?: number
): Promise<{ mode: string; notices: { code: string; entries: number }[] }> {
    const opened = await (format === undefined ? indexedDbQueue() : indexedDbQueueOfFormat(format)).open({ server, user }, owner)
    store = opened
    opened.onAdopted((entries) => {
        const keys = remember(entries)
        adoptedKeys.push(...keys)
        for (const waiter of adoptedWaiters.splice(0)) waiter(keys)
    })
    return { mode: opened.mode, notices: opened.notices.map((notice) => ({ ...notice })) }
}

export async function loadStore(): Promise<{ keys: string[]; owners: string[] }> {
    const { entries } = await current().load()
    return { keys: remember(entries), owners: entries.map((entry) => entry.owner) }
}

const LETTERS = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_'

/** `count` random letters: a text that the browser cannot compress (Chromium compresses the values of IndexedDB). */
function randomText(count: number): string {
    const bytes = new Uint8Array(count)
    // `getRandomValues` fills at most 65 536 bytes in one call.
    for (let start = 0; start < count; start += 65_536) crypto.getRandomValues(bytes.subarray(start, Math.min(count, start + 65_536)))
    let text = ''
    for (const byte of bytes) text += LETTERS[byte & 63]
    return text
}

/** Adds an entry with `opsBytes` characters of random ops text (a small text when left out); resolves with its number. */
export async function addEntry(key: string, opsBytes?: number): Promise<number> {
    const ops = opsBytes === undefined ? '[]' : `["${randomText(Math.max(0, opsBytes - 4))}"]`
    const n = await current().add({ key, ops, mutations: '[]', createdAt: Date.now(), sentUnder: null, bytes: ops.length })
    numbers.set(key, n)
    return n
}

/** `addEntry` that gives the outcome in place of a rejection. */
export async function tryAdd(key: string, opsBytes: number): Promise<{ ok: boolean; error: string; message: string }> {
    try {
        await addEntry(key, opsBytes)
        return { ok: true, error: '', message: '' }
    } catch (error) {
        return error instanceof Error ? { ok: false, error: error.name, message: error.message } : { ok: false, error: String(error), message: '' }
    }
}

/** Resolves at the next `onAdopted` call, with its keys. */
export function adopted(): Promise<string[]> {
    return new Promise((resolve) => adoptedWaiters.push(resolve))
}

export function adoptedSoFar(): string[] {
    return [...adoptedKeys]
}

export async function settleEntry(n: number): Promise<void> {
    await current().settle(n, null)
}

/** Settles the entry of `key` (a key that this page added, loaded or adopted). */
export async function settleKey(key: string): Promise<void> {
    const n = numbers.get(key)
    if (n === undefined) throw new Error(`the page knows no entry ${key}`)
    await current().settle(n, null)
}

/** Resolves when `clearOlder(n)` resolves, with the keys that it gave to `adopted`, in order. */
export async function clearOlderOf(n: number): Promise<string[]> {
    clearOlderKeys = []
    await current().clearOlder(n, (entries) => {
        clearOlderKeys.push(...remember(entries))
        for (const waiter of [...clearOlderWaiters]) {
            if (clearOlderKeys.length >= waiter.count) {
                clearOlderWaiters.splice(clearOlderWaiters.indexOf(waiter), 1)
                waiter.resolve([...clearOlderKeys])
            }
        }
    })
    return [...clearOlderKeys]
}

/** The keys that the running `clearOlder` gave to `adopted` so far. */
export function adoptedByClearOlder(): string[] {
    return [...clearOlderKeys]
}

/** Resolves when the running `clearOlder` has given `count` keys to `adopted`, with those keys. */
export function untilClearOlderAdopted(count: number): Promise<string[]> {
    if (clearOlderKeys.length >= count) return Promise.resolve([...clearOlderKeys])
    return new Promise((resolve) => clearOlderWaiters.push({ count, resolve }))
}

export async function destroyStore(): Promise<void> {
    await current().destroy()
    store = null
}

export function closeStore(): void {
    current().close()
    store = null
}

export async function databaseNames(): Promise<string[]> {
    return (await indexedDB.databases()).flatMap((each) => (each.name === undefined ? [] : [each.name])).sort()
}

/** Resolves when the lock `name` is free (a queued request that is granted and released at once). */
export async function waitFree(name: string): Promise<'free'> {
    return navigator.locks.request(name, () => 'free' as const)
}

/** The count of the pending requests of the origin for the lock `name`. */
export async function pendingCount(name: string): Promise<number> {
    const snapshot = await navigator.locks.query()
    return (snapshot.pending ?? []).filter((each) => each.name === name).length
}

// Each lock request of the page by lock name, counted by a wrapper of `request` (the renewals of the IndexedDB adapter
// make NEW requests: the tests count them). The wrapper is on `LockManager.prototype`, not on the object that
// `navigator.locks` gives: WebKit collects that object when no script holds it, and the next `navigator.locks` is a
// new object without a property that was set on the old one.
const requested = new Map<string, number>()
const requestWaiters: { name: string; count: number; resolve: (count: number) => void }[] = []
if (typeof LockManager !== 'undefined') {
    const original = LockManager.prototype.request
    Object.defineProperty(LockManager.prototype, 'request', {
        configurable: true,
        value(this: LockManager, ...args: unknown[]): unknown {
            const name = args[0]
            if (typeof name === 'string') {
                const count = (requested.get(name) ?? 0) + 1
                requested.set(name, count)
                for (const waiter of [...requestWaiters]) {
                    if (waiter.name === name && count >= waiter.count) {
                        requestWaiters.splice(requestWaiters.indexOf(waiter), 1)
                        waiter.resolve(count)
                    }
                }
            }
            return Reflect.apply(original, this, args)
        },
    })
}

/** The count of the lock requests of this page for the lock `name` so far. */
export function requestCount(name: string): number {
    return requested.get(name) ?? 0
}

/** Resolves when this page has made `count` lock requests for the lock `name`, with the count. */
export function untilRequests(name: string, count: number): Promise<number> {
    const now = requested.get(name) ?? 0
    if (now >= count) return Promise.resolve(now)
    return new Promise((resolve) => requestWaiters.push({ name, count, resolve }))
}

/**
 * Posts the message of another owner's page on the channel of the scope (`hidden` with `persisted`: that page goes into
 * the back/forward cache; `shown`: it came back), as that page would, and resolves when a channel object of this page
 * made AFTER the store's own got it: the store's object got it before (the channel objects of one page get a message in
 * the order in which they were made).
 */
export function tellOwner(server: string, user: string, type: 'hidden' | 'shown', owner: string): Promise<void> {
    const name = `ferrobase-queue:${server}:${user}`
    const listener = new BroadcastChannel(name)
    const heard = new Promise<void>((resolve) => {
        listener.onmessage = () => {
            listener.close()
            resolve()
        }
    })
    const sender = new BroadcastChannel(name)
    sender.postMessage(type === 'hidden' ? { type, owner, persisted: true } : { type, owner })
    sender.close()
    return heard
}

let ownerMessage: Promise<void> = Promise.resolve()

/** Starts to listen for the message `type` of `owner` on the channel of the scope (`heardOwnerMessage` waits for it). */
export function listenOwnerMessage(server: string, user: string, type: string, owner: string): void {
    const listener = new BroadcastChannel(`ferrobase-queue:${server}:${user}`)
    ownerMessage = new Promise((resolve) => {
        listener.onmessage = (event: MessageEvent) => {
            const data: unknown = event.data
            if (typeof data === 'object' && data !== null && 'type' in data && 'owner' in data && data.type === type && data.owner === owner) {
                listener.close()
                resolve()
            }
        }
    })
}

/** Resolves when the message of `listenOwnerMessage` came. */
export function heardOwnerMessage(): Promise<void> {
    return ownerMessage
}

export { documentState, keepOpen, keptState }

export const api = {
    contractNames,
    runContract,
    openStore,
    loadStore,
    addEntry,
    tryAdd,
    adopted,
    adoptedSoFar,
    settleEntry,
    settleKey,
    clearOlderOf,
    adoptedByClearOlder,
    untilClearOlderAdopted,
    destroyStore,
    closeStore,
    databaseNames,
    waitFree,
    pendingCount,
    requestCount,
    untilRequests,
    tellOwner,
    listenOwnerMessage,
    heardOwnerMessage,
    documentState,
    keepOpen,
    keptState,
}

declare global {
    var ferrobaseQueue: typeof api
}

globalThis.ferrobaseQueue = api
