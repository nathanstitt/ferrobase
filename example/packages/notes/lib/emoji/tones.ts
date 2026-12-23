// Skin tones of emoji, in the unified form: the code points in lower-case hex, joined by `-` (`1f44d-1f3fd` is 👍🏽).
//
// A tone modifier goes directly after the base code point. A variation selector (U+FE0F) directly after the base goes
// away: ✌️ is `270c-fe0f`, but ✌🏽 is `270c-1f3fd`. The modifier already makes the emoji show as an emoji, and a second
// form would be a second byte string for the same emoji.
//
// No `Intl` and no DOM: the server code of `notes` and of `drive` imports this module too.

/** The five tone modifiers, U+1F3FB to U+1F3FF. */
export const SKIN_TONES = ['1f3fb', '1f3fc', '1f3fd', '1f3fe', '1f3ff'] as const

export type SkinTone = (typeof SKIN_TONES)[number]

const VARIATION_SELECTOR = 'fe0f'

export function isSkinTone(part: string): part is SkinTone {
    return (SKIN_TONES as readonly string[]).includes(part)
}

/** The unified form of `unified` with the tone `tone`. */
export function applyTone(unified: string, tone: SkinTone): string {
    const [base, ...rest] = unified.split('-')
    if (rest[0] === VARIATION_SELECTOR) rest.shift()
    return [base, tone, ...rest].join('-')
}

/** The unified form of `unified` with no tone modifier. */
export function stripTone(unified: string): string {
    return unified
        .split('-')
        .filter((part) => !isSkinTone(part))
        .join('-')
}
