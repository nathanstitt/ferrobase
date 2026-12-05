// Filings and key sets (2b spec sections 11.2 to 11.4). A key set is one set of values of one field of one
// collection, with the expand paths below it: for example the `id` values of `expand/authors` with the paths
// `['user']`. One key subscription of the connection serves it. A row that a holder of the connection holds needs
// a value in a key set for each child node of its paths (forward `row[f]` in the set (target, `id`, the rest of
// the paths); back `row.id` in the set (child, `f`, the rest of the paths)): this is a filing. A lazy load of a
// join or an include also needs values (`Filing.load`). The ledger of each key set counts the needs; the key
// subscription follows the ledger.
//
// Every frame is applied in one pass with no `await` (`Filing.pass`), in five steps: 1. the counts (and the
// prefetched values, with the frame's `seq`); 2. the expanded rows, under their holders, the deepest first;
// 3. the frame's own rows; 4. and 5. the releases, then one `keys` change for each key set that changed. A pass
// that throws undoes every step: the ledgers, the holder tables, this file's own maps, and the stores (with the
// inverse writes).

import type { Connection, KeySubscription } from './connection.ts'
import { expandNodes, type PlanNode, restPaths } from './expand.ts'
import { KeyLedger } from './key-ledger.ts'
import { type ExpandedNode, FerrobaseError, type Row } from './protocol.ts'
import type { CompiledCollection } from './schema.ts'
import type { CollectionWrite, SubsetRows } from './subset-rows.ts'

/** Runs `compute` on a collection's holder table and writes its result to the collection's store in one transaction. */
export type FileRows = (compute: (rows: SubsetRows) => CollectionWrite[]) => Promise<void>

/** What the filing needs of a registered collection. */
export interface FilingTarget {
    readonly definition: CompiledCollection
    file: FileRows
    /** Holds the collection live; the result ends the hold. */
    hold(): () => void
    /** Adds (`failing`) or removes an error of the collection's health. */
    report(error: FerrobaseError, failing: boolean): void
}

/** The key set that a node of a plan needs values in. */
export interface KeySpec {
    readonly address: string
    readonly field: string
    readonly paths: readonly string[]
}

/** A value that something needs in a key set. */
export interface Need {
    readonly set: KeySet
    readonly value: string
}

/** The child nodes of a root (a subset, or a key set): for each, its node and its key set. */
interface Child {
    readonly node: PlanNode
    readonly spec: KeySpec
}

/** The value that a row needs in the key set of a child node; null for a null link. */
function needValue(row: Row, node: PlanNode): string | null {
    const value = node.link.kind === 'forward' ? row[node.link.field] : row.id
    return typeof value === 'string' && value !== '' ? value : null
}

/** The value of a row in a key set: the row's field. */
function rowValue(row: Row, field: string): string | null {
    const value = row[field]
    return typeof value === 'string' && value !== '' ? value : null
}

function specKey(spec: KeySpec): string {
    return `${spec.address}|${spec.field}|${spec.paths.join(',')}`
}

/**
 * A holder of rows with expand paths: the needs of each row that it holds. A filer with no paths needs nothing.
 */
export class Filer {
    readonly children: readonly Child[]
    readonly filings = new Map<string, Need[]>()

    constructor(paths: readonly string[], root: CompiledCollection & { address: string }, schemaOf: (address: string) => CompiledCollection | undefined) {
        const nodes = paths.length === 0 ? [] : expandNodes(paths, root, schemaOf)
        this.children = nodes
            .filter((node) => node.parent === null)
            .map((node) => ({
                node,
                spec: { address: node.collection, field: node.link.kind === 'forward' ? 'id' : node.link.field, paths: restPaths(paths, node.path) },
            }))
    }
}

/** A load that waits until all its values are live. */
interface Waiter {
    readonly values: readonly string[]
    resolve(receipt: Promise<void>): void
    reject(error: FerrobaseError): void
}

/** One key set of the connection: its ledger, its key subscription, and which value holds each of its rows. */
export class KeySet {
    readonly ledger: KeyLedger
    readonly filer: Filer
    sub: KeySubscription | null = null
    // How many needs the set has (the sum of the counts of its ledger).
    total = 0
    // The value that holds each row of the set in the target: the row's field, as the last row of it gave it.
    readonly valueOf = new Map<string, string>()
    readonly rowsOf = new Map<string, Set<string>>()
    // Values that the server refused for good, while something needs them.
    readonly refused = new Map<string, FerrobaseError>()
    readonly waiters = new Set<Waiter>()
    // The values whose count is above 0.
    readonly counted = new Set<string>()
    // The server ended the key subscription: loads of the set fail with this error until nothing needs the set.
    failure: FerrobaseError | null = null
    // The hold on the target, while something needs a value.
    hold: (() => void) | null = null
    disposed = false

