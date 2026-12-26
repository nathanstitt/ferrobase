// The documents of a scope in SQLite: the table `yjs_documents` of the scope's queue file (2d spec section 13.1). This
// module imports nothing from npm: the queue storage of SQLite imports it.

import type { DocumentTable, StoredDocument } from '../queue-storage.ts'
import type { SqlDatabase, SqlRunner, SqlValue } from '../sql-storage.ts'

export const DOCUMENT_TABLE =
    'CREATE TABLE IF NOT EXISTS yjs_documents (id TEXT PRIMARY KEY, state BLOB NOT NULL, unacked BLOB NOT NULL, recoverable INTEGER NOT NULL, refused INTEGER NOT NULL DEFAULT 0)'

/** Runs `work` on the database of the scope, after the operations before it. */
export type DocumentStep = <T>(work: (db: SqlDatabase) => Promise<T>) => Promise<T>

function toDocument(row: Record<string, SqlValue>): StoredDocument {
    const { id, state, unacked, recoverable, refused } = row
    if (typeof id !== 'string' || !(state instanceof Uint8Array) || !(unacked instanceof Uint8Array)) {
        throw new Error('the queue store holds a document of another form')
    }
    return { id, state, unacked, recoverable: recoverable === 1, refused: refused === 1 }
}

const SELECT = 'SELECT id, state, unacked, recoverable, refused FROM yjs_documents'

async function read(db: SqlRunner, id: string): Promise<StoredDocument | null> {
    const row = (await db.run(`${SELECT} WHERE id = ?`, [id])).rows[0]
    return row === undefined ? null : toDocument(row)
}

export function sqlDocuments(step: DocumentStep): DocumentTable {
    return {
        get: (id) => step((db) => read(db, id)),
        change: (id, next) =>
            step((db) =>
                db.transaction(async (tx) => {
                    const changed = next(await read(tx, id))
                    if (changed === null) {
                        await tx.run('DELETE FROM yjs_documents WHERE id = ?', [id])
                        return
                    }
                    await tx.run('INSERT OR REPLACE INTO yjs_documents (id, state, unacked, recoverable, refused) VALUES (?, ?, ?, ?, ?)', [
                        changed.id,
                        changed.state,
                        changed.unacked,
                        changed.recoverable ? 1 : 0,
                        changed.refused ? 1 : 0,
                    ])
                })
            ),
        recoverable: () => step(async (db) => (await db.run(`${SELECT} WHERE recoverable = 1 ORDER BY id`)).rows.map(toDocument)),
    }
}
