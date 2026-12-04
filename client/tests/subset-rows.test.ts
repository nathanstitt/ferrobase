import { describe, expect, it } from 'vitest'
import type { Row } from '../src/index.ts'
import { SubsetRows } from '../src/subset-rows.ts'
import { testId } from './helpers.ts'

// The row named `name`: its id is `testId(name)`.
function row(name: string, title = name): Row {
    return { id: testId(name), title }
}

describe('SubsetRows', () => {
    it('the first write of a row is an insert and a later write is an update', () => {
        const rows = new SubsetRows()
        expect(rows.applySnapshot('a', [row('1')])).toEqual([{ type: 'insert', row: row('1') }])
        expect(rows.applyUpdate('a', row('1', 'new'))).toEqual([{ type: 'update', row: row('1', 'new') }])
    })

    it('a row that a second subset holds is an update, not a second insert', () => {
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('1')])
        expect(rows.applySnapshot('b', [row('1')])).toEqual([{ type: 'update', row: row('1') }])
    })

    it('release keeps the rows another subset holds and removes its own', () => {
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('shared'), row('only-a')])
        rows.applySnapshot('b', [row('shared'), row('only-b')])
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('only-a') }])
        expect(rows.release('b')).toEqual([
            { type: 'delete', id: testId('shared') },
            { type: 'delete', id: testId('only-b') },
        ])
    })

    it('release of a subset that does not exist writes nothing', () => {
        expect(new SubsetRows().release('none')).toEqual([])
    })

    it('an error on a subset after its snapshot is a release', () => {
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('shared'), row('only-a')])
        rows.applySnapshot('b', [row('shared')])
        // The collection calls release(key) from onError; the rows of `a` leave, `shared` stays.
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('only-a') }])
        expect(rows.applyDelete('b', testId('shared'))).toEqual([{ type: 'delete', id: testId('shared') }])
    })

    it('a snapshot without a row removes it only when no other subset holds it', () => {
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('shared'), row('only-a'), row('kept')])
        rows.applySnapshot('b', [row('shared')])
        const writes = rows.applySnapshot('a', [row('kept')])
        expect(writes).toEqual([{ type: 'update', row: row('kept') }, { type: 'delete', id: testId('only-a') }])
    })

    it('a snapshot after a reconnect removes a row deleted while offline and adds a new one', () => {
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('A'), row('B')])
        const writes = rows.applySnapshot('a', [row('A'), row('C')])
        expect(writes).toEqual([
            { type: 'update', row: row('A') },
            { type: 'insert', row: row('C') },
            { type: 'delete', id: testId('B') },
        ])
    })

    it('a delta upserts its rows: a held row is an update, a new row an insert', () => {
        const rows = new SubsetRows()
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
        const rows = new SubsetRows()
        rows.applySnapshot('b', [row('1')])
        expect(rows.applyDelta('a', [row('1', 'new')], [])).toEqual([{ type: 'update', row: row('1', 'new') }])
        expect(rows.release('b')).toEqual([])
        expect(rows.release('a')).toEqual([{ type: 'delete', id: testId('1') }])
    })

    it('a delta delete removes a held id that no other subset holds; an id held elsewhere or unknown gives nothing', () => {
        const rows = new SubsetRows()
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
        const rows = new SubsetRows()
        rows.applySnapshot('a', [row('1')])
        rows.applySnapshot('b', [row('1')])
        expect(rows.applyDelete('a', testId('1'))).toEqual([])
        expect(rows.applyDelete('b', testId('1'))).toEqual([{ type: 'delete', id: testId('1') }])
    })
})
