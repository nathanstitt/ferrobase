// The JS half of the module `ferrobase:server` (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6 and 14.1).
// Rust declares this text as the module `ferrobase:server` and evaluates it before the bundle. It also sets the
// globals of part 3a (section 6.7). It changes no built-in function of the engine: the bundle sees each one as the
// engine gives it. The native functions come from the global `__ferrobaseNative`, which this module takes and removes
// before any code of the app runs.
//
// Server code runs after this module and can change each global and each prototype. So this module takes, at its
// start, each intrinsic that its own internals use later, and calls it only through these captured references. It
// does not use a syntax that calls a replaceable method (`for...of`, spread of an array, an array assignment past its
// end).
//
// The native functions:
// - register(record): the index of the registration, -1 when the table is closed (after the load), -2 past the
//   largest number of registrations. `record` has no prototype, so Rust reads only its own data properties.
// - log(level, context, message, extra): one event with the target `ferrobase::server_code`.
// - randomBytes(count): an ArrayBuffer of `count` random bytes.
// - request(text): a promise of the answer of the caller of the call that runs now. Each primitive is one request (the
//   bridge of a primitive); Rust holds the resolve and reject functions, and resolves the promise in a turn of the call.
// - setEntry(run): gives Rust the entry function of the calls, `run(kind, index, input)`, one time at the load.
// - test: the natives of the object `__test`, only in a build with the feature `test-support`.

const native = globalThis.__ferrobaseNative
delete globalThis.__ferrobaseNative

// The captured intrinsics.
const ReflectApply = Reflect.apply
const ReflectDefineProperty = Reflect.defineProperty
const ReflectGetOwnPropertyDescriptor = Reflect.getOwnPropertyDescriptor
const ReflectGetPrototypeOf = Reflect.getPrototypeOf
const ObjectFreeze = Object.freeze
const StringConstructor = String
const StringFromCharCode = String.fromCharCode
const JSONStringify = JSON.stringify
const JSONParse = JSON.parse
const MapConstructor = Map
const ErrorConstructor = Error
const TypeErrorConstructor = TypeError
const RangeErrorConstructor = RangeError
const DOMExceptionConstructor = DOMException
const Uint8ArrayConstructor = Uint8Array
const Uint16ArrayConstructor = Uint16Array
const ArrayBufferIsView = ArrayBuffer.isView
const ArrayIsArray = Array.isArray
const TypedArrayPrototype = ReflectGetPrototypeOf(Uint8Array.prototype)

/** `fn` as a function that takes its receiver as the first argument. */
const uncurry = (fn) => (self, ...args) => ReflectApply(fn, self, args)
const getter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).get)
const setter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).set)

const StringSlice = uncurry(String.prototype.slice)
const StringTrim = uncurry(String.prototype.trim)
const StringToLowerCase = uncurry(String.prototype.toLowerCase)
const StringToWellFormed = uncurry(String.prototype.toWellFormed)
const StringCodePointAt = uncurry(String.prototype.codePointAt)
const StringCharCodeAt = uncurry(String.prototype.charCodeAt)
const StringPadStart = uncurry(String.prototype.padStart)
const NumberToString = uncurry(Number.prototype.toString)
const MapSet = uncurry(Map.prototype.set)
const MapGet = uncurry(Map.prototype.get)
const TypedArraySet = uncurry(TypedArrayPrototype.set)
const TypedArrayTag = getter(TypedArrayPrototype, Symbol.toStringTag)
const TypedArrayBuffer = getter(TypedArrayPrototype, 'buffer')
const TypedArrayByteOffset = getter(TypedArrayPrototype, 'byteOffset')
const TypedArrayByteLength = getter(TypedArrayPrototype, 'byteLength')
const DataViewBuffer = getter(DataView.prototype, 'buffer')
const DataViewByteOffset = getter(DataView.prototype, 'byteOffset')
const DataViewByteLength = getter(DataView.prototype, 'byteLength')
const ArrayBufferByteLength = getter(ArrayBuffer.prototype, 'byteLength')
const SharedArrayBufferByteLength = getter(SharedArrayBuffer.prototype, 'byteLength')
// The engine keeps these two in the context: a data property that server code puts in their place does not change
// them; only these captured accessors do.
const getPrepareStackTrace = getter(Error, 'prepareStackTrace')
const setPrepareStackTrace = setter(Error, 'prepareStackTrace')
const getStackTraceLimit = getter(Error, 'stackTraceLimit')
const setStackTraceLimit = setter(Error, 'stackTraceLimit')
const getStack = getter(Error.prototype, 'stack')

