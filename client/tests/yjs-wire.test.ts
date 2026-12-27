// CW1: the client writes the bytes of the server's test X1 (crates/ferrobase-sync/tests/yjs_wire.rs).
import { describe, expect, it } from 'vitest'
import {
    bytesToUlid,
    CHUNK_HEADER_BYTES,
    decodeAck,
    decodeChunk,
    decodeChunkAck,
    decodeError,
    decodeFrame,
    decodeStateReply,
    encodeAck,
    encodeChunk,
    encodeChunkAck,
    encodeError,
    encodeFrame,
    encodeStateReply,
    type FrameKind,
    HEADER_BYTES,
    Kind,
    ulidToBytes,
} from '../src/yjs/wire.ts'

const bytes = (...values: number[]) => new Uint8Array(values)
const run = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, n) => from + n)

describe('the frame layout (CW1)', () => {
    const documentId = bytesToUlid(bytes(...run(1, 16)))

    it('writes and reads a frame of each kind', () => {
        expect(HEADER_BYTES).toBe(25)
        const kinds = Object.values(Kind) as FrameKind[]
        expect(kinds).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9])
        for (const kind of kinds) {
            const frame = { kind, documentId, seq: 0x0102030405060708n, payload: bytes(0xaa, 0xbb) }
            const expected = bytes(kind, ...run(1, 16), ...run(1, 8), 0xaa, 0xbb)
            expect(encodeFrame(frame)).toEqual(expected)
            expect(decodeFrame(expected)).toEqual(frame)
        }
    })

    it('writes and reads the chunk header and each fixed payload', () => {
        expect(CHUNK_HEADER_BYTES).toBe(21)
        const header = { inner: Kind.stateReply, transfer: 0x0a0b0c0d, index: 2, count: 3, totalBytes: 0x010203040506 }
        const chunk = bytes(3, 0x0a, 0x0b, 0x0c, 0x0d, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 1, 2, 3, 4, 5, 6, 0xee)
        expect(encodeChunk(header, bytes(0xee))).toEqual(chunk)
        expect(decodeChunk(chunk)).toEqual({ header, data: bytes(0xee) })

        const reply = bytes(1, 0, 0, 0, 2, 7, 8, 9)
        expect(encodeStateReply({ readOnly: true, stateVector: bytes(7, 8), diff: bytes(9) })).toEqual(reply)
        expect(decodeStateReply(reply)).toEqual({ readOnly: true, stateVector: bytes(7, 8), diff: bytes(9) })
        expect(encodeStateReply({ readOnly: false, stateVector: bytes(), diff: bytes() })).toEqual(bytes(0, 0, 0, 0, 0))

        expect(encodeAck(0x0102030405060708n)).toEqual(bytes(...run(1, 8)))
        expect(decodeAck(bytes(...run(1, 8)))).toBe(0x0102030405060708n)
        expect(encodeChunkAck(0x01020304, 0x05060708)).toEqual(bytes(...run(1, 8)))
        expect(decodeChunkAck(bytes(...run(1, 8)))).toEqual({ transfer: 0x01020304, index: 0x05060708 })
        expect(decodeError(encodeError('transfer_order', 'a "chunk"'))).toEqual({ code: 'transfer_order', message: 'a "chunk"' })
    })

    it('turns a ULID into its 128 bits and back', () => {
        const zeroes = new Uint8Array(16)
        const at = (index: number, value: number) => zeroes.map((_, n) => (n === index ? value : 0))
        for (const [text, bits] of [
            ['00000000000000000000000000', zeroes],
            ['7ZZZZZZZZZZZZZZZZZZZZZZZZZ', new Uint8Array(16).fill(0xff)],
            ['0000000000000000000000000Z', at(15, 0x1f)],
            ['00000000000000000000000010', at(15, 0x20)],
            ['40000000000000000000000000', at(0, 0x80)],
        ] as const) {
            expect(ulidToBytes(text)).toEqual(bits)
            expect(bytesToUlid(bits)).toBe(text)
        }
        for (const text of ['', '8ZZZZZZZZZZZZZZZZZZZZZZZZZ', '0000000000000000000000000I', '0000000000000000000000000a', '000']) {
            expect(ulidToBytes(text)).toBeNull()
        }
    })

    it('refuses bytes that do not have the form', () => {
        const frame = encodeFrame({ kind: Kind.update, documentId, seq: 0n, payload: bytes() })
        expect(frame.length).toBe(25)
        expect(decodeFrame(frame)).not.toBeNull()
        expect(decodeFrame(frame.subarray(0, 24))).toBeNull()
        expect(decodeFrame(bytes(10, ...frame.subarray(1)))).toBeNull()
        const header = { inner: Kind.update, transfer: 1, index: 0, count: 1, totalBytes: 1 }
        expect(decodeChunk(encodeChunk(header, bytes(1)))).not.toBeNull()
        expect(decodeChunk(encodeChunk(header, bytes(1)).subarray(0, 20))).toBeNull()
        expect(decodeChunk(encodeChunk({ ...header, inner: Kind.ack }, bytes(1)))).toBeNull()
        // A flag bit other than bit 0, and a state vector past the end.
        expect(decodeStateReply(bytes(2, 0, 0, 0, 0))).toBeNull()
        expect(decodeStateReply(bytes(0, 0, 0, 0, 1))).toBeNull()
        expect(decodeAck(bytes(1, 2, 3))).toBeNull()
        expect(decodeChunkAck(bytes(1, 2, 3))).toBeNull()
        expect(decodeError(bytes(1))).toBeNull()
    })
})
