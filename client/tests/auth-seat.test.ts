// The seat codes of `@ferrobase/client/auth` (gap G62): `SEAT_CODES` and `isSeatRefused`. No server: the test app has
// no seat rule, and the end-to-end tests of the seat rule are in `crates/ferrobase/tests/seat_rule.rs`.

import { describe, expect, expectTypeOf, it } from 'vitest'
import { isSeatRefused, SEAT_CODES } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'

describe('seat codes', () => {
    it('SEAT_CODES holds the two codes of the seat rule', () => {
        expect([...SEAT_CODES].sort()).toEqual(['seat_check_failed', 'seat_refused'])
    })

    it('isSeatRefused is true only for a FerrobaseError with the code seat_refused', () => {
        expect(isSeatRefused(new FerrobaseError('seat_refused', 'no free seat'))).toBe(true)
        expect(isSeatRefused(new FerrobaseError('seat_check_failed', 'the seat rule of the app could not be checked'))).toBe(false)
        expect(isSeatRefused(new FerrobaseError('forbidden', 'no'))).toBe(false)
        expect(isSeatRefused(Object.assign(new Error('no free seat'), { code: 'seat_refused' }))).toBe(false)
        expect(isSeatRefused({ code: 'seat_refused' })).toBe(false)
        expect(isSeatRefused(null)).toBe(false)
        expect(isSeatRefused(undefined)).toBe(false)
    })

    // A type check (tsc): the guard narrows only to the code `seat_refused`, so a FerrobaseError keeps its type in the
    // else branch, where an admin screen handles the other codes.
    it('isSeatRefused keeps the type of a FerrobaseError in the else branch', () => {
        const error = new FerrobaseError('seat_check_failed', 'the seat rule of the app could not be checked')
        if (isSeatRefused(error)) {
            expectTypeOf(error.code).toEqualTypeOf<'seat_refused'>()
        } else {
            expectTypeOf(error).toEqualTypeOf<FerrobaseError>()
            expect(error.code).toBe('seat_check_failed')
        }
    })
})
