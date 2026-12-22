// The declarations of `ferrobase:packages`, the module that lists the packages with client parts. The build supplies the
// module at run time; it does not exist on disk. The shell reads it and passes the list to the helpers of
// `@ferrobase/client/packages`.

declare module 'ferrobase:packages' {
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
        readonly mount: string | null
        readonly nav: PackageNav | null
        readonly settings: readonly PackageSettingsScreen[]
        readonly help: readonly PackageHelpTopic[]
    }
    export const packages: readonly ClientPackageEntry[]
    export default packages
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
