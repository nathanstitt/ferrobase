import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'A package whose seed writes dates of the seed clock, for the test of at and dayAt',
    peerVersions: { ferrobase: '*' },
    seed: 'seed.ts',
})
