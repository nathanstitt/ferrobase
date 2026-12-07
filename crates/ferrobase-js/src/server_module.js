// The JS half of the module `ferrobase:server` (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6 and 14.1).
// Rust declares this text as the module `ferrobase:server` and evaluates it before the bundle. It also sets the
// globals of part 3a (section 6.7) and the guards of the native loops. The native functions come from the global
// `__ferrobaseNative`, which this module takes and removes before any code of the app runs.
//
// Server code runs after this module and can change each global and each prototype. So this module takes, at its
// start, each intrinsic that it uses later, and calls it only through these captured references. It does not use a
// syntax that calls a replaceable method (`for...of`, spread of an array, an array assignment past its end).
//
// The native functions:
// - register(record): the index of the registration, -1 when the table is closed (after the load), -2 past the
//   largest number of registrations. `record` has no prototype, so Rust reads only its own data properties.
// - log(level, context, message, extra): one event with the target `ferrobase::server_code`.
// - randomBytes(count): an ArrayBuffer of `count` random bytes.
// - isProxy(value): true for a Proxy.
// - guards: false only in the tests of the native loops.

const native = globalThis.__ferrobaseNative
delete globalThis.__ferrobaseNative

// The captured intrinsics.
const ReflectApply = Reflect.apply
const ReflectDefineProperty = Reflect.defineProperty
const ReflectGetOwnPropertyDescriptor = Reflect.getOwnPropertyDescriptor
const ReflectGetPrototypeOf = Reflect.getPrototypeOf
const ObjectFreeze = Object.freeze
const ObjectHasOwn = Object.hasOwn
const StringConstructor = String
const StringFromCharCode = String.fromCharCode
const JSONStringify = JSON.stringify
const MapConstructor = Map
const ErrorConstructor = Error
const TypeErrorConstructor = TypeError
const RangeErrorConstructor = RangeError
const DOMExceptionConstructor = DOMException
const Uint8ArrayConstructor = Uint8Array
const Uint16ArrayConstructor = Uint16Array
const ArrayBufferIsView = ArrayBuffer.isView
const ArrayIsArray = Array.isArray
const ArrayPrototype = Array.prototype
const ObjectConstructor = Object
const ReflectConstruct = Reflect.construct
const MathTrunc = Math.trunc
const JSONObject = JSON
const JSONIsRawJSON = JSON.isRawJSON
const SetConstructor = Set
const SymbolIterator = Symbol.iterator
const SymbolSpecies = Symbol.species
const TypedArrayPrototype = ReflectGetPrototypeOf(Uint8Array.prototype)

/** `fn` as a function that takes its receiver as the first argument. */
const uncurry = (fn) => (self, ...args) => ReflectApply(fn, self, args)
const getter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).get)
const setter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).set)

const StringSlice = uncurry(String.prototype.slice)
const StringIndexOf = uncurry(String.prototype.indexOf)
const StringLastIndexOf = uncurry(String.prototype.lastIndexOf)
const StringStartsWith = uncurry(String.prototype.startsWith)
const StringEndsWith = uncurry(String.prototype.endsWith)
const StringTrim = uncurry(String.prototype.trim)
const StringToLowerCase = uncurry(String.prototype.toLowerCase)
const StringToWellFormed = uncurry(String.prototype.toWellFormed)
const StringCodePointAt = uncurry(String.prototype.codePointAt)
const StringCharCodeAt = uncurry(String.prototype.charCodeAt)
const StringPadStart = uncurry(String.prototype.padStart)
const NumberToString = uncurry(Number.prototype.toString)
const MapSet = uncurry(Map.prototype.set)
const SetAdd = uncurry(Set.prototype.add)
const SetHas = uncurry(Set.prototype.has)
const NumberValueOf = uncurry(Number.prototype.valueOf)
const StringValueOf = uncurry(String.prototype.valueOf)
const BooleanValueOf = uncurry(Boolean.prototype.valueOf)
const BigIntValueOf = uncurry(BigInt.prototype.valueOf)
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

/** Defines an own data property that a setter of a prototype cannot see. */
function defineValue(object, key, value) {
    ReflectDefineProperty(object, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true })
}

// The functions of the table, by index. A call of Rust names its function by its index.
const table = new MapConstructor()

