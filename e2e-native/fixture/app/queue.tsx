// Spike S4, part 2 (docs/plans/2026-12-07-sync-2c-offline.md, Task 19): the offline write queue of @ferrobase/client
// on a device, stored by `sqliteQueue(open)` on op-sqlite. The step queue-write taps two writes with no server; the
// step queue-read starts the app again with a server, which applies the stored writes. The rows come only from the
// server (a plain subscription, no TanStack DB collection): `rows=2` with both titles proves that the server stored
// each write one time.
import { type Connection, connect, newId, type QueueStorage, type QueueStore, type Row } from '@ferrobase/client'
import { sqliteQueue } from '@ferrobase/client/sqlite-queue'
import { open } from '@op-engineering/op-sqlite'
import { useEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { log } from '../lib/app-log'
import { serverUrl } from '../lib/server-url'

// A debug bundle takes its server from its origin; e2e-native/run.sh gives each other build the address of the server
// that it starts (lib/server-url.ts).
const SERVER = serverUrl()
// Alice of the example app (`--dev-user` of the runner's server).
const USER_ID = '0616C696365000000000000000'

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
        const made = connect({
            url: SERVER,
            userId: USER_ID,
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
