import { defineManifest } from '@ferrobase/client/manifest'

// The package of tests/auth-package-session.test.ts: its routes start sessions of the kind `package` (the capability
// `sessions`), and its seed makes a demo user.
export default defineManifest({
    name: 'visit',
    version: '1.0.0',
    description: 'A package that starts sessions, for the test of adoptSession',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    seed: 'seed.ts',
    capabilities: { sessions: { start: ['member', 'guest'], create: 'guest', demo: true } },
})
