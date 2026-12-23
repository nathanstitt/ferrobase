/** A setting of a package: the key `pkg.<name>.<key>` of the server (spec 5.2). */
export interface ConfigKeyDefinition {
    type: 'string' | 'int' | 'bool' | 'duration'
    default?: string | number | boolean
    description: string
}

/** A secret setting of a package. */
export interface SecretKeyDefinition {
    description: string
}

/** One entry for a slot: a module path of the package, or the path with its place (`order`, default 0). */
export type SlotEntryDefinition = string | { module: string; order?: number }

/**
 * The capability `sessions`. Each role of `start` must be in `auth.roles`, must not be a manager role and must not be
 * `auth.firstRole`; `create` must be one of `start`.
 */
export interface SessionsCapability {
    /** 1 to 16 roles. */
    start: string[]
    create?: string
    demo?: true | { maxStartsPerHour?: number }
}

/** The manifest of a package (spec 5). The server refuses a field that is not here. */
export interface ManifestDefinition {
    name: string
    version: string
    description: string
    peerVersions: { ferrobase: string } & Record<string, string>
    optionalPeers?: string[]
    /** The npm name of each peer that the server may install from npm. */
    peerSources?: Record<string, string>
    schema?: string
    migrations?: string
    server?: string
    seed?: string
    config?: Record<string, ConfigKeyDefinition>
    secrets?: Record<string, SecretKeyDefinition>
    capabilities?: {
        fetch?: string[]
        sql?: true
        listen?: string[]
        /** Sessions that a route of the package starts: the roles of `start`, the role of a new user, the demo start. */
        sessions?: SessionsCapability
    }
    /**
     * Additions to the Content Security Policy of the app HTML. `connectSrc`: at most 16 origins
     * (`https://api.example.com`, `wss://push.example.com:8443`) that join `connect-src`. Each origin is https, wss,
     * http or ws, a host and an optional port, with no path and no `*`. Use https and wss in production.
     */
    csp?: { connectSrc?: string[] }
    client?: {
        /** The directory of the routes. Default `routes` when the directory exists. */
        routes?: string
        /** The directory of the public routes: pages that open with no session. No default: name it to use it. */
        publicRoutes?: string
        nav?: { label: string; icon: string; order: number }
        settings?: { id: string; label: string; component: string }[]
        /** The directory of the help topics. Default `help` when the directory exists. */
        help?: string
        /** Help tokens by name; the value is a `string` key of this package's `config`. */
        helpTokens?: Record<string, { setting: string }>
        /** The slots that this package declares: `<path>#<Type>` by slot name. The slot is `<package>.<name>`. */
        slotTypes?: Record<string, string>
        /** Entries for slots, by `<definer>.<name>`: one entry or a list of at most 16. */
        slots?: Record<string, SlotEntryDefinition | SlotEntryDefinition[]>
    }
    nativeModules?: string[]
    /**
     * The memory limit of the call of each route and `rpc.define` function of the package, in MiB: a whole number of at
     * least 1. Jobs, `after` hooks, registry functions, listeners and channel function rules keep the memory of a call.
     * Without it, a route call has the memory of a call (`--shared-call-memory-mb`, 16 MiB by default). The server
     * refuses an install or a change above `--call-memory-max-mb` (256 by default); a stored package above it gets that
     * maximum. A call with more memory takes more of the call places of its thread.
     */
    routeMemoryMb?: number
}

/** Gives the types of a manifest and returns it: the default export of `manifest.ts`. */
export function defineManifest(manifest: ManifestDefinition): ManifestDefinition {
    return manifest
}
