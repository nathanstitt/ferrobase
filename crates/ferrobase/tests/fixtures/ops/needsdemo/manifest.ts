import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'needsdemo',
    version: '1.0.0',
    description: 'An operator package that needs a version of demo that the app does not have',
    peerVersions: { ferrobase: '*', demo: '^9' },
})
