import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'notes',
    version: '1.0.0',
    description: 'The package of the app of the tests of JS listeners',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { listen: ['hello', 'second'] },
})
