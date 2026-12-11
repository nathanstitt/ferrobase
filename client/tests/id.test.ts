import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { testId as e2eTestId } from '../../e2e/test-id.ts'
import { USERS } from '../../example/lib/users.ts'
import { createIdMaker, encodeUlid, MAX_ULID_TIME, newId } from '../src/id'
import { testId } from './helpers'

const ULID = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/

/** A clock that the test sets, and a random source that gives the bytes the test puts in its queue (then zeros). */
function fixed(start: number) {
    const clock = { time: start }
    const queue: Uint8Array[] = []
    let draws = 0
    const make = createIdMaker(
        () => clock.time,
        (bytes) => {
            draws += 1
            bytes.set(queue.shift() ?? new Uint8Array(bytes.length))
        }
    )
    return { clock, queue, make, draws: () => draws }
}

/** Ten random bytes: zeros, then the given bytes at the end. */
function bytes(...tail: number[]): Uint8Array {
    const out = new Uint8Array(10)
    out.set(tail, 10 - tail.length)
    return out
}

describe('newId', () => {
    it('gives a ULID', () => {
        expect(newId()).toMatch(ULID)
    })

    it('encodes the time of the ULID spec example', () => {
        // The spec's example: time 1469918176385 gives the prefix 01ARYZ6S41.
        expect(encodeUlid(1469918176385, new Uint8Array(10)).slice(0, 10)).toBe('01ARYZ6S41')
        expect(encodeUlid(1469918176385, new Uint8Array(10)).slice(10)).toBe('0000000000000000')
        expect(encodeUlid(0, new Uint8Array(10).fill(255))).toBe('0000000000ZZZZZZZZZZZZZZZZ')
        expect(encodeUlid(MAX_ULID_TIME, new Uint8Array(10))).toBe('7ZZZZZZZZZ0000000000000000')
    })

    it('encodeUlid refuses a time outside 0 to 2^48 - 1', () => {
        for (const time of [-1, MAX_ULID_TIME + 1, 1.5, Number.NaN]) {
            expect(() => encodeUlid(time, new Uint8Array(10)), String(time)).toThrow(RangeError)
        }
    })

    it('a new millisecond takes new random bytes', () => {
        const { clock, queue, make, draws } = fixed(1_000)
        queue.push(bytes(1), bytes(7))
        expect(make()).toBe(encodeUlid(1_000, bytes(1)))
        clock.time = 1_001
        expect(make()).toBe(encodeUlid(1_001, bytes(7)))
        expect(draws()).toBe(2)
    })

    it('gives ids that sort in the order of creation inside one millisecond', () => {
        const { make, draws } = fixed(1_000)
        const ids = Array.from({ length: 1000 }, () => make())
        expect(new Set(ids).size).toBe(1000)
        expect([...ids].sort()).toEqual(ids)
        expect(new Set(ids.map((id) => id.slice(0, 10))).size).toBe(1)
        expect(draws()).toBe(1)
    })

    it('still sorts after the last id when the clock goes back, in the same millisecond as the last id', () => {
        const { clock, queue, make } = fixed(2_000)
        queue.push(bytes(5))
        const first = make()
        clock.time = 1_000
        const second = make()
        expect(second).toBe(encodeUlid(2_000, bytes(6)))
        expect(second > first).toBe(true)
    })

    it('carries across bytes: a last byte of 255 becomes 0 and raises the byte before it', () => {
        const { queue, make } = fixed(1_000)
        queue.push(bytes(3, 255, 255))
        const first = make()
        const second = make()
        expect(second).toBe(encodeUlid(1_000, bytes(4, 0, 0)))
        expect(second > first).toBe(true)
    })

    it('when every random byte is 255, the next id takes the next millisecond and sorts after the last one', () => {
        const { queue, make, draws } = fixed(1_000)
        queue.push(new Uint8Array(10).fill(255), bytes(9))
        const first = make()
        const second = make()
        expect(second).toBe(encodeUlid(1_001, bytes(9)))
        expect(second > first).toBe(true)
        expect(draws()).toBe(2)
    })

    it('throws when the time would pass 2^48 - 1 (the year 10889)', () => {
        const atEnd = fixed(MAX_ULID_TIME)
        atEnd.queue.push(new Uint8Array(10).fill(255))
        expect(atEnd.make()).toBe('7ZZZZZZZZZZZZZZZZZZZZZZZZZ')
        expect(() => atEnd.make()).toThrow(/2\^48/)
        const past = fixed(MAX_ULID_TIME + 1)
        expect(() => past.make()).toThrow(/2\^48/)
    })
})

describe('testId', () => {
    it('gives the same text as the Rust helper, and refuses an empty or a long name', () => {
        expect(testId('n1')).toBe('06E31000000000000000000000')
        expect(testId('alice')).toBe('0616C696365000000000000000')
        expect(() => testId('abcdefghijklm')).toThrow()
        expect(() => testId('')).toThrow()
    })

    it('the copy of the browser tests gives the same text and refuses the same names', () => {
        for (const name of ['n1', 'alice', 'é', 'abcdefghijkl']) {
            expect(e2eTestId(name)).toBe(testId(name))
        }
        expect(() => e2eTestId('')).toThrow()
        expect(() => e2eTestId('abcdefghijklm')).toThrow()
    })

    it('the fixed users of the example and of e2e/start-server.sh are the test ids of alice, bob and carol', () => {
        const expected = [testId('alice'), testId('bob'), testId('carol')]
        expect(USERS.map((user) => user.id)).toEqual(expected)
        expect(USERS.map((user) => user.name.toLowerCase())).toEqual(['alice', 'bob', 'carol'])
        // The script makes each user of the example with `ferrobase auth create-user`, with the same id, email, role,
        // name and password, and starts `serve` with no dev user.
        const script = readFileSync(join(import.meta.dirname, '../../e2e/start-server.sh'), 'utf8')
        const lines = script.split('\n').filter((text) => text.startsWith('make_user '))
        expect(lines).toEqual(USERS.map((user) => `make_user ${user.id} ${user.email} ${user.role} ${user.name} '${user.password}'`))
        expect(script).toContain('auth create-user')
        expect(script).not.toContain('--dev-user')
    })
})
