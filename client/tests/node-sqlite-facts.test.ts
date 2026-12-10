// Fact 22 of the 2c spec (plan Task 2): the tests of the SQL adapter can use the built-in SQLite of Node. The file
// settings are those of the native store (2c spec section 9): WAL and synchronous FULL, and a table whose
// AUTOINCREMENT numbers never repeat, also after a close and an open.

import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { afterEach, expect, it } from 'vitest'

let directory: string | undefined

afterEach(() => {
    if (directory !== undefined) rmSync(directory, { recursive: true, force: true })
    directory = undefined
})

function openFile(file: string): DatabaseSync {
    const database = new DatabaseSync(file)
    expect(database.prepare('PRAGMA journal_mode = WAL').get()).toEqual({ journal_mode: 'wal' })
    database.exec('PRAGMA synchronous = FULL')
    // 2 is FULL (0 OFF, 1 NORMAL, 2 FULL, 3 EXTRA).
    expect(database.prepare('PRAGMA synchronous').get()).toEqual({ synchronous: 2 })
    database.exec('CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT)')
    return database
}

it('the built-in SQLite of Node opens a file, keeps AUTOINCREMENT numbers that never repeat, and takes WAL and synchronous FULL', () => {
    directory = mkdtempSync(join(tmpdir(), 'ferrobase-sqlite-'))
    const file = join(directory, 'queue.db')
    const first = openFile(file)
    const insert = first.prepare('INSERT INTO entries (key) VALUES (?)')
    expect(['a', 'b', 'c'].map((key) => Number(insert.run(key).lastInsertRowid))).toEqual([1, 2, 3])
    expect(first.prepare('DELETE FROM entries WHERE n = 3').run().changes).toBe(1)
    first.close()

    const second = openFile(file)
    expect(second.prepare('SELECT n FROM entries ORDER BY n').all()).toEqual([{ n: 1 }, { n: 2 }])
    expect(Number(second.prepare('INSERT INTO entries (key) VALUES (?)').run('d').lastInsertRowid)).toBe(4)
    second.close()
})

it('the built-in SQLite prints no warning', () => {
    // A new process: Node prints the warning one time for each process that loads the module (spec decision 32).
    const result = spawnSync(process.execPath, ['-e', "require('node:sqlite')"], { encoding: 'utf8' })
    expect({ status: result.status, stderr: result.stderr }).toEqual({ status: 0, stderr: '' })
})
