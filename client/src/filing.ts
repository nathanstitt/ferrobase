// Filings and key sets (2b spec sections 11.2 to 11.4). A key set is one set of values of one field of one
// collection, with the expand paths below it: for example the `id` values of `expand/authors` with the paths
// `['user']`. One key subscription of the connection serves it. A row that a holder of the connection holds needs
// a value in a key set for each child node of its paths (forward `row[f]` in the set (target, `id`, the rest of
// the paths); back `row.id` in the set (child, `f`, the rest of the paths)): this is a filing. A lazy load of a
// join or an include also needs values (`Filing.load`). The ledger of each key set counts the needs; the key
// subscription follows the ledger.
//
// Every frame is applied in one pass with no `await` (`Filing.pass`), in five steps: 1. the counts (and the
// prefetched values, with the frame's `seq`); 2. the expanded rows, under their holders, the deepest first;
// 3. the frame's own rows; 4. and 5. the releases, then one `keys` change for each key set that changed. Each row is
// first put through the version rule against the row that its store holds: the filing and the holder follow the
// row that wins, never an older incoming row.
//
// A pass that throws is not undone. What throws in practice: a row with no numeric `_version` (a server defect), a
// store that refuses a write (TanStack DB), or a defect of this client. The pass reports `handler_failed` and the
// filing recovers (recovery.ts), as after a `ready` that is not resumed, with one difference: during a recovery no row
// leaves a store and no count goes down, except by a server answer or by demand that really ends. Every need (of rows
// and of loads) and every held row stays. Each live subset of each collection subscribes again with no `since`; each
// key set sends every counted value again (with a `remove` first for each value that the server may still hold). A
// snapshot and a full `keyed` replace what is held under them, and their passes file the rows again. When every
// subscription and key set that the recovery asked again has answered (or ended), the filings are computed again
// from the rows that are held (`rederive`), each count that a half-done pass left wrong is corrected through the
// normal need and release, and each collection runs its ghost sweep. Wire facts (`sent`, `answered`) are never
// undone. When the pass of a subscription throws again before its recovery is complete, that subscription ends with
// `handler_failed` (its collection shows the error; `reload()` can cure it), and the others recover.

import type { Connection, KeySubscription } from './connection.ts'
import { keyValuesLive, TRANSIENT_KEY_CODES } from './key-subscriptions.ts'
import { expandNodes, type PlanNode, restPaths } from './expand.ts'
import { KeyLedger } from './key-ledger.ts'
import { type ExpandedNode, FerrobaseError, type Row } from './protocol.ts'
import { Recovery, type RecoveryState } from './recovery.ts'
import type { CompiledCollection } from './schema.ts'
import type { CollectionWrite, SubsetRows } from './subset-rows.ts'
import { applyVersionRule } from './version.ts'

/** Runs `compute` on a collection's holder table and writes its result to the collection's store in one transaction. */
export type FileRows = (compute: (rows: SubsetRows) => CollectionWrite[]) => Promise<void>

/** The row that a store holds for an id (the stored row of the version rule), or undefined. */
export type StoredOf = (id: string) => Row | undefined

/** What the filing needs of a registered collection. */
export interface FilingTarget {
    readonly definition: CompiledCollection
    file: FileRows
    /** The row that the collection's store holds for an id, as the version rule reads it. */
    stored: StoredOf
    /** Holds the collection live; the result ends the hold. */
    hold(): () => void
    /** Adds (`failing`) or removes an error of the collection's health. */
    report(error: FerrobaseError, failing: boolean): void
    /** For the tests: the holder table of the collection's running sync, or undefined. */
    rows(): SubsetRows | undefined
}

export type { RecoveryState } from './recovery.ts'

/** A sync run of a collection, as the filing recovers it after a pass that threw. */
export interface FilingRun {
    /**
     * Keeps every held row and every need; each live subset subscribes again with no `since`, and `wait` gets it. The
     * subset calls `Filing.recovered` with itself at its next answer, at its error, or at its end.
     */
    restart(error: FerrobaseError, wait: (owner: object) => void): void
    /**
     * After a `ready`: `wait` gets each live subset of the run (the connection sent it again). The subset calls
     * `Filing.recovered` with itself at its next answer (a snapshot or a delta), at its error, or at its end.
     */
    awaitAnswers(wait: (owner: object) => void): void
    /** The filer and the held rows of each subset of the run (also a failed one): the recovery files them again. */
    holders(): { filer: Filer; rows: Row[] }[]
    /**
     * At the end of a recovery: a holder of the run's table that is no subset of the run (live or failed) and no key
     * holder of the filing lets go of its rows.
     */
    prune(): void
    /** The ghost sweep: runs after each pass and at the end of a recovery. */
    sweep(): void
}

/** The thing whose frame a pass applies: a subset of a collection, or a key set. */
export interface PassOwner {
    /** Its recovery after a pass that threw is not complete yet. */
    readonly recovering: boolean
    /** Ends it with an error (its pass threw again during its recovery). */
    fail(error: FerrobaseError): void
}

/** The key set that a node of a plan needs values in. */
export interface KeySpec {
    readonly address: string
    readonly field: string
    readonly paths: readonly string[]
}

/** A value that something needs in a key set. */
export interface Need {
    readonly set: KeySet
    readonly value: string
}

/** The child nodes of a root (a subset, or a key set): for each, its node and its key set. */
interface Child {
    readonly node: PlanNode
    readonly spec: KeySpec
}

/** The value that a row needs in the key set of a child node; null for a null link. */
function needValue(row: Row, node: PlanNode): string | null {
    const value = node.link.kind === 'forward' ? row[node.link.field] : row.id
    return typeof value === 'string' && value !== '' ? value : null
}

/** The value of a row in a key set: the row's field. */
function rowValue(row: Row, field: string): string | null {
    const value = row[field]
    return typeof value === 'string' && value !== '' ? value : null
}

function specKey(spec: KeySpec): string {
    return `${spec.address}|${spec.field}|${spec.paths.join(',')}`
}

/** The row that wins the version rule against the stored row: the filing and the holder follow it. */
export function winnerOf(stored: StoredOf, row: Row): Row {
    const current = stored(String(row.id))
    if (current === undefined || typeof current._version !== 'number' || typeof row._version !== 'number') {
        return row
    }
    return applyVersionRule(current as Row & { _version: number }, row as Row & { _version: number })
}

