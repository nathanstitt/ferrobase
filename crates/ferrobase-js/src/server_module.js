// The JS half of server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6 and 14.1), as the module
// `ferrobase:runtime` (plan 4a-2, ruling 4). Rust declares this text and evaluates it before the bundle. It also sets the
// globals of part 3a (section 6.7). It changes two built-in functions of the engine, `JSON.stringify` and
// `JSON.parse`, which get a check of the budget of the call (G137); the bundle sees each other one as the engine gives
// it. The shared native functions come from the global `__ferrobaseNative`, which this module takes and
// removes before any code of the app runs.
//
// The module has two exports, `stage` (for Rust only) and `bind`. Each package has its own instance of
// `ferrobase:server` (`instance.js`), which calls `bind` one time: Rust calls `stage` with the natives of that package
// (`register`, `request`, `requestBytes`, `log`, each bound to the package) just before it evaluates the instance, and
// `bind` takes them from a private slot of this module and empties it. Each primitive of a package asks through those natives, so the package of a
// registration or of a request is a value of Rust, never a text of JS. The resolver of Rust lets no other module import
// this one (`resolver.rs`).
//
// Server code runs after this module and can change each global and each prototype. So this module takes, at its
// start, each intrinsic that its own internals use later, and calls it only through these captured references. It
// does not use a syntax that calls a replaceable method (`for...of`, spread of an array, an array assignment past its
// end).
//
// The native functions:
// - register(record): the index of the registration, -1 when the table is closed (after the load), -2 past the
//   largest number of registrations. `record` has no prototype, so Rust reads only its own data properties. The
//   natives of a package set its package on the registration; the shared one is for the tests.
// - log(level, context, message, extra, flags): one event with the target `ferrobase::server_code`; `flags` says that
//   `extra` was cut (1) or that JSON could not write it (2).
// - randomBytes(count): an ArrayBuffer of `count` random bytes.
// - request(text): a promise of the answer of the caller of the call that runs now. Each primitive is one request (the
//   bridge of a primitive); Rust holds the resolve and reject functions, and resolves the promise in a turn of the call.
// - setEntry(run): gives Rust the entry function of the calls, `run(kind, index, input)`, one time at the load.
// - newId(): a ULID that Rust makes; the ids of one runtime go up.
// - utf8Length(text): the bytes of the UTF-8 of `text`, with no copy in JS (`jsonBytes` and the size checks).
// - buildJson: not a function; the JSON text of the build identity of the bundle, which this module parses one time.
// - inCall(): true while the JS of a call runs (false at the load).
// - compress(target, view, finish): the compressors of `CompressionStream` (`State::compress` of `runtime.rs`).
// - test: the natives of the object `__test`, only in a build with the feature `test-support`.

// The functions of `ctx.clock` of a seed (plan seed dates, ruling 9). The module `ferrobase:seed-clock` is the file
// `client/src/seed-clock.js`; only this module can import it (`resolver.rs`). It reads no global when a function runs.
import { at as seedClockAt, dayAt as seedClockDayAt } from 'ferrobase:seed-clock'

const native = globalThis.__ferrobaseNative
delete globalThis.__ferrobaseNative

// The captured intrinsics.
const ReflectApply = Reflect.apply
const ReflectDefineProperty = Reflect.defineProperty
const ReflectDeleteProperty = Reflect.deleteProperty
const ReflectGetOwnPropertyDescriptor = Reflect.getOwnPropertyDescriptor
const ReflectGetPrototypeOf = Reflect.getPrototypeOf
const ObjectFreeze = Object.freeze
const ObjectCreate = Object.create
const ObjectKeys = Object.keys
const StringConstructor = String
const StringFromCharCode = String.fromCharCode
const NativeStringify = JSON.stringify
const NativeParse = JSON.parse
const MapConstructor = Map
const ErrorConstructor = Error
const TypeErrorConstructor = TypeError
const RangeErrorConstructor = RangeError
const TypeErrorPrototype = TypeError.prototype
const RangeErrorPrototype = RangeError.prototype
const DOMExceptionConstructor = DOMException
const Uint8ArrayConstructor = Uint8Array
const ArrayBufferIsView = ArrayBuffer.isView
const ArrayIsArray = Array.isArray
const TypedArrayPrototype = ReflectGetPrototypeOf(Uint8Array.prototype)

// `JSON.stringify` and `JSON.parse` of the app and of this module check the budget of the call (G137): the engine does
// not poll its interrupt handler in the native of either one. Method definitions have no `prototype` and are not
// constructors, as the natives.
function identity(key, value) {
    return value
}
const jsonWrappers = {
    stringify(value, replacer, space) {
        native.budget()
        // With a replacer function the native calls JS for each key, so the engine polls inside one long stringify. An
        // array replacer keeps its meaning, and then the native runs to its end.
        const each = typeof replacer === 'function' || ArrayIsArray(replacer) ? replacer : identity
        const text = NativeStringify(value, each, space)
        native.budget()
        return text
    },
    parse(text, reviver) {
        native.budget()
        const value = ReflectApply(NativeParse, undefined, arguments)
        native.budget()
        return value
    },
}
const JSONStringify = jsonWrappers.stringify
const JSONParse = jsonWrappers.parse
// The text of what a hook, a job or a step settled with, after its code ran. It has no check of its own: a call with no
// CPU budget that settles past its wall end, with no poll past it, keeps its result. The replacer still makes the
// engine poll inside a large value.
const settledText = (value) => NativeStringify(value, identity)
ReflectDefineProperty(JSON, 'stringify', { __proto__: null, value: JSONStringify, writable: true, enumerable: false, configurable: true })
ReflectDefineProperty(JSON, 'parse', { __proto__: null, value: JSONParse, writable: true, enumerable: false, configurable: true })

/**
 * The build identity of the bundle (`native.buildJson`, the JSON text of `BuildIdentity`) as one deep-frozen object.
 * `packages` has no prototype, so a package name such as `__proto__` or `constructor` is only a key. Each package gets this
 * one object (`bind`): no package can change what another one reads.
 */
function freezeBuild(parsed) {
    const packages = ObjectCreate(null)
    const names = ObjectKeys(parsed.packages)
    for (let i = 0; i < names.length; i++) {
        const entry = parsed.packages[names[i]]
        packages[names[i]] = ObjectFreeze({ version: entry.version, commit: entry.commit })
    }
    return ObjectFreeze({
        app: ObjectFreeze({ commit: parsed.app.commit, builtAt: parsed.app.builtAt }),
        server: ObjectFreeze({ version: parsed.server.version }),
        packages: ObjectFreeze(packages),
    })
}

// `set_natives` always gives the text. A host without it is a fault of the glue: the load fails here and says so, and
// never gives server code a made-up identity.
if (typeof native.buildJson !== 'string') {
    throw new ErrorConstructor('ferrobase:runtime: the natives have no buildJson (the JSON text of the build identity)')
}
const buildIdentity = freezeBuild(JSONParse(native.buildJson))

/** `fn` as a function that takes its receiver as the first argument. */
const uncurry = (fn) => (self, ...args) => ReflectApply(fn, self, args)
const getter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).get)
const setter = (object, key) => uncurry(ReflectGetOwnPropertyDescriptor(object, key).set)

const PromisePrototypeThen = uncurry(Promise.prototype.then)
const StringSlice = uncurry(String.prototype.slice)
const StringIndexOf = uncurry(String.prototype.indexOf)
const StringStartsWith = uncurry(String.prototype.startsWith)
const StringTrim = uncurry(String.prototype.trim)
const StringToLowerCase = uncurry(String.prototype.toLowerCase)
const StringToWellFormed = uncurry(String.prototype.toWellFormed)
const StringIsWellFormed = uncurry(String.prototype.isWellFormed)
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
// The raw getters of `DataView`: Rust reads the window of a `DataView` through them (`js_bytes_to_vec`), not through the
// properties that server code can replace.
const dataViewGetter = (key) => ReflectGetOwnPropertyDescriptor(DataView.prototype, key).get
native.setViewGetters(dataViewGetter('buffer'), dataViewGetter('byteOffset'), dataViewGetter('byteLength'))
const ArrayBufferByteLength = getter(ArrayBuffer.prototype, 'byteLength')
const SharedArrayBufferByteLength = getter(SharedArrayBuffer.prototype, 'byteLength')
// The engine keeps these two in the context: a data property that server code puts in their place does not change
// them; only these captured accessors do.
const getPrepareStackTrace = getter(Error, 'prepareStackTrace')
const setPrepareStackTrace = setter(Error, 'prepareStackTrace')
const getStackTraceLimit = getter(Error, 'stackTraceLimit')
const setStackTraceLimit = setter(Error, 'stackTraceLimit')
// Then the hook is locked to `undefined` (not writable, not configurable), before any code of a package runs. QuickJS
// gives `CallSite.getFunction()` for each frame, also of strict code, so a hook of one package would get the API functions
// of another package, which hold its natives. A subclass inherits the property, so no assignment on `Error` or on a
// subclass reaches the hook, and no define changes it. Only the captured accessors above change the hook of the
// context, which `callerPosition` does for the time of one capture.
ReflectDefineProperty(Error, 'prepareStackTrace', { __proto__: null, value: undefined, writable: false, enumerable: false, configurable: false })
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

// The functions of the table, by index: `{ kind, operation, run, P }`. A call of Rust names its function by its index; `P`
// is the context of the package that registered it (`packageContext`), whose natives the call uses.
const table = new MapConstructor()

/**
 * The context of one package, made by `bind`: its natives (bound to the package by Rust, and held here only), the names
 * of its defined jobs (for `jobs.enqueue`, `unknown_job`; the load fills it), and its views of the database.
 */
function packageContext(natives) {
    return {
        __proto__: null,
        register: natives.register,
        configGet: natives.configGet,
        request: natives.request,
        requestBytes: natives.requestBytes,
        seedRowId: natives.seedRowId,
        seeded: natives.seeded,
        schemaHas: natives.schemaHas,
        isTableName: natives.isTableName,
        readHoldMaxMs: natives.readHoldMaxMs,
        log: natives.log,
        jobNames: new MapConstructor(),
        txDb: null,
        db: null,
        guardDb: null,
        hookDb: null,
        stepSql: null,
        adminDb: null,
        // The `kv` of the package (`kvOf`), made by `bind`: `ctx.limit` of a route and of an RPC function is its `limit`.
        kv: null,
    }
}

// The limits of the texts of a registration, in UTF-16 units. Rust checks the same limits in bytes.
const MAX_ADDRESS_UNITS = 256
const MAX_OPERATION_UNITS = 16
const MAX_JOB_UNITS = 64
const MAX_POSITION_UNITS = 512
const MAX_CRON_SPEC_UNITS = 256
const MAX_CRON_PAYLOAD_UNITS = 256 * 1024

// The longest text of one log field, in UTF-16 units. Rust also cuts each field to 8 KiB of UTF-8.
const MAX_LOG_UNITS = 8 * 1024

/**
 * The error of a primitive (spec 14.1): an `Error` with `code`, `message`, and `field` and `reason` when they apply.
 * `seq` is the sequence of the commit of a write whose record was not sent (`written_not_sent`), and only there.
 */
