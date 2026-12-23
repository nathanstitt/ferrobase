import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'sessadmin',
    version: '1.0.0',
    description: 'An operator package that asks for sessions with a manager role',
    peerVersions: { ferrobase: '*' },
    capabilities: { sessions: { start: ['admin'] } },
})
