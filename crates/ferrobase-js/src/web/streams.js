// `ReadableStream` and the body streams that Rust backs (plan 3b, Task 5; ruling 15).
//
// What is here: a `ReadableStream` with an underlying source (`start`, `pull`, `cancel`), a high-water mark in chunks,
// default readers, `tee`, async iteration, `ReadableStream.from`, and `pipeTo` and `pipeThrough`. What is not: byte
// streams (BYOB). `WritableStream`, `TransformStream` and the pipe between them are in `pipes.js`; `pipeTo` takes also a
// sink of Rust (`outgoingSink`), which is no public class.
//
// A stream that Rust backs is a `ReadableStream` whose `pull` sends `{ op: 'body.read', h, stream }` and whose chunk
// comes back as the bytes of the answer (`native.requestBytes`); a sink of Rust takes the chunks of `pipeTo` as
// `{ op: 'body.write', h, stream, end }` requests. Rust answers a write when its receiver took the chunk, so a slow
// receiver stops the read of the source (back-pressure).
//
// Like the other files of the web script, this file captures what it uses of the engine before the app runs, and calls
// the replaceable methods (`then`, the iterator methods) through the captured ones only.

const PromiseResolveIntrinsic = Promise.resolve
const PromiseRejectIntrinsic = Promise.reject
const PromiseThenIntrinsic = uncurry(Promise.prototype.then)
const SymbolAsyncIterator = Symbol.asyncIterator
const TypedArraySubarray = uncurry(TypedArrayPrototype.subarray)

/** The most bytes that one `body.read` answer or one `body.write` request carries (`CHUNK_BYTES` of Rust). */
const BODY_CHUNK_BYTES = 64 * 1024

function resolvedPromise(value) {
    return ReflectApply(PromiseResolveIntrinsic, PromiseConstructor, [value])
}

function rejectedPromise(error) {
    return ReflectApply(PromiseRejectIntrinsic, PromiseConstructor, [error])
}

function doNothing() {}

/** A promise that nobody needs to await: its rejection is handled here, so that it is no unhandled rejection. */
function markHandled(promise) {
    PromiseThenIntrinsic(promise, undefined, doNothing)
    return promise
}

/** A promise with its two functions: `{ promise, resolve, reject }`. */
function deferred() {
    const record = { promise: undefined, resolve: undefined, reject: undefined }
    record.promise = new PromiseConstructor((resolve, reject) => {
        record.resolve = resolve
        record.reject = reject
    })
    return record
}

/** A first-in first-out list that calls no replaceable method. */
class Fifo {
    constructor() {
        this.items = []
        this.head = 0
    }

    get size() {
        return this.items.length - this.head
    }

    push(value) {
        append(this.items, value)
    }

    /** The value that `shift` gives next; `size` must be above 0. */
    peek() {
        return this.items[this.head]
    }

    shift() {
        const value = this.items[this.head]
        this.items[this.head] = undefined
        this.head += 1
        if (this.head === this.items.length) this.clear()
        return value
    }

    clear() {
        this.items.length = 0
        this.head = 0
    }
}

/** The bytes of a buffer or a view as a `Uint8Array` over the same memory; `undefined` for any other value. */
function asBytes(value) {
    if (value === null || typeof value !== 'object') return undefined
    try {
        return bytesOf(value)
    } catch {
        return undefined
    }
}

/** A copy of `bytes` in a new `Uint8Array`. */
function copyBytes(bytes) {
    const copy = new Uint8ArrayConstructor(TypedArrayLength(bytes))
    TypedArraySet(copy, bytes)
    return copy
}

// The two ends of a body stream that Rust makes, with the codes that Rust answers for a stream that ended early.
const BODY_FAILURES = {
    __proto__: null,
    too_large: 'the body is larger than its limit',
    cut: 'the body was cut: the other side went away',
    aborted: 'the body was aborted',
}

