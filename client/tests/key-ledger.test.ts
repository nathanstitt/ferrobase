import { describe, expect, it } from 'vitest'
import { type KeyChange, KeyLedger } from '../src/key-ledger.ts'

const sorted = (change: KeyChange): KeyChange => ({ add: [...change.add].sort(), remove: [...change.remove].sort() })

/** Flushes the ledger and records the added values as sent with the number `n`. */
function flushAndSend(ledger: KeyLedger, n: number): KeyChange {
    const change = ledger.flush()
    if (change.add.length > 0) {
        ledger.sent(change.add, n)
    }
    return change
}

describe('KeyLedger', () => {
    it('a value whose count goes from 0 to 1 is added at the next flush, and once only', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.need('a')
        expect(ledger.flush()).toEqual({ add: ['a'], remove: [] })
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
    })

    it('a value whose count goes to 0 is removed at the next flush', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.release('a')
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
        ledger.release('a')
        expect(ledger.flush()).toEqual({ add: [], remove: ['a'] })
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
    })

    it('a value added and removed between two flushes gives no frame', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.release('a')
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
    })

    it('a live value removed and added again between two flushes gives no frame and stays live', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        expect(ledger.answered(['a'], 1)).toEqual(['a'])
        ledger.release('a')
        ledger.need('a')
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
        expect(ledger.isLive('a')).toBe(true)
    })

    it('release of a value with count 0 is an error', () => {
        const ledger = new KeyLedger()
        expect(() => ledger.release('a')).toThrow()
        ledger.need('a')
        ledger.release('a')
        expect(() => ledger.release('a')).toThrow()
    })

    it('the empty text, null and a value that is not text are errors', () => {
        const ledger = new KeyLedger()
        expect(() => ledger.need('')).toThrow()
        expect(() => ledger.need(null as unknown as string)).toThrow()
        expect(() => ledger.need(7 as unknown as string)).toThrow()
        expect(() => ledger.release('')).toThrow()
        expect(() => ledger.isLive('')).toThrow()
        expect(() => ledger.sent([''], 1)).toThrow()
        expect(() => ledger.answered([''], 1)).toThrow()
        expect(() => ledger.prefetched('', 1)).toThrow()
        expect(() => ledger.takePrefetched('')).toThrow()
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
    })

    it('an answer makes its values live; a value is not live before its answer', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.need('b')
        flushAndSend(ledger, 1)
        expect(ledger.isLive('a')).toBe(false)
        expect(ledger.answered(['a', 'b'], 1)).toEqual(['a', 'b'])
        expect(ledger.isLive('a')).toBe(true)
        expect(ledger.isLive('b')).toBe(true)
        expect(ledger.isLive('c')).toBe(false)
    })

    it('an old answer: a value added, removed and added again applies only the answer of the last add', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.release('a')
        expect(flushAndSend(ledger, 2)).toEqual({ add: [], remove: ['a'] })
        ledger.need('a')
        expect(flushAndSend(ledger, 3)).toEqual({ add: ['a'], remove: [] })
        expect(ledger.answered(['a'], 1)).toEqual([])
        expect(ledger.isLive('a')).toBe(false)
        expect(ledger.answered(['a'], 3)).toEqual(['a'])
        expect(ledger.isLive('a')).toBe(true)
    })

    it('an answer for a value that was removed after its add is dropped', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.release('a')
        ledger.flush()
        expect(ledger.answered(['a'], 1)).toEqual([])
        expect(ledger.isLive('a')).toBe(false)
    })

    it('an answer applies only to the values of its frame, out of order too', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.need('b')
        flushAndSend(ledger, 2)
        expect(ledger.answered(['a', 'b'], 2)).toEqual(['b'])
        expect(ledger.answered(['a', 'b'], 1)).toEqual(['a'])
        expect(ledger.isLive('a')).toBe(true)
        expect(ledger.isLive('b')).toBe(true)
    })

    it('a removed value is no longer live', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.answered(['a'], 1)
        ledger.release('a')
        ledger.flush()
        expect(ledger.isLive('a')).toBe(false)
    })

    it('sent with a number that does not rise for a value is an error', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 2)
        ledger.release('a')
        ledger.flush()
        ledger.need('a')
        ledger.flush()
        expect(() => ledger.sent(['a'], 2)).toThrow()
    })

    it('prefetched: takePrefetched gives the seq once', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.prefetched('a', 57)
        expect(ledger.takePrefetched('a')).toBe(57)
        expect(ledger.takePrefetched('a')).toBeUndefined()
        expect(ledger.takePrefetched('b')).toBeUndefined()
    })

    it('reset: no value is live or sent, the counts stay, and the next flush adds every needed value', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.need('b')
        flushAndSend(ledger, 1)
        ledger.answered(['a', 'b'], 1)
        ledger.release('b')
        ledger.reset()
        expect(ledger.isLive('a')).toBe(false)
        expect(ledger.flush()).toEqual({ add: ['a'], remove: [] })
        // The answer of the old socket does not apply.
        expect(ledger.answered(['a'], 1)).toEqual([])
        ledger.release('a')
        expect(() => ledger.release('a')).toThrow()
    })

    it('clear: every count goes to 0 and the change removes the values that the server has', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        ledger.need('b')
        flushAndSend(ledger, 1)
        ledger.need('c')
        ledger.prefetched('a', 9)
        expect(sorted(ledger.clear())).toEqual({ add: [], remove: ['a', 'b'] })
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
        expect(ledger.isLive('a')).toBe(false)
        expect(ledger.takePrefetched('a')).toBeUndefined()
        expect(() => ledger.release('c')).toThrow()
    })

    it('journal: a throw undoes every change of the run and throws again', () => {
        const ledger = new KeyLedger()
        ledger.need('a')
        flushAndSend(ledger, 1)
        ledger.answered(['a'], 1)
        ledger.prefetched('a', 4)
        const failure = new Error('step 3 failed')
        expect(() =>
            ledger.journal(() => {
                ledger.need('b')
                ledger.release('a')
                ledger.flush()
                ledger.sent(['b'], 2)
                ledger.answered(['b'], 2)
                ledger.takePrefetched('a')
                ledger.prefetched('b', 5)
                throw failure
            })
        ).toThrow(failure)
        expect(ledger.isLive('a')).toBe(true)
        expect(ledger.isLive('b')).toBe(false)
        expect(ledger.takePrefetched('a')).toBe(4)
        expect(ledger.takePrefetched('b')).toBeUndefined()
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
        ledger.release('a')
        expect(ledger.flush()).toEqual({ add: [], remove: ['a'] })
    })

    it('journal: a run that does not throw keeps its changes and gives its result', () => {
        const ledger = new KeyLedger()
        expect(
            ledger.journal(() => {
                ledger.need('a')
                return 'done'
            })
        ).toBe('done')
        expect(ledger.flush()).toEqual({ add: ['a'], remove: [] })
    })

    it('journal: a nested run joins the outer one, and a throw of the outer run undoes the inner changes too', () => {
        const ledger = new KeyLedger()
        expect(() =>
            ledger.journal(() => {
                ledger.need('a')
                ledger.journal(() => ledger.need('b'))
                throw new Error('outer')
            })
        ).toThrow('outer')
        expect(ledger.flush()).toEqual({ add: [], remove: [] })
    })

    it('journal: a throw of a nested run undoes the changes of the nested run only', () => {
        const ledger = new KeyLedger()
        ledger.journal(() => {
            ledger.need('a')
            try {
                ledger.journal(() => {
                    ledger.need('b')
                    throw new Error('inner')
                })
            } catch {
                // The outer run goes on.
            }
        })
        expect(ledger.flush()).toEqual({ add: ['a'], remove: [] })
    })
})
