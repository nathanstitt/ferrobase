// The ruling after Task 20: no server and no CLI of a test uses the real home. Each spec that starts the binary gives it
// this environment: `HOME` and `XDG_RUNTIME_DIR` are a directory of this process in /tmp (a short path, so that the
// control socket of a long data path fits below it), which goes when the process ends. start-server.sh makes its own.

import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'

let home: string | undefined

/** `HOME` and `XDG_RUNTIME_DIR` of a server or a CLI that a spec starts. */
export function testHome(): { HOME: string; XDG_RUNTIME_DIR: string } {
    if (home === undefined) {
        const made = mkdtempSync('/tmp/fbhome')
        mkdirSync(join(made, 'run'), { mode: 0o700 })
        process.once('exit', () => rmSync(made, { recursive: true, force: true }))
        home = made
    }
    return { HOME: home, XDG_RUNTIME_DIR: join(home, 'run') }
}
