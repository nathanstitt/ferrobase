// `Headers` and the body of `Request` and `Response` (plan 3b, Task 5; ruling 15).
//
// A body is one record `{ stream, bytes, used }`: bytes in memory (a string, a buffer, a blob, a URLSearchParams), or a
// `ReadableStream` (the stream of a caller, or the stream that Rust backs). A body is read one time. `formData()`
// throws: the server has no `FormData`.

const StringToUpperCase = uncurry(String.prototype.toUpperCase)
const MapKeys = uncurry(Map.prototype.keys)
const MapKeysIteratorNext = uncurry(ReflectGetPrototypeOf(new Map().keys()).next)

/** The characters of an HTTP token (a header name, a method): the code units that `isToken` accepts. */
const TOKEN_CHARACTERS = (() => {
    const allowed = new MapConstructor()
    const text = "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
    for (let i = 0; i < text.length; i++) MapSet(allowed, StringCharCodeAt(text, i), true)
    return allowed
})()

function isToken(text) {
    if (text.length === 0) return false
    for (let i = 0; i < text.length; i++) {
        if (MapGet(TOKEN_CHARACTERS, StringCharCodeAt(text, i)) !== true) return false
    }
    return true
}

/** True for the code units that HTTP trims at the ends of a header value: tab, line feed, carriage return, space. */
function isHttpSpace(code) {
    return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20
}

/** The header value `value` as the standard stores it: without the spaces at its ends; a `TypeError` when invalid. */
function headerValue(name, value) {
    const text = StringConstructor(value)
    let start = 0
    let end = text.length
    while (start < end && isHttpSpace(StringCharCodeAt(text, start))) start += 1
    while (end > start && isHttpSpace(StringCharCodeAt(text, end - 1))) end -= 1
    const trimmed = StringSlice(text, start, end)
    for (let i = 0; i < trimmed.length; i++) {
        const code = StringCharCodeAt(trimmed, i)
        if (code === 0 || code === 0x0a || code === 0x0d || code > 0xff) {
            throw typeError('Headers', `the value of the header ${name} has a character that is not valid`)
        }
    }
    return trimmed
}

/** The lower case name of a header; a `TypeError` when it is not a token. */
function headerName(name) {
    const text = StringConstructor(name)
    if (!isToken(text)) throw typeError('Headers', `${text === '' ? 'an empty name' : `the name ${text}`} is not a valid header name`)
    return StringToLowerCase(text)
}

const headerStates = new WeakMapConstructor()

