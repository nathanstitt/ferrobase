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
 * A process that a test recorded: its pid and its start time, so that a later check does not take another process that
 * got the same pid for it. `start` is field 22 of `/proc/<pid>/stat` (the start time in clock ticks after boot), read
 * when the pid was recorded. On macOS (no `/proc`) it is `undefined`, and the checks fall back to the pid alone: a pid
 * that is used again within the seconds of one test is very unlikely there (pids go up until they wrap at 99,999).
 */
export interface Recorded {
    pid: number
    start: string | undefined
}

/** The fields of `/proc/<pid>/stat` after the command, or `undefined` if the process or `/proc` does not exist. */
function statFields(pid: number): string[] | undefined {
    let stat: string
    try {
        stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
    } catch {
        return undefined
    }
    // `<pid> (<command>) <state> ...`: the command may hold spaces and parentheses, the state follows the last `)`.
    return stat.slice(stat.lastIndexOf(')') + 2).split(' ')
}

/** Records `pid` with its start time (see `Recorded`). Call it while the process surely runs. */
export function record(pid: number): Recorded {
    // Field 3 (the state) is index 0 of the fields after the command, so field 22 is index 19.
    return { pid, start: statFields(pid)?.[19] }
}

/**
 * Whether the recorded process runs. A zombie (ended, not yet reaped by its new parent) does not run: on Linux its state
 * in `/proc/<pid>/stat` is `Z`. A process with the same pid but another start time is another process: the recorded one
 * ended.
 */
export function alive(proc: Recorded): boolean {
    try {
        process.kill(proc.pid, 0)
    } catch (error) {
        if (error instanceof Error && 'code' in error && error.code === 'ESRCH') return false
        throw error
    }
    const fields = statFields(proc.pid)
    if (fields === undefined) return proc.start === undefined
    return fields[0] !== 'Z' && fields[19] === proc.start
}

/**
 * Sends SIGKILL to each of `procs` that still runs (after the identity check of `alive`), for the clean-up of a test that
 * failed before its servers ended.
 */
export function killRunning(procs: readonly Recorded[]): void {
    for (const proc of procs.filter(alive)) process.kill(proc.pid, 'SIGKILL')
}

/**
 * Resolves when none of `procs` runs; rejects with the pids that still run after `boundMs`. A process that is not a child
 * of this process gives no event at its end, so this checks each `STEP_MS`. A caller with a shorter time limit of its
 * own (a Playwright test) gives a bound below that limit, so that this message, with the pids, is the one that shows.
 */
export async function untilGone(procs: readonly Recorded[], boundMs = HANG_GUARD_MS): Promise<void> {
    const end = Date.now() + boundMs
    for (;;) {
        const running = procs.filter(alive)
        if (running.length === 0) return
        if (Date.now() > end) {
            throw new Error(`these processes still run after ${boundMs} ms: ${running.map((proc) => proc.pid).join(', ')}`)
        }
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