class FerrobaseError extends ErrorConstructor {
    constructor(code, message, options) {
        super(message)
        defineValue(this, 'name', 'FerrobaseError')
        defineValue(this, 'code', code)
        if (options !== undefined && options.field !== undefined) defineValue(this, 'field', options.field)
        if (options !== undefined && options.reason !== undefined) defineValue(this, 'reason', options.reason)
        if (options !== undefined && options.seq !== undefined) defineValue(this, 'seq', options.seq)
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
        if (typeof file !== 'string' || file === 'ferrobase:runtime' || file === 'ferrobase:server' || StringStartsWith(file, 'ferrobase:server/')) {
            continue
        }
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

// `connect` is the `onConnect` of a listener (undefined for each other kind); the table entry keeps it beside `run`.
function register(P, kind, name, collection, operation, job, attempts, run, cronName, cronSpec, cronPayload, method, path, isPublic, isStream, scope, connect, concurrency) {
    const record = {
        __proto__: null,
        kind,
        collection: null,
        operation: null,
        job: null,
        name: null,
        spec: null,
        payload: null,
        method: null,
        path: null,
        public: isPublic === undefined ? null : isPublic,
        stream: isStream === undefined ? null : isStream,
        scope: null,
        attempts,
        concurrency: concurrency === undefined ? null : concurrency,
        function: typeof run === 'function',
        position: callerPosition(),
        tooLong: null,
    }
    putText(record, 'collection', collection, MAX_ADDRESS_UNITS)
    putText(record, 'operation', operation, MAX_OPERATION_UNITS)
    // The key of a data step, `<package>/<file stem>`, is longer than a job name.
    putText(record, 'job', job, kind === 'migrationStep' ? MAX_ADDRESS_UNITS : MAX_JOB_UNITS)
    // The name of a listener, `<package>.<name>`, can be longer than a job name.
    putText(record, 'name', cronName, kind === 'listener' ? MAX_ADDRESS_UNITS : MAX_JOB_UNITS)
    putText(record, 'spec', cronSpec, MAX_CRON_SPEC_UNITS)
    putText(record, 'payload', cronPayload, MAX_CRON_PAYLOAD_UNITS)
    putText(record, 'method', method, MAX_OPERATION_UNITS)
    putText(record, 'path', path, MAX_ADDRESS_UNITS)
    putText(record, 'scope', scope, MAX_OPERATION_UNITS)
    // The package is not in the record: the native of the package adds it (it is a value of Rust).
    const index = P.register(record)
    if (index === -1) throw unavailable(name, 'a registration works only while the entry module loads')
    if (index === -2) throw new RangeErrorConstructor(`${name}: the bundle makes too many registrations`)
    MapSet(table, index, { __proto__: null, kind, operation, run, connect, P })
    if (kind === 'job' && typeof job === 'string') MapSet(P.jobNames, job, true)    // A function rule of a channel names its registration by this index (`channelRuleSpec`).
    return index
}

// The function of a trigger runs as a job: `runCall` compares the kind of the entry with the kind of the call.
function registerTrigger(P, field, handler, options) {
    const name = 'yjs.onAppend'
    const delay = yjsOption(name, options, 'delayMs', (_name, value) => (typeof value === 'number' ? `${value}` : '<not a number>'))
    const run = typeof handler === 'function' ? (ctx) => handler(ctx.payload, ctx) : handler
    // The record names the field as its collection and the delay as its payload.
    const index = register(P, 'yjsTrigger', name, field, null, null, null, run, null, null, delay)
    MapSet(table, index, { __proto__: null, kind: 'job', operation: null, run, connect: undefined, P })
}

/**
 * The hidden registration of a data step of a migration (ruling 2 of part 3b): the entry that the build generates calls it
 * for each `NNNN_<name>.data.ts` file, with the key `<package>/<file stem>` and the `up` and `down` of the default export.
 * It is not in `server.d.ts`: app code does not call it, and a call after the load throws `unavailable_here`.
 */
function registerMigrationStep(P, key, up, down) {
    if (typeof up !== 'function') {
        throw new TypeErrorConstructor(`the data step ${StringConstructor(key)} has no function \`up\``)
    }
    register(P, 'migrationStep', 'a data step', null, 'up', key, null, up)
    if (typeof down === 'function') register(P, 'migrationStep', 'a data step', null, 'down', key, null, down)
}

/**
 * The hidden registration of the seed of a package (plan 4d, ruling 23): the entry that the build generates calls it with
 * a function that imports `seed.ts`. It is not in `server.d.ts`; a call after the load throws `unavailable_here`.
 *
 * Only a runtime of a pool that runs seeds (`P.seeded`) calls `load`, during the load of the package (G125): the top-level
 * code of the seed runs under the limits of the load and sees no seed value, and another runtime does not hold the seed.
 * It gives the promise of that load, which the entry awaits: a seed module that does not settle fails the load.
 */
function registerSeed(P, load) {
    if (typeof load !== 'function') {
        throw new TypeErrorConstructor('a seed registration needs the function that loads the seed module')
    }
    const seed = { __proto__: null, run: null }
    register(P, 'seed', 'a seed', null, null, null, null, (ctx) => {
        if (seed.run === null) throw new FerrobaseError('unavailable_here', 'the seed module did not load in this runtime')
        return seed.run(ctx)
    })
    if (!P.seeded) return
    // A default that is no function, and a module that does not load, reject the entry: the load of the package fails
    // with their reason.
    return PromisePrototypeThen(load(), (module) => {
        if (typeof module.default !== 'function') {
            throw new TypeErrorConstructor('the default export of a seed is not a function')
        }
        seed.run = module.default
    })
}

/** The `attempts` option as Rust reads it: null when it is not given, NaN when it cannot be a number of attempts. */
function attemptsOf(options) {
    if (options === undefined) return null
    if (options === null || typeof options !== 'object') return NaN
    const attempts = options.attempts
    if (attempts === undefined) return null
    return typeof attempts === 'number' ? attempts : NaN
}

/** The `concurrency` option as Rust reads it, as `attemptsOf`. */
function concurrencyOf(options) {
    if (options === null || typeof options !== 'object') return null
    const concurrency = options.concurrency
    if (concurrency === undefined) return null
    return typeof concurrency === 'number' ? concurrency : NaN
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

// The flags of the `extra` of a log call, for Rust.
const EXTRA_CUT = 1
const EXTRA_INVALID = 2

/** A `context` or a `message` of `log`: a string, or the value turned into one with `String()`. */
function logString(value) {
    if (typeof value === 'string') return value
    try {
        return StringConstructor(value)
    } catch {
        return '[unprintable]'
    }
}

/** The reason of an error of `JSON.stringify`, for the text `[not JSON: <reason>]`. It never throws. */
function notJsonReason(error) {
    try {
        if (error === null) return 'out of memory'
        const message = error.message
        if (typeof message !== 'string') return 'unknown'
        return message.length > 200 ? StringSlice(message, 0, 200) : message
    } catch {
        return 'unknown'
    }
}

/**
 * The `extra` of `log` (spec 12.2, item 1): its JSON text and its flags. Text above `MAX_LOG_UNITS` is cut at a
 * character border (never in a surrogate pair) and gets `EXTRA_CUT`; Rust cuts it again to 8 KiB of UTF-8, at a
 * character border. A value that JSON cannot write (a cycle, a `bigint`, a function) is `[not JSON: <reason>]` with
 * `EXTRA_INVALID` (plan 2, E5).
 */
function logExtra(extra) {
    let text
    try {
        text = JSONStringify(extra)
    } catch (error) {
        return [`[not JSON: ${notJsonReason(error)}]`, EXTRA_INVALID]
    }
    if (typeof text !== 'string') return ['[not JSON: the value has no JSON form]', EXTRA_INVALID]
    if (text.length <= MAX_LOG_UNITS) return [text, 0]
    let end = MAX_LOG_UNITS
    const last = StringCharCodeAt(text, end - 1)
    if (last >= 0xd800 && last <= 0xdbff) end -= 1
    return [StringSlice(text, 0, end), EXTRA_CUT]
}

/**
 * One log call of `log` or `console`. `write` is the native `log` of the package (`log`) or the shared one (`console`).
 * A log call never throws and never changes the result of its call.
 */
function emit(write, level, context, message, extra, fromConsole) {
    try {
        if (fromConsole) {
            write(level, 'console', logCut(message), undefined, 0)
            return
        }
        const contextText = logCut(logString(context))
        const messageText = logCut(logString(message))
        if (extra === undefined) {
            write(level, contextText, messageText, undefined, 0)
            return
        }
        const pair = logExtra(extra)
        write(level, contextText, messageText, logCut(pair[0]), pair[1])
    } catch {
        try {
            write(level, 'console', '[unprintable log call]', undefined, 0)
        } catch {}
    }
}

/**
 * `hooks.offboard(run)` and `hooks.offboard.before(run)`: the offboard hooks of the package, which a user delete calls in
 * its transaction (`before` runs before the core reassign, the main hook after it). Each has no collection: the operation
 * names the phase. Rust refuses a second hook of one phase in one package (`offboard_twice`).
 */
function offboardOf(P) {
    function offboard(run) {
        register(P, 'offboard', 'hooks.offboard', null, 'main', null, null, run)
    }
    defineValue(offboard, 'before', (run) => {
        register(P, 'offboard', 'hooks.offboard.before', null, 'before', null, null, run)
    })
    return ObjectFreeze(offboard)
}

function hooksOf(P) {
    return ObjectFreeze({
        offboard: offboardOf(P),
        // The build hook of the package: it has no collection and no operation. The server calls it one time at the first
        // start of a new build, in one transaction with full authority. Rust refuses a second one (`build_twice`).
        build(run) {
            register(P, 'build', 'hooks.build', null, null, null, null, run)
        },
        guard(collection, operation, run) {
            register(P, 'guard', 'hooks.guard', collection, operation, null, null, run)
        },
        before(collection, operation, run) {
            register(P, 'before', 'hooks.before', collection, operation, null, null, run)
        },
        beforeCommit(collection, run) {
            register(P, 'beforeCommit', 'hooks.beforeCommit', collection, null, null, null, run)
        },
        // The seat rule of the app: it has no collection and no operation. The data layer calls it before a write of
        // `users` that gives a row a seat, in the transaction of that write.
        beforeSeat(run) {
            register(P, 'seat', 'hooks.beforeSeat', null, null, null, null, run)
        },
        // `fingerprint`: the hash of the source text of `run` that the build adds to the call (ruling B of g88). It goes in
        // the `name` field of the record; a value that is no hash is no fingerprint, and Rust checks it again.
        after(collection, operation, run, fingerprint) {
            const hash = typeof fingerprint === 'string' && /^[0-9a-f]{64}$/.test(fingerprint) ? fingerprint : null
            register(P, 'after', 'hooks.after', collection, operation, null, null, run, hash)
        },
    })
}

function jobsOf(P) {
    return ObjectFreeze({
        define(name, run, options) {
            register(
                P, 'job', 'jobs.define', null, null, name, attemptsOf(options), run,
                null, null, null, null, null, undefined, undefined, null, undefined,
                concurrencyOf(options)
            )
        },
        enqueue: inCallOnly('jobs.enqueue', (name, payload, options) => enqueue(P, name, payload, options)),
    })
}

/**
 * The JSON text of the payload of `cron.schedule` (`null` when there is none). It is the text that `jobs.enqueue` would
 * send for the payload: `plainValue` makes a copy with no prototype, so no `toJSON` of `Object.prototype` or
 * `Array.prototype` can change it. The load fails for a payload that is not JSON.
 */
function cronPayloadText(options) {
    if (options !== undefined && (options === null || typeof options !== 'object')) {
        throw typeError('cron.schedule', 'the options must be an object')
    }
    const payload = options === undefined ? undefined : ownOption('cron.schedule', options, 'payload')
    if (payload === undefined) return 'null'
    try {
        // One pass: the strict copy refuses a cycle, a `bigint` and each other value that is not JSON.
        const text = JSONStringify(plainValue(payload, 'payload'))
        if (typeof text === 'string') return text
    } catch {}
    throw new FerrobaseError('invalid_row', 'cron.schedule: the payload must be JSON')
}

// `cron.schedule(name, spec, job, { payload })` (ruling 22): at the load only. Rust parses the schedule and checks the
// name, the job (it must be defined) and the payload after the load, and names the position of the call in a refusal.
function cronOf(P) {
    return ObjectFreeze({
        schedule(name, spec, job, options) {
            register(P, 'cron', 'cron.schedule', null, null, job, null, null, name, spec, cronPayloadText(options))
        },
    })
}

// The longest fault text of a value of a registry, in UTF-8 bytes: the limit of the `spec` field (256) that Rust checks.
const MAX_FAULT_BYTES = 256

/** The longest start of `text` that has at most `limit` bytes of UTF-8, cut at a character border. */
function cutUtf8(text, limit) {
    let bytes = 0
    for (let i = 0; i < text.length; i++) {
        const unit = StringCharCodeAt(text, i)
        let size = unit < 0x80 ? 1 : unit < 0x800 ? 2 : 3
        let width = 1
        if (unit >= 0xd800 && unit <= 0xdbff && i + 1 < text.length) {
            const next = StringCharCodeAt(text, i + 1)
            if (next >= 0xdc00 && next <= 0xdfff) {
                size = 4
                width = 2
            }
        }
        if (bytes + size > limit) return StringSlice(text, 0, i)
        bytes += size
        i += width - 1
    }
    return text
}

/**
 * True when `text` has a surrogate unit with no partner: JSON text of it is not valid UTF-8. The engine does the scan:
 * a scan in JS of each unit of a result near 1 MiB took more than the turn limit of a loaded machine, so a result that
 * is too large failed on the limit before Rust could read its size.
 */
function hasLoneSurrogate(text) {
    return !StringIsWellFormed(text)
}

/** The text of a fault, at most `MAX_FAULT_BYTES` of UTF-8: the path is cut, and the reason (ASCII) stays whole. */
function faultText(fault) {
    const room = MAX_FAULT_BYTES - 2 - fault.why.length
    return `${cutUtf8(fault.path, room)}: ${fault.why}`
}

/**
 * The copy of a value of a registry (a data value of `registries.provide`) into objects and arrays with no prototype
 * (plan 3c-1, ruling 9). It reads own data properties only, so no getter of a property and no `toJSON` of the app runs and
 * a change of a prototype has no effect. The traps of a Proxy (`getPrototypeOf`, `ownKeys`, `getOwnPropertyDescriptor`) do
 * run, as app code at load; that is safe, because the output is plain data that Rust checks again, and a trap that is
 * not deterministic gives another table hash (`registration_differs`). A text with a lone surrogate (JSON cannot hold
 * it) is a fault too. An accessor, a hole of an array, a value that JSON cannot hold (`undefined`, a function, a
 * symbol, a `bigint`, a number that is not finite, an object that is not plain), a depth over `MAX_VALUE_DEPTH` and a
 * cycle are faults. It gives `{ value, fault }`: `fault` is null, or `{ path, why }` of the first fault (`$`, `$.name`,
 * `$[2]`).
 */
function registryCopy(root) {
    let fault = null
    const fail = (path, why) => {
        if (fault === null) fault = { __proto__: null, path, why }
        return null
    }
    const copy = (value, path, depth) => {
        if (typeof value === 'string') return hasLoneSurrogate(value) ? fail(path, 'contains a lone surrogate') : value
        if (value === null || typeof value === 'boolean') return value
        if (typeof value === 'number') return NumberIsFinite(value) ? value : fail(path, 'is a number that is not finite')
        if (typeof value !== 'object') return fail(path, `is ${typeof value === 'undefined' ? 'undefined' : 'a ' + typeof value}`)
        if (depth >= MAX_VALUE_DEPTH) return fail(path, `is nested deeper than ${MAX_VALUE_DEPTH} levels, or has a cycle`)
        if (ArrayIsArray(value)) {
            const length = ReflectGetOwnPropertyDescriptor(value, 'length')
            if (length === undefined || typeof length.value !== 'number') return fail(path, 'is not a plain object or an array')
            const list = nullList()
            for (let i = 0; i < length.value && fault === null; i++) {
                const at = `${path}[${i}]`
                const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
                if (descriptor === undefined) return fail(at, 'is a hole')
                if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) return fail(at, 'is an accessor')
                append(list, copy(descriptor.value, at, depth + 1))
            }
            return list
        }
        if (!isPlainObject(value)) return fail(path, 'is not a plain object or an array')
        const object = { __proto__: null }
        const keys = ReflectOwnKeys(value)
        for (let i = 0; i < keys.length && fault === null; i++) {
            if (typeof keys[i] !== 'string') continue
            const descriptor = ReflectGetOwnPropertyDescriptor(value, keys[i])
            // JSON leaves out a key that is not enumerable.
            if (descriptor === undefined || descriptor.enumerable !== true) continue
            if (hasLoneSurrogate(keys[i])) return fail(path, 'has a key with a lone surrogate')
            const at = `${path}.${keys[i]}`
            if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) return fail(at, 'is an accessor')
            defineValue(object, keys[i], copy(descriptor.value, at, depth + 1))
        }
        return object
    }
    const value = copy(root, '$', 0)
    return { __proto__: null, value: fault === null ? value : null, fault }
}

/**
 * `registries.provide(name, value)` (part 3c-1): at the load only. A function is a function entry; any other value is a
 * data entry, sent as the JSON text of its copy (`registryCopy`), or with the fault of the copy. Rust checks the name
 * against the catalogue and the value against its registry, and names the position of the call in a refusal.
 */
function registriesOf(P) {
    return ObjectFreeze({
        provide(name, value) {
            if (typeof value === 'function') {
                register(P, 'registry', 'registries.provide', null, null, null, null, value, name)
                return
            }
            const copied = registryCopy(value)
            const fault = copied.fault === null ? null : faultText(copied.fault)
            const text = copied.fault === null ? JSONStringify(copied.value) : null
            register(P, 'registry', 'registries.provide', null, null, null, null, null, name, fault, text)
        },
    })
}

/**
 * A boolean option of a route as Rust reads it: null when it is not given, 1 or 0, NaN for another value. The key is an
 * own data property only (`ownOption`), so `Object.prototype.public = true` is no option.
 */
function routeFlag(name, options, key) {
    const value = ownOption(name, options, key)
    if (value === undefined) return null
    if (typeof value !== 'boolean') return NaN
    return value ? 1 : 0
}

/** `routes.<method>(path, run, options)` (rulings 4 and 5): at the load only. Rust parses the path and checks the rest. */
function routeRegister(P, method, path, run, options) {
    const name = `routes.${StringToLowerCase(method)}`
    if (options !== undefined && (options === null || typeof options !== 'object')) {
        throw typeError(name, 'the options must be an object')
    }
    const isPublic = options === undefined ? null : routeFlag(name, options, 'public')
    const isStream = options === undefined ? null : routeFlag(name, options, 'stream')
    register(P, 'route', name, null, null, null, null, run, null, null, null, method, path, isPublic, isStream)
}

/**
 * `rpc.define(name, handler, options)` (plan 2d-1): at the load only. Rust checks the name (`<package>.<name>`, the package
 * of the module), the handler and the scope. A `scope` that is not a text is sent as a text that is no scope, so that Rust
 * refuses it.
 */
function rpcDefine(P, name, handler, options) {
    const fn = 'rpc.define'
    if (options !== undefined && (options === null || typeof options !== 'object')) {
        throw typeError(fn, 'the options must be an object')
    }
    let scope = null
    if (options !== undefined) {
        const value = ownOption(fn, options, 'scope')
        if (value !== undefined) scope = typeof value === 'string' ? value : '<not text>'
    }
    register(P, 'rpc', fn, null, null, null, null, handler, null, null, null, null, name, null, null, scope)
    return ObjectFreeze({ name })
}

function rpcOf(P) {
    return ObjectFreeze({
        define(name, handler, options) {
            return rpcDefine(P, name, handler, options)
        },
    })
}

/**
 * The parts of one rule of `channels.define`, read before any registration (so that a throw here registers nothing): a
 * text, a function, the own data properties `row` and `can` of an object, or a value that is no rule. `undefined` is no
 * rule given.
 */
function channelRuleParts(fn, rule) {
    if (rule === undefined) return undefined
    if (typeof rule === 'string') return { __proto__: null, kind: 'text', text: rule }
    if (typeof rule === 'function') return { __proto__: null, kind: 'function', run: rule }
    if (rule !== null && typeof rule === 'object') {
        const row = ownOption(fn, rule, 'row')
        const can = ownOption(fn, rule, 'can')
        return {
            __proto__: null,
            kind: 'row',
            row: typeof row === 'string' ? row : null,
            can: typeof can === 'string' ? can : null,
            unknown: unknownKey(rule, CHANNEL_ROW_KEYS),
        }
    }
    return { __proto__: null, kind: 'other' }
}

const CHANNEL_OPTION_KEYS = ObjectFreeze(['subscribe', 'publish', 'maxBytes', 'publishPerSecond'])
const CHANNEL_ROW_KEYS = ObjectFreeze(['row', 'can'])

/**
 * The first own key of `object` that is not in `known`, for Rust to refuse (a typo is a load error): the key, the text
 * `<symbol>` for a symbol key, or null when each key is known.
 */
function unknownKey(object, known) {
    const keys = ReflectOwnKeys(object)
    for (let i = 0; i < keys.length; i++) {
        const key = keys[i]
        if (typeof key !== 'string') return '<symbol>'
        let found = false
        for (let j = 0; j < known.length; j++) {
            if (known[j] === key) found = true
        }
        if (!found) return key
    }
    return null
}

/**
 * The JSON of one rule for Rust: the text, `{ row, can }`, or `{ function }` with the index of the registration of the
 * function, which this registers now (kind `channelRule`). Only a function of server code gives `{ function }`: the
 * object of a row rule gives only its `row` and its `can`.
 */
function channelRuleSpec(P, fn, name, use, parts) {
    if (parts.kind === 'text') return parts.text
    if (parts.kind === 'row') return parts.unknown === null ? { row: parts.row, can: parts.can } : { row: parts.row, can: parts.can, unknown: parts.unknown }
    if (parts.kind === 'function') {
        return { function: register(P, 'channelRule', fn, null, use, null, null, parts.run, null, null, null, null, name) }
    }
    return null
}

/** A number option of `channels.define` for Rust: absent, the number, or null for a value that is not a number. */
function channelNumber(spec, key, value) {
    if (value === undefined) return
    spec[key] = typeof value === 'number' ? value : null
}

/**
 * `channels.define(name, options)` (plan 2d-2): at the load only. This half reads the options one time (own data
 * properties), registers the function of each function rule, then the channel with the JSON of its rules and options.
 * Rust checks the name (`<package>.<name>`, the package of the module), each rule, the collection of a row rule and the
 * bounds of `maxBytes` and `publishPerSecond`.
 */
function channelsDefine(P, name, options) {
    const fn = 'channels.define'
    if (options === null || typeof options !== 'object') throw typeError(fn, 'the options must be an object')
    const subscribe = channelRuleParts(fn, ownOption(fn, options, 'subscribe'))
    const publish = channelRuleParts(fn, ownOption(fn, options, 'publish'))
    const maxBytes = ownOption(fn, options, 'maxBytes')
    const publishPerSecond = ownOption(fn, options, 'publishPerSecond')
    const unknown = unknownKey(options, CHANNEL_OPTION_KEYS)
    const spec = { __proto__: null }
    if (unknown !== null) spec.unknown = unknown
    if (subscribe !== undefined) spec.subscribe = channelRuleSpec(P, fn, name, 'subscribe', subscribe)
    if (publish !== undefined) spec.publish = channelRuleSpec(P, fn, name, 'publish', publish)
    channelNumber(spec, 'maxBytes', maxBytes)
    channelNumber(spec, 'publishPerSecond', publishPerSecond)
    register(P, 'channel', fn, null, null, null, null, null, null, null, JSONStringify(spec), null, name)
}

function channelsOf(P) {
    return ObjectFreeze({
        define(name, options) {
            channelsDefine(P, name, options)
        },
        publish: inCallOnly('channels.publish', (channel, data) => channelsPublish(P, channel, data)),
    })
}

/**
 * `channels.publish(channel, data)` (plan 2d-2, Task 6): a message of server code to a channel of its own package. The
 * data goes as the JSON text of `plainValue`'s copy. Rust checks the channel, its package, the key and the size again,
 * and inside `db.transaction` holds the message until the commit (a rollback drops it). It resolves when the message is
 * in the queues, or, in a transaction, held.
 */
async function channelsPublish(P, channel, data) {
    const fn = 'channels.publish'
    if (typeof channel !== 'string') throw typeError(fn, 'the channel must be a string')
    let json
    try {
        // One pass: the strict copy refuses a cycle, a `bigint` and each other value that is not JSON.
        json = JSONStringify(plainValue(data, 'data'))
    } catch {
        throw typeError(fn, 'the data must be JSON')
    }
    if (typeof json !== 'string') throw typeError(fn, 'the data must be JSON')
    const message = { __proto__: null, op: 'publish', name: fn, view: openTransactions > 0 ? 'tx' : 'ctx', as: null, channel, data: json }
    await askIn(P, message)
}

/** The number options of a listener definition, in the order of the payload. */
const LISTENER_NUMBERS = ObjectFreeze(['port', 'maxLine', 'maxFrame', 'idleMs'])

/** A number option of a listener for Rust: absent, the number, or null for a value that is no number, which Rust refuses. */
function listenerNumber(fn, definition, key) {
    const value = ownOption(fn, definition, key)
    if (value === undefined) return undefined
    return typeof value === 'number' ? value : null
}

/**
 * `listeners.define(name, definition)` (part 3c-2, spec 7): at the load only. Each member of the definition is an own data
 * property (`ownOption`). The options cross to Rust as the JSON text of the payload (plan 3c-2, ruling 10): `port`, `maxLine`,
 * `maxFrame`, `idleMs`, `closeReply` and `hasConnect`. A value of the wrong type is sent as null, and Rust refuses it with the
 * name of the option. Rust checks the name, the handlers and each option, and the `listen` grant of the package. The table
 * entry keeps `onFrame` as `run` and `onConnect` as `connect`.
 */
function listenerDefine(P, name, definition) {
    const fn = 'listeners.define'
    if (definition === null || typeof definition !== 'object') throw typeError(fn, 'the definition must be an object')
    const onFrame = ownOption(fn, definition, 'onFrame')
    const onConnect = ownOption(fn, definition, 'onConnect')
    const closeReply = ownOption(fn, definition, 'closeReply')
    const options = { __proto__: null }
    // An index loop: a `for...of` would call the iterator of `Array.prototype`, which app code can replace.
    for (let i = 0; i < LISTENER_NUMBERS.length; i++) {
        const key = LISTENER_NUMBERS[i]
        const value = listenerNumber(fn, definition, key)
        if (value !== undefined) defineValue(options, key, value)
    }
    if (closeReply !== undefined) {
        // A lone surrogate has no UTF-8 form: it is no text that the server can send.
        defineValue(options, 'closeReply', typeof closeReply === 'string' && !hasLoneSurrogate(closeReply) ? closeReply : null)
    }
    defineValue(options, 'hasConnect', onConnect === undefined ? false : typeof onConnect === 'function' ? true : null)
    const payload = JSONStringify(options)
    register(P, 'listener', fn, null, null, null, null, onFrame, name, null, payload, null, null, undefined, undefined, null, onConnect)
}

function listenerApiOf(P) {
    return ObjectFreeze({
        define(name, definition) {
            listenerDefine(P, name, definition)
        },
    })
}

// `pages.frameAncestors(pattern, fn)`: the function gives the `frame-ancestors` sources of each page document whose path
// matches the pattern. Rust checks the pattern; a call after the load throws `unavailable_here`.
function pagesOf(P) {
    return ObjectFreeze({
        frameAncestors(pattern, run) {
            register(P, 'frameAncestors', 'pages.frameAncestors', null, null, null, null, run, null, null, null, null, pattern)
        },
    })
}

function routesOf(P) {
    return ObjectFreeze({
        get(path, run, options) {
            routeRegister(P, 'GET', path, run, options)
        },
        post(path, run, options) {
            routeRegister(P, 'POST', path, run, options)
        },
        put(path, run, options) {
            routeRegister(P, 'PUT', path, run, options)
        },
        patch(path, run, options) {
            routeRegister(P, 'PATCH', path, run, options)
        },
        delete(path, run, options) {
            routeRegister(P, 'DELETE', path, run, options)
        },
    })
}

// `jobs.enqueue` (spec 6.8 and 11.2; plan 2, E4).
const MAX_JOB_DELAY = 30 * 86_400_000
const MAX_JOB_KEY_BYTES = 255

/**
 * Whether the WHATWG UTF-8 of `text` (`utf8Encode(text)`; a lone surrogate counts as the 3 bytes of its replacement) has
 * more than `limit` bytes: the size checks of `kv.set`, tokens and job keys. Each code unit is at least one byte, so a
 * text with more code units than `limit` is over with no count. Else the count is native (`native.utf8Length`): a JS
 * loop over a long text would use most of the turn limit. The native makes a copy of up to 3 bytes for each code unit,
 * so the first check keeps a long text from running out of memory before its refusal.
 */
function utf8Over(text, limit) {
    return text.length > limit || native.utf8Length(text) > limit
}

/**
 * `jobs.enqueue(name, payload, { delay, key, package })`: the id of the job (or of the waiting job with the same
 * package, name and key). The checks come in this order: the name (a string, else `TypeError`), the package (a string,
 * else `TypeError`), with no package a defined job (else `unknown_job`), the delay (a finite number of milliseconds from
 * 0 to 30 days, else `TypeError`), the key (a text of 1 to 255 bytes, else `TypeError`), the payload (JSON, else
 * `invalid_row`). Only Rust knows the jobs of the other packages, so it checks the job of a `package`. In a transaction
 * (a hook, `db.transaction`) the job is part of it; else it is its own small write.
 */
async function enqueue(P, name, payload, options) {
    if (typeof name !== 'string') throw typeError('jobs.enqueue', 'the name must be a string')
    const target = options?.package ?? null
    if (target !== null && typeof target !== 'string') throw typeError('jobs.enqueue', 'the package must be a string')
    if (target === null && MapGet(P.jobNames, name) !== true) {
        throw new FerrobaseError('unknown_job', `jobs.enqueue: no job is defined with the name ${name}`)
    }
    if (options !== undefined && (options === null || typeof options !== 'object')) {
        throw typeError('jobs.enqueue', 'the options must be an object')
    }
    const delay = options === undefined || options.delay === undefined ? 0 : options.delay
    if (typeof delay !== 'number' || !NumberIsFinite(delay) || delay < 0 || delay > MAX_JOB_DELAY) {
        throw typeError('jobs.enqueue', `the delay must be a number of milliseconds from 0 to ${MAX_JOB_DELAY} (30 days)`)
    }
    const key = options === undefined || options.key === undefined ? null : options.key
    // A NUL separates the sender from the key of an enqueue for another package.
    if (key !== null && (typeof key !== 'string' || key.length === 0 || utf8Over(key, MAX_JOB_KEY_BYTES) || StringIndexOf(key, '\0') !== -1)) {
        throw typeError('jobs.enqueue', `the key must be a text of 1 to ${MAX_JOB_KEY_BYTES} bytes, with no NUL`)
    }
    let json
    try {
        // One pass: the strict copy refuses a cycle, a `bigint` and each other value that is not JSON.
        json = JSONStringify(plainValue(payload, 'payload'))
    } catch {
        throw new FerrobaseError('invalid_row', 'the payload of a job must be JSON')
    }
    const message = {
        op: 'enqueue',
        name: 'jobs.enqueue',
        view: openTransactions > 0 ? 'tx' : 'ctx',
        as: null,
        job: name,
        key,
        delay: delay - (delay % 1),
        package: target,
    }
    // The payload goes beside the request, so it is not escaped in the request JSON and Rust does not unescape it (G115a).
    return (await askWithBytes(P, message, native.utf8Encode(json))).enqueued
}

// `kv` (plan 3b, rulings 20 and 21): the key-value store of the package. In a transaction (`db.transaction`, a hook) a set,
// a delete or a hit of `kv.limit` is part of it; outside, it is its own small write. A guard and the load get
// `unavailable_here`. The request has no prototype and only primitive values, so that no `toJSON` of `Object.prototype`
// or `Array.prototype` can rewrite it: the value goes as JSON text of `plainValue`'s copy, and the package is not in the
// request (Rust adds it). Rust checks each limit again. `kv.limit` (G19) counts in its own table, `_kv_limits`; it is
// also `ctx.limit` of a route and of an RPC function (the same function object).
const MAX_KV_KEY_BYTES = 512
const MAX_KV_VALUE_BYTES = 64 * 1024
const MAX_KV_LIST = 1000
const MAX_KV_TTL = 30 * 86_400_000
const MAX_KV_LIMIT = 1_000_000
// Deeper than this is refused as a value that cannot be stored (it also stops a cycle).
const MAX_VALUE_DEPTH = 64
const NumberIsInteger = Number.isInteger
const ObjectSetPrototypeOf = Object.setPrototypeOf

function kvOf(P) {
    return ObjectFreeze({
        get: inCallOnly('kv.get', (key) => kvGet(P, key)),
        set: inCallOnly('kv.set', (key, value, options) => kvSet(P, key, value, options)),
        delete: inCallOnly('kv.delete', (key) => kvDelete(P, key)),
        list: inCallOnly('kv.list', (options) => kvList(P, options)),
        limit: inCallOnly('kv.limit', (options) => kvLimit(P, options)),
    })
}

// `files` (plan 1e-2, ruling 25): the functions are in `web/files.js`. Each is a side request of full authority and
// throws `unavailable_here` at the load, in a guard or a hook, and in a transaction, as `fetch` does.
function filesOf(P) {
    return ObjectFreeze({
        put: (body, options) => filesPut(P, body, options),
        get: (id, options) => filesGet(P, id, options),
        url: (id, options) => filesUrl(P, id, options),
        delete: (id) => filesDelete(P, id),
    })
}

// `mail` (plan 1e-3, ruling 17): the functions are in `web/mail.js`. Each is a side request of full authority and throws
// `unavailable_here` at the load, in a guard or a hook, and in a transaction, as `fetch` does.
function mailOf(P) {
    return ObjectFreeze({ send: (options) => mailSend(P, options), limits: () => mailLimits(P) })
}

// `ctx.auth` of a route call and of a call of `rpc.define` (the read of the auth event log by managers, Task 4): `events`
// is the side request `auth.events`. Rust serves it only in a call with a caller, for that caller (read again first), and never
// for an API token; it takes the caller from the call, not from this request. This half checks that the filter is a plain
// object of the six names with primitive values; Rust checks the names, the types and the values again.
const AUTH_EVENT_TEXTS = ObjectFreeze(['user', 'event'])
const AUTH_EVENT_NUMBERS = ObjectFreeze(['since', 'until', 'before', 'limit'])

function isAuthEventFilter(key) {
    for (let i = 0; i < AUTH_EVENT_TEXTS.length; i++) if (AUTH_EVENT_TEXTS[i] === key) return true
    for (let i = 0; i < AUTH_EVENT_NUMBERS.length; i++) if (AUTH_EVENT_NUMBERS[i] === key) return true
    return false
}

/** The checked fields of the request: own data properties only, each a string or a whole number; null is no filter. */
function authEventFields(filter) {
    const name = 'ctx.auth.events'
    const fields = {}
    if (filter === undefined || filter === null) return fields
    if (!isPlainObject(filter)) throw typeError(name, 'the filter must be a plain object')
    const own = ReflectOwnKeys(filter)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && !isAuthEventFilter(own[i])) {
            throw new FerrobaseError('invalid_request', `${StringSlice(own[i], 0, 64)} is not a filter of ctx.auth.events`)
        }
    }
    for (let i = 0; i < AUTH_EVENT_TEXTS.length; i++) {
        const value = ownOption(name, filter, AUTH_EVENT_TEXTS[i])
        if (value === undefined || value === null) continue
        if (typeof value !== 'string') throw typeError(name, `${AUTH_EVENT_TEXTS[i]} must be a string`)
        defineValue(fields, AUTH_EVENT_TEXTS[i], value)
    }
    for (let i = 0; i < AUTH_EVENT_NUMBERS.length; i++) {
        const value = ownOption(name, filter, AUTH_EVENT_NUMBERS[i])
        if (value === undefined || value === null) continue
        if (typeof value !== 'number' || !NumberIsInteger(value)) throw typeError(name, `${AUTH_EVENT_NUMBERS[i]} must be a whole number`)
        defineValue(fields, AUTH_EVENT_NUMBERS[i], value)
    }
    return fields
}

