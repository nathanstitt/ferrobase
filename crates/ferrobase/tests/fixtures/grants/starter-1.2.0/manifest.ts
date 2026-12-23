import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'starter',
    version: '1.2.0',
    description: 'The package of 1.1.0 with no sessions',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