// The call-site objects of the engine (QuickJS-ng gives V8's form to a `prepareStackTrace` function). The module
// reads the place of a frame from them, so the names of functions, which server code sets, never take part.
const returnSites = (error, sites) => sites
const sampleSites = (() => {
    const prepare = getPrepareStackTrace(ErrorConstructor)
    setPrepareStackTrace(ErrorConstructor, returnSites)
    try {
        return getStack(new ErrorConstructor())
    } finally {
        setPrepareStackTrace(ErrorConstructor, prepare)
    }
})()
const CallSitePrototype = ReflectGetPrototypeOf(sampleSites[0])
const CallSiteIsNative = uncurry(CallSitePrototype.isNative)
const CallSiteFileName = uncurry(CallSitePrototype.getFileName)
const CallSiteLineNumber = uncurry(CallSitePrototype.getLineNumber)
const CallSiteColumnNumber = uncurry(CallSitePrototype.getColumnNumber)

/** Defines an own data property that a setter of a prototype cannot see. */
function defineValue(object, key, value) {
    ReflectDefineProperty(object, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true })
}

// The functions of the table, by index: `{ kind, operation, run }`. A call of Rust names its function by its index.
const table = new MapConstructor()

// The limits of the texts of a registration, in UTF-16 units. Rust checks the same limits in bytes.
const MAX_ADDRESS_UNITS = 256
const MAX_OPERATION_UNITS = 16
const MAX_JOB_UNITS = 64
const MAX_POSITION_UNITS = 512

// The longest text of one log field, in UTF-16 units. Rust also cuts each field to 8 KiB of UTF-8.
const MAX_LOG_UNITS = 8 * 1024

/** The error of a primitive (spec 14.1): an `Error` with `code`, `message`, and `field` and `reason` when they apply. */
class FerrobaseError extends ErrorConstructor {
    constructor(code, message, options) {
        super(message)
        defineValue(this, 'name', 'FerrobaseError')
        defineValue(this, 'code', code)
        if (options !== undefined && options.field !== undefined) defineValue(this, 'field', options.field)
        if (options !== undefined && options.reason !== undefined) defineValue(this, 'reason', options.reason)
    }
}

function unavailable(name, why) {
    return new FerrobaseError('unavailable_here', `${name} does not work here: ${why}`)
}

const AT_LOAD = 'a primitive does not work while the entry module loads, so that each runtime gets the same table'

/**
 * The position `file:line:column` of the first frame that is not native and not in this module: the caller of the
 * registration. The frames are the engine's call-site objects: this module's own `prepareStackTrace` returns them,
 * and it and the `stackTraceLimit` replace those of server code for the time of the capture only, through the captured
 * accessors. The file, the line and the column come from the call site, not from a text that holds a function name.
 */
function callerPosition() {
    const prepare = getPrepareStackTrace(ErrorConstructor)
    const limit = getStackTraceLimit(ErrorConstructor)
    let sites
    try {
        setPrepareStackTrace(ErrorConstructor, returnSites)
        setStackTraceLimit(ErrorConstructor, 10)
        sites = getStack(new ErrorConstructor())
    } catch {
        sites = undefined
    } finally {
        setPrepareStackTrace(ErrorConstructor, prepare)
        setStackTraceLimit(ErrorConstructor, limit)
    }
    if (!ArrayIsArray(sites)) return 'unknown'
    for (let i = 0; i < sites.length; i++) {
        const site = sites[i]
        if (CallSiteIsNative(site)) continue
        const file = CallSiteFileName(site)
        if (typeof file !== 'string' || file === 'ferrobase:server') continue
        const place = `${file}:${CallSiteLineNumber(site)}:${CallSiteColumnNumber(site)}`
        return place.length > MAX_POSITION_UNITS ? StringSlice(place, 0, MAX_POSITION_UNITS) : place
    }
    return 'unknown'
}

