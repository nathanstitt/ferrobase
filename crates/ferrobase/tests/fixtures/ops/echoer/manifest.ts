import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'echoer',
    version: '1.0.0',
    description: 'An operator package that provides to the registry fbtest.echo',
    peerVersions: { ferrobase: '*', fbtest: '*' },
    server: 'server/index.ts',
})