// A cause for which a load of a key set fails: every code that is not transient (`TRANSIENT_KEY_CODES`, the one
// table that the key subscriptions read too).
function isFinal(error: FerrobaseError): boolean {
    return !TRANSIENT_KEY_CODES.has(error.code)
}

/**
 * A holder of rows with expand paths: the needs of each row that it holds. A filer with no paths needs nothing.
 */
export class Filer {
    readonly children: readonly Child[]
    readonly filings = new Map<string, Need[]>()

    constructor(paths: readonly string[], root: CompiledCollection & { address: string }, schemaOf: (address: string) => CompiledCollection | undefined) {
        const nodes = paths.length === 0 ? [] : expandNodes(paths, root, schemaOf)
        this.children = nodes
            .filter((node) => node.parent === null)
            .map((node) => ({
                node,
                spec: { address: node.collection, field: node.link.kind === 'forward' ? 'id' : node.link.field, paths: restPaths(paths, node.path) },
            }))
    }
}

/** A load that waits until all its values are live. */
interface Waiter {
    readonly values: readonly string[]
    resolve(receipt: Promise<void>): void
    reject(error: FerrobaseError): void
}

/** One key set of the connection: its ledger, its key subscription, and which value holds each of its rows. */
export class KeySet implements PassOwner {
    readonly ledger = new KeyLedger()
    readonly filer: Filer
    sub: KeySubscription | null = null
    // How many needs the set has (the sum of the counts of its ledger).
    total = 0
    // The needs of the loads, by value: a recovery keeps them.
    readonly loads = new Map<string, number>()
    // The value that holds each row of the set in the target: the row's field, as the row that won gave it.
    readonly valueOf = new Map<string, string>()
    readonly rowsOf = new Map<string, Set<string>>()
    // The ids of the live deletes that came for rows under a pending value (spec section 11.2): a delta answer of the
    // value applies them first; a full answer, a later filing of the row, or the release of the value drops them.
    readonly skipped = new Map<string, Set<string>>()
    // The highest commit number of a frame that filed each row of the set (while the row stays in the set).
    readonly filedAt = new Map<string, number>()
    // Values that the server refused for good, while something needs them.
    readonly refused = new Map<string, FerrobaseError>()
    readonly waiters = new Set<Waiter>()
    // The values whose count is above 0.
    readonly counted = new Set<string>()
    // The server ended the key subscription. A final cause fails the loads; any cause is cleared at the next
    // `ready` and at a new sync run of the target, when the set subscribes again.
    failure: FerrobaseError | null = null
    // The error of a pass that threw, until the set has its answers again; null otherwise. It is not shown in the
    // health of the target: the connection reports the throw, and the recovery cures it.
    recoveryError: FerrobaseError | null = null
    // The hold on the target, while something needs a value.
    hold: (() => void) | null = null
    disposed = false

    constructor(
        readonly key: string,
        readonly spec: KeySpec,
        filer: Filer,
        private readonly onFail: (set: KeySet, error: FerrobaseError) => void
    ) {
        this.filer = filer
    }

    get recovering(): boolean {
        return this.recoveryError !== null
    }

    fail(error: FerrobaseError): void {
        this.onFail(this, error)
    }

    /** The name of the holder of the rows of one value in the target's holder table. */
    holder(value: string): string {
        return `k:${this.key}:${value}`
    }
}

/** One level of a frame: the rows that a filer holds after the frame, those that leave it, and its own store write. */
interface Level {
    readonly filer: Filer
    /** The rows that won the version rule in their store. */
    readonly upserts: readonly Row[]
    readonly leaves: readonly string[]
    readonly expanded: readonly ExpandedNode[] | undefined
    readonly seq: number | undefined
    readonly write: () => void
}

interface Pass {
    readonly releases: Need[]
    readonly dirty: Set<KeySet>
    readonly prefetched: Need[]
    readonly receipts: Promise<void>[]
}

/** A lazy load that a key set serves. */
export interface KeyLoad {
    /** `true` when every value is live now; else a promise that resolves when they are. */
    readonly ready: true | Promise<void>
    /** Gives back the needs of the load. Runs once. */
    release(): void
}

/** The key sets and the passes of one connection. */
export class Filing {
    private readonly sets = new Map<string, KeySet>()
    private readonly runs = new Set<FilingRun>()
    private current: Pass | null = null
    private readonly recovery: Recovery
    // RULE: a release that TanStack DB asks for, and a ghost sweep, run neither inside a store write of this client nor
    // inside a pass (also not in its settle). TanStack DB runs the app's change callbacks inside a store write, and a
    // callback can end a subscription: TanStack DB then calls `unloadSubset` at once, inside the write (whose holder
    // change is still open), and often inside the pass of a frame (whose later steps would file the ended subset's rows
    // again, or blame the frame's owner for a throw of the release). Each store write runs in `write`, each pass in
    // `pass`; work that `whenIdle` gets while either is open, or while the waiting work runs, waits in `deferred` and
    // runs, in order, right after the outermost of them ends, in the same tick. A throw of that work is guarded as the
    // throw of a pass with no owner.
    private writeDepth = 0
    // True while the settle of the outermost pass runs (its key sends and the sweeps that it asks for).
    private settling = false
    private draining = false
    private readonly deferred: (() => void)[] = []

    constructor(
        private readonly connection: Connection,
        private readonly targetOf: (address: string) => FilingTarget | undefined
    ) {
        this.recovery = new Recovery({
            runs: () => this.runs,
            ask: (error, owner, wait) => this.ask(error, owner, wait),
            awaitAnswers: (wait) => this.awaitAnswers(wait),
            rederive: () => this.rederive(),
            report: (error) => this.report(error),
        })
        // A key set that the server ended subscribes again at the next `ready`. A degraded filing then waits for the
        // answers of the `ready` and finishes again (recovery.ts).
        connection.onReady?.(() => {
            for (const set of [...this.sets.values()]) {
                this.retry(set)
            }
            this.recovery.ready()
        })
        // No answer comes after a close: every owner that a recovery waits for is settled.
        connection.onClose?.(() => this.recovery.close())
        // A wrapper of a connection that leaves them out works, but loses that: say so once, so that it is not silent.
        const missing = [connection.onReady === undefined ? 'onReady' : null, connection.onClose === undefined ? 'onClose' : null].filter((name) => name !== null)
        if (missing.length > 0) {
            this.report(
                new FerrobaseError(
                    'incomplete_connection',
                    `The connection has no ${missing.join(' and ')}: a key set that the server ended does not subscribe again at the next ready, and a recovery of the related rows does not end at a close`
                )
            )
        }
    }

