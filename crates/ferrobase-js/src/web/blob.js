// `Blob` (plan 3b, Task 5): bytes in memory, with a type. No `File`, no `FormData`, and no disk (ruling 15).

const TextEncoderEncode = uncurry(TextEncoder.prototype.encode)
const TextDecoderDecode = uncurry(TextDecoder.prototype.decode)
const MathMax = Math.max
const MathMin = Math.min

/** The text encoder and decoder of the bodies of this script: instances of the classes of the module. */
const bodyEncoder = new TextEncoder()
const bodyDecoder = new TextDecoder()

/** The state of each `Blob`, by blob: `{ bytes, type }`. `bytes` is never changed, so a slice or a clone shares it. */
const blobStates = new WeakMapConstructor()

function blobState(blob, name) {
    const state = WeakMapGet(blobStates, blob)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not a Blob`)
    return state
}

/** The type of a blob: the text in lower case, or the empty text when a character is not printable ASCII. */
function blobType(type) {
    const text = StringConstructor(type)
    for (let i = 0; i < text.length; i++) {
        const code = StringCharCodeAt(text, i)
        if (code < 0x20 || code > 0x7e) return ''
    }
    return StringToLowerCase(text)
}

/** The bytes of one part of a blob: a blob, a buffer or a view, or the UTF-8 text of any other value. */
function partBytes(part) {
    if (part !== null && typeof part === 'object') {
        const blob = WeakMapGet(blobStates, part)
        if (blob !== undefined) return blob.bytes
        const bytes = asBytes(part)
        if (bytes !== undefined) return bytes
    }
    return TextEncoderEncode(bodyEncoder, StringToWellFormed(`${part}`))
}

/** A new `Blob` of `bytes`, which the caller does not change after. */
function blobOfBytes(bytes, type) {
    const blob = new Blob()
    WeakMapSet(blobStates, blob, { bytes, type })
    return blob
}

/** The index of `slice`: relative to the size when it is negative, and between 0 and the size. */
function sliceIndex(value, size, fallback) {
    if (value === undefined) return fallback
    let index = NumberConstructor(value)
    index = NumberIsNaN(index) ? 0 : MathTrunc(index)
    return index < 0 ? MathMax(size + index, 0) : MathMin(index, size)
}

class Blob {
    constructor(parts, options) {
        markPlatform(this)
        const pieces = []
        let size = 0
        if (parts !== undefined) {
            if (parts === null || typeof parts !== 'object') throw typeError("Failed to construct 'Blob'", 'the parts must be a sequence')
            eachItem(parts, (part) => {
                const bytes = partBytes(part)
                append(pieces, bytes)
                size += TypedArrayLength(bytes)
            })
        }
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') {
            throw typeError("Failed to construct 'Blob'", 'the options must be an object')
        }
        const all = new Uint8ArrayConstructor(size)
        let at = 0
        for (let i = 0; i < pieces.length; i++) {
            TypedArraySet(all, pieces[i], at)
            at += TypedArrayLength(pieces[i])
        }
        const type = options === undefined || options === null || options.type === undefined ? '' : blobType(options.type)
        WeakMapSet(blobStates, this, { bytes: all, type })
    }

    get size() {
        return TypedArrayLength(blobState(this, 'Blob.size').bytes)
    }

    get type() {
        return blobState(this, 'Blob.type').type
    }

    slice(start, end, contentType) {
        const state = blobState(this, 'Blob.slice')
        const size = TypedArrayLength(state.bytes)
        const from = sliceIndex(start, size, 0)
        const to = sliceIndex(end, size, size)
        const type = contentType === undefined ? '' : blobType(contentType)
        return blobOfBytes(TypedArraySubarray(state.bytes, from, MathMax(from, to)), type)
    }

    async arrayBuffer() {
        return TypedArrayBuffer(copyBytes(blobState(this, 'Blob.arrayBuffer').bytes))
    }

    async bytes() {
        return copyBytes(blobState(this, 'Blob.bytes').bytes)
    }

    async text() {
        return TextDecoderDecode(bodyDecoder, blobState(this, 'Blob.text').bytes)
    }

    stream() {
        return streamOfBytes(copyBytes(blobState(this, 'Blob.stream').bytes))
    }
}

defineTag(Blob.prototype, 'Blob')
defineGlobal('Blob', Blob)
