// One emoji, one byte string, and nothing that is not an emoji.
//
// A reaction is text, and two forms of one emoji are two strings: "❤" (`2764`) and "❤️" (`2764-fe0f`) are the same heart
// to a person and to a font, so a user could react twice with one heart. Unicode NFC does not add or remove U+FE0F, so
// it does not help here (and the module needs no `normalize('NFC')`, which can need ICU in a runtime). So the module
// gives each emoji its one canonical form from a table, and gives null for any text that the table does not have.
//
// `notes` publishes this module through the `exports` of its `package.json` (`./lib/emoji/*`). Its own server code and
// routes import it by the own npm name, and `drive` imports it as a peer entry, on the client and on the server. So the
// module imports only `./tones`, with no `Intl` and no DOM.

import { applyTone, isSkinTone, stripTone } from './tones'

// The emoji that the example stores, in the unified form of `./tones`, each in its canonical form. A `+` marks an emoji
// that takes a skin tone.
const TABLE = '1f44d+ 1f44e+ 1f64f+ 270c-fe0f+ 2764-fe0f 1f602 1f389 1f62e 1f622 1f440 2705 1f525'

/** The longest text that can be an emoji, in UTF-16 code units. */
const MAX_LENGTH = 32

const VARIATION_SELECTOR = 'fe0f'

const toUnified = (glyph: string) => [...glyph].map((char) => (char.codePointAt(0) ?? 0).toString(16)).join('-')

const fromUnified = (unified: string) =>
    unified
        .split('-')
        .map((hex) => String.fromCodePoint(Number.parseInt(hex, 16)))
        .join('')

/** The form with no variation selector: the key by which the table finds each form of an emoji. */
const bare = (unified: string) =>
    unified
        .split('-')
        .filter((part) => part !== VARIATION_SELECTOR)
        .join('-')

const ENTRIES = TABLE.split(' ').map((entry) => ({ unified: entry.replace('+', ''), tonable: entry.endsWith('+') }))

/** Each emoji of the table by its bare form. */
const BY_BARE = new Map(ENTRIES.map((entry) => [bare(entry.unified), entry]))

/**
 * The canonical form of the emoji `raw`, or null when `raw` is not an emoji of the table (or has a tone that the emoji
 * does not take). The function does not repair other text: a value that no picker shows would stay in the data.
 */
export function normalizeEmoji(raw: string): string | null {
    const trimmed = raw.trim()
    if (trimmed === '' || trimmed.length > MAX_LENGTH) return null
    const unified = toUnified(trimmed)
    const [tone, ...more] = unified.split('-').filter(isSkinTone)
    const entry = BY_BARE.get(bare(stripTone(unified)))
    if (entry === undefined || more.length > 0) return null
    if (tone === undefined) return fromUnified(entry.unified)
    return entry.tonable ? fromUnified(applyTone(entry.unified, tone)) : null
}

/** True when `raw` is already the canonical form. */
export function isCanonicalEmoji(raw: string): boolean {
    return normalizeEmoji(raw) === raw
}