    /** A pass is open now. */
    get active(): boolean {
        return this.current !== null
    }

    /**
     * Runs `body`, a store write of a collection of this connection (with its holder change). See `afterOutermost` for
     * the work that waits for it.
     */
    write<T>(body: () => T): T {
        return this.afterOutermost(() => {
            this.writeDepth += 1
            try {
                return body()
            } finally {
                this.writeDepth -= 1
            }
        })
    }

    /**
     * Runs `work` now, or, while a store write or a pass runs, right after the outermost of them ends (see the RULE).
     * Work that waits already is not added twice (a sweep that many passes ask for runs once).
     */
    whenIdle(work: () => void): void {
        if (!this.idleNow() || this.draining) {
            if (!this.deferred.includes(work)) {
                this.deferred.push(work)
            }
        } else {
            work()
        }
    }

    private idleNow(): boolean {
        return this.writeDepth === 0 && this.current === null && !this.settling
    }

    // Runs `run`; when it leaves no store write and no pass open, the work that waits runs, in order, also when `run`
    // threw. A throw of the work is guarded as the throw of a pass with no owner (`recover`); during the end of a
    // recovery it goes to the caller, as a throw of `run` does. When `run` threw too, its error is thrown, and the
    // recovery that it starts also covers the work.
    private afterOutermost<T>(run: () => T): T {
        let outcome: { value: T } | { error: unknown }
        try {
            outcome = { value: run() }
        } catch (error) {
            outcome = { error }
        }
        const failure = this.idleNow() ? this.drain() : null
        if ('error' in outcome) {
            throw outcome.error
        }
        if (failure !== null) {
            throw failure.error
        }
        return outcome.value
    }

    // Runs the work that waits, in order; work that a write or a pass in it adds runs in the same loop. Every piece runs;
    // the first throw comes back.
    private drain(): { error: unknown } | null {
        if (this.draining) {
            return null
        }
        this.draining = true
        let failure: { error: unknown } | null = null
        try {
            for (let work = this.deferred.shift(); work !== undefined; work = this.deferred.shift()) {
                try {
                    work()
                } catch (cause) {
                    try {
                        this.recover(cause, undefined)
                    } catch (error) {
                        failure ??= { error }
                    }
                }
            }
        } finally {
            this.draining = false
        }
        return failure
    }

    /** For the tests: a store write of this connection runs now (see `write`). */
    get writing(): boolean {
        return this.writeDepth > 0
    }

    /** A recovery runs (it asks, or it finishes). */
    get recovering(): boolean {
        return this.recovery.recovering
    }

    /** The state of the recovery (recovery.ts). */
    get state(): RecoveryState {
        return this.recovery.state
    }

    /**
     * For the tests, at a point where no pass runs (not exported from the package): the disagreements between the
     * records of each key set that hold the same fact. An empty list when they all agree.
     * - `counted` and `total` against the counts of the ledger;
     * - `valueOf` against `rowsOf`, and both against the `k:` holders of the target's holder table;
     * - the live values of the ledger against the live values of the key subscription.
     */
    consistencyProblems(): string[] {
        const problems: string[] = []
        for (const set of this.sets.values()) {
            if (set.disposed) {
                problems.push(`${set.key}: a disposed set is still in the filing`)
                continue
            }
            const { counted } = set.ledger.probe()
            const total = [...counted.values()].reduce((sum, count) => sum + count, 0)
            if (total !== set.total) {
                problems.push(`${set.key}: total ${set.total}, ledger ${total}`)
            }
            const countedNow = [...set.counted].sort().join(',')
            const ledgerCounted = [...counted.keys()].sort().join(',')
            if (countedNow !== ledgerCounted) {
                problems.push(`${set.key}: counted [${countedNow}], ledger [${ledgerCounted}]`)
            }
            for (const [id, value] of set.valueOf) {
                if (set.rowsOf.get(value)?.has(id) !== true) {
                    problems.push(`${set.key}: row ${id} has value ${value}, rowsOf does not hold it`)
                }
            }
            for (const [value, ids] of set.rowsOf) {
                for (const id of ids) {
                    if (set.valueOf.get(id) !== value) {
                        problems.push(`${set.key}: rowsOf ${value} holds ${id}, whose value is ${set.valueOf.get(id)}`)
                    }
                }
            }
            const table = this.targetOf(set.spec.address)?.rows()
            if (table !== undefined) {
                const prefix = `k:${set.key}:`
                const holders = new Set([...table.holders().filter((name) => name.startsWith(prefix)), ...[...set.rowsOf.keys()].map((value) => set.holder(value))])
                for (const holder of holders) {
                    const held = table.heldBy(holder).sort().join(',')
                    const filed = [...(set.rowsOf.get(holder.slice(prefix.length)) ?? [])].sort().join(',')
                    if (held !== filed) {
                        problems.push(`${set.key}: holder ${holder} holds [${held}], rowsOf [${filed}]`)
                    }
                }
            }
            if (set.failure === null) {
                const live = set.sub === null ? new Map<string, boolean>() : (keyValuesLive(set.sub) ?? new Map<string, boolean>())
                for (const value of new Set([...counted.keys(), ...live.keys()])) {
                    const ledgerLive = set.ledger.isLive(value)
                    if (ledgerLive !== (live.get(value) === true)) {
                        problems.push(`${set.key}: value ${value} is ${ledgerLive ? '' : 'not '}live in the ledger, ${live.get(value) === true ? '' : 'not '}live in the key subscription`)
                    }
                }
            }
        }
        return problems
    }