/** Puts the text `value` in `record[key]` when it is a text within `limit`; a longer text is named in `tooLong`. */
function putText(record, key, value, limit) {
    if (typeof value !== 'string') return
    if (value.length > limit) {
        if (record.tooLong === null) record.tooLong = key
        return
    }
    record[key] = value
}

function register(kind, name, collection, operation, job, attempts, run) {
    const record = {
        __proto__: null,
        kind,
        collection: null,
        operation: null,
        job: null,
        attempts,
        function: typeof run === 'function',
        position: callerPosition(),
        tooLong: null,
    }
    putText(record, 'collection', collection, MAX_ADDRESS_UNITS)
    putText(record, 'operation', operation, MAX_OPERATION_UNITS)
    putText(record, 'job', job, MAX_JOB_UNITS)
    const index = native.register(record)
    if (index === -1) throw unavailable(name, 'a registration works only while the entry module loads')
    if (index === -2) throw new RangeErrorConstructor(`${name}: the bundle makes too many registrations`)
    MapSet(table, index, { __proto__: null, kind, operation, run })
}

/** The `attempts` option as Rust reads it: null when it is not given, NaN when it cannot be a number of attempts. */
function attemptsOf(options) {
    if (options === undefined) return null
    if (options === null || typeof options !== 'object') return NaN
    const attempts = options.attempts
    if (attempts === undefined) return null
    return typeof attempts === 'number' ? attempts : NaN
}

/** The text of a log argument. A log call must never change a result, so each failure gives a fixed text. */
function logText(value) {
    if (typeof value === 'string') return value
    try {
        const json = JSONStringify(value)
        if (json !== undefined) return json
    } catch {}
    try {
        return StringConstructor(value)
    } catch {
        return '[unprintable]'
    }
}

/** At most `MAX_LOG_UNITS` units, and well formed (a lone surrogate is not UTF-8). */
function logCut(text) {
    const short = text.length > MAX_LOG_UNITS ? StringSlice(text, 0, MAX_LOG_UNITS) : text
    return StringToWellFormed(short)
}

function emit(level, context, message, extra) {
    try {
        native.log(level, logCut(logText(context)), logCut(logText(message)), extra === undefined ? undefined : logCut(logText(extra)))
    } catch {
        try {
            native.log(level, 'console', '[unprintable log call]', undefined)
        } catch {}
    }
}

export const hooks = ObjectFreeze({
    guard(collection, operation, run) {
        register('guard', 'hooks.guard', collection, operation, null, null, run)
    },
    before(collection, operation, run) {
        register('before', 'hooks.before', collection, operation, null, null, run)
    },
    beforeCommit(collection, run) {
        register('beforeCommit', 'hooks.beforeCommit', collection, null, null, null, run)
    },
    after(collection, operation, run) {
        register('after', 'hooks.after', collection, operation, null, null, run)
    },
})

export const jobs = ObjectFreeze({
    define(name, run, options) {
        register('job', 'jobs.define', null, null, name, attemptsOf(options), run)
    },
    enqueue() {
        throw unavailable('jobs.enqueue', AT_LOAD)
    },
})

function primitive(name) {
    return function () {
        throw unavailable(name, AT_LOAD)
    }
}

export const db = ObjectFreeze({
    get: primitive('db.get'),
    find: primitive('db.find'),
    create: primitive('db.create'),
    update: primitive('db.update'),
    delete: primitive('db.delete'),
    batch: primitive('db.batch'),
    as: primitive('db.as'),
    sql: primitive('db.sql'),
    transaction: primitive('db.transaction'),
})

export const can = primitive('can')
export const authorize = primitive('authorize')
export const reject = primitive('reject')
export const newId = primitive('newId')

