// The Yjs documents of one connection (protocol 9, 2d spec sections 12.3 to 12.6, 13.2 and 21). Each open document has
// one provider: it keeps the `Y.Doc` in step with the room of the server across sockets.
//
// The rule that keeps the offline merge simple: after each `state_reply` the provider sends the diff of its doc against
// the server's state vector, so the doc itself holds what the server has not got. A refusal that a later attempt can
// pass is answered with a new `state_request`, not with the same bytes again: an update that the server did not take
// would leave each later update with missing content, which the server refuses.

import { applyAwarenessUpdate, type Awareness, encodeAwarenessUpdate, removeAwarenessStates } from 'y-protocols/awareness'
import * as Y from 'yjs'
import { RATE_RETRY_MS } from '../connection.ts'
import { isUlid } from '../id.ts'
import { FerrobaseError } from '../protocol.ts'
import { RATE_RETRY_MAX_MS } from '../queue.ts'
import type { YjsPort, YjsSink } from '../yjs-link.ts'
import { TokenBucket } from './bucket.ts'
import { ChunkSender, Reassembly, takesTransfer } from './chunks.ts'
import { memoryDocuments } from '../memory-queue.ts'
import { createYjsStore, type LocalDocument, type RecoverableDocument, type YjsStore } from './store.ts'
import {
    decodeAck,
    decodeChunk,
    decodeChunkAck,
    decodeError,
    decodeFrame,
    decodeStateReply,
    encodeChunkAck,
    encodeFrame,
    type Frame,
    type FrameKind,
    Kind,
} from './wire.ts'

/** How long local updates are merged before they go out: typing then costs about 33 frames a second (spec 12.6). */
export const UPDATE_BATCH_MS = 30

/** The least time between two awareness frames of a document (spec 12.5). */
export const AWARENESS_MS = 100

/** How long changes are collected before the local store gets the state of the document. */
export const SAVE_MS = 200

/** How many never-sent batches wait before they are merged into one, when no save merges them first. */
const FOLD_AT = 64

/** The first client id of the server's range: JavaScript Yjs makes its ids below it (plan 2d-3, ruling 9). */
const SERVER_CLIENT_IDS = 2 ** 32

// The codes of an `error` of an update after which a new `state_request` can pass.
const RETRY_UPDATE: ReadonlySet<string> = new Set(['rate_limited', 'server_busy', 'transfer_order', 'storage'])

// The codes of an `error` of an update that the same content gets each time, so it is never sent again.
const REFUSED_UPDATE: ReadonlySet<string> = new Set(['protected_key', 'document_too_large'])

// The codes of a `closed` after which the provider opens the document again: the room could not send content that was
// appended outside it (ruling 69), it broke, or the server could not do its work for a while.
const RETRY_CLOSED: ReadonlySet<string> = new Set(['storage', 'server_busy', 'hook_timeout', 'server_error', 'read_only'])

/**
 * `loading`: no `state_reply` yet. `synced`: the doc follows the room. `offline`: the socket is down. `readOnly`: the
 * server takes no update of this connection; the provider keeps them. `refused`: the server refused an update for good
 * (spec 13.4); nothing of the document is sent, and each edit goes into the recoverable entry until `discard`.
 * `closed`: the provider is over.
 *
 * A document that the server does not hold, and that a queued insert creates, stays `loading` until the insert has its
 * answer.
 */
export type ProviderStatus = 'loading' | 'synced' | 'offline' | 'readOnly' | 'refused' | 'closed'

/**
 * `reopen`: the server refused an update for good; the app closes the provider and opens the document again.
 * `too_large`: the local changes are larger than a transfer can be; they stay in the doc.
 */
export type ReadOnlyReason = 'reopen' | 'too_large' | null

export interface YjsProvider {
    readonly status: ProviderStatus
    readonly reason: ReadOnlyReason
    /** The local updates that the server has not acknowledged. */
    readonly pending: number
    /**
     * Resolves when the first `state_reply` is applied; rejects when the provider closes before it, and with `refused`
     * when the status is `refused` before it.
     */
    readonly synced: Promise<void>
    /** Calls `fn` at each change of `status` or `reason`; the result ends the listening. */
    on(event: 'status', fn: (status: ProviderStatus, reason: ReadOnlyReason) => void): () => void
    /** Calls `fn` once when the server or the connection ends the provider; `close()` of the app does not call it. */
    on(event: 'closed', fn: (error: FerrobaseError) => void): () => void
    /** Leaves the room. An update that the server has not acknowledged, and could not be sent now, stays in the doc only. */
    close(): void
}

export interface OpenOptions {
    /** The awareness of the doc: the provider sends its local state and applies the states of the others. */
    awareness?: Awareness
}

