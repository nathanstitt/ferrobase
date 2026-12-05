import { describe, expect, it } from 'vitest'
import { applyVersionRule } from '../src/version.ts'

const row = (version: number, label: string) => ({ id: 'r', label, _version: version })

describe('applyVersionRule', () => {
    it('with no stored row, the incoming row wins', () => {
        const incoming = row(1, 'new')
        expect(applyVersionRule(undefined, incoming)).toBe(incoming)
    })

    it('a higher incoming _version wins', () => {
        const incoming = row(4, 'new')
        expect(applyVersionRule(row(3, 'old'), incoming)).toBe(incoming)
    })

    it('a lower incoming _version loses: the stored row stays', () => {
        const stored = row(3, 'old')
        expect(applyVersionRule(stored, row(2, 'new'))).toBe(stored)
    })

    it('equal versions take the incoming row', () => {
        const incoming = row(3, 'new')
        expect(applyVersionRule(row(3, 'old'), incoming)).toBe(incoming)
    })
})
