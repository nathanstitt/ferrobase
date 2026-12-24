// A read of the audit log takes only the operations of the audit log.
import { db } from 'ferrobase:server'

export const page = db.auditLog({ ops: ['read'] }) // error here
