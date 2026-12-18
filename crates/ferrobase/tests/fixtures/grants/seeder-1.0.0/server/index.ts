import { routes } from 'ferrobase:server'

routes.get('/ping', async () => Response.json({ ok: true }), { public: true })
