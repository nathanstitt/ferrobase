// A route of the added package: it answers only while the package is installed.
import { routes } from 'ferrobase:server'

routes.get('/hello', async () => new Response('more 1.0.0'), { public: true })
