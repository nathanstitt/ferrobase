// `crypto.subtle` (plan 3b, Task 6, ruling 16): digests, HMAC, AES-GCM and Ed25519. The work and every rule of the
// standard are in Rust (`web_crypto.rs`): this file turns the arguments into one JSON request and one byte buffer for
// `native.subtle`, and the answer into a promise value. The key bytes never reach JS: a `CryptoKey` holds only the id of an
// entry in the key table of the runtime.

const subtleKeyIds = new WeakMapConstructor()
let subtleConstructing = false

// A request to Rust is a null-prototype object of primitive values (no array, no nested app object), so that no `toJSON` of
// the app (`Object.prototype`, `Array.prototype`) can rewrite it. A key id is two numbers that go as separate arguments of
// the native, never inside the JSON. The id that a `CryptoKey` holds is a frozen null-prototype object of two numbers, in
// the `WeakMap` below: app code cannot reach or change it.
//
// The life of a key in Rust is the life of its `CryptoKey`: when the engine frees the object, this cleanup frees the key
// (its held value is that frozen id, never the key object). It runs no app code: it calls only the captured native with
// the two numbers. A stale id does nothing in Rust.
const subtleRegistry = new FinalizationRegistry((id) => {
    try {
        native.subtle('release', '{}', undefined, id.slot, id.generation)
    } catch {}
})
const subtleRegister = uncurry(FinalizationRegistry.prototype.register)
const StringIncludes = uncurry(String.prototype.includes)

/** The error of Rust's answer: a `TypeError`, or the `DOMException` of that name. */
function subtleError(name, message) {
    return name === 'TypeError' ? new TypeErrorConstructor(message) : domException(message, name)
}

/** Runs the operation in Rust. Gives `[outcome, buffer]`; throws the error of a failed outcome. `id` is a key id or `undefined`. */
function subtleCall(op, request, bytes, id) {
    const reply = native.subtle(op, JSONStringify(request), bytes, id === undefined ? undefined : id.slot, id === undefined ? undefined : id.generation)
    const outcome = JSONParse(reply[0])
    if (outcome.ok !== true) throw subtleError(outcome.error, outcome.message)
    return [outcome, reply[1]]
}

/** The bytes of a `BufferSource` as a `Uint8Array` over the same memory; a `TypeError` for any other value. */
function subtleSource(value, what) {
    const bytes = asBytes(value)
    if (bytes === undefined) throw new TypeErrorConstructor(`${what} must be an ArrayBuffer or a view of one`)
    return bytes
}

/** One `Uint8Array` with the bytes of `parts`, one after another. */
function subtleConcat(parts) {
    let total = 0
    for (let i = 0; i < parts.length; i++) total += TypedArrayLength(parts[i])
    const out = new Uint8ArrayConstructor(total)
    let at = 0
    for (let i = 0; i < parts.length; i++) {
        TypedArraySet(out, parts[i], at)
        at += TypedArrayLength(parts[i])
    }
    return out
}

/** The name of a hash given as a string or as `{ name }`. */
function subtleHashName(hash) {
    if (typeof hash === 'string') return hash
    if (hash === null || typeof hash !== 'object' || hash.name === undefined) throw new TypeErrorConstructor('the hash must be a name or an object with a name')
    return StringConstructor(hash.name)
}

/** The members of an algorithm that Rust reads, from a name or an `AlgorithmIdentifier` object. */
function subtleAlgorithm(algorithm) {
    if (typeof algorithm === 'string') return { __proto__: null, name: algorithm }
    if (algorithm === null || typeof algorithm !== 'object' || algorithm.name === undefined) {
        throw new TypeErrorConstructor('the algorithm must be a name or an object with a name')
    }
    const described = { __proto__: null, name: StringConstructor(algorithm.name) }
    if (algorithm.hash !== undefined) described.hash = subtleHashName(algorithm.hash)
    if (algorithm.length !== undefined) described.length = NumberConstructor(algorithm.length)
    if (algorithm.tagLength !== undefined) described.tagLength = NumberConstructor(algorithm.tagLength)
    return described
}

