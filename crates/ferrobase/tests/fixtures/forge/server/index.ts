// The server code of the text log tests (review 5 of 3a, item 1): a hook and a job throw a message with a line feed
// and a forged line, which the text log must keep inside one field of one line.
import { hooks, jobs } from 'ferrobase:server'

const FORGED = '\n2026-12-11T00:00:00Z ERROR FORGED request_id="evil"'

hooks.before('notes/notes', 'create', (): void => {
    throw new Error(`boom${FORGED}`)
})

jobs.define(
    'fails',
    async (): Promise<void> => {
        throw new Error(`jobfail${FORGED}`)
    },
    { attempts: 1 },
)
