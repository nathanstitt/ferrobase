/** The net change of a key set since the last flush: the values to add on the server and the values to remove. */
export interface KeyChange {
    add: string[]
    remove: string[]
}

// The state of one value. An entry is never changed in place: a change puts a new entry, so that the journal can
// put the old one back.
interface Entry {
    // How many things need the value now.
    readonly count: number
    // The server has the value: a flush gave it as `add`, and no flush gave it as `remove` since.
    readonly server: boolean
    // The number of the frame that last added the value (`sent`), while the server has it.
    readonly n: number | undefined
    // The answer of the frame `n` arrived.
    readonly live: boolean
}

function checkValue(value: string) {
    if (typeof value !== 'string' || value === '') {
        throw new Error('a key value must be a text that is not empty')
    }
}

/**
 * The ledger of one key set (spec section 11.2): for each value, how many things need it, and whether the server
 * has it and has answered it. It is synchronous: every method gives its result from the counts at the moment it
 * runs. It sends nothing itself: the caller writes the frames that `flush` and `clear` ask for.
 */
export class KeyLedger {
    private readonly entries = new Map<string, Entry>()
    private readonly seqs = new Map<string, number>()
    // The highest number given to `sent`.
    private lastSent = 0
    // While `journal` runs: the inverse of each change, in order.
    private log: (() => void)[] | null = null

    /** Something needs the value: its count goes up by 1. */
    need(value: string): void {
        checkValue(value)
        const entry = this.entries.get(value)
        this.put(value, entry ? { ...entry, count: entry.count + 1 } : { count: 1, server: false, n: undefined, live: false })
    }

    /** Something no longer needs the value: its count goes down by 1. A value with count 0 is an error. */
    release(value: string): void {
        checkValue(value)
        const entry = this.entries.get(value)
        if (!entry || entry.count === 0) {
            throw new Error('release of a key value that nothing needs')
        }
        this.put(value, { ...entry, count: entry.count - 1 })
    }

    /**
     * The net change since the last flush: `add` has each value that something needs and that the server does
     * not have; `remove` has each value that nothing needs and that the server has. A value that went from 0 to 1
     * and back to 0, or from 1 to 0 and back to 1, between two flushes is in neither list. After the flush the
     * ledger takes the change as done: the server has the added values, and not the removed ones.
     */
    flush(): KeyChange {
        const change: KeyChange = { add: [], remove: [] }
        for (const [value, entry] of [...this.entries]) {
            if (entry.count > 0 && !entry.server) {
                change.add.push(value)
                this.put(value, { ...entry, server: true, n: undefined, live: false })
            } else if (entry.count === 0 && entry.server) {
                change.remove.push(value)
                this.put(value, { ...entry, server: false, n: undefined, live: false })
            }
        }
        return change
    }

    /**
     * The caller wrote a `sub` or a `keys` frame with the number `n` that adds these values (values that a flush
     * gave as `add`). The numbers rise: `n` must be higher than every number given before, also before a `reset`.
     */
    sent(values: readonly string[], n: number): void {
        values.forEach(checkValue)
        if (!(n > this.lastSent)) {
            throw new Error('the number of a key frame must be higher than the number of the frame before it')
        }
        // Every value is checked before the first change, so that an error changes nothing.
        const checked = values.map((value) => {
            const entry = this.entries.get(value)
            if (!entry?.server) {
                throw new Error('sent of a key value that no flush gave as add')
            }
            return { value, entry }
        })
        for (const { value, entry } of checked) {
            this.put(value, { ...entry, n, live: false })
        }
        const before = this.lastSent
        this.lastSent = n
        this.undo(() => {
            this.lastSent = before
        })
    }

