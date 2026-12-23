import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'waiter',
    version: '1.0.0',
    description: 'An operator package whose route waits on a fetch, then starts a demo session',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1'], sessions: { start: ['guest'], demo: true } },
})
