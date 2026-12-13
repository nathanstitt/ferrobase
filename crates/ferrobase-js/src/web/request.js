// `Request` and `Response` (plan 3b, Task 5; ruling 15). No `FormData`, and no cache or credentials options: the server
// has no browser state. A `Request` here is the description of an HTTP request that server code sends with `fetch`
// (Task 7) or reads as the request of a route (Task 12).

const FORBIDDEN_METHODS = ObjectFreeze(['CONNECT', 'TRACE', 'TRACK'])
const NORMALIZED_METHODS = ObjectFreeze(['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT'])
const REDIRECT_MODES = ObjectFreeze(['follow', 'error', 'manual'])
const REDIRECT_STATUSES = ObjectFreeze([301, 302, 303, 307, 308])
const NULL_BODY_STATUSES = ObjectFreeze([101, 204, 205, 304])

function listHas(list, value) {
    for (let i = 0; i < list.length; i++) {
        if (list[i] === value) return true
    }
    return false
}

/** The method of a request: the six standard methods in upper case, any other token as it is; `TypeError` otherwise. */
function requestMethod(method) {
    const text = StringConstructor(method)
    if (!isToken(text)) throw typeError('Request', `${text} is not a valid method`)
    const upper = StringToUpperCase(text)
    if (listHas(FORBIDDEN_METHODS, upper)) throw typeError('Request', `the method ${upper} is not allowed`)
    return listHas(NORMALIZED_METHODS, upper) ? upper : text
}

const requestStates = new WeakMapConstructor()

function requestState(request, name) {
    const state = WeakMapGet(requestStates, request)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a Request`)
    return state
}

/** The text of the URL that `input` names: a `URL` object by its href, any other value as text. */
function urlText(input) {
    const url = WeakMapGet(urlStates, input)
    return url === undefined ? StringToWellFormed(`${input}`) : url.parts.href
}

function requestUrl(input) {
    const text = urlText(input)
    const parts = parseUrl(text, undefined)
    if (parts === null) throw typeError('Request', `${text} is not a valid URL`)
    return parts.href
}

function dictionaryOf(init, name) {
    if (init === undefined || init === null) return {}
    if (typeof init !== 'object' && typeof init !== 'function') throw typeError(name, 'the options must be an object')
    return init
}

/** A signal that follows nothing: the signal of a request that was given none. */
function ownSignal() {
    return newSignal()
}

function isSignal(value) {
    return value !== null && typeof value === 'object' && WeakMapHas(signalStates, value)
}

class Request {
    constructor(input, init) {
        if (arguments.length === 0) throw missingArguments("Failed to construct 'Request'", 1, 0)
        const options = dictionaryOf(init, "Failed to construct 'Request'")
        const source = input !== null && typeof input === 'object' ? WeakMapGet(requestStates, input) : undefined
        let url
        let method = 'GET'
        let redirect = 'follow'
        let signal = null
        let headersInit
        let record = emptyBody()
        if (source !== undefined) {
            url = source.url
            method = source.method
            redirect = source.redirect
            signal = source.signal
            headersInit = source.headers
            record = WeakMapGet(bodyHolders, input).body
        } else {
            url = requestUrl(input)
        }
        if (options.method !== undefined) method = requestMethod(options.method)
        if (options.redirect !== undefined) {
            if (!listHas(REDIRECT_MODES, StringConstructor(options.redirect))) throw typeError('Request', 'the redirect mode is not valid')
            redirect = StringConstructor(options.redirect)
        }
        if (options.signal !== undefined && options.signal !== null) {
            if (!isSignal(options.signal)) throw typeError('Request', 'the signal must be an AbortSignal')
            signal = options.signal
        }
        if (options.headers !== undefined) headersInit = options.headers
        const hasBody = options.body !== undefined && options.body !== null
        if (hasBody || (options.body === undefined && source !== undefined)) {
            // The body of `input` moves to this request: its own is used (a body that was read or is locked is no body).
            if ((method === 'GET' || method === 'HEAD') && (hasBody || record.stream !== null || record.bytes !== null)) {
                throw typeError('Request', 'a request with the method GET or HEAD has no body')
            }
        }
        let type = null
        if (hasBody) {
            const extracted = extractBody(options.body)
            record = extracted.record
            type = extracted.type
        } else if (options.body === null) {
            record = emptyBody()
        } else if (source !== undefined && (record.stream !== null || record.bytes !== null)) {
            if (isUsed(record)) throw typeError('Request', 'the body of the request was already read or is locked')
            const taken = record
            record = { stream: taken.stream, bytes: taken.bytes, used: false }
            taken.used = true
        }
        const headers = newHeaders(headersInit, 'request')
        if (type !== null && headerGet(WeakMapGet(headerStates, headers), 'content-type') === null) headers.append('content-type', type)
        markPlatform(this)
        WeakMapSet(requestStates, this, { url, method, redirect, signal: signal === null ? ownSignal() : signal, headers })
        WeakMapSet(bodyHolders, this, { body: record, headers })
    }

    get method() {
        return requestState(this, 'Request.method').method
    }

    get url() {
        return requestState(this, 'Request.url').url
    }

    get headers() {
        return requestState(this, 'Request.headers').headers
    }

    get signal() {
        return requestState(this, 'Request.signal').signal
    }

    get redirect() {
        return requestState(this, 'Request.redirect').redirect
    }

    clone() {
        const state = requestState(this, 'Request.clone')
        const body = cloneBody(WeakMapGet(bodyHolders, this).body, 'Request.clone')
        const copy = new Request(state.url, { method: state.method, redirect: state.redirect, signal: state.signal, headers: state.headers })
        WeakMapGet(bodyHolders, copy).body = body
        return copy
    }
}

defineTag(Request.prototype, 'Request')
installBody(Request.prototype)

const responseStates = new WeakMapConstructor()

function responseState(response, name) {
    const state = WeakMapGet(responseStates, response)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a Response`)
    return state
}

