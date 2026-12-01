// `ferrobase:server` is a module that the server's build supplies to the hook files; it does not exist on disk.
declare module 'ferrobase:server' {
    import type { CollectionHandle, InferRow } from '@ferrobase/client/schema'

    /** The hooks of one collection. A hook gets the whole row with the defaults filled in and returns the row to store. */
    interface CollectionHooks<C extends CollectionHandle> {
        beforeCreate?: (row: InferRow<C>) => InferRow<C>
        /** `row` is the stored row with the update merged in; `old` is the stored row, with its `_version`. */
        beforeUpdate?: (row: InferRow<C>, old: InferRow<C> & { readonly _version: number }) => InferRow<C>
    }

    type Hooks<S extends { readonly collections: Record<string, CollectionHandle> }> = {
        [K in keyof S['collections']]?: CollectionHooks<S['collections'][K]>
    }

    /**
     * The hooks of a package, by the short name of each collection. Give the type of the package's
     * schema: `defineHooks<typeof schema>({...})` with `import type schema from './schema'`. A type-only
     * import is removed from the server bundle, so the builder is not part of it.
     */
    export function defineHooks<S extends { readonly collections: Record<string, CollectionHandle> }>(hooks: Hooks<S>): Hooks<S>
}
