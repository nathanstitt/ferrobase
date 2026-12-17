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
    capabilities?: { fetch?: string[]; sql?: true; listen?: string[] }
    client?: {
        routes?: string
        nav?: { label: string; icon: string; order: number }
        settings?: { id: string; label: string; component: string }[]
        help?: string
    }
    nativeModules?: string[]
}

/** Gives the types of a manifest and returns it: the default export of `manifest.ts`. */
export function defineManifest(manifest: ManifestDefinition): ManifestDefinition {
    return manifest
}
