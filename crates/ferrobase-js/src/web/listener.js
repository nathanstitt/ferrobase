// Listener calls (plan 3c-2, Task 5; spec 7 and 8.5 to 8.8): the `ctx` of `onConnect` and `onFrame`, `ctx.write`,
// `ctx.authenticate`, and the result.
//
// A listener call gets `{ listener, connection, peer, state, user, call }` from Rust. `state` is the JSON text that Rust
// keeps for the connection, or null; `user` is the identity that Rust keeps, never a value of the state. An `onFrame` call
// first takes its frame (`listener.frame`): the bytes are copied into this heap, and Rust lets go of them, before the
// handler runs. The result goes to Rust as a wrapper: `{ empty: true }` for `undefined`, `{ value }` (the copy of
// `registryCopy`), or `{ fault }`.

/** A write of more bytes than this goes to Rust in pieces of `LISTENER_PIECE_BYTES` (spec 8.7). */
const LISTENER_SPLIT_BYTES = 1024 * 1024
const LISTENER_PIECE_BYTES = 64 * 1024

const LISTENER_NO_USER = 'a connection has no ctx.db until ctx.authenticate succeeds; use ctx.admin.db for full authority'

/** The `db` of a listener call with no user: each function throws `unavailable_here`. */
const listenerNoUserDb = (() => {
    const db = {}
    for (let i = 0; i < DB_FUNCTIONS.length; i++) {
        const name = `ctx.db.${DB_FUNCTIONS[i]}`
        defineValue(db, DB_FUNCTIONS[i], () => {
            throw unavailable(name, LISTENER_NO_USER)
        })
    }
    return ObjectFreeze(db)
})()

/** Sends one listener request through the natives of the package; the answer pair `[text, buffer]`, or a throw. */
async function listenerAsk(P, op, fields, bytes) {
    const pair = await P.requestBytes(JSONStringify(sideRequest(op, newSideHandle(), fields)), bytes)
    const answer = JSONParse(pair[0])
    if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
    return pair
}

/**
 * The bytes of `data` for `ctx.write`: a text as UTF-8, or a `Uint8Array`. The UTF-8 is native (`native.utf8Encode`):
 * a JS loop over a text of some MiB would use most of the turn limit.
 */
function listenerBytes(data) {
    if (typeof data === 'string') return new Uint8ArrayConstructor(native.utf8Encode(data))
    if (ArrayBufferIsView(data) && TypedArrayTag(data) === 'Uint8Array') return data
    throw typeError('ctx.write', 'the data must be a string or a Uint8Array')
}

/** `ctx.write(data)`: resolves when the bytes are in the output buffer of the connection. */
function listenerWriteOf(P) {
    return async function write(data) {
        const bytes = listenerBytes(data)
        const length = TypedArrayByteLength(bytes)
        if (length <= LISTENER_SPLIT_BYTES) {
            await listenerAsk(P, 'listener.write', undefined, bytes)
            return
        }
        const buffer = TypedArrayBuffer(bytes)
        const offset = TypedArrayByteOffset(bytes)
        for (let at = 0; at < length; at += LISTENER_PIECE_BYTES) {
            const size = length - at < LISTENER_PIECE_BYTES ? length - at : LISTENER_PIECE_BYTES
            await listenerAsk(P, 'listener.write', undefined, new Uint8ArrayConstructor(buffer, offset + at, size))
        }
    }
}

/** `ctx.authenticate(token)`: the user of the token, which the connection keeps for each later call. */
function listenerAuthenticateOf(P) {
    return async function authenticate(token) {
        if (typeof token !== 'string') throw typeError('ctx.authenticate', 'the token must be a string')
        const pair = await listenerAsk(P, 'listener.authenticate', { token }, undefined)
        const user = JSONParse(pair[0]).user
        return ObjectFreeze({ __proto__: null, id: user.id, role: user.role })
    }
}

/** The call of a listener: the frame (for `onFrame`), the context, the handler, then the result wrapper. */
async function runListener(entry, input) {
    const P = entry.P
    let frame = null
    if (input.call === 'frame') {
        const pair = await listenerAsk(P, 'listener.frame', undefined, undefined)
        frame = pair[1] === null ? new Uint8ArrayConstructor(0) : new Uint8ArrayConstructor(pair[1])
    }
    // `ctx.user` is frozen, as the whole context is (spec 7); `ctx.db` keeps its own copy.
    const user = input.user === null ? null : ObjectFreeze({ __proto__: null, id: input.user.id, role: input.user.role })
    const caller = input.user === null ? null : ObjectFreeze({ __proto__: null, id: input.user.id, role: input.user.role })
    const ctx = ObjectFreeze({
        listener: input.listener,
        connection: input.connection,
        peer: ObjectFreeze({ address: input.peer }),
        tls: null,
        state: input.state === null ? null : JSONParse(input.state),
        user,
        db: caller === null ? listenerNoUserDb : makeView(P, 'route', caller, 'ctx.db'),
        admin: ObjectFreeze({ db: P.adminDb }),
        authenticate: listenerAuthenticateOf(P),
        write: listenerWriteOf(P),
    })
    let value
    if (input.call === 'connect') {
        // Rust calls `onConnect` only for a definition with one; the table entry is checked again here.
        if (typeof entry.connect !== 'function') throw new TypeErrorConstructor(`the listener ${input.listener} has no onConnect`)
        value = await entry.connect(ctx)
    } else {
        value = await entry.run(frame, ctx)
    }
    if (value === undefined) return { __proto__: null, result: '{"empty":true}', record: null }
    const copied = registryCopy(value)
    const fault =
        copied.fault === null
            ? null
            : {
                  __proto__: null,
                  path: cutUtf8(copied.fault.path, MAX_FAULT_BYTES - 2 - copied.fault.why.length),
                  why: copied.fault.why,
              }
    const answer = fault === null ? { __proto__: null, value: copied.value } : { __proto__: null, fault }
    return { __proto__: null, result: JSONStringify(answer), record: null }
}
