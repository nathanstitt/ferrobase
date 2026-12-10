// The collections that `createFerrobaseCollection` makes (2b spec sections 7.1 and 7.6): registered on their
// connection, so that the key sets of the connection can file related rows into them, and with the views of
// `fetchRelations`.

import { type Collection, createCollection, type NonSingleResult, type UtilsRecord } from '@tanstack/db'
import { type AdapterLinks, adapterConfig, addressOf, type FerrobaseCollectionOptions, type FerrobaseRow, normalizePaths, type RowSchema } from './collection.ts'
import { FerrobaseError } from './protocol.ts'
import { registryOf } from './registry.ts'
import type { CollectionHandle, ExpandPath, InferInsert } from './schema.ts'

/**
 * A collection that `createFerrobaseCollection` makes: a TanStack DB collection of the rows of one Ferrobase
 * collection, registered on its connection, so that the expansions of other collections can file rows into it.
 */
export type FerrobaseCollection<C extends CollectionHandle> = Collection<FerrobaseRow<C>, string, UtilsRecord, RowSchema<C>, InferInsert<C>> &
    NonSingleResult & {
        /**
         * A view of the collection whose loads also send these expand paths (2b spec section 7.6). It shares the
         * collection's store, subsets and writes; a live query that reads from it (`q.from({ note: view })`)
         * asks the server for the related rows of each path, which go into their own registered collections.
         * The same set of paths gives the same view; a view of no new path is the collection itself.
         */
        fetchRelations<const P extends readonly ExpandPath<C>[]>(...paths: P): FerrobaseCollection<C>
    }

/**
 * Makes the TanStack DB collection of one Ferrobase collection (`createCollection(ferrobaseCollection(options))`)
 * and registers it on its connection under its address, so that it can receive the expanded rows of other
 * collections' subscriptions; it gets `fetchRelations`. When the connection has a collection of that address
 * already (a module hot reload made it again), the new one replaces it in the registry: see `Registry.register`.
 *
 * @example
 * export const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
 * export const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes, alwaysFetchRelations: ['author'] })
 */
export function createFerrobaseCollection<C extends CollectionHandle>(options: FerrobaseCollectionOptions<C>): FerrobaseCollection<C> {
    const address = addressOf(options)
    const links: AdapterLinks = { tags: new WeakMap(), subscribing: undefined, running: null, cleaning: false, retired: false }
    // Set below, before the collection is registered: no expansion can file a row here before.
    let made: FerrobaseCollection<C> | null = null
    const made$ = (): FerrobaseCollection<C> => {
        if (made === null) {
            throw new FerrobaseError('handler_failed', `The collection "${address}" is not made yet`)
        }
        return made
    }
    let holds = 0
    let hold: { unsubscribe(): void } | null = null

    // For a concrete handle, `createCollection` of these options gives exactly this type (the tests check it); for
    // the generic `C` TypeScript cannot reduce `InferSchemaOutput<RowSchema<C>>`, so the overload is named here.
    const create = createCollection as unknown as (
        config: ReturnType<typeof adapterConfig<C>>
    ) => Collection<FerrobaseRow<C>, string, UtilsRecord, RowSchema<C>, InferInsert<C>> & NonSingleResult
    const base = create(adapterConfig(options, links))
    const alwaysFetch = normalizePaths(options.alwaysFetchRelations ?? [])

    // A subscription of a view is tagged with the view's paths; one of the collection itself with none. The tag
    // of the view whose `subscribeChanges` runs now is the fallback of a load that runs inside it (fact X3).
    const ownSubscribe = base.subscribeChanges.bind(base)
    function subscribeTagged(paths: readonly string[], args: Parameters<typeof ownSubscribe>) {
        const outer = links.subscribing
        links.subscribing = paths
        try {
            const subscription = ownSubscribe(...args)
            links.tags.set(subscription, paths)
            return subscription
        } finally {
            links.subscribing = outer
        }
    }

    const views = new Map<string, FerrobaseCollection<C>>()
    function viewFor(paths: readonly string[]): FerrobaseCollection<C> {
        const collection = made$()
        const all = normalizePaths([...alwaysFetch, ...paths])
        if (all.every((path) => alwaysFetch.includes(path))) {
            return collection
        }
        const key = all.join(',')
        const cached = views.get(key)
        if (cached) {
            return cached
        }
        const view: FerrobaseCollection<C> = Object.create(collection)
        Object.defineProperties(view, {
            // Enumerable, as the collection's own `id`: TanStack DB hashes a value that holds a view by its
            // enumerable fields (it registers only the collection itself as an opaque handle, with
            // `registerOpaqueHash` of `@tanstack/db-ivm`, which `@tanstack/db` does not export), so two views of
            // other paths never hash the same.
            id: { value: `${collection.id}?expand=${key}`, enumerable: true },
            subscribeChanges: { value: (...args: Parameters<typeof ownSubscribe>) => subscribeTagged(all, args) },
            fetchRelations: { value: (...more: readonly string[]) => viewFor([...all, ...more]) },
        })
        views.set(key, view)
        return view
    }
    Object.defineProperties(base, {
        // Tagged with no path: a later load of such a subscription that runs inside a view's `subscribeChanges`
        // must not take the view's paths.
        subscribeChanges: { value: (...args: Parameters<typeof ownSubscribe>) => subscribeTagged([], args) },
        fetchRelations: { value: (...paths: readonly string[]) => viewFor(paths) },
    })
    made = base as FerrobaseCollection<C>
    // Registered last: a registration that replaces an older collection moves the holds to this one at once.
    registryOf(options.connection).register(address, {
        address,
        definition: options.collection.compiled,
        file(compute) {
            // The store and the holder table are being dropped: the rows go with them. A retired collection takes nothing.
            if (links.cleaning || links.retired) {
                return Promise.resolve()
            }
            if (links.running === null) {
                made$().startSyncImmediate()
            }
            const running = links.running
            if (running === null) {
                throw new FerrobaseError('handler_failed', `The collection "${address}" did not start its sync, so it cannot take expanded rows`)
            }
            return running.apply(() => compute(running.held))
        },
        hold() {
            if (links.retired) {
                return () => {}
            }
            holds += 1
            if (holds === 1) {
                const collection = made$()
                collection.startSyncImmediate()
                hold = collection.subscribeChanges(() => {}, { includeInitialState: false })
            }
            let ended = false
            return () => {
                if (ended) {
                    return
                }
                ended = true
                holds -= 1
                if (holds === 0) {
                    hold?.unsubscribe()
                    hold = null
                }
            }
        },
        stored(id) {
            return links.running?.stored(id)
        },
        report(error, failing) {
            links.running?.report(error, failing)
        },
        rows() {
            return links.running?.held
        },
        collection: () => made$(),
        retire() {
            links.retired = true
            hold?.unsubscribe()
            hold = null
        },
    })
    return made
}