    constructor(
        readonly key: string,
        readonly spec: KeySpec,
        filer: Filer,
        log: () => (() => void)[] | null
    ) {
        this.filer = filer
        this.ledger = new KeyLedger(log)
    }

    /** The name of the holder of the rows of one value in the target's holder table. */
    holder(value: string): string {
        return `k:${this.key}:${value}`
    }
}

/** One level of a frame: the rows that a filer holds after the frame, those that leave it, and its own store write. */
interface Level {
    readonly filer: Filer
    readonly upserts: readonly Row[]
    readonly leaves: readonly string[]
    readonly expanded: readonly ExpandedNode[] | undefined
    readonly seq: number | undefined
    readonly write: () => void
}

interface Pass {
    readonly log: (() => void)[]
    readonly compensations: (() => void)[]
    readonly releases: Need[]
    readonly dirty: Set<KeySet>
    readonly prefetched: Need[]
    readonly receipts: Promise<void>[]
    readonly redo: (() => void)[]
}

/** A lazy load that a key set serves. */
export interface KeyLoad {
    /** `true` when every value is live now; else a promise that resolves when they are. */
    readonly ready: true | Promise<void>
    /** Gives back the needs of the load. Runs once. */
    release(): void
}

/** The key sets and the passes of one connection. */
export class Filing {
    private readonly sets = new Map<string, KeySet>()
    private current: Pass | null = null

    constructor(
        private readonly connection: Connection,
        private readonly targetOf: (address: string) => FilingTarget | undefined
    ) {}

    /** The undo log of the pass that runs now, or null. */
    readonly log = (): (() => void)[] | null => this.current?.log ?? null

    /** A pass is open now. */
    get active(): boolean {
        return this.current !== null
    }

    /** Puts an inverse store write in the pass that runs now (the store wrote and committed). */
    compensate(inverse: () => void): void {
        this.current?.compensations.push(inverse)
    }

    /** Puts a store receipt in the pass that runs now: the loads that the pass makes ready wait for it. */
    receipt(receipt: Promise<void>): void {
        this.current?.receipts.push(receipt)
    }

    /**
     * Runs `body` in a pass. In a pass that is open already, `body` runs in it. At the end of the outermost pass the
     * releases run (a value whose count goes to 0 lets go of its rows at once), then each key set that changed sends
     * its change. When the pass throws, all its changes are undone and the error is thrown again.
     */
    pass<T>(body: () => T): T {
        if (this.current !== null) {
            return body()
        }
        const pass: Pass = { log: [], compensations: [], releases: [], dirty: new Set(), prefetched: [], receipts: [], redo: [] }
        this.current = pass
        let result: T
        try {
            result = body()
            this.runReleases(pass)
        } catch (error) {
            this.current = null
            for (const undo of pass.log.reverse()) {
                undo()
            }
            for (const inverse of pass.compensations.reverse()) {
                inverse()
            }
            for (const again of pass.redo) {
                again()
            }
            throw error
        }
        this.current = null
        this.settle(pass)
        return result
    }

