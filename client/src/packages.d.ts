// The declarations of `ferrobase:packages`, the module that lists the packages with client parts. The build supplies the
// module at run time; it does not exist on disk. The shell reads it and passes the list to the helpers of
// `@ferrobase/client/packages`.

declare module 'ferrobase:packages' {
    import type { BuildIdentity } from '@ferrobase/client/build-identity'
    export type { BuildIdentity }
    /** The build identity: the same value as `build` of `build.json`. Frozen. */
    export const build: BuildIdentity
    /** An app widens this to give the type of a settings component: `interface ClientTypes { settingsComponent: ComponentType }`. */
    export interface ClientTypes {}
    type SettingsComponent = ClientTypes extends { settingsComponent: infer C } ? C : unknown
    export interface PackageNav {
        readonly label: string
        readonly icon: string
        readonly order: number
    }
    export interface PackageSettingsScreen {
        readonly id: string
        readonly label: string
        load(): Promise<{ default: SettingsComponent }>
    }
    /** One help topic module: its body and its images (an asset: a URL on web, an asset id on native). */
    export interface HelpModule {
        readonly default: string
        readonly images: Readonly<Record<string, string | number>>
    }
    export interface PackageHelpTopic {
        /** `<package>:<topic>`. */
        readonly id: string
        readonly topic: string
        readonly title: string
        readonly summary: string
        readonly tags: readonly string[]
        readonly order: number | null
        /** `pkg.<p>.<key>` or `!pkg.<p>.<key>` (ruling 29), or null. */
        readonly hiddenWhen: string | null
        load(): Promise<HelpModule>
    }
    export interface ClientPackageEntry {
        readonly name: string
        readonly version: string
        /** The path of the package's `routes` (`/a/notes` with `ferrobase.packageRoutes.dir` `a/(app)`), or null. */
        readonly mount: string | null
        /** The path of the package's `publicRoutes` (`/p/notes` with `ferrobase.packageRoutes.publicDir` `p`), or null. */
        readonly publicMount: string | null
        readonly nav: PackageNav | null
        readonly settings: readonly PackageSettingsScreen[]
        readonly help: readonly PackageHelpTopic[]
    }
    export const packages: readonly ClientPackageEntry[]
    export default packages
    /** The type of each slot, by `<package>.<name>`. The `ferrobase-slots.ts` files of `ferrobase types` add the slots. */
    export interface SlotTypes {}
    /** One entry of a slot (spec 14.5). `load()` gives its module, as a settings screen does. */
    export interface SlotEntry<T> {
        readonly slot: string
        readonly package: string
        readonly order: number
        load(): Promise<{ default: T }>
    }
    /** The entries of each slot of an installed package, by `<package>.<name>`. */
    export const slots: Readonly<Record<string, readonly SlotEntry<unknown>[]>>
    /** The entries of the slot `name`, or an empty list when no installed package declares it. */
    export function slot<K extends string>(name: K): readonly SlotEntry<K extends keyof SlotTypes ? SlotTypes[K] : unknown>[]
}

// The declarations of `ferrobase:packages/schemas` (spec 14.5): the default export of the `schema` module of each package
// with a client part, by package name. Pass `schemas` to `createFerrobaseContext` of `@ferrobase/client/react` for
// `collectionByName`. Server code cannot import it.
declare module 'ferrobase:packages/schemas' {
    import type { CompiledSchema, CollectionHandle } from '@ferrobase/client/schema'

    /** A schema of a package: read a collection from `collections`, never from the schema object itself. */
    export interface PackageSchema {
        readonly compiled: CompiledSchema
        readonly collections: Readonly<Record<string, CollectionHandle>>
    }
    export const schemas: Readonly<Record<string, PackageSchema>>
    export default schemas
}