/** The error of a failed `body.read` or `body.write`: a `FerrobaseError` with the code, and a `TypeError` as its cause. */
function bodyFailure(error) {
    const reason = BODY_FAILURES[error.code]
    if (reason === undefined) return new FerrobaseError(error.code, error.message)
    const failure = new FerrobaseError(error.code, reason)
    defineValue(failure, 'cause', new TypeErrorConstructor(reason))
    return failure
}

/** Sends a body request with its bytes (or `undefined`), and gives the answer object and the answer bytes. */
async function bodyRequest(op, fields, bytes) {
    const request = sideRequest(op, newSideHandle(), fields)
    const pair = await native.requestBytes(JSONStringify(request), bytes)
    const answer = JSONParse(pair[0])
    if (answer.error !== undefined) throw bodyFailure(answer.error)
    return { answer, bytes: pair[1] }
}

const streamStates = new WeakMapConstructor()
const readerStates = new WeakMapConstructor()
const controllerStates = new WeakMapConstructor()
const STREAM_TOKEN = ObjectFreeze({ __proto__: null })

function streamState(stream, name) {
    const state = WeakMapGet(streamStates, stream)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a ReadableStream`)
    return state
}

function readerRecord(reader, name) {
    const record = WeakMapGet(readerStates, reader)
    if (record === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a ReadableStreamDefaultReader`)
    return record
}

