import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'The package of the seed run tests',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    seed: 'seed.ts',
})
