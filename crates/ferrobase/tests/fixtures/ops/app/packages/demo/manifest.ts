import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'The package of the app of the operation tests',
    peerVersions: { ferrobase: '*' },
    seed: 'seed.ts',
    server: 'server/index.ts',
})
