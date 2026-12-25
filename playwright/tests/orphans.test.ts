// No orphans (Task 7 of plan test-e2e): a test server never outlives the test process that started it. The server stops
// at the end of its stdin, and the write end of that pipe is only in the process that spawned it (libuv opens it with
// close-on-exec), so the end of that process, a SIGKILL too, closes it. The checks read the pids that the probes
// recorded, never a list of all processes, and the directories of Ferrobase in a TMPDIR of the test alone.
// Run: `node --test tests/orphans.test.ts` in playwright/, after `cargo build --release` (or with FERROBASE_BIN).
import assert from 'node:assert/strict'
import { type ChildProcess, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, rmSync, watch } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { alive, ferrobaseDirs, killRunning, pidsIn, pidsOf, type Recorded, record, untilGone } from './processes.ts'

const repo = resolve(import.meta.dirname, '../..')
const app = join(repo, 'example')
const binary = process.env.FERROBASE_BIN ?? join(repo, 'target/release/ferrobase')

/** The end of the output of a child that the tests keep, for the message of a failure. */
const OUTPUT_TAIL = 16_384

/** A new directory of this test (mkdtemp: mode 0700). */
function privateDir(prefix: string): string {
    return mkdtempSync(join(tmpdir(), prefix))
}

/** The tail of the stdout and stderr of `child`, read as it comes (so that a full pipe never holds the child). */
function outputOf(child: ChildProcess): () => string {
    let output = ''
    const keep = (chunk: string) => {
        output = (output + chunk).slice(-OUTPUT_TAIL)
    }
    child.stdout?.setEncoding('utf8').on('data', keep)
    child.stderr?.setEncoding('utf8').on('data', keep)
    return () => output
}

/** Rejects when `child` exits: the probe ended before it gave what the test waits for. */
async function exitFails(child: ChildProcess, what: string, output: () => string): Promise<never> {
    const [code, signal] = await once(child, 'exit')
    throw new Error(`${what} exited (code ${code}, signal ${signal}) too early: ${output()}`)
}

/**
 * `files` resolves with the files `pids-*.json` of `dir` when there are `count` of them; each new file of `dir` is an
 * event. `close` ends the watch (the test calls it in each case, so that a failure leaves no open watch).
 */
function untilPidFiles(dir: string, count: number): { files: Promise<string[]>; close: () => void } {
    const found = () => readdirSync(dir).filter((name) => /^pids-\d+\.json$/.test(name))
    let close = () => {}
    const files = new Promise<string[]>((resolveFiles) => {
        const check = () => {
            const names = found()
            if (names.length < count) return
            watcher.close()
            resolveFiles(names.map((name) => join(dir, name)))
        }
        const watcher = watch(dir, check)
        close = () => watcher.close()
        check()
    })
    return { files, close }
}

test('a SIGKILL of the process that started the servers leaves no server and no temporary directory', async () => {
    const tmp = privateDir('orphans-kill-')
    // `hold-servers.ts` stands for a Playwright worker: it starts two servers with `startServer`, as the fixtures do.
    const child = spawn(process.execPath, [join(import.meta.dirname, 'hold-servers.ts'), app, binary], {
        env: { ...process.env, TMPDIR: tmp },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    const exited = once(child, 'exit')
    let servers: Recorded[] = []
    try {
        let stderr = ''
        child.stderr?.setEncoding('utf8').on('data', (chunk: string) => {
            stderr = (stderr + chunk).slice(-OUTPUT_TAIL)
        })
        if (child.stdout === null) throw new Error('the child has no stdout')
        const lines = createInterface({ input: child.stdout })
        const line = await Promise.race([
            once(lines, 'line').then(([text]) => String(text)),
            exitFails(child, 'hold-servers.ts', () => stderr),
        ])
        servers = pidsIn(line).map(record)
        assert.equal(servers.length, 2)
        assert.deepEqual(servers.filter(alive), servers, 'the servers run')
        assert.notDeepEqual(ferrobaseDirs(tmp), [], 'the servers made their directories in the TMPDIR of the test')

        child.kill('SIGKILL')
        await exited
        await untilGone(servers)
        assert.deepEqual(ferrobaseDirs(tmp), [], 'each server removed its data and build directories')
    } finally {
        // A failure must not leave the child or its servers running after the test.
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGKILL')
            await exited
        }
        killRunning(servers)
        rmSync(tmp, { recursive: true, force: true })
    }
})

test('a SIGINT to the Playwright runner leaves no server and no temporary directory, the build too', async () => {
    const tmp = privateDir('orphans-sigint-')
    const dir = privateDir('orphans-probe-')
    const cli = createRequire(import.meta.url).resolve('@playwright/test/cli')
    // FLASHWRIGHT_SESSION=0: outside CI, Flashwright keeps a warm session (a detached process with workers and browsers)
    // for minutes after a run; the inner run of a test must leave nothing behind. Stock Playwright does not read it.
    const env: NodeJS.ProcessEnv = { ...process.env, TMPDIR: tmp, FERROBASE_ORPHAN_DIR: dir, FLASHWRIGHT_SESSION: '0' }
    // The global setup of the package builds the app (into the TMPDIR of the test) only when this is not set.
    Reflect.deleteProperty(env, 'FERROBASE_PREBUILT')
    const pidFiles = untilPidFiles(dir, 2)
    const runner = spawn(process.execPath, [cli, 'test', '-c', join(import.meta.dirname, 'runner-probe/playwright.config.ts')], {
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    const output = outputOf(runner)
    const exited = once(runner, 'exit')
    let servers: Recorded[] = []
    try {
        const files = await Promise.race([pidFiles.files, exitFails(runner, 'the Playwright runner', output)])
        servers = files.flatMap(pidsOf).map(record)
        assert.equal(servers.length, 4, 'two servers for each of two workers')
        assert.deepEqual(servers.filter(alive), servers, 'the servers run')
        assert.ok(
            ferrobaseDirs(tmp).some((name) => name.startsWith('ferrobase-e2e-build-')),
            `the global setup built into the TMPDIR of the test: ${ferrobaseDirs(tmp).join(', ')}`
        )

        runner.kill('SIGINT')
        await exited
        // No wait: the runner ends after its workers, and each worker after its servers.
        assert.deepEqual(servers.filter(alive), [], `no server runs after the runner ended: ${output()}`)
        assert.deepEqual(ferrobaseDirs(tmp), [], `the servers and the teardown removed their directories: ${output()}`)
    } finally {
        pidFiles.close()
        // A failure before the SIGINT must not leave the runner (its tests wait with no time bound) running.
        if (runner.exitCode === null && runner.signalCode === null) {
            runner.kill('SIGINT')
            await exited
        }
        killRunning(servers)
        rmSync(tmp, { recursive: true, force: true })
        rmSync(dir, { recursive: true, force: true })
    }
})
