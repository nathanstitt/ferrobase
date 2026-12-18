import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'plain',
    version: '1.0.0',
    description: 'A package of the app that asks for no capability',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
