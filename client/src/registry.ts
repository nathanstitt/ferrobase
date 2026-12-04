// The registry of collections for each connection (2b spec section 7.1). One collection can write into another
// only through the other's own sync callbacks, so a collection that `createFerrobaseCollection` makes registers
// a `FiledTarget` here, under its address; the expansions of every subscription of the connection file their
// rows through it.

import type { Connection } from './connection.ts'
import { type Cover, type NodeMirror, nodeCovers } from './expand.ts'
import type { CompiledCollection } from './schema.ts'
import type { CollectionWrite, SubsetRows } from './subset-rows.ts'

/** A collection that expanded rows can be filed into: a registered collection of the connection. */
export interface FiledTarget {
    /** The collection's address on the wire: `<package>/<name>`, or `<name>` for a core collection. */
    readonly address: string
    /** The compiled definition of the collection: the links that the paths of an expand follow. */
    readonly definition: CompiledCollection
    /**
     * Runs `compute` on the target's holder table and writes its result to the target's store in one
     * transaction; returns the store's receipt. Starts and holds the target's sync first when needed.
     * When the store throws, the holder table goes back to what it was, and the error is thrown again
     * (synchronously): no holder is ahead of the store, and no transaction stays open.
     */
    file(compute: (rows: SubsetRows) => CollectionWrite[]): Promise<void>
    /** Holds the target live (startSyncImmediate when idle, and a subscribeChanges hold); the result ends the hold. */
    hold(): () => void
    /**
     * Another collection of the same address replaced this one on the connection (a module hot reload made it
     * again): the target ends its hold and takes no more rows.
     */
    retire?(): void
}

/** A covered load of a target collection: it borrows the rows of a node (2b spec section 7.4). */
export interface Borrower {
    /** The field and the values that the load asks for. */
    readonly cover: Cover
    /** The node does not cover the load any more (its values changed, or it is not live, or it ended). Runs once. */
    lost(): void
}

/** The collections of one connection, by address, and the expanded nodes that file rows into each. */
export interface Registry {
    /**
     * Registers a collection. A second registration of one address replaces the first (module hot reload in
     * development makes a collection again): the old one retires, every subscription with a node into the address
     * asks for a fresh snapshot (which files into the new one), and `console.warn` says so, once for each address.
     */
    register(address: string, target: FiledTarget): void
    /** The registered collection of an address, or undefined. */
    target(address: string): FiledTarget | undefined
    /**
     * The nodes (of every subscription of the connection, from its load to its end) whose rows go into the
     * collection of `address`. A node's `live` says whether its rows are known to be complete now.
     */
    nodesTargeting(address: string): ReadonlySet<NodeMirror>
    /**
     * Adds a node to the nodes of its target collection. `onTargetCleanup` runs when that collection is cleaned
     * up, or replaced by another collection of its address, while the node is tracked (its filed rows are not in
     * the registered collection's store). `lend` takes one reference on the node's subscription for a covered load
     * and returns the function that gives it back. The result removes the node; a load that still borrows from it
     * loses its cover.
     */
    track(node: NodeMirror, onTargetCleanup: () => void, lend?: () => () => void): () => void
    /**
     * A covered load borrows the rows of a tracked node: takes one reference on the node's subscription and returns
     * the function that gives it back (and ends the loan; it runs once). Null for a node that is not tracked or has
     * no lender.
     */
    borrow(node: NodeMirror, borrower: Borrower): (() => void) | null
    /**
     * Checks the loans of these nodes: each borrower that the node no longer covers loses its loan (`lost`). A node
     * that waits for a fresh snapshot (`waiting`) keeps its borrowers until then. Then the watchers of the nodes'
     * collections run (`watchCovers`).
     */
    checkCovers(nodes: readonly NodeMirror[]): void
    /**
     * Runs `check` after each `checkCovers` of a node of the collection of `address`: a load whose promotion failed
     * can then borrow again. The result ends the watch.
     */
    watchCovers(address: string, check: () => void): () => void
    /** Tells the tracked nodes of the collection of `address` that its store was cleaned up or replaced. */
    cleanedUp(address: string): void
}