function headerState(headers, name) {
    const state = WeakMapGet(headerStates, headers)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a Headers`)
    return state
}

function joinValues(list) {
    let text = ''
    for (let i = 0; i < list.length; i++) text += i === 0 ? list[i] : `, ${list[i]}`
    return text
}

/** The value of the header `lower` (a lower case name) as `get` gives it: the joined text, or null. */
function headerGet(state, lower) {
    const list = MapGet(state.map, lower)
    return list === undefined ? null : joinValues(list)
}

function changeHeaders(state, name) {
    if (state.guard === 'immutable') throw typeError(name, 'the headers are immutable')
}

/** Adds the value to the header `name` with the checks of `append`; `state.guard` is not looked at. */
function addHeader(state, name, value) {
    const lower = headerName(name)
    const text = headerValue(lower, value)
    const list = MapGet(state.map, lower)
    if (list === undefined) MapSet(state.map, lower, [text])
    else append(list, text)
}

/** The pairs `[name, value]` of the headers, by name; each `set-cookie` value is a pair of its own. */
function headerPairs(state) {
    const names = []
    const keys = MapKeys(state.map)
    for (;;) {
        const step = MapKeysIteratorNext(keys)
        if (step.done) break
        append(names, step.value)
    }
    ArraySort(names)
    const pairs = []
    for (let i = 0; i < names.length; i++) {
        const list = MapGet(state.map, names[i])
        if (names[i] === 'set-cookie') {
            for (let j = 0; j < list.length; j++) append(pairs, [names[i], list[j]])
        } else {
            append(pairs, [names[i], joinValues(list)])
        }
    }
    return pairs
}

/** Fills `headers` from `init`: another `Headers`, a sequence of pairs, or a record. */
function fillHeaders(headers, init) {
    const state = WeakMapGet(headerStates, headers)
    if (init === null || (typeof init !== 'object' && typeof init !== 'function')) {
        throw typeError("Failed to construct 'Headers'", 'the argument must be a sequence of pairs, a record or a Headers')
    }
    const other = WeakMapGet(headerStates, init)
    if (other !== undefined) {
        const pairs = headerPairs(other)
        for (let i = 0; i < pairs.length; i++) addHeader(state, pairs[i][0], pairs[i][1])
        return
    }
    if (typeof init[SymbolIterator] === 'function') {
        eachItem(init, (pair) => {
            const items = []
            eachItem(pair, (item) => append(items, item))
            if (items.length !== 2) throw typeError("Failed to construct 'Headers'", 'each pair must have exactly two items')
            addHeader(state, items[0], items[1])
        })
        return
    }
    const keys = ReflectOwnKeys(init)
    for (let i = 0; i < keys.length; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(init, keys[i])
        if (typeof keys[i] === 'string' && descriptor !== undefined && descriptor.enumerable) addHeader(state, keys[i], init[keys[i]])
    }
}

class HeadersIterator {
    #pairs
    #kind
    #index = 0

    constructor(pairs, kind) {
        this.#pairs = pairs
        this.#kind = kind
    }

    next() {
        if (this.#index >= this.#pairs.length) return { value: undefined, done: true }
        const pair = this.#pairs[this.#index]
        this.#index += 1
        if (this.#kind === 'keys') return { value: pair[0], done: false }
        if (this.#kind === 'values') return { value: pair[1], done: false }
        return { value: [pair[0], pair[1]], done: false }
    }

    [SymbolIterator]() {
        return this
    }
}

ReflectSetPrototypeOf(HeadersIterator.prototype, IteratorPrototype)
defineTag(HeadersIterator.prototype, 'Headers Iterator')

class Headers {
    constructor(init) {
        markPlatform(this)
        WeakMapSet(headerStates, this, { guard: 'none', map: new MapConstructor() })
        if (init !== undefined) fillHeaders(this, init)
    }

    append(name, value) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'append' on 'Headers'", 2, arguments.length)
        const state = headerState(this, 'Headers.append')
        const lower = headerName(name)
        const text = headerValue(lower, value)
        changeHeaders(state, 'Headers.append')
        addHeader(state, lower, text)
    }

    delete(name) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'delete' on 'Headers'", 1, 0)
        const state = headerState(this, 'Headers.delete')
        const lower = headerName(name)
        changeHeaders(state, 'Headers.delete')
        MapDelete(state.map, lower)
    }

    get(name) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'get' on 'Headers'", 1, 0)
        return headerGet(headerState(this, 'Headers.get'), headerName(name))
    }

    getSetCookie() {
        const list = MapGet(headerState(this, 'Headers.getSetCookie').map, 'set-cookie')
        return list === undefined ? [] : copyList(list)
    }

    has(name) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'has' on 'Headers'", 1, 0)
        return MapHas(headerState(this, 'Headers.has').map, headerName(name))
    }

    set(name, value) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'set' on 'Headers'", 2, arguments.length)
        const state = headerState(this, 'Headers.set')
        const lower = headerName(name)
        const text = headerValue(lower, value)
        changeHeaders(state, 'Headers.set')
        MapSet(state.map, lower, [text])
    }

    forEach(callback, thisArg) {
        if (typeof callback !== 'function') throw typeError('Headers.forEach', 'the callback must be a function')
        const pairs = headerPairs(headerState(this, 'Headers.forEach'))
        for (let i = 0; i < pairs.length; i++) ReflectApply(callback, thisArg, [pairs[i][1], pairs[i][0], this])
    }

    keys() {
        return new HeadersIterator(headerPairs(headerState(this, 'Headers.keys')), 'keys')
    }

    values() {
        return new HeadersIterator(headerPairs(headerState(this, 'Headers.values')), 'values')
    }

    entries() {
        return new HeadersIterator(headerPairs(headerState(this, 'Headers.entries')), 'entries')
    }

    [SymbolIterator]() {
        return new HeadersIterator(headerPairs(headerState(this, 'Headers.entries')), 'entries')
    }
}

defineTag(Headers.prototype, 'Headers')

/** Sets the guard of `headers`: `immutable`, `request`, `response` or `none`. Only `immutable` changes what it allows. */
function guardHeaders(headers, guard) {
    WeakMapGet(headerStates, headers).guard = guard
    return headers
}

/** A `Headers` of the guard `guard`, filled from `init` (`undefined` for none). */
function newHeaders(init, guard) {
    const headers = new Headers(init)
    return guardHeaders(headers, guard)
}

// The body of a `Request` or a `Response`: the record of each owner, with its headers (for `blob()` and the type).

/** The holder of each `Request` and `Response`: `{ body, headers }`. */
const bodyHolders = new WeakMapConstructor()

function bodyHolder(owner, name) {
    const holder = WeakMapGet(bodyHolders, owner)
    if (holder === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a Request or a Response`)
    return holder
}

