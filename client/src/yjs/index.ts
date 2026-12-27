// Yjs documents (protocol 9, 2d spec sections 12 and 21): `@ferrobase/client/yjs`. An app imports this module to use
// `connection.yjs`; it needs the peer dependencies `yjs` and `y-protocols`, which the root of the package does not.
// It needs no React: `useYjsDocument` is in `@ferrobase/client/yjs/react`.
import type * as Y from 'yjs'
import type { Connection } from '../connection.ts'
import { installYjs } from '../yjs-link.ts'
import { createYjsDocuments, type OpenOptions, type YjsDocuments, type YjsProvider } from './provider.ts'

export { AWARENESS_MS, SAVE_MS, UPDATE_BATCH_MS } from './provider.ts'
export type { OpenOptions, ProviderStatus, ReadOnlyReason, YjsDocuments, YjsProvider } from './provider.ts'
export type { RecoverableDocument } from './store.ts'
export { decodeFrame, encodeFrame, Kind } from './wire.ts'
export type { Frame, FrameKind } from './wire.ts'

declare module '../connection.ts' {
    interface ConnectionYjs extends YjsDocuments {}
}

installYjs(createYjsDocuments)

/** `connection.yjs.open(documentId, doc, options)`. */
export function openDocument(connection: Connection, documentId: string, doc: Y.Doc, options?: OpenOptions): YjsProvider {
    return connection.yjs.open(documentId, doc, options)
}
