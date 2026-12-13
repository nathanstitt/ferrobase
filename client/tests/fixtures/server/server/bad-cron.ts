// A schedule whose spec is not a text.
import { cron } from 'ferrobase:server'

cron.schedule('nightly', 3, 'import-step') // error here
