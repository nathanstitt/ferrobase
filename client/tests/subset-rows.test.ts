import { describe, expect, it } from 'vitest'
import type { Row } from '../src/index.ts'
import { type CollectionWrite, SubsetRows } from '../src/subset-rows.ts'
import { testId } from './helpers.ts'

// The row named `name`: its id is `testId(name)`.
function row(name: string, title = name, version = 1): Row {
    return { id: testId(name), title, _version: version }
}

// No row is in the store: every incoming row wins.
const noStore = () => undefined

// A SubsetRows with a store: `run` runs one method through `change` and writes its result to the store.
function withStore() {
    const store = new Map<string, Row>()
    const rows = new SubsetRows((id) => store.get(id))
    function run(compute: (rows: SubsetRows) => CollectionWrite[]): CollectionWrite[] {
        return rows.change(
            () => compute(rows),
            (writes) => {
                for (const write of writes) {
                    if (write.type === 'delete') {
                        store.delete(write.id)
                    } else {
                        store.set(String(write.row.id), write.row)
                    }
                }
                return writes
            }
        )
    }
    return { rows, store, run }
}

describe('SubsetRows', () => {
    it('the first write of a row is an insert and a later write is an update', () => {
        const rows = new SubsetRows(noStore)
        expect(rows.applySnapshot('a', [row('1')])).toEqual([{ type: 'insert', row: row('1') }])
        expect(rows.applyUpdate('a', row('1', 'new'))).toEqual([{ type: 'update', row: row('1', 'new') }])
    })

    it('a row that a second subset holds is an update, not a second insert', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('1')])
        expect(rows.applySnapshot('b', [row('1')])).toEqual([{ type: 'update', row: row('1') }])
    })

    it('release keeps the rows another subset holds and removes its own', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('shared'), row('only-a')])
        rows.applySnapshot('b', [row('shared'), row('only-b')])
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('only-a') }])
        expect(rows.release('b')).toEqual([
            { type: 'delete', id: testId('shared') },
            { type: 'delete', id: testId('only-b') },
        ])
    })

    it('release of a subset that does not exist writes nothing', () => {
        expect(new SubsetRows(noStore).release('none')).toEqual([])
    })

    it('an error on a subset after its snapshot is a release', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('shared'), row('only-a')])
        rows.applySnapshot('b', [row('shared')])
        // The collection calls release(key) from onError; the rows of `a` leave, `shared` stays.
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('only-a') }])
        expect(rows.applyDelete('b', testId('shared'))).toEqual([{ type: 'delete', id: testId('shared') }])
    })

    it('a snapshot without a row removes it only when no other subset holds it', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('shared'), row('only-a'), row('kept')])
        rows.applySnapshot('b', [row('shared')])
        const writes = rows.applySnapshot('a', [row('kept')])
        expect(writes).toEqual([{ type: 'update', row: row('kept') }, { type: 'delete', id: testId('only-a') }])
    })

    it('a snapshot after a reconnect removes a row deleted while offline and adds a new one', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('A'), row('B')])
        const writes = rows.applySnapshot('a', [row('A'), row('C')])
        expect(writes).toEqual([
            { type: 'update', row: row('A') },
            { type: 'insert', row: row('C') },
            { type: 'delete', id: testId('B') },
        ])
    })

    it('a delta upserts its rows: a held row is an update, a new row an insert', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('1')])
        expect(rows.applyDelta('a', [row('1', 'new'), row('2')], [])).toEqual([
            { type: 'update', row: row('1', 'new') },
            { type: 'insert', row: row('2') },
        ])
        // The new row belongs to the subset: its release removes it.
        expect(rows.release('a')).toEqual([
            { type: 'delete', id: testId('1') },
            { type: 'delete', id: testId('2') },
        ])
    })

    it('a delta upsert of a row that only another subset holds is an update, and both hold it then', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('b', [row('1')])
        expect(rows.applyDelta('a', [row('1', 'new')], [])).toEqual([{ type: 'update', row: row('1', 'new') }])
        expect(rows.release('b')).toEqual([])
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('1') }])
    })

    it('a delta delete removes a held id that no other subset holds; an id held elsewhere or unknown gives nothing', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('only-a'), row('shared')])
        rows.applySnapshot('b', [row('shared'), row('only-b')])
        expect(rows.applyDelta('a', [], ['only-a', 'shared', 'only-b', 'unknown'].map(testId))).toEqual([{ type: 'delete', id: testId('only-a') }])
        // `b` still holds both of its rows: its own delta decides for them.
        expect(rows.release('b')).toEqual([
            { type: 'delete', id: testId('shared') },
            { type: 'delete', id: testId('only-b') },
        ])
        expect(rows.release('a')).toEqual([])
    })

    it('a delete in one subset keeps a row that another subset holds', () => {
        const rows = new SubsetRows(noStore)
        rows.applySnapshot('a', [row('1')])
        rows.applySnapshot('b', [row('1')])
        expect(rows.applyDelete('a', testId('1'))).toEqual([])
        expect(rows.applyDelete('b', testId('1'))).toEqual([{ type: 'delete', id: testId('1') }])
    })
})