/** The status of a response: an integer from 200 to 599, else `RangeError`. */
function responseStatus(value) {
    const status = MathTrunc(NumberConstructor(value))
    if (NumberIsNaN(status) || status < 200 || status > 599) {
        throw new RangeErrorConstructor(`Response: the status ${StringConstructor(value)} is not from 200 to 599`)
    }
    return status
}

/** The status text: the characters of a reason phrase (tab, space and the printable ones; no line end). */
function responseStatusText(value) {
    const text = StringConstructor(value)
    for (let i = 0; i < text.length; i++) {
        const code = StringCharCodeAt(text, i)
        if (code === 0x0a || code === 0x0d || code > 0xff || (code < 0x20 && code !== 0x09) || code === 0x7f) {
            throw typeError('Response', 'the status text has a character that is not valid')
        }
    }
    return text
}

/** Sets the body of `response` and, when its type is known and no content type is set, the content type. */
function setResponseBody(response, extracted) {
    const holder = WeakMapGet(bodyHolders, response)
    const state = WeakMapGet(responseStates, response)
    if (extracted.record.stream !== null || extracted.record.bytes !== null) {
        if (listHas(NULL_BODY_STATUSES, state.status)) throw typeError('Response', `a response with the status ${state.status} has no body`)
    }
    holder.body = extracted.record
    const headers = WeakMapGet(headerStates, holder.headers)
    if (extracted.type !== null && headerGet(headers, 'content-type') === null) addHeader(headers, 'content-type', extracted.type)
}

class Response {
    constructor(body, init) {
        const options = dictionaryOf(init, "Failed to construct 'Response'")
        const status = options.status === undefined ? 200 : responseStatus(options.status)
        const statusText = options.statusText === undefined ? '' : responseStatusText(options.statusText)
        const headers = newHeaders(options.headers, 'response')
        markPlatform(this)
        WeakMapSet(responseStates, this, { status, statusText, headers, type: 'default', url: '', redirected: false })
        WeakMapSet(bodyHolders, this, { body: emptyBody(), headers })
        setResponseBody(this, extractBody(body))
    }

    get status() {
        return responseState(this, 'Response.status').status
    }

    get statusText() {
        return responseState(this, 'Response.statusText').statusText
    }

    get ok() {
        const status = responseState(this, 'Response.ok').status
        return status >= 200 && status <= 299
    }

    get headers() {
        return responseState(this, 'Response.headers').headers
    }

    get redirected() {
        return responseState(this, 'Response.redirected').redirected
    }

    get type() {
        return responseState(this, 'Response.type').type
    }

    get url() {
        return responseState(this, 'Response.url').url
    }

    clone() {
        const state = responseState(this, 'Response.clone')
        const body = cloneBody(WeakMapGet(bodyHolders, this).body, 'Response.clone')
        const copy = new Response(null, { status: state.status === 0 ? 200 : state.status, statusText: state.statusText, headers: state.headers })
        const copyState = WeakMapGet(responseStates, copy)
        copyState.status = state.status
        copyState.type = state.type
        copyState.url = state.url
        copyState.redirected = state.redirected
        WeakMapGet(bodyHolders, copy).body = body
        return copy
    }

    static json(data, init) {
        const text = JSONStringify(data)
        if (text === undefined) throw typeError('Response.json', 'the data is not JSON')
        const response = new Response(null, init)
        setResponseBody(response, { record: { stream: null, bytes: TextEncoderEncode(bodyEncoder, text), used: false }, type: 'application/json' })
        return response
    }

    static redirect(url, status) {
        const parts = parseUrl(urlText(url), undefined)
        if (parts === null) throw typeError('Response.redirect', `${urlText(url)} is not a valid URL`)
        const code = status === undefined ? 302 : MathTrunc(NumberConstructor(status))
        if (!listHas(REDIRECT_STATUSES, code)) throw new RangeErrorConstructor('Response.redirect: the status is not a redirect status')
        const response = new Response(null, { status: code })
        const headers = WeakMapGet(responseStates, response).headers
        headers.set('location', parts.href)
        guardHeaders(headers, 'immutable')
        return response
    }

    static error() {
        const response = new Response()
        const state = WeakMapGet(responseStates, response)
        state.status = 0
        state.type = 'error'
        guardHeaders(state.headers, 'immutable')
        return response
    }
}

defineTag(Response.prototype, 'Response')
installBody(Response.prototype)

defineGlobal('Request', Request)
defineGlobal('Response', Response)
