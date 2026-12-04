const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'

/** The ULID of a time in milliseconds (48 bits) and 10 random bytes. Exported for its test. */
export function encodeUlid(time: number, random: Uint8Array): string {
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

let lastTime = -1
const lastRandom = new Uint8Array(10)

/**
 * A new row id: a ULID (26 characters, upper case). The ids of one client sort in the order of creation:
 * inside one millisecond, and when the clock goes back, the random part of the last id is raised by one.
 */
export function newId(): string {
    const now = Date.now()
    if (now > lastTime) {
        lastTime = now
        crypto.getRandomValues(lastRandom)
        return encodeUlid(lastTime, lastRandom)
    }
    let index = lastRandom.length - 1
    while (index >= 0 && lastRandom[index] === 255) {
        lastRandom[index] = 0
        index -= 1
    }
    if (index >= 0) {
        lastRandom[index] += 1
    } else {
        // 2^80 ids in one millisecond: take the next millisecond.
        lastTime += 1
        crypto.getRandomValues(lastRandom)
    }
    return encodeUlid(lastTime, lastRandom)
}