    /**
     * An answer arrived for the frame `n`. It gives the values, of those given, that the frame `n` added last and
     * that the server still has: these are now live. For every other value the answer is old (spec section 11.2,
     * "An old answer"): the caller drops its rows.
     */
    answered(values: readonly string[], n: number): string[] {
        values.forEach(checkValue)
        const current: string[] = []
        for (const value of values) {
            const entry = this.entries.get(value)
            if (entry?.server && entry.n === n) {
                current.push(value)
                if (!entry.live) {
                    this.put(value, { ...entry, live: true })
                }
            }
        }
        return current
    }

    /** How many things need the value now. */
    count(value: string): number {
        checkValue(value)
        return this.entries.get(value)?.count ?? 0
    }

    /** The answer of the frame that last added the value arrived, and the server still has the value. */
    isLive(value: string): boolean {
        checkValue(value)
        return this.entries.get(value)?.live === true
    }

    /** A frame with the number `seq` carried the related rows of the value. */
    prefetched(value: string, seq: number): void {
        checkValue(value)
        this.putSeq(value, seq)
    }

    /** The `seq` of the last `prefetched` of the value, or `undefined`; the ledger forgets it. */
    takePrefetched(value: string): number | undefined {
        checkValue(value)
        const seq = this.seqs.get(value)
        if (seq !== undefined) {
            this.putSeq(value, undefined)
        }
        return seq
    }

    /**
     * The socket was replaced: no value is live and the server has no value; the counts and the prefetched
     * numbers stay. The next flush gives every value that something needs as `add`.
     */
    reset(): void {
        for (const [value, entry] of [...this.entries]) {
            this.put(value, { count: entry.count, server: false, n: undefined, live: false })
        }
    }

    /**
     * A new key subscription takes the place of one that the server ended: as `reset`, and its frame numbers start
     * again, so `sent` takes any number above 0.
     */
    restart(): void {
        this.reset()
        const before = this.lastSent
        this.lastSent = 0
        this.undo(() => {
            this.lastSent = before
        })
    }

    /** A `ready` that is not resumed: the prefetched numbers are of another session, and go. */
    forgetPrefetched(): void {
        for (const value of [...this.seqs.keys()]) {
            this.putSeq(value, undefined)
        }
    }

    /**
     * The sync's cleanup: every count goes to 0 and the prefetched numbers go. The change removes each value that
     * the server has; after it, the ledger is empty.
     */
    clear(): KeyChange {
        const remove: string[] = []
        for (const [value, entry] of [...this.entries]) {
            if (entry.server) {
                remove.push(value)
            }
            this.put(value, undefined)
        }
        for (const value of [...this.seqs.keys()]) {
            this.putSeq(value, undefined)
        }
        return { add: [], remove }
    }

    /**
     * Runs `run`. When `run` throws, every change that it made to the ledger (counts, sent, live, prefetched) is
     * undone and the error is thrown again. A nested call joins the outer journal: its changes are undone also
     * when the outer run throws later.
     */
    journal<T>(run: () => T): T {
        const outer = this.log
        const log = outer ?? []
        const mark = log.length
        this.log = log
        try {
            return run()
        } catch (error) {
            for (const undo of log.splice(mark).reverse()) {
                undo()
            }
            throw error
        } finally {
            this.log = outer
        }
    }

    private undo(inverse: () => void) {
        this.log?.push(inverse)
    }

    // Puts the entry; an entry that nothing needs and that the server does not have goes.
    private put(value: string, entry: Entry | undefined) {
        const old = this.entries.get(value)
        if (entry === undefined || (entry.count === 0 && !entry.server)) {
            this.entries.delete(value)
        } else {
            this.entries.set(value, entry)
        }
        this.undo(() => {
            if (old === undefined) {
                this.entries.delete(value)
            } else {
                this.entries.set(value, old)
            }
        })
    }

    private putSeq(value: string, seq: number | undefined) {
        const old = this.seqs.get(value)
        if (seq === undefined) {
            this.seqs.delete(value)
        } else {
            this.seqs.set(value, seq)
        }
        this.undo(() => {
            if (old === undefined) {
                this.seqs.delete(value)
            } else {
                this.seqs.set(value, old)
            }
        })
    }
}
