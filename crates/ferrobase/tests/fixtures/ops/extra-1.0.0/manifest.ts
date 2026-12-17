import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'extra',
    version: '1.0.0',
    description: 'An operator package of the operation tests',
    peerVersions: { ferrobase: '*', demo: '^1' },
    server: 'server/index.ts',
})
