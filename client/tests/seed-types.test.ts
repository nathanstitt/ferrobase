// The types of a seed (plan 4d): `defineSeed` gives the function back and the context has the names of ruling 13.
import { describe, expect, expectTypeOf, it } from 'vitest'
import { defineSeed, type Seed, type SeedContext } from '../src/seed.ts'

describe('defineSeed', () => {
    it('returns the function it is given', () => {
        const run: Seed = async () => {}
        expect(defineSeed(run)).toBe(run)
    })

    it('types the context of a seed', () => {
        expectTypeOf<SeedContext['env']>().toEqualTypeOf<string>()
        expectTypeOf<SeedContext['id']>().toEqualTypeOf<(key: string) => string>()
        expectTypeOf<SeedContext['newId']>().toEqualTypeOf<() => string>()
    })
})