/** A view of `db` in the context of a call. Each function throws `unavailable_here` until the database primitive. */
function callDb(view) {
    const why = `the database primitive (${view}) is not in this version yet`
    const unbuilt = (name) =>
        function () {
            throw unavailable(name, why)
        }
    return ObjectFreeze({
        get: unbuilt('db.get'),
        find: unbuilt('db.find'),
        create: unbuilt('db.create'),
        update: unbuilt('db.update'),
        delete: unbuilt('db.delete'),
        batch: unbuilt('db.batch'),
        as: unbuilt('db.as'),
        sql: unbuilt('db.sql'),
        transaction: unbuilt('db.transaction'),
    })
}

const readerDb = callDb('the reader view of a guard')
const transactionDb = callDb('the transaction of a hook')
const globalDb = callDb('the db of an after hook or a job')

/** The `db` of the context of a call of `kind`. */
function dbFor(kind) {
    if (kind === 'guard') return readerDb
    if (kind === 'before' || kind === 'beforeCommit') return transactionDb
    return globalDb
}

/**
 * The entry function of the calls. Rust calls it with the kind and the index of the registration and the context
 * object as JSON text; its promise gives the JSON text of the result (`null` for `undefined`), and for a create or
 * update `before` hook the JSON text of the record after the call. The function of the registration runs at once, so
 * that its synchronous part is in the first turn of the call.
 */
async function runCall(kind, index, input) {
    const entry = MapGet(table, index)
    if (entry === undefined || entry.kind !== kind) {
        throw new ErrorConstructor(`the call names the ${kind} function ${index}, which the table does not have`)
    }
    if (typeof entry.run !== 'function') {
        throw new TypeErrorConstructor(`the ${kind} registration ${index} has no function`)
    }
    const context = JSONParse(input)
    defineValue(context, 'db', dbFor(kind))
    const value = await entry.run(context)
    const result = JSONStringify(value)
    let record = null
    if (kind === 'before' && (entry.operation === 'create' || entry.operation === 'update')) {
        const text = JSONStringify(context.record)
        if (text !== undefined) record = text
    }
    return { __proto__: null, result: result === undefined ? 'null' : result, record }
}

native.setEntry(runCall)

export const log = ObjectFreeze({
    debug(context, message, extra) {
        emit('debug', context, message, extra)
    },
    info(context, message, extra) {
        emit('info', context, message, extra)
    },
    warn(context, message, extra) {
        emit('warn', context, message, extra)
    },
    error(context, message, extra) {
        emit('error', context, message, extra)
    },
})

// The globals of part 3a (spec 6.7).

function consoleCall(...args) {
    let line = ''
    for (let i = 0; i < args.length && line.length <= MAX_LOG_UNITS; i++) {
        if (i > 0) line += ' '
        // Each part is cut first, so that a call costs no more than the cut of its text.
        line += logCut(logText(args[i]))
    }
    emit('info', 'console', line, undefined)
}

const console = {
    log: consoleCall,
    info: consoleCall,
    warn: consoleCall,
    error: consoleCall,
    debug: consoleCall,
}

const INTEGER_TAGS = ObjectFreeze([
    'Int8Array',
    'Uint8Array',
    'Uint8ClampedArray',
    'Int16Array',
    'Uint16Array',
    'Int32Array',
    'Uint32Array',
    'BigInt64Array',
    'BigUint64Array',
])

function isIntegerTag(tag) {
    for (let i = 0; i < INTEGER_TAGS.length; i++) {
        if (INTEGER_TAGS[i] === tag) return true
    }
    return false
}

function getRandomValues(view) {
    if (!isIntegerTag(TypedArrayTag(view))) {
        throw new TypeErrorConstructor('crypto.getRandomValues: the argument must be an integer typed array')
    }
    const length = TypedArrayByteLength(view)
    if (length > 65536) {
        throw new DOMExceptionConstructor(`crypto.getRandomValues: ${length} bytes is more than the limit of 65536`, 'QuotaExceededError')
    }
    const target = new Uint8ArrayConstructor(TypedArrayBuffer(view), TypedArrayByteOffset(view), length)
    TypedArraySet(target, new Uint8ArrayConstructor(native.randomBytes(length)))
    return view
}

