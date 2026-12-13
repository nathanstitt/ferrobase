// The notes of the dev server for the dev lab (app/dev.tsx): the count of the rows of `notes/notes`, and a write.
// Its own module: a hot update of the lab does not run it again, so the one sync socket stays (the client's `connect`
// is in this module, which a component change never reaches).
import { type Connection, connect, newId, type Row } from '@ferrobase/client'
import { createAuth, memoryStorage } from '@ferrobase/client/auth'
import { useEffect, useRef, useState } from 'react'
import { log } from './app-log'
import { serverUrl } from './server-url'

// Alice of the dev server, whom the runner (e2e-native/run-dev.sh) makes with `ferrobase auth create-user` before the
// start. The lab signs in as her with her password, as an app does (part 1c).
const USER_ID = '0616C696365000000000000000'
const EMAIL = 'alice@example.test'
const PASSWORD = 'alice example password 1'

export function useDevNotes() {
    const connection = useRef<Connection | null>(null)
    const [rows, setRows] = useState(0)
    useEffect(() => {
        const url = serverUrl()
        const auth = createAuth({ url: url.replace(/^ws/, 'http').replace(/\/ws$/, ''), storage: memoryStorage() })
        auth.signIn(EMAIL, PASSWORD).then(
            () => log('dev-notes signed in'),
            (error: unknown) => log(`dev-notes error sign-in ${String(error)}`)
        )
        const made = connect({
            url,
            auth,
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