/** The members of `connection.yjs`. */
export interface YjsDocuments {
    /**
     * Opens the document `documentId` (the value of a `yjs` field) into `doc`. Throws `invalid_id` for an id that is not
     * a ULID, `invalid_client_id` for a doc whose client id is in the range of the server (2^32 and more), `id_in_use`
     * for a document that is open already, `refused_state` for a doc that holds refused state of a discarded entry, and
     * the error of a connection that is closed for good.
     */
    open(documentId: string, doc: Y.Doc, options?: OpenOptions): YjsProvider
    /** The documents that the server no longer holds or refused for good, with their local state (spec section 13.4). */
    recoverable(): Promise<RecoverableDocument[]>
    /** Deletes the recoverable entry of `documentId`: the only copy of its local state. */
    discard(documentId: string): Promise<void>
}

/** True when `diff` holds content, or a deletion, that the diff of the server does not tell it has. */
function hasNews(diff: Uint8Array, serverDiff: Uint8Array): boolean {
    const mine = Y.decodeUpdate(diff)
    if (mine.structs.length > 0) {
        return true
    }
    const theirs = Y.decodeUpdate(serverDiff).ds.clients
    for (const [client, ranges] of mine.ds.clients) {
        const held = theirs.get(client) ?? []
        for (const range of ranges) {
            if (!held.some((other) => other.clock <= range.clock && range.clock + range.len <= other.clock + other.len)) {
                return true
            }
        }
    }
    return false
}

/** A state or an update with no struct and no delete is 2 bytes. */
const hasContent = (update: Uint8Array) => update.length > 2

/** Adjacent updates merged into groups of at most `limit` bytes; an update over the limit stays alone. */
function groupsOf(updates: readonly Uint8Array[], limit: number): Uint8Array[] {
    const groups: Uint8Array[][] = []
    let size = 0
    for (const update of updates) {
        const group = groups.at(-1)
        if (group !== undefined && size + update.length <= limit) {
            group.push(update)
            size += update.length
        } else {
            groups.push([update])
            size = update.length
        }
    }
    return groups.map((group) => (group.length === 1 ? (group[0] as Uint8Array) : Y.mergeUpdates(group)))
}

/** The Yjs documents of the connection of `port`. */
export function createYjsDocuments(port: YjsPort): { sink: YjsSink; api: YjsDocuments } {
    // With no queue there is no store: a gone document is kept in memory only.
    const table = port.documents()
    const memory: Parameters<typeof memoryDocuments>[0] = new Map()
    const store = createYjsStore(table ?? memoryDocuments(memory))
    // The user of the last `ready`: the memory and the open providers are this user's.
    let user: string | null = port.user()
    let refusals = 0
    const providers = new Map<string, DocumentProvider>()
    let transfer = 0
    // One bucket for all documents: the server has one for each socket, so each `ready` starts a new one.
    let bucket: TokenBucket | null = null
    const newBucket = () => {
        const limits = port.ready()?.limits
        bucket = limits === undefined ? null : new TokenBucket(limits.yjsRatePerSecond, limits.yjsRateBurst, port.now())
    }
    const host: Host = {
        port,
        store,
        persistent: table !== null,
        refusedIds: new Map(),
        refusedDocs: new WeakMap(),
        nextRefusal: () => {
            refusals += 1
            return refusals
        },
        keepFailed: (cause) => {
            const detail = cause instanceof Error ? cause.message : String(cause)
            port.report(new FerrobaseError('queue_storage', `A Yjs document could not use the local store: ${detail}`))
        },
        send: (frame) => {
            bucket?.spend(port.now())
            port.send(frame)
        },
        takeToken: () => bucket?.take(port.now()) ?? 0,
        sendPaid: (frame) => port.send(frame),
        nextTransfer: () => {
            transfer += 1
            return transfer
        },
        forget: (documentId) => providers.delete(documentId),
    }
    const all = (run: (provider: DocumentProvider) => void) => {
        for (const provider of [...providers.values()]) {
            run(provider)
        }
    }
    // With a queue, the connection of another user stops and its store goes. With none, the connection goes on, so
    // the providers and the documents in memory go here: the next user gets none of them. A provider that opened
    // offline has no user of its own, so each one ends. The end of a provider saves, so the memory is cleared after.
    const forgetUser = () => {
        if (table !== null) {
            return
        }
        all((provider) => provider.finish(new FerrobaseError('other_user', 'The user of the connection changed since the document was opened')))
        memory.clear()
        host.refusedIds.clear()
        user = null
    }
    return {
        sink: {
            userChanged: forgetUser,
            ready: () => {
                const now = port.ready()?.user.id ?? null
                if (user !== null && now !== user) {
                    forgetUser()
                }
                user = now
                newBucket()
                all((provider) => provider.socketReady())
            },
            frame: (bytes) => {
                const frame = decodeFrame(bytes)
                if (frame === null) {
                    port.report(new FerrobaseError('invalid_message', 'The server sent a binary frame that is not valid'))
                    return
                }
                providers.get(frame.documentId)?.frame(frame)
            },
            socketClosed: () => all((provider) => provider.socketClosed()),
            stopped: (error) => all((provider) => provider.finish(error)),
        },
        api: {
            recoverable: () => store.recoverable(),
            discard: (documentId) => {
                providers.get(documentId)?.discarded()
                host.refusedIds.delete(documentId)
                return store.discard(documentId)
            },
            open(documentId, doc, options) {
                const failure = port.failure()
                if (failure !== null) {
                    throw failure
                }
                if (!isUlid(documentId)) {
                    throw new FerrobaseError('invalid_id', `The document id ${documentId} is not a ULID`)
                }
                if (doc.clientID >= SERVER_CLIENT_IDS) {
                    throw new FerrobaseError('invalid_client_id', `The client id of the doc is in the range of the server: ${doc.clientID}`)
                }
                if (providers.has(documentId)) {
                    throw new FerrobaseError('id_in_use', `The document ${documentId} is open already`)
                }
                // The client id of such a doc has items that the server refused: without the entry, a new doc is needed.
                const held = host.refusedDocs.get(doc)
                if (held !== undefined && !(held.documentId === documentId && host.refusedIds.get(documentId) === held.refusal)) {
                    throw new FerrobaseError('refused_state', `The doc holds refused state of the document ${held.documentId}: open a new doc`)
                }
                // The first document can come after the `ready` of the socket.
                if (bucket === null) {
                    newBucket()
                }
                const provider = new DocumentProvider(host, documentId, doc, options?.awareness, held !== undefined)
                providers.set(documentId, provider)
                provider.start()
                return provider
            },
        },
    }
}

