import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, mkdirSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'
import { alive, ferrobaseDirs, pidsOf, untilGone } from '../../playwright/tests/processes.ts'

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
    try {
        const cli = createRequire(import.meta.url).resolve('@playwright/test/cli')
        const config = join(import.meta.dirname, 'orphan-probe/playwright.config.ts')
        const runner = spawn(process.execPath, [cli, 'test', '-c', config], {
            env: { ...process.env, TMPDIR: tmp, FERROBASE_ORPHAN_DIR: dir },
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
        const pids = pidsOf(file)
        expect(pids).toHaveLength(2)
        await untilGone(pids)
        expect(pids.filter(alive)).toEqual([])
        expect(ferrobaseDirs(tmp), 'each server removed its data directory').toEqual([])
    } finally {
        rmSync(tmp, { recursive: true, force: true })
    }
})
