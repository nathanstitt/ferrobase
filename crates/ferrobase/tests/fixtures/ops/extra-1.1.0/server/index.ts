// A route of the operator package: it answers only while the package is installed.
import { routes } from 'ferrobase:server'

routes.get('/hello', async () => new Response('extra 1.1.0'), { public: true })
