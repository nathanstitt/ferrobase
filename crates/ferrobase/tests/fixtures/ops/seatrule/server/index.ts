// A seat rule that a live install adds: one seat, for a user that is not a guest.
import { hooks, reject } from 'ferrobase:server'

hooks.beforeSeat((ctx) => {
    if (ctx.user.role === 'guest') return
    if (ctx.seats.live - (ctx.seats.byRole.guest ?? 0) >= 1) throw reject('seat_cap', 'one seat after the install')
})