/** What a provider needs of the documents of its connection. */
interface Host {
    port: YjsPort
    store: YjsStore
    /** The store is on the queue: each document is loaded from it and saved to it. */
    persistent: boolean
    /** The documents with a refused entry that this connection knows of, with the number of the refusal. */
    refusedIds: Map<string, number>
    /** Each doc that holds refused state, with its document and the refusal; kept in memory only. */
    refusedDocs: WeakMap<Y.Doc, { documentId: string; refusal: number }>
    nextRefusal(): number
    keepFailed(cause: unknown): void
    /** Sends a frame at once, and counts it in the bucket. */
    send(frame: Uint8Array<ArrayBuffer>): void
    /** Takes a token of the bucket and gives 0; with none, the milliseconds until there is one. */
    takeToken(): number
    /** Sends a frame whose token `takeToken` gave. */
    sendPaid(frame: Uint8Array<ArrayBuffer>): void
    /** A new number of a transfer of this client. */
    nextTransfer(): number
    forget(documentId: string): void
}

type Timer = ReturnType<typeof setTimeout>

interface AwarenessChange {
    added: number[]
    updated: number[]
    removed: number[]
}

class DocumentProvider implements YjsProvider {
    status: ProviderStatus = 'loading'
    reason: ReadOnlyReason = null
    readonly synced: Promise<void>

    private readonly host: Host
    private readonly documentId: string
    private readonly doc: Y.Doc
    private readonly awareness: Awareness | undefined
    private readonly statusListeners = new Set<(status: ProviderStatus, reason: ReadOnlyReason) => void>()
    private readonly closedListeners = new Set<(error: FerrobaseError) => void>()
    private settleSynced: { resolve(): void; reject(error: FerrobaseError): void } = { resolve: () => {}, reject: () => {} }

    // The user of the first `ready`: the doc holds this user's edits, which never go out as another user.
    private user: string | null = null
    // A `state_request` went out on this socket and the server has not closed the document.
    private joined = false
    // Its `state_reply` has not come.
    private awaiting = false
    private readOnly = false
    // The last document sequence that the client applied, and the client's counter of its updates.
    private lastSeq = 0
    private counter = 0
    // The updates with no `ack` (spec 13.2); the doc holds their content too. The sent ones are by their counter.
    private readonly unacked = new Map<number, Uint8Array>()
    // The updates that never went out: one merged update, the batches since the last merge, and how many they were.
    private unsent: Uint8Array | null = null
    private fresh: Uint8Array[] = []
    private unsentCount = 0
    // The local state is loaded: before it, no `state_request` goes out.
    private loaded: boolean
    // The stored entry is recoverable work: the server did not hold the document.
    private gone = false
    // The server refused an update for good: no frame of the document goes out again (spec 13.4).
    private refused: boolean
    // The app discarded the recoverable entry: a refused document writes it no more.
    private dropped = false
    // The store has the mark: a later save only adds to the entry, so that it never makes a discarded one again.
    private marked: boolean
    // The server did not take an update, so the later ones lack content: their refusal says nothing of the document.
    private behind = false
    private dirty = false
    private saveTimer: Timer | null = null
    // The queued insert of the document that waited at the last `state_request`, and the one that the provider waits for.
    private insertAtJoin: Promise<void> | null = null
    private waiting: Promise<void> | null = null
    // The diff is over the limit of a transfer: later updates depend on it, so none goes out.
    private tooLarge = false
    // The local updates of the running batch, one for each transaction.
    private batch: Uint8Array[] = []
    private batchTimer: Timer | null = null
    // The wait before the next `state_request` after a refusal, and the refusals in a row.
    private retryTimer: Timer | null = null
    private retries = 0
    // The chunked update that goes out, with its counter.
    private outbound: { sender: ChunkSender; counter: number } | null = null
    // The chunked frame of the server that comes in, and the last `chunk_ack` that went out.
    private inbound: Reassembly | null = null
    private lastAck: { transfer: number; index: number } | null = null
    private ackTimer: Timer | null = null
    // The wait for a token of the next chunk.
    private paceTimer: Timer | null = null
    private awarenessTimer: Timer | null = null
    private awarenessSentAt = Number.NEGATIVE_INFINITY
    // An awareness frame went out on an earlier join: the room has its clock.
    private announced = false
    private bumping = false