function randomUUID() {
    const bytes = getRandomValues(new Uint8ArrayConstructor(16))
    bytes[6] = (bytes[6] & 0x0f) | 0x40
    bytes[8] = (bytes[8] & 0x3f) | 0x80
    let hex = ''
    for (let i = 0; i < 16; i++) hex += StringPadStart(NumberToString(bytes[i], 16), 2, '0')
    return `${StringSlice(hex, 0, 8)}-${StringSlice(hex, 8, 12)}-${StringSlice(hex, 12, 16)}-${StringSlice(hex, 16, 20)}-${StringSlice(hex, 20)}`
}

const crypto = { getRandomValues, randomUUID }

class TextEncoder {
    get encoding() {
        return 'utf-8'
    }

    encode(input = '') {
        const text = StringConstructor(input)
        const bytes = new Uint8ArrayConstructor(text.length * 3)
        let at = 0
        for (let i = 0; i < text.length; i++) {
            let point = StringCodePointAt(text, i)
            if (point > 0xffff) i++
            if (point >= 0xd800 && point <= 0xdfff) point = 0xfffd
            if (point < 0x80) {
                bytes[at++] = point
            } else if (point < 0x800) {
                bytes[at++] = 0xc0 | (point >> 6)
                bytes[at++] = 0x80 | (point & 0x3f)
            } else if (point < 0x10000) {
                bytes[at++] = 0xe0 | (point >> 12)
                bytes[at++] = 0x80 | ((point >> 6) & 0x3f)
                bytes[at++] = 0x80 | (point & 0x3f)
            } else {
                bytes[at++] = 0xf0 | (point >> 18)
                bytes[at++] = 0x80 | ((point >> 12) & 0x3f)
                bytes[at++] = 0x80 | ((point >> 6) & 0x3f)
                bytes[at++] = 0x80 | (point & 0x3f)
            }
        }
        const result = new Uint8ArrayConstructor(at)
        TypedArraySet(result, new Uint8ArrayConstructor(TypedArrayBuffer(bytes), 0, at))
        return result
    }
}

const UTF_8_LABELS = ObjectFreeze(['utf-8', 'utf8', 'unicode-1-1-utf-8'])

function isUtf8Label(label) {
    const name = StringToLowerCase(StringTrim(StringConstructor(label)))
    for (let i = 0; i < UTF_8_LABELS.length; i++) {
        if (UTF_8_LABELS[i] === name) return true
    }
    return false
}

function bytesOf(input) {
    if (input === undefined) return new Uint8ArrayConstructor(0)
    if (ArrayBufferIsView(input)) {
        if (TypedArrayTag(input) !== undefined) {
            return new Uint8ArrayConstructor(TypedArrayBuffer(input), TypedArrayByteOffset(input), TypedArrayByteLength(input))
        }
        return new Uint8ArrayConstructor(DataViewBuffer(input), DataViewByteOffset(input), DataViewByteLength(input))
    }
    try {
        ArrayBufferByteLength(input)
        return new Uint8ArrayConstructor(input)
    } catch {}
    try {
        SharedArrayBufferByteLength(input)
        return new Uint8ArrayConstructor(input)
    } catch {}
    throw new TypeErrorConstructor('TextDecoder.decode: the input must be an ArrayBuffer or a view of one')
}

class TextDecoder {
    #fatal
    #ignoreBOM

    constructor(label = 'utf-8', options = {}) {
        if (!isUtf8Label(label)) {
            throw new RangeErrorConstructor(`TextDecoder: the encoding ${StringConstructor(label)} is not supported; only utf-8 is`)
        }
        this.#fatal = !!options?.fatal
        this.#ignoreBOM = !!options?.ignoreBOM
    }

    get encoding() {
        return 'utf-8'
    }

    get fatal() {
        return this.#fatal
    }

    get ignoreBOM() {
        return this.#ignoreBOM
    }