async function authEvents(P, filter) {
    const fields = authEventFields(filter)
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('auth.events', newSideHandle(), fields))
    return { events: answer.events, next: answer.next }
}

// `ctx.auth.users.ensure({ email, role, name? })` (the package-sessions design, R12): the side request
// `auth.users.ensure`. Rust serves it only in a route call, outside a transaction, with the email proof of the call: the
// package and the proof come from the call, never from this request. This half checks that the options are a plain
// object of `email`, `role` and `name` with string values; Rust checks them again, and the role bound.
const ENSURE_OPTIONS = ObjectFreeze(['email', 'role', 'name'])

function isEnsureOption(key) {
    for (let i = 0; i < ENSURE_OPTIONS.length; i++) if (ENSURE_OPTIONS[i] === key) return true
    return false
}

async function authEnsure(P, options) {
    const name = 'ctx.auth.users.ensure'
    if (!isPlainObject(options)) throw typeError(name, 'the options must be a plain object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && !isEnsureOption(own[i])) {
            throw new FerrobaseError('invalid_request', `${StringSlice(own[i], 0, 64)} is not an option of ${name}`)
        }
    }
    const fields = {}
    const email = ownOption(name, options, 'email')
    if (typeof email !== 'string') throw typeError(name, 'email must be a string')
    defineValue(fields, 'email', email)
    const role = ownOption(name, options, 'role')
    if (typeof role !== 'string') throw typeError(name, 'role must be a string')
    defineValue(fields, 'role', role)
    const userName = ownOption(name, options, 'name')
    if (userName !== undefined && userName !== null) {
        if (typeof userName !== 'string') throw typeError(name, 'name must be a string')
        defineValue(fields, 'name', userName)
    }
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('auth.users.ensure', newSideHandle(), fields))
    const user = answer.user
    return { user: { id: user.id, role: user.role, name: user.name, email: user.email }, created: answer.created }
}

// `ctx.auth.sessions.start(userId, { reason, ttlMs?, demo? })` (the package-sessions design, R13): the side request
// `auth.sessions.start`. Rust serves it only in a route call, outside a transaction, before the answer, one time for each
// call, with the email proof of the call. `demo: true` asks for a demo start (no proof; the demo marker of the user must
// be the package). This half checks the types; Rust checks them again, and the rest.
const START_OPTIONS = ObjectFreeze(['reason', 'ttlMs', 'demo'])

function isStartOption(key) {
    for (let i = 0; i < START_OPTIONS.length; i++) if (START_OPTIONS[i] === key) return true
    return false
}

async function authStart(P, userId, options) {
    const name = 'ctx.auth.sessions.start'
    if (typeof userId !== 'string') throw typeError(name, 'userId must be a string')
    if (!isPlainObject(options)) throw typeError(name, 'the options must be a plain object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && !isStartOption(own[i])) {
            throw new FerrobaseError('invalid_request', `${StringSlice(own[i], 0, 64)} is not an option of ${name}`)
        }
    }
    const fields = {}
    defineValue(fields, 'user', userId)
    const reason = ownOption(name, options, 'reason')
    if (typeof reason !== 'string') throw typeError(name, 'reason must be a string')
    defineValue(fields, 'reason', reason)
    const ttlMs = ownOption(name, options, 'ttlMs')
    if (ttlMs !== undefined && ttlMs !== null) {
        if (typeof ttlMs !== 'number' || !NumberIsInteger(ttlMs)) throw typeError(name, 'ttlMs must be a whole number')
        defineValue(fields, 'ttlMs', ttlMs)
    }
    const demo = ownOption(name, options, 'demo')
    if (demo !== undefined && demo !== null) {
        if (typeof demo !== 'boolean') throw typeError(name, 'demo must be a boolean')
        defineValue(fields, 'demo', demo)
    }
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    return await askIn(P, sideRequest('auth.sessions.start', newSideHandle(), fields))
}

/** The `ctx.auth` of a route call or an rpc call. `ctx.admin` has no read of the auth event log (ruling 7). */
function authOf(P) {
    const users = ObjectFreeze({ __proto__: null, ensure: (options) => authEnsure(P, options) })
    const sessions = ObjectFreeze({ __proto__: null, start: (userId, options) => authStart(P, userId, options) })
    return ObjectFreeze({ __proto__: null, events: (filter) => authEvents(P, filter), users, sessions })
}

// `auth.admin.remove` and `auth.removeSelf` of the module (plan offboard, rulings C4 and C6): the side request `auth.delete`.
// Rust serves it only in a route call with a caller, an rpc call and a listener call with a user, as that user; it takes
// the user and the session from the call, never from this request. This half checks the form; Rust checks it again.
const AUTH_REMOVE_KEYS = ObjectFreeze(['transferTo', 'options', 'dryRun'])
const AUTH_REMOVE_SELF_KEYS = ObjectFreeze(['options', 'dryRun'])
const AUTH_DELETE_IN_A_HOOK = 'a guard or a hook holds a write runtime, and the delete needs the writer'

/** Throws `unavailable_here` where a user delete cannot run: at the load, in a hook, a seat rule and a transaction. */
function checkAuthDelete(name) {
    if (!native.inCall()) throw unavailable(name, AT_LOAD)
    if (seatRules > 0) throw unavailable(name, IN_A_SEAT_RULE)
    // Defence in depth: `Lease::serve` and the route scope of the side request refuse a delete in a hook too, so no
    // test can see this check alone. It gives the clearest message.
    if (callKind === 'guard' || callKind === 'before' || callKind === 'beforeCommit' || callKind === 'offboard') {
        throw unavailable(name, AUTH_DELETE_IN_A_HOOK)
    }
    if (openTransactions > 0) throw unavailable(name, HOLDS_THE_WRITER)
}

/** The fields of the request of `name` from its `options`, which may have the keys `keys` only. */
function authDeleteFields(name, options, keys) {
    const fields = {}
    if (options === undefined || options === null) return fields
    if (!isPlainObject(options)) throw typeError(name, 'the options must be a plain object')
    const unknown = unknownKey(options, keys)
    if (unknown !== null) throw new FerrobaseError('invalid_request', `${StringSlice(unknown, 0, 64)} is not an option of ${name}`)
    const transferTo = ownOption(name, options, 'transferTo')
    if (transferTo !== undefined && transferTo !== null) {
        if (typeof transferTo !== 'string') throw typeError(name, 'transferTo must be a string')
        defineValue(fields, 'transferTo', transferTo)
    }
    const given = ownOption(name, options, 'options')
    if (given !== undefined && given !== null) {
        if (!isPlainObject(given)) throw typeError(name, 'options.options must be a plain object')
        // A side request carries primitives only: the options go as their JSON text.
        defineValue(fields, 'options', JSONStringify(given))
    }
    const dryRun = ownOption(name, options, 'dryRun')
    if (dryRun !== undefined && dryRun !== null) {
        if (typeof dryRun !== 'boolean') throw typeError(name, 'dryRun must be a boolean')
        defineValue(fields, 'dryRun', dryRun)
    }
    return fields
}

async function authDelete(P, fields) {
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('auth.delete', newSideHandle(), fields))
    return { reassigned: answer.reassigned, packages: answer.packages, dryRun: answer.dryRun }
}

function authApiOf(P) {
    const admin = ObjectFreeze({
        __proto__: null,
        remove(userId, options) {
            const name = 'auth.admin.remove'
            checkAuthDelete(name)
            if (typeof userId !== 'string') throw typeError(name, 'the user id must be a string')
            const fields = authDeleteFields(name, options, AUTH_REMOVE_KEYS)
            defineValue(fields, 'self', false)
            defineValue(fields, 'user', userId)
            return authDelete(P, fields)
        },
    })
    return ObjectFreeze({
        __proto__: null,
        admin,
        removeSelf(options) {
            const name = 'auth.removeSelf'
            checkAuthDelete(name)
            const fields = authDeleteFields(name, options, AUTH_REMOVE_SELF_KEYS)
            defineValue(fields, 'self', true)
            return authDelete(P, fields)
        },
    })
}

/** The error of `config.get`: Rust throws `config_unknown_key: …` as a plain `Error`, and this gives it its `code`. */
function configError(error) {
    const message = error.message
    if (typeof message === 'string' && StringStartsWith(message, 'config_unknown_key:')) return new FerrobaseError('config_unknown_key', message)
    return error
}

// `config` (plan 4b, ruling 15): the settings of this package, read at once from the pool's copy. They change at a
// restart, so the function works at the load too.
function configOf(P) {
    return ObjectFreeze({
        __proto__: null,
        get(key) {
            if (typeof key !== 'string') throw typeError('config.get', 'the key must be text')
            try {
                return P.configGet(key)
            } catch (error) {
                throw configError(error)
            }
        },
    })
}

async function secretGet(P, key) {
    if (typeof key !== 'string') throw typeError('secrets.get', 'the key must be text')
    return (await askIn(P, secretRequest('secrets.get', 'secret.get', { key }))).value
}

// `secrets` (plan 4b, ruling 15): Rust reads `pkg.<package>.<key>` at each call, so a secret that changes is read at
// once. The request names no package: it is the package of the natives.
function secretsOf(P) {
    return ObjectFreeze({ __proto__: null, get: inCallOnly('secrets.get', (key) => secretGet(P, key)) })
}

// `push` (plan 1e-7, ruling 14): the function is in `web/push.js`. It is a side request of full authority and throws
// `unavailable_here` at the load, in a guard or a hook, and in a transaction, as `fetch` does.
function pushOf(P) {
    return ObjectFreeze({ send: (options) => pushSend(P, options), removeDevices: (options) => pushRemoveDevices(P, options) })
}

// `yjs` (spec 2d section 15): each function is a request of the database primitive with the op `yjs.<name>`, with the
// update or the state as bytes. In `db.transaction`, `apply`, `restore` and `createVersion` join the transaction.
function yjsOf(P) {
    return ObjectFreeze({
        state: inCallOnly('yjs.state', (target, options) => yjsState(P, target, options)),
        apply: inCallOnly('yjs.apply', (target, update, options) => yjsApply(P, target, update, options)),
        createVersion: inCallOnly('yjs.createVersion', (target, options) => yjsCreateVersion(P, target, options)),
        versions: inCallOnly('yjs.versions', (target) => yjsVersions(P, target)),
        deleteVersion: inCallOnly('yjs.deleteVersion', (target, version) => yjsDeleteVersion(P, target, version)),
        restore: inCallOnly('yjs.restore', (target, version, options) => yjsRestore(P, target, version, options)),
        shareToken: inCallOnly('yjs.shareToken', (options) => yjsShareToken(P, options)),
        onAppend: (field, handler, options) => registerTrigger(P, field, handler, options),
    })
}

/** The members of an error of `yjs` that other errors do not have. */
const YJS_ERROR_MEMBERS = ['seq', 'cause', 'applied', 'slices']

/** Sends one `yjs` request with the bytes `bytes`, and gives the value and the bytes of the answer. */
async function yjsAsk(P, name, fields, bytes) {
    const message = { __proto__: null, op: name, name, view: openTransactions > 0 ? 'tx' : 'ctx', as: null }
    const keys = ReflectOwnKeys(fields)
    for (let i = 0; i < keys.length; i++) defineValue(message, keys[i], fields[keys[i]])
    const pair = await P.requestBytes(JSONStringify(safeCopy(message, 0, null)), bytes)
    const answer = JSONParse(pair[0])
    if (answer.diverged === true) jobRunId = null
    if (answer.error !== undefined) {
        const error = answer.error
        const thrown = new FerrobaseError(error.code, error.message)
        for (let i = 0; i < YJS_ERROR_MEMBERS.length; i++) {
            const key = YJS_ERROR_MEMBERS[i]
            if (error[key] !== undefined && error[key] !== null) defineValue(thrown, key, error[key])
        }
        throw thrown
    }
    return { __proto__: null, value: answer.ok, bytes: pair[1] }
}

function yjsObject(name, value, what) {
    if (value === null || typeof value !== 'object') throw typeError(name, `${what} must be an object`)
    return value
}

function yjsString(name, value, what) {
    if (typeof value !== 'string') throw typeError(name, `${what} must be a string`)
    return value
}

/** `{ collection, id, field }`, the field of one row. */
function yjsTarget(name, target) {
    yjsObject(name, target, 'the target')
    return {
        __proto__: null,
        collection: collectionArg(name, ownOption(name, target, 'collection')),
        id: idArg(name, ownOption(name, target, 'id')),
        field: yjsString(name, ownOption(name, target, 'field'), 'the field'),
    }
}

/** The option `key` of `options`, or null; `check` reads a value that is there. */
function yjsOption(name, options, key, check) {
    if (options === undefined) return null
    const value = ownOption(name, yjsObject(name, options, 'the options'), key)
    return value === undefined ? null : check(name, value, key)
}

function yjsSeq(name, value, what) {
    if (!NumberIsInteger(value) || value < 0) throw typeError(name, `${what} must be an integer of 0 or more`)
    return value
}

async function yjsState(P, target, options) {
    const name = 'yjs.state'
    const fields = { __proto__: null, target: yjsTarget(name, target), seq: yjsOption(name, options, 'seq', yjsSeq) }
    const answer = await yjsAsk(P, name, fields)
    return { state: new Uint8ArrayConstructor(answer.bytes), seq: answer.value.seq }
}

async function yjsApply(P, target, update, options) {
    const name = 'yjs.apply'
    const fields = {
        __proto__: null,
        target: yjsTarget(name, target),
        expectSeq: yjsOption(name, options, 'expectSeq', yjsSeq),
        version: yjsOption(name, options, 'version', yjsString),
    }
    if (!ArrayBufferIsView(update) || TypedArrayTag(update) !== 'Uint8Array') throw typeError(name, 'the update must be a Uint8Array')
    return (await yjsAsk(P, name, fields, bytesOf(update))).value
}

async function yjsCreateVersion(P, target, options) {
    const name = 'yjs.createVersion'
    const fields = {
        __proto__: null,
        target: yjsTarget(name, target),
        label: yjsOption(name, options, 'label', yjsString),
        kind: yjsOption(name, options, 'kind', yjsString),
    }
    return (await yjsAsk(P, name, fields)).value
}

async function yjsVersions(P, target) {
    const name = 'yjs.versions'
    return (await yjsAsk(P, name, { __proto__: null, target: yjsTarget(name, target) })).value
}

async function yjsDeleteVersion(P, target, version) {
    const name = 'yjs.deleteVersion'
    const fields = { __proto__: null, target: yjsTarget(name, target), version: yjsString(name, version, 'the version id') }
    return (await yjsAsk(P, name, fields)).value
}

async function yjsRestore(P, target, version, options) {
    const name = 'yjs.restore'
    const fields = {
        __proto__: null,
        target: yjsTarget(name, target),
        version: yjsString(name, version, 'the version id'),
        expectSeq: yjsOption(name, options, 'expectSeq', yjsSeq),
    }
    return (await yjsAsk(P, name, fields)).value
}

async function yjsShareToken(P, options) {
    const name = 'yjs.shareToken'
    yjsObject(name, options, 'the options')
    const share = yjsObject(name, ownOption(name, options, 'share'), 'share')
    const fields = {
        __proto__: null,
        target: yjsTarget(name, ownOption(name, options, 'document')),
        role: yjsString(name, ownOption(name, options, 'role'), 'role'),
        share: {
            __proto__: null,
            collection: collectionArg(name, ownOption(name, share, 'collection')),
            id: idArg(name, ownOption(name, share, 'id')),
        },
        expiresAt: yjsSeq(name, ownOption(name, options, 'expiresAt'), 'expiresAt'),
    }
    return (await yjsAsk(P, name, fields)).value
}

