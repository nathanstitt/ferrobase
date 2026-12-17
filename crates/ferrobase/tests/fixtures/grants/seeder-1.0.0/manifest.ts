import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'seeder',
    version: '1.0.0',
    description: 'An operator package whose seed runs raw sql',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    seed: 'seed.ts',
    capabilities: { sql: true },
})
