// A route that answers the count of the optional peer `calendar`, or -1 while it is not installed.
import { routes } from 'ferrobase:server'
import cal from '@ops/calendar/api?optional'

routes.get('/count', async () => Response.json(cal ? cal.count() : -1), { public: true })