// `convert` (plan 2d-4, ruling 14): the functions are in `web/convert.js`. Each is a side request and throws
// `unavailable_here` at the load, in a guard or a hook, and in a transaction, as `fetch` does: a conversion can take
// minutes.
function convertOf(P) {
    return ObjectFreeze({
        file: (bytes, options) => convertFile(P, bytes, options),
        read: (bytes, options) => convertRead(P, bytes, options),
        write: (model, options) => convertWrite(P, model, options),
        text: (bytes, options) => convertText(P, bytes, options),
    })
}

/** The request of a KV operation: `op` is `kv`, `kind` the operation, and each field of `fields` is a primitive. */
function kvRequest(name, kind, fields) {
    const request = { __proto__: null, op: 'kv', name, view: openTransactions > 0 ? 'tx' : 'ctx', as: null, kind }
    const keys = ReflectOwnKeys(fields)
    for (let i = 0; i < keys.length; i++) defineValue(request, keys[i], fields[keys[i]])
    return request
}

/** A text of at most `MAX_KV_KEY_BYTES` bytes with no lone surrogate. */
function kvTextOk(text) {
    return typeof text === 'string' && !utf8Over(text, MAX_KV_KEY_BYTES) && StringToWellFormed(text) === text
}

function kvKey(key) {
    if (typeof key !== 'string' || key.length === 0 || utf8Over(key, MAX_KV_KEY_BYTES) || StringToWellFormed(key) !== key) {
        throw new FerrobaseError('invalid_row', `the key of a KV row must be a text of 1 to ${MAX_KV_KEY_BYTES} bytes of UTF-8`, { field: 'key' })
    }
    return key
}

/** The options of `kv.set` and `kv.list`: an object, or none. */
function kvOptions(name, options) {
    if (options !== undefined && (options === null || typeof options !== 'object')) throw typeError(name, 'the options must be an object')
}

/** `kv.get(key)`: the value, or null when there is no live row. */
async function kvGet(P, key) {
    const answer = await askIn(P, kvRequest('kv.get', 'get', { key: kvKey(key) }))
    return answer.value === null ? null : JSONParse(answer.value)
}

/**
 * `kv.set(key, value, { ttl, ifAbsent })`: true when it set. `ttl` is milliseconds from 1 to 30 days; with `ifAbsent` the
 * row is set only when no live row has the key.
 */
async function kvSet(P, key, value, options) {
    kvOptions('kv.set', options)
    const ttl = options === undefined || options.ttl === undefined ? null : options.ttl
    if (ttl !== null && (typeof ttl !== 'number' || !NumberIsFinite(ttl) || ttl < 1 || ttl > MAX_KV_TTL)) {
        throw typeError('kv.set', `the ttl must be a number of milliseconds from 1 to ${MAX_KV_TTL} (30 days)`)
    }
    const ifAbsent = options === undefined || options.ifAbsent === undefined ? false : options.ifAbsent
    if (typeof ifAbsent !== 'boolean') throw typeError('kv.set', 'ifAbsent must be true or false')
    const checked = kvKey(key)
    const json = JSONStringify(plainValue(value, 'value'))
    if (utf8Over(json, MAX_KV_VALUE_BYTES)) {
        throw new FerrobaseError('invalid_row', `the value of a KV row must be JSON of at most ${MAX_KV_VALUE_BYTES} bytes`, { field: 'value' })
    }
    const fields = { key: checked, value: json, ttl: ttl === null ? null : ttl - (ttl % 1), ifAbsent }
    return (await askIn(P, kvRequest('kv.set', 'set', fields))).set
}

/** `kv.delete(key)`: true when a live row was deleted. */
async function kvDelete(P, key) {
    return (await askIn(P, kvRequest('kv.delete', 'delete', { key: kvKey(key) }))).deleted
}

/**
 * `kv.list({ prefix, after, limit })`: a page `[{ key, value }]` in key order; `limit` is 1 to 1,000 (1,000 when it is not
 * given). A page stops once its keys and values hold 4 MiB (it has at least one row): its `more` is true when a live row
 * is left, and its `cursor` is the last key, for the `after` of the next page.
 */
async function kvList(P, options) {
    kvOptions('kv.list', options)
    const prefix = options === undefined || options.prefix === undefined ? null : options.prefix
    const after = options === undefined || options.after === undefined ? null : options.after
    const limit = options === undefined || options.limit === undefined ? MAX_KV_LIST : options.limit
    if (prefix !== null && !kvTextOk(prefix)) throw typeError('kv.list', `the prefix must be a text of at most ${MAX_KV_KEY_BYTES} bytes`)
    if (after !== null && !kvTextOk(after)) throw typeError('kv.list', `after must be a text of at most ${MAX_KV_KEY_BYTES} bytes`)
    if (typeof limit !== 'number' || !NumberIsInteger(limit) || limit < 1 || limit > MAX_KV_LIST) {
        throw typeError('kv.list', `the limit must be a whole number from 1 to ${MAX_KV_LIST}`)
    }
    const answer = await askIn(P, kvRequest('kv.list', 'list', { prefix, after, limit }))
    const rows = []
    for (let i = 0; i < answer.keys.length; i++) append(rows, { key: answer.keys[i][0], value: JSONParse(answer.keys[i][1]) })
    // The page: `more` says that a live row is left, and `cursor` (the last key) is the `after` of the next page.
    const cursor = rows.length === 0 ? null : rows[rows.length - 1].key
    ReflectDefineProperty(rows, 'more', { __proto__: null, value: answer.more === true, enumerable: false })
    ReflectDefineProperty(rows, 'cursor', { __proto__: null, value: cursor, enumerable: false })
    return rows
}

/**
 * `kv.limit({ key, max, windowMs, cost })`: one hit on the fixed-window counter `key` of the package that counts `cost`
 * hits (default 1). The hit counts only when the count of the window plus `cost` is at most `max`; a refused hit counts
 * nothing. The answer is `{ allowed, remaining, retryAfterMs }`.
 * Each option out of its range is a `TypeError` (ruling 5), also a bad key, and no request goes to Rust.
 */
async function kvLimit(P, options) {
    if (options === null || typeof options !== 'object') throw typeError('kv.limit', 'the options must be an object')
    const { key, max, windowMs } = options
    // An own option only: a `cost` on `Object.prototype` must not change each limit of the realm.
    const ownCost = ownOption('kv.limit', options, 'cost')
    const cost = ownCost === undefined ? 1 : ownCost
    if (!kvTextOk(key) || key.length === 0) throw typeError('kv.limit', `the key must be a text of 1 to ${MAX_KV_KEY_BYTES} bytes of UTF-8`)
    if (typeof max !== 'number' || !NumberIsInteger(max) || max < 1 || max > MAX_KV_LIMIT) {
        throw typeError('kv.limit', `max must be a whole number from 1 to ${MAX_KV_LIMIT}`)
    }
    if (typeof windowMs !== 'number' || !NumberIsInteger(windowMs) || windowMs < 1 || windowMs > MAX_KV_TTL) {
        throw typeError('kv.limit', `windowMs must be a whole number of milliseconds from 1 to ${MAX_KV_TTL} (30 days)`)
    }
    if (typeof cost !== 'number' || !NumberIsInteger(cost) || cost < 0 || cost > MAX_KV_LIMIT) {
        throw typeError('kv.limit', `cost must be a whole number from 0 to ${MAX_KV_LIMIT}`)
    }
    const answer = (await askIn(P, kvRequest('kv.limit', 'limit', { key, max, windowMs, cost }))).limit
    return { allowed: answer.allowed, remaining: answer.remaining, retryAfterMs: answer.retryAfterMs }
}

// `tokens` and `codes` (plan 3b, ruling 23): signed tokens that need no table, and one-time codes that a table holds as keyed
// hashes. Rust makes the MACs, the digits and the id: the key never comes into this module. A token works in a transaction
// and a hook; a code works outside a transaction only (Rust refuses it in the others); neither works in a guard or at the
// load. Each request has no prototype and only primitive values, as `kv`'s. The options are own data properties only
// (`ownOption`), so `Object.prototype.ttl = 1` is no option. Rust checks each limit again.
const MAX_TOKEN_BYTES = 4096
const MAX_TOKEN_PURPOSE_BYTES = 64
const MAX_TOKEN_SUBJECT_BYTES = 256
const MAX_TOKEN_DATA_BYTES = 2048
const MIN_TOKEN_TTL = 1000
const MAX_TOKEN_TTL = 30 * 86_400_000
const MAX_CODE_TTL = 3_600_000
// An email-proof code (the package-sessions design, R7, R8): at most 15 minutes, and a mail that the server sends.
const MAX_PROOF_CODE_TTL = 900_000
const CODE_PLACE = '{code}'
const MAX_MAIL_SUBJECT_BYTES = 512
const MAX_MAIL_BODY_BYTES = 1024 * 1024
const MIN_CODE_DIGITS = 6
const MAX_CODE_DIGITS = 10
const MAX_CODE_ID_BYTES = 64
const TOKEN_PURPOSE = /^[a-z0-9_.:-]+$/
const CODE_DIGITS = /^[0-9]+$/
// The same texts as Rust's: a token or a code that is not right says nothing of why.
const INVALID_TOKEN = 'the token is not valid'
const INVALID_CODE = 'the code is not valid'

function tokensOf(P) {
    return ObjectFreeze({
        sign: inCallOnly('tokens.sign', (options) => tokenSign(P, options)),
        verify: inCallOnly('tokens.verify', (text, options) => tokenVerify(P, text, options)),
    })
}

function codesOf(P) {
    return ObjectFreeze({
        issue: inCallOnly('codes.issue', (options) => codeIssue(P, options)),
        redeem: inCallOnly('codes.redeem', (options) => codeRedeem(P, options)),
    })
}

/** The request of `tokens` or `codes`: `op` names the operation, and each field of `fields` is a primitive. */
function secretRequest(name, op, fields) {
    const request = { __proto__: null, op, name, view: openTransactions > 0 ? 'tx' : 'ctx', as: null }
    const keys = ReflectOwnKeys(fields)
    for (let i = 0; i < keys.length; i++) defineValue(request, keys[i], fields[keys[i]])
    return request
}

/** The options object of a call: an object, else `TypeError`. */
function secretOptions(name, options) {
    if (options === undefined || options === null || typeof options !== 'object') throw typeError(name, 'the options must be an object')
}

function secretPurpose(name, options) {
    const purpose = ownOption(name, options, 'purpose')
    if (typeof purpose !== 'string' || purpose.length === 0 || purpose.length > MAX_TOKEN_PURPOSE_BYTES || !RegExpTest(TOKEN_PURPOSE, purpose)) {
        throw typeError(name, `the purpose must be a text of 1 to ${MAX_TOKEN_PURPOSE_BYTES} characters of a-z, 0-9, _ . : -`)
    }
    return purpose
}

function secretSubject(name, options) {
    const subject = ownOption(name, options, 'subject')
    if (typeof subject !== 'string' || subject.length === 0 || utf8Over(subject, MAX_TOKEN_SUBJECT_BYTES) || StringToWellFormed(subject) !== subject) {
        throw typeError(name, `the subject must be a text of 1 to ${MAX_TOKEN_SUBJECT_BYTES} bytes of UTF-8`)
    }
    return subject
}

/** The ttl in whole milliseconds, from 1 second to `most`. */
function secretTtl(name, options, most, label) {
    const ttl = ownOption(name, options, 'ttl')
    if (typeof ttl !== 'number' || !NumberIsFinite(ttl) || ttl < MIN_TOKEN_TTL || ttl > most) {
        throw typeError(name, `the ttl must be a number of milliseconds from 1 second to ${label}`)
    }
    return ttl - (ttl % 1)
}

/** `tokens.sign({ purpose, subject, data, ttl })`: the text of a signed token, which ends `ttl` milliseconds from now. */
async function tokenSign(P, options) {
    const name = 'tokens.sign'
    secretOptions(name, options)
    const purpose = secretPurpose(name, options)
    const subject = secretSubject(name, options)
    const ttl = secretTtl(name, options, MAX_TOKEN_TTL, '30 days')
    const given = ownOption(name, options, 'data')
    let data = 'null'
    if (given !== undefined) {
        try {
            // One pass: the strict copy refuses a cycle, a `bigint` and each other value that is not JSON.
            data = JSONStringify(plainValue(given, 'data'))
        } catch {
            throw typeError(name, 'the data must be JSON')
        }
        if (typeof data !== 'string' || utf8Over(data, MAX_TOKEN_DATA_BYTES)) {
            throw typeError(name, `the data must be JSON of at most ${MAX_TOKEN_DATA_BYTES} bytes`)
        }
    }
    return (await askIn(P, secretRequest(name, 'token.sign', { purpose, subject, data, ttl }))).token
}

/**
 * `tokens.verify(text, { purpose })`: `{ subject, data, expiresAt }`, or `invalid_token` (one fixed message for each cause)
 * or `token_expired`. A text of more than 4 KiB is `invalid_token` before any request.
 */
async function tokenVerify(P, text, options) {
    const name = 'tokens.verify'
    secretOptions(name, options)
    const purpose = secretPurpose(name, options)
    // A header or query value that is missing reads as `null`: that is a bad token from the client, not a fault of the app.
    if (typeof text !== 'string' || utf8Over(text, MAX_TOKEN_BYTES) || StringToWellFormed(text) !== text) throw new FerrobaseError('invalid_token', INVALID_TOKEN)
    const answer = await askIn(P, secretRequest(name, 'token.verify', { text, purpose }))
    return { subject: answer.subject, data: answer.data, expiresAt: answer.expiresAt }
}

/** True for the code unit of a character that may stand next to `{code}`: a space, a tab, a line feed or a carriage return (as `code_space` in Rust). */
function codeSpace(unit) {
    return unit === 0x20 || unit === 0x09 || unit === 0x0a || unit === 0x0d
}

/**
 * True when `text` holds `{code}` exactly one time, as a word of its own: the character before it and the one after it
 * are each a `codeSpace` or the start or the end of the text. So no URL, tag or word holds the code.
 */
function oneCodePlace(text) {
    const first = StringIndexOf(text, CODE_PLACE)
    if (first === -1 || StringIndexOf(text, CODE_PLACE, first + CODE_PLACE.length) !== -1) return false
    const end = first + CODE_PLACE.length
    return (first === 0 || codeSpace(StringCharCodeAt(text, first - 1))) && (end === text.length || codeSpace(StringCharCodeAt(text, end)))
}

/**
 * The `mail` of an email-proof code: a plain object with `subject` (one line of 1 to 512 bytes) and `text` (at most
 * 1 MiB, with `{code}` one time, as a word of its own). It is plain text only: an `html` could put the code in a URL that
 * a remote image load or a link scanner opens. Each other value is a `TypeError`.
 */
function proofMail(name, mail) {
    if (!isPlainObject(mail)) throw typeError(name, 'the mail must be a plain object { subject, text }')
    const keys = ReflectOwnKeys(mail)
    for (let i = 0; i < keys.length; i++) {
        if (keys[i] === 'html') throw typeError(name, 'an email-proof mail is plain text: it has no html')
        if (keys[i] !== 'subject' && keys[i] !== 'text') throw typeError(name, 'the mail has only subject and text')
    }
    const subject = ownOption(name, mail, 'subject')
    const text = ownOption(name, mail, 'text')
    if (typeof subject !== 'string' || subject.length === 0 || utf8Over(subject, MAX_MAIL_SUBJECT_BYTES) || StringIndexOf(subject, '\n') !== -1 || StringIndexOf(subject, '\r') !== -1) {
        throw typeError(name, `the mail subject must be one line of 1 to ${MAX_MAIL_SUBJECT_BYTES} bytes`)
    }
    if (typeof text !== 'string' || utf8Over(text, MAX_MAIL_BODY_BYTES) || !oneCodePlace(text)) {
        throw typeError(name, 'the mail text must hold {code} one time, as a word of its own, in at most 1 MiB')
    }
    // No prototype: a `toJSON` that app code put on `Object.prototype` cannot rewrite the request.
    return { __proto__: null, subject, text }
}

/**
 * `codes.issue({ purpose, subject, ttl, digits })`: `{ id, code }`; `ttl` is 1 second to 1 hour, `digits` 6 to 10 (6).
 * With `proof: 'email'` and `mail`, the server checks that `subject` is an email, keeps its normal form, and mails the
 * code itself: the answer is `{ id }` only, and `ttl` is at most 15 minutes. `mail` without `proof` is a `TypeError`.
 */
async function codeIssue(P, options) {
    const name = 'codes.issue'
    secretOptions(name, options)
    const purpose = secretPurpose(name, options)
    const subject = secretSubject(name, options)
    const proof = ownOption(name, options, 'proof')
    const mail = ownOption(name, options, 'mail')
    if (proof !== undefined && proof !== 'email') throw typeError(name, "the proof must be 'email'")
    if (proof === undefined && mail !== undefined) throw typeError(name, "a mail needs proof: 'email'")
    const ttl = proof === undefined ? secretTtl(name, options, MAX_CODE_TTL, '1 hour') : secretTtl(name, options, MAX_PROOF_CODE_TTL, '15 minutes')
    const given = ownOption(name, options, 'digits')
    const digits = given === undefined ? MIN_CODE_DIGITS : given
    if (typeof digits !== 'number' || !NumberIsInteger(digits) || digits < MIN_CODE_DIGITS || digits > MAX_CODE_DIGITS) {
        throw typeError(name, `the digits must be a whole number from ${MIN_CODE_DIGITS} to ${MAX_CODE_DIGITS}`)
    }
    if (proof === undefined) {
        const answer = await askIn(P, secretRequest(name, 'code.issue', { purpose, subject, ttl, digits }))
        return { id: answer.id, code: answer.code }
    }
    const fields = proofMail(name, mail)
    const answer = await askIn(P, secretRequest(name, 'code.issue', { purpose, subject, ttl, digits, proof, mail: fields }))
    return { id: answer.id }
}

/**
 * `codes.redeem({ id, code, purpose })`: the subject of the code, once; `invalid_code` (one fixed message) for each other
 * case. A code that is not 6 to 10 digits is `invalid_code` before any request.
 */
async function codeRedeem(P, options) {
    const name = 'codes.redeem'
    secretOptions(name, options)
    const purpose = secretPurpose(name, options)
    const id = ownOption(name, options, 'id')
    const code = ownOption(name, options, 'code')
    // A missing query value reads as `null`: that is a bad code from the client, not a fault of the app.
    if (typeof id !== 'string' || typeof code !== 'string') throw new FerrobaseError('invalid_code', INVALID_CODE)
    const shaped = code.length >= MIN_CODE_DIGITS && code.length <= MAX_CODE_DIGITS && RegExpTest(CODE_DIGITS, code)
    if (!shaped || id.length > MAX_CODE_ID_BYTES || StringToWellFormed(id) !== id) throw new FerrobaseError('invalid_code', INVALID_CODE)
    return (await askIn(P, secretRequest(name, 'code.redeem', { id, code, purpose }))).subject
}

// The database primitive (spec 6.3 to 6.6). Each database call is one request: a JSON text `{ op, name, view, as,
// … }` that Rust serves for the call that runs (section 8.6). Rust decides what a request may do from the call that it
// serves; the view in the text only names the object that made it (`global`: the module's `db`; `ctx`: the `db` of the
// context, and `can` and `authorize` outside a transaction; `tx`: the handle of `db.transaction`).

const FILTER = Symbol.for('ferrobase.filter')
const SNAKE_CASE = /^[a-z][a-z0-9]*(_[a-z0-9]+)*$/
const RegExpTest = uncurry(RegExp.prototype.test)
const ObjectIsFrozen = Object.isFrozen
const ObjectPrototype = Object.prototype
const ReflectOwnKeys = Reflect.ownKeys
const NumberIsFinite = Number.isFinite
const OPERATIONS = ObjectFreeze(['read', 'create', 'update', 'delete'])
const HOLDS_THE_WRITER = 'db is not available while a transaction is open: use ctx.db or tx; the call holds the single writer'
const IN_A_ROUTE = 'in a route use ctx.db, which acts for the caller, or ctx.admin.db, which has full authority'
const IN_A_SEAT_RULE = 'a seat rule decides from its context only: it has no db, no KV, no jobs and no network'

// The seat rules that run now (`hooks.beforeSeat`). A seat call can be nested in a `before` hook whose write changes
// `users`, so it does not change `callKind`: it counts here, and the count goes back when the rule ends. While it is not
// zero, each `db`, `kv`, `jobs.enqueue`, `secrets`, `tokens`, `codes`, `can` and `authorize` call throws
// `unavailable_here`. Rust refuses each request of a seat call too (`CallScope::Seat`). The count is of the runtime, not
// of the call: while a seat rule runs inside the write of a `before` or `beforeCommit` hook, other pending work of that
// hook that calls `db`, `kv` or a timer gets `unavailable_here` too (it can only refuse more).
let seatRules = 0

// The transactions of the call that are open. A call on a shared thread has a runtime of its own, so this count is
// the call's own (its writer scope).
let openTransactions = 0

