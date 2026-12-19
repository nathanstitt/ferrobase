// The types of the functions that a package defines with `rpc.define` (`ferrobase:server`) and that a client calls by name.
//
// `rpc.define` returns an `RpcFunction`: a value of the server that carries the name, the type of the arguments and the type
// of the result of the function. It has no members at run time beyond `name`. The generated `ferrobase-rpc.ts` of a package
// (`ferrobase types`) collects the functions of the package into an `RpcMap`, and the client types its `call()` over it.

/**
 * What `rpc.define` returns: the name of the function, and (as types only) its arguments and its result. The two optional
 * members are never set; they only carry the types, so a handler with other types is another type.
 */
export interface RpcFunction<Name extends string, Args, Result> {
    readonly name: Name
    readonly __args?: Args
    readonly __result?: Result
}

/** The arguments and the result of one function, as the map of the functions of a package holds them. */
export interface RpcEntry<Args = unknown, Result = unknown> {
    readonly args: Args
    readonly result: Result
}

/** The type of the arguments of an `RpcFunction`. */
export type RpcArgs<F> = F extends RpcFunction<string, infer Args, unknown> ? Args : never

/** The type of the result of an `RpcFunction`. */
export type RpcResult<F> = F extends RpcFunction<string, unknown, infer Result> ? Result : never

/**
 * The map from the name of each `RpcFunction` member of the module (or object) `M` to its arguments and its result:
 * `RpcMap<typeof import('./server/rpc.ts')>` is `{ 'notes.add': { args: …; result: … }; 'notes.remove': { … } }`.
 * A member that is not an `RpcFunction` is left out.
 */
export type RpcMap<M> = {
    readonly [K in keyof M as M[K] extends RpcFunction<infer N, unknown, unknown> ? N : never]: M[K] extends RpcFunction<
        string,
        infer A,
        infer R
    >
        ? RpcEntry<A, R>
        : never
}

/** The map of a client that knows no function: any name is allowed, and the arguments and the result are `unknown`. */
export type UnknownRpc = { readonly [name: string]: RpcEntry }
