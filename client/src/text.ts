// The text keys of a sort or a compare that ignores case, the same as the SQL functions `fold` and `natural` of the
// server (`crates/ferrobase-data/src/text_keys.rs`): both sides give the bytes of `tests/fixtures/text-keys.json`.
// Compare two keys by their UTF-8 bytes, as SQLite does, not with JS `<`, which compares UTF-16 code units.
import { foldTable } from './text-fold-table.ts'

// The most digits that `natural` keeps of one run: the count is written with two decimal digits.
const maxRunDigits = 99

// The Unicode default case fold of `text` (full folding, not the Turkic one): `ß` and `ẞ` give `ss`, each sigma gives
// `σ`, `İ` gives `i` with a combining dot. `null` gives `null`, as SQL NULL does.
export function fold(text: string | null): string | null {
    if (text === null) {
        return null
    }
    let folded = ''
    for (const character of text) {
        // A character of `for…of` is never empty, so the code point is never undefined; -1 is in no table entry.
        // A lone surrogate (U+D800 to U+DFFF) is its own character, has no fold, and stays as it is: its UTF-8 form
        // (`TextEncoder`, and the text that the server gets) is U+FFFD.
        const codePoint = character.codePointAt(0) ?? -1
        folded += foldTable.get(codePoint) ?? character
    }
    return folded
}

// The natural sort key of `text`: `fold`, then each run of ASCII digits as the count of its digits after the leading
// zeros are trimmed (two decimal digits, at most 99) and those digits. So `A-2` gives `a-012` and `A-10` gives
// `a-0210`. A digit of another script stays text. `null` gives `null`.
export function natural(text: string | null): string | null {
    const folded = fold(text)
    if (folded === null) {
        return null
    }
    return folded.replace(/[0-9]+/g, (run) => {
        const kept = run.replace(/^0+/, '').slice(0, maxRunDigits)
        return String(kept.length).padStart(2, '0') + kept
    })
}