// The kind of the call that ran last in this runtime: `guard`, `before`, `beforeCommit`, `after` or `job`. A write
// runtime holds hooks only, a shared runtime holds `after` and `job` calls only, so this is the kind of the running call.
let callKind = null

// The handle of a side request (plan 3b, ruling 11) is new in the runtime. A side request is `{ op, h, ...fields }` with
// `op` first: Rust tells a side request from a database request by the prefix `{"op":"<op>"` of its text (`side_kind`).
let sideHandles = 0

function newSideHandle() {
    sideHandles += 1
    return sideHandles
}

/**
 * The one builder of a side request: `op` and `h` are the first two keys, whatever the order of `fields`. The request
 * has no prototype, so that a `toJSON` that app code put on `Object.prototype` cannot rewrite it; its values are
 * primitives (a field that is an array or an object would be reachable by `Array.prototype.toJSON`).
 */
function sideRequest(op, h, fields) {
    const request = { __proto__: null, op, h }
    if (fields !== undefined) {
        const keys = ReflectOwnKeys(fields)
        for (let i = 0; i < keys.length; i++) {
            if (keys[i] !== 'op' && keys[i] !== 'h') defineValue(request, keys[i], fields[keys[i]])
        }
    }
    return request
}

// True while the call is a job run (a job with a job id, or an `after` run with a run id): only its writes have keys
// (plan 2, Task 2B; ruling 7 of g88). `runCall` sets it for each call of the runtime.
let jobRun = false

// The ids of a job run (spec 11.4). `jobRunId` is the job id, or null outside a job run and after a divergence. An id
// of a run comes from the job id and a label: the write's order number k (`nextOrder` mirrors the numbers that Rust
// gives: one for each record write outside a transaction and each `db.transaction`, with no own key) and the index of
// the id within that write (`w:<k>:<i>`); the own key of a write (`o:<key>:<i>`); in a transaction, its label and a
// count (`<label>:<n>`); a `newId()` outside a transaction, the next order number and a count (`n:<k>:<n>`). A replayed
// write takes its number as the first run did, so unchanged code makes the same ids in each run.
let jobRunId = null
let nextOrder = 0
let newIdCount = 0
let txScope = null
let txIndex = 0

/** A new id: the id of `label` in a job run, else a random ULID that Rust makes. */
function makeId(label) {
    if (jobRunId === null || label === null) return native.newId()
    return native.jobId(jobRunId, label)
}

/**
 * The label of the write of a view (`view`, its own `key` or null) that is about to send its request: it takes the
 * next order number as Rust does. Null outside a job run, after a divergence, and for a write in a transaction.
 */
function writeScope(view, key) {
    if (!jobRun || jobRunId === null || view === 'tx') return null
    if (key !== null) return `o:${key}`
    newIdCount = 0
    return `w:${nextOrder++}`
}

/**
 * Gives each create op of `ops` with no id its id: from `scope` and its index in the write, or in a transaction from
 * its label. In a job run such a create says so (`generated`): at a place whose key a diverged run replaced, Rust gives
 * it the id of that run (spec 11.4).
 */
function assignIds(view, ops, scope) {
    let index = 0
    for (let i = 0; i < ops.length; i++) {
        const op = ops[i]
        if (op.create === undefined || op.record.id !== undefined) continue
        let label = null
        if (view === 'tx') label = txScope === null ? null : `${txScope}:${txIndex++}`
        else if (scope !== null) label = `${scope}:${index++}`
        defineValue(op.record, 'id', makeId(label))
        if (jobRun) defineValue(op, 'generated', true)
    }
}

// A write key: 16 to 64 characters of `[A-Za-z0-9_-]` (`WriteKey::parse`).
const WRITE_KEY = /^[A-Za-z0-9_-]{16,64}$/

function typeError(name, message) {
    return new TypeErrorConstructor(`${name}: ${message}`)
}

// The options of a write: `key` for each write, and `record` only for a write that gives a record (create, update).
const KEY_OPTION = ObjectFreeze(['key'])
const RECORD_OPTIONS = ObjectFreeze(['key', 'record'])

/** The names of `allowed` as text: `key`, or `key and record`. */
function optionNames(allowed) {
    let text = ''
    for (let i = 0; i < allowed.length; i++) text = i === 0 ? allowed[i] : `${text} and ${allowed[i]}`
    return text
}

/**
 * Refuses each own key of the write options `options` that is not in `allowed`, with a `TypeError` that names it and
 * the options (decision D4 of G121): a typo such as `records` must not be ignored, or the record comes back after all.
 * `record` on a write that gives no record (delete, batch, a transaction) has its own text (ruling R18).
 */
function checkWriteOptions(name, options, allowed) {
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        let known = false
        for (let j = 0; j < allowed.length; j++) if (allowed[j] === own[i]) known = true
        if (known) continue
        if (own[i] === 'record') throw typeError(name, `record is not an option here: it gives no record; the options are ${optionNames(allowed)}`)
        throw typeError(name, `${StringSlice(StringConstructor(own[i]), 0, 64)} is not an option of a write; the options are ${optionNames(allowed)}`)
    }
}

/**
 * The own key of a write of a job run, from the options of the write (`{ key }`), or null. A key outside a job run, a
 * key of a write in a transaction, and a key that is not a write key are a `TypeError` that names `key`. An option
 * that is not in `allowed` is a `TypeError` too (`checkWriteOptions`).
 */
function writeKeyOption(name, view, options, allowed) {
    if (options === undefined) return null
    if (options === null || typeof options !== 'object') throw typeError(name, 'the options must be an object')
    checkWriteOptions(name, options, allowed)
    // An own data property only, as the other options: a key on the prototype or a getter is no key of this write.
    const key = ownOption(name, options, 'key')
    if (key === undefined) return null
    if (!jobRun) throw typeError(name, 'only a job run has write keys: key works in a job only')
    if (view === 'tx') throw typeError(name, 'a write in a transaction has the key of its transaction: give key to db.transaction')
    if (typeof key !== 'string' || !RegExpTest(WRITE_KEY, key)) {
        throw typeError(name, 'the key must be 16 to 64 characters of A-Z, a-z, 0-9, "_" and "-"')
    }
    return key
}

/**
 * Whether a create or an update gives its record (decision D1 of G121): true with no options and with no `record`;
 * `{ record: false }` reads and gives none, so a write beside a large row does not parse that row into the call. A
 * `record` that is not a boolean is a `TypeError` that names it. `writeKeyOption` checked the options object first.
 */
function recordOption(name, options) {
    if (options === undefined) return true
    const record = ownOption(name, options, 'record')
    if (record === undefined) return true
    if (typeof record !== 'boolean') throw typeError(name, 'record must be true or false')
    return record
}

/** Appends `value` to the array `list` with no call of a replaceable method. */
function append(list, value) {
    defineValue(list, list.length, value)
}

function invalidRow(field, why) {
    return new FerrobaseError('invalid_row', `the value of the field ${field} ${why}: it cannot be stored`, { field })
}

function isPlainObject(value) {
    if (value === null || typeof value !== 'object' || ArrayIsArray(value)) return false
    const prototype = ReflectGetPrototypeOf(value)
    return prototype === ObjectPrototype || prototype === null
}

/**
 * The strict writer of a value of a record: null, a boolean, a finite number, a string, an array or a plain object of
 * those. Each other value (`undefined`, a function, a symbol, a `bigint`, a number that is not finite, a `Date`, a
 * `Map`) throws `invalid_row` with the field.
 */
function plainValue(value, field) {
    return safeCopy(value, 0, field)
}

/** An array with no prototype: `JSON.stringify` still writes it as an array, and no `toJSON` of `Array.prototype` is seen. */
function nullList() {
    return ObjectSetPrototypeOf([], null)
}

/**
 * The one deep copy of a value that goes to Rust, into objects and arrays with no prototype, so that a `toJSON` that app
 * code put on `Object.prototype` or `Array.prototype` cannot rewrite what is written. With a `field` it is strict (the
 * writer of `plainValue`: only JSON values, else `invalid_row`); with no field it is the copy of `ask`, which keeps the
 * result of `JSON.stringify` as it was: an `undefined`, a function or a symbol is left out of an object and is `null` in
 * an array, and a value of another kind (a `Date`, a `bigint`) is kept as it is. A value nested deeper than
 * `MAX_VALUE_DEPTH`, or that holds one of its own ancestors (a cycle), is `invalid_row`. `path` holds the ancestors at
 * the indexes 0 to `depth - 1`: a cycle stops at its first repeat, so a cycle with many paths back cannot make the walk
 * exponential before the depth bound.
 */
function safeCopy(value, depth, field, path = nullList()) {
    if (value === null) return null
    const type = typeof value
    if (type === 'string' || type === 'boolean') return value
    if (type === 'number') {
        if (field !== null && !NumberIsFinite(value)) throw invalidRow(field, 'is not a finite number')
        return value
    }
    if (type !== 'object') {
        if (field !== null) throw invalidRow(field, `is ${type === 'undefined' ? 'undefined' : 'a ' + type}`)
        return value
    }
    const isArray = ArrayIsArray(value)
    if (!isArray && !isPlainObject(value)) {
        if (field !== null) throw invalidRow(field, 'is not a plain object or an array')
        return value
    }
    let refused = depth > MAX_VALUE_DEPTH
    for (let i = 0; i < depth && !refused; i++) refused = path[i] === value
    if (refused) throw invalidRow(field === null ? 'request' : field, `is nested deeper than ${MAX_VALUE_DEPTH} levels, or has a cycle`)
    defineValue(path, depth, value)
    if (isArray) {
        const list = nullList()
        for (let i = 0; i < value.length; i++) {
            const item = safeCopy(value[i], depth + 1, field, path)
            append(list, field === null && (item === undefined || typeof item === 'function' || typeof item === 'symbol') ? null : item)
        }
        return list
    }
    const object = { __proto__: null }
    const keys = ReflectOwnKeys(value)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] !== 'string') continue
        const item = safeCopy(value[keys[i]], depth + 1, field, path)
        if (field === null && (item === undefined || typeof item === 'function' || typeof item === 'symbol')) continue
        defineValue(object, keys[i], item)
    }
    return object
}

/** A record for the data core: an object whose values pass the strict writer. */
function recordValue(name, record) {
    if (!isPlainObject(record)) throw typeError(name, 'the record must be a plain object')
    const out = { __proto__: null }
    const keys = ReflectOwnKeys(record)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] === 'string') defineValue(out, keys[i], plainValue(record[keys[i]], keys[i]))
    }
    return out
}

/**
 * The record or the `set` of a write, and the record of a check: as `recordValue`, with no `_version`. A record that
 * the database returned has `_version`, and a write ignores it (spec 6.2), so such a record can be written back.
 */
function writeValue(name, record) {
    const out = recordValue(name, record)
    ReflectDeleteProperty(out, '_version')
    return out
}

// The state of each `json` field of a hook row, by its getter, so that `jsonBytes` can take the size of a field that no
// code read.
const lazyFields = new WeakMap()
const LazyFieldGet = uncurry(WeakMap.prototype.get)
const LazyFieldSet = uncurry(WeakMap.prototype.set)

/** The `json` field `key` of a hook row as an accessor: `text` is parsed at the first read, and each read gives one value. */
function lazyField(record, key, text) {
    const field = { __proto__: null, text, read: false, value: undefined }
    const get = () => {
        if (!field.read) {
            field.value = JSONParse(field.text)
            field.read = true
        }
        return field.value
    }
    // As a write of a data property: a frozen record refuses it, and an object that inherits the record gets its own.
    function set(value) {
        if (this !== record) return defineValue(this, key, value)
        if (ObjectIsFrozen(record)) throw new TypeErrorConstructor(`'${key}' is read-only`)
        field.value = value
        field.read = true
    }
    LazyFieldSet(lazyFields, get, field)
    ReflectDefineProperty(record, key, { __proto__: null, get, set, enumerable: true, configurable: true })
}

/** A row of a hook input: each `{ t: i }` (no other value of a row is an object) is the field of the text `texts[i]`. */
function hookRecord(wire, texts) {
    if (!isPlainObject(wire)) return
    const keys = ObjectKeys(wire)
    for (let i = 0; i < keys.length; i++) {
        const value = wire[keys[i]]
        if (value !== null && typeof value === 'object') lazyField(wire, keys[i], texts[value.t])
    }
}

/** The rows of the context of a `guard`, `before`, `beforeCommit` or `after` call (`hook_input.rs`). */
function hookRows(context) {
    const texts = context.texts
    if (texts === undefined) return
    ReflectDeleteProperty(context, 'texts')
    hookRecord(context.record, texts)
    hookRecord(context.old, texts)
    hookRecord(context.values, texts)
    const changes = context.changes
    if (!ArrayIsArray(changes)) return
    for (let i = 0; i < changes.length; i++) {
        hookRecord(changes[i].record, texts)
        hookRecord(changes[i].old, texts)
    }
}

/** The own getter of a property descriptor; a `get` that app code put on `Object.prototype` is not one. */
function getterOf(property) {
    return ReflectGetOwnPropertyDescriptor(property, 'get') === undefined ? undefined : property.get
}

/**
 * The record of a create or update `before` hook as it is before the hook runs, for `recordPatch`: `was` holds the getter
 * of each `json` field and the value of each other field, which is a primitive.
 */
function recordBefore(record) {
    const was = { __proto__: null }
    const keys = ObjectKeys(record)
    for (let i = 0; i < keys.length; i++) {
        const property = ReflectGetOwnPropertyDescriptor(record, keys[i])
        const get = getterOf(property)
        defineValue(was, keys[i], get === undefined ? property.value : get)
    }
    return { __proto__: null, record, keys, was }
}

/**
 * Whether the JSON of `value` is `text`. It is compared before the strict copy of `plainValue`, which costs more than
 * the parse: a value that did not change is not copied. A value with no JSON (a cycle) is not `text`.
 */
function writesAs(value, text) {
    try {
        return JSONStringify(value) === text
    } catch {
        return false
    }
}

/**
 * The answer of a create or update `before` hook: `{ set, removed }`, the fields that the hook set and the names of those
 * it deleted; Rust keeps each other field as it was, so a `json` field that no code read is not parsed or written again.
 * A read field whose JSON is its text did not change. A record that the hook replaced is sent whole.
 */
function recordPatch(before, record) {
    const set = { __proto__: null }
    const removed = nullList()
    const whole = record === before.record ? null : recordValue('the record of a before hook', record)
    const keys = ReflectOwnKeys(whole === null ? record : whole)
    for (let i = 0; i < keys.length; i++) {
        const key = keys[i]
        if (typeof key !== 'string') continue
        if (whole !== null) {
            defineValue(set, key, whole[key])
            continue
        }
        const had = ReflectGetOwnPropertyDescriptor(before.was, key) !== undefined
        const was = had ? before.was[key] : undefined
        if (typeof was === 'function' && getterOf(ReflectGetOwnPropertyDescriptor(record, key)) === was) {
            const field = LazyFieldGet(lazyFields, was)
            if (field.read && !writesAs(field.value, field.text)) defineValue(set, key, plainValue(field.value, key))
            continue
        }
        const value = record[key]
        if (had && value === was) continue
        defineValue(set, key, plainValue(value, key))
    }
    const kept = whole === null ? record : whole
    for (let i = 0; i < before.keys.length; i++) {
        if (ReflectGetOwnPropertyDescriptor(kept, before.keys[i]) === undefined) append(removed, before.keys[i])
    }
    return { __proto__: null, set, removed }
}

/**
 * The UTF-8 bytes of the JSON of `record[field]`: of a `json` field of a hook row that no code read or set, those of its
 * text, with no parse; of each other value, those of `JSON.stringify`. A field that the record does not have is 0.
 */
function jsonBytes(record, field) {
    if (record === null || typeof record !== 'object') throw typeError('jsonBytes', 'the record must be an object')
    if (typeof field !== 'string') throw typeError('jsonBytes', 'the field must be a string')
    const property = ReflectGetOwnPropertyDescriptor(record, field)
    if (property === undefined) return 0
    const get = getterOf(property)
    const lazy = get === undefined ? undefined : LazyFieldGet(lazyFields, get)
    const text = lazy !== undefined && !lazy.read ? lazy.text : JSONStringify(record[field])
    return text === undefined ? 0 : native.utf8Length(text)
}

function collectionArg(name, collection) {
    if (typeof collection !== 'string') throw typeError(name, 'the collection must be a string')
    return collection
}

function idArg(name, target) {
    if (typeof target === 'string') return target
    if (target !== null && typeof target === 'object' && typeof target.id === 'string') return target.id
    throw typeError(name, 'the id must be a string, or a record with a string id')
}

/** The user id of `db.withActor(userId)`: a string that is not empty. Rust checks it against `users` at the commit. */
function actorArg(name, userId) {
    if (typeof userId !== 'string' || userId.length === 0) throw typeError(name, 'the user id must be a string that is not empty')
    return userId
}

function userArg(name, user) {
    if (user === null || typeof user !== 'object' || typeof user.id !== 'string' || typeof user.role !== 'string') {
        throw typeError(name, 'the user must be an object with a string id and a string role')
    }
    return { id: user.id, role: user.role }
}

function messageOf(error) {
    if (error !== null && typeof error === 'object' && typeof error.message === 'string') return error.message
    return StringConstructor(error)
}

/** The JSON of a `where`: a filter object of the builder (its JSON writer), or a plain object, sent as it is. */
function whereValue(name, collection, where) {
    if (where === null || typeof where !== 'object') throw typeError(name, 'where must be a filter or a plain object')
    const write = where[FILTER]
    if (typeof write === 'function') {
        let made
        try {
            made = write()
        } catch (error) {
            throw new FerrobaseError('invalid_expression', `${name}: ${messageOf(error)}`)
        }
        if (made.address !== undefined && made.address !== collection) {
            throw new FerrobaseError('invalid_expression', `${name}: the filter is of the collection ${made.address}, not of ${collection}`)
        }
        return made.json
    }
    if (!isPlainObject(where)) throw typeError(name, 'where must be a filter or a plain object')
    return plainValue(where, 'where')
}

/**
 * The value of the own data property `key` of `options`, or `undefined`. A property that app code put on a prototype
 * (`Object.prototype.expand = ...`) is not an option, and an accessor is refused: its getter would run app code at a
 * point where the request is half made.
 */
function ownOption(name, options, key) {
    const descriptor = ReflectGetOwnPropertyDescriptor(options, key)
    if (descriptor === undefined) return undefined
    if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw typeError(name, `${key} must be a data property`)
    return descriptor.value
}

/** The `where` of the options of a read, as the JSON of the request, or null for none. */
function whereOption(name, collection, options) {
    const where = ownOption(name, options, 'where')
    return where === undefined || where === null ? null : whereValue(name, collection, where)
}

/** A list option (`orderBy`, `expand`, `groupBy`, `measures`) as plain JSON, or null when it is not given. */
function listOption(name, options, key, nullAllowed) {
    const list = ownOption(name, options, key)
    if (list === undefined || (nullAllowed && list === null)) return null
    if (!ArrayIsArray(list)) throw typeError(name, `${key} must be an array`)
    return plainValue(list, key)
}

/**
 * The value of the own property `key` of `object`, which must be a data property (`label` names it in the error); a
 * missing property gives `undefined`. A getter is never run: it would run app code while the request is half made.
 */
function ownData(name, object, key, label) {
    const descriptor = ReflectGetOwnPropertyDescriptor(object, key)
    if (descriptor === undefined) return undefined
    if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw typeError(name, `${label} must be a data property`)
    return descriptor.value
}

/** The kind of a value that is not a field name, for an error message. The value itself is not shown. */
function kindOf(value) {
    if (value === undefined || value === null) return StringConstructor(value)
    return `a ${typeof value}`
}

/**
 * The length of the array `list`, from its own `length` descriptor, so that a Proxy's `get` is never asked; `label`
 * names the list in the error.
 */
function ownLength(name, list, label) {
    const length = ownData(name, list, 'length', `${label}.length`)
    if (typeof length !== 'number') throw typeError(name, `${label} must be an array`)
    return length
}

/**
 * The copy of a list of field names, made in ONE pass over the original: each entry is read once, from its own data
 * descriptor, checked to be a string, and that same value goes into the copy (an array with no prototype). A second read
 * (the copy of `plainValue`) could get another value from a Proxy than the check saw. An error names the entry.
 */
function copyFieldNames(name, list, label) {
    if (!ArrayIsArray(list)) throw typeError(name, `${label} must be an array of field names`)
    const length = ownLength(name, list, label)
    const out = nullList()
    for (let i = 0; i < length; i++) {
        const entry = ownData(name, list, StringConstructor(i), `${label}[${i}]`)
        if (typeof entry !== 'string') throw typeError(name, `${label}[${i}] is ${kindOf(entry)}, not a field name`)
        append(out, entry)
    }
    return out
}

/** The `fields` option of a read: a list of field names, or null when it is not given. The data core checks each name. */
function fieldsOption(name, options) {
    const fields = ownOption(name, options, 'fields')
    if (fields === undefined || fields === null) return null
    return copyFieldNames(name, fields, 'fields')
}

