// A route that only the pool after the install has.
import { routes } from 'ferrobase:server'

routes.get('/hello', async () => new Response('extra'), { public: true })
