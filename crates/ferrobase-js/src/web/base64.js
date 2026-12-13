// `atob` and `btoa` with the forgiving base64 of the HTML standard (plan 3b, Task 4). The engine has its own, which
// differs: `atob()` with no argument must throw a `TypeError`, not an `InvalidCharacterError`.

const BASE64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
const StringCharAt = uncurry(String.prototype.charAt)

function invalidCharacter(message) {
    return domException(message, 'InvalidCharacterError')
}

/** The six bits that the character code `code` stands for, or -1. */
function base64Value(code) {
    if (code >= 65 && code <= 90) return code - 65
    if (code >= 97 && code <= 122) return code - 71
    if (code >= 48 && code <= 57) return code + 4
    if (code === 43) return 62
    if (code === 47) return 63
    return -1
}

/** ASCII whitespace of the HTML standard: tab, line feed, form feed, carriage return and space. */
function isAsciiWhitespace(code) {
    return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20
}

const base64Globals = {
    btoa(data) {
        if (arguments.length === 0) throw missingArguments("Failed to execute 'btoa' on 'Window'", 1, 0)
        const text = `${data}`
        let out = ''
        for (let i = 0; i < text.length; i += 3) {
            const a = StringCharCodeAt(text, i)
            const b = i + 1 < text.length ? StringCharCodeAt(text, i + 1) : 0
            const c = i + 2 < text.length ? StringCharCodeAt(text, i + 2) : 0
            if (a > 0xff || b > 0xff || c > 0xff) throw invalidCharacter('The string to be encoded contains characters outside of the Latin1 range.')
            const bits = (a << 16) | (b << 8) | c
            out += StringCharAt(BASE64_ALPHABET, (bits >> 18) & 63)
            out += StringCharAt(BASE64_ALPHABET, (bits >> 12) & 63)
            out += i + 1 < text.length ? StringCharAt(BASE64_ALPHABET, (bits >> 6) & 63) : '='
            out += i + 2 < text.length ? StringCharAt(BASE64_ALPHABET, bits & 63) : '='
        }
        return out
    },

    atob(data) {
        if (arguments.length === 0) throw missingArguments("Failed to execute 'atob' on 'Window'", 1, 0)
        const input = `${data}`
        let text = ''
        for (let i = 0; i < input.length; i++) {
            if (!isAsciiWhitespace(StringCharCodeAt(input, i))) text += StringCharAt(input, i)
        }
        if (text.length % 4 === 0) {
            if (StringCharCodeAt(text, text.length - 1) === 0x3d) text = StringSlice(text, 0, text.length - 1)
            if (StringCharCodeAt(text, text.length - 1) === 0x3d) text = StringSlice(text, 0, text.length - 1)
        }
        if (text.length % 4 === 1) throw invalidCharacter('The string to be decoded is not correctly encoded.')
        let out = ''
        let buffer = 0
        let bits = 0
        for (let i = 0; i < text.length; i++) {
            const value = base64Value(StringCharCodeAt(text, i))
            if (value < 0) throw invalidCharacter('The string to be decoded is not correctly encoded.')
            buffer = ((buffer << 6) | value) & 0xffffff
            bits += 6
            if (bits >= 8) {
                bits -= 8
                out += StringFromCharCode((buffer >> bits) & 0xff)
            }
        }
        return out
    },
}

defineGlobal('atob', base64Globals.atob)
defineGlobal('btoa', base64Globals.btoa)
