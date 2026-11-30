// `ferrobase:server` is a module that the server's build supplies to the hook files; it does not exist on disk.
declare module 'ferrobase:server' {
    type Row = Record<string, string | number | boolean | null>

    interface CollectionHooks {
        beforeCreate?: (row: Row) => Row
    }

    export function defineHooks<T extends Record<string, CollectionHooks>>(hooks: T): T
}
