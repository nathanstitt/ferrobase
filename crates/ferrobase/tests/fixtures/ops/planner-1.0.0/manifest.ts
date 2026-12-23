import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'planner',
    version: '1.0.0',
    description: 'An operator package with the optional peer calendar',
    peerVersions: { ferrobase: '*', calendar: '^1' },
    optionalPeers: ['calendar'],
    peerSources: { calendar: '@ops/calendar' },
    server: 'server/index.ts',
})
