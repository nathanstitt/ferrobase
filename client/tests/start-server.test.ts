// Review 21, item 3: e2e/start-server.sh removes each directory that it made (the data, the empty PATH directory, the
// prebuilt web directory and the test home) when it stops at a SIGTERM, as Playwright stops it (`gracefulShutdown` of
// e2e/playwright.config.ts). The script runs in a copy of its tree with a stub binary, so no server is built: the stub
// writes its HOME to a FIFO when `serve` starts, and the test waits on that read and on the exit of the script.

import { execFileSync, spawn } from 'node:child_process'
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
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
    try {
        mkdirSync(join(root, 'e2e'))
        mkdirSync(join(root, 'example'))
        mkdirSync(join(root, 'target/release'), { recursive: true })
        copyFileSync(join(import.meta.dirname, '../../e2e/start-server.sh'), join(root, 'e2e/start-server.sh'))
        writeFileSync(join(root, 'target/release/ferrobase'), STUB)
        chmodSync(join(root, 'target/release/ferrobase'), 0o755)
        execFileSync('mkfifo', [join(root, 'ready')])
        const script = spawn('/bin/sh', [join(root, 'e2e/start-server.sh')], {
            env: { ...process.env, FERROBASE_E2E_PREBUILT: '1' },
            detached: true,
            stdio: 'ignore',
        })
        const exited = new Promise((resolve) => script.on('exit', resolve))
        // The read ends when `serve` of the stub has written the directories (the home, the PATH directory, the data
        // and the parent of the prebuilt web directory): each exists now.
        const dirs = readFileSync(join(root, 'ready'), 'utf8').split('\n')
        expect(dirs.length).toBe(4)
        expect(dirs[0]).toMatch(/^\/tmp\/fbhome/)
        for (const dir of dirs) {
            expect(dir).not.toBe('')
            expect(existsSync(dir)).toBe(true)
        }
        // As Playwright: the signal goes to the process group of the script.
        process.kill(-(script.pid ?? 0), 'SIGTERM')
        await exited
        expect(dirs.filter((dir) => existsSync(dir))).toEqual([])
    } finally {
        rmSync(root, { recursive: true, force: true })
    }
})

it('the Playwright config stops the server with SIGTERM', () => {
    const config = readFileSync(join(import.meta.dirname, '../../e2e/playwright.config.ts'), 'utf8')
    expect(config).toMatch(/gracefulShutdown: \{ signal: 'SIGTERM'/)
})
