// The server code of the stack trace tests (docs/specs/2026-12-06-js-runtime-3-design.md, section 12.3). A throw three
// calls deep: the hook and the job call `first` (lib/a.ts, line 3 calls `second`), `second` calls `fail` (lib/b.ts,
// line 8), and `fail` throws on line 4 of lib/b.ts. The types, the one-line function and the blank lines make each
// TypeScript line differ from its line in the bundle. The tests read the line numbers of this file: change them with the tests.
import { hooks, jobs } from 'ferrobase:server'
import { first } from './lib/a'

type Note = { title: string }

hooks.before('notes/notes', 'create', ({ record }: { record: Note }): void => {
    first(record.title)
})

jobs.define('fails-deep', async (): Promise<void> => {
    first('a job')
})

// A throw after non-ASCII text on its line (lib/wide.ts). The import is here so that the lines above stay as they are.
import { narrow, wide } from './lib/wide'

jobs.define('fails-wide', async (): Promise<void> => {
    wide()
})

jobs.define('fails-narrow', async (): Promise<void> => {
    narrow()
})
