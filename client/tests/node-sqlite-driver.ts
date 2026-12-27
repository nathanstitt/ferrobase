// A `SqlDriver` on Node's built-in `node:sqlite` (fact 22), for the tests of the SQL queue adapter. A test tool. Its
// `transaction` issues a plain `BEGIN`, as op-sqlite's `transaction` does (facts S4.0), so the tests run the form that
// the device runs.

import { rmSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync, type SQLInputValue } from 'node:sqlite'
import type { SqlDatabase, SqlDriver, SqlRunner, SqlValue } from '../src/sqlite-queue.ts'

/** One statement that a database of the driver ran: the file name and the SQL text. */
export interface LoggedStatement {
    name: string
    sql: string
}

function value(input: unknown): SqlValue {
    if (input === null || typeof input === 'string' || typeof input === 'number' || input instanceof Uint8Array) return input
    if (typeof input === 'bigint') return Number(input)
    throw new Error(`node:sqlite gave a value of type ${typeof input}`)
}

/** A driver on Node's `node:sqlite` with its files in `directory`. A test tool. `log` holds every statement, in order. */
export function nodeSqliteDriver(directory: string): SqlDriver & { readonly log: LoggedStatement[] } {
    const log: LoggedStatement[] = []
    return {
        log,
        location: directory,
        async open(name: string): Promise<SqlDatabase> {
            const database = new DatabaseSync(join(directory, name))
            const run: SqlRunner['run'] = async (sql, params = []) => {
                log.push({ name, sql })
                const statement = database.prepare(sql)
                const bound: SQLInputValue[] = [...params]
                if (/^\s*insert/i.test(sql)) {
                    const result = statement.run(...bound)
                    return { rows: [], insertId: Number(result.lastInsertRowid) }
                }
                const rows = statement.all(...bound).map((row) => Object.fromEntries(Object.entries(row).map(([column, cell]) => [column, value(cell)])))
                return { rows, insertId: null }
            }
            return {
                run,
                async transaction(work) {
                    await run('BEGIN')
                    try {
                        const result = await work({ run })
                        await run('COMMIT')
                        return result
                    } catch (error) {
                        await run('ROLLBACK')
                        throw error
                    }
                },
                async close() {
                    database.close()
                },
            }
        },
        async delete(name: string): Promise<void> {
            for (const suffix of ['', '-wal', '-shm', '-journal']) rmSync(join(directory, name + suffix), { force: true })
        },
    }
}
