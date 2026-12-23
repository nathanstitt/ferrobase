import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'starter',
    version: '1.0.0',
    description: 'A package whose route starts a demo session',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { sessions: { start: ['guest'], demo: true } },
})
