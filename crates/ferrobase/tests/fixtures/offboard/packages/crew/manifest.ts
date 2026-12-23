import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'crew',
    version: '1.0.0',
    description: 'The package of the user delete tests: a reassign field and an offboard hook',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
