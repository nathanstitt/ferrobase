// `URL` and `URLSearchParams` (plan 3b, Task 4). The parse, the setters and the form text are the `url` crate, through
// `native.urlParse`, `native.urlSet`, `native.formDecode` and `native.formEncode` (`web_natives.rs`). The crate rejects a
// few hosts that the standard keeps (fact F51: an invalid punycode label after numeric labels), so this is not full
// conformance with the WHATWG URL standard.

/** The text as a USV string: a lone surrogate becomes U+FFFD, as WebIDL converts a `USVString`. */
function usvString(value) {
    return StringToWellFormed(`${value}`)
}

/** The state of each `URL`, by URL: `{ parts, params }`. `parts` is the answer of `native.urlParse`. */
const urlStates = new WeakMapConstructor()

/** The state of each `URLSearchParams`, by object: `{ list, owner }`. `list` is flat: name, value, name, value... */
const paramStates = new WeakMapConstructor()

function urlState(url, name) {
    const state = WeakMapGet(urlStates, url)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a URL`)
    return state
}

function paramsState(params, name) {
    const state = WeakMapGet(paramStates, params)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a URLSearchParams`)
    return state
}

/** The parts of the URL `input` (against `base` when it is not `undefined`), or null. */
function parseUrl(input, base) {
    return native.urlParse(usvString(input), base === undefined ? undefined : usvString(base))
}

/** The text of the query of `parts` with no leading `?`. */
function queryOf(parts) {
    return StringSlice(parts.search, 1)
}

/** Makes the `URLSearchParams` of a `URL`, which holds the query of `parts`. */
function paramsOfUrl(state) {
    const params = new URLSearchParams()
    const own = WeakMapGet(paramStates, params)
    own.list = native.formDecode(queryOf(state.parts))
    own.owner = state
    return params
}

function setUrlParts(state, parts) {
    state.parts = parts
    WeakMapGet(paramStates, state.params).list = native.formDecode(queryOf(parts))
}

/** The one setter of a part: the crate applies it to the href, and the URL takes the parts of the new href. */
function setPart(url, part, value) {
    const state = urlState(url, `URL.${part}`)
    const href = native.urlSet(state.parts.href, part, usvString(value))
    const parts = native.urlParse(href, undefined)
    if (parts !== null) setUrlParts(state, parts)
}

class URL {
    constructor(url, base) {
        if (arguments.length === 0) throw missingArguments("Failed to construct 'URL'", 1, 0)
        const parts = parseUrl(url, base)
        if (parts === null) throw new TypeErrorConstructor('Invalid URL')
        markPlatform(this)
        const state = { parts, params: null }
        WeakMapSet(urlStates, this, state)
        state.params = paramsOfUrl(state)
    }

    static canParse(url, base) {
        if (arguments.length === 0) throw missingArguments("Failed to execute 'canParse' on 'URL'", 1, 0)
        return parseUrl(url, base) !== null
    }

    static parse(url, base) {
        if (arguments.length === 0) throw missingArguments("Failed to execute 'parse' on 'URL'", 1, 0)
        const parts = parseUrl(url, base)
        if (parts === null) return null
        return new URL(parts.href)
    }

    get href() {
        return urlState(this, 'URL.href').parts.href
    }

    set href(value) {
        const state = urlState(this, 'URL.href')
        const parts = parseUrl(value, undefined)
        if (parts === null) throw new TypeErrorConstructor('Invalid URL')
        setUrlParts(state, parts)
    }

    get origin() {
        return urlState(this, 'URL.origin').parts.origin
    }

    get protocol() {
        return urlState(this, 'URL.protocol').parts.protocol
    }

    set protocol(value) {
        setPart(this, 'protocol', value)
    }

    get username() {
        return urlState(this, 'URL.username').parts.username
    }

    set username(value) {
        setPart(this, 'username', value)
    }

    get password() {
        return urlState(this, 'URL.password').parts.password
    }

    set password(value) {
        setPart(this, 'password', value)
    }

    get host() {
        return urlState(this, 'URL.host').parts.host
    }

    set host(value) {
        setPart(this, 'host', value)
    }

    get hostname() {
        return urlState(this, 'URL.hostname').parts.hostname
    }

    set hostname(value) {
        setPart(this, 'hostname', value)
    }