function controllerState(controller, name) {
    const state = WeakMapGet(controllerStates, controller)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a ReadableStreamDefaultController`)
    return state
}

function desiredSizeOf(state) {
    if (state.state === 'errored') return null
    if (state.state === 'closed') return 0
    return state.highWaterMark - state.queue.size
}

function shouldPull(state) {
    if (state.state !== 'readable' || state.closeRequested || !state.started) return false
    if (state.reader !== null && state.requests.size > 0) return true
    return desiredSizeOf(state) > 0
}

function maybePull(state) {
    if (!shouldPull(state)) return
    if (state.pulling) {
        state.pullAgain = true
        return
    }
    state.pulling = true
    runPull(state)
}

async function runPull(state) {
    try {
        if (state.pullFunction !== undefined) await ReflectApply(state.pullFunction, state.source, [state.controller])
    } catch (error) {
        errorStream(state, error)
        return
    }
    state.pulling = false
    if (state.pullAgain) {
        state.pullAgain = false
        maybePull(state)
    }
}

async function startSource(state) {
    try {
        if (state.startFunction !== undefined) await ReflectApply(state.startFunction, state.source, [state.controller])
    } catch (error) {
        errorStream(state, error)
        return
    }
    state.started = true
    maybePull(state)
}

function enqueueChunk(state, chunk) {
    if (state.closeRequested || state.state !== 'readable') throw new TypeErrorConstructor('ReadableStream: the stream is closed or errored')
    if (state.reader !== null && state.requests.size > 0) state.requests.shift().resolve({ value: chunk, done: false })
    else state.queue.push(chunk)
    maybePull(state)
}

function requestClose(state) {
    if (state.closeRequested || state.state !== 'readable') throw new TypeErrorConstructor('ReadableStream: the stream is closed or errored')
    state.closeRequested = true
    if (state.queue.size === 0) closeStream(state)
}

function closeStream(state) {
    state.state = 'closed'
    if (state.reader === null) return
    state.reader.closed.resolve(undefined)
    while (state.requests.size > 0) state.requests.shift().resolve({ value: undefined, done: true })
}

function errorStream(state, error) {
    if (state.state !== 'readable') return
    state.state = 'errored'
    state.error = error
    state.queue.clear()
    if (state.reader === null) return
    markHandled(state.reader.closed.promise)
    state.reader.closed.reject(error)
    while (state.requests.size > 0) state.requests.shift().reject(error)
}

/** One read of the reader record `record`: a promise of `{ value, done }`. */
function readFrom(record) {
    const state = record.stream
    state.disturbed = true
    if (state.state === 'closed') return resolvedPromise({ value: undefined, done: true })
    if (state.state === 'errored') return rejectedPromise(state.error)
    if (state.queue.size > 0) {
        const chunk = state.queue.shift()
        if (state.closeRequested && state.queue.size === 0) closeStream(state)
        else maybePull(state)
        return resolvedPromise({ value: chunk, done: false })
    }
    const request = deferred()
    state.requests.push(request)
    maybePull(state)
    return request.promise
}

/** The cancel of a stream, with or without a lock: the pending reads end, the source gets `reason`. */
function cancelStream(state, reason) {
    state.disturbed = true
    if (state.state === 'closed') return resolvedPromise(undefined)
    if (state.state === 'errored') return rejectedPromise(state.error)
    closeStream(state)
    state.queue.clear()
    return callCancel(state, reason)
}

async function callCancel(state, reason) {
    if (state.cancelFunction !== undefined) await ReflectApply(state.cancelFunction, state.source, [reason])
}

/** Locks `state` to a new reader record `{ stream, closed }`. */
function acquireReader(state, name) {
    if (state.reader !== null) throw new TypeErrorConstructor(`${name}: the stream is locked to a reader`)
    const record = { stream: state, closed: deferred() }
    state.reader = record
    if (state.state === 'closed') record.closed.resolve(undefined)
    else if (state.state === 'errored') {
        markHandled(record.closed.promise)
        record.closed.reject(state.error)
    }
    return record
}

function releaseReader(record) {
    const state = record.stream
    if (state === null) return
    const error = new TypeErrorConstructor('ReadableStreamDefaultReader: the lock was released')
    markHandled(record.closed.promise)
    if (state.state === 'readable') record.closed.reject(error)
    else record.closed = { promise: rejectedPromise(error), resolve: doNothing, reject: doNothing }
    markHandled(record.closed.promise)
    while (state.requests.size > 0) state.requests.shift().reject(error)
    state.reader = null
    record.stream = null
}

class ReadableStreamDefaultController {
    constructor(token) {
        if (token !== STREAM_TOKEN) throw illegalConstructor()
    }

    get desiredSize() {
        return desiredSizeOf(controllerState(this, 'ReadableStreamDefaultController.desiredSize'))
    }

    enqueue(chunk) {
        enqueueChunk(controllerState(this, 'ReadableStreamDefaultController.enqueue'), chunk)
    }

    close() {
        requestClose(controllerState(this, 'ReadableStreamDefaultController.close'))
    }

    error(error) {
        errorStream(controllerState(this, 'ReadableStreamDefaultController.error'), error)
    }
}

defineTag(ReadableStreamDefaultController.prototype, 'ReadableStreamDefaultController')

/** The member `name` of the `what` object (a source, a sink, a transformer): a function, or `undefined`. */
function memberFunction(object, name, owner, what) {
    const value = object[name]
    if (value === undefined || value === null) return undefined
    if (typeof value !== 'function') throw typeError(owner, `the ${name} of the ${what} must be a function`)
    return value
}

/** The high-water mark of a queuing strategy, in chunks; `fallback` when it names none. A `size()` is refused. */
function highWaterMarkOf(strategy, owner, fallback) {
    if (strategy === undefined || strategy === null) return fallback
    if (strategy.size !== undefined) throw typeError(owner, 'a size() in a queuing strategy is not in this server: each chunk counts as one')
    if (strategy.highWaterMark === undefined) return fallback
    const mark = NumberConstructor(strategy.highWaterMark)
    if (NumberIsNaN(mark) || mark < 0) throw new RangeErrorConstructor(`${owner}: the highWaterMark must be a number from 0 up`)
    return mark
}

class ReadableStreamDefaultReader {
    constructor(stream) {
        if (arguments.length === 0) throw missingArguments('ReadableStreamDefaultReader', 1, 0)
        const record = acquireReader(streamState(stream, 'ReadableStreamDefaultReader'), 'ReadableStreamDefaultReader')
        markPlatform(this)
        WeakMapSet(readerStates, this, record)
    }

    get closed() {
        try {
            return readerRecord(this, 'ReadableStreamDefaultReader.closed').closed.promise
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    read() {
        try {
            const record = readerRecord(this, 'ReadableStreamDefaultReader.read')
            if (record.stream === null) throw new TypeErrorConstructor('ReadableStreamDefaultReader.read: the lock was released')
            return readFrom(record)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    releaseLock() {
        releaseReader(readerRecord(this, 'ReadableStreamDefaultReader.releaseLock'))
    }

    cancel(reason) {
        try {
            const record = readerRecord(this, 'ReadableStreamDefaultReader.cancel')
            if (record.stream === null) throw new TypeErrorConstructor('ReadableStreamDefaultReader.cancel: the lock was released')
            return cancelStream(record.stream, reason)
        } catch (error) {
            return rejectedPromise(error)
        }
    }
}

defineTag(ReadableStreamDefaultReader.prototype, 'ReadableStreamDefaultReader')

/** The async iterator of `values()`: it reads through its own reader record, so no method of a reader takes part. */
class ReadableStreamAsyncIterator {
    #record
    #preventCancel
    #ongoing = null
    #finished = false

    constructor(record, preventCancel) {
        this.#record = record
        this.#preventCancel = preventCancel
    }

    /** Runs `step` after the step before it, as the standard orders the calls of one iterator. */
    #queue(step) {
        const before = this.#ongoing
        this.#ongoing = before === null ? step() : this.#after(before, step)
        return this.#ongoing
    }

    async #after(before, step) {
        try {
            await before
        } catch {}
        return step()
    }

    next() {
        return this.#queue(async () => {
            if (this.#finished) return { value: undefined, done: true }
            try {
                const step = await readFrom(this.#record)
                if (step.done) {
                    this.#finished = true
                    releaseReader(this.#record)
                    return { value: undefined, done: true }
                }
                return { value: step.value, done: false }
            } catch (error) {
                this.#finished = true
                releaseReader(this.#record)
                throw error
            }
        })
    }

    return(value) {
        return this.#queue(async () => {
            if (this.#finished) return { value, done: true }
            this.#finished = true
            const cancelled = this.#preventCancel ? undefined : cancelStream(this.#record.stream, value)
            releaseReader(this.#record)
            if (cancelled !== undefined) await cancelled
            return { value, done: true }
        })
    }

    [SymbolAsyncIterator]() {
        return this
    }
}

/** The sinks of Rust: `pipeTo` takes only these. A sink is a plain frozen object that holds the id of an `Outgoing`. */
const outgoingSinks = new WeakMapConstructor()

/** Cuts the `Outgoing` stream `id` of Rust: its consumer sees a cut body, never a complete one. Never throws. */
async function abortOutgoing(id) {
    try {
        await bodyRequest('body.write', { stream: id, abort: true }, undefined)
    } catch {
        // The stream is cut already when the request fails.
    }
}

/**
 * A sink for `pipeTo` that writes to the `Outgoing` stream `id` of Rust. `abort()` cuts the stream. Only a `pipeTo`
 * that finishes cleanly ends it complete; any other close is a cut for the consumer.
 */
function outgoingSink(id) {
    const sink = ObjectFreeze({ __proto__: null, abort: () => abortOutgoing(id) })
    WeakMapSet(outgoingSinks, sink, { id, used: false })
    return sink
}

/** Writes `view` (bytes of any size) to the `Outgoing` stream `id`, in pieces of at most `BODY_CHUNK_BYTES`. */
async function writePieces(id, view) {
    const bytes = asBytes(view)
    if (bytes === undefined) throw new TypeErrorConstructor('pipeTo: a chunk of a body must be a buffer or a view of bytes')
    const length = TypedArrayLength(bytes)
    for (let at = 0; at < length; at += BODY_CHUNK_BYTES) {
        const end = at + BODY_CHUNK_BYTES < length ? at + BODY_CHUNK_BYTES : length
        await bodyRequest('body.write', { stream: id, end: false }, TypedArraySubarray(bytes, at, end))
    }
}

/**
 * Reads `stream` to its end into the `Outgoing` stream `id`, and ends it. A write that fails cancels the source. Any
 * failure cuts the `Outgoing` before the promise rejects, so a route that catches the rejection and goes on still gives
 * a cut body.
 */
async function pipeToOutgoing(state, id) {
    let record
    try {
        // Inside the `try`: a stream that app code locked while the `Outgoing` was made cuts the body at once.
        record = acquireReader(state, 'ReadableStream.pipeTo')
        for (;;) {
            const step = await readFrom(record)
            if (step.done) break
            try {
                await writePieces(id, step.value)
            } catch (error) {
                await cancelStream(state, error)
                throw error
            }
        }
        await bodyRequest('body.write', { stream: id, end: true }, undefined)
    } catch (error) {
        await abortOutgoing(id)
        throw error
    } finally {
        if (record !== undefined) releaseReader(record)
    }
}

/** A `ReadableStream` made from Rust functions: `pull(state)` and `cancel(state, reason)` get the state of the stream. */
function internalStream(pull, cancel, highWaterMark) {
    let state
    const stream = new ReadableStream({ __proto__: null, pull: () => pull(state), cancel: (reason) => cancel(state, reason) }, { __proto__: null, highWaterMark })
    state = WeakMapGet(streamStates, stream)
    return stream
}

/** The two streams of `tee` (the algorithm of the standard for default streams: both get each chunk itself). */
function teeStream(state) {
    const record = acquireReader(state, 'ReadableStream.tee')
    let reading = false
    let readAgain = false
    let canceled1 = false
    let canceled2 = false
    let reason1
    let reason2
    let first
    let second
    const cancelled = deferred()
    const closeBranches = () => {
        if (!canceled1) requestClose(first)
        if (!canceled2) requestClose(second)
        if (!canceled1 || !canceled2) cancelled.resolve(undefined)
    }
    const pull = async () => {
        if (reading) {
            readAgain = true
            return
        }
        reading = true
        try {
            do {
                readAgain = false
                let step
                try {
                    step = await readFrom(record)
                } catch {
                    // The error reaches both branches through `closed` of the reader.
                    return
                }
                if (step.done) {
                    closeBranches()
                    return
                }
                if (!canceled1) enqueueChunk(first, step.value)
                if (!canceled2) enqueueChunk(second, step.value)
            } while (readAgain)
        } finally {
            reading = false
        }
    }
    const cancelSource = async () => {
        try {
            await cancelStream(state, [reason1, reason2])
            cancelled.resolve(undefined)
        } catch (error) {
            cancelled.reject(error)
        }
    }
    const branch1 = internalStream(pull, (_, reason) => {
        canceled1 = true
        reason1 = reason
        if (canceled2) cancelSource()
        return cancelled.promise
    }, 1)
    const branch2 = internalStream(pull, (_, reason) => {
        canceled2 = true
        reason2 = reason
        if (canceled1) cancelSource()
        return cancelled.promise
    }, 1)
    first = WeakMapGet(streamStates, branch1)
    second = WeakMapGet(streamStates, branch2)
    const watchSource = async () => {
        try {
            await record.closed.promise
        } catch (error) {
            errorStream(first, error)
            errorStream(second, error)
            if (!canceled1 || !canceled2) cancelled.resolve(undefined)
        }
    }
    watchSource()
    return [branch1, branch2]
}

class ReadableStream {
    constructor(underlyingSource, strategy) {
        const source = underlyingSource === undefined || underlyingSource === null ? { __proto__: null } : underlyingSource
        if (typeof source !== 'object' && typeof source !== 'function') throw typeError('ReadableStream', 'the source must be an object')
        if (source.type !== undefined) {
            if (StringConstructor(source.type) === 'bytes') throw typeError('ReadableStream', 'byte streams are not in this server')
            throw new RangeErrorConstructor('ReadableStream: the type of the source is not valid')
        }
        const state = {
            source,
            startFunction: memberFunction(source, 'start', 'ReadableStream', 'source'),
            pullFunction: memberFunction(source, 'pull', 'ReadableStream', 'source'),
            cancelFunction: memberFunction(source, 'cancel', 'ReadableStream', 'source'),
            highWaterMark: highWaterMarkOf(strategy, 'ReadableStream', 1),
            queue: new Fifo(),
            requests: new Fifo(),
            state: 'readable',
            error: undefined,
            reader: null,
            controller: new ReadableStreamDefaultController(STREAM_TOKEN),
            started: false,
            pulling: false,
            pullAgain: false,
            closeRequested: false,
            disturbed: false,
        }
        markPlatform(this)
        WeakMapSet(streamStates, this, state)
        WeakMapSet(controllerStates, state.controller, state)
        startSource(state)
    }

    get locked() {
        return streamState(this, 'ReadableStream.locked').reader !== null
    }

    getReader(options) {
        streamState(this, 'ReadableStream.getReader')
        if (options !== undefined && options !== null && options.mode !== undefined) {
            throw typeError('ReadableStream.getReader', 'byte streams are not in this server: only the default reader works')
        }
        return new ReadableStreamDefaultReader(this)
    }

    cancel(reason) {
        try {
            const state = streamState(this, 'ReadableStream.cancel')
            if (state.reader !== null) throw new TypeErrorConstructor('ReadableStream.cancel: the stream is locked to a reader')
            return cancelStream(state, reason)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    tee() {
        return teeStream(streamState(this, 'ReadableStream.tee'))
    }

    values(options) {
        const state = streamState(this, 'ReadableStream.values')
        const record = acquireReader(state, 'ReadableStream.values')
        return new ReadableStreamAsyncIterator(record, options !== undefined && options !== null && !!options.preventCancel)
    }

    /** Into a `WritableStream` (with the options of the standard) or into a sink of Rust, which takes no option. */
    pipeTo(destination, options) {
        const state = streamState(this, 'ReadableStream.pipeTo')
        const sink = WeakMapGet(outgoingSinks, destination)
        if (sink === undefined) {
            try {
                const writable = receiverState(writableStates, destination, 'ReadableStream.pipeTo', 'WritableStream')
                return pipeToWritable(state, writable, pipeOptions(options, 'ReadableStream.pipeTo'))
            } catch (error) {
                return rejectedPromise(error)
            }
        }
        // A sink is one body: two pipes into it would write the chunks of both into one stream.
        if (sink.used) throw new TypeErrorConstructor('ReadableStream.pipeTo: the sink has taken a pipeTo already; a sink takes one')
        sink.used = true
        return pipeToOutgoing(state, sink.id)
    }

    /** `pipeTo` into the writable side of `transform`; its readable side is the result. */
    pipeThrough(transform, options) {
        const state = streamState(this, 'ReadableStream.pipeThrough')
        if (transform === null || typeof transform !== 'object') throw typeError('ReadableStream.pipeThrough', 'the argument must have a readable and a writable')
        const readable = transform.readable
        receiverState(streamStates, readable, 'ReadableStream.pipeThrough', 'ReadableStream')
        const writable = receiverState(writableStates, transform.writable, 'ReadableStream.pipeThrough', 'WritableStream')
        markHandled(pipeToWritable(state, writable, pipeOptions(options, 'ReadableStream.pipeThrough')))
        return readable
    }

    static from(iterable) {
        if (iterable === undefined || iterable === null) throw typeError('ReadableStream.from', 'the argument must be iterable')
        const asyncMethod = iterable[SymbolAsyncIterator]
        const method = asyncMethod === undefined || asyncMethod === null ? iterable[SymbolIterator] : asyncMethod
        if (typeof method !== 'function') throw typeError('ReadableStream.from', 'the argument must be iterable')
        const iterator = ReflectApply(method, iterable, [])
        if (iterator === null || typeof iterator !== 'object') throw typeError('ReadableStream.from', 'the iterator must be an object')
        const next = iterator.next
        return internalStream(
            async (state) => {
                const step = await ReflectApply(next, iterator, [])
                if (step === null || typeof step !== 'object') throw typeError('ReadableStream.from', 'the result of next() must be an object')
                if (step.done) requestClose(state)
                else enqueueChunk(state, await step.value)
            },
            async (_, reason) => {
                const stop = iterator.return
                if (stop !== undefined && stop !== null) await ReflectApply(stop, iterator, [reason])
            },
            0
        )
    }

    [SymbolAsyncIterator](options) {
        return this.values(options)
    }
}

defineTag(ReadableStream.prototype, 'ReadableStream')

/** True when the body stream is locked or has been read: its body cannot be read again. */
function streamUsed(stream) {
    const state = WeakMapGet(streamStates, stream)
    return state.disturbed || state.reader !== null
}

/** A stream of one chunk: the bytes `bytes` (a `Uint8Array`), or no chunk when `bytes` is empty. */
function streamOfBytes(bytes) {
    let sent = false
    return internalStream(
        (state) => {
            if (sent || TypedArrayLength(bytes) === 0) {
                if (state.state === 'readable' && !state.closeRequested) requestClose(state)
                return
            }
            sent = true
            enqueueChunk(state, bytes)
            requestClose(state)
        },
        () => {},
        0
    )
}

/** A stream of the `Incoming` stream `id` of Rust: each `pull` is one `body.read`. */
function incomingStream(id) {
    const flight = { handle: 0 }
    return internalStream(
        async (state) => {
            const request = sideRequest('body.read', newSideHandle(), { stream: id })
            flight.handle = request.h
            let pair
            try {
                pair = await native.requestBytes(JSONStringify(request), undefined)
            } finally {
                flight.handle = 0
            }
            const answer = JSONParse(pair[0])
            if (answer.cancelled === true) return
            if (answer.error !== undefined) {
                if (answer.error.code === 'unavailable_here') throw new FerrobaseError(answer.error.code, answer.error.message)
                throw bodyFailure(answer.error)
            }
            if (answer.done === true) requestClose(state)
            else enqueueChunk(state, new Uint8ArrayConstructor(pair[1]))
        },
        async () => {
            await ask(sideRequest('cancel', flight.handle, { stream: id }))
        },
        0
    )
}

/** Reads all of `stream` into one `Uint8Array`; each chunk must be bytes. The stream is locked and read. */
async function readAllBytes(stream, name) {
    const record = acquireReader(streamState(stream, name), name)
    const chunks = []
    let total = 0
    try {
        for (;;) {
            const step = await readFrom(record)
            if (step.done) break
            const bytes = asBytes(step.value)
            if (bytes === undefined) throw new TypeErrorConstructor(`${name}: a chunk of the body is not bytes`)
            append(chunks, bytes)
            total += TypedArrayLength(bytes)
        }
    } finally {
        releaseReader(record)
    }
    const all = new Uint8ArrayConstructor(total)
    let at = 0
    for (let i = 0; i < chunks.length; i++) {
        TypedArraySet(all, chunks[i], at)
        at += TypedArrayLength(chunks[i])
    }
    return all
}

defineGlobal('ReadableStream', ReadableStream)
defineGlobal('ReadableStreamDefaultReader', ReadableStreamDefaultReader)
defineGlobal('ReadableStreamDefaultController', ReadableStreamDefaultController)
