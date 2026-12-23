import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'seats',
    version: '1.0.0',
    description: 'The package of the seat rule tests: a cap of seats from its setting',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    seed: 'seed.ts',
    config: { cap: { type: 'int', default: 3, description: 'The most users that are not guests' } },
})
