import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'applater',
    version: '1.0.0',
    description: 'A package of the app with no peer, which a later test removes',
    peerVersions: { ferrobase: '*' },
})
