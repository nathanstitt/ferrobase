// `structuredClone` (plan 3b, Task 4): the structured clone algorithm of the HTML standard for the types that the engine
// has. It copies primitives, `Boolean`, `Number` and `String` objects, `Date`, `RegExp`, `ArrayBuffer`, typed arrays,
// `DataView`, `Map`, `Set`, arrays, plain objects, errors, and cycles and shared references. A function, a symbol, a
// `Promise`, a `WeakMap` and the platform objects of the web script (`URL`, `Event`, `AbortSignal`, ...) throw a
// `DataCloneError`. An instance of a class that server code defines is copied as a plain object, with its own enumerable
// properties: JavaScript has no way to see its private state. There is no transfer in this server: a `transfer` list
// that is not empty throws `DataCloneError`.

const CLONE_ERROR_CLASSES = (() => {
    const classes = new MapConstructor()
    const names = ['Error', 'EvalError', 'RangeError', 'ReferenceError', 'SyntaxError', 'TypeError', 'URIError']
    for (let i = 0; i < names.length; i++) MapSet(classes, names[i], globalThis[names[i]])
    return classes
})()

function cloneError(what) {
    return domException(`${what} could not be cloned.`, 'DataCloneError')
}

/** Copies the own enumerable string-keyed properties of `source` to `target`, each one cloned. */
function cloneProperties(source, target, memo) {
    const keys = ReflectOwnKeys(source)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] !== 'string') continue
        const descriptor = ReflectGetOwnPropertyDescriptor(source, keys[i])
        if (descriptor === undefined || !descriptor.enumerable) continue
        defineValue(target, keys[i], cloneValue(source[keys[i]], memo))
    }
}

function cloneBuffer(buffer, memo) {
    const known = MapGet(memo, buffer)
    if (known !== undefined) return known
    let copy
    try {
        copy = ArrayBufferSlice(buffer, 0)
    } catch {
        throw domException('An ArrayBuffer is detached and could not be cloned.', 'DataCloneError')
    }
    MapSet(memo, buffer, copy)
    return copy
}

function cloneErrorObject(error, memo) {
    const nameDescriptor = ReflectGetOwnPropertyDescriptor(error, 'name')
    const name = nameDescriptor !== undefined ? nameDescriptor.value : error.name
    const Class = MapHas(CLONE_ERROR_CLASSES, name) ? MapGet(CLONE_ERROR_CLASSES, name) : ErrorConstructor
    const messageDescriptor = ReflectGetOwnPropertyDescriptor(error, 'message')
    const copy = messageDescriptor !== undefined && messageDescriptor.value !== undefined ? new Class(StringConstructor(messageDescriptor.value)) : new Class()
    MapSet(memo, error, copy)
    const stack = ReflectGetOwnPropertyDescriptor(error, 'stack')
    if (stack !== undefined && typeof stack.value === 'string') {
        ReflectDefineProperty(copy, 'stack', { __proto__: null, value: stack.value, writable: true, configurable: true, enumerable: false })
    }
    const cause = ReflectGetOwnPropertyDescriptor(error, 'cause')
    if (cause !== undefined && cause.get === undefined && cause.set === undefined) {
        ReflectDefineProperty(copy, 'cause', { __proto__: null, value: cloneValue(cause.value, memo), writable: true, configurable: true, enumerable: false })
    }
    return copy
}

function cloneMap(source, memo) {
    const copy = new MapConstructor()
    MapSet(memo, source, copy)
    const iterator = MapEntries(source)
    for (;;) {
        const step = MapIteratorNext(iterator)
        if (step.done) return copy
        MapSet(copy, cloneValue(step.value[0], memo), cloneValue(step.value[1], memo))
    }
}

function cloneSet(source, memo) {
    const copy = new SetConstructor()
    MapSet(memo, source, copy)
    const iterator = SetValues(source)
    for (;;) {
        const step = SetIteratorNext(iterator)
        if (step.done) return copy
        SetAdd(copy, cloneValue(step.value, memo))
    }
}

