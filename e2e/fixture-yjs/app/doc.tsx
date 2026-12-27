// The document of `?id=` in a textarea, with its status and the recoverable entries. With no `id`, the page shows the
// document ids of the rows.
import { useFerrobase } from '@ferrobase/client/react'
import { useYjsDocument } from '@ferrobase/client/yjs/react'
import { useLiveQuery } from '@tanstack/react-db'
import { useParams } from 'one'
import { type ChangeEvent, useCallback, useEffect, useState, useSyncExternalStore } from 'react'
import * as Y from 'yjs'
import { dbFor, shownUser } from '../lib/db'

/** The `Y.Text` `body` as the value of a textarea: a change replaces the part between the common ends. */
function useBody(doc: Y.Doc) {
    const subscribe = useCallback(
        (changed: () => void) => {
            doc.on('update', changed)
            return () => doc.off('update', changed)
        },
        [doc]
    )
    const value = useSyncExternalStore(subscribe, () => doc.getText('body').toString())
    const write = (event: ChangeEvent<HTMLTextAreaElement>) => {
        const next = event.target.value
        const body = doc.getText('body')
        const old = body.toString()
        let start = 0
        while (start < old.length && old[start] === next[start]) start += 1
        let end = 0
        while (end < old.length - start && end < next.length - start && old[old.length - 1 - end] === next[next.length - 1 - end]) end += 1
        doc.transact(() => {
            if (old.length - start - end > 0) body.delete(start, old.length - start - end)
            if (next.length - start - end > 0) body.insert(start, next.slice(start, next.length - end))
        })
    }
    return { value, write }
}

interface Entry {
    id: string
    kind: string
    text: string
}

// The list is read again on a short interval: the store has no change event.
function useRecoverable(): Entry[] {
    const { connection } = useFerrobase()
    const [entries, setEntries] = useState<Entry[]>([])
    useEffect(() => {
        const read = async () => {
            const found = (await connection.yjs.recoverable()).map(({ id, kind, state }) => {
                const doc = new Y.Doc()
                Y.applyUpdate(doc, state)
                return { id, kind, text: doc.getText('body').toString() }
            })
            setEntries((old) => (JSON.stringify(old) === JSON.stringify(found) ? old : found))
        }
        const timer = setInterval(() => void read(), 200)
        return () => clearInterval(timer)
    }, [connection])
    return entries
}

interface DocumentProps {
    id: string
    onDiscard(): void
}

function Document({ id, onDiscard }: DocumentProps) {
    const { connection } = useFerrobase()
    const { doc, status } = useYjsDocument(id)
    const { value, write } = useBody(doc)
    const entries = useRecoverable()
    const discard = () => void connection.yjs.discard(id).then(onDiscard)
    const rows = entries.map((entry) => (
        <li key={entry.id}>
            <span data-testid="yjs-recoverable">
                {entry.id} {entry.kind}
            </span>
            <pre data-testid="yjs-recoverable-text">{entry.text}</pre>
        </li>
    ))
    return (
        <div>
            <span data-testid="yjs-status">{status}</span>
            <textarea data-testid="yjs-text" value={value} onChange={write} />
            <button type="button" data-testid="yjs-discard" onClick={discard}>
                Discard
            </button>
            <ul>{rows}</ul>
        </div>
    )
}

function Rows() {
    const { docs } = dbFor(shownUser() ?? '')
    const { data } = useLiveQuery((query) => query.from({ doc: docs }))
    const rows = data.map((row) => (
        <li key={row.id} data-testid="yjs-doc-id">
            {row.body}
        </li>
    ))
    return <ul>{rows}</ul>
}

export default function DocPage() {
    const { id } = useParams<{ id?: string }>()
    // Each discard opens the document again with a new doc.
    const [opened, setOpened] = useState(0)
    if (!id) return <Rows />
    return <Document key={opened} id={id} onDiscard={() => setOpened(opened + 1)} />
}
