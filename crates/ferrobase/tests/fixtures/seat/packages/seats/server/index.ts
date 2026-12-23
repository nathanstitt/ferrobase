// The server code of the seat rule tests. A user that is not a guest takes a seat; a write that gives one more seat than
// the setting `cap` is refused, with a message that names the kind of the write. The route changes a role with the
// full-authority `db` of server code.
import { config, hooks, reject, routes } from 'ferrobase:server'

hooks.beforeSeat((ctx) => {
    if (ctx.user.role === 'guest') return
    const taken = ctx.seats.live - (ctx.seats.byRole.guest ?? 0)
    if (taken >= config.get('cap')) throw reject('seat_cap', `no free seat for ${ctx.kind}`)
})

routes.post(
    '/role',
    async (request, ctx) => {
        const { id, role } = await request.json()
        try {
            await ctx.admin.db.update('users', id, { role })
            return Response.json({ passed: true })
        } catch (error) {
            return Response.json({ code: error.code, message: error.message })
        }
    },
    { public: true }
)
