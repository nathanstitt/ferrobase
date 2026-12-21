import { defineManifest } from '@ferrobase/client/manifest'

// The package of `tests/shard_isolation.rs` (plan 9-1, Task 10). It has the grants `sql` and `fetch` of the loopback
// names, so that a refusal of a test comes from the rules of the shard and SQLite, not from a missing grant.
export default defineManifest({
    name: 'isolation',
    version: '1.0.0',
    description: 'Raw SQL and fetch of server code in an org of a shard',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1', 'localhost'], sql: true },
})
