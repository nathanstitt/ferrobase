import { routes } from 'ferrobase:server'

routes.get('/ok', async () => Response.json({ ok: true }), { public: true })
