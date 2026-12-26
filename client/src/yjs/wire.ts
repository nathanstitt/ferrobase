// The binary Yjs frame of protocol 8 (2d spec sections 12.1 and 12.2), as `yjs_wire.rs` of the server: a kind byte, the
// 128 bits of the document's ULID, a `seq` of 8 bytes, then the payload. All integers are big-endian. This module reads
// and writes bytes only; it needs no `yjs`.

import { isUlid } from '../id.ts'

/** The bytes before the payload: the kind (1), the document id (16) and `seq` (8). */
export const HEADER_BYTES = 25

/** The bytes of a chunk header: the inner kind (1), `transfer` (4), `index` (4), `count` (4) and `totalBytes` (8). */
export const CHUNK_HEADER_BYTES = 21

/** The kinds of a frame. `close` is `close` from the client and `closed` from the server. */
export const Kind = {
    update: 1,
    stateRequest: 2,
    stateReply: 3,
    awareness: 4,
    chunk: 5,
    ack: 6,
    chunkAck: 7,
    error: 8,
    close: 9,
} as const

export type FrameKind = (typeof Kind)[keyof typeof Kind]

/** One frame. `documentId` is the ULID text; `seq` is 8 bytes, so it is a `bigint`. */
export interface Frame {
    kind: FrameKind
    documentId: string
    seq: bigint
    payload: Uint8Array
}

/** The header of a `chunk` payload. */
export interface ChunkHeader {
    inner: FrameKind
    transfer: number
    index: number
    count: number
    totalBytes: number
}

/** The parts of a `state_reply` payload. */
export interface StateReply {
    readOnly: boolean
    stateVector: Uint8Array
    diff: Uint8Array
}

const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'

function isKind(value: number): value is FrameKind {
    return value >= Kind.update && value <= Kind.close
}

function view(bytes: Uint8Array): DataView {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
}

/** The 16 bytes of a ULID, or null when `text` is not a ULID. */
export function ulidToBytes(text: string): Uint8Array<ArrayBuffer> | null {
    if (!isUlid(text)) {
        return null
    }
    let value = 0n
    for (const character of text) {
        value = (value << 5n) | BigInt(ALPHABET.indexOf(character))
    }
    const bytes = new Uint8Array(16)
    const out = view(bytes)
    out.setBigUint64(0, value >> 64n)
    out.setBigUint64(8, value & 0xffff_ffff_ffff_ffffn)
    return bytes
}

/** The ULID text of 16 bytes. */
export function bytesToUlid(bytes: Uint8Array): string {
    let value = 0n
    for (const byte of bytes) {
        value = (value << 8n) | BigInt(byte)
    }
    let text = ''
    for (let index = 0; index < 26; index += 1) {
        text = ALPHABET[Number(value & 31n)] + text
        value >>= 5n
    }
    return text
}

/** The bytes of a frame. Throws `TypeError` for a document id that is not a ULID. */
export function encodeFrame(frame: Frame): Uint8Array<ArrayBuffer> {
    const id = ulidToBytes(frame.documentId)
    if (id === null) {
        throw new TypeError(`${frame.documentId} is not a ULID`)
    }
    const bytes = new Uint8Array(HEADER_BYTES + frame.payload.length)
    bytes[0] = frame.kind
    bytes.set(id, 1)
    view(bytes).setBigUint64(17, frame.seq)
    bytes.set(frame.payload, HEADER_BYTES)
    return bytes
}

/** The frame of `bytes`, or null for fewer than 25 bytes or a kind that no frame has. */
export function decodeFrame(bytes: Uint8Array): Frame | null {
    const kind = bytes[0]
    if (bytes.length < HEADER_BYTES || kind === undefined || !isKind(kind)) {
        return null
    }
    return {
        kind,
        documentId: bytesToUlid(bytes.subarray(1, 17)),
        seq: view(bytes).getBigUint64(17),
        payload: bytes.subarray(HEADER_BYTES),
    }
}

export function encodeChunk(header: ChunkHeader, data: Uint8Array): Uint8Array<ArrayBuffer> {
    const bytes = new Uint8Array(CHUNK_HEADER_BYTES + data.length)
    const out = view(bytes)
    out.setUint8(0, header.inner)
    out.setUint32(1, header.transfer)
    out.setUint32(5, header.index)
    out.setUint32(9, header.count)
    out.setBigUint64(13, BigInt(header.totalBytes))
    bytes.set(data, CHUNK_HEADER_BYTES)
    return bytes
}

/** The header and the data of a `chunk` payload, or null for a payload that does not have the form. */
export function decodeChunk(payload: Uint8Array): { header: ChunkHeader; data: Uint8Array } | null {
    if (payload.length < CHUNK_HEADER_BYTES) {
        return null
    }
    const read = view(payload)
    const inner = read.getUint8(0)
    if (inner !== Kind.update && inner !== Kind.stateReply) {
        return null
    }
    const header = {
        inner,
        transfer: read.getUint32(1),
        index: read.getUint32(5),
        count: read.getUint32(9),
        totalBytes: Number(read.getBigUint64(13)),
    }
    return { header, data: payload.subarray(CHUNK_HEADER_BYTES) }
}

export function encodeStateReply(reply: StateReply): Uint8Array<ArrayBuffer> {
    const bytes = new Uint8Array(5 + reply.stateVector.length + reply.diff.length)
    bytes[0] = reply.readOnly ? 1 : 0
    view(bytes).setUint32(1, reply.stateVector.length)
    bytes.set(reply.stateVector, 5)
    bytes.set(reply.diff, 5 + reply.stateVector.length)
    return bytes
}

/** Null for a payload of fewer than 5 bytes, a flag bit other than bit 0, or a state vector past the end. */
export function decodeStateReply(payload: Uint8Array): StateReply | null {
    if (payload.length < 5) {
        return null
    }
    const flags = payload[0] ?? 0
    const end = 5 + view(payload).getUint32(1)
    if ((flags & ~1) !== 0 || end > payload.length) {
        return null
    }
    return { readOnly: flags === 1, stateVector: payload.subarray(5, end), diff: payload.subarray(end) }
}

export function encodeAck(docSeq: bigint): Uint8Array<ArrayBuffer> {
    const bytes = new Uint8Array(8)
    view(bytes).setBigUint64(0, docSeq)
    return bytes
}

export function decodeAck(payload: Uint8Array): bigint | null {
    return payload.length === 8 ? view(payload).getBigUint64(0) : null
}

export function encodeChunkAck(transfer: number, index: number): Uint8Array<ArrayBuffer> {
    const bytes = new Uint8Array(8)
    view(bytes).setUint32(0, transfer)
    view(bytes).setUint32(4, index)
    return bytes
}

export function decodeChunkAck(payload: Uint8Array): { transfer: number; index: number } | null {
    return payload.length === 8 ? { transfer: view(payload).getUint32(0), index: view(payload).getUint32(4) } : null
}

/** The payload of an `error` or a `closed` frame. */
export function encodeError(code: string, message: string): Uint8Array<ArrayBuffer> {
    return new TextEncoder().encode(JSON.stringify({ code, message }))
}

export function decodeError(payload: Uint8Array): { code: string; message: string } | null {
    try {
        const json: unknown = JSON.parse(new TextDecoder().decode(payload))
        if (typeof json !== 'object' || json === null) {
            return null
        }
        const { code, message } = json as { code?: unknown; message?: unknown }
        return typeof code === 'string' && typeof message === 'string' ? { code, message } : null
    } catch {
        return null
    }
}
