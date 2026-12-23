// The checks of the orphan tests (Task 7 of plan test-e2e): whether a process that a test recorded still runs, and the
// temporary directories of Ferrobase in a directory. This module imports nothing from npm (e2e/fixture uses it too).
import { readdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'

/**
 * The one time bound of these tests: the most time that an orphaned server takes to see the end of its stdin, stop and
 * exit. It is a guard against a hang, not a measure: a server that is right ends long before it.
 */
export const HANG_GUARD_MS = 60_000

/** The step of the wait for the end of a process that is not a child of this process: such an end has no event. */
const STEP_MS = 25

/**
 * Whether the process `pid` runs. A zombie (ended, not yet reaped by its new parent) does not run: on Linux its state in
 * `/proc/<pid>/stat` is `Z`.
 */
export function alive(pid: number): boolean {
    try {
        process.kill(pid, 0)
    } catch (error) {
        if (error instanceof Error && 'code' in error && error.code === 'ESRCH') return false
        throw error
    }
    let stat: string
    try {
        stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
    } catch {
        return true
    }
    // `<pid> (<command>) <state> ...`: the command may hold spaces and parentheses, the state follows the last `)`.
    return stat.slice(stat.lastIndexOf(')') + 2, stat.lastIndexOf(')') + 3) !== 'Z'
}

/**
 * Resolves when none of `pids` runs; rejects with the pids that still run after `HANG_GUARD_MS`. A process that is not a
 * child of this process gives no event at its end, so this checks each `STEP_MS`.
 */
export async function untilGone(pids: readonly number[]): Promise<void> {
    const end = Date.now() + HANG_GUARD_MS
    for (;;) {
        const running = pids.filter(alive)
        if (running.length === 0) return
        if (Date.now() > end) throw new Error(`these processes still run after ${HANG_GUARD_MS} ms: ${running.join(', ')}`)
        await new Promise((resolveStep) => setTimeout(resolveStep, STEP_MS))
    }
}

/** The temporary directories of Ferrobase (`ferrobase-*`: data, build and e2e build directories) in `dir`, sorted. */
export function ferrobaseDirs(dir: string): string[] {
    return readdirSync(dir)
        .filter((name) => name.startsWith('ferrobase-'))
        .sort()
}

/** The pids of the text of a probe: `{"pids": [n, ...]}`. Another content throws. */
export function pidsIn(text: string): number[] {
    const given: unknown = JSON.parse(text)
    const pids = typeof given === 'object' && given !== null && 'pids' in given ? given.pids : undefined
    if (!Array.isArray(pids) || pids.length === 0 || !pids.every((pid) => Number.isSafeInteger(pid) && pid > 0)) {
        throw new Error(`no pids: ${text}`)
    }
    return pids
}

/** The pids of the file of a probe (see `pidsIn`). */
export function pidsOf(file: string): number[] {
    return pidsIn(readFileSync(file, 'utf8'))
}

/**
 * Writes the pids of a probe to `file` in one step (a write to a side file, then a rename), so that a reader that watches
 * the directory never reads half of it.
 */
export function writePids(file: string, pids: readonly number[]): void {
    writeFileSync(`${file}.part`, JSON.stringify({ pids }))
    renameSync(`${file}.part`, file)
}
