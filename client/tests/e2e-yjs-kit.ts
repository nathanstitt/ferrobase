// A device for e2e/yjs.spec.ts: a connection with a real `Auth` and the SQL queue on Node's SQLite, in the Playwright
// process. It is here, and not in e2e/, so that `yjs` and the client resolve from one `node_modules`.

import * as Y from 'yjs'
import { createAuth } from '../src/auth/index.ts'
import { memoryStorage } from '../src/auth/storage.ts'
import { connect, type Connection } from '../src/index.ts'
import { sqlQueue } from '../src/sqlite-queue.ts'
import { openDocument, type YjsProvider } from '../src/yjs/index.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'

export interface Device {
    connection: Connection
    /** Opens `documentId` into a new doc with the client id `clientId`. */
    open(documentId: string, clientId: number): Opened
    close(): void
}

export interface Opened {
    doc: Y.Doc
    provider: YjsProvider
    type(content: string): void
    text(): string
    /** Resolves when `done` holds for the text of the doc: at once, or at the update that makes it so. */
    until(done: (text: string) => boolean): Promise<void>
}

/** A device whose queue and documents are in `directory`: a later device of the same directory is the app after a restart. */
export async function device(port: number, email: string, password: string, directory: string): Promise<Device> {
    const auth = createAuth({ url: `http://127.0.0.1:${port}`, storage: memoryStorage(), plainStorage: memoryStorage() })
    await auth.signIn(email, password)
    const connection = connect({ url: `ws://127.0.0.1:${port}/ws`, auth, queue: sqlQueue(nodeSqliteDriver(directory)) })
    return {
        connection,
        open(documentId, clientId) {
            const doc = new Y.Doc()
            doc.clientID = clientId
            const provider = openDocument(connection, documentId, doc)
            const content = doc.getText('t')
            return {
                doc,
                provider,
                type: (added) => content.insert(content.length, added),
                text: () => content.toString(),
                until: (done) => {
                    if (done(content.toString())) return Promise.resolve()
                    return new Promise((resolve) => {
                        const check = () => {
                            if (!done(content.toString())) return
                            doc.off('update', check)
                            resolve()
                        }
                        doc.on('update', check)
                    })
                },
            }
        },
        close: () => connection.close(),
    }
}

/** Makes the row of a document with the id `documentId`, and resolves at the answer of the server. */
export function createDocument(of: Device, rowId: string, documentId: string): Promise<void> {
    return of.connection.write([{ op: 'insert', collection: 'docs/docs', row: { id: rowId, title: rowId, body: documentId } }])
}
