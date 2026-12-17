import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'extra',
    version: '1.0.0',
    description: 'A package whose seed uses the notes and the user of demo',
    peerVersions: { ferrobase: '*', demo: '*' },
    seed: 'seed.ts',
})