/** The name of an algorithm argument, for the methods that no algorithm supports. */
function subtleNameOf(algorithm) {
    if (typeof algorithm === 'string') return algorithm
    if (algorithm !== null && typeof algorithm === 'object' && algorithm.name !== undefined) return StringConstructor(algorithm.name)
    throw new TypeErrorConstructor('the algorithm must be a name or an object with a name')
}

/** An array of names as one comma-separated text (the request holds no array). A name with a comma is refused. */
function subtleNames(names, what, errorName) {
    if (!ArrayIsArray(names)) throw new TypeErrorConstructor(`${what} must be an array`)
    let text = ''
    for (let i = 0; i < names.length; i++) {
        const name = StringConstructor(names[i])
        if (StringIncludes(name, ',')) throw domException(`${what} has a name with a comma: ${name}`, errorName)
        text += i === 0 ? name : `,${name}`
    }
    return text
}

function subtleUsages(usages) {
    return subtleNames(usages, 'the key usages', 'SyntaxError')
}

/** The id of the key table for a `CryptoKey` of this runtime. */
function subtleKeyId(key) {
    const id = WeakMapGet(subtleKeyIds, key)
    if (id === undefined) throw new TypeErrorConstructor('the key must be a CryptoKey')
    return id
}

class CryptoKey {
    #type
    #extractable
    #algorithm
    #usages

    constructor(descriptor) {
        if (!subtleConstructing) throw illegalConstructor()
        subtleConstructing = false
        markPlatform(this)
        this.#type = descriptor.type
        this.#extractable = descriptor.extractable
        this.#algorithm = ObjectFreeze(descriptor.algorithm)
        this.#usages = ObjectFreeze(descriptor.usages)
        if (descriptor.algorithm.hash !== undefined) ObjectFreeze(descriptor.algorithm.hash)
    }

    get type() {
        return this.#type
    }

    get extractable() {
        return this.#extractable
    }

    get algorithm() {
        return this.#algorithm
    }

    get usages() {
        return this.#usages
    }
}
defineTag(CryptoKey.prototype, 'CryptoKey')

/** A `CryptoKey` for a descriptor of Rust. */
function subtleMakeKey(descriptor) {
    subtleConstructing = true
    const key = new CryptoKey(descriptor)
    const id = ObjectFreeze({ __proto__: null, slot: descriptor.slot, generation: descriptor.generation })
    WeakMapSet(subtleKeyIds, key, id)
    subtleRegister(subtleRegistry, key, id)
    return key
}

class SubtleCrypto {
    constructor() {
        if (!subtleConstructing) throw illegalConstructor()
        subtleConstructing = false
        markPlatform(this)
    }

    async digest(algorithm, data) {
        const request = { __proto__: null, alg: subtleAlgorithm(algorithm) }
        return subtleCall('digest', request, subtleSource(data, 'the data'))[1]
    }

    async importKey(format, keyData, algorithm, extractable, keyUsages) {
        const request = {
            __proto__: null,
            format: StringConstructor(format),
            alg: subtleAlgorithm(algorithm),
            extractable: !!extractable,
            usages: subtleUsages(keyUsages),
        }
        let bytes
        if (request.format === 'jwk') {
            if (keyData === null || typeof keyData !== 'object') throw new TypeErrorConstructor('the key data of a jwk must be an object')
            request.jwk = subtleJwk(keyData)
        } else {
            bytes = subtleSource(keyData, 'the key data')
        }
        return subtleMakeKey(subtleCall('importKey', request, bytes)[0].key)
    }

    async exportKey(format, key) {
        const request = { __proto__: null, format: StringConstructor(format) }
        const [outcome, buffer] = subtleCall('exportKey', request, undefined, subtleKeyId(key))
        return request.format === 'jwk' ? outcome.jwk : buffer
    }