    /** Applies one level of a frame (with its expanded rows) in the pass that runs now. */
    fileLevel(level: Level): void {
        const pass = this.open()
        const { filer, upserts, expanded, seq } = level
        if (filer.children.length > 0) {
            // Step 1: the new needs first, so that a link change adds its new value before it lets go of the old one.
            for (const row of upserts) {
                const id = String(row.id)
                const next = filer.children.flatMap(({ node, spec }) => {
                    const value = needValue(row, node)
                    return value === null ? [] : [{ set: this.keySet(spec), value }]
                })
                for (const need of next) {
                    this.need(need)
                }
                const old = filer.filings.get(id)
                this.setIn(filer.filings, id, next)
                if (old) {
                    pass.releases.push(...old)
                }
            }
            for (const id of level.leaves) {
                const old = filer.filings.get(id)
                if (old) {
                    this.setIn(filer.filings, id, undefined)
                    pass.releases.push(...old)
                }
            }
            // The prefetched values, and the expanded rows of each child node: they go in before the rows that need them.
            for (const { node, spec } of filer.children) {
                const entry = expanded?.find((candidate) => candidate.path === node.path)
                if (entry === undefined) {
                    continue
                }
                const set = this.keySet(spec)
                const capped = new Set(entry.capped ?? [])
                if (seq !== undefined) {
                    for (const row of upserts) {
                        const value = needValue(row, node)
                        if (value !== null && !(node.link.kind === 'back' && capped.has(String(row.id)))) {
                            set.ledger.prefetched(value, seq)
                            pass.prefetched.push({ set, value })
                        }
                    }
                }
                const prefix = `${node.path}.`
                const below = (expanded ?? []).filter((candidate) => candidate.path.startsWith(prefix)).map((candidate) => ({ ...candidate, path: candidate.path.slice(prefix.length) }))
                // A prefetched row that no need claims does not go in.
                const rows = entry.rows.filter((row) => {
                    const value = rowValue(row, set.spec.field)
                    return value !== null && set.ledger.count(value) > 0
                })
                this.fileLevel(this.setLevel(set, rows, [], below, seq))
            }
        } else {
            for (const id of level.leaves) {
                const old = filer.filings.get(id)
                if (old) {
                    this.setIn(filer.filings, id, undefined)
                    pass.releases.push(...old)
                }
            }
        }
        level.write()
    }

    /**
     * The level of rows of a key set: each row of `upserts` goes under the holder of its current value (and leaves
     * the holder of its old value); each id of `leaves` leaves the set.
     */
    setLevel(set: KeySet, upserts: readonly Row[], leaves: readonly string[], expanded: readonly ExpandedNode[] | undefined, seq: number | undefined): Level {
        const moves: { row: Row; value: string; old: string | undefined }[] = []
        for (const row of upserts) {
            const value = rowValue(row, set.spec.field)
            if (value === null) {
                continue
            }
            const id = String(row.id)
            const old = set.valueOf.get(id)
            this.moveRow(set, id, value)
            moves.push({ row, value, old })
        }
        const gone: { id: string; old: string }[] = []
        for (const id of leaves) {
            const old = set.valueOf.get(id)
            if (old !== undefined) {
                this.moveRow(set, id, undefined)
                gone.push({ id, old })
            }
        }
        return {
            filer: set.filer,
            upserts: moves.map((move) => move.row),
            leaves: gone.map((entry) => entry.id),
            expanded,
            seq,
            write: () => {
                if (moves.length === 0 && gone.length === 0) {
                    return
                }
                this.fileInto(set.spec.address, (rows) => [
                    ...moves.flatMap(({ row, value, old }) => [
                        ...rows.applyInsert(set.holder(value), row),
                        ...(old !== undefined && old !== value ? rows.applyDelete(set.holder(old), String(row.id)) : []),
                    ]),
                    ...gone.flatMap(({ id, old }) => rows.applyDelete(set.holder(old), id)),
                ])
            },
        }
    }

    /** The key set of a spec; it is made at the first call (in a pass, the pass's undo removes a new one). */
    keySet(spec: KeySpec): KeySet {
        const key = specKey(spec)
        const found = this.sets.get(key)
        if (found !== undefined) {
            return found
        }
        const target = this.targetOf(spec.address)
        if (target === undefined) {
            throw new FerrobaseError(
                'unregistered_collection',
                `The collection "${spec.address}" is not registered on this connection: make it with createFerrobaseCollection`
            )
        }
        const filer = new Filer(spec.paths, { ...target.definition, address: spec.address }, (address) => this.targetOf(address)?.definition)
        const set = new KeySet(key, spec, filer, this.log)
        this.sets.set(key, set)
        this.current?.log.push(() => {
            if (this.sets.get(key) === set) {
                this.sets.delete(key)
            }
        })
        return set
    }

