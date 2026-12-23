import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'starter',
    version: '1.1.0',
    description: 'A package whose route starts a demo session: the same sessions as 1.0.0',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { sessions: { start: ['guest'], demo: true } },
})
