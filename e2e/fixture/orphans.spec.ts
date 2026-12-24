import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, mkdirSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'
import { ferrobaseDirs, killRunning, pidsOf, type Recorded, record, untilGone } from '../../playwright/tests/processes.ts'

/**
 * The bound of the wait for the end of the two orphaned servers: below the 30 s test timeout, so that a hang fails with
 * the message of `untilGone`, which names the pids. The inner run before it takes about 8 s; a server that is right ends
 * well within one second of the SIGKILL of its worker.
 */
const GONE_BOUND_MS = 15_000

// No orphans (Task 7 of plan test-e2e): a worker of `@ferrobase/playwright` that dies by SIGKILL (no teardown runs)
// leaves no test server. Each server sees the end of its stdin, whose write end only the worker held (not its browser:
// libuv opens the pipe with close-on-exec), stops, and removes its data directory. The spec runs an inner Playwright
// run (orphan-probe/) with a TMPDIR of its own; the probe records the pids of its two servers and kills its worker. The
// checks read those pids, not a list of all processes. The plain `test` of Playwright: this spec needs no worker server.
test('a worker killed with SIGKILL leaves no test server and no data directory', async ({}, testInfo) => {
    const tmp = testInfo.outputPath('tmp')
    const dir = testInfo.outputPath('probe')
    mkdirSync(tmp, { recursive: true, mode: 0o700 })
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    let servers: Recorded[] = []
    try {
        const cli = createRequire(import.meta.url).resolve('@playwright/test/cli')
        const config = join(import.meta.dirname, 'orphan-probe/playwright.config.ts')
        const runner = spawn(process.execPath, [cli, 'test', '-c', config], {
            // FLASHWRIGHT_SESSION=0: outside CI, Flashwright keeps a warm session (a detached process with workers and
            // browsers) for minutes after a run; the inner run of a test must leave nothing behind. Stock Playwright
            // does not read it.
            env: { ...process.env, TMPDIR: tmp, FERROBASE_ORPHAN_DIR: dir, FLASHWRIGHT_SESSION: '0' },
            stdio: ['ignore', 'pipe', 'pipe'],
        })
        let output = ''
        const keep = (chunk: string) => {
            output = (output + chunk).slice(-16_384)
        }
        runner.stdout.setEncoding('utf8').on('data', keep)
        runner.stderr.setEncoding('utf8').on('data', keep)
        await once(runner, 'exit')
        const file = join(dir, 'pids.json')
        expect(existsSync(file), `the probe recorded its pids: ${output}`).toBe(true)
        expect(output, 'the worker died').toContain('worker process exited unexpectedly (code=null, signal=SIGKILL)')
        servers = pidsOf(file).map(record)
        expect(servers).toHaveLength(2)
        await untilGone(servers, GONE_BOUND_MS)
        expect(ferrobaseDirs(tmp), 'each server removed its data directory').toEqual([])
    } finally {
        // A failure must not leave a server of the probe running after the test.
        killRunning(servers)
        rmSync(tmp, { recursive: true, force: true })
    }
})
