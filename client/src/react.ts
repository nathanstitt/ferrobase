// The provider and hooks that give a package the connection of the shell (4e ruling 26). No JSX, and no import but
// `react`: the module runs in a browser and in React Native.

import { createContext, createElement, type ReactElement, type ReactNode, useContext } from 'react'
import { createFerrobaseCollection, type FerrobaseCollection } from './registered.ts'
import type { Connection } from './connection.ts'
import { FerrobaseError } from './protocol.ts'
import type { CollectionHandle } from './schema.ts'

/** The name of the built-in schema (the server's `BUILTIN_PACKAGE`): no package has it. */
const BUILTIN_PACKAGE = 'ferrobase'

/** The value that the shell gives to its packages (ruling 26). */
export interface FerrobaseContextValue {
    readonly connection: Connection
    readonly userId: string | null
    /**
     * The collection `<package>/<name>` (or the core collection `<name>` with no `package`, ruling 57) of this value:
     * one instance for each (package, collection), made on first use.
     */
    collection<C extends CollectionHandle>(options: { package?: string; collection: C }): FerrobaseCollection<C>
}

/**
 * Makes the value; the shell calls it once for each user and each connection (its cache is a field of the value). The
 * value holds one connection: a shell that makes a new `Connection` (a reconnect with a new object, a reload after
 * 4005) makes a new value for it and gives that value to the provider.
 */
export function createFerrobaseContext(connection: Connection, userId: string | null): FerrobaseContextValue {
    // By handle, then by package: a second handle with the same name (another schema file, or a schema module that dev
    // evaluated again) gets its own collection, so each entry has the type of the handle that made it.
    const cache = new WeakMap<CollectionHandle, Map<string, unknown>>()
    return {
        connection,
        userId,
        collection<C extends CollectionHandle>(options: { package?: string; collection: C }): FerrobaseCollection<C> {
            // A built-in collection has no package (ruling 57); `ferrobase`, the name of the built-in schema, is a
            // reserved package name. `core` is a package name like any other.
            if (options.package === BUILTIN_PACKAGE) {
                throw new FerrobaseError('invalid_request', 'ferrobase is no package name: give no package for a built-in collection')
            }
            let byPackage = cache.get(options.collection)
            if (byPackage === undefined) {
                byPackage = new Map()
                cache.set(options.collection, byPackage)
            }
            const key = options.package ?? ''
            const cached = byPackage.get(key)
            if (cached !== undefined) {
                // The entry was made from this same handle object, so it has the type of this call's handle.
                return cached as FerrobaseCollection<C>
            }
            const made = createFerrobaseCollection({ connection, ...options })
            byPackage.set(key, made)
            return made
        },
    }
}

const FerrobaseContext = createContext<FerrobaseContextValue | null>(null)

/** Gives `value` to the routes and screens below it. */
export function FerrobaseProvider(props: { value: FerrobaseContextValue; children?: ReactNode }): ReactElement {
    return createElement(FerrobaseContext.Provider, { value: props.value }, props.children)
}

/** The value of the nearest provider; outside one it throws `FerrobaseError` with the code `ferrobase_provider_missing`. */
export function useFerrobase(): FerrobaseContextValue {
    const value = useContext(FerrobaseContext)
    if (value === null) {
        throw new FerrobaseError('ferrobase_provider_missing', 'useFerrobase needs a FerrobaseProvider above it')
    }
    return value
}

/** `useFerrobase().collection(options)`. */
export function useFerrobaseCollection<C extends CollectionHandle>(options: { package?: string; collection: C }): FerrobaseCollection<C> {
    return useFerrobase().collection(options)
}

/** The collections of one package, through the value of the nearest provider. */
export interface PackageBinding {
    /** The package name. */
    readonly name: string
    /** The collection `<name>/<collection.name>`: `useFerrobase().collection({ package: name, collection })`. */
    collection<C extends CollectionHandle>(collection: C): FerrobaseCollection<C>
}

/** The collections of the package `name`, bound once: a package names itself here, and each read goes to its own
 *  collections. */
export function usePackage(name: string): PackageBinding {
    const value = useFerrobase()
    return { name, collection: collection => value.collection({ package: name, collection }) }
}