    constructor(host: Host, documentId: string, doc: Y.Doc, awareness: Awareness | undefined, refused: boolean) {
        this.host = host
        this.documentId = documentId
        this.doc = doc
        this.awareness = awareness
        this.refused = refused
        this.marked = refused
        if (refused) {
            this.status = 'refused'
        }
        this.loaded = !host.persistent && !host.refusedIds.has(documentId)
        this.synced = new Promise((resolve, reject) => {
            this.settleSynced = { resolve, reject }
        })
        // An app that does not read `synced` gets no unhandled rejection.
        this.synced.catch(() => {})
        doc.on('update', this.onUpdate)
        doc.on('destroy', this.onDestroy)
        awareness?.on('update', this.onAwareness)
    }

    get pending(): number {
        return this.unacked.size + this.unsentCount + (this.batch.length > 0 ? 1 : 0)
    }

    on(event: 'status', fn: (status: ProviderStatus, reason: ReadOnlyReason) => void): () => void
    on(event: 'closed', fn: (error: FerrobaseError) => void): () => void
    on(
        event: 'status' | 'closed',
        fn: ((status: ProviderStatus, reason: ReadOnlyReason) => void) | ((error: FerrobaseError) => void)
    ): () => void {
        // The overloads pair each event with the type of its listener.
        const listeners = (event === 'status' ? this.statusListeners : this.closedListeners) as Set<typeof fn>
        listeners.add(fn)
        return () => {
            listeners.delete(fn)
        }
    }

    close(): void {
        if (this.status === 'closed') {
            return
        }
        this.flush()
        if (this.joined) {
            this.send(Kind.close, 0, new Uint8Array(0))
        }
        this.end(new FerrobaseError('closed', 'The document was closed'))
    }

    /** The provider ends by the server or the connection, not by the app. */
    finish(error: FerrobaseError): void {
        if (this.status === 'closed') {
            return
        }
        this.end(error)
        for (const listener of [...this.closedListeners]) {
            this.call(() => listener(error))
        }
    }

    /** Loads the local state, so that the document shows offline, then asks for the document. */
    start(): void {
        if (this.loaded) {
            this.socketReady()
            return
        }
        this.host.store.load(this.documentId).then(
            (found) => this.loadedState(found),
            (cause) => {
                this.host.keepFailed(cause)
                this.loadedState(null)
            }
        )
    }

    private loadedState(found: LocalDocument | null): void {
        if (this.status === 'closed') {
            return
        }
        // Discarded while the store read it: a doc with none of the refused state takes nothing of it.
        const discarded = !this.refused && this.dropped && found?.kind === 'refused'
        if (found !== null && !discarded) {
            this.gone = found.kind === 'gone'
            this.apply(found.state)
            if (hasContent(found.unacked)) {
                this.apply(found.unacked)
                this.keepUnsent(found.unacked)
            }
        }
        this.loaded = true
        if (this.refused || (found?.kind === 'refused' && !discarded)) {
            this.marked = true
            this.holdRefused()
        } else {
            this.dropped = false
        }
        this.socketReady()
    }

    /** The app discards the recoverable entry; a live entry stays, so an open document with one saves on. */
    discarded(): void {
        if (this.refused || !this.loaded) {
            this.dropped = true
        }
    }

    // Keeps the doc and its later edits in the refused entry, and tells the app. The mark holds across a reload.
    private holdRefused(): void {
        this.refused = true
        if (!this.dropped) {
            let refusal = this.host.refusedIds.get(this.documentId)
            if (refusal === undefined) {
                refusal = this.host.nextRefusal()
                this.host.refusedIds.set(this.documentId, refusal)
            }
            this.host.refusedDocs.set(this.doc, { documentId: this.documentId, refusal })
        }
        this.dirty = true
        this.save()
        this.setStatus('refused', null)
        this.settleSynced.reject(new FerrobaseError('refused', 'The server refused an update of the document for good'))
    }

    // Another tab discarded the entry: this one writes it no more, and the doc is as after its own discard.
    private discardedElsewhere(): void {
        this.dropped = true
        if (this.host.refusedIds.get(this.documentId) === this.host.refusedDocs.get(this.doc)?.refusal) {
            this.host.refusedIds.delete(this.documentId)
        }
    }

