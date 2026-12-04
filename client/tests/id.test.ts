import { afterEach, describe, expect, it, vi } from 'vitest'
import { encodeUlid, newId } from '../src/id'
import { testId } from './helpers'

const ULID = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/

afterEach(() => vi.useRealTimers())

describe('newId', () => {
    it('gives a ULID', () => {
        expect(newId()).toMatch(ULID)
    })

    it('encodes the time of the ULID spec example', () => {
        // The spec's example: time 1469918176385 gives the prefix 01ARYZ6S41.
        expect(encodeUlid(1469918176385, new Uint8Array(10)).slice(0, 10)).toBe('01ARYZ6S41')
        expect(encodeUlid(1469918176385, new Uint8Array(10)).slice(10)).toBe('0000000000000000')
        expect(encodeUlid(0, new Uint8Array(10).fill(255))).toBe('0000000000ZZZZZZZZZZZZZZZZ')
        expect(encodeUlid(2 ** 48 - 1, new Uint8Array(10))).toBe('7ZZZZZZZZZ0000000000000000')
    })

    it('gives ids that sort in the order of creation inside one millisecond', () => {
        vi.useFakeTimers()
        vi.setSystemTime(1_800_000_000_000)
        const ids = Array.from({ length: 1000 }, () => newId())
        expect(new Set(ids).size).toBe(1000)
        expect([...ids].sort()).toEqual(ids)
        expect(new Set(ids.map((id) => id.slice(0, 10))).size).toBe(1)
    })

    it('still sorts after the last id when the clock goes back', () => {
        vi.useFakeTimers()
        vi.setSystemTime(1_800_000_000_000)
        const first = newId()
        vi.setSystemTime(1_700_000_000_000)
        const second = newId()
        expect(second > first).toBe(true)
        expect(second).toMatch(ULID)
    })
})

describe('testId', () => {
    it('gives the same text as the Rust helper', () => {
        expect(testId('n1')).toBe('06E31000000000000000000000')
        expect(testId('alice')).toBe('0616C696365000000000000000')
        expect(() => testId('abcdefghijklm')).toThrow()
    })
})