function emptyBody() {
    return { stream: null, bytes: null, used: false }
}

function isUsed(record) {
    return record.used || (record.stream !== null && streamUsed(record.stream))
}

/**
 * The body record and the content type of a body init. A string, a buffer or a view, a `Blob`, a `URLSearchParams` and
 * a `ReadableStream` are bodies; `null` and `undefined` are none.
 */
function extractBody(init) {
    if (init === undefined || init === null) return { record: emptyBody(), type: null }
    if (typeof init === 'object') {
        const params = WeakMapGet(paramStates, init)
        if (params !== undefined) {
            const text = native.formEncode(params.list)
            return {
                record: { stream: null, bytes: TextEncoderEncode(bodyEncoder, text), used: false },
                type: 'application/x-www-form-urlencoded;charset=UTF-8',
            }
        }
        const blob = WeakMapGet(blobStates, init)
        if (blob !== undefined) return { record: { stream: null, bytes: blob.bytes, used: false }, type: blob.type === '' ? null : blob.type }
        if (WeakMapHas(streamStates, init)) {
            if (streamUsed(init)) throw typeError('Body', 'the stream is locked or has been read')
            return { record: { stream: init, bytes: null, used: false }, type: null }
        }
        const bytes = asBytes(init)
        if (bytes !== undefined) return { record: { stream: null, bytes: copyBytes(bytes), used: false }, type: null }
    }
    const text = StringToWellFormed(`${init}`)
    return { record: { stream: null, bytes: TextEncoderEncode(bodyEncoder, text), used: false }, type: 'text/plain;charset=UTF-8' }
}

/** A copy of the body for `clone()`: a stream body is split with `tee`, a body in memory is shared (it never changes). */
function cloneBody(record, name) {
    if (isUsed(record)) throw typeError(name, 'the body was already read: it cannot be cloned')
    if (record.stream === null) return { stream: null, bytes: record.bytes, used: false }
    const [kept, copy] = teeStream(streamState(record.stream, name))
    record.stream = kept
    return { stream: copy, bytes: null, used: false }
}

/** The bytes of the body of `owner`, read one time. */
async function consumeBody(owner, name) {
    const record = bodyHolder(owner, name).body
    if (isUsed(record)) throw typeError(name, 'the body was already read or is locked')
    if (record.stream !== null) {
        record.used = true
        return readAllBytes(record.stream, name)
    }
    if (record.bytes === null) return new Uint8ArrayConstructor(0)
    record.used = true
    return copyBytes(record.bytes)
}

/** The members of the body mixin: the properties of `Request.prototype` and `Response.prototype`. */
const bodyMembers = {
    get body() {
        const record = bodyHolder(this, 'body').body
        if (record.stream === null && record.bytes === null) return null
        if (record.stream === null) {
            record.stream = streamOfBytes(copyBytes(record.bytes))
            record.bytes = null
        }
        return record.stream
    },
    get bodyUsed() {
        return isUsed(bodyHolder(this, 'bodyUsed').body)
    },
    async arrayBuffer() {
        return TypedArrayBuffer(await consumeBody(this, 'arrayBuffer'))
    },
    async blob() {
        const bytes = await consumeBody(this, 'blob')
        const type = headerGet(WeakMapGet(headerStates, bodyHolder(this, 'blob').headers), 'content-type')
        return blobOfBytes(bytes, type === null ? '' : blobType(type))
    },
    async bytes() {
        return consumeBody(this, 'bytes')
    },
    async formData() {
        throw new TypeErrorConstructor('FormData is not in this server')
    },
    async json() {
        return JSONParse(TextDecoderDecode(bodyDecoder, await consumeBody(this, 'json')))
    },
    async text() {
        return TextDecoderDecode(bodyDecoder, await consumeBody(this, 'text'))
    },
}

/** Puts the members of the body mixin on `prototype`. */
function installBody(prototype) {
    const keys = ReflectOwnKeys(bodyMembers)
    for (let i = 0; i < keys.length; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(bodyMembers, keys[i])
        ReflectDefineProperty(prototype, keys[i], { __proto__: null, ...descriptor, enumerable: true, configurable: true })
    }
}

defineGlobal('Headers', Headers)