    /** For the tests (not exported from the package): the sizes of the records that hold nothing once nothing is mounted. */
    leftovers(): Record<string, number> {
        const sum = (size: (set: KeySet) => number) => [...this.sets.values()].reduce((total, set) => total + size(set), 0)
        return {
            sets: this.sets.size,
            total: sum((set) => set.total),
            loads: sum((set) => set.loads.size),
            valueOf: sum((set) => set.valueOf.size),
            rowsOf: sum((set) => set.rowsOf.size),
            waiters: sum((set) => set.waiters.size),
            skipped: sum((set) => set.skipped.size),
            refused: sum((set) => set.refused.size),
            filedAt: sum((set) => set.filedAt.size),
            ledger: sum((set) => set.ledger.probe().entries),
            waiting: this.recovery.waitingCount,
        }
    }

    /** The ghost sweeps wait: a recovery runs, or the end of the last one failed (degraded). */
    get holdsSweeps(): boolean {
        return this.recovery.holdsSweeps
    }

    /** Resolves when no recovery runs: the state is idle or degraded. */
    idle(): Promise<void> {
        return this.recovery.idle()
    }

    /**
     * An owner that a recovery may wait for answered, failed or ended. Every exit of an owner comes here
     * (`Recovery.settle`).
     */
    recovered(owner: object): void {
        this.recovery.settle(owner)
    }

    /** Adds a sync run; the result removes it, and settles every owner of the run that a recovery waits for. */
    attach(run: FilingRun): () => void {
        this.runs.add(run)
        return () => {
            this.runs.delete(run)
            this.recovery.leave(run)
        }
    }

    /** Puts a store receipt in the pass that runs now: the loads that the pass makes ready wait for it. */
    receipt(receipt: Promise<void>): void {
        this.current?.receipts.push(receipt)
    }

    /**
     * Runs `body` in a pass. In a pass that is open already, `body` runs in it. At the end of the outermost pass the
     * releases run (a value whose count goes to 0 lets go of its rows at once), then each key set that changed sends
     * its change. When the pass throws, the filing recovers (see the top of this file). The pass of a frame (with its
     * `owner`) then throws the error again, and the connection reports it as `handler_failed`. A pass with no owner
     * (an unload, a release or a cleanup that TanStack DB calls) reports it through the connection and returns
     * undefined: TanStack DB must not get the throw. The work that `whenIdle` got during the pass runs after it.
     */
    pass<T>(body: () => T, owner?: PassOwner): T | undefined {
        if (this.current !== null) {
            return body()
        }
        return this.afterOutermost(() => this.outermostPass(body, owner))
    }

    private outermostPass<T>(body: () => T, owner: PassOwner | undefined): T | undefined {
        const pass: Pass = { releases: [], dirty: new Set(), prefetched: [], receipts: [] }
        this.current = pass
        let result: T
        try {
            result = body()
            this.runReleases(pass)
            // The key sends are part of the pass: a throw in them starts a recovery as a throw in the body does. The
            // sweeps that the settle asks for wait until it ends (see the RULE), so a throw of a sweep is not blamed
            // on the owner of this pass.
            this.current = null
            this.settling = true
            try {
                this.settle(pass)
            } finally {
                this.settling = false
            }
        } catch (cause) {
            this.current = null
            this.recover(cause, owner)
            return undefined
        }
        return result
    }

    // The guard of a pass that threw: the filing recovers. With an owner (a frame), the throw goes on to the caller;
    // with none, it is reported here. A throw in the end of a recovery goes to the recovery, and no new one starts.
    private recover(cause: unknown, owner: PassOwner | undefined): void {
        const detail = cause instanceof Error ? cause.message : String(cause)
        const error = new FerrobaseError('handler_failed', `A frame could not be applied, so the collections sync again: ${detail}`)
        // A pass of the end of a recovery: the recovery handles the throw, and no new recovery starts from it. The
        // throw is recorded too, in case the caller of the pass (a store write of a sweep) catches it.
        if (this.recovery.finishing) {
            this.recovery.thrown(error)
            throw cause
        }
        this.recovery.start(error, owner)
        if (owner !== undefined) {
            throw cause
        }
        this.report(error)
    }

    // Reports an error with no owner to show it: through the connection, else through the host (React Native has no
    // `reportError`: the console), so that none is silent.
    private report(error: FerrobaseError) {
        if (this.connection.reportError !== undefined) {
            this.connection.reportError(error)
        } else if (typeof globalThis.reportError === 'function') {
            globalThis.reportError(error)
        } else {
            console.error(error)
        }
    }

    /** Applies one level of a frame (with its expanded rows) in the pass that runs now. */
    fileLevel(level: Level): void {
        const pass = this.open()
        const { filer, upserts, expanded, seq } = level
        for (const id of level.leaves) {
            const old = filer.filings.get(id)
            if (old) {
                filer.filings.delete(id)
                pass.releases.push(...old)
            }
        }
        if (filer.children.length > 0) {
            // Step 1: the new needs first, so that a link change adds its new value before it lets go of the old one.
            for (const row of upserts) {
                const id = String(row.id)
                const next = this.needsOf(filer, row)
                for (const need of next) {
                    this.need(need)
                }
                const old = filer.filings.get(id)
                filer.filings.set(id, next)
                if (old) {
                    pass.releases.push(...old)
                }
            }
            // The prefetched values, and the expanded rows of each child node: they go in before the rows that need them.
            for (const { node, spec } of filer.children) {
                const entry = expanded?.find((candidate) => candidate.path === node.path)
                if (entry === undefined) {
                    continue
                }
                const set = this.keySet(spec)
                // A set that only a prefetch made (no row needs a value of it) must end at the settle too.
                pass.dirty.add(set)
                const capped = new Set(entry.capped ?? [])
                if (seq !== undefined) {
                    for (const row of upserts) {
                        const value = needValue(row, node)
                        if (value !== null && !(node.link.kind === 'back' && capped.has(String(row.id)))) {
                            set.ledger.prefetched(value, seq)
                            pass.prefetched.push({ set, value })
                        }
                    }
                }
                const prefix = `${node.path}.`
                const below = (expanded ?? []).filter((candidate) => candidate.path.startsWith(prefix)).map((candidate) => ({ ...candidate, path: candidate.path.slice(prefix.length) }))
                // A prefetched row that no need claims does not go in.
                const rows = this.winners(set, entry.rows).filter((row) => {
                    const value = rowValue(row, set.spec.field)
                    return value !== null && set.ledger.count(value) > 0
                })
                this.fileLevel(this.setLevel(set, rows, [], below, seq))
            }
        }
        level.write()
    }

