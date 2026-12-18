import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'The local package of the app of the npm base-set tests',
    peerVersions: { ferrobase: '*' },
})