    /**
     * A lazy load of `values` in a key set. It needs each value; it is ready when every value is live. It fails when
     * the server refuses one of its values or ends the key subscription.
     */
    load(spec: KeySpec, values: readonly string[], signal?: AbortSignal): KeyLoad {
        const distinct = [...new Set(values)]
        const set = this.pass(() => {
            const made = this.keySet(spec)
            for (const value of distinct) {
                this.need({ set: made, value })
            }
            return made
        })
        // In the pass of a frame that throws later, the needs go with the pass's undo: they are made again after it.
        this.current?.redo.push(() =>
            this.pass(() => {
                for (const value of distinct) {
                    this.need({ set, value })
                }
            })
        )
        let released = false
        const release = () => {
            if (released) {
                return
            }
            released = true
            const give = () =>
                this.pass(() => {
                    this.open().releases.push(...distinct.map((value) => ({ set, value })))
                })
            give()
            this.current?.redo.push(give)
        }
        const failure = this.failureOf(set, distinct)
        if (failure !== null) {
            return { ready: Promise.reject(failure), release }
        }
        if (distinct.every((value) => set.ledger.isLive(value))) {
            return { ready: true, release }
        }
        const ready = new Promise<void>((resolve, reject) => {
            const waiter: Waiter = {
                values: distinct,
                resolve: (receipt) => {
                    set.waiters.delete(waiter)
                    resolve(receipt)
                },
                reject: (error) => {
                    set.waiters.delete(waiter)
                    reject(error)
                },
            }
            set.waiters.add(waiter)
            // An aborted load resolves with no rows: core ignores its result.
            signal?.addEventListener('abort', () => waiter.resolve(Promise.resolve()), { once: true })
        })
        return { ready, release }
    }

    /**
     * Resolves when every value that the key sets of `address` need is live, or refused, or its set failed: after a
     * new sync run of that collection, its key sets have filed their rows again.
     */
    settled(address: string): Promise<void> {
        const waits = [...this.sets.values()]
            .filter((set) => set.spec.address === address && set.failure === null)
            .map((set) => {
                const values = [...set.counted].filter((value) => !set.refused.has(value))
                if (values.every((value) => set.ledger.isLive(value))) {
                    return Promise.resolve()
                }
                return new Promise<void>((resolve) => {
                    const waiter: Waiter = {
                        values,
                        resolve: () => {
                            set.waiters.delete(waiter)
                            resolve()
                        },
                        reject: () => {
                            set.waiters.delete(waiter)
                            resolve()
                        },
                    }
                    set.waiters.add(waiter)
                })
            })
        return Promise.all(waits).then(() => undefined)
    }

    /** Lets go of needs (a filer that ends, or the cleanup of its collection). */
    release(needs: readonly Need[]): void {
        this.pass(() => {
            this.open().releases.push(...needs)
        })
    }

    /**
     * The collection of `address` was cleaned up or replaced: the rows of its key sets left its store. Each such key
     * set lets go of its rows (and of their needs), and asks the server again for every value that it needs.
     */
    targetCleanedUp(address: string): void {
        const sets = [...this.sets.values()].filter((set) => set.spec.address === address)
        if (sets.length === 0) {
            return
        }
        this.pass(() => {
            const pass = this.open()
            for (const set of sets) {
                for (const id of [...set.valueOf.keys()]) {
                    this.moveRow(set, id, undefined)
                    const old = set.filer.filings.get(id)
                    if (old) {
                        this.setIn(set.filer.filings, id, undefined)
                        pass.releases.push(...old)
                    }
                }
                pass.dirty.add(set)
            }
        })
        // Each value goes in the remove and the add of one frame: the server answers it again in full. The key
        // subscription stays, so that the numbers of its frames keep rising for the ledger.
        for (const set of sets) {
            if (set.sub !== null && !set.disposed && set.failure === null) {
                set.ledger.reset()
                const again = set.ledger.flush().add
                if (again.length > 0) {
                    set.sub.change({ add: again, remove: again })
                }
            }
        }
    }

    // The pass that runs now; a method that needs one is only called in a pass.
    private open(): Pass {
        if (this.current === null) {
            throw new Error('a filing step ran outside a pass')
        }
        return this.current
    }

    private need(need: Need) {
        const pass = this.open()
        need.set.ledger.need(need.value)
        this.bump(need.set, 1)
        if (!need.set.counted.has(need.value)) {
            need.set.counted.add(need.value)
            pass.log.push(() => need.set.counted.delete(need.value))
        }
        pass.dirty.add(need.set)
    }

    private bump(set: KeySet, by: 1 | -1) {
        set.total += by
        this.open().log.push(() => {
            set.total -= by
        })
    }

    // Step 5: each released need counts down; a value at 0 lets go of its rows at once, and their needs follow.
    private runReleases(pass: Pass) {
        for (let need = pass.releases.shift(); need !== undefined; need = pass.releases.shift()) {
            const { set, value } = need
            set.ledger.release(value)
            this.bump(set, -1)
            pass.dirty.add(set)
            if (set.ledger.count(value) === 0) {
                set.counted.delete(value)
                pass.log.push(() => set.counted.add(value))
                this.dropValue(pass, set, value)
            }
        }
    }