    /** The name is the holder of a value that a key set counts now. */
    isHolder(name: string): boolean {
        for (const set of this.sets.values()) {
            const prefix = `k:${set.key}:`
            if (name.startsWith(prefix)) {
                return !set.disposed && set.counted.has(name.slice(prefix.length))
            }
        }
        return false
    }

    /** The needs of a row through the paths of its filer: one for each child node whose link has a value. */
    needsOf(filer: Filer, row: Row): Need[] {
        return filer.children.flatMap(({ node, spec }) => {
            const value = needValue(row, node)
            return value === null ? [] : [{ set: this.keySet(spec), value }]
        })
    }

    /** The rows that win the version rule in the target of a key set. */
    winners(set: KeySet, rows: readonly Row[]): Row[] {
        const target = this.targetOf(set.spec.address)
        return target === undefined ? [...rows] : rows.map((row) => winnerOf(target.stored, row))
    }

    /**
     * The level of rows of a key set: each row of `upserts` (rows that won the version rule) goes under the holder of
     * its current value (and leaves the holder of its old value); each id of `leaves` leaves the set.
     */
    setLevel(set: KeySet, upserts: readonly Row[], leaves: readonly string[], expanded: readonly ExpandedNode[] | undefined, seq: number | undefined): Level {
        const moves: { row: Row; value: string; old: string | undefined }[] = []
        for (const row of upserts) {
            const value = rowValue(row, set.spec.field)
            if (value === null) {
                continue
            }
            const id = String(row.id)
            const old = set.valueOf.get(id)
            this.moveRow(set, id, value)
            set.skipped.get(value)?.delete(id)
            if (seq !== undefined) {
                set.filedAt.set(id, Math.max(seq, set.filedAt.get(id) ?? seq))
            }
            moves.push({ row, value, old })
        }
        const gone: { id: string; old: string }[] = []
        for (const id of leaves) {
            const old = set.valueOf.get(id)
            if (old !== undefined) {
                this.moveRow(set, id, undefined)
                gone.push({ id, old })
            }
        }
        return {
            filer: set.filer,
            upserts: moves.map((move) => move.row),
            leaves: gone.map((entry) => entry.id),
            expanded,
            seq,
            write: () => {
                if (moves.length === 0 && gone.length === 0) {
                    return
                }
                this.fileInto(set.spec.address, (rows) => [
                    ...moves.flatMap(({ row, value, old }) => [
                        ...rows.applyInsert(set.holder(value), row),
                        ...(old !== undefined && old !== value ? rows.applyDelete(set.holder(old), String(row.id)) : []),
                    ]),
                    ...gone.flatMap(({ id, old }) => rows.applyDelete(set.holder(old), id)),
                ])
            },
        }
    }

    /** The key set of a spec; it is made at the first call. */
    keySet(spec: KeySpec): KeySet {
        const key = specKey(spec)
        const found = this.sets.get(key)
        if (found !== undefined) {
            return found
        }
        const target = this.targetOf(spec.address)
        if (target === undefined) {
            throw new FerrobaseError(
                'unregistered_collection',
                `The collection "${spec.address}" is not registered on this connection: make it with createFerrobaseCollection`
            )
        }
        const filer = new Filer(spec.paths, { ...target.definition, address: spec.address }, (address) => this.targetOf(address)?.definition)
        const set = new KeySet(key, spec, filer, (failed, error) => this.endSet(failed, error))
        this.sets.set(key, set)
        return set
    }

    /**
     * A lazy load of `values` in a key set. It needs each value; it is ready when every value is live. It fails when
     * the server refuses one of its values or ends the key subscription for a final cause. A load of no value makes no
     * key set.
     */
    load(spec: KeySpec, values: readonly string[], signal?: AbortSignal): KeyLoad {
        const distinct = [...new Set(values)].filter((value) => value !== '')
        // A load of null values only (no value): no row can match, and no key set is made.
        if (distinct.length === 0) {
            return { ready: true, release: () => {} }
        }
        // Outside the pass: a spec whose collection is not registered rejects the load, with nothing to recover.
        const set = this.keySet(spec)
        this.pass(() => {
            for (const value of distinct) {
                this.need({ set, value })
                set.loads.set(value, (set.loads.get(value) ?? 0) + 1)
            }
        })
        let released = false
        const release = () => {
            if (released) {
                return
            }
            released = true
            this.pass(() => {
                for (const value of distinct) {
                    const left = (set.loads.get(value) ?? 1) - 1
                    if (left > 0) {
                        set.loads.set(value, left)
                    } else {
                        set.loads.delete(value)
                    }
                }
                this.open().releases.push(...distinct.map((value) => ({ set, value })))
            })
        }
        const failure = this.failureOf(set, distinct)
        if (failure !== null) {
            return { ready: Promise.reject(failure), release }
        }
        if (distinct.every((value) => set.ledger.isLive(value))) {
            return { ready: true, release }
        }
        const ready = new Promise<void>((resolve, reject) => {
            const waiter: Waiter = {
                values: distinct,
                resolve: (receipt) => {
                    set.waiters.delete(waiter)
                    resolve(receipt)
                },
                reject: (error) => {
                    set.waiters.delete(waiter)
                    reject(error)
                },
            }
            set.waiters.add(waiter)
            // An aborted load resolves with no rows: core ignores its result.
            signal?.addEventListener('abort', () => waiter.resolve(Promise.resolve()), { once: true })
        })
        return { ready, release }
    }

    /** Lets go of needs (a filer that ends, or the cleanup of its collection). */
    release(needs: readonly Need[]): void {
        this.pass(() => {
            this.open().releases.push(...needs)
        })
    }

    /**
     * True while a key set of `address` waits for the answer of the value that the row has in it: the row may be
     * filed when the answer comes. A value that the server refused, or a set that failed, does not wait.
     */
    waitsFor(address: string, row: Row): boolean {
        for (const set of this.sets.values()) {
            if (set.spec.address !== address || set.failure !== null) {
                continue
            }
            const value = rowValue(row, set.spec.field)
            if (value !== null && set.counted.has(value) && !set.refused.has(value) && !set.ledger.isLive(value)) {
                return true
            }
        }
        return false
    }

