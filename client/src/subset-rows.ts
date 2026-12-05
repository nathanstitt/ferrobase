import type { Row } from './protocol.ts'
import { applyVersionRule } from './version.ts'

/** One write to the collection's store. */
export type CollectionWrite = { type: 'insert'; row: Row } | { type: 'update'; row: Row } | { type: 'delete'; id: string }

/** The row that the store holds for an id, or `undefined`. */
export type StoredRow = (id: string) => Row | undefined

/**
 * Which subsets hold which rows. A row stays in the collection while one subset holds it.
 * Each method returns the writes for the collection; it does not touch the collection itself.
 *
 * Each upsert applies the version rule (`applyVersionRule`) against the row that `stored` gives: a row with a
 * lower `_version` than the stored one writes nothing, but the subset still holds the row (spec section 11.4).
 *
 * `change` runs one method and the store write of its result together: when the store write throws,
 * every change of the method goes back, so that the holder state never gets ahead of the store.
 */
export class SubsetRows {
    private readonly owners = new Map<string, Set<string>>()
    private readonly rowIds = new Map<string, Set<string>>()
    // While `change` runs: the inverse of each mutation, in order.
    private journal: (() => void)[] | null = null
    // While `change` runs: the row that this change wrote last for each id (null: a delete), which the store
    // does not have yet.
    private batch: Map<string, Row | null> | null = null

    /**
     * `stored` gives the row that the store holds now for an id. `outer` gives the undo log of a pass that is open
     * now, or null: a `change` that succeeds puts its inverse there, so that the pass can undo it later.
     */
    constructor(
        private readonly stored: StoredRow,
        private readonly outer: () => (() => void)[] | null = () => null
    ) {}

    /** Some subset holds the row. */
    holds(id: string): boolean {
        return this.owners.has(id)
    }

    /** The ids that a subset holds. */
    heldBy(subset: string): string[] {
        return [...(this.rowIds.get(subset) ?? [])]
    }

    /**
     * Runs `compute` (one of the methods of this class), then `store` with its writes. When `store` (or
     * `compute`) throws, the holder state goes back to what it was before, and the error is thrown again.
     */
    change<R>(compute: () => CollectionWrite[], store: (writes: CollectionWrite[]) => R): R {
        if (this.journal !== null) {
            throw new Error('SubsetRows.change does not nest')
        }
        const journal: (() => void)[] = []
        this.journal = journal
        this.batch = new Map()
        try {
            const result = store(compute())
            const log = this.outer()
            if (log !== null && journal.length > 0) {
                log.push(() => {
                    for (const undo of [...journal].reverse()) {
                        undo()
                    }
                })
            }
            return result
        } catch (error) {
            this.journal = null
            for (const undo of journal.reverse()) {
                undo()
            }
            throw error
        } finally {
            this.journal = null
            this.batch = null
        }
    }

    /** The rows of a subset become exactly `rows`: a row that is no longer there is released. */
    applySnapshot(subset: string, rows: Row[]): CollectionWrite[] {
        return [...this.upsertRows(subset, rows), ...this.retain(subset, new Set(rows.map((row) => String(row.id))))]
    }

    /** The first half of `applySnapshot`: each row of `rows` is upserted and held by the subset. */
    upsertRows(subset: string, rows: Row[]): CollectionWrite[] {
        return rows.flatMap((row) => this.upsert(subset, row))
    }

    /**
     * The second half of `applySnapshot`: the subset lets go of every row whose id is not in `ids`; such a row
     * leaves the collection when no other subset holds it.
     */
    retain(subset: string, ids: ReadonlySet<string>): CollectionWrite[] {
        return [...this.idsOf(subset)].filter((id) => !ids.has(id)).flatMap((id) => this.applyDelete(subset, id))
    }

    /**
     * The changes of a subset since its last number (a `delta`): each row of `rows` is upserted and held
     * by the subset; each id of `deletes` that the subset holds leaves it, and leaves the collection when
     * no other subset holds it. An id that the subset does not hold gives nothing: the server sends a
     * delete for each row that does not match now, also one that the client never held.
     */
    applyDelta(subset: string, rows: Row[], deletes: string[]): CollectionWrite[] {
        const writes = rows.flatMap((row) => this.upsert(subset, row))
        for (const id of deletes) {
            if (this.idsOf(subset).has(id)) {
                writes.push(...this.applyDelete(subset, id))
            }
        }
        return writes
    }

    /** An `insert` of the subset: the row is upserted and held by the subset. */
    applyInsert(subset: string, row: Row): CollectionWrite[] {
        return this.upsert(subset, row)
    }

    /** An `update` of the subset: the row is upserted and held by the subset. */
    applyUpdate(subset: string, row: Row): CollectionWrite[] {
        return this.upsert(subset, row)
    }

    /** The subset lets go of the row; the row leaves the collection when no other subset holds it. */
    applyDelete(subset: string, id: string): CollectionWrite[] {
        this.removeFrom(this.idsOf(subset), id)
        const holders = this.owners.get(id)
        if (holders) {
            this.removeFrom(holders, subset)
        }
        if (holders && holders.size === 0) {
            this.owners.delete(id)
            this.journal?.push(() => this.owners.set(id, holders))
            this.batch?.set(id, null)
            return [{ type: 'delete', id }]
        }
        return []
    }

    /** The subset is gone (unloaded or refused): its rows leave unless another subset holds them. */
    release(subset: string): CollectionWrite[] {
        const writes = [...this.idsOf(subset)].flatMap((id) => this.applyDelete(subset, id))
        const ids = this.rowIds.get(subset)
        if (ids) {
            this.rowIds.delete(subset)
            this.journal?.push(() => this.rowIds.set(subset, ids))
        }
        return writes
    }

    /** Forgets every holder (the sync's cleanup). */
    clear() {
        this.owners.clear()
        this.rowIds.clear()
    }

    private idsOf(subset: string): Set<string> {
        let ids = this.rowIds.get(subset)
        if (!ids) {
            ids = new Set()
            this.rowIds.set(subset, ids)
            this.journal?.push(() => this.rowIds.delete(subset))
        }
        return ids
    }

    // The subset holds the row also when the row loses to the stored one by the version rule; then it writes nothing.
    private upsert(subset: string, row: Row): CollectionWrite[] {
        if (!hasVersion(row)) {
            throw new Error('a row has no numeric _version')
        }
        const id = String(row.id)
        let holders = this.owners.get(id)
        const isHeld = holders !== undefined
        if (!holders) {
            const created = new Set<string>()
            holders = created
            this.owners.set(id, created)
            this.journal?.push(() => this.owners.delete(id))
        }
        this.addTo(holders, subset)
        this.addTo(this.idsOf(subset), id)
        const pending = this.batch?.get(id)
        const current = pending === undefined ? this.stored(id) : pending
        if (applyVersionRule(current !== null && current !== undefined && hasVersion(current) ? current : undefined, row) !== row) {
            return []
        }
        this.batch?.set(id, row)
        return [{ type: isHeld ? 'update' : 'insert', row }]
    }

    private addTo(set: Set<string>, value: string) {
        if (!set.has(value)) {
            set.add(value)
            this.journal?.push(() => set.delete(value))
        }
    }

    private removeFrom(set: Set<string>, value: string) {
        if (set.delete(value)) {
            this.journal?.push(() => set.add(value))
        }
    }
}

function hasVersion(row: Row): row is Row & { _version: number } {
    return typeof row._version === 'number'
}
