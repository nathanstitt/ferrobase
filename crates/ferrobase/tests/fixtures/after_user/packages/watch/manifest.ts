import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'watch',
    version: '1.0.0',
    description: 'The package of the tests of the user of an after hook of users',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