    /**
     * The collection of `address` was cleaned up, replaced, or starts a new sync run: the rows of its key sets left
     * its holder table. Each such key set lets go of its rows (and of their needs), and asks the server again for
     * every value that it needs. A key set that the server ended subscribes again.
     */
    targetCleanedUp(address: string): void {
        const sets = [...this.sets.values()].filter((set) => set.spec.address === address)
        if (sets.length === 0) {
            return
        }
        this.pass(() => {
            const pass = this.open()
            for (const set of sets) {
                for (const id of [...set.valueOf.keys()]) {
                    this.moveRow(set, id, undefined)
                    const old = set.filer.filings.get(id)
                    if (old) {
                        set.filer.filings.delete(id)
                        pass.releases.push(...old)
                    }
                }
                pass.dirty.add(set)
            }
        })
        for (const set of sets) {
            this.resend(set)
            this.retry(set)
        }
    }

    // The pass that runs now; a method that needs one is only called in a pass.
    private open(): Pass {
        if (this.current === null) {
            throw new Error('a filing step ran outside a pass')
        }
        return this.current
    }

    private need(need: Need) {
        const pass = this.open()
        need.set.ledger.need(need.value)
        need.set.total += 1
        need.set.counted.add(need.value)
        pass.dirty.add(need.set)
    }

    // Step 5: each released need counts down; a value at 0 lets go of its rows at once, and their needs follow.
    private runReleases(pass: Pass) {
        for (let need = pass.releases.shift(); need !== undefined; need = pass.releases.shift()) {
            const { set, value } = need
            set.ledger.release(value)
            set.total -= 1
            pass.dirty.add(set)
            if (set.ledger.count(value) === 0) {
                set.counted.delete(value)
                this.dropValue(pass, set, value)
            }
        }
    }

    private dropValue(pass: Pass, set: KeySet, value: string) {
        set.ledger.takePrefetched(value)
        set.skipped.delete(value)
        set.refused.delete(value)
        const ids = [...(set.rowsOf.get(value) ?? [])]
        if (ids.length === 0) {
            return
        }
        // The rows leave first, then the rows that they needed: no row points for a moment to a row that has left.
        this.fileInto(set.spec.address, (rows) => rows.release(set.holder(value)))
        for (const id of ids) {
            this.moveRow(set, id, undefined)
            const old = set.filer.filings.get(id)
            if (old) {
                set.filer.filings.delete(id)
                pass.releases.push(...old)
            }
        }
    }

    private fileInto(address: string, compute: (rows: SubsetRows) => CollectionWrite[]) {
        const target = this.targetOf(address)
        if (target === undefined) {
            return
        }
        this.receipt(target.file(compute))
    }

    // Puts the row of a key set under a value (undefined: the row leaves the set).
    private moveRow(set: KeySet, id: string, value: string | undefined) {
        const old = set.valueOf.get(id)
        if (old === value) {
            return
        }
        if (old !== undefined) {
            const rows = set.rowsOf.get(old)
            rows?.delete(id)
            if (rows?.size === 0) {
                set.rowsOf.delete(old)
            }
        }
        if (value === undefined) {
            set.valueOf.delete(id)
            set.filedAt.delete(id)
        } else {
            set.valueOf.set(id, value)
            const rows = set.rowsOf.get(value) ?? new Set()
            rows.add(id)
            set.rowsOf.set(value, rows)
        }
    }

    private failureOf(set: KeySet, values: readonly string[]): FerrobaseError | null {
        if (set.failure !== null && isFinal(set.failure)) {
            return set.failure
        }
        for (const value of values) {
            const refused = set.refused.get(value)
            if (refused !== undefined) {
                return refused
            }
        }
        return null
    }

    // Steps 4 and 5 on the wire: one change for each key set that changed, with the prefetch numbers of its added
    // values. Then the loads that are ready settle, and a set that nothing needs ends.
    private settle(pass: Pass) {
        const since = new Map<KeySet, Map<string, number>>()
        for (const { set, value } of pass.prefetched) {
            const seq = set.ledger.takePrefetched(value)
            if (seq !== undefined) {
                const numbers = since.get(set) ?? new Map<string, number>()
                numbers.set(value, seq)
                since.set(set, numbers)
            }
        }
        const receipt = Promise.all(pass.receipts).then(() => undefined)
        // Only `settleWaiters` gives it on, and only to a waiter that is ready: with none, a store receipt that a
        // cleanup rejects must not be an unhandled rejection. A waiter still gets the rejection.
        receipt.catch(() => undefined)
        for (const set of pass.dirty) {
            if (set.disposed) {
                continue
            }
            if (set.failure === null) {
                this.send(set, since.get(set) ?? new Map())
            }
            this.settleWaiters(set, receipt)
            this.reconcile(set)
        }
        for (const run of [...this.runs]) {
            run.sweep()
        }
    }

    private send(set: KeySet, since: ReadonlyMap<string, number>) {
        const change = set.ledger.flush()
        if (change.add.length === 0 && change.remove.length === 0) {
            return
        }
        if (set.sub === null) {
            if (change.add.length === 0) {
                return
            }
            set.sub = this.subscribe(set)
        }
        set.sub.change(change, (value) => since.get(value))
    }

    // Every counted value goes again as an `add`, and every value that the server may still hold goes in the `remove`
    // of the same frame, before it: the server answers each value again in full. A pending change of the ledger (of a
    // pass that threw before it sent) goes in the same frame. A set with no key subscription yet makes one. The key
    // subscription stays, so that the numbers of its frames keep rising.
    private resend(set: KeySet) {
        if (set.disposed || set.failure !== null) {
            return
        }
        const held = set.ledger.serverValues()
        set.ledger.reset()
        const again = set.ledger.flush().add
        if (set.sub === null) {
            if (again.length > 0) {
                set.sub = this.subscribe(set)
                set.sub.change({ add: again, remove: [] })
            }
            return
        }
        if (again.length > 0 || held.length > 0) {
            set.sub.change({ add: again, remove: held })
        }
    }

