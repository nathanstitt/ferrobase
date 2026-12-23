// The new owner of an offboard hook is null in Keep mode.
import { hooks } from 'ferrobase:server'

hooks.offboard((ctx) => ({ moved: ctx.to.id.length })) // error here
