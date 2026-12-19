// A call has no `params`: that belongs to a route.
import { rpc } from 'ferrobase:server'

rpc.define('notes.show', (_args: null, ctx) => ctx.params, { scope: 'read' }) // error here