    // A key set that the server ended subscribes again with every counted value.
    private retry(set: KeySet) {
        if (set.failure === null || set.disposed) {
            return
        }
        const failure = set.failure
        set.failure = null
        this.targetOf(set.spec.address)?.report(failure, false)
        set.ledger.restart()
        this.send(set, new Map())
    }

    private subscribe(set: KeySet): KeySubscription {
        const { address, field, paths } = set.spec
        const query = paths.length === 0 ? { field } : { field, expand: paths }
        return this.connection.subscribeKeys(address, query, {
            onSent: (values, n) => set.ledger.sent(values, n),
            onRows: (frame) => {
                // The answer is a fact of the wire: it is never undone. A value that it makes live is no longer refused.
                const current = new Set(set.ledger.answered(frame.values, frame.n))
                for (const value of current) {
                    set.refused.delete(value)
                }
                this.pass(() => {
                    const pass = this.open()
                    pass.dirty.add(set)
                    const upserts: Row[] = []
                    const leaves: string[] = []
                    const inRows = new Set<string>()
                    // A row of the answer under a value that the set counts goes under it, also when the answer is
                    // of an older frame and the value waits for a later one: as a live upsert (spec section 11.2).
                    for (const row of this.winners(set, frame.rows)) {
                        const id = String(row.id)
                        const value = rowValue(row, field)
                        if (value !== null && (current.has(value) || set.ledger.count(value) > 0)) {
                            upserts.push(row)
                            inRows.add(id)
                        } else if (set.valueOf.has(id)) {
                            leaves.push(id)
                        }
                    }
                    // The live deletes that a pending value skipped: a delta does not carry a delete at or before its
                    // `since`, so they apply first; a full answer replaces the rows of the value anyway.
                    for (const value of current) {
                        const ids = set.skipped.get(value)
                        set.skipped.delete(value)
                        if (!frame.full) {
                            for (const id of ids ?? []) {
                                if (set.valueOf.get(id) === value && !inRows.has(id)) {
                                    leaves.push(id)
                                }
                            }
                        }
                    }
                    if (frame.full) {
                        for (const value of current) {
                            for (const id of set.rowsOf.get(value) ?? []) {
                                if (!inRows.has(id)) {
                                    leaves.push(id)
                                }
                            }
                        }
                    } else {
                        // A delete of a `keyed` can name a row of another value of the set: it applies only to the
                        // rows of this answer's values.
                        for (const id of frame.deletes ?? []) {
                            const value = set.valueOf.get(id)
                            if (value !== undefined && current.has(value) && !inRows.has(id)) {
                                leaves.push(id)
                            }
                        }
                    }
                    this.fileLevel(this.setLevel(set, upserts, leaves, frame.expanded, frame.seq))
                }, set)
            },
            onInsert: (row, expanded, seq) => this.pass(() => this.changeRow(set, row, expanded, seq), set),
            onUpdate: (row, expanded, seq) => this.pass(() => this.changeRow(set, row, expanded, seq), set),
            // A live delete covers the live values only (spec section 11.2): a row under a value whose add waits for
            // its answer stays. The delete is kept for that answer when every frame that filed the row is of an
            // earlier commit (a live upsert of the server's old set). When a frame of the delete's commit or later
            // filed it, the delete is nothing: that frame shows the row under the value after the delete. This holds
            // because the server reads the rows of a frame, and its prefetch, at or after the frame's commit (a
            // commit's frames are made when the server handles it, and a pending query reads the newest state). It
            // does not depend on the order in which frames of different subscriptions arrive: `filedAt` keeps the
            // highest commit, so a late frame of an older commit cannot lower it.
            onDelete: (id, seq) =>
                this.pass(() => {
                    this.open().dirty.add(set)
                    const value = set.valueOf.get(id)
                    if (value === undefined) {
                        return
                    }
                    if (set.ledger.isLive(value)) {
                        this.fileLevel(this.setLevel(set, [], [id], undefined, undefined))
                    } else if (set.counted.has(value) && (set.filedAt.get(id) ?? -1) < seq) {
                        const ids = set.skipped.get(value) ?? new Set<string>()
                        ids.add(id)
                        set.skipped.set(value, ids)
                    }
                }, set),
            onKeysError: (error, values) =>
                this.pass(() => {
                    this.open().dirty.add(set)
                    for (const value of values) {
                        if (set.ledger.count(value) > 0) {
                            set.refused.set(value, error)
                        }
                    }
                }, set),
            onReset: (resumed) => {
                set.ledger.reset()
                // A number of another session must never be sent as `since`.
                if (!resumed) {
                    set.ledger.forgetPrefetched()
                }
                // Every counted value goes again, also a refused one: it waits for its new answer.
                const add = set.ledger.flush().add
                for (const value of add) {
                    set.refused.delete(value)
                }
                return add
            },
            onError: (error) => {
                set.sub = null
                this.endSet(set, error)
            },
        })
    }

    // The key subscription of a set is over: the set subscribes again at the next `ready` or a new sync run of its
    // target. A final cause (every code that is not transient) fails its loads; a transient one lets them wait.
    // The connection calls it from a handler (`onError`), which never runs inside a call of the caller: also when
    // `connection.close()` runs inside a callback of TanStack DB (a load, a cleanup, a store commit), the handler runs
    // in a later microtask. So this path may start passes and their store writes.
    private endSet(set: KeySet, error: FerrobaseError) {
        set.sub?.end()
        set.sub = null
        if (error.code === 'closed') {
            // The app closed the connection: a load that waits ends with no rows and no error (a rejected load fails
            // its live queries, and TanStack DB logs each one), and the collection's health does not change. A load
            // after the close fails at once with `offline`, as every other call of a closed connection does, and does
            // not wait for ever; `closed` is only for the loads that waited at the close.
            set.failure = new FerrobaseError('offline', 'The connection is closed')
            for (const waiter of [...set.waiters]) {
                waiter.resolve(Promise.resolve())
            }
            set.recoveryError = null
            this.recovered(set)
            return
        }
        if (set.failure !== null) {
            this.targetOf(set.spec.address)?.report(set.failure, false)
        }
        set.failure = error
        if (isFinal(error)) {
            for (const waiter of [...set.waiters]) {
                waiter.reject(error)
            }
        }
        this.targetOf(set.spec.address)?.report(error, true)
        set.recoveryError = null
        this.recovered(set)
    }

