// The web script of the server (plan 3b, Task 4): the globals of the subset of WinterTC (ruling 15) that need no network.
//
// The files of `web/` are part of the module `ferrobase:server`: the engine declares `server_module.js` and these files,
// in the order of `web.rs`, as one module text, so that they share its captured intrinsics and its helpers (`native`,
// `uncurry`, `getter`, `defineValue`, `FerrobaseError`, `typeError`, `callKind`, `ask` and others). The module took
// `__ferrobaseNative` and deleted it before: these files read `native` of the module (fact F8).
//
// Server code runs after this text and can change each global and each prototype. So each intrinsic that the web
// script uses later is captured here, and called only through these references; the files use no syntax that calls a
// replaceable method (`for...of`, spread of an array, an assignment past the end of an array).

const ArrayConstructor = Array
const ObjectConstructor = Object
const SetConstructor = Set
const WeakMapConstructor = WeakMap
const DateConstructor = Date
const RegExpConstructor = RegExp
const SymbolIterator = Symbol.iterator
const SymbolToStringTag = Symbol.toStringTag
const ReflectSetPrototypeOf = Reflect.setPrototypeOf
const ObjectPrototypeToString = uncurry(Object.prototype.toString)

const ArraySort = uncurry(Array.prototype.sort)
const SetAdd = uncurry(Set.prototype.add)
const SetSize = getter(Set.prototype, 'size')
const MapHas = uncurry(Map.prototype.has)
const WeakMapGet = uncurry(WeakMap.prototype.get)
const WeakMapSet = uncurry(WeakMap.prototype.set)
const WeakMapHas = uncurry(WeakMap.prototype.has)
const DateGetTime = uncurry(Date.prototype.getTime)
const RegExpSource = getter(RegExp.prototype, 'source')
const RegExpFlags = getter(RegExp.prototype, 'flags')
const NumberValueOf = uncurry(Number.prototype.valueOf)
const BooleanValueOf = uncurry(Boolean.prototype.valueOf)
const StringValueOf = uncurry(String.prototype.valueOf)
const ArrayBufferSlice = uncurry(ArrayBuffer.prototype.slice)
const DataViewConstructor = DataView
const TypedArrayLength = getter(TypedArrayPrototype, 'length')

// The iterators of `Map` and `Set`, read through the captured `next` of their prototypes.
const MapEntries = uncurry(Map.prototype.entries)
const SetValues = uncurry(Set.prototype.values)
const MapIteratorNext = uncurry(ReflectGetPrototypeOf(new Map().entries()).next)
const SetIteratorNext = uncurry(ReflectGetPrototypeOf(new Set().values()).next)

/** The typed array classes that the engine has, by name. */
const TYPED_ARRAYS = (() => {
    const names = ['Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array', 'Uint16Array', 'Int32Array', 'Uint32Array', 'Float16Array', 'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array']
    const classes = new MapConstructor()
    for (let i = 0; i < names.length; i++) {
        if (typeof globalThis[names[i]] === 'function') MapSet(classes, names[i], globalThis[names[i]])
    }
    return classes
})()

/** Defines a global as a writable, configurable, non-enumerable property (the list of fact F7). */
function defineGlobal(name, value) {
    ReflectDefineProperty(globalThis, name, { __proto__: null, value, writable: true, configurable: true, enumerable: false })
}

/** Sets `Symbol.toStringTag` of a class prototype (`[object URL]`). */
function defineTag(prototype, tag) {
    ReflectDefineProperty(prototype, SymbolToStringTag, { __proto__: null, value: tag, writable: false, configurable: true, enumerable: false })
}

/** The platform objects of this script: `structuredClone` refuses them (they have state that no clone carries). */
const platformObjects = new WeakMapConstructor()

function markPlatform(object) {
    WeakMapSet(platformObjects, object, true)
}

/** A `DOMException` of the engine, built from its name (`AbortError`, `DataCloneError`, `InvalidCharacterError`). */
function domException(message, name) {
    return new DOMExceptionConstructor(message, name)
}

/** The message of a function that was called with too few arguments (the rule of WebIDL). */
function missingArguments(name, needed, given) {
    return typeError(name, `${needed} argument${needed === 1 ? '' : 's'} required, but only ${given} present`)
}

/** An error for a class that server code cannot build with `new`. */
function illegalConstructor() {
    return new TypeErrorConstructor('Illegal constructor')
}
