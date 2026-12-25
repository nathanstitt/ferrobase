import { defineSeed } from '@ferrobase/client/seed'

// A demo user of `visit` with no password: it signs in only through the route `/demo` of the package.
export default defineSeed(async (ctx) => {
    await ctx.users.create({ email: 'visitor@example.test', role: 'guest', name: 'Visitor', demo: true })
})
