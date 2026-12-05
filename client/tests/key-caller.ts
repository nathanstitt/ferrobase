// The caller of a key subscription, as the collection of Task 9 will be: it owns a KeyLedger, gives
// `ledger.flush()` to `change`, and tells the ledger each write (`onSent`) and each answer (`onRows`). The tests of
// the connection use it to see what reaches each handler.
import type { Connection, ExpandedNode, KeyQuery, KeyRows, KeySubscription } from '../src/index.ts'
import { KeyLedger } from '../src/key-ledger.ts'
import { testId } from './helpers.ts'

const ids = (...names: string[]) => names.map(testId)

/** A key subscription of `connection` with a ledger, and what reached each handler. Values are named: their ids are `testId(name)`. */
export function keyCaller(connection: Connection, collection = 'notes/authors', query: KeyQuery = { field: 'id' }) {
    const ledger = new KeyLedger()
    const seen = {
        rows: [] as KeyRows[],
        // What `ledger.answered` gave for each answer: the values that it made live.
        answered: [] as string[][],
        changes: [] as string[],
        expanded: [] as (ExpandedNode[] | undefined)[],
        keysErrors: [] as { code: string; limit?: string; values: string[] }[],
        errors: [] as string[],
        resets: [] as boolean[],
        sent: [] as { values: string[]; n: number }[],
    }
    const sub: KeySubscription = connection.subscribeKeys(collection, query, {
        onRows: (frame) => {
            seen.rows.push(frame)
            seen.answered.push(ledger.answered(frame.values, frame.n))
        },
        onInsert: (inserted, expanded) => {
            seen.changes.push(`insert ${String(inserted.id)}`)
            seen.expanded.push(expanded)
        },
        onUpdate: (updated, expanded) => {
            seen.changes.push(`update ${String(updated.id)}`)
            seen.expanded.push(expanded)
        },
        onDelete: (id) => seen.changes.push(`delete ${id}`),
        onSent: (values, n) => {
            seen.sent.push({ values, n })
            ledger.sent(values, n)
        },
        onKeysError: (error, values) => seen.keysErrors.push(error.limit === undefined ? { code: error.code, values } : { code: error.code, limit: error.limit, values }),
        onReset: (resumed) => {
            seen.resets.push(resumed)
            ledger.reset()
            return ledger.flush().add
        },
        onError: (error) => seen.errors.push(error.code),
    })
    return {
        ledger,
        seen,
        sub,
        need(names: string[], since?: (value: string) => number | undefined) {
            for (const value of ids(...names)) {
                ledger.need(value)
            }
            sub.change(ledger.flush(), since)
        },
        release(names: string[]) {
            for (const value of ids(...names)) {
                ledger.release(value)
            }
            sub.change(ledger.flush())
        },
    }
}

