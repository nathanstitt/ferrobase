// The registry of collections for each connection (2b spec sections 7.1 and 11). One collection can write into
// another only through the other's own sync callbacks, so a collection that `createFerrobaseCollection` makes
// registers a `FiledTarget` here, under its address; the key sets of the connection (filing.ts) file their rows
// through it.

import { type Connection, queueLinkOf } from './connection.ts'
import { Filing, type FilingTarget } from './filing.ts'
import { createRestorer, type MutationCollection } from './restore.ts'

/** A collection that related rows can be filed into: a registered collection of the connection. */
export interface FiledTarget extends FilingTarget {
    /** The collection's address on the wire: `<package>/<name>`, or `<name>` for a core collection. */
    readonly address: string
    /**
     * Another collection of the same address replaced this one on the connection (a module hot reload made it
     * again): the target ends its hold and takes no more rows.
     */
    retire?(): void
    /** The TanStack DB collection of the target, for the restore. */
    collection?(): MutationCollection
}

/** The collections of one connection, by address, and the key sets that file rows into them. */
export interface Registry {
    /**
     * Registers a collection. A second registration of one address replaces the first (module hot reload in
     * development makes a collection again): the old one retires, every key set of the address asks the server for
     * its rows again (which go into the new one), and `console.warn` says so, once for each address.
     */
    register(address: string, target: FiledTarget): void
    /** The registered collection of an address, or undefined. */
    target(address: string): FiledTarget | undefined
    /** The key sets and the passes of the connection. */
    readonly filing: Filing
    /** Tells the key sets of the collection of `address` that its store was cleaned up or replaced. */
    cleanedUp(address: string): void
}

function newRegistry(connection: Connection): Registry {
    const targets = new Map<string, FiledTarget>()
    const warned = new Set<string>()
    const filing = new Filing(connection, (address) => targets.get(address))
    // With a queue, the restored writes of the connection show on the registered collections (2c spec section 9).
    const link = queueLinkOf(connection)
    const restorer = link === undefined ? null : createRestorer(link, (address) => targets.get(address)?.collection?.())
    const registry: Registry = {
        register(address, target) {
            const old = targets.get(address)
            targets.set(address, target)
            restorer?.registered(address)
            if (old === undefined) {
                return
            }
            // The client has no development flag: the warning comes always, once for each address.
            if (!warned.has(address)) {
                warned.add(address)
                console.warn(
                    `Ferrobase: a second createFerrobaseCollection for "${address}" on one connection replaced the first (as a module hot reload does). The old collection gets no more related rows.`
                )
            }
            old.retire?.()
            registry.cleanedUp(address)
        },
        target: (address) => targets.get(address),
        filing,
        cleanedUp(address) {
            filing.targetCleanedUp(address)
        },
    }
    return registry
}

const registries = new WeakMap<Connection, Registry>()

/** The registry of a connection; it is made at the first call. */
export function registryOf(connection: Connection): Registry {
    let registry = registries.get(connection)
    if (registry === undefined) {
        registry = newRegistry(connection)
        registries.set(connection, registry)
    }
    return registry
}
