// `fetch` (plan 3b, Task 7; ruling 18). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// One fetch is one side request `{ op: 'fetch', h, method, url, headers, body, redirect }`; Rust checks the scheme and
// each address, follows the redirects, and answers when the headers of the final response come: `{ status, statusText,
// headers, url, redirected, body }` with `body` the id of an `Incoming` stream (or null). Every field of the request is
// a primitive: `headers` is one text of `name: value` lines, so that no array or object of the app is in the request.
// A stream body is written to an `Outgoing` stream that Rust makes first (`body.outgoing`); a body that is cut aborts the
// HTTP request in Rust. An abort of the signal sends `cancel` with the handle of the fetch.

/**
 * The refusal of Rust as the error of `fetch`: a `TypeError` whose `cause` has the code. `unavailable_here` and
 * `limit_exceeded` (too many fetches open in the call: read or cancel a body first) stay `FerrobaseError`s.
 */
function fetchFailure(error) {
    if (error.code === 'unavailable_here' || error.code === 'limit_exceeded') return new FerrobaseError(error.code, error.message)
    const failure = new TypeErrorConstructor(`fetch failed: ${error.message}`)
    defineValue(failure, 'cause', new FerrobaseError(error.code, error.message))
    return failure
}

/** The headers as lines `name: value`, each ended by a line feed (a header value has no line feed). */
function headerLines(headers) {
    const pairs = headerPairs(WeakMapGet(headerStates, headers))
    let text = ''
    for (let i = 0; i < pairs.length; i++) text += `${pairs[i][0]}: ${pairs[i][1]}\n`
    return text
}

/** Ends the fetch with the handle `handle` in Rust. A refused `cancel` ends the call, as one of a timer does. */
async function cancelFetch(handle) {
    try {
        await ask(sideRequest('cancel', handle))
    } catch (error) {
        throwLater(error)
    }
}

/** After the headers: an abort errors the body stream with the reason, and Rust drops the connection. */
function failBody(state, reason) {
    errorStream(state, reason)
    throwIfRejected(callCancel(state, reason))
}

function fetch(input, init) {
    // Not an async function: at the load, in a hook and in a transaction `fetch` throws at once, as the timers do.
    checkNotInSeed('fetch')
    checkTimers('fetch')
    return fetchRequest(input, init)
}

async function fetchRequest(input, init) {
    const request = new Request(input, init)
    const state = requestState(request, 'fetch')
    const signalRecord = signalState(state.signal, 'fetch')
    if (signalRecord.aborted) throw signalRecord.reason
    const body = bodyHolder(request, 'fetch').body
    let sent = 'none'
    let bytes
    let upload = null
    if (body.stream !== null || body.bytes !== null) {
        if (isUsed(body)) throw typeError('fetch', 'the body of the request was already read or is locked')
        if (body.stream === null) {
            sent = 'bytes'
            bytes = body.bytes
            body.used = true
        } else {
            upload = body.stream
        }
    }
    if (upload !== null) {
        sent = (await ask(sideRequest('body.outgoing', newSideHandle()))).stream
        // The pipe cuts the stream when its source fails, and Rust then aborts the HTTP request: the fetch rejects.
        markHandled(pipeToOutgoing(streamState(upload, 'fetch'), sent))
    }
    const message = sideRequest('fetch', newSideHandle(), {
        method: state.method,
        url: state.url,
        headers: headerLines(state.headers),
        body: sent,
        redirect: state.redirect,
    })
    const onAbort = () => {
        cancelFetch(message.h)
    }
    addListener(state.signal, 'abort', onAbort, false, false, undefined)
    let pair
    try {
        pair = await native.requestBytes(JSONStringify(message), bytes)
    } finally {
        removeListener(state.signal, 'abort', onAbort, false)
    }
    const answer = JSONParse(pair[0])
    if (answer.cancelled === true) throw signalRecord.reason
    if (answer.error !== undefined) throw fetchFailure(answer.error)
    const stream = answer.body === null ? null : incomingStream(answer.body)
    if (signalRecord.aborted) {
        if (stream !== null) throwIfRejected(cancelStream(streamState(stream, 'fetch'), signalRecord.reason))
        throw signalRecord.reason
    }
    const response = new Response(null, { status: answer.status, statusText: answer.statusText, headers: answer.headers })
    const record = WeakMapGet(responseStates, response)
    record.url = answer.url
    record.redirected = answer.redirected
    record.type = 'basic'
    guardHeaders(record.headers, 'immutable')
    if (stream !== null) {
        WeakMapGet(bodyHolders, response).body = { stream, bytes: null, used: false }
        const bodyState = streamState(stream, 'fetch')
        addListener(state.signal, 'abort', () => failBody(bodyState, signalRecord.reason), false, true, undefined)
    }
    return response
}

defineGlobal('fetch', fetch)
