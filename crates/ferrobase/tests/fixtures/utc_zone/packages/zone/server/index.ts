// The server code of the tests of local time in server JS (`tests/utc_zone.rs`): the `before` hook stores the
// local-time values on the record it creates, and the route answers them. The seed has the same values (`seed.ts`).
import { cron, hooks, jobs, routes } from 'ferrobase:server'

const localValues = () => ({
    midnight: new Date(2027, 8, 26, 0, 0).toISOString(),
    gap: new Date(2027, 2, 14, 2, 30).toISOString(),
    offsetSeptember: new Date(2027, 8, 26, 0, 0).getTimezoneOffset(),
    offsetJanuary: new Date(2027, 0, 15).getTimezoneOffset(),
    hours: new Date(Date.UTC(2027, 8, 26, 12)).getHours(),
    setHours: (() => {
        const date = new Date(2027, 8, 26, 12)
        date.setHours(0)
        return date.toISOString()
    })(),
    parsedLocal: new Date('2027-09-26T00:00:00').toISOString(),
})

hooks.before('zone/dates', 'create', ({ record }) => {
    record.hook = JSON.stringify(localValues())
})

routes.get('/dates', async () => Response.json(localValues()), { public: true })

// A cron schedule is UTC: 02:30 on 14 March is one instant, though Los Angeles skips that hour of local time.
jobs.define('tick', async () => {})
cron.schedule('gap', '30 2 14 3 *', 'tick')
