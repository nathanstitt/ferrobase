import type { Row } from './protocol.ts'

export type CollectionWrite = { type: 'insert'; row: Row } | { type: 'update'; row: Row } | { type: 'delete'; id: string }

/**
 * Which subsets hold which rows. A row stays in the collection while one subset holds it.
 * Each method returns the writes for the collection; it does not touch the collection itself.
 */
export class SubsetRows {
    private readonly owners = new Map<string, Set<string>>()
    private readonly rowIds = new Map<string, Set<string>>()

    /** The rows of a subset become exactly `rows`: a row that is no longer there is released. */
    applySnapshot(subset: string, rows: Row[]): CollectionWrite[] {
        const writes = rows.map((row) => this.upsert(subset, row))
        const incoming = new Set(rows.map((row) => String(row.id)))
        for (const id of [...this.idsOf(subset)]) {
            if (!incoming.has(id)) {
                writes.push(...this.applyDelete(subset, id))
            }
        }
        return writes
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
        this.idsOf(subset).delete(id)
        const holders = this.owners.get(id)
        holders?.delete(subset)
        if (holders && holders.size === 0) {
            this.owners.delete(id)
            return [{ type: 'delete', id }]
        }
        return []
    }

    /** The subset is gone (unloaded or refused): its rows leave unless another subset holds them. */
    release(subset: string): CollectionWrite[] {
        const writes = [...this.idsOf(subset)].flatMap((id) => this.applyDelete(subset, id))
        this.rowIds.delete(subset)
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
        }
        return ids
    }

    private upsert(subset: string, row: Row): CollectionWrite {
        const id = String(row.id)
        const isHeld = this.owners.has(id)
        const holders = this.owners.get(id) ?? new Set<string>()
        holders.add(subset)
        this.owners.set(id, holders)
        this.idsOf(subset).add(id)
        return { type: isHeld ? 'update' : 'insert', row }
    }
}
