import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { ferrobaseDirs, writePids } from '../../../playwright/tests/processes.ts'
import { expect, test } from '../fixture'

// The probe of orphans.spec.ts (it runs only in the inner run of that spec): the worker has its worker server, one more
// server of `servers.start()` and a browser page. The test records the pids of the two servers in
// `FERROBASE_ORPHAN_DIR/pids.json` and then kills its own worker with SIGKILL, so no fixture teardown runs. Before that
// it checks that the servers made their data directories in the TMPDIR of the outer test, so that the check for no
// directory after the kill cannot pass only because they were made somewhere else.
test('a worker records the pids of its servers and is killed', async ({ server, servers, page }) => {
    const dir = process.env.FERROBASE_ORPHAN_DIR
    if (dir === undefined) throw new Error('FERROBASE_ORPHAN_DIR is not set')
    const other = await servers.start()
    const opened = await page.goto('/')
    expect(opened?.ok()).toBe(true)
    expect(ferrobaseDirs(tmpdir()), `the servers made their data directories in ${tmpdir()}`).not.toEqual([])
    writePids(join(dir, 'pids.json'), [server.pid, other.pid])
    process.kill(process.pid, 'SIGKILL')
})
