import { onTestFinished, vi } from 'vitest'

/**
 * Records what the code under test writes to stderr from now until the end of the test: `console.error`,
 * `console.warn` and `process.stderr.write` (TanStack DB logs a failed live query with `console.error`). The result
 * gives the lines so far.
 */
export function stderrLines(): () => string[] {
    const lines: string[] = []
    const record = (...args: unknown[]) => {
        lines.push(args.map(String).join(' '))
    }
    const spies = [
        vi.spyOn(console, 'error').mockImplementation(record),
        vi.spyOn(console, 'warn').mockImplementation(record),
        vi.spyOn(process.stderr, 'write').mockImplementation((chunk: string | Uint8Array) => {
            lines.push(String(chunk))
            return true
        }),
    ]
    onTestFinished(() => {
        for (const spy of spies) spy.mockRestore()
    })
    return () => [...lines]
}
import type { Row } from '../src/index.ts'

/**
 * The view with a subscriber until the end of the test, as a mounted component has one. TanStack DB cleans up a live
 * query that has no subscriber `gcTime` (5 s) after its preload, and its subscriptions end with it. A test that reads a
 * view after a slow await (a server start or restart, a reconnect, a write of another client) must not depend on the
 * time of that await: it mounts the view. Call it inside a test; the subscription ends when the test ends.
 */
export function mounted<T extends { subscribeChanges(callback: () => void): { unsubscribe(): void } }>(view: T): T {
    const subscription = view.subscribeChanges(() => {})
    onTestFinished(() => subscription.unsubscribe())
    return view
}

/**
 * Resolves when `check` is true: at once, or at the event of `listen` after which it is true. `listen` adds a listener
 * and gives the function that removes it (the form of TanStack DB's `on` and of the connection's `onReady`).
 */
export function untilEvent(listen: (listener: () => void) => () => void, check: () => boolean): Promise<void> {
    if (check()) {
        return Promise.resolve()
    }
    return new Promise((resolve) => {
        const stop = listen(() => {
            if (check()) {
                stop()
                resolve()
            }
        })
    })
}

/** A collection whose subset loads can be watched. */
interface Loading {
    readonly isLoadingSubset: boolean
    on(event: 'loadingSubset:change', listener: () => void): () => void
}

/** Resolves when no subset load of `collection` is in flight. */
export function untilLoaded(collection: Loading): Promise<void> {
    return untilEvent((listener) => collection.on('loadingSubset:change', listener), () => !collection.isLoadingSubset)
}

/** Waits for a condition, and fails with a message at the deadline. A function `what` is called at the deadline, so that
 * the message can tell the state of that time. */
export async function waitFor(condition: () => boolean, what: string | (() => string), deadlineMs = 15_000): Promise<void> {
    const end = Date.now() + deadlineMs
    while (!condition()) {
        if (Date.now() > end) {
            throw new Error(`Timed out after ${deadlineMs} ms waiting for: ${typeof what === 'string' ? what : what()}`)
        }
        await new Promise((r) => setTimeout(r, 10))
    }
}

/** A fixed ULID for a short name: `0`, the name's bytes as upper-case hex, then `0`s. The same text as the Rust `test_id`. */
export function testId(name: string): string {
    const bytes = new TextEncoder().encode(name)
    if (bytes.length === 0 || bytes.length > 12) throw new Error(`a test id name has 1 to at most 12 bytes: ${name}`)
    const hex = Array.from(bytes, (byte) => byte.toString(16).toUpperCase().padStart(2, '0')).join('')
    return `0${hex}`.padEnd(26, '0')
}

/** The name that `testId` made `id` of; an id that is not a test id comes back as it is. */
export function nameOf(id: string): string {
    const hex = /^0((?:[0-9A-F]{2})+?)(?:00)*0?$/.exec(id)?.[1]
    if (id.length !== 26 || hex === undefined) return id
    const bytes = Uint8Array.from(hex.match(/../g) ?? [], (pair) => Number.parseInt(pair, 16))
    const name = new TextDecoder('utf-8', { fatal: false }).decode(bytes)
    return testId(name) === id ? name : id
}

/** A public note named `name` of the user named `owner`: its id is `testId(name)` and its owner `testId(owner)`. */
export function note(name: string, owner: string, extra: Partial<Row> = {}): Row {
    return { id: testId(name), title: `Note ${name}`, private: false, owner: testId(owner), ...extra }
}

/** The field and values of a key load: a `where` that is `in(field, values)` or ends in it (an `and`). */
export function keyLoadOf(where: unknown): { field: string; values: readonly unknown[] } | null {
    if (typeof where !== 'object' || where === null || !('type' in where) || where.type !== 'func' || !('name' in where) || !('args' in where) || !Array.isArray(where.args)) {
        return null
    }
    if (where.name === 'and') {
        return keyLoadOf(where.args.at(-1))
    }
    const [ref, list] = where.args as unknown[]
    if (where.name !== 'in' || typeof ref !== 'object' || ref === null || !('path' in ref) || !Array.isArray(ref.path)) {
        return null
    }
    if (typeof list !== 'object' || list === null || !('value' in list) || !Array.isArray(list.value)) {
        return null
    }
    return { field: String(ref.path.at(-1)), values: list.value }
}

/** A collection whose changes can be watched (a TanStack DB collection or a live query). */
interface Changing {
    subscribeChanges(callback: () => void, options: { includeInitialState: boolean }): { unsubscribe(): void }
}

/** Resolves when `check` is true: at once, or at the change of one of `collections` after which it is true. */
export function untilChanged(collections: readonly Changing[], check: () => boolean): Promise<void> {
    if (check()) {
        return Promise.resolve()
    }
    return new Promise((resolve) => {
        const subscriptions: { unsubscribe(): void }[] = []
        const done = () => {
            if (!check()) {
                return
            }
            for (const subscription of subscriptions.splice(0)) {
                subscription.unsubscribe()
            }
            resolve()
        }
        for (const collection of collections) {
            // With the initial state, so that the subscription has seen each row and gets its delete.
            subscriptions.push(collection.subscribeChanges(done, { includeInitialState: true }))
        }
    })
}