    /** A `ready` socket is there (or none yet): the document is asked for again. */
    socketReady(): void {
        const ready = this.host.port.ready()
        if (ready === null || !this.loaded) {
            return
        }
        if (this.user !== null && this.user !== ready.user.id) {
            this.finish(new FerrobaseError('other_user', 'The connection has another user than the one who opened the document'))
            return
        }
        this.user = ready.user.id
        this.join()
    }

    socketClosed(): void {
        this.leave()
        this.readOnly = false
        this.tooLarge = false
        if (!this.refused) {
            this.setStatus('offline', null)
        }
    }

    frame(frame: Frame): void {
        if (!this.joined) {
            return
        }
        this.receive(frame.kind, Number(frame.seq), frame.payload)
    }

    private receive(kind: FrameKind, seq: number, payload: Uint8Array): void {
        switch (kind) {
            case Kind.stateReply:
                this.stateReply(seq, payload)
                break
            case Kind.update:
                // A lost update leaves the doc behind: the state is asked for again.
                if (this.apply(payload)) {
                    this.lastSeq = seq
                } else {
                    this.retry()
                }
                break
            case Kind.chunk:
                this.chunk(seq, payload)
                break
            case Kind.chunkAck: {
                const ack = decodeChunkAck(payload)
                if (ack !== null) {
                    this.outbound?.sender.ack(ack.transfer, ack.index)
                    this.pump()
                }
                break
            }
            case Kind.ack:
                if (decodeAck(payload) !== null && this.unacked.delete(seq)) {
                    this.retries = 0
                    this.changed()
                }
                break
            case Kind.awareness:
                this.remoteAwareness(payload)
                break
            case Kind.error:
                this.error(seq, payload)
                break
            case Kind.close:
                this.closedByServer(payload)
                break
        }
    }

    // Sends `state_request`: it opens the room, or opens it again, and its reply starts the sync from the doc.
    private join(): void {
        if (this.refused) {
            return
        }
        this.clearRetry()
        this.waiting = null
        this.insertAtJoin = this.host.port.pendingInsert(this.documentId)
        this.joined = true
        this.awaiting = true
        this.outbound = null
        this.inbound = null
        this.lastAck = null
        this.send(Kind.stateRequest, this.lastSeq, Y.encodeStateVector(this.doc))
    }

    // The server holds nothing more of this document for the socket.
    private leave(): void {
        this.clearRetry()
        this.clearTimer('ackTimer')
        this.clearTimer('paceTimer')
        this.clearTimer('awarenessTimer')
        this.waiting = null
        this.joined = false
        this.awaiting = false
        this.outbound = null
        this.inbound = null
        this.lastAck = null
        this.removeRemoteStates()
    }

    private stateReply(seq: number, payload: Uint8Array): void {
        const reply = decodeStateReply(payload)
        // A role change has a diff with no struct and no delete.
        if (reply === null || !this.apply(reply.diff)) {
            this.retry()
            return
        }
        // The diff for the server, made before anything is dropped: it needs a state vector that decodes.
        let outgoing: Uint8Array | null = null
        if (!reply.readOnly) {
            try {
                const diff = Y.encodeStateAsUpdate(this.doc, reply.stateVector)
                outgoing = hasNews(diff, reply.diff) ? diff : null
            } catch (cause) {
                const detail = cause instanceof Error ? cause.message : String(cause)
                this.host.port.report(new FerrobaseError('invalid_update', `The state vector of the server does not decode: ${detail}`))
                this.retry()
                return
            }
        }
        const first = this.awaiting
        this.awaiting = false
        this.clearRetry()
        this.lastSeq = seq
        this.readOnly = reply.readOnly
        this.tooLarge = false
        this.behind = false
        this.outbound = null
        if (this.gone) {
            this.gone = false
            this.host.store.revive(this.documentId).catch(this.host.keepFailed)
        }
        if (!reply.readOnly) {
            // The diff holds each update of the batch and each one with no `ack`. It is the first update after the
            // reply, so the server takes it also when it is larger than `maxUpdateBytes`.
            this.clearTimer('batchTimer')
            this.batch = []
            this.unacked.clear()
            this.unsent = null
            this.fresh = []
            this.unsentCount = 0
            if (outgoing === null) {
                this.retries = 0
            } else {
                this.sendUpdate(outgoing)
            }
        }
        if (reply.readOnly) {
            this.setStatus('readOnly', this.reason === 'reopen' ? 'reopen' : null)
        } else if (!this.tooLarge) {
            this.setStatus('synced', null)
        }
        this.changed()
        this.settleSynced.resolve()
        if (first) {
            this.announce()
        }
    }

    private apply(update: Uint8Array): boolean {
        try {
            Y.applyUpdate(this.doc, update, this)
            return true
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            this.host.port.report(new FerrobaseError('invalid_update', `An update of the server could not be applied: ${detail}`))
            return false
        }
    }

