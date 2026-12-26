import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'The package of the app of the thumbnail tests of a running server',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
