import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'notes',
    version: '1.0.0',
    description: 'Notes, tags and authors of the example app',
    peerVersions: { ferrobase: '>=0.0.1 <1' },
    server: 'server/index.ts',
})
