// The JS half of the module `ferrobase:server` (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6 and 14.1).
// Rust declares this text as the module `ferrobase:server` and evaluates it before the bundle. It also sets the
// globals of part 3a (section 6.7). The native functions come from the global `__ferrobaseNative`, which this module
// takes and removes before any code of the app runs.
//
// The native functions:
// - register(kind, collection, operation, job, attempts, isFunction, position): the index of the registration, or -1
//   when the table is closed (after the load).
// - log(level, context, message, extra): one event with the target `ferrobase::server_code`.
// - randomBytes(count): an ArrayBuffer of `count` random bytes.

const native = globalThis.__ferrobaseNative
delete globalThis.__ferrobaseNative

// The functions of the table. A call of Rust names its function by its index.
const table = []

// The longest text of one log field, in UTF-16 units. Rust also cuts each field to 8 KiB of UTF-8.
const MAX_LOG_UNITS = 8 * 1024

// Taken before the app runs, so that a replaced global `Error` does not change the positions.
const ErrorConstructor = Error

/** The error of a primitive (spec 14.1): an `Error` with `code`, `message`, and `field` and `reason` when they apply. */
class FerrobaseError extends Error {
    constructor(code, message, options) {
        super(message)
        this.name = 'FerrobaseError'
        this.code = code
        if (options !== undefined && options.field !== undefined) this.field = options.field
        if (options !== undefined && options.reason !== undefined) this.reason = options.reason
    }
}

function unavailable(name, why) {
    return new FerrobaseError('unavailable_here', `${name} does not work here: ${why}`)
}

const AT_LOAD = 'a primitive does not work while the entry module loads, so that each runtime gets the same table'

/** The position of the first frame of the stack that is not in this module: the caller of the registration. */
function callerPosition() {
    let stack
    try {
        stack = String(new ErrorConstructor().stack)
    } catch {
        return 'unknown'
    }
    for (const line of stack.split('\n')) {
        const frame = line.trim()
        if (!frame.startsWith('at ')) continue
        const open = frame.lastIndexOf('(')
        const place = open >= 0 && frame.endsWith(')') ? frame.slice(open + 1, -1) : frame.slice(3)
        if (place.startsWith('ferrobase:server:') || place === 'native') continue
        return place.slice(0, 512)
    }
    return 'unknown'
}

function textOrNull(value) {
    return typeof value === 'string' ? value : null
}

function register(kind, name, collection, operation, job, attempts, run) {
    const index = native.register(kind, textOrNull(collection), textOrNull(operation), textOrNull(job), attempts, typeof run === 'function', callerPosition())
    if (index < 0) throw unavailable(name, 'a registration works only while the entry module loads')
    table[index] = run
}

/** The `attempts` option as Rust reads it: null when it is not given, NaN when it cannot be a number of attempts. */
function attemptsOf(options) {
    if (options === undefined) return null
    if (options === null || typeof options !== 'object') return NaN
    if (options.attempts === undefined) return null
    return typeof options.attempts === 'number' ? options.attempts : NaN
}

/** The text of a log argument. A log call must never change a result, so each failure gives a fixed text. */
function logText(value) {
    if (typeof value === 'string') return value
    try {
        const json = JSON.stringify(value)
        if (json !== undefined) return json
    } catch {}
    try {
        return String(value)
    } catch {
        return '[unprintable]'
    }
}

/** At most `MAX_LOG_UNITS` units, and well formed (a lone surrogate is not UTF-8). */
function logCut(text) {
    const short = text.length > MAX_LOG_UNITS ? text.slice(0, MAX_LOG_UNITS) : text
    return short.toWellFormed()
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

export const hooks = Object.freeze({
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

export const jobs = Object.freeze({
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

export const db = Object.freeze({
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

export const log = Object.freeze({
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
    let line
    try {
        line = args.map(logText).join(' ')
    } catch {
        line = '[unprintable log call]'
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

const INTEGER_ARRAYS = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, BigInt64Array, BigUint64Array]

function getRandomValues(view) {
    if (!INTEGER_ARRAYS.some((type) => view instanceof type)) {
        throw new TypeError('crypto.getRandomValues: the argument must be an integer typed array')
    }
    if (view.byteLength > 65536) {
        throw new DOMException(`crypto.getRandomValues: ${view.byteLength} bytes is more than the limit of 65536`, 'QuotaExceededError')
    }
    new Uint8Array(view.buffer, view.byteOffset, view.byteLength).set(new Uint8Array(native.randomBytes(view.byteLength)))
    return view
}

function randomUUID() {
    const bytes = getRandomValues(new Uint8Array(16))
    bytes[6] = (bytes[6] & 0x0f) | 0x40
    bytes[8] = (bytes[8] & 0x3f) | 0x80
    let hex = ''
    for (const byte of bytes) hex += byte.toString(16).padStart(2, '0')
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

const crypto = { getRandomValues, randomUUID }

class TextEncoder {
    get encoding() {
        return 'utf-8'
    }

    encode(input = '') {
        const text = String(input)
        const bytes = new Uint8Array(text.length * 3)
        let at = 0
        for (const character of text) {
            let point = character.codePointAt(0)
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
        return bytes.slice(0, at)
    }
}

const UTF_8_LABELS = ['utf-8', 'utf8', 'unicode-1-1-utf-8']

function bytesOf(input) {
    if (input === undefined) return new Uint8Array(0)
    if (input instanceof ArrayBuffer || input instanceof SharedArrayBuffer) return new Uint8Array(input)
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
    throw new TypeError('TextDecoder.decode: the input must be an ArrayBuffer or a view of one')
}

class TextDecoder {
    #fatal
    #ignoreBOM

    constructor(label = 'utf-8', options = {}) {
        if (!UTF_8_LABELS.includes(String(label).trim().toLowerCase())) {
            throw new RangeError(`TextDecoder: the encoding ${String(label)} is not supported; only utf-8 is`)
        }
        this.#fatal = Boolean(options?.fatal)
        this.#ignoreBOM = Boolean(options?.ignoreBOM)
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
        if (options?.stream) throw new TypeError('TextDecoder.decode: the stream option is not supported')
        const bytes = bytesOf(input)
        const units = []
        let text = ''
        const push = (point) => {
            if (point > 0xffff) {
                point -= 0x10000
                units.push(0xd800 | (point >> 10), 0xdc00 | (point & 0x3ff))
            } else {
                units.push(point)
            }
            if (units.length >= 4096) {
                text += String.fromCharCode(...units)
                units.length = 0
            }
        }
        const bad = () => {
            if (this.#fatal) throw new TypeError('TextDecoder.decode: the input is not valid UTF-8')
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
        text += String.fromCharCode(...units)
        if (!this.#ignoreBOM && text.charCodeAt(0) === 0xfeff) return text.slice(1)
        return text
    }
}

function unavailableGlobal(name) {
    return function () {
        throw unavailable(name, 'part 3a of the server has no network and no timers')
    }
}

const globals = {
    console,
    crypto,
    TextEncoder,
    TextDecoder,
    fetch: unavailableGlobal('fetch'),
    setTimeout: unavailableGlobal('setTimeout'),
    setInterval: unavailableGlobal('setInterval'),
    clearTimeout: unavailableGlobal('clearTimeout'),
    clearInterval: unavailableGlobal('clearInterval'),
}

for (const [name, value] of Object.entries(globals)) {
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true, enumerable: false })
}

// A high-resolution clock is not in the list of section 6.7: `Date` is the clock of server code.
delete globalThis.performance
