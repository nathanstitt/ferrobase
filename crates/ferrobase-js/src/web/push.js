// `push` of server code (plan 1e-7, Task 9; ruling 14). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// `push.send` is one side request `{ op: 'push.send', h, users, devices, title, body, data, badge, sound, collapseKey,
// tag, ttlSeconds }` that `sideRequest` builds: the object has no prototype and every field is a primitive (`users`, `devices`
// and `data` are JSON text of a copy with no prototype), so that no `toJSON` of the app can rewrite it. Each option is an
// own data property: a getter or an inherited value is never read. This half checks the types, the counts and the
// one-of rule; Rust checks them again, on the bytes that arrived.

const PUSH_OPTIONS = ['users', 'devices', 'title', 'body', 'data', 'badge', 'sound', 'collapseKey', 'tag', 'ttlSeconds']
const MAX_PUSH_USERS = 100
const MAX_PUSH_DEVICES = 500
const MAX_PUSH_DATA_PAIRS = 64
const PUSH_ID_LENGTH = 26

function invalidPush(message) {
    return new FerrobaseError('invalid_request', message)
}

function isPushOption(key) {
    for (let i = 0; i < PUSH_OPTIONS.length; i++) {
        if (PUSH_OPTIONS[i] === key) return true
    }
    return false
}

/** The value of the own data property `key` of `options`, or `undefined`; an accessor is refused, its getter never runs. */
function pushOption(options, key) {
    const descriptor = ReflectGetOwnPropertyDescriptor(options, key)
    if (descriptor === undefined) return undefined
    if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw invalidPush(`${key} must be a data property`)
    return descriptor.value
}

/** The text option `key`: a well-formed string, or null when it is absent. */
function pushText(options, key) {
    const value = pushOption(options, key)
    if (value === undefined) return null
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw invalidPush(`${key} must be a string`)
    return value
}

/** The integer option `key` (0 or more), or null when it is absent. */
function pushCount(options, key) {
    const value = pushOption(options, key)
    if (value === undefined) return null
    if (typeof value !== 'number' || !NumberIsInteger(value) || value < 0) throw invalidPush(`${key} must be an integer of 0 or more`)
    return value
}

/** The JSON text of a copy of the list `key` (`users` or `devices`) with no prototype, or null when it is absent. */
function pushIds(options, key, max) {
    const value = pushOption(options, key)
    if (value === undefined) return null
    if (!ArrayIsArray(value)) throw invalidPush(`${key} must be an array`)
    const length = value.length
    if (length < 1 || length > max) throw invalidPush(`${key} holds 1 to ${max} ids`)
    const copy = nullList()
    for (let i = 0; i < length; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
        if (descriptor === undefined || ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) {
            throw invalidPush(`${key} must hold no hole and no getter`)
        }
        const id = descriptor.value
        if (typeof id !== 'string' || id.length !== PUSH_ID_LENGTH || StringToWellFormed(id) !== id) throw invalidPush(`${key} holds ids of 26 characters`)
        append(copy, id)
    }
    return JSONStringify(copy)
}

/** The JSON text of a copy of `data` into an object with no prototype, or null when it is absent. */
function pushData(options) {
    const value = pushOption(options, 'data')
    if (value === undefined) return null
    if (!isPlainObject(value)) throw invalidPush('data must be a plain object')
    const copy = { __proto__: null }
    const keys = ReflectOwnKeys(value)
    let pairs = 0
    for (let i = 0; i < keys.length; i++) {
        const key = keys[i]
        if (typeof key !== 'string') continue
        const descriptor = ReflectGetOwnPropertyDescriptor(value, key)
        if (descriptor === undefined || !descriptor.enumerable) continue
        if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw invalidPush('data must hold no getter')
        const item = descriptor.value
        if (typeof item !== 'string' || StringToWellFormed(item) !== item || StringToWellFormed(key) !== key) {
            throw invalidPush('data holds texts only')
        }
        pairs += 1
        if (pairs > MAX_PUSH_DATA_PAIRS) throw invalidPush(`data holds at most ${MAX_PUSH_DATA_PAIRS} pairs`)
        defineValue(copy, key, item)
    }
    return JSONStringify(copy)
}

/** The checked fields of the request, as primitives. */
function pushFields(options) {
    if (!isPlainObject(options)) throw invalidPush('the options must be an object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && !isPushOption(own[i])) {
            throw invalidPush(`${StringSlice(own[i], 0, 64)} is not an option of push.send`)
        }
    }
    const users = pushIds(options, 'users', MAX_PUSH_USERS)
    const devices = pushIds(options, 'devices', MAX_PUSH_DEVICES)
    if ((users === null) === (devices === null)) throw invalidPush('give users or devices, and not both')
    return {
        users,
        devices,
        title: pushText(options, 'title'),
        body: pushText(options, 'body'),
        data: pushData(options),
        badge: pushCount(options, 'badge'),
        sound: pushText(options, 'sound'),
        collapseKey: pushText(options, 'collapseKey'),
        tag: pushText(options, 'tag'),
        ttlSeconds: pushCount(options, 'ttlSeconds'),
    }
}

function pushSend(P, options) {
    // Not an async function: at the load, in a hook and in a transaction `push.send` throws at once, as `fetch` does.
    checkNotInSeed('push.send')
    checkTimers('push.send')
    return sendPush(P, options)
}

async function sendPush(P, options) {
    const fields = pushFields(options)
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('push.send', newSideHandle(), fields))
    return { sent: answer.sent, failed: answer.failed, disabled: answer.disabled, devices: answer.devices }
}

/** The checked fields of `push.removeDevices`: exactly one of `users` and `devices`, with the counts of `push.send`. */
function pushRemoveFields(options) {
    if (!isPlainObject(options)) throw invalidPush('the options must be an object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && own[i] !== 'users' && own[i] !== 'devices') {
            throw invalidPush(`${StringSlice(own[i], 0, 64)} is not an option of push.removeDevices`)
        }
    }
    const users = pushIds(options, 'users', MAX_PUSH_USERS)
    const devices = pushIds(options, 'devices', MAX_PUSH_DEVICES)
    if ((users === null) === (devices === null)) throw invalidPush('give users or devices, and not both')
    return { users, devices }
}

function pushRemoveDevices(P, options) {
    // As `push.send`: it throws at once where that one does.
    checkNotInSeed('push.removeDevices')
    checkTimers('push.removeDevices')
    return removeDevices(P, options)
}

async function removeDevices(P, options) {
    const fields = pushRemoveFields(options)
    const answer = await askIn(P, sideRequest('push.removeDevices', newSideHandle(), fields))
    return { removed: answer.removed }
}