    // A live insert or update of a key set (spec section 11.2): the row that wins the version rule goes under its
    // current value when the set counts that value, live or pending, and leaves its other value. A row whose value
    // the set does not count leaves the set. A pending value takes the row because the row has that value at this
    // commit: the value's answer (a snapshot, or a delta from a later `since`) then confirms it or carries its change.
    private changeRow(set: KeySet, incoming: Row, expanded: readonly ExpandedNode[] | undefined, seq: number | undefined) {
        this.open().dirty.add(set)
        const [row] = this.winners(set, [incoming])
        const value = row === undefined ? null : rowValue(row, set.spec.field)
        if (row !== undefined && value !== null && set.ledger.count(value) > 0) {
            this.fileLevel(this.setLevel(set, [row], [], expanded, seq))
        } else {
            this.fileLevel(this.setLevel(set, [], [String(incoming.id)], undefined, undefined))
        }
    }

    private settleWaiters(set: KeySet, receipt: Promise<void>) {
        for (const waiter of [...set.waiters]) {
            const failure = this.failureOf(set, waiter.values)
            if (failure !== null) {
                waiter.reject(failure)
            } else if (waiter.values.every((value) => set.ledger.isLive(value) || !set.counted.has(value))) {
                waiter.resolve(receipt)
            }
        }
        // Every counted value has its answer: a recovery (or the wait after a `ready`) no longer waits for the set.
        if ([...set.counted].every((value) => set.ledger.isLive(value) || set.refused.has(value))) {
            set.recoveryError = null
            this.recovered(set)
        }
    }

    // The questions of a recovery (see the top of this file): every need and every held row stays, and everything is
    // asked again. `wait` gets each owner that must answer.
    private ask(error: FerrobaseError, owner: PassOwner | undefined, wait: (owner: object, run: FilingRun | null) => void) {
        for (const run of [...this.runs]) {
            run.restart(error, (asked) => wait(asked, run))
        }
        for (const set of [...this.sets.values()]) {
            // The loop guard of a key set that threw needs its error; a set waits only for values that it asks again.
            if (set.failure === null && (set.counted.size > 0 || set === owner)) {
                set.recoveryError = error
            }
            if (set.failure === null && set.counted.size > 0) {
                wait(set, null)
            }
            this.resend(set)
            this.reconcile(set)
        }
    }

    // The wait after a `ready` of a degraded filing (recovery.ts): each live subset, and each key set with a counted
    // value that has no answer yet. The connection sent them again before this runs.
    private awaitAnswers(wait: (owner: object, run: FilingRun | null) => void) {
        for (const run of [...this.runs]) {
            run.awaitAnswers((owner) => wait(owner, run))
        }
        for (const set of [...this.sets.values()]) {
            if (!set.disposed && set.failure === null && [...set.counted].some((value) => !set.ledger.isLive(value) && !set.refused.has(value))) {
                wait(set, null)
            }
        }
    }

    // Computes the filings of every holder again from the rows that it holds, and corrects each count to the needs of
    // those filings and of the loads: a count above them is released, a count below them is needed. A pass that threw
    // can leave both: a release that it queued and never ran, a need of a row that it never wrote.
    private rederive() {
        const holders = [...this.runs].flatMap((run) => run.holders())
        this.pass(() => {
            // A row under a value that the set does not count (a release that threw before the row moved) leaves the
            // set first: it files no need.
            for (const set of [...this.sets.values()]) {
                for (const [id, value] of [...set.valueOf]) {
                    if (!set.counted.has(value)) {
                        this.moveRow(set, id, undefined)
                    }
                }
            }
            for (const set of [...this.sets.values()]) {
                const target = this.targetOf(set.spec.address)
                const rows = [...set.valueOf.keys()].flatMap((id) => {
                    const row = target?.stored(id)
                    return row === undefined ? [] : [row]
                })
                holders.push({ filer: set.filer, rows })
            }
            const expected = new Map<KeySet, Map<string, number>>()
            const add = (set: KeySet, value: string, count: number) => {
                const counts = expected.get(set) ?? new Map<string, number>()
                counts.set(value, (counts.get(value) ?? 0) + count)
                expected.set(set, counts)
            }
            for (const { filer, rows } of holders) {
                filer.filings.clear()
                for (const row of rows) {
                    const needs = this.needsOf(filer, row)
                    filer.filings.set(String(row.id), needs)
                    for (const need of needs) {
                        add(need.set, need.value, 1)
                    }
                }
            }
            const pass = this.open()
            for (const set of [...this.sets.values()]) {
                for (const [value, count] of set.loads) {
                    add(set, value, count)
                }
                const counts = expected.get(set) ?? new Map<string, number>()
                for (const value of new Set([...set.counted, ...counts.keys()])) {
                    const difference = (counts.get(value) ?? 0) - set.ledger.count(value)
                    for (let index = 0; index < difference; index += 1) {
                        this.need({ set, value })
                    }
                    for (let index = 0; index < -difference; index += 1) {
                        pass.releases.push({ set, value })
                    }
                }
                pass.dirty.add(set)
            }
        })
    }

    // A set holds its target while something needs it, and ends when nothing does. The hold starts and ends in a
    // microtask: a pass can run inside a write or a load of the target, where its subscribers must not change.
    private reconcile(set: KeySet) {
        if (set.total > 0) {
            if (set.hold === null) {
                queueMicrotask(() => {
                    if (!set.disposed && set.total > 0 && set.hold === null) {
                        set.hold = this.targetOf(set.spec.address)?.hold() ?? null
                    }
                })
            }
            return
        }
        if (set.valueOf.size > 0) {
            return
        }
        set.disposed = true
        set.recoveryError = null
        this.recovered(set)
        for (const waiter of [...set.waiters]) {
            waiter.resolve(Promise.resolve())
        }
        if (this.sets.get(set.key) === set) {
            this.sets.delete(set.key)
        }
        set.sub?.end()
        set.sub = null
        if (set.failure !== null) {
            this.targetOf(set.spec.address)?.report(set.failure, false)
        }
        const hold = set.hold
        set.hold = null
        if (hold !== null) {
            queueMicrotask(hold)
        }
    }
}
