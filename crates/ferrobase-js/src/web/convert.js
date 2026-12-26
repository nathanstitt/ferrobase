// `convert` of server code (plan 2d-4, Task 6; ruling 14). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// Each call is one side request `{ op: 'convert.<name>', h, ...fields }` that `sideRequest` builds: the object has no
// prototype and every field is a primitive, so that no `toJSON` of the app can rewrite it. The input file goes as the one
// buffer of the request (`P.requestBytes`). `convert.write` sends the model as JSON text of a copy with no prototype, and
// the source file, when it is given, as the buffer: no request carries two buffers. Each option is an own data property:
// a getter or an inherited value is never read. This half checks the types; Rust checks the format names and the sizes
// again, on the bytes that arrived.

// Deeper than this is refused: `MAX_MODEL_DEPTH` of the Rust half (`convert.rs`) is the same. It is the limit of a convert
// model only (a docx with 64 nested tables, the most that omnidoc reads, has a model of 457 levels); each other value of
// the runtime keeps its own, lower limit.
const MAX_MODEL_DEPTH = 512

/** The checked options of the call `name`: a plain object whose own string keys are all in `keys`. */
function convertOptions(name, options, keys) {
    if (!isPlainObject(options)) throw typeError(name, 'the options must be an object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] !== 'string') continue
        let known = false
        for (let k = 0; k < keys.length; k++) {
            if (keys[k] === own[i]) known = true
        }
        if (!known) throw new FerrobaseError('invalid_request', `${StringSlice(own[i], 0, 64)} is not an option of ${name}`)
    }
    return options
}

/** The required text option `key` of `options`: a well-formed string. */
function convertFormat(name, options, key) {
    const value = ownOption(name, options, key)
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw typeError(name, `${key} must be a string`)
    return value
}

/** The bytes of `value` (an `ArrayBuffer`, a typed array or a `DataView`) as a `Uint8Array` over the same memory. */
function convertBytes(name, value, what) {
    const bytes = asBytes(value)
    if (bytes === undefined) throw typeError(name, `${what} must be a Uint8Array, an ArrayBuffer or a view of one`)
    return bytes
}

function invalidModel(why) {
    return new FerrobaseError('invalid_request', `the model ${why}`)
}

/**
 * The copy of one value of a model, in objects and arrays with no prototype. It reads own data properties only: a
 * getter, an array hole, a function, a symbol, a `bigint`, a `Date`, a value that is not finite, a text that is not well
 * formed and a value nested deeper than `MAX_MODEL_DEPTH` (also a cycle) are `invalid_request`. No code of the app runs.
 */
function convertModel(value, depth) {
    if (value === null || typeof value === 'boolean') return value
    if (typeof value === 'string') {
        if (StringToWellFormed(value) !== value) throw invalidModel('has a text that is not well-formed')
        return value
    }
    if (typeof value === 'number') {
        if (!NumberIsFinite(value)) throw invalidModel('has a number that is not finite')
        return value
    }
    const isArray = typeof value === 'object' && ArrayIsArray(value)
    if (!isArray && !isPlainObject(value)) throw invalidModel('holds only JSON values: texts, numbers, booleans, null, arrays and plain objects')
    if (depth >= MAX_MODEL_DEPTH) throw invalidModel(`is nested deeper than ${MAX_MODEL_DEPTH} levels, or has a cycle`)
    if (isArray) {
        const list = nullList()
        const length = value.length
        for (let i = 0; i < length; i++) {
            const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
            if (descriptor === undefined || ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) {
                throw invalidModel('has an array with a hole or a getter')
            }
            append(list, convertModel(descriptor.value, depth + 1))
        }
        return list
    }
    const object = { __proto__: null }
    const keys = ReflectOwnKeys(value)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] !== 'string') continue
        const descriptor = ReflectGetOwnPropertyDescriptor(value, keys[i])
        if (descriptor === undefined || !descriptor.enumerable) continue
        if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw invalidModel('has a getter or a setter')
        if (StringToWellFormed(keys[i]) !== keys[i]) throw invalidModel('has a key that is not well-formed')
        defineValue(object, keys[i], convertModel(descriptor.value, depth + 1))
    }
    return object
}

/** The answer of one side request of `convert`: an error is thrown as its `FerrobaseError`. */
async function convertAsk(P, op, fields, bytes) {
    const pair = await P.requestBytes(JSONStringify(sideRequest(op, newSideHandle(), fields)), bytes)
    const answer = JSONParse(pair[0])
    if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
    const buffer = pair[1]
    return { answer, bytes: buffer === null ? new Uint8ArrayConstructor(0) : new Uint8ArrayConstructor(buffer) }
}

function convertFile(P, bytes, options) {
    // Not an async function: at the load, in a hook and in a transaction each `convert` call throws at once, as `fetch` does.
    checkTimers('convert.file')
    return fileConverted(P, bytes, options)
}

async function fileConverted(P, bytes, options) {
    const input = convertBytes('convert.file', bytes, 'the input')
    convertOptions('convert.file', options, ['from', 'to', 'store'])
    const from = convertFormat('convert.file', options, 'from')
    const to = convertFormat('convert.file', options, 'to')
    const store = ownOption('convert.file', options, 'store')
    let name = null
    if (store !== undefined) {
        if (!isPlainObject(store)) throw typeError('convert.file', 'store must be an object')
        convertOptions('convert.file', store, ['name'])
        if (ownOption('convert.file', store, 'name') !== undefined) name = convertFormat('convert.file', store, 'name')
    }
    const { answer, bytes: output } = await convertAsk(P, 'convert.file', { from, to, store: store !== undefined, name }, input)
    if (store !== undefined) return { file: answer.file, warnings: answer.warnings }
    return { bytes: output, warnings: answer.warnings }
}

function convertRead(P, bytes, options) {
    checkTimers('convert.read')
    return modelRead(P, bytes, options)
}

async function modelRead(P, bytes, options) {
    const input = convertBytes('convert.read', bytes, 'the input')
    convertOptions('convert.read', options, ['format'])
    const { answer } = await convertAsk(P, 'convert.read', { format: convertFormat('convert.read', options, 'format') }, input)
    return { model: answer.model, warnings: answer.warnings }
}

function convertWrite(P, model, options) {
    checkTimers('convert.write')
    return modelWritten(P, model, options)
}

async function modelWritten(P, model, options) {
    convertOptions('convert.write', options, ['format', 'source'])
    const format = convertFormat('convert.write', options, 'format')
    const given = ownOption('convert.write', options, 'source')
    const source = given === undefined ? undefined : convertBytes('convert.write', given, 'source')
    const fields = { format, model: JSONStringify(convertModel(model, 0)), source: source !== undefined }
    const { answer, bytes: output } = await convertAsk(P, 'convert.write', fields, source)
    return { bytes: output, warnings: answer.warnings }
}

function convertText(P, bytes, options) {
    checkTimers('convert.text')
    return textRead(P, bytes, options)
}

async function textRead(P, bytes, options) {
    const input = convertBytes('convert.text', bytes, 'the input')
    convertOptions('convert.text', options, ['format'])
    const { answer } = await convertAsk(P, 'convert.text', { format: convertFormat('convert.text', options, 'format') }, input)
    return { text: answer.text, warnings: answer.warnings }
}
