// The notes of the dev server for the dev lab (app/dev.tsx): the count of the rows of `notes/notes`, and a write.
// Its own module: a hot update of the lab does not run it again, so the one sync socket stays (the client's `connect`
// is in this module, which a component change never reaches).
import { type Connection, connect, newId, type Row } from '@ferrobase/client'
import { useEffect, useRef, useState } from 'react'
import { log } from './app-log'
import { serverUrl } from './server-url'

// Alice of the dev server (`--dev-user` of the runner).
const USER_ID = '0616C696365000000000000000'

export function useDevNotes() {
    const connection = useRef<Connection | null>(null)
    const [rows, setRows] = useState(0)
    useEffect(() => {
        const made = connect({
            url: serverUrl(),
            userId: USER_ID,
            onProtocolError: (error) => log(`dev-notes error ${error.code} ${error.message}`),
        })
        connection.current = made
        const ids = new Set<string>()
        const show = () => {
            log(`dev-notes rows=${ids.size}`)
            setRows(ids.size)
        }
        const put = (row: Row) => ids.add(String(row.id))
        const stop = made.subscribe('notes/notes', { where: null }, {
            onSnapshot(all) {
                ids.clear()
                for (const row of all) put(row)
                show()
            },
            onDelta(changed, deleted) {
                for (const row of changed) put(row)
                for (const id of deleted) ids.delete(id)
                show()
            },
            onInsert(row) {
                put(row)
                show()
            },
            onUpdate(row) {
                put(row)
                show()
            },
            onDelete(id) {
                ids.delete(id)
                show()
            },
            onError: (error) => log(`dev-notes error subscription ${error.code} ${error.message}`),
        })
        return () => {
            stop()
            connection.current = null
            made.close()
        }
    }, [])
    const add = (title: string) => {
        connection.current
            ?.write([{ op: 'insert', collection: 'notes/notes', row: { id: newId(), title, private: false, owner: USER_ID } }])
            .catch((error: unknown) => log(`dev-notes error write ${String(error)}`))
    }
    return { rows, add }
}