/** True when `read(value)` does not throw: the brand check of a built-in (its internal slot) with a captured method. */
function hasBrand(read, value) {
    try {
        read(value)
        return true
    } catch {
        return false
    }
}

function cloneObject(value, memo) {
    if (WeakMapHas(platformObjects, value)) throw cloneError('#<platform object>')
    const tag = ObjectPrototypeToString(value)
    const typed = TypedArrayTag(value)
    if (typed !== undefined) {
        const Class = MapGet(TYPED_ARRAYS, typed)
        const copy = new Class(cloneBuffer(TypedArrayBuffer(value), memo), TypedArrayByteOffset(value), TypedArrayLength(value))
        MapSet(memo, value, copy)
        return copy
    }
    if (tag === '[object ArrayBuffer]' && hasBrand(ArrayBufferByteLength, value)) return cloneBuffer(value, memo)
    if (tag === '[object DataView]' && hasBrand(DataViewByteLength, value)) {
        const copy = new DataViewConstructor(cloneBuffer(DataViewBuffer(value), memo), DataViewByteOffset(value), DataViewByteLength(value))
        MapSet(memo, value, copy)
        return copy
    }
    if (tag === '[object Date]' && hasBrand(DateGetTime, value)) {
        const copy = new DateConstructor(DateGetTime(value))
        MapSet(memo, value, copy)
        return copy
    }
    if (tag === '[object RegExp]' && value !== RegExpConstructor.prototype && hasBrand(RegExpSource, value)) {
        const copy = new RegExpConstructor(RegExpSource(value), RegExpFlags(value))
        MapSet(memo, value, copy)
        return copy
    }
    if (tag === '[object Map]' && hasBrand(MapSize, value)) return cloneMap(value, memo)
    if (tag === '[object Set]' && hasBrand(SetSize, value)) return cloneSet(value, memo)
    if (tag === '[object Error]') return cloneErrorObject(value, memo)
    if (tag === '[object Number]' && hasBrand(NumberValueOf, value)) return remember(memo, value, ObjectConstructor(NumberValueOf(value)))
    if (tag === '[object Boolean]' && hasBrand(BooleanValueOf, value)) return remember(memo, value, ObjectConstructor(BooleanValueOf(value)))
    if (tag === '[object String]' && hasBrand(StringValueOf, value)) return remember(memo, value, ObjectConstructor(StringValueOf(value)))
    if (ArrayIsArray(value)) {
        const copy = new ArrayConstructor(value.length)
        MapSet(memo, value, copy)
        cloneProperties(value, copy, memo)
        return copy
    }
    if (tag !== '[object Object]') throw cloneError(`#<${StringSlice(tag, 8, tag.length - 1)}>`)
    const copy = {}
    MapSet(memo, value, copy)
    cloneProperties(value, copy, memo)
    return copy
}

function remember(memo, source, copy) {
    MapSet(memo, source, copy)
    return copy
}

function cloneValue(value, memo) {
    switch (typeof value) {
        case 'function':
            throw cloneError('A function')
        case 'symbol':
            throw cloneError('A symbol')
        case 'object': {
            if (value === null) return null
            const known = MapGet(memo, value)
            if (known !== undefined) return known
            return cloneObject(value, memo)
        }
        default:
            return value
    }
}

const structuredCloneGlobal = {
    structuredClone(value, options) {
        if (arguments.length === 0) throw missingArguments("Failed to execute 'structuredClone' on 'Window'", 1, 0)
        if (options !== undefined && options !== null) {
            if (typeof options !== 'object' && typeof options !== 'function') {
                throw typeError('structuredClone', 'the options must be an object')
            }
            const transfer = options.transfer
            if (transfer !== undefined) {
                if (!ArrayIsArray(transfer)) throw typeError('structuredClone', 'the transfer list must be an array')
                if (transfer.length > 0) throw domException('Transfer is not supported by the server.', 'DataCloneError')
            }
        }
        return cloneValue(value, new MapConstructor())
    },
}

defineGlobal('structuredClone', structuredCloneGlobal.structuredClone)