    get port() {
        return urlState(this, 'URL.port').parts.port
    }

    set port(value) {
        setPart(this, 'port', value)
    }

    get pathname() {
        return urlState(this, 'URL.pathname').parts.pathname
    }

    set pathname(value) {
        setPart(this, 'pathname', value)
    }

    get search() {
        return urlState(this, 'URL.search').parts.search
    }

    set search(value) {
        setPart(this, 'search', value)
    }

    get searchParams() {
        return urlState(this, 'URL.searchParams').params
    }

    get hash() {
        return urlState(this, 'URL.hash').parts.hash
    }

    set hash(value) {
        setPart(this, 'hash', value)
    }

    toString() {
        return urlState(this, 'URL.toString').parts.href
    }

    toJSON() {
        return urlState(this, 'URL.toJSON').parts.href
    }
}

defineTag(URL.prototype, 'URL')

/** Writes the list of a `URLSearchParams` back to the query of its URL (the update steps of the standard). */
function updateUrl(state) {
    const owner = state.owner
    if (owner === null) return
    const href = native.urlSet(owner.parts.href, 'search', native.formEncode(state.list))
    const parts = native.urlParse(href, undefined)
    if (parts !== null) owner.parts = parts
}

/** Calls `each(item)` for each item of an iterable, through its iterator (an array by index). */
function eachItem(iterable, each) {
    if (ArrayIsArray(iterable)) {
        for (let i = 0; i < iterable.length; i++) each(iterable[i])
        return
    }
    const iterator = ReflectApply(iterable[SymbolIterator], iterable, [])
    const next = iterator.next
    for (;;) {
        const step = ReflectApply(next, iterator, [])
        if (step.done) return
        each(step.value)
    }
}

function pairsOf(list, pairs) {
    eachItem(pairs, (pair) => {
        const items = []
        eachItem(pair, (item) => append(items, usvString(item)))
        if (items.length !== 2) throw typeError('URLSearchParams', 'each pair must have exactly two items')
        append(list, items[0])
        append(list, items[1])
    })
}

function recordOf(list, record) {
    const keys = ReflectOwnKeys(record)
    for (let i = 0; i < keys.length; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(record, keys[i])
        if (typeof keys[i] !== 'string' || descriptor === undefined || !descriptor.enumerable) continue
        append(list, usvString(keys[i]))
        append(list, usvString(record[keys[i]]))
    }
}

function listOfInit(init) {
    if (init === undefined || init === null) return []
    if (typeof init === 'object' || typeof init === 'function') {
        const own = WeakMapGet(paramStates, init)
        if (own !== undefined) return copyList(own.list)
        const list = []
        if (typeof init[SymbolIterator] === 'function') pairsOf(list, init)
        else recordOf(list, init)
        return list
    }
    const text = usvString(init)
    return native.formDecode(StringCharCodeAt(text, 0) === 0x3f ? StringSlice(text, 1) : text)
}

function copyList(list) {
    const copy = []
    for (let i = 0; i < list.length; i++) append(copy, list[i])
    return copy
}

/** A pair of the list, as the array `[name, value]` that the iteration gives. */
function pairAt(list, index) {
    return [list[index], list[index + 1]]
}

const IteratorPrototype = ReflectGetPrototypeOf(ReflectGetPrototypeOf([][SymbolIterator]()))

class URLSearchParamsIterator {
    #state
    #kind
    #index = 0

    constructor(state, kind) {
        this.#state = state
        this.#kind = kind
    }