/**
 * The copy of one item of `expand`, made in one pass as `copyFieldNames`: a path, or a plain object whose own keys are
 * exactly `path` (a string) and `fields` (an array of field names), both data properties, for the fields of the last
 * node of the path. A symbol key, another key and an accessor are refused.
 */
function copyExpandItem(name, item, label) {
    if (typeof item === 'string') return item
    const why = 'an expand item is a path or an object { path, fields }'
    if (!isPlainObject(item)) throw typeError(name, `${label} is ${kindOf(item)}: ${why}`)
    const keys = ReflectOwnKeys(item)
    for (let k = 0; k < keys.length; k++) {
        if (typeof keys[k] !== 'string') throw typeError(name, `${label} has a symbol key: ${why}`)
        if (keys[k] !== 'path' && keys[k] !== 'fields') throw typeError(name, `${label} has the key ${StringSlice(keys[k], 0, 64)}: ${why}`)
    }
    const path = ownData(name, item, 'path', `${label}.path`)
    if (typeof path !== 'string') throw typeError(name, `${label}.path must be a string`)
    const fields = ownData(name, item, 'fields', `${label}.fields`)
    if (fields === undefined) throw typeError(name, `${label} has no fields: ${why}`)
    return { __proto__: null, path, fields: copyFieldNames(name, fields, `${label}.fields`) }
}

/** The `expand` option of `db.find`: a list of paths and `{ path, fields }` objects, or null when it is not given. */
function expandOption(name, options) {
    const expand = ownOption(name, options, 'expand')
    if (expand === undefined || expand === null) return null
    if (!ArrayIsArray(expand)) throw typeError(name, 'expand must be an array')
    const length = ownLength(name, expand, 'expand')
    const out = nullList()
    for (let i = 0; i < length; i++) {
        const label = `expand[${i}]`
        append(out, copyExpandItem(name, ownData(name, expand, StringConstructor(i), label), label))
    }
    return out
}

function findOptions(name, collection, options) {
    const out = { where: null, orderBy: null, limit: null, expand: null, fields: null, maxBytes: null }
    if (options === undefined || options === null) return out
    if (typeof options !== 'object') throw typeError(name, 'the options must be an object')
    out.where = whereOption(name, collection, options)
    out.orderBy = listOption(name, options, 'orderBy', false)
    out.expand = expandOption(name, options)
    out.fields = fieldsOption(name, options)
    const limit = ownOption(name, options, 'limit')
    if (limit !== undefined) {
        if (typeof limit !== 'number' || !NumberIsFinite(limit)) throw typeError(name, 'limit must be a number')
        out.limit = limit
    }
    const maxBytes = ownOption(name, options, 'maxBytes')
    if (maxBytes !== undefined && maxBytes !== null) {
        if (typeof maxBytes !== 'number' || !NumberIsFinite(maxBytes)) throw typeError(name, 'maxBytes must be a number')
        // The expand path bounds its related rows by their JSON bytes, a second unit (ruling R8).
        if (out.expand !== null) throw typeError(name, 'maxBytes cannot be given with expand')
        out.maxBytes = maxBytes
    }
    return out
}

/** The options of `db.get`: `fields`, or `{ fields: null }` when no options are given. */
function getOptions(name, options) {
    if (options === undefined || options === null) return { fields: null }
    if (typeof options !== 'object') throw typeError(name, 'the options must be an object')
    return { fields: fieldsOption(name, options) }
}

/** The options of `db.aggregate`: `where`, `groupBy` and `measures`, as the `agg` frame has them. */
function aggregateOptions(name, collection, options) {
    if (options === null || typeof options !== 'object') throw typeError(name, 'the options must be an object')
    return {
        where: whereOption(name, collection, options),
        groupBy: listOption(name, options, 'groupBy', true),
        measures: listOption(name, options, 'measures', true),
    }
}

// The op is a new object with these fields only: the item cannot set `generated`, which only `assignIds` sets.
function opValue(name, item) {
    if (item === null || typeof item !== 'object') throw typeError(name, 'each item must be an object')
    if (item.create !== undefined) {
        const record = writeValue(name, item.record)
        return { create: collectionArg(name, item.create), record }
    }
    if (item.update !== undefined) return { update: collectionArg(name, item.update), id: idArg(name, item.id), set: writeValue(name, item.set) }
    if (item.delete !== undefined) return { delete: collectionArg(name, item.delete), id: idArg(name, item.id) }
    throw typeError(name, 'an item has create, update or delete')
}

/**
 * Sends one request and gives the answer object; an answer with an error throws its `FerrobaseError`. An answer that
 * says that the job run diverged (spec 11.4) makes the ids of the rest of the run random. `parse` reads the answer
 * text: `JSONParse`, or `native.parseWritten` for a committed write, whose answer `{ notSent: true }` says that the
 * rows did not fit in the call.
 */
async function askVia(send, message, parse = JSONParse) {
    return answerOf(await send(requestText(message)), parse)
}

/**
 * The JSON text of one request. The request and each value nested in it are copied into objects and arrays with no
 * prototype, so that a `toJSON` that the app put on `Object.prototype` or `Array.prototype` cannot rewrite them.
 */
function requestText(message) {
    return JSONStringify(safeCopy(message, 0, null))
}

/** The answer object of the answer text `text`, as `askVia` gives it. */
function answerOf(text, parse = JSONParse) {
    const answer = parse(text)
    if (answer.diverged === true) jobRunId = null
    // The message comes from Rust, as the message of the guard of a reply too long to send does.
    if (answer.notSent === true) throw new FerrobaseError('written_not_sent', answer.message, { seq: answer.seq })
    if (answer.error !== undefined) {
        const error = answer.error
        throw new FerrobaseError(error.code, error.message, {
            field: error.field === null ? undefined : error.field,
            reason: error.reason === null ? undefined : error.reason,
            seq: typeof error.seq === 'number' ? error.seq : undefined,
        })
    }
    return answer
}

/**
 * `askVia` with the shared native: a request of a global (`fetch`, a timer, a body stream, a route answer). Rust refuses
 * each request of a primitive of a package that comes through it (`State::send_request`).
 */
function ask(message) {
    return askVia(native.request, message)
}

/** `askVia` with the native of the package `P`: Rust knows the package of the request, and the JS does not say it. */
function askIn(P, message, parse) {
    return askVia(P.request, message, parse)
}

/** `askIn` with the bytes of `buffer` beside the request. Such a request has no bytes in its answer. */
async function askWithBytes(P, message, buffer) {
    return answerOf((await P.requestBytes(requestText(message), buffer))[0])
}

/** Throws before anything when the module's `db` is used while a transaction of the call is open (spec 8.6). */
function checkScope(name, view) {
    // A seat rule has no view of the database at all: not the module's `db`, not `ctx.db`.
    if (seatRules > 0) throw unavailable(name, IN_A_SEAT_RULE)
    // A route acts for its caller (`ctx.db`) or with full authority (`ctx.admin.db`): the module's `db` has no place in it.
    // A listener call has the same two views, and a frame function (`pages.frameAncestors`) has `ctx.admin.db` only.
    if (
        view === 'global' &&
        (callKind === 'route' || callKind === 'rpc' || callKind === 'channelRule' || callKind === 'listener' || callKind === 'frameAncestors')
    ) {
        throw unavailable(name, IN_A_ROUTE)
    }
    if ((view === 'global' || view === 'route' || view === 'admin') && openTransactions > 0) throw unavailable(name, HOLDS_THE_WRITER)
}

/** The value of a bound parameter of `sql`: an array or a plain object binds as its JSON text. */
function sqlParam(name, value) {
    if (value === null || typeof value === 'boolean' || typeof value === 'string') return value
    if (typeof value === 'number') {
        if (!NumberIsFinite(value)) throw typeError(name, 'a value is a number that is not finite')
        return value
    }
    if (ArrayIsArray(value) || isPlainObject(value)) return JSONStringify(plainValue(value, 'value'))
    throw typeError(name, 'a value is null, a boolean, a number, a string, an array or a plain object')
}

/** The text and the values of a tagged template; anything else is a `TypeError`. */
function sqlRequest(name, strings, values) {
    if (!ArrayIsArray(strings) || !ObjectIsFrozen(strings) || !ArrayIsArray(strings.raw) || strings.length !== values.length + 1) {
        throw typeError(name, 'sql takes a tagged template only: db.sql`SELECT ... ${value}`')
    }
    let text = ''
    const params = []
    for (let i = 0; i < strings.length; i++) {
        if (typeof strings[i] !== 'string') throw typeError(name, 'sql takes a tagged template only')
        text += strings[i]
        if (i < values.length) {
            // A plain `?`: the data core takes only plain markers, bound in order (Task 10).
            text += '?'
            append(params, sqlParam(name, values[i]))
        }
    }
    return { text, params }
}

// `db.read(fn)` (plan user-sql-read): a read with SQL as a user, in one snapshot. Rust is the authority: each check here
// (the names, the peers, the ranges, the places) is an early error only, and the data core checks each one again. A
// statement goes to Rust as pieces and values, never as one text: a text piece is scanned there like any other text, and
// no value of JS becomes part of the SQL text.

const NO_READ_IN_A_LEASE =
    'a guard, a before hook, a beforeCommit hook and a data step have no db.read: they read on the connection of their write'
const NO_READ_WITH_FULL_AUTHORITY = 'a read with SQL acts for a user: use ctx.db.read, or db.as(user).read; full authority has db.sql'
const NO_READ_IN_A_TRANSACTION = 'db.read is not available while a transaction is open: a transaction reads on the writer'
const READ_ALIAS = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/
const MAX_READ_TIMEOUT_MS = 30000
const MAX_STREAM_BATCH = 1000
const FragmentGet = uncurry(WeakMap.prototype.get)
const FragmentSet = uncurry(WeakMap.prototype.set)

// The parts of each fragment, by fragment. A fragment is a frozen object with no prototype and no property: only this
// table gives it a meaning, so server code cannot make one by hand, and a fragment is no promise (it has no `then`).
const readFragments = new WeakMap()

function invalidRequest(name, why) {
    return new FerrobaseError('invalid_request', `${name}: ${why}`)
}

/** Throws `unavailable_here` where a read has no place: a guard, a hook, a data step, full authority, a transaction. */
function checkReadPlace(name, view, as) {
    if (seatRules > 0) throw unavailable(name, IN_A_SEAT_RULE)
    const inALease = callKind === 'guard' || callKind === 'before' || callKind === 'beforeCommit' || callKind === 'migrationStep'
    if (inALease || view === 'ctx') throw unavailable(name, NO_READ_IN_A_LEASE)
    if (view === 'tx' || openTransactions > 0) throw unavailable(name, NO_READ_IN_A_TRANSACTION)
    if (as === null && view !== 'route') throw unavailable(name, NO_READ_WITH_FULL_AUTHORITY)
}

/** The `holdMs` of the options of `db.read`, or undefined: 1 to the operator's maximum (ruling 30). */
function readHoldOption(P, name, options) {
    if (options === undefined || options === null) return undefined
    if (typeof options !== 'object') throw typeError(name, 'the options must be an object')
    const hold = ownOption(name, options, 'holdMs')
    if (hold === undefined) return undefined
    if (typeof hold !== 'number' || !NumberIsInteger(hold) || hold < 1 || hold > P.readHoldMaxMs) {
        throw invalidRequest(name, `holdMs must be a whole number of milliseconds from 1 to ${P.readHoldMaxMs}`)
    }
    return hold
}

/** A new frozen fragment of the parts `parts`. */
function makeFragment(parts) {
    const fragment = ObjectFreeze({ __proto__: null })
    FragmentSet(readFragments, fragment, ObjectFreeze(parts))
    return fragment
}

/** The parts of the fragment `value`; anything else is a `TypeError`. */
function partsOf(name, value) {
    const parts = value !== null && typeof value === 'object' ? FragmentGet(readFragments, value) : undefined
    if (parts === undefined) throw typeError(name, 'the argument must be a fragment of read.sql, read.table, read.field, read.alias or read.join')
    return parts
}

function textPart(text) {
    return ObjectFreeze({ __proto__: null, kind: 'text', text })
}

/** Appends each part of `parts` to `list`. */
function appendParts(list, parts) {
    for (let i = 0; i < parts.length; i++) append(list, parts[i])
}

/** `read.sql`: the text parts of the template, and each `${}`: a fragment is joined, any other value is bound. */
function readSql(name, strings, values) {
    if (!ArrayIsArray(strings) || !ObjectIsFrozen(strings) || !ArrayIsArray(strings.raw) || strings.length !== values.length + 1) {
        throw typeError(name, 'read.sql takes a tagged template only: read.sql`SELECT ... ${value}`')
    }
    const parts = []
    for (let i = 0; i < strings.length; i++) {
        if (typeof strings[i] !== 'string') throw typeError(name, 'read.sql takes a tagged template only')
        if (strings[i] !== '') append(parts, textPart(strings[i]))
        if (i < values.length) {
            const value = values[i]
            const inner = value !== null && typeof value === 'object' ? FragmentGet(readFragments, value) : undefined
            if (inner !== undefined) appendParts(parts, inner)
            else append(parts, ObjectFreeze({ __proto__: null, kind: 'value', value: sqlParam(name, value) }))
        }
    }
    return makeFragment(parts)
}

/** The early check of a collection and a field (ruling 1): `collection_not_a_peer`, or `invalid_request` for an unknown name. */
function checkReadName(P, name, collection, field) {
    const found = P.schemaHas(collection, field)
    if (found === 'not_a_peer') {
        throw new FerrobaseError('collection_not_a_peer', `${name}: the package cannot name the collection ${collection}: its package is not a peer`)
    }
    if (found !== 'known') {
        throw invalidRequest(name, field === null ? `the collection ${collection} is unknown` : `the collection ${collection} has no field "${field}"`)
    }
}

/** The pieces and the values of the parts of a statement, as Rust takes them (design section 3). */
function statementOf(parts) {
    const pieces = []
    const values = []
    for (let i = 0; i < parts.length; i++) {
        const part = parts[i]
        if (part.kind === 'text') append(pieces, part.text)
        else if (part.kind === 'value') {
            append(pieces, { p: values.length })
            append(values, part.value)
        } else if (part.kind === 'table') append(pieces, part.where === null ? { t: part.collection } : { tw: [part.collection, part.where] })
        else if (part.kind === 'field') append(pieces, { f: [part.collection, part.field] })
        else append(pieces, { a: part.alias })
    }
    return { pieces, values }
}

/** The options of `read.all` and `read.stream`: `timeoutMs` (1 to 30,000), `signal`, and for a stream `batch` (1 to 1,000). */
function statementOptions(name, options, stream) {
    const out = { timeoutMs: undefined, signal: null, batch: undefined }
    if (options === undefined || options === null) return out
    if (typeof options !== 'object') throw typeError(name, 'the options must be an object')
    const timeout = ownOption(name, options, 'timeoutMs')
    if (timeout !== undefined) {
        if (typeof timeout !== 'number' || !NumberIsInteger(timeout) || timeout < 1 || timeout > MAX_READ_TIMEOUT_MS) {
            throw invalidRequest(name, `timeoutMs must be a whole number of milliseconds from 1 to ${MAX_READ_TIMEOUT_MS}`)
        }
        out.timeoutMs = timeout
    }
    const signal = ownOption(name, options, 'signal')
    if (signal !== undefined && signal !== null) {
        signalState(signal, name)
        out.signal = signal
    }
    if (stream) {
        const batch = ownOption(name, options, 'batch')
        if (batch !== undefined) {
            if (typeof batch !== 'number' || !NumberIsInteger(batch) || batch < 1 || batch > MAX_STREAM_BATCH) {
                throw invalidRequest(name, `batch must be a whole number of rows from 1 to ${MAX_STREAM_BATCH}`)
            }
            out.batch = batch
        }
    }
    return out
}

/**
 * The side request that interrupts the statement of the read `read` that works now (ruling 2). Rust cancels only a read
 * that the package of the request began as the user `as`.
 */
async function cancelRead(P, read, as) {
    try {
        await P.request(JSONStringify(sideRequest('read.cancel', newSideHandle(), { read, as: { id: as.id } })))
    } catch {}
}

/**
 * The `read` object of one read: `send(fields)` sends a request of the read `id` through its view, which reads as the
 * user `as`. The read ends when the function of `db.read` settles (`state.ended`); each later use is `invalid_request`.
 */
function newReadSession(P, id, as, send) {
    const state = { ended: false, collections: [] }
    const live = (name) => {
        if (state.ended) throw invalidRequest(name, 'the read has ended: a read ends when the function of db.read settles')
        if (openTransactions > 0) throw unavailable(name, NO_READ_IN_A_TRANSACTION)
    }
    // A request with the `signal` of its call: an abort sends `read.cancel`, and the call gets `signal.reason`.
    const ask = async (fields, signal) => {
        if (signal === null) return send(fields)
        const record = signalState(signal, 'read')
        const onAbort = () => {
            cancelRead(P, id, as)
        }
        addListener(signal, 'abort', onAbort, false, false, undefined)
        let answer
        try {
            answer = await send(fields)
        } catch (error) {
            if (record.aborted) throw record.reason
            throw error
        } finally {
            removeListener(signal, 'abort', onAbort, false)
        }
        if (record.aborted) throw record.reason
        return answer
    }
    const withStatement = (fields, parts) => {
        const statement = statementOf(parts)
        defineValue(fields, 'read', id)
        defineValue(fields, 'pieces', statement.pieces)
        defineValue(fields, 'values', statement.values)
        return fields
    }
    const stream = (first, rest) => {
        const name = 'read.stream'
        const template = ArrayIsArray(first) && ObjectIsFrozen(first) && ArrayIsArray(first.raw)
        const parts = template ? partsOf(name, readSql(name, first, rest)) : partsOf(name, first)
        const options = statementOptions(name, template ? undefined : rest[0], true)
        live(name)
        const open = withStatement({ kind: 'open' }, parts)
        if (options.timeoutMs !== undefined) defineValue(open, 'timeoutMs', options.timeoutMs)
        const next = { kind: 'next', read: id }
        if (options.batch !== undefined) defineValue(next, 'batch', options.batch)
        // `new`: no request yet; `open`: the statement is open in Rust; `done`: closed or ended.
        let phase = 'new'
        const close = async () => {
            const wasOpen = phase === 'open'
            phase = 'done'
            if (wasOpen) await send({ kind: 'close', read: id })
        }
        const iterator = {
            async next() {
                if (phase === 'done') return { value: undefined, done: true }
                if (phase === 'new' && options.signal !== null && signalState(options.signal, name).aborted) {
                    phase = 'done'
                    throw signalState(options.signal, name).reason
                }
                live(name)
                try {
                    if (phase === 'new') {
                        phase = 'open'
                        state.collections = (await ask(open, options.signal)).collections
                    }
                    const answer = await ask(next, options.signal)
                    state.collections = answer.collections
                    if (answer.rows === null) {
                        phase = 'done'
                        return { value: undefined, done: true }
                    }
                    return { value: answer.rows, done: false }
                } catch (error) {
                    // A failed step closed the stream in Rust; an abort after a batch did not: close it, so the next
                    // stream of the read can open.
                    try {
                        await close()
                    } catch {}
                    throw error
                }
            },
            async return(value) {
                await close()
                return { value, done: true }
            },
            [SymbolAsyncIterator]() {
                return iterator
            },
        }
        return ObjectFreeze(iterator)
    }
    const api = ObjectFreeze({
        sql(strings, ...values) {
            return readSql('read.sql', strings, values)
        },
        table(collection, where) {
            if (typeof collection !== 'string') throw typeError('read.table', "the collection must be a text: read.table('pkg/name')")
            checkReadName(P, 'read.table', collection, null)
            const filter = where === undefined || where === null ? null : whereValue('read.table', collection, where)
            return makeFragment([ObjectFreeze({ __proto__: null, kind: 'table', collection, where: filter })])
        },
        field(collection, field) {
            if (typeof collection !== 'string' || typeof field !== 'string') {
                throw typeError('read.field', "the collection and the field must be texts: read.field('pkg/name', 'field')")
            }
            checkReadName(P, 'read.field', collection, field)
            return makeFragment([ObjectFreeze({ __proto__: null, kind: 'field', collection, field })])
        },
        alias(alias) {
            if (typeof alias !== 'string') throw typeError('read.alias', 'the alias must be a text')
            const lower = StringToLowerCase(alias)
            const internal = StringStartsWith(lower, 'sqlite_') || StringStartsWith(lower, 'pragma_') || StringStartsWith(lower, '_')
            if (!RegExpTest(READ_ALIAS, alias) || internal || P.isTableName(alias)) {
                throw invalidRequest('read.alias', 'an alias matches [A-Za-z_][A-Za-z0-9_]{0,63}, is not the name of a table and does not start with _')
            }
            return makeFragment([ObjectFreeze({ __proto__: null, kind: 'alias', alias })])
        },
        join(fragments, separator) {
            if (!ArrayIsArray(fragments)) throw typeError('read.join', 'the first argument must be an array of fragments')
            const between = typeof separator === 'string' ? (separator === '' ? [] : [textPart(separator)]) : partsOf('read.join', separator)
            const parts = []
            for (let i = 0; i < fragments.length; i++) {
                if (i > 0) appendParts(parts, between)
                appendParts(parts, partsOf('read.join', fragments[i]))
            }
            return makeFragment(parts)
        },
        async all(fragment, options) {
            const parts = partsOf('read.all', fragment)
            const given = statementOptions('read.all', options, false)
            live('read.all')
            if (given.signal !== null && signalState(given.signal, 'read.all').aborted) throw signalState(given.signal, 'read.all').reason
            const fields = withStatement({ kind: 'all' }, parts)
            if (given.timeoutMs !== undefined) defineValue(fields, 'timeoutMs', given.timeoutMs)
            const answer = await ask(fields, given.signal)
            state.collections = answer.collections
            return answer.rows
        },
        stream(first, ...rest) {
            return stream(first, rest)
        },
        async explain(fragment) {
            const parts = partsOf('read.explain', fragment)
            live('read.explain')
            return (await send(withStatement({ kind: 'explain' }, parts))).rows
        },
        collections() {
            const out = []
            for (let i = 0; i < state.collections.length; i++) append(out, state.collections[i])
            return out
        },
    })
    return { state, api }
}