    private chunk(seq: number, payload: Uint8Array): void {
        const decoded = decodeChunk(payload)
        if (decoded === null) {
            this.retry()
            return
        }
        const { header, data } = decoded
        if (header.index === 0) {
            const chunkBytes = this.host.port.ready()?.limits.chunkBytes
            if (chunkBytes === undefined || !takesTransfer(header, chunkBytes)) {
                this.inbound = null
                const size = `${header.totalBytes} bytes in ${header.count} chunks`
                this.host.port.report(new FerrobaseError('transfer_too_large', `The server sent a transfer of ${size}`))
                this.retry()
                return
            }
            this.inbound = new Reassembly(header)
        }
        // A later chunk of a transfer that this provider dropped is still on its way: it is nothing.
        if (this.inbound === null || this.inbound.header.transfer !== header.transfer) {
            return
        }
        const pushed = this.inbound.push(header, data)
        if (!pushed.ok) {
            this.inbound = null
            this.retry()
            return
        }
        this.lastAck = { transfer: header.transfer, index: header.index }
        this.sendAck()
        if (pushed.whole !== null) {
            this.inbound = null
            this.receive(header.inner, seq, pushed.whole)
        }
    }

    private sendAck(): void {
        if (this.lastAck !== null) {
            this.send(Kind.chunkAck, 0, encodeChunkAck(this.lastAck.transfer, this.lastAck.index))
        }
    }

    private error(seq: number, payload: Uint8Array): void {
        const error = decodeError(payload)
        if (error === null) {
            return
        }
        const { code, message } = error
        if (code === 'refused_read_only') {
            this.readOnly = true
            // Only the app opens the document again.
            this.clearRetry()
            this.setStatus('readOnly', 'reopen')
            return
        }
        if (code === 'rate_limited' && (seq === 0 || this.awaiting)) {
            // The refused frame is a `chunk_ack` of the transfer that comes in, else the `state_request`. An ack tells the
            // highest chunk, so the last one stands for each that the server refused.
            if (this.inbound !== null || (!this.awaiting && this.lastAck !== null)) {
                this.ackTimer ??= setTimeout(() => {
                    this.ackTimer = null
                    this.sendAck()
                }, RATE_RETRY_MS)
            } else if (this.awaiting) {
                this.retry()
            }
            return
        }
        // While a `state_request` waits, the refusals are of frames whose content its diff holds.
        if (this.awaiting || this.retryTimer !== null) {
            return
        }
        // A `seq` of 0 is no update (an `awareness` frame that the server does not take, spec 12.5).
        if (!this.unacked.has(seq)) {
            if (seq === 0) {
                this.host.port.report(new FerrobaseError(code, message))
            }
            return
        }
        // A transfer of the refused update ends here, so the later updates do not wait for its acks.
        if (this.outbound?.counter === seq) {
            this.outbound = null
        }
        if (code === 'read_only') {
            this.readOnly = true
            this.behind = true
            this.setStatus('readOnly', this.reason)
            this.flush()
        } else if (RETRY_UPDATE.has(code)) {
            this.retry()
        } else if (REFUSED_UPDATE.has(code) || (code === 'invalid_update' && !this.behind)) {
            // After an earlier refusal an `invalid_update` can come from the missing content, so it says nothing then.
            this.host.port.report(new FerrobaseError(code, message))
            this.refuse()
        } else {
            // The update stays in the list: a later `state_request` sends the diff that holds it.
            this.behind = true
            this.host.port.report(new FerrobaseError(code, message))
            this.flush()
        }
    }

    // Refused for good (spec 13.4): the room is left, and no update or diff of the document goes out again.
    private refuse(): void {
        if (this.joined) {
            this.send(Kind.close, 0, new Uint8Array(0))
        }
        this.leave()
        this.holdRefused()
    }

    private closedByServer(payload: Uint8Array): void {
        const error = decodeError(payload) ?? { code: 'invalid_message', message: 'The server closed the document' }
        if (error.code === 'unknown_document') {
            this.unknownDocument(new FerrobaseError(error.code, error.message))
            return
        }
        if (!RETRY_CLOSED.has(error.code)) {
            this.finish(new FerrobaseError(error.code, error.message))
            return
        }
        this.leave()
        this.setStatus('loading', null)
        this.retry()
    }

    // Offline creation (spec section 13.3): with a queued insert of the document, the provider waits for its answer and
    // asks again. Else the document is gone, and its content is the only copy (spec section 13.4).
    private unknownDocument(error: FerrobaseError): void {
        const insert = this.host.port.pendingInsert(this.documentId) ?? this.insertAtJoin
        if (insert === null) {
            this.keepGone()
            this.finish(error)
            return
        }
        this.leave()
        this.setStatus('loading', null)
        this.waiting = insert
        insert.then(() => {
            if (this.waiting === insert) {
                this.join()
            }
        })
    }

    private keepGone(): void {
        const state = Y.encodeStateAsUpdate(this.doc)
        if (!hasContent(state)) {
            return
        }
        this.dirty = false
        this.host.store.markGone(this.documentId, state, this.unackedUpdate()).catch(this.host.keepFailed)
    }

