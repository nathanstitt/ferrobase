// The build identity (README "What build.json holds"): `build` of `ferrobase:packages` and of `ferrobase:server`.
export interface BuildIdentity {
    readonly app: { readonly commit: string | null; readonly builtAt: number | null }
    readonly server: { readonly version: string }
    readonly packages: { readonly [name: string]: { readonly version: string; readonly commit: string | null } }
}
