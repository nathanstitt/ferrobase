import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'sessioner',
    version: '1.0.0',
    description: 'An operator package that asks for sessions',
    peerVersions: { ferrobase: '*' },
    capabilities: { sessions: { start: ['member', 'guest'], create: 'guest', demo: true } },
})