/**
 * A view of the database: `view` is `global`, `ctx` or `tx`; `as` is the user of `db.as(user)`, or null. `prefix`
 * names the functions in messages (`db` or `tx`). `actor` is the user id of `db.withActor(userId)`, or null: Rust records
 * it as the actor of the audit rows of each write of the view, and keeps the view's full authority.
 */
function makeView(P, view, as, prefix, actor = null) {
    const name = (fn) => `${prefix}${as === null || view === 'route' ? '' : '.as(user)'}${actor === null ? '' : '.withActor(userId)'}.${fn}`
    const request = (fn, op, fields, parse) => {
        const message = { op, name: name(fn), view, as }
        if (actor !== null) defineValue(message, 'actor', actor)
        const keys = ReflectOwnKeys(fields)
        for (let i = 0; i < keys.length; i++) defineValue(message, keys[i], fields[keys[i]])
        return askIn(P, message, parse)
    }
    // A write of these views is committed when its answer comes, so a record that does not fit in the call is the
    // catchable `written_not_sent` (G121-(2)). In `tx` and `ctx` the write is not committed yet: running out of memory
    // there ends the call, and the transaction rolls back (ruling R16).
    const committed = view === 'global' || view === 'route' || view === 'admin'
    // `key` is the own key of a write of a job run, or null (`writeKeyOption`). With `records` false the answer has no
    // record: Rust reads none, and a key of a job stores none.
    // The checks of the write are done: it takes its order number and its ids (`writeScope`, `assignIds`), then sends.
    const write = async (fn, ops, key, records) => {
        assignIds(view, ops, writeScope(view, key))
        return (await request(fn, 'write', { ops, key, records }, committed ? native.parseWritten : JSONParse)).written
    }
    // Each function checks its arguments and sends its request before its first `await`, in the turn of its caller.
    const functions = {
        async get(collection, id, options) {
            checkScope(name('get'), view)
            const fields = { collection: collectionArg(name('get'), collection), id: idArg(name('get'), id) }
            defineValue(fields, 'fields', getOptions(name('get'), options).fields)
            return (await request('get', 'get', fields)).record
        },
        async find(collection, options) {
            checkScope(name('find'), view)
            collectionArg(name('find'), collection)
            const fields = findOptions(name('find'), collection, options)
            defineValue(fields, 'collection', collection)
            return (await request('find', 'find', fields)).records
        },
        async aggregate(collection, options) {
            checkScope(name('aggregate'), view)
            collectionArg(name('aggregate'), collection)
            const fields = aggregateOptions(name('aggregate'), collection, options)
            defineValue(fields, 'collection', collection)
            return (await request('aggregate', 'aggregate', fields)).groups
        },
        async create(collection, record, options) {
            checkScope(name('create'), view)
            collectionArg(name('create'), collection)
            const row = writeValue(name('create'), record)
            const key = writeKeyOption(name('create'), view, options, RECORD_OPTIONS)
            const records = recordOption(name('create'), options)
            const written = await write('create', [{ create: collection, record: row }], key, records)
            return records ? written[0] : undefined
        },
        async update(collection, target, set, options) {
            checkScope(name('update'), view)
            const op = { update: collectionArg(name('update'), collection), id: idArg(name('update'), target), set: writeValue(name('update'), set) }
            const key = writeKeyOption(name('update'), view, options, RECORD_OPTIONS)
            const records = recordOption(name('update'), options)
            const written = await write('update', [op], key, records)
            return records ? written[0] : undefined
        },
        async delete(collection, target, options) {
            checkScope(name('delete'), view)
            const op = { delete: collectionArg(name('delete'), collection), id: idArg(name('delete'), target) }
            await write('delete', [op], writeKeyOption(name('delete'), view, options, KEY_OPTION), false)
        },
        // A batch reads and gives no record (G118): its rows can be many and large, and the caller has the ids.
        async batch(items, options) {
            checkScope(name('batch'), view)
            if (!ArrayIsArray(items)) throw typeError(name('batch'), 'the argument must be an array of ops')
            const ops = []
            for (let i = 0; i < items.length; i++) append(ops, opValue(name('batch'), items[i]))
            await write('batch', ops, writeKeyOption(name('batch'), view, options, KEY_OPTION), false)
        },
        async sql(strings, ...values) {
            if (as !== null) throw unavailable(name('sql'), 'raw SQL needs full authority; db.as(user) has no sql')
            checkScope(name('sql'), view)
            return (await request('sql', 'sql', sqlRequest(name('sql'), strings, values))).rows
        },
        async read(fn, options) {
            // The place first, so that a read in a transaction gets the text of a read, not the text of the module's db.
            checkReadPlace(name('read'), view, as)
            checkScope(name('read'), view)
            if (typeof fn !== 'function') throw typeError(name('read'), 'the argument must be a function: db.read(async (read) => ...)')
            const hold = readHoldOption(P, name('read'), options)
            const begin = { kind: 'begin' }
            if (hold !== undefined) defineValue(begin, 'holdMs', hold)
            const id = (await request('read', 'read', begin)).read
            const session = newReadSession(P, id, as, (fields) => request('read', 'read', fields))
            try {
                return await fn(session.api)
            } finally {
                // The read ends when `fn` settles, also on a throw; a failed end does not hide the result or the throw (the
                // end of the call drops the read in any case).
                session.state.ended = true
                try {
                    await request('read', 'read', { kind: 'end', read: id })
                } catch {}
            }
        },
    }
    // `db.auditLog(query)`: the module's `db` (and `db.as(user)`), `ctx.db` of a route and `ctx.admin.db`. A transaction
    // has none: the call holds the writer. Rust reads each field of the query again.
    if (view === 'global' || view === 'admin' || view === 'route') {
        defineValue(functions, 'auditLog', async (query) => {
            checkScope(name('auditLog'), view)
            if (query !== undefined && query !== null && !isPlainObject(query)) {
                throw typeError(name('auditLog'), 'the query must be a plain object')
            }
            const fields = { query: query === undefined || query === null ? null : plainValue(query, 'query') }
            const page = await request('auditLog', 'auditLog', fields)
            return { rows: page.rows, next: page.next }
        })
    }
    // `db.audit.event(event)` (audit design 12): the global `db`, `ctx.admin.db` (each also with `withActor`) and the handle
    // of a transaction, never with `as`. Outside a transaction it is a commit of its own; in one it joins that commit. The
    // package of the row is the package of this module: Rust takes it from the natives, never from the event. Rust checks
    // each value again.
    const events = (view === 'global' || view === 'admin' || view === 'tx') && as === null
    const event = async (fields) => {
        checkScope(name('audit.event'), view)
        if (!isPlainObject(fields)) throw typeError(name('audit.event'), 'the event must be a plain object: { kind, collection, record, detail }')
        const value = plainValue(fields, 'event')
        // Outside a transaction of a job run the event takes the next order number, as Rust gives it a key.
        writeScope(view, null)
        await request('audit.event', 'auditEvent', { event: value })
    }
    if (as === null && actor === null) {
        defineValue(functions, 'as', (user) => makeView(P, view, userArg(`${prefix}.as`, user), prefix))
    }
    // `db.withActor(userId)` (audit design 4.3): only the views of full authority, the global `db` and `ctx.admin.db`.
    if ((view === 'global' || view === 'admin') && as === null && actor === null) {
        defineValue(functions, 'withActor', (userId) => makeView(P, view, null, prefix, actorArg(`${prefix}.withActor`, userId)))
    }
    // `ctx.db` of a route (`route`, `as` is the caller) has a transaction that acts for the caller; `ctx.admin.db` (`admin`)
    // has the one of the global `db`.
    if ((view === 'global' || view === 'admin') && as === null) {
        defineValue(functions, 'transaction', transactionOf(P, view, null, name('transaction'), actor))
    }
    if (view === 'route') defineValue(functions, 'transaction', transactionOf(P, view, as, `${prefix}.transaction`))
    const guarded = {}
    const keys = ReflectOwnKeys(functions)
    for (let i = 0; i < keys.length; i++) defineValue(guarded, keys[i], inCallOnly(name(keys[i]), functions[keys[i]]))
    if (events) {
        const audit = {}
        defineValue(audit, 'event', inCallOnly(name('audit.event'), event))
        defineValue(guarded, 'audit', ObjectFreeze(audit))
    }
    return ObjectFreeze(guarded)
}

/** `run` as a function that throws `unavailable_here` at once outside a call: at the load, so that each runtime gets
 * the same table. */
function inCallOnly(name, run) {
    return function (...args) {
        if (!native.inCall()) throw unavailable(name, AT_LOAD)
        if (seatRules > 0) throw unavailable(name, IN_A_SEAT_RULE)
        return ReflectApply(run, undefined, args)
    }
}

/**
 * `db.transaction(run)` (spec 6.4 and 8.5): Rust takes the write runtime of the hooks and then opens the transaction;
 * `run(tx)`'s result commits it, a throw rolls it back and is thrown again. In a job run the transaction is one write
 * with a key (`{ key }` in `options`, or its order number; plan 2, Task 2B; spec 11.4). When an own key holds an
 * answer, `run` does not run again. At an order number `run` runs again, and Rust compares its writes at the commit
 * (G130): the same writes are rolled back, and other writes commit. In both replays the result is the JSON value of
 * `run`'s result in the run that committed. So in a job run the result of `run` must be JSON: the commit stores it with
 * the key.
 */
function transactionOf(P, view, caller, fullName, actor = null) {
    // The handle of the callback: for `ctx.db` of a route it acts for the caller, and Rust holds each request of it to that
    // user (the transaction is bound to the caller at its begin). `P.txDb` is the handle of an open transaction of the call
    // (spec 6.4): the API of `db`, with no `transaction`.
    const handle = () => (caller === null ? P.txDb : P.txDb.as(caller))
    return async function (run, options) {
        if (typeof run !== 'function') throw typeError(fullName, 'the argument must be a function')
        checkScope(fullName, view)
        const key = writeKeyOption(fullName, view, options, KEY_OPTION)
        // The transaction takes its order number as the first run did, also when its key holds an answer.
        const scope = writeScope(view, key)
        // The actor of `db.withActor` goes with the begin: the commit of the transaction records it.
        const begin = { op: 'begin', name: fullName, view, as: caller, key }
        if (actor !== null) defineValue(begin, 'actor', actor)
        const begun = await askIn(P, begin)
        if (begun.replayed !== undefined) return JSONParse(begun.replayed)
        openTransactions++
        txScope = scope
        txIndex = 0
        let result
        let stored = null
        try {
            result = await run(handle())
            if (jobRun) stored = storedResult(result)
        } catch (error) {
            openTransactions--
            txScope = null
            try {
                await askIn(P, { op: 'rollback', name: 'tx.rollback', view: 'tx', as: null })
            } catch {}
            throw error
        }
        openTransactions--
        txScope = null
        const committed = await askIn(P, { op: 'commit', name: 'tx.commit', view: 'tx', as: null, result: stored })
        // A run again that wrote what the first run wrote was rolled back: the result is that of the first run.
        if (committed.replayed !== undefined) return JSONParse(committed.replayed)
        return result
    }
}

/** The JSON text of the result of the callback of a `db.transaction` of a job run, which its key stores. */
function storedResult(result) {
    let text
    try {
        text = JSONStringify(result)
    } catch {
        throw typeError('db.transaction', 'in a job run the result of the callback must be JSON: its key stores it')
    }
    return text === undefined ? 'null' : text
}

/** The request of `can` and `authorize`: inside a transaction of the call it reads that transaction (spec 6.6). */
function check(P, name, user, operation, collection, record, set) {
    const checked = userArg(name, user)
    let known = false
    for (let i = 0; i < OPERATIONS.length; i++) known = known || OPERATIONS[i] === operation
    if (!known) throw typeError(name, 'the operation must be read, create, update or delete')
    const message = {
        op: 'check',
        name,
        view: openTransactions > 0 ? 'tx' : 'ctx',
        as: null,
        user: checked,
        operation,
        collection: collectionArg(name, collection),
        record: writeValue(name, record),
        set: set === undefined || set === null ? null : writeValue(name, set),
    }
    return askIn(P, message)
}

function canOf(P) {
    return inCallOnly('can', async (user, operation, collection, record, set) => {
        return (await check(P, 'can', user, operation, collection, record, set)).allowed
    })
}

function authorizeOf(P) {
    return inCallOnly('authorize', async (user, operation, collection, record, set) => {
        const answer = await check(P, 'authorize', user, operation, collection, record, set)
        if (!answer.allowed) throw new FerrobaseError('rule_denied', 'this write is not permitted')
    })
}

/** `throw reject(code, message, { field })` (spec 6.7): `code` is the app's code, in `snake_case`. */
function reject(code, message, options) {
    if (typeof code !== 'string' || !RegExpTest(SNAKE_CASE, code)) throw typeError('reject', 'the code must be snake_case text')
    const field = options !== undefined && options !== null && typeof options.field === 'string' ? options.field : undefined
    return new FerrobaseError('rejected', StringConstructor(message), { reason: code, field })
}

/**
 * A ULID that Rust makes (spec 6.7). In a job run (spec 11.4): in a transaction the next id of its label; else the next
 * id before the next order number (`n:<k>:<n>`).
 */
function newId() {
    if (jobRunId === null) return native.newId()
    if (openTransactions > 0 && txScope !== null) return makeId(`${txScope}:${txIndex++}`)
    return makeId(`n:${nextOrder}:${newIdCount++}`)
}

/**
 * The views of the database of one package, in its context: the module's `db`, the handle of a transaction, the `db` of a
 * guard (`get` and `find`, which read as the user of the write), the `db` of a `before` or `beforeCommit` hook (the
 * transaction of its write), the `sql` of a data step (the one tagged template, served on the connection of the
 * migration), and the `db` of `ctx.admin` of a route.
 */
function makeViews(P) {
    P.txDb = makeView(P, 'tx', null, 'tx')
    P.db = makeView(P, 'global', null, 'db')
    const guarded = makeView(P, 'ctx', null, 'db')
    // `read` of a guard throws `unavailable_here`: a guard reads on the connection of its write.
    P.guardDb = ObjectFreeze({ get: guarded.get, find: guarded.find, read: guarded.read })
    P.hookDb = makeView(P, 'ctx', null, 'db')
    P.stepSql = makeView(P, 'ctx', null, 'ctx').sql
    P.adminDb = makeView(P, 'admin', null, 'ctx.admin.db')
}

/** A `db` whose each function throws `unavailable_here` with the text `why`. */
function stubDb(why) {
    const names = ['get', 'find', 'aggregate', 'create', 'update', 'delete', 'batch', 'sql', 'read', 'as', 'withActor', 'transaction', 'auditLog']
    const stub = {}
    for (let i = 0; i < names.length; i++) {
        const name = `db.${names[i]}`
        defineValue(stub, names[i], () => {
            throw unavailable(name, why)
        })
    }
    const audit = {}
    defineValue(audit, 'event', () => {
        throw unavailable('db.audit.event', why)
    })
    defineValue(stub, 'audit', ObjectFreeze(audit))
    return ObjectFreeze(stub)
}

/** The `db` that a route call gets in place of the module's. */
const routeStubDb = stubDb(IN_A_ROUTE)

/** The `ctx.db` of a seat rule. */
const seatStubDb = stubDb(IN_A_SEAT_RULE)

/** The `db` of the context of a call of `kind`. */
function dbFor(P, kind) {
    if (kind === 'route') return routeStubDb
    if (kind === 'seat') return seatStubDb
    if (kind === 'guard') return P.guardDb
    if (kind === 'before' || kind === 'beforeCommit' || kind === 'offboard') return P.hookDb
    return P.db
}

/**
 * A function entry of a registry (part 3c-1, ruling 11): `run(input, ctx)`. `ctx.db` is the global `db` (full
 * authority); `ctx.as` is `db.as(ctx.user)` when the server gave a user, else null. The result goes to Rust in a wrapper
 * that this module makes (ruling 10): `{ value }`, the copy of `registryCopy`, or `{ fault }` when the value is not JSON.
 * `undefined` is `null`.
 */
async function runRegistry(entry, context) {
    const user = context.user
    const db = entry.P.db
    const ctx = ObjectFreeze({ registry: context.registry, entry: context.entry, user, db, as: user === null ? null : db.as(user) })
    const value = await entry.run(context.input, ctx)
    const copied = registryCopy(value === undefined ? null : value)
    // The path of a fault can hold a key of app code: it is cut as at load (`faultText`), and the reason stays whole.
    const fault =
        copied.fault === null
            ? null
            : {
                  __proto__: null,
                  path: cutUtf8(copied.fault.path, MAX_FAULT_BYTES - 2 - copied.fault.why.length),
                  why: copied.fault.why,
              }
    const answer = fault === null ? { __proto__: null, value: copied.value } : { __proto__: null, fault }
    return { __proto__: null, result: JSONStringify(answer), record: null }
}

/** The answer text of a seed request; an error is thrown as its `FerrobaseError`. */
async function seedAsk(P, op, fields) {
    return askIn(P, sideRequest(op, newSideHandle(), fields))
}

/** The fields of `ctx.users.create` that the user gave: `id` goes only when it is given. */
function seedUserFields(user) {
    if (user === null || typeof user !== 'object') throw new TypeErrorConstructor('ctx.users.create: the user must be an object')
    const fields = {}
    const names = ['email', 'role', 'password', 'name', 'username', 'superuser', 'demo', 'id']
    for (let i = 0; i < names.length; i++) {
        const value = user[names[i]]
        if (value !== undefined) defineValue(fields, names[i], value)
    }
    return fields
}

/**
 * A request of `ctx.put` for the record of seeding, in the open transaction of the put: `seed.owned` answers `{ allowed }`
 * and `seed.mark` `{ done }`. It names the collection and the row only: Rust takes the package, the environment and the run
 * from the call (a seed request of any other call is `unavailable_here`).
 */
function seedRecord(P, op, collection, id) {
    return askIn(P, { __proto__: null, op, name: 'ctx.put', view: 'tx', as: null, collection, id })
}

/** The fields of `row` but its `id`, as an object of its own: the values that a put sets on a row that the seed owns. */
function fieldsOf(row) {
    const fields = {}
    const keys = ReflectOwnKeys(row)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] === 'string' && keys[i] !== 'id') defineValue(fields, keys[i], row[keys[i]])
    }
    return fields
}

/** Whether the row `found` has each of the values `fields` gives for `names`. A value that is not a primitive is compared as JSON. */
function sameFields(found, fields, names) {
    for (let i = 0; i < names.length; i++) {
        const given = fields[names[i]]
        const has = found[names[i]]
        if (given === has) continue
        if (given === null || has === null || typeof given !== 'object' || typeof has !== 'object') return false
        if (JSONStringify(given) !== JSONStringify(has)) return false
    }
    return true
}

/**
 * `ctx.put(collection, row)` (plan 4d, ruling 26): the reentrant write of a seed, in one transaction with full authority
 * (hooks and validation apply). A row that does not exist is created; a row that the seed owns (the record of seeding has
 * it for this package, environment and collection) is updated with the fields that `row` gives; any other row is a row of a
 * user, or of another package or environment, and is `seed_row_not_seeded`, which rolls the transaction back. The row is
 * marked in the same transaction.
 */
async function seedPut(P, collection, row) {
    if (typeof collection !== 'string') throw typeError('ctx.put', 'the collection must be text')
    if (!isPlainObject(row)) {
        throw new FerrobaseError('invalid_row', 'ctx.put needs a row with a text id: use ctx.id(key) or ctx.newId()')
    }
    // Each property is read one time, so that an accessor or a Proxy cannot give the row one id and the mark another.
    const id = row.id
    if (typeof id !== 'string' || id === '') {
        throw new FerrobaseError('invalid_row', 'ctx.put needs a row with a text id: use ctx.id(key) or ctx.newId()')
    }
    const fields = fieldsOf(row)
    const created = { id }
    const names = ReflectOwnKeys(fields)
    for (let i = 0; i < names.length; i++) defineValue(created, names[i], fields[names[i]])
    await P.db.transaction(async (tx) => {
        const owned = (await seedRecord(P, 'seed.owned', collection, id)).allowed
        const found = await tx.get(collection, id)
        if (found === null) {
            await tx.create(collection, created)
        } else if (owned) {
            // A put of the values that the row has changes nothing: no `_version`, no sequence number, no change for a client.
            if (names.length > 0 && !sameFields(found, fields, names)) await tx.update(collection, id, fields)
        } else {
            throw new FerrobaseError(
                'seed_row_not_seeded',
                `the row ${id} of ${collection} is not a row that this seed wrote: a seed never changes it`
            )
        }
        await seedRecord(P, 'seed.mark', collection, id)
    })
}

