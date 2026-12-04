// Covered loads (2b spec section 7.4): the loads of one collection that the expansions of the connection answer
// from the store. A covered load sends no `sub`; it holds one reference on the covering subscription, so that the
// rows cannot leave while the load needs them. When it loses its cover, another live node covers it, or it is
// promoted to a server subscription of its own; its reference on the old subscription goes only after the new
// subscription's answer, so that rows that the old one still holds do not leave before it.

import type { LoadSubsetOptions } from '@tanstack/db'
import { type Cover, coveringNode, coverOf } from './expand.ts'
import { FerrobaseError } from './protocol.ts'
import type { Registry } from './registry.ts'

/** What the covered loads of a collection need from its adapter. */
export interface CoverHooks {
    /** The address of the collection. */
    readonly address: string
    readonly registry: Registry
    /**
     * True when another collection of the address replaced this one (a module hot reload): the nodes file into the
     * new collection's store, so they cover no load of this one.
     */
    retired(): boolean
    /** Starts the load as if no node covered it (a server subscription); rejects when it cannot. */
    promote(options: LoadSubsetOptions): Promise<void>
    /** Puts an error in the collection's health (a promotion that failed: nothing else learns of it). */
    reportError(error: FerrobaseError): void
    /** Takes the error out of the collection's health again. */
    reportHealthy(error: FerrobaseError): void
    /**
     * Turns the server subscriptions of loads that a live node now covers into loans (`adopt`), after the covers of
     * the collection changed.
     */
    demote(): void
}

// One covered load. `giveBack` gives its reference on the covering subscription back (it runs once).
interface Loan {
    readonly options: LoadSubsetOptions
    readonly cover: Cover
    giveBack: () => void
    // A promotion that failed: the old rows stay (stale) until the unload, with the error in the health.
    failure: FerrobaseError | null
    // The load lost its cover and its promotion runs (or failed): it is not promoted a second time.
    promoting: boolean
}

/** The covered loads of one collection, by the exact options object that core gives back to `unloadSubset`. */
export class CoveredLoads {
    private readonly loans = new Map<LoadSubsetOptions, Loan>()
    private readonly unwatch: () => void

    constructor(private readonly hooks: CoverHooks) {
        this.unwatch = hooks.registry.watchCovers(hooks.address, () => {
            this.retry()
            this.hooks.demote()
        })
    }

    /**
     * Covers a load that holds a server subscription of its own (it was not covered when it came), when a live node
     * now holds every row that it can select: takes one reference on the node's subscription and returns true. The
     * caller then gives back the load's own subscription; the node's holder keeps the rows in the store meanwhile.
     */
    adopt(options: LoadSubsetOptions): boolean {
        if (this.loans.has(options)) {
            return false
        }
        const cover = coverOf(options)
        return cover !== null && this.borrow(options, cover)
    }

    /**
     * Covers a load when a live node of the connection holds every row that it can select: takes one reference on
     * the node's subscription and returns true. Returns false for a load that no node covers.
     */
    cover(options: LoadSubsetOptions): boolean {
        const cover = coverOf(options)
        return cover !== null && this.borrow(options, cover)
    }

    /** Gives back what the load of these options holds. A second call, and the options of another load, do nothing. */
    unload(options: LoadSubsetOptions) {
        const loan = this.loans.get(options)
        if (loan === undefined) {
            return
        }
        this.loans.delete(options)
        loan.giveBack()
        if (loan.failure !== null) {
            this.hooks.reportHealthy(loan.failure)
        }
    }

    /** The collection's sync ends: every reference goes back, and no load is promoted. */
    clear() {
        this.unwatch()
        const loans = [...this.loans.values()]
        this.loans.clear()
        for (const loan of loans) {
            loan.giveBack()
        }
    }

    // A load whose promotion failed holds its old reference (stale rows) with the error in the health. When a live
    // node covers it again, it borrows from that node: the old reference goes back and the error clears.
    // A collection that a hot reload replaced: its covered loads lose their cover (the nodes file into the new
    // collection), each is promoted to a subscription into this collection's own store.
    private retry() {
        if (this.hooks.retired()) {
            for (const loan of [...this.loans.values()]) {
                this.lost(loan)
            }
            return
        }
        for (const loan of [...this.loans.values()]) {
            const failure = loan.failure
            if (failure === null || this.loans.get(loan.options) !== loan) {
                continue
            }
            if (this.borrow(loan.options, loan.cover)) {
                loan.giveBack()
                this.hooks.reportHealthy(failure)
            }
        }
    }

    private borrow(options: LoadSubsetOptions, cover: Cover): boolean {
        if (this.hooks.retired()) {
            return false
        }
        const node = coveringNode(cover, this.hooks.registry.nodesTargeting(this.hooks.address))
        if (node === null) {
            return false
        }
        const loan: Loan = { options, cover, giveBack: () => {}, failure: null, promoting: false }
        const giveBack = this.hooks.registry.borrow(node, { cover, lost: () => this.lost(loan) })
        if (giveBack === null) {
            return false
        }
        loan.giveBack = giveBack
        this.loans.set(options, loan)
        return true
    }

    // The node does not cover the load any more. Another live node can; else the load gets its own subscription.
    private lost(loan: Loan) {
        if (this.loans.get(loan.options) !== loan || loan.promoting) {
            return
        }
        loan.promoting = true
        if (this.borrow(loan.options, loan.cover)) {
            loan.giveBack()
            return
        }
        let promoted: Promise<void>
        try {
            promoted = this.hooks.promote(loan.options)
        } catch (error) {
            promoted = Promise.reject(error)
        }
        promoted.then(
            () => {
                if (this.loans.get(loan.options) === loan) {
                    this.loans.delete(loan.options)
                }
                loan.giveBack()
            },
            (error: unknown) => {
                if (this.loans.get(loan.options) !== loan) {
                    return
                }
                // Nothing waits for this load's promise any more (it returned `true`): the error goes to the
                // health, and the old rows stay until the unload, as 2a keeps the rows of a failed subscription.
                loan.failure = error instanceof FerrobaseError ? error : new FerrobaseError('handler_failed', String(error))
                this.hooks.reportError(loan.failure)
            }
        )
    }
}
