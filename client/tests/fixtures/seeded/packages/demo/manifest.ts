import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'A package with a seed, for the test of signInAs',
    peerVersions: { ferrobase: '*' },
    seed: 'seed.ts',
})
