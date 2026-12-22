import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'zone',
    version: '1.0.0',
    description: 'The package of the tests of local time in server JS (tests/utc_zone.rs)',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    seed: 'seed.ts',
})