    next() {
        const list = this.#state.list
        if (this.#index >= list.length) return { value: undefined, done: true }
        const index = this.#index
        this.#index += 2
        if (this.#kind === 'keys') return { value: list[index], done: false }
        if (this.#kind === 'values') return { value: list[index + 1], done: false }
        return { value: pairAt(list, index), done: false }
    }

    [SymbolIterator]() {
        return this
    }
}

ReflectSetPrototypeOf(URLSearchParamsIterator.prototype, IteratorPrototype)
defineTag(URLSearchParamsIterator.prototype, 'URLSearchParams Iterator')

class URLSearchParams {
    constructor(init) {
        markPlatform(this)
        WeakMapSet(paramStates, this, { list: listOfInit(init), owner: null })
    }

    get size() {
        return paramsState(this, 'URLSearchParams.size').list.length / 2
    }

    append(name, value) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'append' on 'URLSearchParams'", 2, arguments.length)
        const state = paramsState(this, 'URLSearchParams.append')
        append(state.list, usvString(name))
        append(state.list, usvString(value))
        updateUrl(state)
    }

    delete(name, value) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'delete' on 'URLSearchParams'", 1, 0)
        const state = paramsState(this, 'URLSearchParams.delete')
        const key = usvString(name)
        const only = value === undefined ? undefined : usvString(value)
        const kept = []
        for (let i = 0; i < state.list.length; i += 2) {
            const same = state.list[i] === key && (only === undefined || state.list[i + 1] === only)
            if (same) continue
            append(kept, state.list[i])
            append(kept, state.list[i + 1])
        }
        state.list = kept
        updateUrl(state)
    }

    get(name) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'get' on 'URLSearchParams'", 1, 0)
        const list = paramsState(this, 'URLSearchParams.get').list
        const key = usvString(name)
        for (let i = 0; i < list.length; i += 2) {
            if (list[i] === key) return list[i + 1]
        }
        return null
    }

    getAll(name) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'getAll' on 'URLSearchParams'", 1, 0)
        const list = paramsState(this, 'URLSearchParams.getAll').list
        const key = usvString(name)
        const values = []
        for (let i = 0; i < list.length; i += 2) {
            if (list[i] === key) append(values, list[i + 1])
        }
        return values
    }

    has(name, value) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'has' on 'URLSearchParams'", 1, 0)
        const list = paramsState(this, 'URLSearchParams.has').list
        const key = usvString(name)
        const only = value === undefined ? undefined : usvString(value)
        for (let i = 0; i < list.length; i += 2) {
            if (list[i] === key && (only === undefined || list[i + 1] === only)) return true
        }
        return false
    }

    set(name, value) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'set' on 'URLSearchParams'", 2, arguments.length)
        const state = paramsState(this, 'URLSearchParams.set')
        const key = usvString(name)
        const text = usvString(value)
        const next = []
        let found = false
        for (let i = 0; i < state.list.length; i += 2) {
            if (state.list[i] !== key) {
                append(next, state.list[i])
                append(next, state.list[i + 1])
            } else if (!found) {
                found = true
                append(next, key)
                append(next, text)
            }
        }
        if (!found) {
            append(next, key)
            append(next, text)
        }
        state.list = next
        updateUrl(state)
    }

    sort() {
        const state = paramsState(this, 'URLSearchParams.sort')
        const pairs = []
        for (let i = 0; i < state.list.length; i += 2) append(pairs, { name: state.list[i], value: state.list[i + 1] })
        // The sort of an array is stable: the pairs of one name keep their order.
        ArraySort(pairs, (a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
        const next = []
        for (let i = 0; i < pairs.length; i++) {
            append(next, pairs[i].name)
            append(next, pairs[i].value)
        }
        state.list = next
        updateUrl(state)
    }

    forEach(callback, thisArg) {
        if (typeof callback !== 'function') throw typeError('URLSearchParams.forEach', 'the callback must be a function')
        const state = paramsState(this, 'URLSearchParams.forEach')
        // Live: a callback that changes the list is seen by the next step.
        for (let i = 0; i < state.list.length; i += 2) ReflectApply(callback, thisArg, [state.list[i + 1], state.list[i], this])
    }

    keys() {
        return new URLSearchParamsIterator(paramsState(this, 'URLSearchParams.keys'), 'keys')
    }

    values() {
        return new URLSearchParamsIterator(paramsState(this, 'URLSearchParams.values'), 'values')
    }

    entries() {
        return new URLSearchParamsIterator(paramsState(this, 'URLSearchParams.entries'), 'entries')
    }

    [SymbolIterator]() {
        return new URLSearchParamsIterator(paramsState(this, 'URLSearchParams.entries'), 'entries')
    }

    toString() {
        return native.formEncode(paramsState(this, 'URLSearchParams.toString').list)
    }
}

defineTag(URLSearchParams.prototype, 'URLSearchParams')

defineGlobal('URL', URL)
defineGlobal('URLSearchParams', URLSearchParams)
