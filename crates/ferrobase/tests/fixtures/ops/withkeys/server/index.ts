// The setting and the secret of a package that an operation installs on a running server.
import { config, routes, secrets } from 'ferrobase:server'

routes.get('/read', async () => Response.json({ color: config.get('color'), apiKey: await secrets.get('apiKey') }), { public: true })
