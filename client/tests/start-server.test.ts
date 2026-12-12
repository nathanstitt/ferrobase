// Review 21, item 3: e2e/start-server.sh removes each directory that it made (the data, the empty PATH directory, the
// prebuilt web directory and the test home) when it stops at a SIGTERM, as Playwright stops it (`gracefulShutdown` of
// e2e/playwright.config.ts). The script runs in a copy of its tree with a stub binary, so no server is built: the stub
// writes its HOME to a FIFO when `serve` starts, and the test waits on that read and on the exit of the script.

import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { chmodSync, constants, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { open, readFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { expect, it } from 'vitest'

// The stub of target/release/ferrobase. PATH is empty in the script's children, so it uses only shell built-ins and
// absolute paths.
const STUB = `#!/bin/sh
ROOT="\${0%/target/release/ferrobase}"
case "$1" in
    auth) exit 0 ;;
    build) /bin/mkdir -p "$5"; exit 0 ;;
    serve)
        DATA=; WEB=
        while [ "$#" -gt 0 ]; do
            case "$1" in
                --data) DATA="$2" ;;
                --prebuilt) WEB="$2" ;;
            esac
            shift
        done
        printf '%s\\n%s\\n%s\\n%s' "$HOME" "$PATH" "$DATA" "\${WEB%/web}" > "$ROOT/ready"
        exec /bin/sleep 1000 ;;
esac
exit 1
`

it('start-server.sh removes each of its directories at a SIGTERM', async () => {
    const root = mkdtempSync(join(tmpdir(), 'fbstart-'))
    let script: ChildProcess | undefined
    try {
        mkdirSync(join(root, 'e2e'))
        mkdirSync(join(root, 'example'))
        mkdirSync(join(root, 'target/release'), { recursive: true })
        copyFileSync(join(import.meta.dirname, '../../e2e/start-server.sh'), join(root, 'e2e/start-server.sh'))
        writeFileSync(join(root, 'target/release/ferrobase'), STUB)
        chmodSync(join(root, 'target/release/ferrobase'), 0o755)
        execFileSync('mkfifo', [join(root, 'ready')])
        script = spawn('/bin/sh', [join(root, 'e2e/start-server.sh')], {
            env: { ...process.env, FERROBASE_E2E_PREBUILT: '1' },
            detached: true,
            stdio: 'ignore',
        })
        const pid = script.pid
        // Review 22, item 6: never `process.kill(-0)`, which signals the group of the test run itself.
        if (pid === undefined) throw new Error('the script did not start')
        const running = script
        const exited = new Promise((resolve) => running.on('exit', resolve))
        // The read ends when `serve` of the stub has written the directories (the home, the PATH directory, the data
        // and the parent of the prebuilt web directory): each exists now. The read is async (the event loop stays
        // free); when the script exits first, the test opens the FIFO for a write with no data, so the read ends with
        // an empty text and the test fails, never hangs (review 22, item 6).
        const fifo = join(root, 'ready')
        let read = false
        const text = readFile(fifo, 'utf8').finally(() => {
            read = true
        })
        void exited.then(async () => {
            if (read) return
            const handle = await open(fifo, constants.O_WRONLY | constants.O_NONBLOCK).catch(() => null)
            await handle?.close()
        })
        const dirs = (await text).split('\n')
        expect(dirs.length).toBe(4)
        expect(dirs[0]).toMatch(/^\/tmp\/fbhome/)
        for (const dir of dirs) {
            expect(dir).not.toBe('')
            expect(existsSync(dir)).toBe(true)
        }
        // As Playwright: the signal goes to the process group of the script.
        process.kill(-pid, 'SIGTERM')
        await exited
        expect(dirs.filter((dir) => existsSync(dir))).toEqual([])
    } finally {
        // The stub never outlives the test (review 22, item 6): a script that still runs is stopped with its group.
        const pid = script?.pid
        if (script !== undefined && pid !== undefined && script.exitCode === null && script.signalCode === null) {
            process.kill(-pid, 'SIGKILL')
        }
        rmSync(root, { recursive: true, force: true })
    }
})

it('the Playwright config stops the server with SIGTERM', () => {
    const config = readFileSync(join(import.meta.dirname, '../../e2e/playwright.config.ts'), 'utf8')
    expect(config).toMatch(/gracefulShutdown: \{ signal: 'SIGTERM'/)
})
