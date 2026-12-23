// The seed computes the local-time values (as the server code does, see `server/index.ts`) and puts them in one row;
// the `before` hook adds its own values to the same row when it is created.
import { defineSeed } from '@ferrobase/client/seed'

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

export default defineSeed(async (ctx) => {
    await ctx.put('zone/dates', { id: ctx.id('d1'), seed: JSON.stringify(localValues()) })
})
