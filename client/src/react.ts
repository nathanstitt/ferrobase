// The provider and hooks that give a package the connection of the shell (4e ruling 26). No JSX, and no import but
// `react`: the module runs in a browser and in React Native.

import { createContext, createElement, type ReactElement, type ReactNode, useContext } from 'react'
import { createFerrobaseCollection, type FerrobaseCollection } from './registered.ts'
import type { Connection } from './connection.ts'
import { FerrobaseError } from './protocol.ts'
import type { CollectionHandle } from './schema.ts'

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

/** Makes the value; the shell calls it once for each user (its cache is a field of the value). */
export function createFerrobaseContext(connection: Connection, userId: string | null): FerrobaseContextValue {
    // `core` is a reserved package name, so a core collection's key never equals a package collection's.
    const cache = new Map<string, unknown>()
    return {
        connection,
        userId,
        collection<C extends CollectionHandle>(options: { package?: string; collection: C }): FerrobaseCollection<C> {
            const key = `${options.package ?? 'core'}/${options.collection.name}`
            const cached = cache.get(key)
            if (cached !== undefined) {
                // The key names the collection and its package, so the entry has the type of this call's handle.
                return cached as FerrobaseCollection<C>
            }
            const made = createFerrobaseCollection({ connection, ...options })
            cache.set(key, made)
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
