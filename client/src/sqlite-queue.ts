// The entry `@ferrobase/client/sqlite-queue`: the queue storage of a native app on SQLite (sync 2c spec, section 8,
// "Native: SQLite"). `sqliteQueue(open)` on `@op-engineering/op-sqlite`; `sqlQueue(driver)` on any binding. The storage
// itself is in sql-storage.ts. This module imports nothing from npm: the binding is given by the app.

import { QUEUE_FORMAT, type QueueStorage } from './queue-storage.ts'
import { type SqlDriver, type SqlRunner, type SqlValue, sqlQueueOfFormat } from './sql-storage.ts'

export type { SqlDatabase, SqlDriver, SqlRunner, SqlValue } from './sql-storage.ts'

/** A queue storage on any SQLite binding, through `driver`. */
export function sqlQueue(driver: SqlDriver): QueueStorage {
    return sqlQueueOfFormat(driver, QUEUE_FORMAT)
}

/** The `open` of `@op-engineering/op-sqlite`, as far as the queue uses it (the facts file, row S4.0). */
export type OpSqliteOpen = (options: { name: string }) => OpSqliteDb

export interface OpSqliteDb {
    execute(query: string, params?: SqlValue[]): Promise<{ rows: Record<string, unknown>[]; insertId?: number }>
    transaction(work: (tx: { execute: OpSqliteDb['execute'] }) => Promise<void>): Promise<void>
    close(): void
    delete(): void
}

function cell(value: unknown): SqlValue {
    if (value === null || typeof value === 'string' || typeof value === 'number' || value instanceof Uint8Array) return value
    // op-sqlite gives a BLOB as an `ArrayBuffer`.
    if (value instanceof ArrayBuffer) return new Uint8Array(value)
    if (typeof value === 'boolean') return value ? 1 : 0
    throw new Error(`op-sqlite gave a value of type ${typeof value}`)
}

function result(raw: Awaited<ReturnType<OpSqliteDb['execute']>>): { rows: Record<string, SqlValue>[]; insertId: number | null } {
    return {
        rows: raw.rows.map((row) => Object.fromEntries(Object.entries(row).map(([column, value]) => [column, cell(value)]))),
        insertId: raw.insertId ?? null,
    }
}

/**
 * A queue storage on `@op-engineering/op-sqlite`: `sqliteQueue(open)`. Its files are in op-sqlite's default directory, so
 * a process has one such storage at a time; `location` names another directory when `open` uses one.
 */
export function sqliteQueue(open: OpSqliteOpen, location = 'op-sqlite'): QueueStorage {
    const driver: SqlDriver = {
        location,
        async open(name) {
            const db = open({ name })
            return {
                run: async (sql, params = []) => result(await db.execute(sql, [...params])),
                async transaction<T>(work: (tx: SqlRunner) => Promise<T>): Promise<T> {
                    let done: ((value: T) => void) | null = null
                    const value = new Promise<T>((resolve) => {
                        done = resolve
                    })
                    await db.transaction(async (tx) => {
                        const outcome = await work({ run: async (sql, params = []) => result(await tx.execute(sql, [...params])) })
                        done?.(outcome)
                    })
                    return value
                },
                async close() {
                    db.close()
                },
            }
        },
        async delete(name) {
            open({ name }).delete()
        },
    }
    return sqlQueue(driver)
}