describe('SubsetRows and the version rule', () => {
    it('a snapshot row with a lower _version writes nothing, and its subset still holds the row', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => rows.applySnapshot('b', [row('1', 'v2', 2)]))).toEqual([])
        expect(s.store.get(testId('1'))).toEqual(row('1', 'v3', 3))
        expect(s.run((rows) => rows.release('a'))).toEqual([])
        expect(s.run((rows) => rows.release('b'))).toEqual([{ type: 'delete', id: testId('1') }])
    })

    it('upsertRows: a lower _version writes nothing and adds the holder', () => {
        const s = withStore()
        s.run((rows) => rows.upsertRows('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => rows.upsertRows('b', [row('1', 'v2', 2), row('2', 'v1', 1)]))).toEqual([{ type: 'insert', row: row('2', 'v1', 1) }])
        expect(s.run((rows) => rows.release('a'))).toEqual([])
        expect(s.run((rows) => rows.release('b'))).toEqual([
            { type: 'delete', id: testId('1') },
            { type: 'delete', id: testId('2') },
        ])
    })

    it('a delta row with a lower _version writes nothing, and its subset still holds the row', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => rows.applyDelta('b', [row('1', 'v2', 2)], []))).toEqual([])
        expect(s.run((rows) => rows.release('a'))).toEqual([])
        expect(s.run((rows) => rows.release('b'))).toEqual([{ type: 'delete', id: testId('1') }])
    })

    it('an insert with a lower _version writes nothing, and its subset still holds the row', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => rows.applyInsert('b', row('1', 'v2', 2)))).toEqual([])
        expect(s.run((rows) => rows.release('a'))).toEqual([])
        expect(s.run((rows) => rows.release('b'))).toEqual([{ type: 'delete', id: testId('1') }])
    })

    it('an update: a lower _version writes nothing, an equal one and a higher one write the incoming row', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => rows.applyUpdate('a', row('1', 'v2', 2)))).toEqual([])
        expect(s.run((rows) => rows.applyUpdate('a', row('1', 'v3 again', 3)))).toEqual([{ type: 'update', row: row('1', 'v3 again', 3) }])
        expect(s.run((rows) => rows.applyUpdate('a', row('1', 'v4', 4)))).toEqual([{ type: 'update', row: row('1', 'v4', 4) }])
        expect(s.store.get(testId('1'))).toEqual(row('1', 'v4', 4))
    })

    it('in one change, a row that comes twice is compared with the first one, not with the store', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => [...rows.upsertRows('b', [row('1', 'v5', 5)]), ...rows.upsertRows('c', [row('1', 'v4', 4)])])).toEqual([
            { type: 'update', row: row('1', 'v5', 5) },
        ])
        expect(s.store.get(testId('1'))).toEqual(row('1', 'v5', 5))
    })

    it('in one change, a row that leaves and comes back with a lower _version is written again', () => {
        const s = withStore()
        s.run((rows) => rows.applySnapshot('a', [row('1', 'v3', 3)]))
        expect(s.run((rows) => [...rows.applyDelete('a', testId('1')), ...rows.applyInsert('a', row('1', 'v2', 2))])).toEqual([
            { type: 'delete', id: testId('1') },
            { type: 'insert', row: row('1', 'v2', 2) },
        ])
        expect(s.store.get(testId('1'))).toEqual(row('1', 'v2', 2))
    })

    it('a row with no numeric _version is an error', () => {
        const rows = new SubsetRows(noStore)
        expect(() => rows.applyInsert('a', { id: testId('1') })).toThrow('_version')
    })
})
