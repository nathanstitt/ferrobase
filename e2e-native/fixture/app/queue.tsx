// Spike S4, part 2 (docs/plans/2026-12-07-sync-2c-offline.md, Task 19): the offline write queue of @ferrobase/client
// on a device, stored by `sqliteQueue(open)` on op-sqlite. The step queue-write taps two writes with no server; the
// step queue-read starts the app again with a server, which applies the stored writes. The rows come only from the
// server (a plain subscription, no TanStack DB collection): `rows=2` with both titles proves that the server stored
// each write one time. The connection signs in as Alice with her password (plan Task 19: a `hello` carries a token):
// with no server the sign-in fails, and the queue of the last user (Alice) holds the writes; with a server the
// sign-in opens the socket.
import { type Connection, connect, newId, type QueueStorage, type QueueStore, type Row } from '@ferrobase/client'
import { createAuth, memoryStorage, type TokenStorage } from '@ferrobase/client/auth'
import { sqliteQueue } from '@ferrobase/client/sqlite-queue'
import { open } from '@op-engineering/op-sqlite'
import { useEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { log } from '../lib/app-log'
import { serverUrl } from '../lib/server-url'

// A debug bundle takes its server from its origin; e2e-native/run.sh gives each other build the address of the server
// that it starts (lib/server-url.ts).
const SERVER = serverUrl()
// The HTTP origin of the same server, for the sign-in: the socket address without `ws` and `/ws`.
const HTTP_SERVER = SERVER.replace(/^ws/, 'http').replace(/\/ws$/, '')
// Alice of the example app, whom e2e-native/run.sh makes with `ferrobase auth create-user` before `serve`
// (example/lib/users.ts).
const USER_ID = '0616C696365000000000000000'
const EMAIL = 'alice@example.test'
const PASSWORD = 'alice example password 1'

/**
 * The plain store of the auth module, with Alice as the last user (the key `ferrobase.user.<hash of the URL>`): the
 * step queue-write, with no server and no sign-in, opens her queue as an offline cold start does (ruling R-d).
 */
function aliceLast(): TokenStorage {
    const values = new Map<string, string>()
    return {
        get: async (key) => values.get(key) ?? (key.startsWith('ferrobase.user.') ? USER_ID : null),
        async set(key, value) {
            if (value === null) values.delete(key)
            else values.set(key, value)
        },
    }
}

/**
 * `storage` with a count of the entries that its stores took: an entry counts when `add` resolved, so it is on the
 * device. The status counts an entry when the write is made, before it is stored; the flow waits for this count
 * before the app is stopped.
 */
function countingStored(storage: QueueStorage, onStored: () => void): QueueStorage {
    return {
        async open(scope, owner) {
            const store = await storage.open(scope, owner)
            const counted: QueueStore = {
                mode: store.mode,
                documents: store.documents,
                notices: store.notices,
                durable: () => store.durable(),
                load: () => store.load(),
                async add(entry) {
                    const n = await store.add(entry)
                    onStored()
                    return n
                },
                markSent: (ns, sentUnder) => store.markSent(ns, sentUnder),
                markHeld: (n, heldFor) => store.markHeld(n, heldFor),
                clearOlder: (n, adopted) => store.clearOlder(n, adopted),
                settle: (n, refused) => store.settle(n, refused),
                dismiss: (key) => store.dismiss(key),
                setLimits: (limits) => store.setLimits(limits),
                onAdopted: (listener) => store.onAdopted(listener),
                markClear: () => store.markClear(),
                clearPending: () => store.clearPending(),
                destroy: () => store.destroy(),
                close: () => store.close(),
            }
            return counted
        },
        close: () => storage.close?.() ?? Promise.resolve(),
    }
}

function titleOf(row: Row): string {
    return String(row.title)
}

interface Shown {
    status: string
    stored: number
    rows: number
}

function useQueuePage() {
    const connection = useRef<Connection | null>(null)
    const added = useRef(0)
    const [shown, setShown] = useState<Shown>({ status: 'entries:- mode:-', stored: 0, rows: 0 })
    useEffect(() => {
        if (!SERVER.startsWith('ws')) {
            log(`queue error no server address (${SERVER})`)
            return
        }
        let stored = 0
        const storage = countingStored(sqliteQueue(open), () => {
            stored += 1
            log(`queue stored=${stored}`)
            setShown((before) => ({ ...before, stored }))
        })
        const auth = createAuth({ url: HTTP_SERVER, storage: memoryStorage(), plainStorage: aliceLast() })
        // With no server this fails, and the connection waits for a sign-in; the queue still takes the writes.
        auth.signIn(EMAIL, PASSWORD).then(
            () => log('queue signed in'),
            (error: unknown) => log(`queue sign-in failed ${String(error)}`)
        )
        const made = connect({
            url: SERVER,
            auth,
            queue: storage,
            onProtocolError: (error) => log(`queue error ${error.code} ${error.message}`),
            // The platform's reason when a socket closes (the client does not show it; React Native puts the reason
            // of a failed socket in the close event): with no server, the step queue-write has such lines; a socket
            // that never opens with the server says why.
            webSocketFactory: (url) => {
                const socket = new WebSocket(url)
                socket.addEventListener('close', (event) => log(`queue socket closed ${event.code} ${event.reason}`))
                return socket
            },
        })
        connection.current = made
        const queue = made.queue
        if (queue === undefined) {
            log('queue error connect made no queue')
            return () => made.close()
        }
        // The status shows (and logs) only after the queue loaded its store: before that it is the empty start state
        // (`entries:0`), which the step queue-read must not take for the state after the server's answers.
        // `refused()` resolves after the load.
        let loaded = false
        let lastLine = ''
        const showStatus = () => {
            if (!loaded) return
            const status = queue.status()
            const line = `queue entries=${status.entries} mode=${status.mode} socket=${made.status()}`
            if (line !== lastLine) {
                lastLine = line
                log(line)
            }
            setShown((before) => ({ ...before, status: `entries:${status.entries} mode:${status.mode}` }))
        }
        const stopStatus = queue.subscribe(showStatus)
        queue.refused().then(
            () => {
                loaded = true
                showStatus()
            },
            (error: unknown) => log(`queue error load ${String(error)}`)
        )

        const titles = new Map<string, string>()
        const showRows = () => {
            log(`queue rows=${titles.size}`)
            log(`queue titles=${[...titles.values()].sort().join(',')}`)
            setShown((before) => ({ ...before, rows: titles.size }))
        }
        const put = (row: Row) => titles.set(String(row.id), titleOf(row))
        const stopRows = made.subscribe('notes/notes', { where: null }, {
            onSnapshot(rows) {
                titles.clear()
                for (const row of rows) put(row)
                showRows()
            },
            onDelta(rows, deletes) {
                for (const row of rows) put(row)
                for (const id of deletes) titles.delete(id)
                showRows()
            },
            onInsert(row) {
                put(row)
                showRows()
            },
            onUpdate(row) {
                put(row)
                showRows()
            },
            onDelete(id) {
                titles.delete(id)
                showRows()
            },
            onError: (error) => log(`queue error subscription ${error.code} ${error.message}`),
        })
        return () => {
            stopRows()
            stopStatus()
            connection.current = null
            made.close()
        }
    }, [])
    const add = () => {
        const made = connection.current
        if (made === null) return
        added.current += 1
        made
            .write([{ op: 'insert', collection: 'notes/notes', row: { id: newId(), title: `native ${added.current}`, private: false, owner: USER_ID } }])
            .catch((error: unknown) => log(`queue error write ${String(error)}`))
    }
    return { shown, add }
}

export default function QueueScreen() {
    const { shown, add } = useQueuePage()
    return (
        <View nativeID="MARKER_QUEUE" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text testID="queue-status">{shown.status}</Text>
            <Text testID="queue-stored">{`stored:${shown.stored}`}</Text>
            <Text testID="queue-rows">{`rows:${shown.rows}`}</Text>
            <Pressable testID="queue-add" role="button" onPress={add}>
                <Text>Add a note</Text>
            </Pressable>
        </View>
    )
}