/**
 * The result of `work()`. A `RangeError` or a `TypeError` (the errors of `ferrobase:seed-clock`) is thrown again as
 * `FerrobaseError('invalid_seed_date', message)`, so a failed seed has a stable code (plan seed dates, ruling 8). Each other
 * thrown value is thrown again as it is.
 */
function seedDate(work) {
    try {
        return work()
    } catch (error) {
        const prototype = error !== null && typeof error === 'object' ? ReflectGetPrototypeOf(error) : null
        if (prototype === RangeErrorPrototype || prototype === TypeErrorPrototype) {
            throw new FerrobaseError('invalid_seed_date', StringConstructor(error.message))
        }
        throw error
    }
}

/**
 * `ctx.clock` of a seed (plan seed dates, ruling 9): a frozen object with the anchor of the run (`clock` of the context, which
 * Rust gives from `SeedRunInfo`), `at(interval, day?)` and `dayAt(spec)`. The day of `at` replaces the anchor day; the offset
 * stays. The object does not change during the run: it does not follow `Date`.
 */
function seedClockOf(clock) {
    const day = clock.day
    const utcOffsetMinutes = clock.utcOffsetMinutes
    const anchor = ObjectFreeze({ __proto__: null, day, utcOffsetMinutes })
    return ObjectFreeze({
        day,
        utcOffsetMinutes,
        at(interval, otherDay) {
            const from = otherDay === undefined ? anchor : { __proto__: null, day: otherDay, utcOffsetMinutes }
            return seedDate(() => seedClockAt(interval, from))
        },
        dayAt(spec) {
            return seedDate(() => seedClockDayAt(spec, anchor))
        },
    })
}

/**
 * The call of a seed (plan 4d, ruling 10): `run(ctx)` with `env`, `clock`, `id`, `put`, `db`, `files`, `log`, `newId`, `users`
 * and `assets`. A seed gets no `fetch`, no timer, no mail and no push (`checkNotInSeed`).
 */
async function runSeed(entry, context) {
    const P = entry.P
    const env = context.env
    const files = filesOf(P)
    const ctx = ObjectFreeze({
        env,
        clock: seedClockOf(context.clock),
        id(key) {
            const id = typeof key === 'string' ? P.seedRowId(env, key) : null
            if (typeof id !== 'string') {
                throw new FerrobaseError('seed_id_key', 'a key of ctx.id is a text of 1 to 200 bytes with no control character')
            }
            return id
        },
        put(collection, row) {
            return seedPut(P, collection, row)
        },
        db: P.db,
        files,
        log: logOf(P),
        newId,
        users: ObjectFreeze({
            async create(user) {
                return seedAsk(P, 'seed.users.create', seedUserFields(user))
            },
            async get(email) {
                return (await seedAsk(P, 'seed.users.get', { email })).user
            },
            async list(options) {
                const fields = {}
                if (options !== undefined && options !== null) {
                    if (options.seeded !== undefined) defineValue(fields, 'seeded', options.seeded)
                    if (options.after !== undefined) defineValue(fields, 'after', options.after)
                    if (options.limit !== undefined) defineValue(fields, 'limit', options.limit)
                }
                return (await seedAsk(P, 'seed.users.list', fields)).users
            },
            async delete(email) {
                return (await seedAsk(P, 'seed.users.delete', { email })).deleted
            },
        }),
        assets: ObjectFreeze({
            async read(path) {
                const message = sideRequest('seed.asset', newSideHandle(), { path })
                const pair = await P.requestBytes(JSONStringify(safeCopy(message, 0, null)), undefined)
                const answer = JSONParse(pair[0])
                if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
                return pair[1]
            },
        }),
    })
    await entry.run(ctx)
    return { __proto__: null, result: 'null', record: null }
}

/**
 * The entry function of the calls. Rust calls it with the kind and the index of the registration and the context
 * object as JSON text; its promise gives the JSON text of the result (`null` for `undefined`), and for a create or
 * update `before` hook the JSON text of `recordPatch`. The function of the registration runs at once, so that its
 * synchronous part is in the first turn of the call.
 */
async function runCall(kind, index, input) {
    const entry = MapGet(table, index)
    if (entry === undefined || entry.kind !== kind) {
        throw new ErrorConstructor(`the call names the ${kind} function ${index}, which the table does not have`)
    }
    if (typeof entry.run !== 'function') {
        throw new TypeErrorConstructor(`the ${kind} registration ${index} has no function`)
    }
    // Rust parses the context of a `beforeCommit` hook before the call, and passes the value.
    const context = typeof input === 'string' ? JSONParse(input) : input
    // A seat call can be nested in a `before` hook: it leaves the state of the outer call as it is.
    if (kind === 'seat') return runSeat(entry, context)
    if (kind === 'guard' || kind === 'before' || kind === 'beforeCommit' || kind === 'after') hookRows(context)
    const answers = kind === 'before' && (entry.operation === 'create' || entry.operation === 'update')
    const given = answers && isPlainObject(context.record) ? recordBefore(context.record) : null
    // Read before the function runs: the function can change its context. Rust checks it again for each key.
    // An `after` run is a stored run too (ruling 7 of g88): its id is `run.id`, and its writes have keys as a job's. An
    // `after` id is no ULID, so its ids come from the ULID that Rust gives in `__afterIds` (`after::IDS_FIELD`), which
    // the hook does not see.
    const stored = kind === 'job' ? context.job : kind === 'after' ? context.run : null
    jobRun = stored !== null && stored !== undefined && typeof stored === 'object' && typeof stored.id === 'string'
    jobRunId = jobRun ? stored.id : null
    if (kind === 'after') {
        jobRunId = jobRun && typeof context.__afterIds === 'string' ? context.__afterIds : null
        delete context.__afterIds
    }
    callKind = kind
    resetTimers()
    nextOrder = 0
    newIdCount = 0
    txScope = null
    txIndex = 0
    // A route has its own context (`ctx.db` acts for the caller; `ctx.admin.db` has full authority) and answers with a
    // `Response`: `web/route.js`. The module's `db` has no place in it, so `dbFor('route')` gives an object that throws.
    if (kind === 'route') return runRoute(entry, context)
    if (kind === 'rpc') return runRpc(entry, context)
    if (kind === 'channelRule') return runChannelRule(entry, context)
    if (kind === 'frameAncestors') return runFrameAncestors(entry, context)
    if (kind === 'registry') return runRegistry(entry, context)
    if (kind === 'listener') return runListener(entry, context)
    if (kind === 'seed') return runSeed(entry, context)
    if (kind === 'offboard') return runOffboard(entry, context)
    if (kind === 'build') return runBuild(entry, context)
    if (kind === 'migrationStep') {
        // A data step has `sql` only: no record API (it checks the current schema, which the migration does not have yet),
        // no `db`, no `kv`, no `jobs.enqueue`.
        defineValue(context, 'sql', entry.P.stepSql)
        defineValue(context, 'log', logOf(entry.P))
        defineValue(context, 'newId', newId)
    } else {
        defineValue(context, 'db', dbFor(entry.P, kind))
    }
    const value = await entry.run(context)
    const result = settledText(value)
    let record = null
    // The strict writer: a value that cannot be stored is `invalid_row` with its field, not a dropped key.
    if (given !== null && isPlainObject(context.record)) record = settledText(recordPatch(given, context.record))
    return { __proto__: null, result: result === undefined ? 'null' : result, record }
}

/** `value` and each object and array in it, frozen. `value` comes from `JSON.parse`, so it has no cycle. */
function deepFreeze(value) {
    if (value === null || typeof value !== 'object') return value
    const keys = ReflectOwnKeys(value)
    for (let i = 0; i < keys.length; i++) deepFreeze(value[keys[i]])
    return ObjectFreeze(value)
}

/**
 * A build hook (`hooks.build`): `run(ctx)` with `ctx = { db, buildId, previousBuildId, package }`, inside one
 * `db.transaction` of the global `db` (full authority). `build.done` then writes the done-mark in that transaction, so
 * the mark and the work of the hook commit together, or neither does.
 */
async function runBuild(entry, context) {
    const P = entry.P
    await P.db.transaction(async (tx) => {
        defineValue(context, 'db', tx)
        await entry.run(ObjectFreeze(context))
        await askIn(P, { __proto__: null, op: 'build.done', name: 'build.done', view: 'tx', as: null })
    })
    return { __proto__: null, result: 'null', record: null }
}

/**
 * An offboard hook (`hooks.offboard` or `hooks.offboard.before`): `run(ctx)` with `ctx = { user, to, actor, options,
 * dryRun, self, db }`, where `db` is the hook `Tx` on the transaction of the delete. `options` is frozen. The result is
 * nothing (`undefined` or `null`) or a plain object of counts; each other value fails the delete. Rust checks the keys
 * and the counts (ruling C2).
 */
async function runOffboard(entry, context) {
    defineValue(context, 'options', deepFreeze(isPlainObject(context.options) ? context.options : {}))
    defineValue(context, 'db', entry.P.hookDb)
    const value = await entry.run(ObjectFreeze(context))
    if (value === undefined || value === null) return { __proto__: null, result: 'null', record: null }
    if (!isPlainObject(value)) {
        throw new TypeErrorConstructor('an offboard hook returns nothing or a plain object of counts')
    }
    return { __proto__: null, result: JSONStringify(value), record: null }
}

/**
 * A seat rule (`hooks.beforeSeat`): `run(ctx)` with `ctx = { kind, user, old, actor, seats, db }`, where `db` throws
 * `unavailable_here`. The value it returns is ignored; only a throw refuses: `throw reject(code, message)` refuses the
 * seat with the message, and each other throw fails the check (the write is refused too).
 */
async function runSeat(entry, context) {
    defineValue(context, 'db', seatStubDb)
    seatRules += 1
    try {
        await entry.run(context)
    } finally {
        seatRules -= 1
    }
    return { __proto__: null, result: 'null', record: null }
}

native.setEntry(runCall)

function logOf(P) {
    const write = P.log
    return ObjectFreeze({
        debug(context, message, extra) {
            emit(write, 'debug', context, message, extra)
        },
        info(context, message, extra) {
            emit(write, 'info', context, message, extra)
        },
        warn(context, message, extra) {
            emit(write, 'warn', context, message, extra)
        },
        error(context, message, extra) {
            emit(write, 'error', context, message, extra)
        },
    })
}

// A longer text is no web origin (`MAX_ORIGIN_BYTES` of pages.rs), so it is not copied to Rust.
const MAX_ORIGIN_UNITS = 300

function originRule(name, rule, origin) {
    if (typeof origin !== 'string') throw typeError(name, 'the origin must be a text')
    return origin.length <= MAX_ORIGIN_UNITS && rule(StringToWellFormed(origin))
}

const isSameSite = (origin) => originRule('isSameSite', native.isSameSite, origin)

const isAllowedFrameOrigin = (origin) => originRule('isAllowedFrameOrigin', native.isAllowedFrameOrigin, origin)

const publicUrl = () => native.publicUrl ?? null

// The natives of the package that loads next: a binding of this module, which no global or other module reaches.
let staged = null

/**
 * Rust calls this (through the namespace of this module, which it holds) with the natives of a package before it evaluates
 * the instance of that package. Only the instance's `bind` reads the slot, one time.
 */
export function stage(natives) {
    staged = natives
}

/**
 * The API of `ferrobase:server` for one package. The instance module of the package (`instance.js`) calls it one time: it
 * takes the natives that Rust staged, and the slot is empty after. No other module can import this one (`resolver.rs`),
 * so no code of an app binds again, or binds as another package.
 */
export function bind() {
    const natives = staged
    staged = null
    if (natives === null || typeof natives !== 'object') {
        throw new ErrorConstructor('ferrobase:runtime: bind needs the natives of a package')
    }
    const P = packageContext(natives)
    makeViews(P)
    P.kv = kvOf(P)
    return ObjectFreeze({
        __proto__: null,
        hooks: hooksOf(P),
        jobs: jobsOf(P),
        cron: cronOf(P),
        registries: registriesOf(P),
        routes: routesOf(P),
        pages: pagesOf(P),
        rpc: rpcOf(P),
        channels: channelsOf(P),
        yjs: yjsOf(P),
        listeners: listenerApiOf(P),
        kv: P.kv,
        files: filesOf(P),
        mail: mailOf(P),
        push: pushOf(P),
        convert: convertOf(P),
        config: configOf(P),
        secrets: secretsOf(P),
        tokens: tokensOf(P),
        codes: codesOf(P),
        db: P.db,
        can: canOf(P),
        authorize: authorizeOf(P),
        auth: authApiOf(P),
        reject,
        newId,
        jsonBytes,
        log: logOf(P),
        build: buildIdentity,
        isSameSite,
        isAllowedFrameOrigin,
        publicUrl,
        __registerMigrationStep: (key, up, down) => registerMigrationStep(P, key, up, down),
        __registerSeed: (load) => registerSeed(P, load),
    })
}

// The globals of part 3a (spec 6.7).

function consoleCall(...args) {
    let line = ''
    for (let i = 0; i < args.length && line.length <= MAX_LOG_UNITS; i++) {
        if (i > 0) line += ' '
        // Each part is cut first, so that a call costs no more than the cut of its text.
        line += logCut(logText(args[i]))
    }
    emit(native.log, 'info', 'console', line, undefined, true)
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

/**
 * The UTF-8 of the string `text`, as WHATWG `TextEncoder.encode` gives it (a lone surrogate is U+FFFD). It is native
 * (`native.utf8Encode`): a JS loop over a text of some MiB would use most of the turn limit. Each text encode of the
 * server uses it.
 */
function utf8Encode(text) {
    return new Uint8ArrayConstructor(native.utf8Encode(text))
}

class TextEncoder {
    get encoding() {
        return 'utf-8'
    }

    encode(input = '') {
        return utf8Encode(StringConstructor(input))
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

    /**
     * The UTF-8 decoder of the Encoding Standard, with no stream state. It is native (`native.utf8Decode`): `Blob.text()`,
     * `body.text()` and `body.json()` decode the whole body in one turn, and a JS loop over some MiB would use most of
     * the turn limit. The native gives `null` for bytes that are not valid UTF-8 when the decoder is fatal.
     */
    decode(input, options) {
        if (options?.stream) throw new TypeErrorConstructor('TextDecoder.decode: the stream option is not supported')
        const text = native.utf8Decode(bytesOf(input), this.#fatal, this.#ignoreBOM)
        if (text === null) throw new TypeErrorConstructor('TextDecoder.decode: the input is not valid UTF-8')
        return text
    }
}

const globals = [
    ['console', console],
    ['crypto', crypto],
    ['TextEncoder', TextEncoder],
    ['TextDecoder', TextDecoder],
]

for (let i = 0; i < globals.length; i++) {
    ReflectDefineProperty(globalThis, globals[i][0], { __proto__: null, value: globals[i][1], writable: true, configurable: true, enumerable: false })
}

// A high-resolution clock is not in the list of section 6.7: `Date` is the clock of server code.
delete globalThis.performance

// `Date.now()`, `new Date()` and `Date()` read `native.dateNow()`: the clock of the call when it drives `Date` (the shifted
// clock of `test-server`), else the time of the system, so `serve` and `dev` see no change. Each intrinsic is taken here,
// before app code runs, so that app code cannot change what the proxy calls.
{
    const NativeDate = Date
    const construct = Reflect.construct
    const apply = Reflect.apply
    const get = Reflect.get
    const dateToString = NativeDate.prototype.toString
    const dateNow = native.dateNow
    const now = () => dateNow()
    const ShiftedDate = new Proxy(NativeDate, {
        __proto__: null,
        construct: (target, args, newTarget) => construct(target, args.length === 0 ? [dateNow()] : args, newTarget),
        // `Date()` called as a function gives the text of the time now and ignores its arguments.
        apply: (target) => apply(dateToString, construct(target, [dateNow()]), []),
        get: (target, key, receiver) => (key === 'now' ? now : get(target, key, receiver)),
    })
    ReflectDefineProperty(NativeDate.prototype, 'constructor', { __proto__: null, value: ShiftedDate, writable: true, configurable: true, enumerable: false })
    ReflectDefineProperty(globalThis, 'Date', { __proto__: null, value: ShiftedDate, writable: true, configurable: true, enumerable: false })
}

// `Math.random()` reads the seed stream of the call (`native.mathRandom`); with no seed source (or while a module loads)
// the native gives -1 and the original function answers. Taken here, before app code runs.
{
    const originalRandom = Math.random
    const mathRandom = native.mathRandom
    const random = () => {
        const value = mathRandom()
        return value === -1 ? originalRandom() : value
    }
    ReflectDefineProperty(Math, 'random', { __proto__: null, value: random, writable: true, configurable: true, enumerable: false })
}

// The test-only object `__test` (feature `test-support`). Its functions work at a load too.
// - wait(name): a request with the text `wait:<name>` that the test answers; a promise of the answer.
// - mark(name): the event `Request` with the text `mark:<name>`; nothing awaits an answer, and no request stays open.
// - block(name): the event `Request` with the text `block:<name>`, then the thread waits until the test opens the gate.
// - loads(): the number of loads of the bundle on the thread.
// - flag(name): true while the test sets the flag `name`.
// - panic(): a panic in a native function.
// - leak(): keeps a JS value of the runtime in Rust, in a cell that the drop of the runtime does not clear.
// - side(op, fields): the side request `{ op, h, ...fields }` (`h` is `fields.h`, or a handle that is new in the
//   runtime); a promise of the JSON text of its answer, or a throw of the `FerrobaseError` of its refusal.
// - echoBytes(view, { hold, answerBytes }): the request `{ op: 'test.echo', h }` with the bytes of `view` (`undefined`
//   for none) through `native.requestBytes`; the test server answers with the same bytes, or `answerBytes` zero bytes,
//   after the gate `hold` opens. A promise of `[text, ArrayBuffer | null]`.
if (native.test !== undefined) {
    const test = native.test
    const testObject = ObjectFreeze({
        async side(op, fields) {
            // A test names the handle that a `cancel` ends (`h` of `fields`); else the handle is new.
            const h = fields !== undefined && typeof fields.h === 'number' ? fields.h : newSideHandle()
            return JSONStringify(await ask(sideRequest(StringConstructor(op), h, fields)))
        },
        echoBytes(view, options) {
            const fields = {}
            if (options !== undefined && options.hold !== undefined) fields.hold = StringConstructor(options.hold)
            if (options !== undefined && options.answerBytes !== undefined) fields.answer_bytes = options.answerBytes
            return native.requestBytes(JSONStringify(sideRequest('test.echo', newSideHandle(), fields)), view)
        },
        // A stream that Rust backs (`Incoming`) with the given chunks: a number (that many bytes), a string, or
        // `{ error: 'cut' }`; `options` has `limit` (bytes) and `open` (the stream does not end after its chunks).
        // proof(): the email proof of this attempt of the call (`{ package, email }`), or null.
        async proof() {
            return (await ask(sideRequest('test.proof', newSideHandle()))).proof
        },
        async incoming(chunks, options) {
            const fields = { chunks }
            if (options !== undefined && options.limit !== undefined) fields.limit = options.limit
            if (options !== undefined && options.open === true) fields.open = true
            return incomingStream((await ask(sideRequest('test.incoming', newSideHandle(), fields))).stream)
        },
        // A sink of Rust (`Outgoing`) for `readable.pipeTo(sink)`; the test reads the chunks with `Pool::outgoing_chunk_for_tests`.
        async outgoing() {
            return outgoingSink((await ask(sideRequest('test.outgoing', newSideHandle()))).stream)
        },
        // request(text, payload): the database request `text`, as it is, with no check of the JS half; a promise of the
        // JSON text of the answer (a refusal is in the text as `{ error }`, not thrown). `payload` is a text that goes as
        // bytes beside the request, as the payload of an `enqueue` does.
        request(text, payload) {
            const raw = StringConstructor(text)
            return payload === undefined ? test.request(raw) : test.request(raw, StringConstructor(payload))
        },
        // sharedRequest(text) and sharedRequestBytes(text, view): the text through the shared natives that a global uses, so
        // that a test shows that Rust refuses the request of a primitive that comes through them.
        sharedRequest(text) {
            return native.request(StringConstructor(text))
        },
        sharedRequestBytes(text, view) {
            return native.requestBytes(StringConstructor(text), view)
        },
        // fail(code, message, { field, reason }): the `FerrobaseError` with that code, for a test of the error map of a route.
        fail(code, message, options) {
            return new FerrobaseError(StringConstructor(code), StringConstructor(message), options)
        },
        wait(name) {
            return test.request('wait:' + StringConstructor(name))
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



