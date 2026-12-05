// The recovery of the filing after a pass that threw (filing.ts says what it keeps and what it asks again). It has
// four states:
//
// - idle: no recovery runs, and the ghost sweeps run after each pass.
//   A pass that throws: `start`, to asking.
// - asking: every live subset and every key set with counted values was asked again; the recovery waits for each of
//   them (the owners in `waiting`). Every way an owner stops waiting goes through `settle`: its answer, its error, its
//   end (a cleanup, a `reload()`, a failure), the end of its sync run (`leave`), and the close of the connection
//   (`close`). When the last owner settles, `finish` runs in a microtask: to finishing.
//   A pass that throws again: `start` again (the owners that it asks join `waiting`).
// - finishing: each sync run lets go of the holders of no owner (`FilingRun.prune`), the filings and the counts are
//   computed again (`RecoveryHost.rederive`), then the sweeps run. When that succeeds: to idle.
//   When one of these throws, a new recovery does not start from it: that would repeat without end, as the new
//   recovery would finish the same way. The error is reported once, the state stays as the answers made it (the rows
//   held, the counts as they are), and the recovery goes to degraded.
// - degraded: the end of the last recovery failed. The sweeps wait, as no rederive made the counts true.
//   The next `ready` or a new sync run (`clean`): to idle, as their passes start clean. A pass that throws: `start`,
//   to asking.

import type { FilingRun, PassOwner } from './filing.ts'
import { FerrobaseError } from './protocol.ts'

/** The state of the recovery (see the top of this file). */
export type RecoveryState = 'idle' | 'asking' | 'finishing' | 'degraded'

/** What the recovery does through the filing. */
export interface RecoveryHost {
    /** The sync runs of the connection now. */
    runs(): Iterable<FilingRun>
    /** Asks every live subset of each run and every key set again; `wait` gets each owner that must answer. */
    ask(error: FerrobaseError, owner: PassOwner | undefined, wait: (owner: object, run: FilingRun | null) => void): void
    /** Computes the filings again from the held rows, and corrects each count to their needs. */
    rederive(): void
    /** Reports an error that no owner shows. */
    report(error: FerrobaseError): void
}

/** The recovery of one filing (see the top of this file). */
export class Recovery {
    private current: RecoveryState = 'idle'
    // While asking: each owner that the recovery asked again and that has not settled, with its sync run (null for a
    // key set).
    private readonly waiting = new Map<object, FilingRun | null>()
    // The waits of `idle()`.
    private readonly idleWaiters = new Set<() => void>()

    constructor(private readonly host: RecoveryHost) {}

    get state(): RecoveryState {
        return this.current
    }

    /** A recovery runs (it asks, or it finishes). */
    get recovering(): boolean {
        return this.current === 'asking' || this.current === 'finishing'
    }

    /** The end of a recovery runs: a pass that throws now goes back to `finish`. */
    get finishing(): boolean {
        return this.current === 'finishing'
    }

    /** The ghost sweeps wait: a recovery runs, or the end of the last one failed (degraded). */
    get holdsSweeps(): boolean {
        return this.current !== 'idle'
    }

    /** Resolves when no recovery runs: the state is idle or degraded. */
    idle(): Promise<void> {
        if (!this.recovering) {
            return Promise.resolve()
        }
        return new Promise((resolve) => this.idleWaiters.add(resolve))
    }

    /**
     * A pass threw (not in the end of a recovery). The loop guard first: an owner whose recovery is not complete
     * ends with the error. Then everything is asked again.
     */
    start(error: FerrobaseError, owner: PassOwner | undefined): void {
        if (owner?.recovering) {
            owner.fail(error)
        }
        this.enter('asking')
        this.host.ask(error, owner, (asked, run) => {
            this.waiting.set(asked, run)
        })
        if (this.waiting.size === 0) {
            queueMicrotask(() => this.finish())
        }
    }

    /** The one place where an owner stops waiting (see the top of this file). */
    settle(owner: object): void {
        if (this.waiting.delete(owner) && this.waiting.size === 0 && this.current === 'asking') {
            queueMicrotask(() => this.finish())
        }
    }

    /** A sync run ended: no owner of it answers now. */
    leave(run: FilingRun): void {
        for (const [owner, of] of [...this.waiting]) {
            if (of === run) {
                this.settle(owner)
            }
        }
    }

    /** The connection closed: no owner answers now. */
    close(): void {
        for (const owner of [...this.waiting.keys()]) {
            this.settle(owner)
        }
    }

    /** A `ready` or a new sync run: the passes start clean, so a degraded filing is idle again. */
    clean(): void {
        if (this.current === 'degraded') {
            this.enter('idle')
        }
    }

    private finish() {
        if (this.current !== 'asking' || this.waiting.size > 0) {
            return
        }
        this.enter('finishing')
        try {
            for (const run of [...this.host.runs()]) {
                run.prune()
            }
            this.host.rederive()
            this.enter('idle')
            for (const run of [...this.host.runs()]) {
                run.sweep()
            }
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            this.host.report(new FerrobaseError('handler_failed', `The end of a recovery failed; the collections keep the rows that they have: ${detail}`))
            this.enter('degraded')
        }
    }

    private enter(state: RecoveryState) {
        this.current = state
        if (!this.recovering) {
            for (const resolve of [...this.idleWaiters]) {
                resolve()
            }
            this.idleWaiters.clear()
        }
    }
}
