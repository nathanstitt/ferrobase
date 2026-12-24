import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'heap',
    version: '1.0.0',
    description: 'An operator package that asks 512 MiB for the calls of its routes',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    routeMemoryMb: 512,
})