    private dropValue(pass: Pass, set: KeySet, value: string) {
        set.ledger.takePrefetched(value)
        if (set.refused.has(value)) {
            const error = set.refused.get(value)
            set.refused.delete(value)
            pass.log.push(() => {
                if (error !== undefined) {
                    set.refused.set(value, error)
                }
            })
        }
        const ids = [...(set.rowsOf.get(value) ?? [])]
        if (ids.length === 0) {
            return
        }
        // The rows leave first, then the rows that they needed: no row points for a moment to a row that has left.
        this.fileInto(set.spec.address, (rows) => rows.release(set.holder(value)))
        for (const id of ids) {
            this.moveRow(set, id, undefined)
            const old = set.filer.filings.get(id)
            if (old) {
                this.setIn(set.filer.filings, id, undefined)
                pass.releases.push(...old)
            }
        }
    }

    private fileInto(address: string, compute: (rows: SubsetRows) => CollectionWrite[]) {
        const target = this.targetOf(address)
        if (target === undefined) {
            return
        }
        this.receipt(target.file(compute))
    }

    // Puts the row of a key set under a value (undefined: the row leaves the set), with its undo.
    private moveRow(set: KeySet, id: string, value: string | undefined) {
        const old = set.valueOf.get(id)
        if (old === value) {
            return
        }
        if (old !== undefined) {
            const rows = set.rowsOf.get(old)
            rows?.delete(id)
            if (rows?.size === 0) {
                set.rowsOf.delete(old)
            }
        }
        if (value === undefined) {
            set.valueOf.delete(id)
        } else {
            set.valueOf.set(id, value)
            const rows = set.rowsOf.get(value) ?? new Set()
            rows.add(id)
            set.rowsOf.set(value, rows)
        }
        this.open().log.push(() => this.moveRowBack(set, id, value, old))
    }

    private moveRowBack(set: KeySet, id: string, value: string | undefined, old: string | undefined) {
        if (value !== undefined) {
            const rows = set.rowsOf.get(value)
            rows?.delete(id)
            if (rows?.size === 0) {
                set.rowsOf.delete(value)
            }
        }
        if (old === undefined) {
            set.valueOf.delete(id)
        } else {
            set.valueOf.set(id, old)
            const rows = set.rowsOf.get(old) ?? new Set()
            rows.add(id)
            set.rowsOf.set(old, rows)
        }
    }

    private setIn<V>(map: Map<string, V>, key: string, value: V | undefined) {
        const had = map.has(key)
        const old = map.get(key)
        if (value === undefined) {
            map.delete(key)
        } else {
            map.set(key, value)
        }
        this.open().log.push(() => {
            if (had) {
                map.set(key, old as V)
            } else {
                map.delete(key)
            }
        })
    }

    private failureOf(set: KeySet, values: readonly string[]): FerrobaseError | null {
        if (set.failure !== null) {
            return set.failure
        }
        for (const value of values) {
            const refused = set.refused.get(value)
            if (refused !== undefined) {
                return refused
            }
        }
        return null
    }

    // Steps 4 and 5 on the wire: one change for each key set that changed, with the prefetch numbers of its added
    // values. Then the loads that are ready settle, and a set that nothing needs ends.
    private settle(pass: Pass) {
        const since = new Map<KeySet, Map<string, number>>()
        for (const { set, value } of pass.prefetched) {
            const seq = set.ledger.takePrefetched(value)
            if (seq !== undefined) {
                const numbers = since.get(set) ?? new Map<string, number>()
                numbers.set(value, seq)
                since.set(set, numbers)
            }
        }
        const receipt = Promise.all(pass.receipts).then(() => undefined)
        for (const set of pass.dirty) {
            if (set.disposed) {
                continue
            }
            if (set.failure === null) {
                this.send(set, since.get(set) ?? new Map())
            }
            this.settleWaiters(set, receipt)
            this.reconcile(set)
        }
    }

    private send(set: KeySet, since: ReadonlyMap<string, number>) {
        const change = set.ledger.flush()
        if (change.add.length === 0 && change.remove.length === 0) {
            return
        }
        if (set.sub === null) {
            if (change.add.length === 0) {
                return
            }
            set.sub = this.subscribe(set)
        }
        set.sub.change(change, (value) => since.get(value))
    }

