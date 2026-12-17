import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'more',
    version: '1.0.0',
    description: 'A package that a test adds to the app of a running or stopped server',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