    private keepUnsent(update: Uint8Array): void {
        this.fresh.push(update)
        this.unsentCount += 1
        // With a store, each save merges them first.
        if (this.fresh.length >= FOLD_AT) {
            this.fold()
        }
    }

    // Merges the batches since the last merge into the one entry.
    private fold(): void {
        if (this.fresh.length > 0) {
            this.unsent = Y.mergeUpdates(this.unsent === null ? this.fresh : [this.unsent, ...this.fresh])
            this.fresh = []
        }
    }

    // The updates that the server has not acknowledged, merged; empty with none.
    private unackedUpdate(): Uint8Array {
        this.fold()
        const unsent = this.unsent === null ? [] : [this.unsent]
        const updates = [...this.unacked.values(), ...unsent, ...this.batch]
        return updates.length === 0 ? new Uint8Array(0) : Y.mergeUpdates(updates)
    }

    // The store gets the state after `SAVE_MS`, and at the end of the provider.
    private changed(): void {
        // A refused entry is written also with no queue: it is the only copy of what the app can export.
        if ((!this.host.persistent && !this.refused) || this.status === 'closed') {
            return
        }
        this.dirty = true
        this.saveTimer ??= setTimeout(() => {
            this.saveTimer = null
            this.save()
        }, SAVE_MS)
    }

    private save(): void {
        if (!this.dirty) {
            return
        }
        this.dirty = false
        const state = Y.encodeStateAsUpdate(this.doc)
        if (!hasContent(state) || (this.refused && this.dropped)) {
            return
        }
        this.write(state, this.unackedUpdate()).catch(this.host.keepFailed)
    }

    private async write(state: Uint8Array, unacked: Uint8Array): Promise<void> {
        const { store } = this.host
        if (!this.refused) {
            await store.save(this.documentId, state, unacked)
        } else if (!this.marked) {
            // A mark that the store did not take is written again by the next save.
            await store.markRefused(this.documentId, state, unacked)
            this.marked = true
        } else if (!(await store.updateRefused(this.documentId, state, unacked))) {
            this.discardedElsewhere()
        }
    }

    // A new `state_request` after a wait that doubles with each refusal in a row.
    private retry(): void {
        if (this.retryTimer !== null) {
            return
        }
        const wait = Math.min(RATE_RETRY_MS * 2 ** this.retries, RATE_RETRY_MAX_MS)
        this.retries += 1
        this.retryTimer = setTimeout(() => {
            this.retryTimer = null
            this.join()
        }, wait)
    }

    private readonly onUpdate = (update: Uint8Array, origin: unknown): void => {
        this.changed()
        if (origin === this) {
            return
        }
        this.batch.push(update)
        this.batchTimer ??= setTimeout(() => {
            this.batchTimer = null
            this.flush()
        }, UPDATE_BATCH_MS)
    }

    private readonly onDestroy = (): void => {
        this.close()
    }

    // Sends the updates of the batch, merged up to `maxUpdateBytes` in one frame; a larger change is not cut inside a
    // transaction. With the document not open for writes, they join the list of the updates with no `ack`.
    private flush(): void {
        // A chunked update goes out: the server applies what follows after it, so the later updates wait for its chunks.
        if (this.batch.length === 0) {
            return
        }
        const ready = this.host.port.ready()
        const limit = ready?.limits.maxUpdateBytes ?? 0
        if (this.outbound !== null && !this.outbound.sender.allSent) {
            // The batch stays bounded while it waits.
            this.batch = groupsOf(this.batch, limit)
            return
        }
        this.clearTimer('batchTimer')
        const updates = this.batch.splice(0)
        const open = ready !== null && this.joined && !this.awaiting && !this.readOnly && !this.tooLarge && this.retryTimer === null
        if (!open || updates.some((update) => update.length > limit)) {
            this.keepUnsent(Y.mergeUpdates(updates))
            // One change over the limit can go only as the first update after a `state_reply` (spec 12.4).
            if (open) {
                this.join()
            }
            return
        }
        const groups = groupsOf(updates, limit)
        for (const [index, group] of groups.entries()) {
            this.sendUpdate(group)
            if (this.outbound !== null && !this.outbound.sender.allSent) {
                this.batch.unshift(...groups.slice(index + 1))
                return
            }
        }
    }

    private sendUpdate(update: Uint8Array): void {
        const limits = this.host.port.ready()?.limits
        if (limits === undefined) {
            return
        }
        // The server refuses such a transfer each time.
        if (update.length > limits.maxTransferBytes) {
            this.keepUnsent(update)
            const detail = `An update of ${update.length} bytes is over the limit of a transfer, ${limits.maxTransferBytes}`
            this.host.port.report(new FerrobaseError('transfer_too_large', detail))
            this.tooLarge = true
            this.setStatus('readOnly', 'too_large')
            return
        }
        this.counter += 1
        this.unacked.set(this.counter, update)
        if (update.length <= Math.min(limits.chunkBytes, limits.maxUpdateBytes)) {
            this.send(Kind.update, this.counter, update)
            return
        }
        const sender = new ChunkSender(Kind.update, update, this.host.nextTransfer(), limits.chunkBytes, limits.chunkWindow)
        this.outbound = { sender, counter: this.counter }
        this.pump()
    }

