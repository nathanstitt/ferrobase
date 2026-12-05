const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'

/** The largest time of a ULID: 2^48 - 1 milliseconds, in the year 10889. */
export const MAX_ULID_TIME = 2 ** 48 - 1

/**
 * The ULID of a time in milliseconds (an integer from 0 to 2^48 - 1) and 10 random bytes. Exported for its test.
 *
 * @throws RangeError for a time outside that range: its text would not be a ULID.
 */
export function encodeUlid(time: number, random: Uint8Array): string {
    if (!Number.isInteger(time) || time < 0 || time > MAX_ULID_TIME) {
        throw new RangeError(`a ULID time is an integer from 0 to 2^48 - 1 ms; got ${time}`)
    }
    let text = ''
    let rest = time
    for (let index = 0; index < 10; index += 1) {
        text = ALPHABET[rest % 32] + text
        rest = Math.floor(rest / 32)
    }
    // 80 bits are 16 groups of 5 bits.
    let bits = 0
    let held = 0
    for (const byte of random) {
        held = (held << 8) | byte
        bits += 8
        while (bits >= 5) {
            bits -= 5
            text += ALPHABET[(held >>> bits) & 31]
        }
        held &= (1 << bits) - 1
    }
    return text
}

/**
 * A maker of ULIDs from this clock and this random source, with its own state. `newId` is one with `Date.now` and
 * `crypto.getRandomValues`; a test makes one with a fixed clock and fixed bytes. Not exported from the package.
 */
export function createIdMaker(now: () => number, fillRandom: (bytes: Uint8Array<ArrayBuffer>) => void): () => string {
    let lastTime = -1
    const lastRandom = new Uint8Array(10)
    return () => {
        const time = now()
        if (time > lastTime) {
            lastTime = time
            fillRandom(lastRandom)
            return encodeUlid(lastTime, lastRandom)
        }
        // Add one to the 80-bit random part: a byte of 255 becomes 0 and carries to the byte before it.
        let index = lastRandom.length - 1
        for (; index >= 0; index -= 1) {
            const byte = lastRandom[index] ?? 0
            if (byte < 255) {
                lastRandom[index] = byte + 1
                break
            }
            lastRandom[index] = 0
        }
        if (index < 0) {
            // 2^80 ids in one millisecond: take the next millisecond.
            lastTime += 1
            fillRandom(lastRandom)
        }
        return encodeUlid(lastTime, lastRandom)
    }
}

/**
 * A new row id: a ULID (26 characters, upper case). The ids of one client sort in the order of creation:
 * inside one millisecond, and when the clock goes back, the random part of the last id is raised by one.
 *
 * @throws RangeError past the time 2^48 - 1 ms (the year 10889), which a ULID cannot hold.
 */
export const newId: () => string = createIdMaker(
    () => Date.now(),
    (bytes) => {
        crypto.getRandomValues(bytes)
    }
)

const ULID = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/

/**
 * True when `text` is a ULID as the server takes it (`is_ulid` of the server): 26 characters of Crockford base 32
 * in upper case, the first `0` to `7`. The time part is not checked.
 */
export function isUlid(text: string): boolean {
    return ULID.test(text)
}
