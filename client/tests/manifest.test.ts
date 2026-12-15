// `defineManifest` gives the types of a manifest and returns its argument. The refusals of the types are in
// `fixtures/manifest/typo.ts`, which `tsc --noEmit` checks.
import { describe, expect, it } from 'vitest'
import { defineManifest } from '../src/manifest.ts'
import { noPeers, typo } from './fixtures/manifest/typo.ts'

describe('defineManifest', () => {
    it('returns the object that it was given', () => {
        const manifest = { name: 'crm', version: '1.0.0', description: 'A CRM.', peerVersions: { ferrobase: '>=0.1' } }
        expect(defineManifest(manifest)).toBe(manifest)
    })

    it('gives the same object for the fixtures with a type error', () => {
        expect(typo.name).toBe('x')
        expect(noPeers.name).toBe('x')
    })
})
