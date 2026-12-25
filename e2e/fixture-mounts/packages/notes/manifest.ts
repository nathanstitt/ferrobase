// `routes/` mounts below `app/a/(app)/` (the session layouts), `public-routes/` below `app/p/` (no session).
export default {
    name: 'notes',
    version: '1.0.0',
    description: 'Test package notes',
    peerVersions: { ferrobase: '*' },
    client: { routes: 'routes', publicRoutes: 'public-routes' },
}