    /** The UTF-8 decoder of the Encoding Standard, with no stream state. */
    decode(input, options) {
        if (options?.stream) throw new TypeErrorConstructor('TextDecoder.decode: the stream option is not supported')
        const bytes = bytesOf(input)
        const units = new Uint16ArrayConstructor(4096)
        let count = 0
        let text = ''
        const flush = () => {
            text += ReflectApply(StringFromCharCode, null, new Uint16ArrayConstructor(TypedArrayBuffer(units), 0, count))
            count = 0
        }
        const push = (point) => {
            if (count >= 4094) flush()
            if (point > 0xffff) {
                point -= 0x10000
                units[count++] = 0xd800 | (point >> 10)
                units[count++] = 0xdc00 | (point & 0x3ff)
            } else {
                units[count++] = point
            }
        }
        const bad = () => {
            if (this.#fatal) throw new TypeErrorConstructor('TextDecoder.decode: the input is not valid UTF-8')
            push(0xfffd)
        }
        let point = 0
        let needed = 0
        let seen = 0
        let lower = 0x80
        let upper = 0xbf
        for (let i = 0; i < bytes.length; i++) {
            const byte = bytes[i]
            if (needed === 0) {
                if (byte <= 0x7f) {
                    push(byte)
                } else if (byte >= 0xc2 && byte <= 0xdf) {
                    needed = 1
                    point = byte & 0x1f
                } else if (byte >= 0xe0 && byte <= 0xef) {
                    if (byte === 0xe0) lower = 0xa0
                    if (byte === 0xed) upper = 0x9f
                    needed = 2
                    point = byte & 0x0f
                } else if (byte >= 0xf0 && byte <= 0xf4) {
                    if (byte === 0xf0) lower = 0x90
                    if (byte === 0xf4) upper = 0x8f
                    needed = 3
                    point = byte & 0x07
                } else {
                    bad()
                }
                continue
            }
            if (byte < lower || byte > upper) {
                point = 0
                needed = 0
                seen = 0
                lower = 0x80
                upper = 0xbf
                bad()
                i--
                continue
            }
            lower = 0x80
            upper = 0xbf
            point = (point << 6) | (byte & 0x3f)
            seen++
            if (seen === needed) {
                push(point)
                point = 0
                needed = 0
                seen = 0
            }
        }
        if (needed !== 0) bad()
        flush()
        if (!this.#ignoreBOM && StringCharCodeAt(text, 0) === 0xfeff) return StringSlice(text, 1)
        return text
    }
}

function unavailableGlobal(name) {
    return function () {
        throw unavailable(name, 'part 3a of the server has no network and no timers')
    }
}

const globals = [
    ['console', console],
    ['crypto', crypto],
    ['TextEncoder', TextEncoder],
    ['TextDecoder', TextDecoder],
    ['fetch', unavailableGlobal('fetch')],
    ['setTimeout', unavailableGlobal('setTimeout')],
    ['setInterval', unavailableGlobal('setInterval')],
    ['clearTimeout', unavailableGlobal('clearTimeout')],
    ['clearInterval', unavailableGlobal('clearInterval')],
]

for (let i = 0; i < globals.length; i++) {
    ReflectDefineProperty(globalThis, globals[i][0], { __proto__: null, value: globals[i][1], writable: true, configurable: true, enumerable: false })
}

// A high-resolution clock is not in the list of section 6.7: `Date` is the clock of server code.
delete globalThis.performance

// The test-only object `__test` (feature `test-support`). Its functions work at a load too.
// - wait(name): a request with the text `wait:<name>` that the test answers; a promise of the answer.
// - mark(name): the event `Request` with the text `mark:<name>`; nothing awaits an answer, and no request stays open.
// - block(name): the event `Request` with the text `block:<name>`, then the thread waits until the test opens the gate.
// - loads(): the number of loads of the bundle on the thread.
// - flag(name): true while the test sets the flag `name`.
// - panic(): a panic in a native function.
// - leak(): keeps a JS value of the runtime in Rust, in a cell that the drop of the runtime does not clear.
if (native.test !== undefined) {
    const test = native.test
    const testObject = ObjectFreeze({
        wait(name) {
            return native.request('wait:' + StringConstructor(name))
        },
        mark(name) {
            test.mark('mark:' + StringConstructor(name))
        },
        block(name) {
            test.block(StringConstructor(name))
        },
        loads() {
            return test.loads()
        },
        flag(name) {
            return test.flag(StringConstructor(name))
        },
        panic() {
            test.panic()
        },
        leak() {
            test.leak()
        },
    })
    ReflectDefineProperty(globalThis, '__test', { __proto__: null, value: testObject, writable: false, configurable: false, enumerable: false })
}



