// A code that `mail.send` never gives.
import type { MailErrorCode } from 'ferrobase:server'

export const c: MailErrorCode = 'mail_lost' // error here
