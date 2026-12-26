// The chunked transfers of binary Yjs frames (2d spec section 12.4), in both directions.

import { type ChunkHeader, encodeChunk, type FrameKind } from './wire.ts'

/** `yjs.maxStateBytes` at its ceiling: an operator can lower it, not raise it. */
export const MAX_STATE_BYTES = 134_217_728

/**
 * The most bytes of one transfer of the server. It is over `maxTransferBytes`, which limits the transfers of a client
 * only: the server sends a `state_reply` or an `update` of up to the whole state, and a reply holds a state vector too.
 */
export const MAX_INBOUND_BYTES = MAX_STATE_BYTES + 1_048_576

/**
 * True when the first chunk of a transfer names a size that the client takes: at most `MAX_INBOUND_BYTES`, in no more
 * chunks than the server's `chunkBytes` gives, and no more chunks than bytes. Each chunk is an array that the
 * reassembly holds, so a transfer of many small ones would cost far more memory than its bytes.
 */
export function takesTransfer(header: ChunkHeader, chunkBytes: number): boolean {
    const most = Math.min(Math.ceil(header.totalBytes / chunkBytes), header.totalBytes)
    return header.totalBytes <= MAX_INBOUND_BYTES && header.count <= most
}

/** The reassembly of one transfer of the server. */
export class Reassembly {
    readonly header: ChunkHeader
    private readonly parts: Uint8Array[] = []
    private next = 0
    private received = 0

    constructor(header: ChunkHeader) {
        this.header = header
    }

    /**
     * Takes the next chunk. `whole` is the payload after the last one, else null. `ok` is false for a chunk out of
     * order or with a changed header, and for more or fewer bytes than the header named.
     */
    push(header: ChunkHeader, data: Uint8Array): { ok: boolean; whole: Uint8Array | null } {
        const first = this.header
        const same = header.inner === first.inner && header.transfer === first.transfer && header.count === first.count && header.totalBytes === first.totalBytes
        const received = this.received + data.length
        const last = header.index + 1 === first.count
        if (!same || header.index !== this.next || data.length === 0 || received > first.totalBytes || (last && received !== first.totalBytes)) {
            return { ok: false, whole: null }
        }
        this.parts.push(data.slice())
        this.received = received
        this.next += 1
        if (!last) {
            return { ok: true, whole: null }
        }
        const whole = new Uint8Array(received)
        let offset = 0
        for (const part of this.parts) {
            whole.set(part, offset)
            offset += part.length
        }
        return { ok: true, whole }
    }
}

/** The sender of one chunked frame: at most `window` chunks with no `chunk_ack`. */
export class ChunkSender {
    private readonly inner: FrameKind
    private readonly payload: Uint8Array
    private readonly chunkBytes: number
    private readonly window: number
    private readonly count: number
    private next = 0
    private acked = 0
    readonly transfer: number

    constructor(inner: FrameKind, payload: Uint8Array, transfer: number, chunkBytes: number, window: number) {
        this.inner = inner
        this.payload = payload
        this.transfer = transfer
        this.chunkBytes = chunkBytes
        this.window = window
        this.count = Math.ceil(payload.length / chunkBytes)
    }

    /** True when a chunk is left and the window has room for it. */
    get open(): boolean {
        return this.next < this.count && this.next - this.acked < this.window
    }

    /** The payload of the next `chunk` frame, or null when all are sent or the window is full. */
    nextChunk(): Uint8Array<ArrayBuffer> | null {
        if (!this.open) {
            return null
        }
        const header = { inner: this.inner, transfer: this.transfer, index: this.next, count: this.count, totalBytes: this.payload.length }
        const data = this.payload.subarray(this.next * this.chunkBytes, (this.next + 1) * this.chunkBytes)
        this.next += 1
        return encodeChunk(header, data)
    }

    /** Chunks up to `index` came in order. An ack of another transfer changes nothing. */
    ack(transfer: number, index: number): void {
        if (transfer === this.transfer && index < this.next) {
            this.acked = Math.max(this.acked, index + 1)
        }
    }

    get allSent(): boolean {
        return this.next === this.count
    }

    get done(): boolean {
        return this.acked === this.count
    }
}