    // Sends the chunks that the window and the rate allow; after the last one, the updates that waited for them.
    private pump(): void {
        const outbound = this.outbound
        if (outbound === null) {
            return
        }
        while (outbound.sender.open) {
            const wait = this.host.takeToken()
            if (wait > 0) {
                this.paceTimer ??= setTimeout(() => {
                    this.paceTimer = null
                    this.pump()
                }, wait)
                break
            }
            const chunk = outbound.sender.nextChunk()
            if (chunk !== null) {
                this.host.sendPaid(this.encode(Kind.chunk, outbound.counter, chunk))
            }
        }
        if (outbound.sender.done) {
            this.outbound = null
        }
        if (outbound.sender.allSent) {
            this.flush()
        }
    }

    private readonly onAwareness = (_change: AwarenessChange, origin: unknown): void => {
        if (origin === 'local' && !this.bumping) {
            this.scheduleAwareness()
        }
    }

    // The local state goes to a room that the connection joined.
    private announce(): void {
        const awareness = this.awareness
        const state = awareness?.getLocalState()
        if (awareness === undefined || state === null || state === undefined) {
            return
        }
        if (this.announced) {
            // The room left this client out with its clock plus one (the synthetic leave, spec 12.5): the others take
            // the state again only with a later clock.
            this.bumping = true
            awareness.setLocalState(state)
            awareness.setLocalState(state)
            this.bumping = false
        }
        this.scheduleAwareness()
    }

    private scheduleAwareness(): void {
        if (!this.joined || this.awaiting || this.awarenessTimer !== null) {
            return
        }
        const wait = this.awarenessSentAt + AWARENESS_MS - this.host.port.now()
        if (wait <= 0) {
            this.sendAwareness()
            return
        }
        this.awarenessTimer = setTimeout(() => {
            this.awarenessTimer = null
            this.sendAwareness()
        }, wait)
    }

    private sendAwareness(): void {
        const awareness = this.awareness
        if (awareness === undefined || !awareness.meta.has(awareness.clientID)) {
            return
        }
        this.awarenessSentAt = this.host.port.now()
        this.announced = true
        this.send(Kind.awareness, 0, encodeAwarenessUpdate(awareness, [awareness.clientID]))
    }

    private remoteAwareness(payload: Uint8Array): void {
        if (this.awareness === undefined) {
            return
        }
        try {
            applyAwarenessUpdate(this.awareness, payload, this)
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            this.host.port.report(new FerrobaseError('invalid_message', `An awareness update of the server could not be applied: ${detail}`))
        }
    }

    // The states of the others end with the room. Their clocks go too: the snapshot of the next join holds the same
    // clocks, which the awareness would else drop as old.
    private removeRemoteStates(): void {
        const awareness = this.awareness
        if (awareness === undefined) {
            return
        }
        const others = [...awareness.getStates().keys()].filter((id) => id !== awareness.clientID)
        this.call(() => removeAwarenessStates(awareness, others, this))
        for (const id of others) {
            awareness.meta.delete(id)
        }
    }

    private end(error: FerrobaseError): void {
        this.doc.off('update', this.onUpdate)
        this.doc.off('destroy', this.onDestroy)
        this.awareness?.off('update', this.onAwareness)
        this.clearTimer('batchTimer')
        this.clearTimer('saveTimer')
        // Before `closed`, and now: a sign-out deletes the store after this save, not before it.
        this.save()
        this.batch = []
        this.leave()
        this.host.forget(this.documentId)
        this.setStatus('closed', null)
        this.settleSynced.reject(error)
    }

    private encode(kind: FrameKind, seq: number, payload: Uint8Array): Uint8Array<ArrayBuffer> {
        return encodeFrame({ kind, documentId: this.documentId, seq: BigInt(seq), payload })
    }

    private send(kind: FrameKind, seq: number, payload: Uint8Array): void {
        this.host.send(this.encode(kind, seq, payload))
    }

    private setStatus(status: ProviderStatus, reason: ReadOnlyReason): void {
        if (this.status === status && this.reason === reason) {
            return
        }
        this.status = status
        this.reason = reason
        for (const listener of [...this.statusListeners]) {
            this.call(() => listener(status, reason))
        }
    }

    // A handler is the app's code: its failure must not stop the provider.
    private call(run: () => void): void {
        try {
            run()
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            this.host.port.report(new FerrobaseError('handler_failed', `A handler of a Yjs document threw: ${detail}`))
        }
    }

    private clearRetry(): void {
        this.clearTimer('retryTimer')
    }

    private clearTimer(name: 'batchTimer' | 'retryTimer' | 'ackTimer' | 'paceTimer' | 'awarenessTimer' | 'saveTimer'): void {
        const timer = this[name]
        if (timer !== null) {
            clearTimeout(timer)
            this[name] = null
        }
    }
}
