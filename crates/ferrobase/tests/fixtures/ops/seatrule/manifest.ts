import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'seatrule',
    version: '1.0.0',
    description: 'An operator package with a seat rule: at most one user that is not a guest',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
