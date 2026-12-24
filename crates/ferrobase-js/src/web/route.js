// Route calls (plan 3b, Task 12): the `Request` of a route, its `ctx`, and the answer of its `Response`.
//
// A route call gets `{ request, params, route, user, client }` from Rust. The body of the request is the incoming stream that
// the input names (a number), or none. The `Response` that the route returns goes to Rust with one `respond` request:
// the status, the headers, and the body (none, bytes, or a stream that this half then writes with `body.write`).

/** The functions of the `db` of the context, which a call with no caller cannot use. */
const DB_FUNCTIONS = ObjectFreeze(['get', 'find', 'aggregate', 'create', 'update', 'delete', 'batch', 'sql', 'read', 'as', 'transaction'])

const NO_CALLER_DB = 'a public route with no caller has no ctx.db; check the token or the code, then use ctx.admin.db'

/** The `db` of a route with no caller: each function throws `unavailable_here`. */
const noCallerDb = (() => {
    const db = {}
    for (let i = 0; i < DB_FUNCTIONS.length; i++) {
        const name = `ctx.db.${DB_FUNCTIONS[i]}`
        defineValue(db, DB_FUNCTIONS[i], () => {
            throw unavailable(name, NO_CALLER_DB)
        })
    }
    return ObjectFreeze(db)
})()

/** The `Request` of a route call, from the `{ method, url, headers, body }` of its input. */
function routeRequest(init) {
    // The options have no prototype: a property that the app put on `Object.prototype` is not an option.
    const request = new Request(init.url, { __proto__: null, method: init.method })
    const headers = newHeaders(undefined, 'request')
    const state = WeakMapGet(headerStates, headers)
    for (let i = 0; i < init.headers.length; i++) addHeader(state, init.headers[i][0], init.headers[i][1])
    WeakMapGet(requestStates, request).headers = headers
    const holder = WeakMapGet(bodyHolders, request)
    holder.headers = headers
    if (init.body !== null) holder.body = { stream: incomingStream(init.body), bytes: null, used: false }
    return request
}

/** Sends the `respond` request with the bytes of the body (or `undefined`); the answer object. */
async function respondRequest(fields, bytes) {
    const request = sideRequest('respond', newSideHandle(), fields)
    const pair = await native.requestBytes(JSONStringify(request), bytes)
    const answer = JSONParse(pair[0])
    if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
    return answer
}

/**
 * Gives Rust the answer of the route: `value` must be a `Response` whose body was not read. A body in memory goes with the
 * request; a stream goes after it, piped into the stream of Rust (the end of the stream is the end of the answer; any
 * failure cuts it).
 */
async function routeRespond(value) {
    const state = value !== null && typeof value === 'object' ? WeakMapGet(responseStates, value) : undefined
    if (state === undefined) throw new TypeErrorConstructor('a route must return a Response')
    if (state.status === 0) throw new TypeErrorConstructor('a route must return a Response, not Response.error(), which is a network error')
    const record = WeakMapGet(bodyHolders, value).body
    if (isUsed(record)) throw new TypeErrorConstructor('a route must return a Response whose body was not read')
    const fields = { status: state.status, headers: headerLines(state.headers), body: 'none' }
    if (record.stream === null && record.bytes === null) {
        await respondRequest(fields, undefined)
    } else if (record.stream === null) {
        fields.body = 'bytes'
        record.used = true
        await respondRequest(fields, record.bytes)
    } else {
        fields.body = 'stream'
        const stream = record.stream
        const answer = await respondRequest(fields, undefined)
        record.used = true
        await pipeToOutgoing(streamState(stream, 'respond'), answer.stream)
    }
}

/**
 * The part of the context that a route and an RPC function share: `user`, `db` and `admin`. The user that the app sees can
 * be changed by the app; the `db` of the context keeps its own copy. The `db` of `ctx.admin` has full authority; both
 * views ask through the natives of the package of the function.
 */
function callerContext(P, inputUser) {
    const user = inputUser === null ? null : { id: inputUser.id, role: inputUser.role }
    const caller = inputUser === null ? null : ObjectFreeze({ __proto__: null, id: inputUser.id, role: inputUser.role })
    const admin = ObjectFreeze({ db: P.adminDb })
    return { user, db: caller === null ? noCallerDb : makeView(P, 'route', caller, 'ctx.db'), admin }
}

