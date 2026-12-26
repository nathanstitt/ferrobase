import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'extra',
    version: '1.0.0',
    description: 'An operator package whose install makes a running server load a new pool',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