    async generateKey(algorithm, extractable, keyUsages) {
        const request = { __proto__: null, alg: subtleAlgorithm(algorithm), extractable: !!extractable, usages: subtleUsages(keyUsages) }
        const outcome = subtleCall('generateKey', request)[0]
        if (outcome.keyPair === undefined) return subtleMakeKey(outcome.key)
        return { publicKey: subtleMakeKey(outcome.keyPair.publicKey), privateKey: subtleMakeKey(outcome.keyPair.privateKey) }
    }

    async sign(algorithm, key, data) {
        const request = { __proto__: null, alg: subtleAlgorithm(algorithm) }
        return subtleCall('sign', request, subtleSource(data, 'the data'), subtleKeyId(key))[1]
    }

    async verify(algorithm, key, signature, data) {
        const request = { __proto__: null, alg: subtleAlgorithm(algorithm) }
        const signed = subtleSource(signature, 'the signature')
        request.siglen = TypedArrayLength(signed)
        return subtleCall('verify', request, subtleConcat([signed, subtleSource(data, 'the data')]), subtleKeyId(key))[0].result
    }

    async encrypt(algorithm, key, data) {
        return subtleSeal('encrypt', algorithm, key, data)
    }

    async decrypt(algorithm, key, data) {
        return subtleSeal('decrypt', algorithm, key, data)
    }

    async deriveKey(algorithm) {
        throw subtleError('NotSupportedError', `the algorithm ${subtleNameOf(algorithm)} is not supported`)
    }

    async deriveBits(algorithm) {
        throw subtleError('NotSupportedError', `the algorithm ${subtleNameOf(algorithm)} is not supported`)
    }

    async wrapKey(format, key, wrappingKey, wrapAlgorithm) {
        throw subtleError('NotSupportedError', `the algorithm ${subtleNameOf(wrapAlgorithm)} is not supported`)
    }

    async unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlgorithm) {
        throw subtleError('NotSupportedError', `the algorithm ${subtleNameOf(unwrapAlgorithm)} is not supported`)
    }
}
defineTag(SubtleCrypto.prototype, 'SubtleCrypto')

/** `encrypt` and `decrypt` of AES-GCM: the buffer is the IV, the additional data and the text. */
function subtleSeal(op, algorithm, key, data) {
    const request = { __proto__: null, alg: subtleAlgorithm(algorithm) }
    const iv = algorithm !== null && typeof algorithm === 'object' ? algorithm.iv : undefined
    const additional = algorithm !== null && typeof algorithm === 'object' ? algorithm.additionalData : undefined
    if (iv === undefined) throw new TypeErrorConstructor('the iv of AES-GCM is required')
    const ivBytes = subtleSource(iv, 'the iv')
    const aadBytes = additional === undefined ? new Uint8ArrayConstructor(0) : subtleSource(additional, 'the additionalData')
    request.ivlen = TypedArrayLength(ivBytes)
    request.aadlen = TypedArrayLength(aadBytes)
    return subtleCall(op, request, subtleConcat([ivBytes, aadBytes, subtleSource(data, 'the data')]), subtleKeyId(key))[1]
}

/** The members of a JWK that Rust reads, as primitives (`key_ops` as one comma-separated text). */
function subtleJwk(jwk) {
    const copy = { __proto__: null }
    const text = (name) => {
        if (jwk[name] !== undefined) copy[name] = StringConstructor(jwk[name])
    }
    text('kty')
    text('k')
    text('alg')
    text('use')
    if (jwk.ext !== undefined) copy.ext = !!jwk.ext
    if (jwk.key_ops !== undefined) copy.key_ops = subtleNames(jwk.key_ops, 'the key_ops of the JWK', 'DataError')
    return copy
}

subtleConstructing = true
defineValue(crypto, 'subtle', new SubtleCrypto())
defineGlobal('CryptoKey', CryptoKey)
defineGlobal('SubtleCrypto', SubtleCrypto)