const NO_NODES: ReadonlySet<NodeMirror> = new Set()

// A tracked node: what runs when its target is cleaned up, its lender, and the covered loads that borrow from it.
interface Tracked {
    onTargetCleanup: () => void
    lend: (() => () => void) | undefined
    borrowers: Set<Borrower>
}

// Each borrower leaves the node before its `lost` runs, so that `lost` runs once, also when it borrows again.
function loseAll(entry: Tracked, lost: Borrower[]) {
    for (const borrower of lost) {
        if (entry.borrowers.delete(borrower)) {
            borrower.lost()
        }
    }
}

function newRegistry(): Registry {
    const targets = new Map<string, FiledTarget>()
    const nodes = new Map<string, Map<NodeMirror, Tracked>>()
    const warned = new Set<string>()
    const watchers = new Map<string, Set<() => void>>()
    const registry: Registry = {
        register(address, target) {
            const old = targets.get(address)
            targets.set(address, target)
            if (old === undefined) {
                return
            }
            // The client has no development flag: the warning comes always, once for each address.
            if (!warned.has(address)) {
                warned.add(address)
                console.warn(
                    `Ferrobase: a second createFerrobaseCollection for "${address}" on one connection replaced the first (as a module hot reload does). The old collection gets no more expanded rows.`
                )
            }
            old.retire?.()
            registry.cleanedUp(address)
        },
        target: (address) => targets.get(address),
        nodesTargeting(address) {
            const tracked = nodes.get(address)
            return tracked === undefined ? NO_NODES : new Set(tracked.keys())
        },
        track(node, onTargetCleanup, lend) {
            let tracked = nodes.get(node.collection)
            if (tracked === undefined) {
                tracked = new Map()
                nodes.set(node.collection, tracked)
            }
            const entry: Tracked = { onTargetCleanup, lend, borrowers: new Set() }
            tracked.set(node, entry)
            const own = tracked
            return () => {
                if (own.get(node) !== entry) {
                    return
                }
                own.delete(node)
                if (own.size === 0 && nodes.get(node.collection) === own) {
                    nodes.delete(node.collection)
                }
                loseAll(entry, [...entry.borrowers])
            }
        },
        borrow(node, borrower) {
            const entry = nodes.get(node.collection)?.get(node)
            if (entry?.lend === undefined) {
                return null
            }
            const giveBack = entry.lend()
            entry.borrowers.add(borrower)
            let returned = false
            return () => {
                if (returned) {
                    return
                }
                returned = true
                entry.borrowers.delete(borrower)
                giveBack()
            }
        },
        checkCovers(checked) {
            for (const node of checked) {
                const entry = nodes.get(node.collection)?.get(node)
                if (entry !== undefined && !node.waiting) {
                    loseAll(
                        entry,
                        [...entry.borrowers].filter((borrower) => !nodeCovers(node, borrower.cover))
                    )
                }
            }
            for (const address of new Set(checked.map((node) => node.collection))) {
                for (const check of [...(watchers.get(address) ?? [])]) {
                    check()
                }
            }
        },
        watchCovers(address, check) {
            let set = watchers.get(address)
            if (set === undefined) {
                set = new Set()
                watchers.set(address, set)
            }
            set.add(check)
            const own = set
            return () => {
                own.delete(check)
                if (own.size === 0 && watchers.get(address) === own) {
                    watchers.delete(address)
                }
            }
        },
        cleanedUp(address) {
            for (const entry of [...(nodes.get(address)?.values() ?? [])]) {
                entry.onTargetCleanup()
            }
        },
    }
    return registry
}

const registries = new WeakMap<Connection, Registry>()

/** The registry of a connection; it is made at the first call. */
export function registryOf(connection: Connection): Registry {
    let registry = registries.get(connection)
    if (registry === undefined) {
        registry = newRegistry()
        registries.set(connection, registry)
    }
    return registry
}
