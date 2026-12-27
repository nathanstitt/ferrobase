// `@ferrobase/client/yjs/react`: `useYjsDocument` (2d spec section 21), the document of a `yjs` field, from the
// connection of the `FerrobaseProvider`.

import { useEffect, useMemo, useState } from 'react'
import * as Y from 'yjs'
import type { Connection } from '../connection.ts'
import { useFerrobase } from '../react.ts'
import type { ProviderStatus, ReadOnlyReason } from './provider.ts'
// The import that adds the members of `connection.yjs`.
import './index.ts'

export interface YjsDocumentState {
    /** A new doc for each connection and document id. */
    doc: Y.Doc
    status: ProviderStatus
    reason: ReadOnlyReason
    /** Why the document could not open, or why the server or the connection closed it. */
    error: Error | null
}

/** What `useYjsDocument` runs while it is mounted: opens `documentId`, tells each state, and the result ends it. */
export function followDocument(connection: Connection, documentId: string, doc: Y.Doc, show: (state: YjsDocumentState) => void): () => void {
    try {
        const provider = connection.yjs.open(documentId, doc)
        const tell = (error: Error | null) => show({ doc, status: provider.status, reason: provider.reason, error })
        const offStatus = provider.on('status', () => tell(null))
        const offClosed = provider.on('closed', tell)
        tell(null)
        return () => {
            offStatus()
            offClosed()
            provider.close()
        }
    } catch (error) {
        show({ doc, status: 'closed', reason: null, error: error instanceof Error ? error : new Error(String(error)) })
        return () => {}
    }
}

/** Opens `documentId` while the component is mounted; null opens nothing. One component at a time for each document. */
export function useYjsDocument(documentId: string | null): YjsDocumentState {
    const { connection } = useFerrobase()
    // The doc belongs to the pair of the connection and the id.
    const made = useMemo(() => ({ connection, documentId, doc: new Y.Doc() }), [connection, documentId])
    const [seen, setSeen] = useState<YjsDocumentState | null>(null)
    useEffect(() => (made.documentId === null ? undefined : followDocument(made.connection, made.documentId, made.doc, setSeen)), [made])
    return seen?.doc === made.doc ? seen : { doc: made.doc, status: 'loading', reason: null, error: null }
}
