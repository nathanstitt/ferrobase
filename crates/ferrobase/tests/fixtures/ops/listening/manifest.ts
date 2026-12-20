import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'listening',
    version: '1.0.0',
    description: 'An operator package of the operation tests that asks for the listen capability and defines no listener',
    peerVersions: { ferrobase: '*' },
    capabilities: { listen: ['hi'] },
})
