// Spike S4, part 1 (docs/plans/2026-12-07-sync-2c-offline.md, Task 4): op-sqlite in the native fixture. The page uses
// the package directly. At the start it opens the file, sets WAL and synchronous FULL, makes the table, and logs the
// rows that are in the file. The flow sqlite.yaml starts with no app data; sqlite-again.yaml stops the app and starts
// it again, so the start line of the second flow shows the rows that the first one stored.
// Each tap adds a row and deletes the rows before it, in one transaction: AUTOINCREMENT must never give a number again.
import { type DB, open } from '@op-engineering/op-sqlite'
import { useEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { log } from '../lib/app-log'

const FILE = 'ferrobase-probe.sqlite'

async function start(db: DB) {
    const wal = await db.execute('PRAGMA journal_mode = WAL')
    await db.execute('PRAGMA synchronous = FULL')
    await db.execute('CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL)')
    const { rows } = await db.execute('SELECT n, key FROM entries ORDER BY n')
    const last = rows.length > 0 ? rows[rows.length - 1].n : 0
    log(`sqlite rows=${rows.length} last=${String(last)} journal=${String(wal.rows[0]?.journal_mode)}`)
}

async function add(db: DB) {
    let added = 0
    await db.transaction(async (tx) => {
        const insert = await tx.execute('INSERT INTO entries (key) VALUES (?)', [`key-${Date.now()}`])
        if (insert.insertId === undefined) throw new Error('the insert gave no insertId')
        added = insert.insertId
        await tx.execute('DELETE FROM entries WHERE n < ?', [added])
    })
    log(`sqlite added n=${added}`)
    return added
}

export default function SqliteScreen() {
    const db = useRef<DB | null>(null)
    const [ready, setReady] = useState(false)
    const [last, setLast] = useState('')
    useEffect(() => {
        const opened = open({ name: FILE })
        db.current = opened
        start(opened).then(
            () => setReady(true),
            (error: unknown) => log(`sqlite error start ${String(error)}`),
        )
        return () => {
            db.current = null
            opened.close()
        }
    }, [])
    const press = () => {
        if (db.current === null) return
        add(db.current).then(
            (n) => setLast(`n:${n}`),
            (error: unknown) => log(`sqlite error add ${String(error)}`),
        )
    }
    const status = ready ? 'sqlite ready' : 'sqlite opening'
    return (
        <View nativeID="MARKER_SQLITE" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text testID="sqlite-status">{status}</Text>
            <Pressable testID="sqlite-add" role="button" disabled={!ready} onPress={press}>
                <Text>Add a row</Text>
            </Pressable>
            <Text testID="sqlite-last">{last}</Text>
        </View>
    )
}
