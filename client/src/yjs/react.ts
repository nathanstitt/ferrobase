// `useYjsDocument` (2d spec section 21): the document of a `yjs` field, from the connection of the `FerrobaseProvider`.

import { useEffect, useMemo, useState } from 'react'
import * as Y from 'yjs'
import { useFerrobase } from '../react.ts'
import type { ProviderStatus, ReadOnlyReason } from './provider.ts'

export interface YjsDocumentState {
    /** A new doc for each connection and document id. */
    doc: Y.Doc
    status: ProviderStatus
    reason: ReadOnlyReason
    /** Why the document could not open, or why the server or the connection closed it. */
    error: Error | null
}

/** Opens `documentId` while the component is mounted; null opens nothing. One component at a time for each document. */
export function useYjsDocument(documentId: string | null): YjsDocumentState {
    const { connection } = useFerrobase()
    // The doc belongs to the pair of the connection and the id.
    const made = useMemo(() => ({ connection, documentId, doc: new Y.Doc() }), [connection, documentId])
    const [seen, setSeen] = useState<YjsDocumentState | null>(null)
    useEffect(() => {
        const { doc } = made
        if (made.documentId === null) return
        try {
            const provider = made.connection.yjs.open(made.documentId, doc)
            const show = (error: Error | null) => setSeen({ doc, status: provider.status, reason: provider.reason, error })
            const offStatus = provider.on('status', () => show(null))
            const offClosed = provider.on('closed', show)
            show(null)
            return () => {
                offStatus()
                offClosed()
                provider.close()
            }
        } catch (error) {
            setSeen({ doc, status: 'closed', reason: null, error: error instanceof Error ? error : new Error(String(error)) })
            return
        }
    }, [made])
    return seen?.doc === made.doc ? seen : { doc: made.doc, status: 'loading', reason: null, error: null }
}
