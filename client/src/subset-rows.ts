import type { Row } from './protocol.ts'

export type CollectionWrite = { type: 'insert'; row: Row } | { type: 'update'; row: Row } | { type: 'delete'; id: string }

/**
 * Which subsets hold which rows. A row stays in the collection while one subset holds it.
 * Each method returns the writes for the collection; it does not touch the collection itself.
 *
 * `change` runs one method and the store write of its result together: when the store write throws,
 * every change of the method goes back, so that the holder state never gets ahead of the store.
 */
export class SubsetRows {
    private readonly owners = new Map<string, Set<string>>()
    private readonly rowIds = new Map<string, Set<string>>()
    // While `change` runs: the inverse of each mutation, in order.
    private journal: (() => void)[] | null = null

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
        try {
            return store(compute())
        } catch (error) {
            this.journal = null
            for (const undo of journal.reverse()) {
                undo()
            }
            throw error
        } finally {
            this.journal = null
        }
    }

    /** The rows of a subset become exactly `rows`: a row that is no longer there is released. */
    applySnapshot(subset: string, rows: Row[]): CollectionWrite[] {
        return [...this.upsertRows(subset, rows), ...this.retain(subset, new Set(rows.map((row) => String(row.id))))]
    }

    /** The first half of `applySnapshot`: each row of `rows` is upserted and held by the subset. */
    upsertRows(subset: string, rows: Row[]): CollectionWrite[] {
        return rows.map((row) => this.upsert(subset, row))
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
        const writes = rows.map((row) => this.upsert(subset, row))
        for (const id of deletes) {
            if (this.idsOf(subset).has(id)) {
                writes.push(...this.applyDelete(subset, id))
            }
        }
        return writes
    }

    applyInsert(subset: string, row: Row): CollectionWrite[] {
        return [this.upsert(subset, row)]
    }

    applyUpdate(subset: string, row: Row): CollectionWrite[] {
        return [this.upsert(subset, row)]
    }

    applyDelete(subset: string, id: string): CollectionWrite[] {
        this.removeFrom(this.idsOf(subset), id)
        const holders = this.owners.get(id)
        if (holders) {
            this.removeFrom(holders, subset)
        }
        if (holders && holders.size === 0) {
            this.owners.delete(id)
            this.journal?.push(() => this.owners.set(id, holders))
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

    private upsert(subset: string, row: Row): CollectionWrite {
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
        return { type: isHeld ? 'update' : 'insert', row }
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