// The limits of the texts of a registration, in UTF-16 units. Rust checks the same limits in bytes.
const MAX_ADDRESS_UNITS = 256
const MAX_OPERATION_UNITS = 16
const MAX_JOB_UNITS = 64
const MAX_POSITION_UNITS = 512

// The longest text of one log field, in UTF-16 units. Rust also cuts each field to 8 KiB of UTF-8.
const MAX_LOG_UNITS = 8 * 1024

// The largest length of an array or an array-like that a guarded native function accepts (see the guards below).
const MAX_NATIVE_LENGTH = 2 ** 24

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

/** The text of a stack frame's place: `server/index.js:12:7` of `    at name (server/index.js:12:7)`. */
function placeOf(line) {
    const frame = StringTrim(line)
    if (!StringStartsWith(frame, 'at ')) return null
    const open = StringLastIndexOf(frame, '(')
    return open >= 0 && StringEndsWith(frame, ')') ? StringSlice(frame, open + 1, frame.length - 1) : StringSlice(frame, 3)
}

/**
 * The position of the first frame of the stack that is not in this module: the caller of the registration. The stack
 * is made in the engine's own format: a `prepareStackTrace` and a `stackTraceLimit` of server code are set aside for
 * the time of the capture, through the captured accessors.
 */
function callerPosition() {
    const prepare = getPrepareStackTrace(ErrorConstructor)
    const limit = getStackTraceLimit(ErrorConstructor)
    let stack
    try {
        setPrepareStackTrace(ErrorConstructor, undefined)
        setStackTraceLimit(ErrorConstructor, 10)
        stack = getStack(new ErrorConstructor())
    } catch {
        stack = undefined
    } finally {
        setPrepareStackTrace(ErrorConstructor, prepare)
        setStackTraceLimit(ErrorConstructor, limit)
    }
    if (typeof stack !== 'string') return 'unknown'
    let start = 0
    while (start < stack.length) {
        let end = StringIndexOf(stack, '\n', start)
        if (end < 0) end = stack.length
        const place = placeOf(StringSlice(stack, start, end))
        start = end + 1
        if (place === null || StringStartsWith(place, 'ferrobase:server:') || place === 'native') continue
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
    MapSet(table, index, run)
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
        // The guarded form (below): a log call of a huge sparse array must not hold the thread.
        const json = stringifyJson(value)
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
        line += logText(args[i])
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

// The guards of the native loops. QuickJS-ng runs these functions in a loop in C that does not call the interrupt
// handler, up to the `length` of the receiver: on a sparse array or an array-like with a length of 2^32 or 2^53 they
// run past the time limit, and the host must abandon the thread (`RuntimeThread`). The test `tests/native_loops.rs`
// finds them. A guard refuses, with a `RangeError`, a receiver whose length is more than `MAX_NATIVE_LENGTH`, or whose
// length it cannot read the same way that the native function reads it next (a proxy, a getter, a value that is not a
// number). A real array that fits in the memory limit is never that long. The original function is kept only in the
// guard's closure, so server code cannot call it.
//
// - The functions that loop over their receiver only.
const GUARDED_ARRAY_FUNCTIONS = ObjectFreeze([
    'copyWithin',
    'join',
    'reverse',
    'shift',
    'slice',
    'sort',
    'splice',
    'toLocaleString',
    'unshift',
    // The iterators: a spread, `Array.from` or a destructuring of the iterator loops in C. The guard checks the
    // receiver when the iterator is made.
    'values',
    'keys',
    'entries',
])
// - `concat` also loops over each argument that it spreads: each object argument is checked.
// - `flat` and `flatMap` go into each nested array: they are JS (below), with the same length check at each level.
// - `JSON.stringify` loops over each array of the value: it is called with a replacer function, so that the engine
//   calls JS for each value (the interrupt then works), and an array longer than the limit is refused.

function refuseLength(name, why) {
    return new RangeErrorConstructor(
        `${name}: ${why}; the server refuses it, because this function cannot stop at the time limit (the largest length is ${MAX_NATIVE_LENGTH})`,
    )
}

/** Throws when the native function would loop over more than `MAX_NATIVE_LENGTH` elements of `receiver`. */
function checkLength(receiver, name) {
    if (receiver === null || receiver === undefined) return
    if (typeof receiver === 'string') {
        if (receiver.length > MAX_NATIVE_LENGTH) throw refuseLength(name, `a text of ${receiver.length} units`)
        return
    }
    if (typeof receiver !== 'object' && typeof receiver !== 'function') return
    if (!native.isProxy(receiver) && TypedArrayTag(receiver) !== undefined) return
    let holder = receiver
    while (holder !== null) {
        if (native.isProxy(holder)) throw refuseLength(name, 'a proxy')
        const own = ReflectGetOwnPropertyDescriptor(holder, 'length')
        if (own !== undefined) {
            if (!ObjectHasOwn(own, 'value')) throw refuseLength(name, 'a length that a getter gives')
            const length = own.value
            if (typeof length !== 'number') throw refuseLength(name, 'a length that is not a number')
            if (length > MAX_NATIVE_LENGTH) throw refuseLength(name, `a length of ${length}`)
            return
        }
        holder = ReflectGetPrototypeOf(holder)
    }
}

/** Puts `value` in the place of `key` of `object`, as a method (not enumerable), with the name and length of `like`. */
function install(object, key, value, like) {
    ReflectDefineProperty(value, 'length', { __proto__: null, value: like.length, configurable: true })
    ReflectDefineProperty(object, key, { __proto__: null, value, writable: true, enumerable: false, configurable: true })
}

/** A function with the name `name` that runs `body` with its receiver and its arguments (not a constructor). */
function named(name, body) {
    return {
        [name](...args) {
            return body(this, args)
        },
    }[name]
}

function guard(name, checkArguments) {
    const original = ReflectGetOwnPropertyDescriptor(ArrayPrototype, name).value
    const label = `Array.prototype.${name}`
    const wrapper = named(name, (receiver, args) => {
        checkLength(receiver, label)
        if (checkArguments) {
            for (let i = 0; i < args.length; i++) checkLength(args[i], label)
        }
        return ReflectApply(original, receiver, args)
    })
    install(ArrayPrototype, name, wrapper, original)
    return wrapper
}

/** `LengthOfArrayLike` of the specification, refused past `MAX_NATIVE_LENGTH`. */
function lengthOf(object, name) {
    const number = +object.length
    const length = number !== number || number <= 0 ? 0 : MathTrunc(number)
    if (length > MAX_NATIVE_LENGTH) throw refuseLength(name, `a length of ${length}`)
    return length
}

/** `ArraySpeciesCreate(original, 0)` of the specification. */
function arraySpeciesCreate(original) {
    if (!ArrayIsArray(original)) return []
    let constructor = original.constructor
    if (constructor !== null && (typeof constructor === 'object' || typeof constructor === 'function')) {
        constructor = constructor[SymbolSpecies]
        if (constructor === null) constructor = undefined
    }
    if (constructor === undefined) return []
    return ReflectConstruct(constructor, [0])
}

/** `FlattenIntoArray` of the specification, in JS, so that the interrupt can stop it. */
function flattenIntoArray(target, source, sourceLength, start, depth, mapper, thisArgument, name) {
    let targetIndex = start
    for (let sourceIndex = 0; sourceIndex < sourceLength; sourceIndex++) {
        const key = `${sourceIndex}`
        if (!(key in source)) continue
        let element = source[key]
        if (mapper !== undefined) element = ReflectApply(mapper, thisArgument, [element, sourceIndex, source])
        if (depth > 0 && ArrayIsArray(element)) {
            targetIndex = flattenIntoArray(target, element, lengthOf(element, name), targetIndex, depth - 1, undefined, undefined, name)
        } else {
            if (targetIndex >= 2 ** 53 - 1) throw new TypeErrorConstructor(`${name}: the result is too long`)
            if (!ReflectDefineProperty(target, `${targetIndex}`, { __proto__: null, value: element, writable: true, enumerable: true, configurable: true })) {
                throw new TypeErrorConstructor(`${name}: the result cannot take an element`)
            }
            targetIndex++
        }
    }
    return targetIndex
}

function toObject(value, name) {
    if (value === null || value === undefined) throw new TypeErrorConstructor(`${name} called on null or undefined`)
    return ObjectConstructor(value)
}

const flat = named('flat', (receiver, args) => {
    const name = 'Array.prototype.flat'
    const source = toObject(receiver, name)
    const sourceLength = lengthOf(source, name)
    let depth = 1
    if (args.length > 0 && args[0] !== undefined) {
        const number = +args[0]
        depth = number !== number ? 0 : number === Infinity ? Infinity : number === -Infinity ? 0 : MathTrunc(number)
        if (depth < 0) depth = 0
    }
    const target = arraySpeciesCreate(source)
    flattenIntoArray(target, source, sourceLength, 0, depth, undefined, undefined, name)
    return target
})

const flatMap = named('flatMap', (receiver, args) => {
    const name = 'Array.prototype.flatMap'
    const source = toObject(receiver, name)
    const sourceLength = lengthOf(source, name)
    const mapper = args[0]
    if (typeof mapper !== 'function') throw new TypeErrorConstructor(`${name}: the mapper is not a function`)
    const target = arraySpeciesCreate(source)
    flattenIntoArray(target, source, sourceLength, 0, 1, mapper, args[1], name)
    return target
})

/** True for a `Number`, `String`, `Boolean` or `BigInt` object, which JSON writes as its primitive. */
function isBoxedPrimitive(value) {
    const unboxers = [NumberValueOf, StringValueOf, BooleanValueOf, BigIntValueOf]
    for (let i = 0; i < unboxers.length; i++) {
        try {
            unboxers[i](value)
            return true
        } catch {}
    }
    return false
}

/** True for a `Number` or `String` object: an item of a property list that counts as its text. */
function isNumberOrStringObject(value) {
    try {
        NumberValueOf(value)
        return true
    } catch {}
    try {
        StringValueOf(value)
        return true
    } catch {}
    return false
}

/** The property list of an array replacer (`SerializeJSON` of the specification), in its order, with no repeat. */
function propertyList(replacer) {
    const seen = new SetConstructor()
    const keys = []
    let count = 0
    const length = lengthOf(replacer, 'JSON.stringify')
    for (let i = 0; i < length; i++) {
        const item = replacer[i]
        let key
        if (typeof item === 'string') key = item
        else if (typeof item === 'number') key = `${item}`
        else if (item !== null && typeof item === 'object' && isNumberOrStringObject(item)) key = StringConstructor(item)
        if (key !== undefined && !SetHas(seen, key)) {
            SetAdd(seen, key)
            defineValue(keys, count++, key)
        }
    }
    return { keys, count }
}

/** The check of each value that JSON writes: an array longer than the limit is refused before the engine loops on it. */
function checkJsonValue(value) {
    if (ArrayIsArray(value) && !native.isProxy(value) && value.length > MAX_NATIVE_LENGTH) {
        throw refuseLength('JSON.stringify', `an array of length ${value.length}`)
    }
}

const JSONStringifyOriginal = JSONStringify

/** `JSON.stringify` with a replacer function in each case, so that the engine calls JS for each value it writes. */
function stringifyJson(value, replacer, space) {
    let check
    if (typeof replacer === 'function') {
        check = function (key, item) {
            const replaced = ReflectApply(replacer, this, [key, item])
            checkJsonValue(replaced)
            return replaced
        }
    } else if (ArrayIsArray(replacer)) {
        const list = propertyList(replacer)
        check = (key, item) => {
            checkJsonValue(item)
            if (item === null || typeof item !== 'object' || ArrayIsArray(item) || isBoxedPrimitive(item) || JSONIsRawJSON(item)) return item
            const picked = {}
            for (let i = 0; i < list.count; i++) {
                const name = list.keys[i]
                const property = item[name]
                if (property !== undefined) defineValue(picked, name, property)
            }
            return picked
        }
    } else {
        check = (key, item) => {
            checkJsonValue(item)
            return item
        }
    }
    return ReflectApply(JSONStringifyOriginal, JSONObject, [value, check, space])
}

if (native.guards) {
    for (let i = 0; i < GUARDED_ARRAY_FUNCTIONS.length; i++) {
        const name = GUARDED_ARRAY_FUNCTIONS[i]
        const wrapper = guard(name, false)
        // `Array.prototype[Symbol.iterator]` is the same function as `values`.
        if (name === 'values') install(ArrayPrototype, SymbolIterator, wrapper, wrapper)
    }
    guard('concat', true)
    install(ArrayPrototype, 'flat', flat, { length: 0 })
    install(ArrayPrototype, 'flatMap', flatMap, { length: 1 })
    install(JSONObject, 'stringify', named('stringify', (receiver, args) => stringifyJson(args[0], args[1], args[2])), { length: 3 })
}
