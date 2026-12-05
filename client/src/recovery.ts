// The recovery of the filing after a pass that threw (filing.ts says what it keeps and what it asks again). It has
// four states:
//
// - idle: no recovery runs, and the ghost sweeps run after each pass.
//   A pass that throws: `start`, to asking.
// - asking: the recovery waits for owners (in `waiting`): after `start`, every live subset and every key set with
//   counted values that it asked again; after `ready` (from degraded), every live subset and every key set with counted
//   values that the `ready` sent again. Every way an owner stops waiting goes through `settle`: its answer, its error,
//   its end (a cleanup, a `reload()`, a failure), the end of its sync run (`leave`), and the close of the connection
//   (`close`). When the last owner settles, `finish` runs in a microtask: to finishing. The sweeps wait.
//   A pass that throws: `start` again (the owners that it asks join `waiting`).
// - finishing: each sync run lets go of the holders of no owner (`FilingRun.prune`), the filings and the counts are
//   computed again (`RecoveryHost.rederive`), then the sweeps of every sync run run. The sweeps wait until rederive
//   is done, so that a pass that a write of prune starts does not sweep with counts that are not true yet; in the
//   sweep step they are free. When that succeeds: to idle.
//   A pass that throws in this state does not start a new recovery (that would repeat without end, as the new
//   recovery would finish the same way): the filing throws it again, and also records it (`thrown`), in case the code
//   that called the pass catches it. A throw, or a recorded throw, is reported once, the state stays as the answers made
//   it (the rows held, the counts as they are), and the recovery goes to degraded. If a `start` ran during the end
//   (the state is no longer finishing), the end leaves the state as that `start` set it.
// - degraded: the end of the last recovery failed. The sweeps wait, as no rederive made the counts true.
//   The next `ready` (`ready`): to asking, for the answers of that `ready`; then finishing runs again, and corrects the
//   counts. A new sync run of one collection does not end degraded: the counts of the other collections are still
//   not true. A pass that throws: `start`, to asking.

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
    /**
     * After a `ready` that the connection answered by sending every subscription again: `wait` gets each live subset
     * and each key set with counted values that has no answer yet.
     */
    awaitAnswers(wait: (owner: object, run: FilingRun | null) => void): void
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
    // In finishing: the sweep step runs.
    private sweeping = false
    // In finishing: a pass threw (see `thrown`).
    private finishError: FerrobaseError | null = null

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

    /**
     * The ghost sweeps wait: a recovery asks, its end has not reached the sweep step, or the end of the last one failed
     * (degraded).
     */
    get holdsSweeps(): boolean {
        return this.current !== 'idle' && !(this.current === 'finishing' && this.sweeping)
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

    /**
     * The connection sent every subscription again for a `ready`. A degraded filing waits for their answers, then
     * finishes again (see the top of this file). In every other state it does nothing.
     */
    ready(): void {
        if (this.current !== 'degraded') {
            return
        }
        this.enter('asking')
        this.host.awaitAnswers((owner, run) => {
            this.waiting.set(owner, run)
        })
        if (this.waiting.size === 0) {
            queueMicrotask(() => this.finish())
        }
    }

    /** A pass threw while the end of a recovery runs: the end fails, also when the caller of the pass catches the throw. */
    thrown(error: FerrobaseError): void {
        if (this.current === 'finishing') {
            this.finishError ??= error
        }
    }

    private finish() {
        if (this.current !== 'asking' || this.waiting.size > 0) {
            return
        }
        this.enter('finishing')
        this.finishError = null
        this.sweeping = false
        try {
            for (const run of [...this.host.runs()]) {
                run.prune()
            }
            this.host.rederive()
            this.sweeping = true
            for (const run of [...this.host.runs()]) {
                run.sweep()
            }
            if (this.finishError !== null) {
                throw this.finishError
            }
            if (this.stillFinishing()) {
                this.enter('idle')
            }
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            this.host.report(new FerrobaseError('handler_failed', `The end of a recovery failed; the collections keep the rows that they have: ${detail}`))
            // A `start` during the end set its own state: it stays.
            if (this.stillFinishing()) {
                this.enter('degraded')
            }
        } finally {
            this.sweeping = false
            this.finishError = null
        }
    }

    // A `start` in the end of a recovery moves the state on: read it again (not narrowed by the code before).
    private stillFinishing(): boolean {
        return this.current === 'finishing'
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
