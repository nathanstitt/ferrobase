// `WritableStream`, `TransformStream` and the pipe between streams of server code (G65): the default (not byte) forms of
// the standard. A queue counts chunks. No limit of its own is needed: a stream holds only memory of JS, which the
// memory limit of the call counts, and the high-water marks hold the source back. The output of a compressor is a copy
// in that memory; the state of the compressor is in Rust, and has a count of its own (below).

const writableStates = new WeakMapConstructor()
const writerStates = new WeakMapConstructor()
const writableControllerStates = new WeakMapConstructor()
const transformStates = new WeakMapConstructor()
const transformControllerStates = new WeakMapConstructor()

/** The entry of a close in the queue of a writable stream. */
const CLOSE_MARK = ObjectFreeze({ __proto__: null })

/** The value of `map` for `object`; a `TypeError` that names `what` when the receiver is of another class. */
function receiverState(map, object, name, what) {
    const state = WeakMapGet(map, object)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a ${what}`)
    return state
}

/** A record of the form of `deferred()` for a promise that is settled already. */
function settledRecord(promise) {
    return { promise: markHandled(promise), resolve: doNothing, reject: doNothing }
}

/** Chunks that the sink has not taken yet, the one in its hands included; a close is no chunk. */
function pendingChunks(state) {
    const closeWaits = state.closeRequest !== undefined && !state.inFlightClose
    return state.queue.size - (closeWaits ? 1 : 0)
}

function writableDesiredSize(state) {
    if (state.state === 'errored' || state.state === 'erroring') return null
    if (state.state === 'closed') return 0
    return state.highWaterMark - pendingChunks(state)
}

function setBackpressure(state, backpressure) {
    if (state.writer !== null && backpressure !== state.backpressure) {
        if (backpressure) state.writer.ready = deferred()
        else state.writer.ready.resolve(undefined)
    }
    state.backpressure = backpressure
}

function rejectReady(record, error) {
    markHandled(record.ready.promise)
    record.ready.reject(error)
    record.ready = settledRecord(rejectedPromise(error))
}

function startErroring(state, reason) {
    state.state = 'erroring'
    state.error = reason
    if (state.writer !== null) rejectReady(state.writer, reason)
    if (!state.inFlightWrite && !state.inFlightClose && state.started) finishErroring(state)
}

function dealWithRejection(state, error) {
    if (state.state === 'writable') startErroring(state, error)
    else if (state.state === 'erroring') finishErroring(state)
}

function rejectCloseAndClosed(state) {
    if (state.closeRequest !== undefined) {
        state.closeRequest.reject(state.error)
        state.closeRequest = undefined
    }
    if (state.writer !== null) {
        markHandled(state.writer.closed.promise)
        state.writer.closed.reject(state.error)
    }
}

/** The stream is errored now: each queued write fails, and the sink gets the abort that waits, if any. */
async function finishErroring(state) {
    state.state = 'errored'
    while (state.queue.size > 0) {
        const entry = state.queue.shift()
        if (entry !== CLOSE_MARK) entry.request.reject(state.error)
    }
    const abort = state.pendingAbort
    state.pendingAbort = undefined
    if (abort === undefined || abort.wasErroring) {
        if (abort !== undefined) abort.done.reject(state.error)
        rejectCloseAndClosed(state)
        return
    }
    try {
        if (state.abortFunction !== undefined) await ReflectApply(state.abortFunction, state.sink, [abort.reason])
        abort.done.resolve(undefined)
    } catch (error) {
        abort.done.reject(error)
    }
    rejectCloseAndClosed(state)
}

async function processClose(state) {
    state.queue.shift()
    state.inFlightClose = true
    try {
        await (state.closeFunction === undefined ? undefined : ReflectApply(state.closeFunction, state.sink, []))
    } catch (error) {
        state.inFlightClose = false
        state.closeRequest.reject(error)
        state.closeRequest = undefined
        if (state.pendingAbort !== undefined) {
            state.pendingAbort.done.reject(error)
            state.pendingAbort = undefined
        }
        dealWithRejection(state, error)
        return
    }
    state.inFlightClose = false
    state.closeRequest.resolve(undefined)
    state.closeRequest = undefined
    if (state.state === 'erroring') {
        state.error = undefined
        if (state.pendingAbort !== undefined) {
            state.pendingAbort.done.resolve(undefined)
            state.pendingAbort = undefined
        }
    }
    state.state = 'closed'
    if (state.writer !== null) state.writer.closed.resolve(undefined)
}

async function processWrite(state) {
    const entry = state.queue.peek()
    state.inFlightWrite = true
    try {
        await (state.writeFunction === undefined ? undefined : ReflectApply(state.writeFunction, state.sink, [entry.chunk, state.controller]))
    } catch (error) {
        state.inFlightWrite = false
        state.queue.shift()
        entry.request.reject(error)
        dealWithRejection(state, error)
        return
    }
    state.inFlightWrite = false
    entry.request.resolve(undefined)
    state.queue.shift()
    if (state.state === 'writable' && state.closeRequest === undefined) setBackpressure(state, writableDesiredSize(state) <= 0)
    advanceWritable(state)
}

/** Gives the sink its next step, when it has none in its hands. */
function advanceWritable(state) {
    if (!state.started || state.inFlightWrite || state.inFlightClose) return
    if (state.state === 'erroring') finishErroring(state)
    else if (state.state === 'writable' && state.queue.size > 0) {
        if (state.queue.peek() === CLOSE_MARK) processClose(state)
        else processWrite(state)
    }
}

async function startSink(state) {
    try {
        if (state.startFunction !== undefined) await ReflectApply(state.startFunction, state.sink, [state.controller])
    } catch (error) {
        state.started = true
        dealWithRejection(state, error)
        return
    }
    state.started = true
    advanceWritable(state)
}

function writeChunk(state, chunk) {
    if (state.state === 'errored') return rejectedPromise(state.error)
    if (state.closeRequest !== undefined || state.state === 'closed') return rejectedPromise(new TypeErrorConstructor('WritableStream: the stream is closing or closed'))
    if (state.state === 'erroring') return rejectedPromise(state.error)
    const request = deferred()
    state.queue.push({ chunk, request })
    setBackpressure(state, writableDesiredSize(state) <= 0)
    advanceWritable(state)
    return request.promise
}

function closeWritable(state) {
    if (state.state === 'closed' || state.state === 'errored') return rejectedPromise(new TypeErrorConstructor('WritableStream: the stream is closed or errored'))
    if (state.closeRequest !== undefined) return rejectedPromise(new TypeErrorConstructor('WritableStream: the stream is closing'))
    const request = deferred()
    state.closeRequest = request
    if (state.writer !== null && state.backpressure && state.state === 'writable') state.writer.ready.resolve(undefined)
    state.queue.push(CLOSE_MARK)
    advanceWritable(state)
    return request.promise
}

function abortWritable(state, reason) {
    if (state.state === 'closed' || state.state === 'errored') return resolvedPromise(undefined)
    abortSignal(state.signal, reason)
    // A listener of the signal can have ended the stream.
    if (state.state === 'closed' || state.state === 'errored') return resolvedPromise(undefined)
    if (state.pendingAbort !== undefined) return state.pendingAbort.done.promise
    const wasErroring = state.state === 'erroring'
    const done = deferred()
    state.pendingAbort = { done, reason: wasErroring ? undefined : reason, wasErroring }
    if (!wasErroring) startErroring(state, reason)
    return done.promise
}

/** Locks `state` to a new writer record `{ stream, ready, closed }`. */
function acquireWriter(state, name) {
    if (state.writer !== null) throw new TypeErrorConstructor(`${name}: the stream is locked to a writer`)
    const record = { stream: state, ready: deferred(), closed: deferred() }
    state.writer = record
    if (state.state === 'writable') {
        if (state.closeRequest !== undefined || !state.backpressure) record.ready.resolve(undefined)
    } else if (state.state === 'erroring') {
        rejectReady(record, state.error)
    } else if (state.state === 'closed') {
        record.ready.resolve(undefined)
        record.closed.resolve(undefined)
    } else {
        rejectReady(record, state.error)
        markHandled(record.closed.promise)
        record.closed.reject(state.error)
    }
    return record
}

function releaseWriter(record) {
    const state = record.stream
    if (state === null) return
    const error = new TypeErrorConstructor('WritableStreamDefaultWriter: the lock was released')
    rejectReady(record, error)
    markHandled(record.closed.promise)
    record.closed.reject(error)
    record.closed = settledRecord(rejectedPromise(error))
    state.writer = null
    record.stream = null
}

class WritableStreamDefaultController {
    constructor(token) {
        if (token !== STREAM_TOKEN) throw illegalConstructor()
    }

    get signal() {
        return receiverState(writableControllerStates, this, 'WritableStreamDefaultController.signal', 'WritableStreamDefaultController').signal
    }

    error(error) {
        const state = receiverState(writableControllerStates, this, 'WritableStreamDefaultController.error', 'WritableStreamDefaultController')
        if (state.state === 'writable') startErroring(state, error)
    }
}

defineTag(WritableStreamDefaultController.prototype, 'WritableStreamDefaultController')

/** The writer record of `writer`, still locked to its stream. */
function lockedWriter(writer, name) {
    const record = receiverState(writerStates, writer, name, 'WritableStreamDefaultWriter')
    if (record.stream === null) throw new TypeErrorConstructor(`${name}: the lock was released`)
    return record
}

class WritableStreamDefaultWriter {
    constructor(stream) {
        if (arguments.length === 0) throw missingArguments('WritableStreamDefaultWriter', 1, 0)
        const record = acquireWriter(receiverState(writableStates, stream, 'WritableStreamDefaultWriter', 'WritableStream'), 'WritableStreamDefaultWriter')
        markPlatform(this)
        WeakMapSet(writerStates, this, record)
    }

    get closed() {
        try {
            return receiverState(writerStates, this, 'WritableStreamDefaultWriter.closed', 'WritableStreamDefaultWriter').closed.promise
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    get ready() {
        try {
            return receiverState(writerStates, this, 'WritableStreamDefaultWriter.ready', 'WritableStreamDefaultWriter').ready.promise
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    get desiredSize() {
        return writableDesiredSize(lockedWriter(this, 'WritableStreamDefaultWriter.desiredSize').stream)
    }

    write(chunk) {
        try {
            return writeChunk(lockedWriter(this, 'WritableStreamDefaultWriter.write').stream, chunk)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    close() {
        try {
            return closeWritable(lockedWriter(this, 'WritableStreamDefaultWriter.close').stream)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    abort(reason) {
        try {
            return abortWritable(lockedWriter(this, 'WritableStreamDefaultWriter.abort').stream, reason)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    releaseLock() {
        releaseWriter(receiverState(writerStates, this, 'WritableStreamDefaultWriter.releaseLock', 'WritableStreamDefaultWriter'))
    }
}

defineTag(WritableStreamDefaultWriter.prototype, 'WritableStreamDefaultWriter')

/** The state of `stream`, which no writer holds. */
function unlockedWritable(stream, name) {
    const state = receiverState(writableStates, stream, name, 'WritableStream')
    if (state.writer !== null) throw new TypeErrorConstructor(`${name}: the stream is locked to a writer`)
    return state
}

class WritableStream {
    constructor(underlyingSink, strategy) {
        const sink = underlyingSink === undefined || underlyingSink === null ? { __proto__: null } : underlyingSink
        if (typeof sink !== 'object' && typeof sink !== 'function') throw typeError('WritableStream', 'the sink must be an object')
        if (sink.type !== undefined) throw new RangeErrorConstructor('WritableStream: the type of the sink is not valid')
        const state = {
            sink,
            startFunction: memberFunction(sink, 'start', 'WritableStream', 'sink'),
            writeFunction: memberFunction(sink, 'write', 'WritableStream', 'sink'),
            closeFunction: memberFunction(sink, 'close', 'WritableStream', 'sink'),
            abortFunction: memberFunction(sink, 'abort', 'WritableStream', 'sink'),
            highWaterMark: highWaterMarkOf(strategy, 'WritableStream', 1),
            queue: new Fifo(),
            state: 'writable',
            error: undefined,
            writer: null,
            controller: new WritableStreamDefaultController(STREAM_TOKEN),
            signal: newSignal(),
            started: false,
            backpressure: false,
            inFlightWrite: false,
            inFlightClose: false,
            closeRequest: undefined,
            pendingAbort: undefined,
        }
        state.backpressure = writableDesiredSize(state) <= 0
        markPlatform(this)
        WeakMapSet(writableStates, this, state)
        WeakMapSet(writableControllerStates, state.controller, state)
        startSink(state)
    }

    get locked() {
        return receiverState(writableStates, this, 'WritableStream.locked', 'WritableStream').writer !== null
    }

    getWriter() {
        receiverState(writableStates, this, 'WritableStream.getWriter', 'WritableStream')
        return new WritableStreamDefaultWriter(this)
    }

    abort(reason) {
        try {
            return abortWritable(unlockedWritable(this, 'WritableStream.abort'), reason)
        } catch (error) {
            return rejectedPromise(error)
        }
    }

    close() {
        try {
            return closeWritable(unlockedWritable(this, 'WritableStream.close'))
        } catch (error) {
            return rejectedPromise(error)
        }
    }
}

defineTag(WritableStream.prototype, 'WritableStream')

/** The options of `pipeTo` and `pipeThrough`. */
function pipeOptions(options, name) {
    const given = options === undefined || options === null ? { __proto__: null } : options
    const signal = given.signal
    if (signal !== undefined && !WeakMapHas(signalStates, signal)) throw typeError(name, 'the signal must be an AbortSignal')
    return { preventClose: !!given.preventClose, preventAbort: !!given.preventAbort, preventCancel: !!given.preventCancel, signal }
}

/** `pipeTo` of the standard: the stream of state `source` into the writable stream of state `destination`. */
function pipeToWritable(source, destination, options) {
    const { preventClose, preventAbort, preventCancel, signal } = options
    // Before the source is locked: a refusal here changes nothing.
    if (destination.writer !== null) throw new TypeErrorConstructor('ReadableStream.pipeTo: the destination is locked to a writer')
    const reader = acquireReader(source, 'ReadableStream.pipeTo')
    const writer = acquireWriter(destination, 'ReadableStream.pipeTo')
    source.disturbed = true
    const done = deferred()
    let shuttingDown = false
    let lastWrite = resolvedPromise(undefined)
    let onAbort

    const finalize = (failed, error) => {
        releaseWriter(writer)
        releaseReader(reader)
        if (onAbort !== undefined) removeListener(signal, 'abort', onAbort, false)
        if (failed) done.reject(error)
        else done.resolve(undefined)
    }
    const shutdown = async (action, failed, error) => {
        if (shuttingDown) return
        shuttingDown = true
        // Each chunk that was read reaches a destination that can still take it.
        if (destination.state === 'writable' && destination.closeRequest === undefined) {
            try {
                await lastWrite
            } catch {}
        }
        try {
            if (action !== undefined) await action()
        } catch (actionError) {
            finalize(true, actionError)
            return
        }
        finalize(failed, error)
    }
    const cancelSource = (reason) => (preventCancel ? undefined : () => cancelStream(source, reason))
    const sourceFailed = (error) => shutdown(preventAbort ? undefined : () => abortWritable(destination, error), true, error)
    const destinationFailed = (error) => shutdown(cancelSource(error), true, error)
    const sourceEnded = () => {
        const close = () => {
            if (destination.closeRequest !== undefined || destination.state === 'closed') return undefined
            if (destination.state === 'errored') return rejectedPromise(destination.error)
            return closeWritable(destination)
        }
        shutdown(preventClose ? undefined : close, false, undefined)
    }
    // Ends the wait of the pump for room, when the source closes in it.
    let stopWaiting = doNothing
    /** Waits for room in the destination. The end of a source needs none: a destination can be never ready. */
    const roomOrEnd = () => {
        const wait = deferred()
        stopWaiting = wait.resolve
        if (source.state === 'closed') wait.resolve(undefined)
        else PromiseThenIntrinsic(writer.ready.promise, wait.resolve, wait.reject)
        return wait.promise
    }
    const pump = async () => {
        for (;;) {
            let step
            try {
                await roomOrEnd()
                if (shuttingDown) return
                step = await readFrom(reader)
            } catch {
                // The watcher of the reader or of the writer has the error.
                return
            }
            if (shuttingDown) return
            if (step.done) break
            lastWrite = markHandled(writeChunk(destination, step.value))
        }
        sourceEnded()
    }

    if (signal !== undefined) {
        onAbort = () => {
            const reason = signalState(signal, 'ReadableStream.pipeTo').reason
            shutdown(
                async () => {
                    const aborted = preventAbort || destination.state !== 'writable' ? resolvedPromise(undefined) : markHandled(abortWritable(destination, reason))
                    const cancelled = preventCancel || source.state !== 'readable' ? resolvedPromise(undefined) : markHandled(cancelStream(source, reason))
                    await aborted
                    await cancelled
                },
                true,
                reason
            )
        }
        if (signalState(signal, 'ReadableStream.pipeTo').aborted) {
            onAbort()
            return done.promise
        }
        addListener(signal, 'abort', onAbort, false, false, undefined)
    }
    // The end goes to the pump, which closes the destination after its last write.
    PromiseThenIntrinsic(reader.closed.promise, () => stopWaiting(undefined), sourceFailed)
    PromiseThenIntrinsic(writer.closed.promise, undefined, destinationFailed)
    if (source.state !== 'errored' && (destination.state === 'closed' || destination.closeRequest !== undefined)) {
        destinationFailed(new TypeErrorConstructor('ReadableStream.pipeTo: the destination is closing or closed'))
    }
    pump()
    return done.promise
}

/** Sets the back-pressure of a transform stream; the promise of the change before it resolves. */
function setTransformBackpressure(state, backpressure) {
    if (state.change !== undefined) state.change.resolve(undefined)
    state.change = deferred()
    state.backpressure = backpressure
}

/** Errors the writable side, and lets a write that waits for a read go on. */
function errorWritableSide(state, error) {
    if (state.writable.state === 'writable') startErroring(state.writable, error)
    if (state.backpressure) setTransformBackpressure(state, false)
}

function errorTransform(state, error) {
    errorStream(state.readable, error)
    errorWritableSide(state, error)
}

function transformEnqueue(state, chunk) {
    const readable = state.readable
    if (readable.closeRequested || readable.state !== 'readable') throw new TypeErrorConstructor('TransformStream: the readable side is closed or errored')
    enqueueChunk(readable, chunk)
    if (!shouldPull(readable) && !state.backpressure) setTransformBackpressure(state, true)
}

async function transformWrite(state, chunk) {
    if (state.backpressure) {
        await state.change.promise
        if (state.writable.state === 'erroring') throw state.writable.error
    }
    try {
        if (state.transformFunction === undefined) transformEnqueue(state, chunk)
        else await ReflectApply(state.transformFunction, state.transformer, [chunk, state.controller])
    } catch (error) {
        errorTransform(state, error)
        throw error
    }
}

/**
 * One end of a transform stream: the flush, the abort or the cancel. The first one runs `work`; a later one gets the
 * same promise, so that no two of them run.
 */
function finishTransform(state, work) {
    if (state.finish === undefined) {
        state.finish = deferred()
        markHandled(state.finish.promise)
        work(state.finish)
    }
    return state.finish.promise
}

function transformClose(state) {
    return finishTransform(state, async (finish) => {
        const readable = state.readable
        try {
            if (state.flushFunction !== undefined) await ReflectApply(state.flushFunction, state.transformer, [state.controller])
        } catch (error) {
            errorStream(readable, error)
            finish.reject(error)
            return
        }
        if (readable.state === 'errored') {
            finish.reject(readable.error)
            return
        }
        if (readable.state === 'readable' && !readable.closeRequested) requestClose(readable)
        finish.resolve(undefined)
    })
}

function transformAbort(state, reason) {
    return finishTransform(state, async (finish) => {
        const readable = state.readable
        try {
            if (state.cancelFunction !== undefined) await ReflectApply(state.cancelFunction, state.transformer, [reason])
        } catch (error) {
            errorStream(readable, error)
            finish.reject(error)
            return
        }
        if (readable.state === 'errored') {
            finish.reject(readable.error)
            return
        }
        errorStream(readable, reason)
        finish.resolve(undefined)
    })
}

function transformCancel(state, reason) {
    return finishTransform(state, async (finish) => {
        const writable = state.writable
        try {
            if (state.cancelFunction !== undefined) await ReflectApply(state.cancelFunction, state.transformer, [reason])
        } catch (error) {
            errorWritableSide(state, error)
            finish.reject(error)
            return
        }
        if (writable.state === 'errored') {
            finish.reject(writable.error)
            return
        }
        errorWritableSide(state, reason)
        finish.resolve(undefined)
    })
}

class TransformStreamDefaultController {
    constructor(token) {
        if (token !== STREAM_TOKEN) throw illegalConstructor()
    }

    get desiredSize() {
        return desiredSizeOf(receiverState(transformControllerStates, this, 'TransformStreamDefaultController.desiredSize', 'TransformStreamDefaultController').readable)
    }

    enqueue(chunk) {
        transformEnqueue(receiverState(transformControllerStates, this, 'TransformStreamDefaultController.enqueue', 'TransformStreamDefaultController'), chunk)
    }

    error(error) {
        errorTransform(receiverState(transformControllerStates, this, 'TransformStreamDefaultController.error', 'TransformStreamDefaultController'), error)
    }

    terminate() {
        const state = receiverState(transformControllerStates, this, 'TransformStreamDefaultController.terminate', 'TransformStreamDefaultController')
        if (state.readable.state === 'readable' && !state.readable.closeRequested) requestClose(state.readable)
        errorWritableSide(state, new TypeErrorConstructor('TransformStream: the stream was terminated'))
    }
}

defineTag(TransformStreamDefaultController.prototype, 'TransformStreamDefaultController')

class TransformStream {
    constructor(transformer, writableStrategy, readableStrategy) {
        const given = transformer === undefined || transformer === null ? { __proto__: null } : transformer
        if (typeof given !== 'object' && typeof given !== 'function') throw typeError('TransformStream', 'the transformer must be an object')
        if (given.readableType !== undefined || given.writableType !== undefined) throw new RangeErrorConstructor('TransformStream: the types of the transformer are not valid')
        const startFunction = memberFunction(given, 'start', 'TransformStream', 'transformer')
        const state = {
            transformer: given,
            transformFunction: memberFunction(given, 'transform', 'TransformStream', 'transformer'),
            flushFunction: memberFunction(given, 'flush', 'TransformStream', 'transformer'),
            cancelFunction: memberFunction(given, 'cancel', 'TransformStream', 'transformer'),
            controller: new TransformStreamDefaultController(STREAM_TOKEN),
            readable: undefined,
            writable: undefined,
            backpressure: false,
            change: undefined,
            finish: undefined,
        }
        const writableMark = highWaterMarkOf(writableStrategy, 'TransformStream', 1)
        const readableMark = highWaterMarkOf(readableStrategy, 'TransformStream', 0)
        const started = deferred()
        const start = () => started.promise
        const writable = new WritableStream(
            { __proto__: null, start, write: (chunk) => transformWrite(state, chunk), close: () => transformClose(state), abort: (reason) => transformAbort(state, reason) },
            { __proto__: null, highWaterMark: writableMark }
        )
        const readable = new ReadableStream(
            {
                __proto__: null,
                start,
                pull: () => {
                    setTransformBackpressure(state, false)
                    return state.change.promise
                },
                cancel: (reason) => transformCancel(state, reason),
            },
            { __proto__: null, highWaterMark: readableMark }
        )
        state.writable = WeakMapGet(writableStates, writable)
        state.readable = WeakMapGet(streamStates, readable)
        setTransformBackpressure(state, true)
        markPlatform(this)
        WeakMapSet(transformStates, this, { readable, writable })
        WeakMapSet(transformControllerStates, state.controller, state)
        started.resolve(startFunction === undefined ? undefined : ReflectApply(startFunction, given, [state.controller]))
    }

    get readable() {
        return receiverState(transformStates, this, 'TransformStream.readable', 'TransformStream').readable
    }

    get writable() {
        return receiverState(transformStates, this, 'TransformStream.writable', 'TransformStream').writable
    }
}

defineTag(TransformStream.prototype, 'TransformStream')

// `CompressionStream` (G65): a transform stream whose compressor is in Rust (`compress.rs`), reached through
// `native.compress`. One native call takes at most `BODY_CHUNK_BYTES`, so that the limits of the turn and of the call
// apply between pieces. `DecompressionStream` is not here: it needs a limit on what a few bytes can make.

const compressionStates = new WeakMapConstructor()
const NO_BYTES = new Uint8ArrayConstructor(0)

/** The error of a refusal of `native.compress`. */
function compressionError(code, format) {
    if (code === 'format') return typeError('CompressionStream', `the format ${format} is not one of deflate-raw, deflate, gzip`)
    if (code === 'load') return unavailable('CompressionStream', 'a compressor is of one call, and no call runs while the entry module loads')
    if (code === 'limit' || code === 'memory') return new FerrobaseError('limit_exceeded', 'a call has at most 16 compressors open at one time')
    if (code === 'handle') return typeError('CompressionStream', 'the compressor is closed, or it is of another call')
    return typeError('CompressionStream', 'the chunk could not be compressed')
}

/** `native.compress`: a handle for a format, the output `ArrayBuffer` of a piece, or nothing for a release. */
function compressNative(target, piece, finish) {
    const result = native.compress(target, piece, finish)
    if (typeof result === 'string') throw compressionError(result, target)
    return result
}

function enqueueOutput(state, buffer) {
    const output = new Uint8ArrayConstructor(buffer)
    if (TypedArrayLength(output) > 0) transformEnqueue(state, output)
}

/** The transform stream of the compressor `handle`. Each way that it can end frees the compressor. */
function compressionTransform(handle) {
    const release = () => {
        compressNative(handle, undefined, undefined)
    }
    return new TransformStream({
        __proto__: null,
        transform(chunk, controller) {
            const state = WeakMapGet(transformControllerStates, controller)
            try {
                const bytes = asBytes(chunk)
                if (bytes === undefined) throw typeError('CompressionStream', 'a chunk must be a buffer or a view of bytes')
                const length = TypedArrayLength(bytes)
                for (let at = 0; at < length; at += BODY_CHUNK_BYTES) {
                    const end = at + BODY_CHUNK_BYTES < length ? at + BODY_CHUNK_BYTES : length
                    enqueueOutput(state, compressNative(handle, TypedArraySubarray(bytes, at, end), false))
                }
            } catch (error) {
                release()
                throw error
            }
        },
        flush(controller) {
            enqueueOutput(WeakMapGet(transformControllerStates, controller), compressNative(handle, NO_BYTES, true))
        },
        cancel: release,
    })
}

class CompressionStream {
    constructor(format) {
        if (arguments.length === 0) throw missingArguments('CompressionStream', 1, 0)
        const transform = compressionTransform(compressNative(StringConstructor(format), undefined, undefined))
        markPlatform(this)
        WeakMapSet(compressionStates, this, WeakMapGet(transformStates, transform))
    }

    get readable() {
        return receiverState(compressionStates, this, 'CompressionStream.readable', 'CompressionStream').readable
    }

    get writable() {
        return receiverState(compressionStates, this, 'CompressionStream.writable', 'CompressionStream').writable
    }
}

defineTag(CompressionStream.prototype, 'CompressionStream')

defineGlobal('CompressionStream', CompressionStream)
defineGlobal('WritableStream', WritableStream)
defineGlobal('WritableStreamDefaultWriter', WritableStreamDefaultWriter)
defineGlobal('WritableStreamDefaultController', WritableStreamDefaultController)
defineGlobal('TransformStream', TransformStream)
defineGlobal('TransformStreamDefaultController', TransformStreamDefaultController)