    private subscribe(set: KeySet): KeySubscription {
        const { address, field, paths } = set.spec
        const query = paths.length === 0 ? { field } : { field, expand: paths }
        return this.connection.subscribeKeys(address, query, {
            onSent: (values, n) => set.ledger.sent(values, n),
            onRows: (frame) =>
                this.pass(() => {
                    const pass = this.open()
                    const current = new Set(set.ledger.answered(frame.values, frame.n))
                    pass.dirty.add(set)
                    const upserts: Row[] = []
                    const leaves: string[] = []
                    const inRows = new Set<string>()
                    for (const row of frame.rows) {
                        const id = String(row.id)
                        const value = rowValue(row, field)
                        if (value !== null && (current.has(value) || set.ledger.isLive(value))) {
                            upserts.push(row)
                            inRows.add(id)
                        } else if (set.valueOf.has(id)) {
                            leaves.push(id)
                        }
                    }
                    if (frame.full) {
                        for (const value of current) {
                            for (const id of set.rowsOf.get(value) ?? []) {
                                if (!inRows.has(id)) {
                                    leaves.push(id)
                                }
                            }
                        }
                    } else {
                        // A delete of a `keyed` can name a row of another value of the set: it applies only to the
                        // rows of this answer's values.
                        for (const id of frame.deletes ?? []) {
                            const value = set.valueOf.get(id)
                            if (value !== undefined && current.has(value) && !inRows.has(id)) {
                                leaves.push(id)
                            }
                        }
                    }
                    this.fileLevel(this.setLevel(set, upserts, leaves, frame.expanded, frame.seq))
                }),
            onInsert: (row, expanded, seq) => this.pass(() => this.changeRow(set, row, expanded, seq)),
            onUpdate: (row, expanded, seq) => this.pass(() => this.changeRow(set, row, expanded, seq)),
            onDelete: (id) =>
                this.pass(() => {
                    this.open().dirty.add(set)
                    this.fileLevel(this.setLevel(set, [], [id], undefined, undefined))
                }),
            onKeysError: (error, values) =>
                this.pass(() => {
                    const pass = this.open()
                    pass.dirty.add(set)
                    for (const value of values) {
                        if (set.ledger.count(value) > 0 && !set.refused.has(value)) {
                            set.refused.set(value, error)
                            pass.log.push(() => set.refused.delete(value))
                        }
                    }
                }),
            onReset: (resumed) => {
                set.ledger.reset()
                // A number of another session must never be sent as `since`.
                if (!resumed) {
                    set.ledger.forgetPrefetched()
                }
                return set.ledger.flush().add
            },
            onError: (error) => {
                set.failure = error
                set.sub = null
                for (const waiter of [...set.waiters]) {
                    waiter.reject(error)
                }
                this.targetOf(address)?.report(error, true)
            },
        })
    }

    // A change frame of a key set: the row goes under its current value when that value is live, else it leaves.
    private changeRow(set: KeySet, row: Row, expanded: readonly ExpandedNode[] | undefined, seq: number | undefined) {
        this.open().dirty.add(set)
        const value = rowValue(row, set.spec.field)
        if (value !== null && set.ledger.isLive(value)) {
            this.fileLevel(this.setLevel(set, [row], [], expanded, seq))
        } else {
            this.fileLevel(this.setLevel(set, [], [String(row.id)], undefined, undefined))
        }
    }

    private settleWaiters(set: KeySet, receipt: Promise<void>) {
        for (const waiter of [...set.waiters]) {
            const failure = this.failureOf(set, waiter.values)
            if (failure !== null) {
                waiter.reject(failure)
            } else if (waiter.values.every((value) => set.ledger.isLive(value) || !set.counted.has(value))) {
                waiter.resolve(receipt)
            }
        }
    }

    // A set holds its target while something needs it, and ends when nothing does. The hold starts and ends in a
    // microtask: a pass can run inside a write or a load of the target, where its subscribers must not change.
    private reconcile(set: KeySet) {
        if (set.total > 0) {
            if (set.hold === null) {
                queueMicrotask(() => {
                    if (!set.disposed && set.total > 0 && set.hold === null) {
                        set.hold = this.targetOf(set.spec.address)?.hold() ?? null
                    }
                })
            }
            return
        }
        if (set.valueOf.size > 0) {
            return
        }
        set.disposed = true
        for (const waiter of [...set.waiters]) {
            waiter.resolve(Promise.resolve())
        }
        if (this.sets.get(set.key) === set) {
            this.sets.delete(set.key)
        }
        set.sub?.end()
        set.sub = null
        if (set.failure !== null) {
            this.targetOf(set.spec.address)?.report(set.failure, false)
        }
        const hold = set.hold
        set.hold = null
        if (hold !== null) {
            queueMicrotask(hold)
        }
    }
}