/**
 * `ctx.session` of a route or an RPC function (the package-sessions design, R4): the kind of the caller's session, and
 * the package and the reason of a session of kind `package` (null for each other kind). Frozen; `null` with no caller.
 */
function sessionOf(input) {
    const session = input.session
    if (session === undefined || session === null) return null
    return ObjectFreeze({ __proto__: null, kind: session.kind, package: session.package, reason: session.reason })
}

/**
 * `ctx.client` of a route and of an RPC function: the client address that the server computed by its rule (with its
 * trusted proxies), frozen, so the code cannot change it; `null` when the call has no peer address.
 */
function clientOf(input) {
    return input.client === null ? null : ObjectFreeze({ __proto__: null, address: input.client.address, network: input.client.network })
}

/**
 * The call of a function of `rpc.define`: `handler(args, ctx)`. The context has the caller, `ctx.db` (the caller's rights),
 * `ctx.admin.db` (full authority), the id of the call, `ctx.client` and `ctx.limit` (`kv.limit`); no `params` and no `route`. The result goes to Rust as JSON text
 * (`undefined` is `null`); a value that JSON cannot write throws, which is a `server_error`.
 */
async function runRpc(entry, input) {
    const base = callerContext(entry.P, input.user)
    const ctx = {
        user: base.user,
        session: sessionOf(input),
        db: base.db,
        admin: base.admin,
        auth: authOf(entry.P),
        call: ObjectFreeze({ id: input.call.id }),
        client: clientOf(input),
        limit: entry.P.kv.limit,
    }
    const value = await entry.run(input.args, ctx)
    const result = JSONStringify(value === undefined ? null : value)
    return { __proto__: null, result: result === undefined ? 'null' : result, record: null }
}

/**
 * The run of a function rule of `channels.define` (ruling 12 of plan 2d-2): `rule(ctx)` with `ctx = { user, key, db }`,
 * where `ctx.db` acts for the user; no `admin`. A result that is not a boolean (also a boxed `Boolean`) is a throw, which
 * Rust takes as `false`.
 */
async function runChannelRule(entry, input) {
    const base = callerContext(entry.P, input.user)
    const ctx = { user: base.user, key: input.key, db: base.db }
    const value = await entry.run(ctx)
    if (typeof value !== 'boolean') throw new TypeErrorConstructor('channels.define: a rule must return true or false')
    return { __proto__: null, result: value ? 'true' : 'false', record: null }
}

/**
 * The call of a function of `pages.frameAncestors` (F2): `fn({ params, path }, { params, admin })`. The visitor of the page
 * has no session, so the call has no user and no `ctx.db`; `ctx.admin.db` has full authority, as in a route. The answer
 * goes to Rust as JSON text (`undefined` is `null`), and Rust checks it.
 */
async function runFrameAncestors(entry, input) {
    // Frozen, so that one call cannot leave state on the objects it gets.
    const params = ObjectFreeze(input.params)
    const ctx = ObjectFreeze({ params, admin: ObjectFreeze({ db: entry.P.adminDb }) })
    const value = await entry.run(ObjectFreeze({ __proto__: null, params, path: input.path }), ctx)
    const result = JSONStringify(value === undefined ? null : value)
    return { __proto__: null, result: result === undefined ? 'null' : result, record: null }
}

/** The call of a route: the context, the request, the function, then the answer. Rust sends the input as JSON text. */
async function runRoute(entry, input) {
    const base = callerContext(entry.P, input.user)
    // The client address that the server computed by its rule; the route cannot change it.
    const client = clientOf(input)
    // `ctx.auth.events` reads the auth event log for the caller; Rust refuses it in a public route with no caller.
    // `ctx.limit` is `kv.limit` of the package (the same function object, ruling 6).
    const ctx = {
        user: base.user,
        session: sessionOf(input),
        params: input.params,
        route: input.route,
        db: base.db,
        admin: base.admin,
        auth: authOf(entry.P),
        client,
        limit: entry.P.kv.limit,
    }
    const value = await entry.run(routeRequest(input.request), ctx)
    await routeRespond(value)
    return { __proto__: null, result: 'null', record: null }
}
